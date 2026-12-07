//! The stored shape the writer keeps for output deltas: one physical write per output row per
//! round, split boundaries identical to one round per delta, the first text insert without a
//! delete, and no ghost text candidates after an overwrite or a row delete.

use super::*;
use dim_agent_runtime::{
    QueryFilter, QueryOutput, QueryPage, QuerySelect, QuerySpec, TimelineReadScope,
    TimelineReadSegment,
};
use dim_app_server::storage::initialize_session_text_index;
use std::num::NonZeroU64;

const REQUEST: &str = "request";

/// One `step/text` delta stamped at `create_at`, on `request`.
fn delta(sequence: u64, request: &str, text: &str, create_at: u64) -> StoredEvent {
    delta_with_id(
        sequence,
        request,
        text,
        create_at,
        &format!("event-{sequence}"),
    )
}

/// One `step/text` delta with a chosen event id, for a Session whose lines reuse the same
/// sequence numbers.
fn delta_with_id(
    sequence: u64,
    request: &str,
    text: &str,
    create_at: u64,
    id: &str,
) -> StoredEvent {
    let mut entry = record(
        sequence,
        EventKind::Text(DeltaData {
            turn_id: "turn".into(),
            request_id: request.into(),
            delta: text.into(),
        }),
    );
    let event = Arc::make_mut(&mut entry.event);
    event.create_at = create_at;
    event.id = id.into();
    entry
}

