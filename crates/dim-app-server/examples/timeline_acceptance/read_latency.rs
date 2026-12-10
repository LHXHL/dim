use super::*;

const SESSIONS: usize = 100;
const POINT_READS: usize = 1_000;
const WARMUP_READS: usize = 50;
const SEQUENTIAL_ROUNDS: usize = 3;
const SEED: u64 = 0x2404_2026_1207;
const INTERPRETER: &str = "dim/context-projection/v1";

struct Sample {
    millis: f64,
    read_bytes: u64,
    cpu_millis: Option<f64>,
}

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn timed(read_bytes: u64, cpu: Option<(Duration, Duration)>, millis: f64) -> Sample {
    Sample {
        millis,
        read_bytes,
        cpu_millis: cpu.map(|(start, end)| (end - start).as_secs_f64() * 1000.),
    }
}

fn summarize(kind: &str, group: &str, samples: &[Sample]) -> serde_json::Value {
    let mut millis: Vec<f64> = samples.iter().map(|sample| sample.millis).collect();
    let read_bytes: u64 = samples.iter().map(|sample| sample.read_bytes).sum();
    let cpu_millis: f64 = samples.iter().filter_map(|sample| sample.cpu_millis).sum();
    let timed = samples
        .iter()
        .filter(|sample| sample.cpu_millis.is_some())
        .count();
    let mean = millis.iter().sum::<f64>() / samples.len() as f64;
    serde_json::json!({
        "scenario": "read-latency", "kind": kind, "group": group,
        "n": samples.len(),
        "p50Ms": quantile(&mut millis, 0.5), "p99Ms": quantile(&mut millis, 0.99),
        "meanMs": mean, "readBytes": read_bytes,
        "readBytesPerRead": read_bytes as f64 / samples.len() as f64,
        "decompressCpuMs": serde_json::Value::Null,
        "readCpuMs": (timed == samples.len()).then_some(cpu_millis),
    })
}

async fn point(
    store: &SqliteTimelineStore,
    key: &TimelineKey,
    sequence: u64,
) -> std::result::Result<Sample, Error> {
    durable_vfs::take_read_bytes();
    let cpu = durable_vfs::thread_cpu();
    let start = Instant::now();
    let records =
        dim_agent_runtime::testing::store_records(store, key, sequence..=sequence).await?;
    let millis = start.elapsed().as_secs_f64() * 1000.;
    let read_bytes = durable_vfs::take_read_bytes();
    assert_eq!(records.len(), 1, "one sequence reads one event");
    Ok(timed(
        read_bytes,
        cpu.and_then(|start| durable_vfs::thread_cpu().map(|end| (start, end))),
        millis,
    ))
}

pub(super) async fn run(path: PathBuf, group: String) -> std::result::Result<(), Error> {
    durable_vfs::install_read_tracking();
    let db = SqliteStorage::open(path)?;
    let store = SqliteTimelineStore::new(db.clone());
    let mut heads = Vec::with_capacity(SESSIONS);
    for index in 0..SESSIONS {
        heads.push(store.head(&key(&format!("replay-{index}"))).await?);
    }
    let mut state = SEED;
    let mut points = Vec::with_capacity(POINT_READS);
    for _ in 0..POINT_READS {
        let session = (next(&mut state) % SESSIONS as u64) as usize;
        let sequence = 1 + next(&mut state) % heads[session];
        points.push((session, sequence));
    }
    for (session, sequence) in points.iter().take(WARMUP_READS) {
        point(
            store.as_ref(),
            &key(&format!("replay-{session}")),
            *sequence,
        )
        .await?;
    }
    let mut samples = Vec::with_capacity(POINT_READS);
    for (session, sequence) in &points {
        samples.push(
            point(
                store.as_ref(),
                &key(&format!("replay-{session}")),
                *sequence,
            )
            .await?,
        );
    }
    println!("{}", summarize("point", &group, &samples));

    let mut samples = Vec::with_capacity(SESSIONS * SEQUENTIAL_ROUNDS);
    let mut events = 0;
    for _ in 0..SEQUENTIAL_ROUNDS {
        for index in 0..SESSIONS {
            let key = key(&format!("replay-{index}"));
            durable_vfs::take_read_bytes();
            let cpu = durable_vfs::thread_cpu();
            let start = Instant::now();
            let head = store.head(&key).await?;
            let records =
                dim_agent_runtime::testing::store_records(store.as_ref(), &key, 1..=head).await?;
            let millis = start.elapsed().as_secs_f64() * 1000.;
            let read_bytes = durable_vfs::take_read_bytes();
            let cpu = cpu.and_then(|start| durable_vfs::thread_cpu().map(|end| (start, end)));
            assert_eq!(records.len() as u64, head, "one Session reads its history");
            events += records.len();
            samples.push(timed(read_bytes, cpu, millis));
        }
    }
    let mut line = summarize("sequential", &group, &samples);
    line["logicalEvents"] = serde_json::json!(events);
    line["readBytesPerEvent"] =
        serde_json::json!(line["readBytes"].as_u64().unwrap_or_default() as f64 / events as f64);
    println!("{line}");

    let mut samples = Vec::with_capacity(SESSIONS);
    let mut hits = 0;
    for (index, head) in heads.iter().enumerate() {
        let key = key(&format!("replay-{index}"));
        durable_vfs::take_read_bytes();
        let cpu = durable_vfs::thread_cpu();
        let start = Instant::now();
        let snapshot = store.latest_snapshot(&key, *head, INTERPRETER).await?;
        let millis = start.elapsed().as_secs_f64() * 1000.;
        let read_bytes = durable_vfs::take_read_bytes();
        let cpu = cpu.and_then(|start| durable_vfs::thread_cpu().map(|end| (start, end)));
        hits += usize::from(snapshot.is_some());
        samples.push(timed(read_bytes, cpu, millis));
    }
    let mut line = summarize("anchor-snapshot", &group, &samples);
    line["hits"] = serde_json::json!(hits);
    println!("{line}");

    let mut samples = Vec::with_capacity(SESSIONS);
    let mut hits = 0;
    for index in 0..SESSIONS {
        let key = key(&format!("replay-{index}"));
        durable_vfs::take_read_bytes();
        let cpu = durable_vfs::thread_cpu();
        let start = Instant::now();
        let trace = store.trace(&key, 3).await?;
        let millis = start.elapsed().as_secs_f64() * 1000.;
        let read_bytes = durable_vfs::take_read_bytes();
        let cpu = cpu.and_then(|start| durable_vfs::thread_cpu().map(|end| (start, end)));
        hits += usize::from(trace.is_some());
        samples.push(timed(read_bytes, cpu, millis));
    }
    let mut line = summarize("anchor-trace", &group, &samples);
    line["hits"] = serde_json::json!(hits);
    println!("{line}");

    store.close().await?;
    db.close().await?;
    Ok(())
}
