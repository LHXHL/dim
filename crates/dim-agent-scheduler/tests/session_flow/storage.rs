use super::{branch_events, job_row, save_session_job, scheduled_inputs, stamp_of};
use crate::support::*;
use dim_client::Client;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

async fn advance(home: &Path, at: Timestamp) {
    let mut timer = signals(home).timer();
    tokio::time::timeout(Duration::from_secs(30), async {
        timer.wait_for(Option::is_some).await.unwrap();
        clock(home).advance_to(at);
        timer
            .wait_for(|wait| wait.is_some_and(|(_, until)| until > at))
            .await
            .unwrap();
    })
    .await
    .expect("the scheduler parks beyond the simulated instant");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_time_does_not_reread_job_definitions() {
    let home = home();
    let path = home.path();
    let server = start(path, Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    retention(path, 0).await;
    let session = create_session(&mut client, path, true).await;
    let job = save_session_job(
        &mut client,
        "hourly",
        &session,
        None,
        json!({"every_minutes":60}),
    )
    .await;
    advance(path, clock(path).now() + SignedDuration::from_secs(2)).await;
    let jobs = server
        .service::<dim_agent_scheduler::ScheduleJobs>()
        .unwrap();
    let before = record_calls(&jobs);
    refresh(&server).await;
    let baseline = record_calls(&jobs);
    assert!(
        baseline > before,
        "refresh exercises the record store counter"
    );
    let next = stamp_of(&job_row(&mut client, &job).await, "next_window");
    step(path, 60).await;
    assert!(clock(path).now() < next);
    let reads = record_calls(&jobs) - baseline;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(reads, 0, "idle timer used the record store");
}

fn restore(source: &Path, parent: &Path) -> PathBuf {
    let archive = parent.join("archive");
    let target = parent.join("restored");
    let database = source.join("dimcode.sqlite");
    for (command, from, to) in [
        ("--backup", &database, &archive),
        ("--restore", &archive, &target),
    ] {
        dim_app_server::cli::run([
            command.to_owned(),
            from.display().to_string(),
            to.display().to_string(),
        ])
        .unwrap();
    }
    prepare_home(&target);
    target
}

async fn history(client: &mut Client, job: &str, expected: usize) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let reply = client
                .rpc("schedule.history", json!({"job_id":job}))
                .await
                .unwrap();
            let runs = reply["runs"].as_array().unwrap();
            if runs.len() >= expected && !runs.iter().any(|run| run["state"] == "delivering") {
                return runs.clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("scheduled delivery settles")
}

async fn observe(client: &mut Client, job: &str, session: &str) -> Value {
    let history = history(client, job, 0).await;
    let runs: Vec<_> = history
        .iter()
        .map(|run| json!([run["run_id"], run["window"], run["state"]]))
        .collect();
    let jobs = client.rpc("schedule.list", json!({})).await.unwrap();
    let loops = client
        .rpc("loop.list", json!({"liveOnly":true}))
        .await
        .unwrap();
    let active = loops["loops"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == session);
    json!({
        "job": jobs["jobs"].as_array().unwrap().iter().any(|row| row["id"] == job),
        "loop": active.map(|row| &row["loopId"]),
        "runs": runs,
        "inputs": scheduled_inputs(client, session).await.len(),
    })
}

async fn start_store(home: &Path, postgres: Option<&Path>) -> dim_app_server::RunningServer {
    start_configured(
        home,
        Arc::new(Script::default()),
        dim_app_server::ServerConfig {
            session_postgres_url_file: postgres.map(Path::to_owned),
            ..Default::default()
        },
    )
    .await
}

async fn delivered_window_survives(postgres: Option<&Path>) {
    let source = home();
    let server = start_store(source.path(), postgres).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, source.path(), true).await;
    let job = save_session_job(
        &mut client,
        "hourly",
        &session,
        None,
        json!({"every_minutes":60}),
    )
    .await;
    let first = stamp_of(&job_row(&mut client, &job).await, "next_window");
    advance(source.path(), first).await;
    let delivered = history(&mut client, &job, 1).await;
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["state"], "delivered");
    assert_eq!(stamp_of(&delivered[0], "window"), first);
    let once_at = first + SignedDuration::from_secs(180);
    let once = save_session_job(
        &mut client,
        "once",
        &session,
        None,
        json!({"at": once_at.to_string()}),
    )
    .await;
    let started = client
        .rpc(
            "session.loop.start",
            json!({"sessionId":session,"prompt":"check the build","everySeconds":86400}),
        )
        .await
        .unwrap();
    advance(source.path(), first + SignedDuration::from_secs(3)).await;
    client
        .rpc(
            "session.idle",
            json!({"sessionId": session,"branchId":"main"}),
        )
        .await
        .unwrap();
    let before = observe(&mut client, &job, &session).await;
    assert_eq!(before["runs"].as_array().unwrap().len(), 1);
    assert_eq!(before["runs"][0][0], delivered[0]["run_id"]);
    assert!(before["job"] == true && before["inputs"] == 1, "{before}");
    assert!(
        before["loop"].is_string() && before["loop"] == started["loop"]["loopId"],
        "{before}"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let mut observed = Vec::new();
    for seconds in [10, 120] {
        let parent = home();
        let target = if postgres.is_some() {
            parent.path().to_owned()
        } else {
            restore(source.path(), parent.path())
        };
        let at = first + SignedDuration::from_secs(seconds);
        clock(&target).advance_to(at);
        let server = start_store(&target, postgres).await;
        let mut client = connect(&server).await;
        retention(&target, 0).await;
        advance(&target, at + SignedDuration::from_secs(3)).await;
        assert_eq!(
            clock(&target).now() < first + SignedDuration::from_secs(60),
            seconds == 10
        );
        observed.push(observe(&mut client, &job, &session).await);
        if seconds == 120 {
            assert_eq!(
                stamp_of(&job_row(&mut client, &once).await, "next_window"),
                once_at
            );
            advance(&target, once_at).await;
            let runs = history(&mut client, &once, 1).await;
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0]["state"], "delivered");
            let next = first + SignedDuration::from_secs(3600);
            advance(&target, next).await;
            let runs = history(&mut client, &job, 2).await;
            assert_eq!(runs.len(), 2);
            assert!(
                runs.iter()
                    .any(|run| stamp_of(run, "window") == next && run["state"] == "delivered")
            );
            assert_eq!(scheduled_inputs(&mut client, &session).await.len(), 3);
        }
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
    }
    assert_eq!(
        observed,
        [before.clone(), before],
        "within and beyond the 60-second grace period"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_restore_preserves_the_loop_and_delivered_window() {
    delivered_window_survives(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_empty_home_preserves_the_loop_and_delivered_window() {
    let file = std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").unwrap();
    postgres_import_then_overlapping_servers_claim_one_window(Path::new(&file)).await;
    delivered_window_survives(Some(Path::new(&file))).await;
}

async fn listed(client: &mut Client, session: &str) -> bool {
    client
        .rpc("session.summaries", json!({}))
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["sessionId"] == session)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restored_launch_stops_at_its_deadline_and_is_retired_on_job_deletion() {
    use crate::lifecycle_flow::stopped_at_its_stop_time;

    let source = home();
    let server = start(source.path(), Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    let saved = client
        .rpc(
            "schedule.save",
            json!({"job":{
                "name":"daily", "prompt":"Summarize the day.", "schedule":{"every_minutes":1440},
                "target":{"kind":"launch", "cwd":source.path(), "max_run_minutes":5}
            }}),
        )
        .await
        .unwrap();
    let job = saved["job"]["id"].as_str().unwrap();
    let accepted = client
        .rpc("schedule.run_now", json!({"job_id":job}))
        .await
        .unwrap();
    let runs = history(&mut client, job, 1).await;
    assert_eq!(runs[0]["run_id"], accepted["run_id"]);
    assert_eq!(runs[0]["state"], "delivered");
    let session = runs[0]["session_id"].as_str().unwrap();
    let deadline = stamp_of(&runs[0], "deadline_at");
    client
        .rpc(
            "session.idle",
            json!({"sessionId":session, "branchId":"main"}),
        )
        .await
        .unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let parent = tempfile::tempdir().unwrap();
    let target = restore(source.path(), parent.path());
    let server = start(&target, Arc::new(Script::default())).await;
    let mut client = connect(&server).await;
    retention(&target, 0).await;
    advance(&target, deadline - SignedDuration::from_secs(5)).await;
    assert!(listed(&mut client, session).await);
    assert!(!stopped_at_its_stop_time(
        &branch_events(&mut client, session).await
    ));
    let recovered = history(&mut client, job, 0).await;
    advance(&target, deadline + SignedDuration::from_secs(1)).await;
    if recovered
        .iter()
        .any(|run| run["run_id"] == accepted["run_id"])
    {
        stop_ended(&target, 0).await;
    }
    let stopped = stopped_at_its_stop_time(&branch_events(&mut client, session).await);
    let stops = stop_timers(&target);
    let parks = stop_parks(&target);
    lose_commit_after_busy(
        &server
            .service::<dim_agent_scheduler::ScheduleJobs>()
            .unwrap(),
    );
    client
        .rpc(
            "schedule.set_enabled",
            json!({"job_id":job,"enabled":false}),
        )
        .await
        .unwrap();
    step(&target, 2).await;
    assert_eq!(stop_parks(&target), parks);
    assert_eq!(stop_timers(&target), stops);
    let passes = signals(&target).retention();
    client
        .rpc("schedule.delete", json!({"job_id":job}))
        .await
        .unwrap();
    retention(&target, passes).await;
    let retired = !listed(&mut client, session).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        (stopped, retired),
        (true, true),
        "restored launch must stop and then retire"
    );
}

fn legacy_file(home: &Path, kind: &str, records: Vec<Value>) {
    let text = json!({"version":1,kind:records}).to_string();
    std::fs::write(
        home.join(format!("scheduler/{kind}.json")),
        json!({"version":1,"text":text}).to_string(),
    )
    .unwrap();
}

fn old_job(id: &str, name: String) -> Value {
    json!({"id":id,"name":name,"target":{"kind":"launch","cwd":"/tmp"},"schedule":{"every_minutes":60},"prompt":"p","enabled":false,"revision":1,"created_by":"user"})
}

fn seed_history(path: &Path, size: usize) {
    let at = "2030-01-01T00:00:00.000Z";
    legacy_file(
        path,
        "loops",
        vec![
            json!({"loop_id":"l","session_id":"s","branch_id":"main","prompt":"p","cadence":{"kind":"self_paced"},"state":"stopped","round":1,"expires_at":"2030-01-08T00:00:00.000Z","created_at":at,"settled_at":at,"stopped_reason":"x".repeat(size)}),
        ],
    );
    legacy_file(
        path,
        "runs",
        vec![
            json!({"run_id":"r","job_id":"j","window":"manual","state":"skipped","submission_id":"scheduler:r","created_at":at,"ended_at":at,"detail":"x".repeat(size)}),
        ],
    );
}

async fn assert_window(server: &dim_app_server::RunningServer, job: &str, at: &str) {
    use dim_agent_capabilities::file_storage::plugin_records::{PluginRecords, ReadRecords};
    let page = server
        .service::<PluginRecords>()
        .unwrap()
        .read(ReadRecords {
            store: "scheduler".into(),
            limit: 1,
            after: Some("window/".into()),
            at: None,
        })
        .await
        .unwrap();
    let record = &page.records[0];
    assert_eq!(record.key, format!("window/{job}"));
    assert_eq!(
        serde_json::from_str::<Value>(&record.body).unwrap(),
        json!({"job":job,"at":at})
    );
}

async fn rows(server: &dim_app_server::RunningServer) -> Vec<(String, usize)> {
    use dim_agent_capabilities::file_storage::plugin_records::{PluginRecords, ReadRecords};
    let api = server.service::<PluginRecords>().unwrap();
    let mut request = ReadRecords {
        store: "scheduler".into(),
        limit: 256,
        after: None,
        at: None,
    };
    let mut result = Vec::new();
    loop {
        let page = api.read(request.clone()).await.unwrap();
        result.extend(page.records.into_iter().map(|r| (r.key, r.body.len())));
        if page.next.is_none() {
            return result;
        }
        request.after = page.next;
        request.at = Some(page.revision);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_accepts_large_legacy_records_and_batches() {
    let home = home();
    let path = home.path();
    let db = dim_app_server::storage::SqliteStorage::open(path.join("dimcode.sqlite")).unwrap();
    db.close().await.unwrap();
    let mut jobs = vec![old_job("j", "x".repeat(2 * 1024 * 1024))];
    jobs.extend((0..65).map(|i| old_job(&format!("other{i}"), "y".repeat(1023 * 1024))));
    let document = json!({"jobs":jobs});
    drop(jobs);
    rusqlite::Connection::open(path.join("dimcode.sqlite"))
        .unwrap()
        .execute(
            "INSERT INTO settings_documents VALUES ('user/schedule',1,?1,'fixture')",
            [document.to_string()],
        )
        .unwrap();
    drop(document);
    let size = 16 * 1024 * 1024 - 512;
    seed_history(path, size);
    for _ in 0..2 {
        let server = start_store(path, None).await;
        let records = rows(&server).await;
        for (key, min) in [
            ("job/j", 2 * 1024 * 1024),
            ("loop/l", size),
            ("run/r", size),
        ] {
            assert!(
                records.iter().any(|(k, len)| k == key && *len > min),
                "{key}: {records:?}"
            );
        }
        assert_eq!(records.len(), 69);
        assert!(records.iter().map(|(_, len)| len).sum::<usize>() > 64 * 1024 * 1024);
        server.shutdown();
        server.join().await.unwrap();
    }
}

async fn import_once(pg: Option<&Path>) {
    let home = home();
    let path = home.path();
    std::fs::write(
        path.join("schedule.json"),
        json!({"jobs":[old_job("j","fixture".into())]}).to_string(),
    )
    .unwrap();
    seed_history(path, 20);
    let before = std::fs::read(path.join("scheduler/runs.json")).unwrap();
    let loops = path.join("scheduler/loops.json");
    let valid = std::fs::read(&loops).unwrap();
    std::fs::write(&loops, b"partial").unwrap();
    let server = start_store(path, pg).await;
    assert!(rows(&server).await.is_empty());
    assert_eq!(std::fs::read(&loops).unwrap(), b"partial");
    server.shutdown();
    server.join().await.unwrap();
    std::fs::write(&loops, valid).unwrap();
    let server = start_store(path, pg).await;
    let mut client = connect(&server).await;
    let records = rows(&server).await;
    assert_eq!(
        records
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>(),
        ["config", "job/j", "loop/l", "run/r"]
    );
    client
        .rpc("schedule.delete", json!({"job_id":"j"}))
        .await
        .unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        before,
        std::fs::read(path.join("scheduler/runs.json")).unwrap()
    );
    std::fs::write(path.join("scheduler/loops.json"), "bad").unwrap();
    let server = start_store(path, pg).await;
    let mut client = connect(&server).await;
    assert_eq!(
        client.rpc("schedule.list", json!({})).await.unwrap()["jobs"],
        json!([])
    );
    assert!(rows(&server).await.iter().any(|(key, _)| key == "loop/l"));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_retries_interrupted_import_without_duplicating_or_reviving_jobs() {
    import_once(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_then_unknown_commit_reconciles_before_sending_one_input() {
    let temp = home();
    let server = start_store(temp.path(), None).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, temp.path(), true).await;
    let job = save_session_job(
        &mut client,
        "retry",
        &session,
        None,
        json!({"every_minutes":60}),
    )
    .await;
    let first = stamp_of(&job_row(&mut client, &job).await, "next_window");
    lose_commit_after_busy(
        &server
            .service::<dim_agent_scheduler::ScheduleJobs>()
            .unwrap(),
    );
    advance(temp.path(), first).await;
    let runs = history(&mut client, &job, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["state"], "delivered");
    assert_eq!(scheduled_inputs(&mut client, &session).await.len(), 1);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

async fn postgres_import_then_overlapping_servers_claim_one_window(file: &Path) {
    let pg = Some(file);
    let empty = home();
    let server = start_store(empty.path(), pg).await;
    assert!(rows(&server).await.is_empty());
    server.shutdown();
    server.join().await.unwrap();
    import_once(pg).await;
    let source = home();
    let setup = start_store(source.path(), pg).await;
    let mut client = connect(&setup).await;
    let session = create_session(&mut client, source.path(), true).await;
    let job = save_session_job(
        &mut client,
        "overlap",
        &session,
        None,
        json!({"every_minutes":60}),
    )
    .await;
    let due = stamp_of(&job_row(&mut client, &job).await, "next_window");
    drop(client);
    setup.shutdown();
    setup.join().await.unwrap();

    let a = home();
    let b = home();
    let first = start_store(a.path(), pg).await;
    let mut client = connect(&first).await;
    let second = start_store(b.path(), pg).await;
    let mut other = connect(&second).await;
    assert_eq!(
        stamp_of(&job_row(&mut other, &job).await, "next_window"),
        due
    );
    tokio::join!(advance(a.path(), due), advance(b.path(), due));
    let delivered = tokio::select! {
        runs=history(&mut client,&job, 1)=>runs,
        runs=history(&mut other,&job, 1)=>runs,
    };
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["state"], "delivered");
    assert_window(&first, &job, delivered[0]["window"].as_str().unwrap()).await;
    let stored = rows(&first).await;
    assert_eq!(
        stored
            .iter()
            .filter(|(k, _)| k.starts_with("window/"))
            .count(),
        1
    );
    assert_eq!(
        stored.iter().filter(|(k, _)| k.starts_with("run/")).count(),
        1
    );
    drop(client);
    drop(other);
    first.shutdown();
    second.shutdown();
    first.join().await.unwrap();
    second.join().await.unwrap();
    let c = home();
    clock(c.path()).advance_to(due + SignedDuration::from_secs(10));
    let restored = start_store(c.path(), pg).await;
    let mut client = connect(&restored).await;
    let runs = history(&mut client, &job, 1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["state"], "delivered");
    assert_eq!(scheduled_inputs(&mut client, &session).await.len(), 1);
    client
        .rpc("schedule.delete", json!({"job_id":job}))
        .await
        .unwrap();
    let peer_home = home();
    let peer = start_store(peer_home.path(), pg).await;
    let loops = peer.service::<dim_agent_scheduler::Loops>().unwrap();
    let release = hold_loop_input(
        &restored
            .service::<dim_agent_scheduler::ScheduleJobs>()
            .unwrap(),
    );
    let created = client
        .rpc(
            "session.loop.start",
            json!({"sessionId":session,"prompt":"test handoff"}),
        )
        .await
        .unwrap();
    let id = created["loop"]["loopId"].as_str().unwrap();
    clock(c.path()).advance(SignedDuration::from_secs(2));
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if loops
                .list(&session, "main")
                .await
                .unwrap()
                .iter()
                .any(|record| record.loop_id == id && record.delivering_round == Some(1))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        loops.next(&session, id, 600).await.unwrap_err().code(),
        "schedule_conflict"
    );
    assert!(
        loops
            .list(&session, "main")
            .await
            .unwrap()
            .iter()
            .any(|record| record.loop_id == id && record.delivering_round == Some(1))
    );
    assert!(loops.stop(&session, id).await.unwrap().1);
    release.notify_one();
    peer.shutdown();
    peer.join().await.unwrap();
    drop(client);
    restored.shutdown();
    restored.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_rejects_a_one_time_schedule_that_serializes_to_a_negative_utc_year() {
    let temp = home();
    let path = temp.path();
    let mut job = old_job("j", "one time".into());
    job["schedule"] = json!({"at":"0000-01-01T00:00:00+01:00"});
    std::fs::write(
        path.join("schedule.json"),
        json!({"jobs":[job]}).to_string(),
    )
    .unwrap();
    seed_history(path, 1);
    let server = start_store(path, None).await;
    assert!(rows(&server).await.is_empty());
    let mut client = connect(&server).await;
    let error = client.rpc("schedule.list", json!({})).await.unwrap_err();
    assert_eq!(dim_client::app_error(&error), Some("service_unavailable"));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trimming_runs_preserves_the_latest_legacy_window_until_the_job_is_deleted() {
    let temp = home();
    let path = temp.path();
    let mut job = old_job("j", "one time".into());
    let window = "2020-01-01T00:00:00.000Z";
    job["schedule"] = json!({"at":window});
    std::fs::write(
        path.join("schedule.json"),
        json!({"jobs":[job]}).to_string(),
    )
    .unwrap();
    let old:Vec<_>=(0..102).map(|i|{
        let at=format!("2020-01-01T00:{:02}:{:02}.000Z",i/60,i%60);
        json!({"run_id":format!("r{i}"),"job_id":"j","window":if i<2{window}else{"manual"},"state":"missed","submission_id":format!("scheduler:r{i}"),"created_at":at,"ended_at":at,"detail":"missed"})
    }).collect();
    legacy_file(path, "runs", old);
    let server = start_store(path, None).await;
    retention(path, 0).await;
    let entries = rows(&server).await;
    assert_eq!(
        entries
            .iter()
            .filter(|(k, _)| k.starts_with("run/"))
            .count(),
        100
    );
    assert!(!entries.iter().any(|(k, _)| k == "run/r0" || k == "run/r1"));
    assert_window(&server, "j", window).await;
    server.shutdown();
    server.join().await.unwrap();
    let server = start_store(path, None).await;
    let mut client = connect(&server).await;
    client
        .rpc("schedule.set_enabled", json!({"job_id":"j","enabled":true}))
        .await
        .unwrap();
    step(path, 2).await;
    assert_eq!(job_row(&mut client, "j").await["enabled"], false);
    assert_window(&server, "j", window).await;
    let entries = rows(&server).await;
    assert_eq!(
        entries
            .iter()
            .filter(|(k, _)| k.starts_with("run/"))
            .count(),
        100
    );
    assert!(
        stored_runs(path)
            .iter()
            .all(|row| row["window"] == "manual")
    );
    client
        .rpc("schedule.delete", json!({"job_id":"j"}))
        .await
        .unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let server = start_store(path, None).await;
    let mut client = connect(&server).await;
    assert_eq!(
        client.rpc("schedule.list", json!({})).await.unwrap()["jobs"],
        json!([])
    );
    assert!(
        !rows(&server)
            .await
            .iter()
            .any(|(key, _)| key.starts_with("window/"))
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_ids_survive_import_and_two_windows_across_restart() {
    let temp = home();
    let path = temp.path();
    let server = start_store(path, None).await;
    let mut client = connect(&server).await;
    let ids = [
        "a".repeat(224),
        "b".repeat(225),
        "c".repeat(252),
        "d".repeat(253),
        "with\0nul".into(),
        "with/slash".into(),
        "short".into(),
    ];
    let mut jobs = Vec::new();
    let mut runs = Vec::new();
    let mut loops = Vec::new();
    let at = clock(path)
        .now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    for id in &ids {
        let session = create_session(&mut client, path, true).await;
        jobs.push(json!({"id":id,"name":"legacy","target":{"kind":"session","session_id":session,"branch_id":"main"},"schedule":{"every_minutes":60},"prompt":"check","enabled":true,"enabled_at":at,"revision":1,"created_by":"user"}));
        runs.push(json!({"run_id":id,"job_id":id,"window":"manual","state":"skipped","submission_id":format!("scheduler:{id}"),"created_at":at,"ended_at":at,"detail":"legacy"}));
        loops.push(json!({"loop_id":id,"session_id":session,"branch_id":"main","prompt":"p","cadence":{"kind":"self_paced"},"state":"waiting","round":2,"expires_at":"2099-01-08T00:00:00.000Z","created_at":at}));
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    legacy_jobs(path, json!({"jobs":jobs}));
    legacy_file(path, "runs", runs);
    legacy_file(path, "loops", loops);
    for count in [1, 2] {
        let server = start_store(path, None).await;
        let mut client = connect(&server).await;
        let due = stamp_of(&job_row(&mut client, "short").await, "next_window");
        advance(path, due).await;
        let listed = client.rpc("loop.list", json!({})).await.unwrap();
        for id in &ids {
            assert!(
                listed["loops"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["loopId"] == id.as_str()),
                "{listed}"
            );
            let history = history(&mut client, id, count + 1).await;
            assert_eq!(history.len(), count + 1);
            assert!(history.iter().any(|run| run["run_id"] == id.as_str()));
            assert!(
                history
                    .iter()
                    .any(|run| run["state"] == "delivered" && stamp_of(run, "window") == due),
                "{history:?}"
            );
        }
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
    }
}

async fn postgres_schema() -> (tokio_postgres::Client, String, tempfile::TempPath) {
    let base =
        std::fs::read_to_string(std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").unwrap()).unwrap();
    let (db, connection) = tokio_postgres::connect(base.trim(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let schema = format!("scheduler_{}", uuid::Uuid::new_v4().simple());
    db.batch_execute(&format!(
        "CREATE SCHEMA {schema}; SET search_path TO {schema}"
    ))
    .await
    .unwrap();
    let mut url = url::Url::parse(base.trim()).unwrap();
    url.query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));
    let file = tempfile::NamedTempFile::new().unwrap().into_temp_path();
    std::fs::write(&file, url.as_str()).unwrap();
    (db, schema, file)
}

async fn claim_time(db: &tokio_postgres::Client, id: &str) -> Timestamp {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let row = db
                .query_one(
                    "SELECT body FROM plugin_records WHERE store='scheduler' AND key=$1",
                    &[&format!("loop/{id}")],
                )
                .await
                .unwrap();
            let record: Value = serde_json::from_str(row.get(0)).unwrap();
            if !record["claim"].is_null() {
                return stamp_of(&record["claim"], "at");
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_handoff_keeps_an_unresolved_round_after_the_grace_period() {
    let a = home();
    let b = home();
    let (db, schema, file) = postgres_schema().await;
    let first = start_store(a.path(), Some(&file)).await;
    let second = start_store(b.path(), Some(&file)).await;
    let mut client = connect(&first).await;
    let session = create_session(&mut client, a.path(), true).await;
    let jobs = first
        .service::<dim_agent_scheduler::ScheduleJobs>()
        .unwrap();
    let loops = first.service::<dim_agent_scheduler::Loops>().unwrap();
    let peer = second.service::<dim_agent_scheduler::Loops>().unwrap();
    let mut ids = Vec::new();
    for delay in [60, 120] {
        let reply = client
            .rpc(
                "session.loop.start",
                json!({"sessionId":session,"prompt":"check"}),
            )
            .await
            .unwrap();
        let id = reply["loop"]["loopId"].as_str().unwrap().to_owned();
        loops.next(&session, &id, delay).await.unwrap();
        ids.push(id);
    }
    let release_first = hold_loop_input(&jobs);
    let release_second = hold_loop_input(&jobs);
    let owner = clock(a.path());
    owner.advance(SignedDuration::from_secs(180));
    let earlier = claim_time(&db, &ids[0]).await;
    owner.advance(SignedDuration::from_secs(301));
    release_first.notify_one();
    let later = claim_time(&db, &ids[1]).await;
    clock(b.path()).advance_to(owner.now() + SignedDuration::from_secs(301));
    let pending = peer.list(&session, "main").await.unwrap();
    let result = peer.next(&session, &ids[1], 600).await;
    let after = peer.list(&session, "main").await.unwrap();
    release_second.notify_one();
    assert!(
        later >= earlier + SignedDuration::from_secs(300),
        "{earlier} then {later}, next: {result:?}"
    );
    assert_eq!(result.unwrap_err().code(), "schedule_conflict");
    let round = |records: &[dim_agent_scheduler::Loop]| {
        records
            .iter()
            .find(|r| r.loop_id == ids[1])
            .unwrap()
            .delivering_round
    };
    assert!(round(&pending).is_some());
    assert_eq!(round(&after), round(&pending));
    drop(client);
    first.shutdown();
    second.shutdown();
    first.join().await.unwrap();
    second.join().await.unwrap();
    db.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_blocked_refresh_does_not_turn_a_due_window_into_a_miss() {
    let temp = home();
    let path = temp.path();
    let (mut db, schema, file) = postgres_schema().await;
    let server = start_store(path, Some(&file)).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, path, true).await;
    let job = save_session_job(
        &mut client,
        "on time",
        &session,
        None,
        json!({"every_minutes":60}),
    )
    .await;
    let due = stamp_of(&job_row(&mut client, &job).await, "next_window");
    let jobs = server
        .service::<dim_agent_scheduler::ScheduleJobs>()
        .unwrap();
    let loops = server.service::<dim_agent_scheduler::Loops>().unwrap();
    let ticks = signals(path);
    step(path, 14 - ticks.ticks() % 15).await;
    let tx = db.transaction().await.unwrap();
    tx.batch_execute("LOCK TABLE plugin_records IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let before = record_calls(&jobs);
    clock(path).advance_to(due);
    tokio::time::timeout(Duration::from_secs(10), async {
        while record_calls(&jobs) == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let (cached, listing, writing) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(2), job_row(&mut client, &job)),
        tokio::time::timeout(Duration::from_secs(9), loops.list(&session, "main")),
        tokio::time::timeout(Duration::from_secs(9), async {
            while record_calls(&jobs) < before + 3 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    );
    clock(path).advance(SignedDuration::from_secs(61));
    tx.commit().await.unwrap();
    let runs = history(&mut client, &job, 1).await;
    assert_eq!(runs[0]["state"], "delivered", "{runs:?}");
    assert_eq!(scheduled_inputs(&mut client, &session).await.len(), 1);
    writing.unwrap();
    assert_eq!(cached.unwrap()["id"], job);
    assert_eq!(listing.unwrap().unwrap_err().code(), "storage");
    db.batch_execute("UPDATE plugin_records SET revision=revision+1,
        body=CASE WHEN key LIKE 'job/%' THEN jsonb_set(body::jsonb,'{name}','\"updated\"')::text ELSE body END
        WHERE store='scheduler' AND (key='' OR key LIKE 'job/%')").await.unwrap();
    loops.list(&session, "main").await.unwrap();
    assert_eq!(job_row(&mut client, &job).await["name"], "updated");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    db.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

async fn expired_launch(path: &Path, client: &mut Client) -> (String, Value) {
    retention(path, 0).await;
    let passes = signals(path).retention();
    let saved = client
        .rpc(
            "schedule.save",
            json!({"job":{
                "name":"retire", "prompt":"test", "schedule":{"every_minutes":1440},
                "target":{"kind":"launch","cwd":path,"max_run_minutes":5}
            }}),
        )
        .await
        .unwrap();
    let job = saved["job"]["id"].as_str().unwrap();
    client
        .rpc("schedule.run_now", json!({"job_id":job}))
        .await
        .unwrap();
    let run = history(client, job, 1).await.remove(0);
    assert_eq!(run["state"], "delivered");
    assert_eq!(run["session_origin"], "launch");
    client
        .rpc(
            "session.idle",
            json!({"sessionId":run["session_id"],"branchId":"main"}),
        )
        .await
        .unwrap();
    retention(path, passes + 1).await;
    advance(
        path,
        stamp_of(&run, "deadline_at") + SignedDuration::from_secs(1),
    )
    .await;
    stop_ended(path, 0).await;
    (job.to_owned(), run)
}

enum First {
    Reference,
    Deletion,
}

async fn retention_race(postgres: Option<&Path>, first: First) {
    let a = home();
    let b = home();
    let path = a.path();
    let server = start_store(path, postgres).await;
    let mut client = connect(&server).await;
    let (job, run) = expired_launch(path, &mut client).await;
    let session = run["session_id"].as_str().unwrap();
    let peer = if postgres.is_some() {
        let peer = start_store(b.path(), postgres).await;
        retention(b.path(), 0).await;
        Some(peer)
    } else {
        None
    };
    let writer = peer.as_ref().unwrap_or(&server);
    let mut other = connect(writer).await;
    let hold = holds(path).hold_next_retention();
    let before = signals(path).retention();
    client
        .rpc("schedule.delete", json!({"job_id":job}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), hold.decision.notified())
        .await
        .unwrap();
    refresh(writer).await;
    if matches!(first, First::Deletion) {
        hold.resume.notify_one();
        tokio::time::timeout(Duration::from_secs(30), hold.delete.notified())
            .await
            .unwrap();
    }
    let saved = other
        .rpc(
            "schedule.save",
            json!({"job":{
                "name":"reference","prompt":"keep","schedule":{"every_minutes":60},
                "target":{"kind":"session","session_id":session,"branch_id":"main"}
            }}),
        )
        .await;
    let marker = format!("delete/{session}");
    let pending = rows(&server).await.iter().any(|(key, _)| key == &marker);
    if pending && postgres.is_some() {
        step(b.path(), 60).await;
        assert!(history(&mut other, &job, 0).await.is_empty());
        assert!(!listed(&mut other, session).await);
    }
    hold.resume.notify_one();
    retention(path, before).await;
    let remaining = history(&mut client, &job, 0).await;
    match first {
        First::Reference => {
            let saved = saved.unwrap();
            assert!(
                listed(&mut client, session).await,
                "retention deleted a referenced Session"
            );
            assert_eq!(remaining.as_slice(), std::slice::from_ref(&run));
            assert!(!pending);
            let id = saved["job"]["id"].as_str().unwrap();
            let due = stamp_of(&job_row(&mut client, id).await, "next_window");
            advance(path, due).await;
            let delivered = history(&mut client, id, 1).await;
            assert_eq!(delivered[0]["state"], "delivered");
            assert!(
                scheduled_inputs(&mut client, session)
                    .await
                    .iter()
                    .any(|input| input["data"]["submission_id"] == delivered[0]["submission_id"])
            );
        }
        First::Deletion => {
            let error = saved.unwrap_err();
            assert_eq!(
                dim_client::app_error(&error),
                Some("schedule_conflict"),
                "{error}"
            );
            assert!(error.to_string().contains("being deleted"), "{error}");
            assert!(pending);
            assert!(!listed(&mut client, session).await);
            assert!(remaining.is_empty());
        }
    }
    assert!(
        !rows(&server)
            .await
            .iter()
            .any(|(key, _)| key.starts_with("delete/"))
    );
    drop(other);
    drop(client);
    if let Some(peer) = peer {
        peer.shutdown();
        peer.join().await.unwrap();
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn postgres_retention_race(first: First) {
    let (db, schema, file) = postgres_schema().await;
    retention_race(Some(&file), first).await;
    db.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_retention_preserves_a_new_reference_on_another_server() {
    postgres_retention_race(First::Reference).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_retention_blocks_a_new_reference_on_another_server() {
    postgres_retention_race(First::Deletion).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_retention_preserves_a_new_reference() {
    retention_race(None, First::Reference).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_retention_blocks_a_new_reference() {
    retention_race(None, First::Deletion).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_retention_discards_an_empty_legacy_session_id_before_restart() {
    let temp = home();
    let path = temp.path();
    let job = old_job("normal", "keep".into());
    std::fs::write(
        path.join("schedule.json"),
        json!({"jobs":[job]}).to_string(),
    )
    .unwrap();
    let mut run = super::legacy_delivery_record("expired", "removed", "completed");
    run["session_origin"] = json!("launch");
    run["session_id"] = json!("");
    legacy_file(path, "runs", vec![run]);
    let server = start_store(path, None).await;
    retention(path, 0).await;
    server.shutdown();
    server.join().await.unwrap();

    let server = start_store(path, None).await;
    let mut client = connect(&server).await;
    assert_eq!(job_row(&mut client, "normal").await["name"], "keep");
    assert!(history(&mut client, "removed", 0).await.is_empty());
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_retention_retries_a_failed_deletion_after_restart() {
    let a = home();
    let path = a.path();
    let server = start_store(path, None).await;
    let mut client = connect(&server).await;
    let (job, run) = expired_launch(path, &mut client).await;
    let session = run["session_id"].as_str().unwrap();
    let mut reuse = super::legacy_delivery_record("reuse", &job, "completed");
    reuse["session_id"] = json!(session);
    edit_runs(path, |runs| runs.push(reuse));
    refresh(&server).await;
    assert_eq!(history(&mut client, &job, 2).await.len(), 2);
    let db = rusqlite::Connection::open(path.join("dimcode.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_delete BEFORE DELETE ON agent_sessions BEGIN SELECT RAISE(ABORT,'delete failed'); END").unwrap();
    let before = signals(path).retention();
    client
        .rpc("schedule.delete", json!({"job_id":job}))
        .await
        .unwrap();
    retention(path, before).await;
    assert_eq!(
        history(&mut client, &job, 0).await.as_slice(),
        std::slice::from_ref(&run)
    );
    let body: String = db
        .query_row(
            "SELECT body FROM plugin_records WHERE store='scheduler' AND key=?1",
            [format!("delete/{session}")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(serde_json::from_str::<String>(&body).unwrap(), session);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    db.execute_batch("DROP TRIGGER fail_delete").unwrap();
    drop(db);
    let before = signals(path).retention();
    let server = start_store(path, None).await;
    retention(path, before).await;
    let mut client = connect(&server).await;
    assert!(!listed(&mut client, session).await);
    assert!(history(&mut client, &job, 0).await.is_empty());
    assert!(
        !rows(&server)
            .await
            .iter()
            .any(|(key, _)| key.starts_with("delete/"))
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