/// The trigram expression a `MATCH` over the text index needs: `detail=none` rejects plain
/// phrases, so each three-character window is its own quoted term.
fn grams(term: &str) -> String {
    term.as_bytes()
        .windows(3)
        .map(|gram| format!("\"{}\"", std::str::from_utf8(gram).unwrap()))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn text_matches(connection: &Connection, term: &str) -> i64 {
    connection
        .query_row(
            "SELECT count(*) FROM timeline_text_fts WHERE timeline_text_fts MATCH ?1",
            [grams(term)],
            |row| row.get(0),
        )
        .unwrap()
}

/// One `step/thinking` delta stamped at `create_at`, on `request`.
fn thinking(sequence: u64, request: &str, text: &str, create_at: u64) -> StoredEvent {
    let mut entry = record(
        sequence,
        EventKind::Thinking(DeltaData {
            turn_id: "turn".into(),
            request_id: request.into(),
            delta: text.into(),
        }),
    );
    Arc::make_mut(&mut entry.event).create_at = create_at;
    entry
}

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    events: Vec<EventRow>,
    identities: Vec<(String, i64, i64)>,
    texts: Vec<(i64, i64, String, String)>,
    tails: Vec<(String, String)>,
    sequence: i64,
    preview: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct EventRow {
    sequence: i64,
    last_sequence: i64,
    kind: String,
    body: String,
}

fn event_rows(connection: &Connection, session: &str, branch: &str) -> Vec<EventRow> {
    connection
        .prepare(
            "SELECT sequence, last_sequence, kind, body FROM timeline_events \
             WHERE session_id = ?1 AND branch_id = ?2 ORDER BY sequence",
        )
        .unwrap()
        .query_map(params![session, branch], |row| {
            Ok(EventRow {
                sequence: row.get(0)?,
                last_sequence: row.get(1)?,
                kind: row.get(2)?,
                body: row.get(3)?,
            })
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn identity_rows(connection: &Connection, session: &str) -> Vec<(String, i64, i64)> {
    connection
        .prepare(
            "SELECT event_id, physical_sequence, logical_sequence FROM timeline_output_ids \
             WHERE session_id = ?1 ORDER BY logical_sequence",
        )
        .unwrap()
        .query_map([session], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn text_rows(
    connection: &Connection,
    session: &str,
    branch: &str,
) -> Vec<(i64, i64, String, String)> {
    connection
        .prepare(
            "SELECT sequence, physical_sequence, property, partition_key FROM timeline_text \
             WHERE session_id = ?1 AND branch_id = ?2 ORDER BY sequence, property",
        )
        .unwrap()
        .query_map(params![session, branch], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn tail_rows(connection: &Connection, session: &str) -> Vec<(String, String)> {
    connection
        .prepare(
            "SELECT request_id, tail FROM timeline_text_tails WHERE session_id = ?1 \
             ORDER BY request_id",
        )
        .unwrap()
        .query_map([session], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

/// Counts every write of `timeline_events`, keyed by the row it wrote. The store's own
/// statements fire these triggers: a trigger is a schema object of the file, not of the
/// connection that created it.
fn count_event_writes(connection: &Connection) {
    connection
        .execute_batch(
            "CREATE TABLE event_writes (
                 branch TEXT NOT NULL,
                 sequence INTEGER NOT NULL,
                 writes INTEGER NOT NULL,
                 PRIMARY KEY (branch, sequence));
             CREATE TRIGGER event_writes_insert AFTER INSERT ON timeline_events BEGIN
                 INSERT INTO event_writes VALUES (new.branch_id, new.sequence, 1)
                 ON CONFLICT(branch, sequence) DO UPDATE SET writes = writes + 1;
             END;
             CREATE TRIGGER event_writes_update AFTER UPDATE ON timeline_events BEGIN
                 INSERT INTO event_writes VALUES (new.branch_id, new.sequence, 1)
                 ON CONFLICT(branch, sequence) DO UPDATE SET writes = writes + 1;
             END;",
        )
        .unwrap();
}

fn event_writes(connection: &Connection) -> Vec<(i64, i64)> {
    connection
        .prepare("SELECT sequence, writes FROM event_writes ORDER BY sequence")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn read_scope(session: &str, through: u64) -> TimelineReadScope {
    TimelineReadScope {
        key: key(session, "main"),
        through,
        segments: vec![TimelineReadSegment {
            branch_id: "main".into(),
            from: 1,
            through,
            stored_through: through,
            tail: vec![],
        }],
    }
}

fn page(limit: u64) -> QueryPage {
    QueryPage {
        limit: NonZeroU64::new(limit).unwrap(),
        after: None,
    }
}

/// How many streams of `session` the text candidate for `term` reaches.
async fn candidate_streams(
    store: &SqliteTimelineStore,
    session: &str,
    through: u64,
    term: &str,
) -> usize {
    let query = QuerySpec {
        filter: Some(QueryFilter::TextCandidate {
            field: "data.delta".into(),
            partition_by: vec!["kind".into(), "data.request_id".into()],
            terms: vec![term.into()],
        }),
        select: QuerySelect::Fields {
            fields: vec!["position.sequence".into(), "id".into()],
        },
        group_by: vec![],
        pick: None,
        order_by: vec![],
    };
    let reply = store
        .query(&read_scope(session, through), &query, Some(&page(1000)))
        .await
        .unwrap();
    let QueryOutput::Rows { rows } = reply.result else {
        panic!("a text candidate query returns rows");
    };
    rows.len()
}

/// Multi-frame `step/text` and `step/thinking` rounds whose encoded rows stay well under the
/// 4096-byte split, so one round covers several deltas of one physical row.
#[tokio::test]
async fn same_round_output_deltas_write_each_physical_row_once() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("writes", &SessionConfig::default())
        .await
        .unwrap();
    let connection = Connection::open(&database.0).unwrap();
    count_event_writes(&connection);
    let mut records = Vec::new();
    for sequence in 1..=40u64 {
        records.push(delta(
            sequence,
            REQUEST,
            &format!("text-{sequence:02}-{} ", "a".repeat(90)),
            1_000,
        ));
    }
    for sequence in 41..=60u64 {
        records.push(thinking(
            sequence,
            REQUEST,
            &format!("thinking-{sequence:02}-{} ", "b".repeat(90)),
            1_000,
        ));
    }
    append(&store, key("writes", "main"), records)
        .await
        .unwrap();

    let writes = event_writes(&connection);
    assert!(
        writes.len() >= 2 && writes.len() <= 10,
        "20 delta-wide text and thinking frames coalesce into a few physical rows: {writes:?}"
    );
    let rewritten: Vec<&(i64, i64)> = writes.iter().filter(|(_, writes)| *writes != 1).collect();
    assert!(
        rewritten.is_empty(),
        "each physical output row of the round is written once, rewrites: {rewritten:?} of {writes:?}"
    );
    store.close().await.unwrap();
    db.close().await.unwrap();
}

/// The same record script written as one round and as one round per delta: a single-delta
/// round is what every delta did before the round cache, so the two stored shapes have to be
/// identical, byte for byte, across both split conditions.
async fn split_run(
    per_frame: bool,
) -> (
    Vec<EventRow>,
    Vec<(String, i64, i64)>,
    Vec<(i64, i64, String, String)>,
    usize,
) {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("split", &SessionConfig::default())
        .await
        .unwrap();
    if per_frame {
        for entry in split_script() {
            append(&store, key("split", "main"), vec![entry])
                .await
                .unwrap();
        }
    } else {
        append(&store, key("split", "main"), split_script())
            .await
            .unwrap();
    }
    let streams = candidate_streams(&store, "split", 45, "crossboundary").await;
    store.close().await.unwrap();
    db.close().await.unwrap();
    let connection = Connection::open(&database.0).unwrap();
    let run = (
        event_rows(&connection, "split", "main"),
        identity_rows(&connection, "split"),
        text_rows(&connection, "split", "main"),
        streams,
    );
    drop(connection);
    run
}

/// 45 deltas of about 200 bytes on one request: the encoded row passes 4096 bytes part way,
/// two deltas spell one word across a split, and a 1500 ms gap starts a row on the time rule.
fn split_script() -> Vec<StoredEvent> {
    let mut records = Vec::new();
    let mut create_at = 1_000;
    for sequence in 1..=45u64 {
        if sequence == 31 {
            create_at += 1_500;
        }
        let text = match sequence {
            10 => "prefix-cross".to_owned(),
            11 => "boundary-token ".to_owned(),
            _ => format!("chunk-{sequence:02}-{} ", "c".repeat(188)),
        };
        records.push(delta(sequence, REQUEST, &text, create_at));
        create_at += 10;
    }
    records
}

#[tokio::test]
async fn a_coalesced_round_splits_output_rows_exactly_like_one_round_per_delta() {
    let (coalesced, coalesced_ids, coalesced_text, coalesced_streams) = split_run(false).await;
    let (per_frame, per_frame_ids, per_frame_text, per_frame_streams) = split_run(true).await;

    assert_eq!(
        coalesced, per_frame,
        "a coalesced round stores the same rows, sequences and bodies as one round per delta"
    );
    assert_eq!(coalesced_ids, per_frame_ids);
    assert_eq!(coalesced_text, per_frame_text);
    assert!(
        coalesced_streams >= 1 && per_frame_streams >= 1,
        "the cross-delta word matches in both shapes, coalesced: {coalesced_streams}, per frame: {per_frame_streams}"
    );
    assert_eq!(
        coalesced_streams, per_frame_streams,
        "the cross-delta word reaches the same streams"
    );

    let rows: Vec<&EventRow> = coalesced
        .iter()
        .filter(|row| row.kind == "step/text")
        .collect();
    assert!(
        rows.len() >= 3,
        "45 deltas of about 200 bytes need at least three 4096-byte rows: {}",
        rows.len()
    );
    assert!(
        rows.iter().any(|row| row.body.len() >= 3_800),
        "one row fills the encoded 4096-byte window before the size rule splits it: {:?}",
        rows.iter().map(|row| row.body.len()).collect::<Vec<_>>()
    );
    assert!(
        rows.iter().any(|row| row.sequence == 31),
        "the 1500 ms gap starts a physical row at the delta that carries it: {:?}",
        rows.iter()
            .map(|row| (row.sequence, row.last_sequence))
            .collect::<Vec<_>>()
    );
}

fn user_input(sequence: u64, text: &str) -> StoredEvent {
    record(
        sequence,
        EventKind::InputMessage(InputMessageData {
            user: Some(UserInput {
                content: vec![ContentBlock::Text { text: text.into() }],
            }),
            ..Default::default()
        }),
    )
}

/// A child line has no row of its own when it opens, so the catalog dates it by its first stored
/// row. A round that writes that row and moves the default to the line must flush the row before
/// the catalog read inside the same transaction; otherwise the move dates the line by the
/// Session's creation time.
#[tokio::test]
async fn a_branch_default_round_dates_the_line_from_the_rounded_up_output_row() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("visibility", &SessionConfig::default())
        .await
        .unwrap();
    let connection = Connection::open(&database.0).unwrap();
    let created_at: i64 = connection
        .query_row(
            "SELECT created_at_ms FROM agent_sessions WHERE session_id = 'visibility'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    append(
        &store,
        key("visibility", "main"),
        vec![record(
            1,
            EventKind::BranchCreate(BranchCreateData {
                at: BranchCreateAt::Sequence { sequence: 1 },
                source: BranchSource::Host {
                    operation_id: "open".into(),
                },
                branch: "line".into(),
                prompt: String::new(),
                title: None,
            }),
        )],
    )
    .await
    .unwrap();
    append(
        &store,
        key("visibility", "line"),
        vec![
            delta(1, REQUEST, "first words ", 5_000),
            delta(2, REQUEST, "second words ", 5_010),
            record(
                3,
                EventKind::BranchDefault(BranchDefaultData {
                    branch: "line".into(),
                    from: Some("main".into()),
                    source: BranchSource::User {
                        operation_id: "move".into(),
                    },
                }),
            ),
        ],
    )
    .await
    .unwrap();
    let (updated_at, preview): (i64, Option<String>) = connection
        .query_row(
            "SELECT updated_at_ms, preview FROM session_catalog WHERE session_id = 'visibility'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        updated_at, 5_000,
        "the move dates the line from the output row this round wrote; the Session was created at {created_at}"
    );
    assert_eq!(preview, None, "a line without user input has no preview");

    append(
        &store,
        key("visibility", "main"),
        vec![
            delta_with_id(
                2,
                "request-preview",
                "streamed words ",
                6_000,
                "event-root-2",
            ),
            user_input(3, "trace the flush"),
        ],
    )
    .await
    .unwrap();
    let preview: Option<String> = connection
        .query_row(
            "SELECT preview FROM session_catalog WHERE session_id = 'visibility'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        preview.as_deref(),
        Some("trace the flush"),
        "a user input behind output deltas still decides the preview"
    );
    let line =
        dim_agent_runtime::testing::store_events(store.as_ref(), &key("visibility", "line"), 1..=3)
            .await
            .unwrap();
    assert_eq!(
        line.iter().map(|event| event.sequence).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "both deltas and the move are stored on the line"
    );
    let root =
        dim_agent_runtime::testing::store_events(store.as_ref(), &key("visibility", "main"), 1..=3)
            .await
            .unwrap();
    assert_eq!(
        root.iter().map(|event| event.sequence).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "the round's delta is stored before the user input that follows it"
    );
    store.close().await.unwrap();
    db.close().await.unwrap();
}

fn arm_round_failure(connection: &Connection) {
    connection
        .execute_batch(
            "CREATE TABLE round_failure (armed INTEGER NOT NULL);
             INSERT INTO round_failure VALUES (1);
             CREATE TRIGGER round_failure_insert BEFORE INSERT ON timeline_events
             WHEN (SELECT armed FROM round_failure) = 1
             BEGIN SELECT RAISE(ABORT, 'injected round failure'); END;
             CREATE TRIGGER round_failure_update BEFORE UPDATE ON timeline_events
             WHEN (SELECT armed FROM round_failure) = 1
             BEGIN SELECT RAISE(ABORT, 'injected round failure'); END;",
        )
        .unwrap();
}

fn disarm_round_failure(connection: &Connection) {
    connection
        .execute_batch(
            "DROP TRIGGER round_failure_insert;
             DROP TRIGGER round_failure_update;
             DROP TABLE round_failure;",
        )
        .unwrap();
}

fn stamp(connection: &Connection, session: &str) -> Stamp {
    Stamp {
        events: event_rows(connection, session, "main"),
        identities: identity_rows(connection, session),
        texts: text_rows(connection, session, "main"),
        tails: tail_rows(connection, session),
        sequence: connection
            .query_row(
                "SELECT sequence FROM timeline_branches WHERE session_id = ?1 AND branch_id = 'main'",
                [session],
                |row| row.get(0),
            )
            .unwrap(),
        preview: connection
            .query_row(
                "SELECT preview FROM session_catalog WHERE session_id = ?1",
                [session],
                |row| row.get(0),
            )
            .unwrap(),
    }
}

/// Two rounds: the second would merge into the row the first one stored. With `inject` the
/// second round is aborted by the test's trigger, released, and written again.
async fn retry_run(inject: bool) -> Stamp {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("retry", &SessionConfig::default())
        .await
        .unwrap();
    let connection = Connection::open(&database.0).unwrap();
    append(
        &store,
        key("retry", "main"),
        vec![
            delta(1, REQUEST, "first delta ", 2_000),
            delta(2, REQUEST, "second delta ", 2_010),
        ],
    )
    .await
    .unwrap();
    let round = vec![
        delta(3, REQUEST, "third delta ", 2_020),
        delta(4, REQUEST, "fourth delta ", 2_030),
    ];
    if inject {
        let before = stamp(&connection, "retry");
        arm_round_failure(&connection);
        let failure = queue(&store, key("retry", "main"), round.clone()).await;
        assert!(
            failure.is_err(),
            "the armed trigger fails the round: {failure:?}"
        );
        assert_eq!(
            stamp(&connection, "retry"),
            before,
            "the aborted round left no row, identity, document, tail or branch head behind"
        );
        store.release_session("retry").await.unwrap();
        disarm_round_failure(&connection);
    }
    append(&store, key("retry", "main"), round).await.unwrap();
    let after = stamp(&connection, "retry");
    store.close().await.unwrap();
    db.close().await.unwrap();
    drop(connection);
    after
}

#[tokio::test]
async fn a_failed_round_leaves_no_row_behind_and_the_retry_matches_an_uninterrupted_write() {
    let retried = retry_run(true).await;
    let clean = retry_run(false).await;
    assert_eq!(
        retried, clean,
        "the round after a rolled back attempt stores what an uninterrupted round stores"
    );
}

/// A `DELETE` of a rowid the FTS table does not hold is invisible: it writes no frame and no
/// shadow row. So the first insert is observed through a sentinel at the rowid the upcoming
/// `timeline_text` row takes: the conflict path's `DELETE ... WHERE rowid = ?1` removes it, a
/// first insert leaves it.
#[tokio::test]
async fn a_streaming_first_insert_runs_no_delete_on_the_text_index() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("first", &SessionConfig::default())
        .await
        .unwrap();
    let connection = Connection::open(&database.0).unwrap();
    let next: i64 = connection
        .query_row(
            "SELECT coalesce(max(id), 0) + 1 FROM timeline_text",
            [],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO timeline_text_fts(rowid, text) VALUES (?1, 'sentineldata'), (?2, 'sentineldelta')",
            params![next, next + 1],
        )
        .unwrap();
    append(
        &store,
        key("first", "main"),
        vec![delta(1, REQUEST, "streamed words ", 1_000)],
    )
    .await
    .unwrap();

    let ids: Vec<i64> = connection
        .prepare("SELECT id FROM timeline_text WHERE session_id = 'first' ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        ids,
        vec![next, next + 1],
        "the delta's two documents take the ids the sentinels were placed on"
    );
    for (term, rowid) in [("sentineldata", next), ("sentineldelta", next + 1)] {
        let found = text_matches(&connection, term);
        assert_eq!(
            found, 1,
            "a first insert runs no delete against the text index: {term} at rowid {rowid} is gone"
        );
    }
    let written = text_matches(&connection, "streamed");
    assert_eq!(written, 2, "the delta's own words are indexed twice");
    store.close().await.unwrap();
    db.close().await.unwrap();
}

/// No live append reuses a text key, so the conflict path is reached through the import entry
/// that reindexes stored rows. Changing the stored delta first makes a skipped `DELETE` visible:
/// the word only the old body had would keep matching.
#[tokio::test]
async fn an_overwrite_or_a_row_delete_leaves_no_ghost_text_candidate() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("ghost", &SessionConfig::default())
        .await
        .unwrap();
    append(
        &store,
        key("ghost", "main"),
        vec![
            delta(
                1,
                "request-old",
                &format!("ghostword {}", "a".repeat(400)),
                1_000,
            ),
            delta(2, "request-new", "keepword beta", 1_010),
        ],
    )
    .await
    .unwrap();
    store.close().await.unwrap();
    db.close().await.unwrap();
    drop(store);
    drop(db);
    let connection = Connection::open(&database.0).unwrap();
    let matches = |term: &str| -> i64 { text_matches(&connection, term) };
    assert_eq!(matches("ghostword"), 2, "both documents carry the old body");
    assert_eq!(matches("keepword"), 2);

    let changed = connection
        .execute(
            "UPDATE timeline_events SET body = json_set(body, '$.records[0].event.data.delta', 'newword gamma') \
             WHERE session_id = 'ghost' AND branch_id = 'main' AND sequence = 1",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1, "the old delta is the row's first record");
    initialize_session_text_index(&connection, "ghost").unwrap();
    assert_eq!(
        matches("ghostword"),
        0,
        "the overwrite cleared the old body's postings"
    );
    assert_eq!(matches("newword"), 2, "the new body's postings are there");
    assert_eq!(matches("keepword"), 2, "the neighbour keeps its postings");

    let id: i64 = connection
        .query_row(
            "SELECT id FROM timeline_text WHERE session_id = 'ghost' AND sequence = 2 AND property = 'data'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "DELETE FROM timeline_text WHERE session_id = 'ghost' AND sequence = 2 AND property = 'data'",
            [],
        )
        .unwrap();
    let postings: i64 = connection
        .query_row(
            "SELECT count(*) FROM timeline_text_fts WHERE rowid = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(postings, 0, "the delete trigger removed the row's postings");
    assert_eq!(
        matches("keepword"),
        1,
        "the row's remaining document still matches"
    );
}
