use super::{
    compact::{encode_event_partition_key, encode_tagged_id},
    sqlite::error,
    timeline::{Row, read_sequence, sql_sequence},
};
use dim_agent_runtime::{Result, TimelineReadScope, TimelineReadSegment, text_candidate_terms};
use dim_agent_types::EventKind;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

pub(super) const PROPERTY_DATA: i64 = 0;
pub(super) const PROPERTY_DELTA: i64 = 1;
pub(super) const CATCH_UP_LIMIT: u64 = 256;
pub(super) const CANDIDATE_PROBE_DOCUMENTS: u64 = 256;
pub(super) const CANDIDATE_RANGE_EVENTS: u64 = 4_096;

pub(super) const SCHEMA: &[(&str, &str)] = &[
    (
        "timeline_text",
        "CREATE TABLE timeline_text (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, branch_id TEXT NOT NULL, first_sequence INTEGER NOT NULL CHECK (first_sequence > 0), last_sequence INTEGER NOT NULL CHECK (last_sequence >= first_sequence), property INTEGER NOT NULL CHECK (property IN (0, 1)), partition_key BLOB NOT NULL, UNIQUE(session_id, branch_id, first_sequence, property))",
    ),
    (
        "timeline_text_partition",
        "CREATE INDEX timeline_text_partition ON timeline_text(session_id, branch_id, property, partition_key, first_sequence)",
    ),
    (
        "timeline_text_fts",
        "CREATE VIRTUAL TABLE timeline_text_fts USING fts5(text, content='', contentless_delete=1, detail=none, tokenize='trigram case_sensitive 1')",
    ),
    (
        "timeline_text_delete",
        "CREATE TRIGGER timeline_text_delete AFTER DELETE ON timeline_text BEGIN DELETE FROM timeline_text_fts WHERE rowid=old.id; END",
    ),
    (
        "timeline_text_watermarks",
        "CREATE TABLE timeline_text_watermarks (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, indexed_through INTEGER NOT NULL CHECK (indexed_through >= 0), PRIMARY KEY (session_id, branch_id))",
    ),
];

pub(super) const LEGACY_SCHEMA_V61: &[(&str, &str)] = &[
    (
        "timeline_text",
        "CREATE TABLE timeline_text (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL, physical_sequence INTEGER NOT NULL, property TEXT NOT NULL, partition_key TEXT NOT NULL, UNIQUE(session_id, branch_id, sequence, property))",
    ),
    (
        "timeline_text_partition",
        "CREATE INDEX timeline_text_partition ON timeline_text(session_id, branch_id, property, partition_key, sequence)",
    ),
    (
        "timeline_text_fts",
        "CREATE VIRTUAL TABLE timeline_text_fts USING fts5(text, content='', contentless_delete=1, detail=none, tokenize='trigram case_sensitive 1')",
    ),
    (
        "timeline_text_delete",
        "CREATE TRIGGER timeline_text_delete AFTER DELETE ON timeline_text BEGIN DELETE FROM timeline_text_fts WHERE rowid=old.id; END",
    ),
    (
        "timeline_text_tails",
        "CREATE TABLE timeline_text_tails (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, request_id TEXT NOT NULL, tail TEXT NOT NULL, PRIMARY KEY(session_id, branch_id, request_id))",
    ),
];

const DATA_EXCLUDED: &[&str] = &["context/prepare", "model/call", "context/compaction"];

pub(super) fn data_index_sql(kind: &str) -> String {
    let domains = dim_agent_types::RESERVED_DOMAINS
        .iter()
        .map(|domain| format!("'{domain}'"))
        .collect::<Vec<_>>()
        .join(",");
    let excluded = DATA_EXCLUDED
        .iter()
        .map(|kind| format!("'{kind}'"))
        .collect::<Vec<_>>()
        .join(",");
    format!("(substr({kind},1,instr({kind},'/')-1) IN ({domains}) AND {kind} NOT IN ({excluded}))")
}

pub(super) fn indexed(kind: &str, field: &str) -> bool {
    match field {
        "data" => {
            !DATA_EXCLUDED.contains(&kind)
                && kind
                    .split_once('/')
                    .is_some_and(|(domain, _)| dim_agent_types::RESERVED_DOMAINS.contains(&domain))
        }
        "data.delta" => kind == "step/text",
        _ => false,
    }
}

pub(super) fn property_code(field: &str) -> Option<i64> {
    match field {
        "data" => Some(PROPERTY_DATA),
        "data.delta" => Some(PROPERTY_DELTA),
        _ => None,
    }
}

pub(super) fn seed_watermark(connection: &Connection, session: &str, branch: &str) -> Result<()> {
    connection
        .prepare_cached(
            "INSERT OR IGNORE INTO timeline_text_watermarks(session_id, branch_id, indexed_through) VALUES (?1, ?2, 0)",
        )
        .map_err(error)?
        .execute(params![session, branch])
        .map_err(error)?;
    Ok(())
}

pub(super) fn watermark(connection: &Connection, session: &str, branch: &str) -> Result<u64> {
    let value: Option<i64> = connection
        .prepare_cached(
            "SELECT indexed_through FROM timeline_text_watermarks WHERE session_id=?1 AND branch_id=?2",
        )
        .map_err(error)?
        .query_row(params![session, branch], |row| row.get(0))
        .optional()
        .map_err(error)?;
    match value {
        Some(value) => u64::try_from(value).map_err(|_| error("invalid text watermark")),
        None => Ok(0),
    }
}

fn update_watermark(
    connection: &Connection,
    session: &str,
    branch: &str,
    through: u64,
) -> Result<()> {
    connection
        .prepare_cached(
            "INSERT INTO timeline_text_watermarks(session_id, branch_id, indexed_through) \
             VALUES (?1, ?2, ?3) \
             ON CONFLICT(session_id, branch_id) DO UPDATE SET indexed_through = excluded.indexed_through",
        )
        .map_err(error)?
        .execute(params![session, branch, sql_sequence(through)?])
        .map_err(error)?;
    Ok(())
}

fn branch_head(connection: &Connection, session: &str, branch: &str) -> Result<u64> {
    let value: Option<i64> = connection
        .prepare_cached(
            "SELECT sequence FROM timeline_branches WHERE session_id=?1 AND branch_id=?2",
        )
        .map_err(error)?
        .query_row(params![session, branch], |row| row.get(0))
        .optional()
        .map_err(error)?;
    if let Some(value) = value {
        return u64::try_from(value).map_err(|_| error("invalid branch sequence"));
    }
    let fallback: i64 = connection
        .prepare_cached(
            "SELECT COALESCE(max(last_sequence), 0) FROM timeline_events WHERE session_id=?1 AND branch_id=?2",
        )
        .map_err(error)?
        .query_row(params![session, branch], |row| row.get(0))
        .map_err(error)?;
    u64::try_from(fallback).map_err(|_| error("invalid branch sequence"))
}

fn last_chars(text: &str, max_chars: usize) -> &str {
    match max_chars
        .checked_sub(1)
        .and_then(|index| text.char_indices().rev().nth(index))
    {
        Some((start, _)) => &text[start..],
        None => text,
    }
}

fn write_document(
    connection: &Connection,
    session: &str,
    branch: &str,
    doc: &PendingDoc,
) -> Result<()> {
    let existing: Option<i64> = connection
        .prepare_cached(
            "SELECT id FROM timeline_text WHERE session_id=?1 AND branch_id=?2 AND first_sequence=?3 AND property=?4",
        )
        .map_err(error)?
        .query_row(
            params![session, branch, sql_sequence(doc.first_seq)?, doc.property],
            |row| row.get(0),
        )
        .optional()
        .map_err(error)?;
    let id = if let Some(id) = existing {
        connection
            .prepare_cached(
                "UPDATE timeline_text SET last_sequence=?1, partition_key=?2 WHERE id=?3",
            )
            .map_err(error)?
            .execute(params![
                sql_sequence(doc.last_seq)?,
                &doc.partition_key[..],
                id
            ])
            .map_err(error)?;
        connection
            .prepare_cached("DELETE FROM timeline_text_fts WHERE rowid=?1")
            .map_err(error)?
            .execute([id])
            .map_err(error)?;
        id
    } else {
        connection
            .prepare_cached(
                "INSERT INTO timeline_text(session_id,branch_id,first_sequence,last_sequence,property,partition_key) VALUES(?1,?2,?3,?4,?5,?6) RETURNING id",
            )
            .map_err(error)?
            .query_row(
                params![
                    session,
                    branch,
                    sql_sequence(doc.first_seq)?,
                    sql_sequence(doc.last_seq)?,
                    doc.property,
                    &doc.partition_key[..]
                ],
                |row| row.get(0),
            )
            .map_err(error)?
    };
    connection
        .prepare_cached("INSERT INTO timeline_text_fts(rowid,text) VALUES(?1,?2)")
        .map_err(error)?
        .execute(params![id, doc.text.to_lowercase()])
        .map_err(error)?;
    Ok(())
}

struct OutputAccum {
    turn_id: String,
    first_seq: u64,
    last_seq: u64,
    delta: String,
}

impl OutputAccum {
    fn push(&mut self, seq: u64, delta: &str) {
        self.last_seq = self.last_seq.max(seq);
        self.delta.push_str(delta);
    }
}

struct OpenOutput {
    first_seq: u64,
    text: Option<OutputAccum>,
    thinking: Option<OutputAccum>,
}

struct PendingDoc {
    first_seq: u64,
    last_seq: u64,
    property: i64,
    partition_key: Vec<u8>,
    text: String,
}

fn previous_request_delta_tail(
    connection: &Connection,
    session: &str,
    branch: &str,
    tagged_request: &[u8],
    before_seq: u64,
) -> Result<String> {
    let mut statement = connection
        .prepare_cached(
            "SELECT body FROM timeline_events INDEXED BY timeline_events_requests \
             WHERE session_id=?1 AND branch_id=?2 AND kind='step/text' \
               AND request_id IS NOT NULL AND request_id=?3 AND sequence<?4 \
             ORDER BY sequence DESC",
        )
        .map_err(error)?;
    let mut rows = statement
        .query(params![
            session,
            branch,
            tagged_request,
            sql_sequence(before_seq)?
        ])
        .map_err(error)?;
    let mut chunks: Vec<String> = Vec::new();
    let mut chars = 0usize;
    while let Some(row) = rows.next().map_err(error)? {
        let body: String = row.get(0).map_err(error)?;
        let parsed: Row = serde_json::from_str(&body).map_err(error)?;
        let deltas: Vec<&str> = match &parsed {
            Row::Event { record } => record.event["data"]["delta"].as_str().into_iter().collect(),
            Row::Output { records, .. } => records
                .iter()
                .filter_map(|wire| wire.event["data"]["delta"].as_str())
                .collect(),
        };
        for delta in deltas.into_iter().rev() {
            let count = delta.chars().count();
            chunks.push(delta.to_owned());
            chars += count;
            if chars >= 199 {
                break;
            }
        }
        if chars >= 199 {
            break;
        }
    }
    chunks.reverse();
    let joined: String = chunks.concat();
    Ok(last_chars(&joined, 199).to_owned())
}

fn flush_closed_output(
    connection: &Connection,
    session: &str,
    branch: &str,
    request_id: &str,
    output: OpenOutput,
    emitted_delta_tails: &mut BTreeMap<Vec<u8>, String>,
    docs: &mut Vec<PendingDoc>,
) -> Result<()> {
    let partition_key = encode_tagged_id(request_id);
    if let Some(thinking) = output.thinking {
        let data = json!({
            "turn_id": thinking.turn_id,
            "request_id": request_id,
            "delta": thinking.delta,
        });
        docs.push(PendingDoc {
            first_seq: thinking.first_seq,
            last_seq: thinking.last_seq,
            property: PROPERTY_DATA,
            partition_key: partition_key.clone(),
            text: data.to_string(),
        });
    }
    if let Some(text) = output.text {
        let data = json!({
            "turn_id": text.turn_id,
            "request_id": request_id,
            "delta": text.delta,
        });
        docs.push(PendingDoc {
            first_seq: text.first_seq,
            last_seq: text.last_seq,
            property: PROPERTY_DATA,
            partition_key: partition_key.clone(),
            text: data.to_string(),
        });
        let overlap = if let Some(prev_tail) = emitted_delta_tails.get(&partition_key) {
            prev_tail.clone()
        } else {
            let has_prior: bool = connection
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM timeline_text \
                     WHERE session_id=?1 AND branch_id=?2 AND property=1 AND partition_key=?3)",
                )
                .map_err(error)?
                .query_row(params![session, branch, &partition_key[..]], |row| {
                    row.get(0)
                })
                .map_err(error)?;
            if has_prior {
                previous_request_delta_tail(
                    connection,
                    session,
                    branch,
                    &partition_key,
                    text.first_seq,
                )?
            } else {
                String::new()
            }
        };
        let mut indexed_delta = String::with_capacity(overlap.len() + text.delta.len());
        indexed_delta.push_str(&overlap);
        indexed_delta.push_str(&text.delta);
        emitted_delta_tails.insert(
            partition_key.clone(),
            last_chars(&indexed_delta, 199).to_owned(),
        );
        docs.push(PendingDoc {
            first_seq: text.first_seq,
            last_seq: text.last_seq,
            property: PROPERTY_DELTA,
            partition_key,
            text: indexed_delta,
        });
    }
    Ok(())
}

fn has_later_closing_event(
    connection: &Connection,
    session: &str,
    branch: &str,
    after_seq: u64,
    head: u64,
    request_id: &str,
) -> Result<bool> {
    let tagged = encode_tagged_id(request_id);
    connection
        .prepare_cached(
            "SELECT EXISTS( \
               SELECT 1 FROM timeline_events \
               WHERE session_id=?1 AND branch_id=?2 AND sequence>?3 AND sequence<=?4 \
                 AND ( \
                   (kind='step/model-output-end' AND request_id IS NOT NULL AND request_id=?5) \
                   OR kind IN ('turn/end','branch/end','branch/ended','session/forked') \
                   OR branch_interrupt=1 \
                 ) \
             )",
        )
        .map_err(error)?
        .query_row(
            params![
                session,
                branch,
                sql_sequence(after_seq)?,
                sql_sequence(head)?,
                &tagged[..]
            ],
            |row| row.get(0),
        )
        .map_err(error)
}

fn safe_watermark(
    open: &BTreeMap<String, OpenOutput>,
    docs: &[PendingDoc],
    scanned_through: u64,
) -> u64 {
    let mut safe_w = match open.values().map(|output| output.first_seq).min() {
        Some(min_open) => min_open.saturating_sub(1),
        None => scanned_through,
    };
    loop {
        let mut next = safe_w;
        for doc in docs {
            if doc.first_seq <= next && doc.last_seq > next {
                next = doc.first_seq.saturating_sub(1);
            }
        }
        if next == safe_w {
            return safe_w;
        }
        safe_w = next;
    }
}

fn flush_ready_docs(
    connection: &Connection,
    session: &str,
    branch: &str,
    safe_w: u64,
    flushed_w: &mut u64,
    docs: &mut Vec<PendingDoc>,
    emitted_delta_tails: &mut BTreeMap<Vec<u8>, String>,
) -> Result<()> {
    if safe_w <= *flushed_w {
        return Ok(());
    }
    let mut deferred = Vec::new();
    for doc in std::mem::take(docs) {
        if doc.last_seq <= safe_w {
            write_document(connection, session, branch, &doc)?;
        } else {
            deferred.push(doc);
        }
    }
    *docs = deferred;
    emitted_delta_tails.retain(|key, _| {
        docs.iter()
            .any(|doc| doc.property == PROPERTY_DELTA && doc.partition_key == *key)
    });
    *flushed_w = safe_w;
    Ok(())
}

fn index_branch(
    connection: &Connection,
    session: &str,
    branch: &str,
    max_seqs: Option<u64>,
) -> Result<bool> {
    let w = watermark(connection, session, branch)?;
    let head = branch_head(connection, session, branch)?;
    if w >= head {
        return Ok(false);
    }
    let mut open: BTreeMap<String, OpenOutput> = BTreeMap::new();
    let mut docs: Vec<PendingDoc> = Vec::new();
    let mut emitted_delta_tails: BTreeMap<Vec<u8>, String> = BTreeMap::new();
    let mut flushed_w = w;
    let mut scanned_through = w;
    let mut cursor = w;
    let target = max_seqs.map(|limit| w.saturating_add(limit).min(head));
    let mut extending_for: Option<String> = None;

    const PAGE: i64 = 128;
    'scan: loop {
        let rows: Vec<(u64, u64, String, String)> = connection
            .prepare_cached(
                "SELECT sequence, last_sequence, kind, body \
                 FROM timeline_events \
                 WHERE session_id=?1 AND branch_id=?2 AND sequence>?3 AND sequence<=?4 \
                 ORDER BY sequence LIMIT ?5",
            )
            .map_err(error)?
            .query_map(
                params![
                    session,
                    branch,
                    sql_sequence(cursor)?,
                    sql_sequence(head)?,
                    PAGE
                ],
                |row| {
                    Ok((
                        read_sequence(row, 0)?,
                        read_sequence(row, 1)?,
                        row.get(2)?,
                        row.get(3)?,
                    ))
                },
            )
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        if rows.is_empty() {
            break;
        }
        let next_after_page: Option<u64> = if rows.len() == PAGE as usize {
            let last_seq_in_page = rows.last().unwrap().0;
            connection
                .prepare_cached(
                    "SELECT sequence FROM timeline_events \
                     WHERE session_id=?1 AND branch_id=?2 AND sequence>?3 AND sequence<=?4 \
                     ORDER BY sequence LIMIT 1",
                )
                .map_err(error)?
                .query_row(
                    params![
                        session,
                        branch,
                        sql_sequence(last_seq_in_page)?,
                        sql_sequence(head)?
                    ],
                    |row| read_sequence(row, 0),
                )
                .optional()
                .map_err(error)?
        } else {
            None
        };

        for (index, (seq, last_seq, kind, body)) in rows.iter().enumerate() {
            let next_physical = rows.get(index + 1).map(|row| row.0).or(next_after_page);
            let effective_last = (*last_seq)
                .min(head)
                .min(next_physical.map_or(head, |next| next.saturating_sub(1)));
            if effective_last < *seq {
                cursor = *seq;
                continue;
            }
            let parsed: Row = serde_json::from_str(body).map_err(error)?;
            match parsed {
                Row::Output {
                    turn_id,
                    request_id,
                    records,
                    ..
                } => {
                    let is_text = kind == "step/text";
                    let is_thinking = kind == "step/thinking";
                    if is_text || is_thinking {
                        for wire in records {
                            let Some(event_seq) = wire.event["sequence"].as_u64() else {
                                continue;
                            };
                            if event_seq <= w || event_seq > effective_last {
                                continue;
                            }
                            let delta = wire.event["data"]["delta"].as_str().unwrap_or_default();
                            let entry =
                                open.entry(request_id.clone())
                                    .or_insert_with(|| OpenOutput {
                                        first_seq: event_seq,
                                        text: None,
                                        thinking: None,
                                    });
                            entry.first_seq = entry.first_seq.min(event_seq);
                            let slot = if is_text {
                                &mut entry.text
                            } else {
                                &mut entry.thinking
                            };
                            match slot {
                                Some(accum) => accum.push(event_seq, delta),
                                None => {
                                    *slot = Some(OutputAccum {
                                        turn_id: turn_id.clone(),
                                        first_seq: event_seq,
                                        last_seq: event_seq,
                                        delta: delta.to_owned(),
                                    });
                                }
                            }
                        }
                    }
                }
                Row::Event { mut record } => {
                    if kind == "step/text" || kind == "step/thinking" {
                        let data = &record.event["data"];
                        if let Some(request_id) = data["request_id"].as_str() {
                            let turn_id = data["turn_id"].as_str().unwrap_or_default();
                            let delta = data["delta"].as_str().unwrap_or_default();
                            let entry =
                                open.entry(request_id.to_owned())
                                    .or_insert_with(|| OpenOutput {
                                        first_seq: *seq,
                                        text: None,
                                        thinking: None,
                                    });
                            entry.first_seq = entry.first_seq.min(*seq);
                            let slot = if kind == "step/text" {
                                &mut entry.text
                            } else {
                                &mut entry.thinking
                            };
                            match slot {
                                Some(accum) => accum.push(*seq, delta),
                                None => {
                                    *slot = Some(OutputAccum {
                                        turn_id: turn_id.to_owned(),
                                        first_seq: *seq,
                                        last_seq: *seq,
                                        delta: delta.to_owned(),
                                    });
                                }
                            }
                        }
                    } else {
                        if (record.changes.is_some() || record.response_output.is_some())
                            && indexed(kind, "data")
                        {
                            let mut reader = super::codec::Reader::new(0);
                            loop {
                                match reader.property(connection, session, &record, "data")? {
                                    Some(dim_agent_runtime::QueryValue::Value { value }) => {
                                        record.event["data"] = value;
                                        break;
                                    }
                                    Some(_) => {
                                        return Err(error("referenced event has no data object"));
                                    }
                                    None => reader.begin_hold(),
                                }
                            }
                        }
                        let data = &record.event["data"];
                        let closes_all = matches!(
                            kind.as_str(),
                            "turn/end" | "branch/end" | "branch/ended" | "session/forked"
                        ) || (kind == "stop/interrupt"
                            && data["scope"].as_str() == Some("branch"));
                        if closes_all {
                            let drained: Vec<_> = std::mem::take(&mut open).into_iter().collect();
                            for (request_id, output) in drained {
                                flush_closed_output(
                                    connection,
                                    session,
                                    branch,
                                    &request_id,
                                    output,
                                    &mut emitted_delta_tails,
                                    &mut docs,
                                )?;
                            }
                        } else if kind == "step/model-output-end"
                            && let Some(request_id) = data["request_id"].as_str()
                            && let Some(output) = open.remove(request_id)
                        {
                            flush_closed_output(
                                connection,
                                session,
                                branch,
                                request_id,
                                output,
                                &mut emitted_delta_tails,
                                &mut docs,
                            )?;
                        }
                        if indexed(kind, "data") {
                            let partition_key = match data["request_id"].as_str() {
                                Some(request_id) => encode_tagged_id(request_id),
                                None => encode_event_partition_key(*seq),
                            };
                            docs.push(PendingDoc {
                                first_seq: *seq,
                                last_seq: *seq,
                                property: PROPERTY_DATA,
                                partition_key,
                                text: data.to_string(),
                            });
                        }
                    }
                }
            }
            scanned_through = effective_last;
            cursor = *seq;

            if let Some(watched) = &extending_for
                && !open.contains_key(watched)
            {
                extending_for = None;
                if safe_watermark(&open, &docs, scanned_through) > w {
                    break 'scan;
                }
            }
            if extending_for.is_none()
                && let Some(target) = target
                && scanned_through >= target
            {
                if safe_watermark(&open, &docs, scanned_through) > w {
                    break 'scan;
                }
                let earliest = open
                    .iter()
                    .min_by_key(|(_, output)| output.first_seq)
                    .map(|(req, _)| req.clone());
                match earliest {
                    None => break 'scan,
                    Some(req) => {
                        if has_later_closing_event(
                            connection,
                            session,
                            branch,
                            scanned_through,
                            head,
                            &req,
                        )? {
                            extending_for = Some(req);
                        } else {
                            break 'scan;
                        }
                    }
                }
            }
        }
        let page_safe = safe_watermark(&open, &docs, scanned_through);
        flush_ready_docs(
            connection,
            session,
            branch,
            page_safe,
            &mut flushed_w,
            &mut docs,
            &mut emitted_delta_tails,
        )?;
        if scanned_through >= head {
            break;
        }
    }

    let final_safe = safe_watermark(&open, &docs, scanned_through);
    flush_ready_docs(
        connection,
        session,
        branch,
        final_safe,
        &mut flushed_w,
        &mut docs,
        &mut emitted_delta_tails,
    )?;
    if flushed_w <= w {
        return Ok(false);
    }
    update_watermark(connection, session, branch, flushed_w)?;
    Ok(true)
}

pub(super) fn catch_up_branch(
    connection: &Connection,
    session: &str,
    branch: &str,
    max_seqs: u64,
) -> Result<bool> {
    index_branch(connection, session, branch, Some(max_seqs))
}

pub(super) fn index_branch_to_closed_boundary(
    connection: &Connection,
    session: &str,
    branch: &str,
) -> Result<()> {
    seed_watermark(connection, session, branch)?;
    index_branch(connection, session, branch, None)?;
    Ok(())
}

pub(super) fn backfill(connection: &Connection) -> Result<()> {
    connection
        .execute_batch("DELETE FROM timeline_text; DELETE FROM timeline_text_watermarks;")
        .map_err(error)?;
    let branches: Vec<(String, String)> = connection
        .prepare(
            "SELECT session_id, branch_id FROM timeline_branches \
             UNION SELECT DISTINCT session_id, branch_id FROM timeline_events \
             ORDER BY session_id, branch_id",
        )
        .map_err(error)?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(error)?;
    for (session, branch) in branches {
        index_branch_to_closed_boundary(connection, &session, &branch)?;
    }
    Ok(())
}

pub fn initialize_session_text_index(connection: &Connection, session: &str) -> Result<()> {
    connection
        .execute(
            "UPDATE timeline_text_watermarks SET indexed_through=0 WHERE session_id=?1",
            [session],
        )
        .map_err(error)?;
    let branches: Vec<String> = connection
        .prepare(
            "SELECT branch_id FROM timeline_branches WHERE session_id=?1 \
             UNION SELECT DISTINCT branch_id FROM timeline_events WHERE session_id=?1 \
             ORDER BY branch_id",
        )
        .map_err(error)?
        .query_map([session], |row| row.get(0))
        .map_err(error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(error)?;
    for branch in branches {
        index_branch_to_closed_boundary(connection, session, &branch)?;
    }
    Ok(())
}

pub(super) fn tail_request_ids(
    connection: &Connection,
    session: &str,
    segment: &TimelineReadSegment,
    w_eff: u64,
) -> Result<Vec<Vec<u8>>> {
    let lo = segment.from;
    let hi = segment.through.min(segment.stored_through);
    let mut ids: BTreeSet<Vec<u8>> = BTreeSet::new();
    let tail_lo = lo.saturating_sub(1).max(w_eff);
    if tail_lo < hi {
        let tail_start = tail_lo.saturating_add(1);
        let mut statement = connection
            .prepare_cached(
                "SELECT DISTINCT e.request_id FROM timeline_events e \
                 WHERE e.session_id=?1 AND e.branch_id=?2 AND e.kind='step/text' \
                   AND e.request_id IS NOT NULL \
                   AND e.sequence>=coalesce((SELECT max(p.sequence) FROM timeline_events p \
                       WHERE p.session_id=?1 AND p.branch_id=?2 AND p.sequence<=?3), ?3) \
                   AND e.sequence<=?4 AND e.last_sequence>=?3",
            )
            .map_err(error)?;
        let rows = statement
            .query_map(
                params![
                    session,
                    segment.branch_id,
                    sql_sequence(tail_start)?,
                    sql_sequence(hi)?
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .map_err(error)?;
        for row in rows {
            ids.insert(row.map_err(error)?);
        }
    }
    for event in &segment.tail {
        if event.sequence > segment.stored_through
            && event.sequence >= segment.from
            && event.sequence <= segment.through
            && let EventKind::Text(data) = &event.kind
        {
            ids.insert(encode_tagged_id(&data.request_id));
        }
    }
    Ok(ids.into_iter().collect())
}

fn supported(field: &str, partition: &[String], segments: usize) -> bool {
    matches!(field, "data" | "data.delta")
        && (field == "data" && partition.is_empty()
            || field == "data.delta" && partition == ["kind", "data.request_id"])
        && (partition.is_empty() || segments <= 1)
}

fn probe(connection: &Connection, grams: &[String], limit: u64) -> Result<Option<u64>> {
    let query = grams.join(" AND ");
    let mut statement = connection
        .prepare_cached(
            "SELECT rowid FROM timeline_text_fts WHERE timeline_text_fts MATCH ?1 LIMIT ?2",
        )
        .map_err(error)?;
    let bound = limit.saturating_add(1);
    let mut rows = statement
        .query(params![query, i64::try_from(bound).unwrap_or(i64::MAX)])
        .map_err(error)?;
    let mut hits = 0u64;
    while rows.next().map_err(error)?.is_some() {
        hits += 1;
    }
    Ok((hits <= limit).then_some(hits))
}

fn range_events(scope: &TimelineReadScope) -> u64 {
    scope
        .segments
        .iter()
        .map(|segment| {
            let stored = segment.through.min(segment.stored_through);
            let stored_events = if segment.from > stored {
                0
            } else {
                stored - segment.from + 1
            };
            let tail_events = segment
                .tail
                .iter()
                .filter(|event| {
                    event.sequence > segment.stored_through
                        && event.sequence >= segment.from
                        && event.sequence <= segment.through
                })
                .count() as u64;
            stored_events + tail_events
        })
        .sum()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CandidatePlan {
    Whole,
    Range,
    Inline,
}

pub(super) fn candidate_plan(
    connection: &Connection,
    scope: &TimelineReadScope,
    field: &str,
    partition: &[String],
    terms: &[String],
    inline: bool,
) -> Result<CandidatePlan> {
    let fallback = if inline {
        CandidatePlan::Inline
    } else {
        CandidatePlan::Whole
    };
    if !supported(field, partition, scope.segments.len()) {
        return Ok(fallback);
    }
    let Some(grams) = trigrams(terms) else {
        return Ok(fallback);
    };
    let range = range_events(scope);
    let hits = probe(connection, &grams, CANDIDATE_PROBE_DOCUMENTS)?;
    let common = match hits {
        Some(hits) => hits > range,
        None if range < CANDIDATE_PROBE_DOCUMENTS => true,
        None if field != "data" || !partition.is_empty() || range > CANDIDATE_RANGE_EVENTS => false,
        None => probe(connection, &grams, range)?.is_none(),
    };
    if !common {
        return Ok(match hits {
            Some(hits) if hits.saturating_mul(2) < range => CandidatePlan::Whole,
            _ => fallback,
        });
    }
    Ok(
        if field == "data" && partition.is_empty() && range <= CANDIDATE_RANGE_EVENTS {
            CandidatePlan::Range
        } else {
            fallback
        },
    )
}

fn decoded_data(
    connection: &Connection,
    session: &str,
    record: &mut super::codec::WireEvent,
) -> Result<()> {
    if record.changes.is_none() && record.response_output.is_none() {
        return Ok(());
    }
    let mut reader = super::codec::Reader::new(0);
    loop {
        match reader.property(connection, session, record, "data")? {
            Some(dim_agent_runtime::QueryValue::Value { value }) => {
                record.event["data"] = value;
                return Ok(());
            }
            Some(_) => return Err(error("referenced event has no data object")),
            None => reader.begin_hold(),
        }
    }
}

pub(super) fn candidates_in_range(
    connection: &Connection,
    scope: &TimelineReadScope,
    field: &str,
    partition: &[String],
    terms: &[String],
    table: &str,
    #[cfg(feature = "testing")] statistics: &super::query::Statistics,
) -> Result<bool> {
    if field != "data" || !partition.is_empty() {
        return Ok(false);
    }
    let terms = text_candidate_terms(terms);
    if terms.is_empty() {
        return Ok(false);
    }
    let data_filter = data_index_sql("e.kind");
    let mut insert = connection
        .prepare(&format!(
            "INSERT OR IGNORE INTO {table}(ord, seq, last_seq) VALUES(?1,?2,?3)"
        ))
        .map_err(error)?;
    for (ordinal, segment) in scope.segments.iter().enumerate() {
        let lo = segment.from;
        let hi = segment.through.min(segment.stored_through);
        let w_eff = watermark(connection, &scope.key.session_id, &segment.branch_id)?;
        let indexed_hi = hi.min(w_eff);
        if lo <= indexed_hi {
            let sql = "SELECT sequence, last_sequence, kind, body FROM timeline_events \
                 WHERE session_id=?1 AND branch_id=?2 \
                   AND sequence>=coalesce((SELECT max(p.sequence) FROM timeline_events p \
                       WHERE p.session_id=?1 AND p.branch_id=?2 AND p.sequence<=?3), ?3) \
                   AND sequence<=?4 AND last_sequence>=?3 \
                 ORDER BY sequence";
            let parameters = vec![
                SqlValue::Text(scope.key.session_id.clone()),
                SqlValue::Text(segment.branch_id.clone()),
                SqlValue::Integer(sql_sequence(lo)?),
                SqlValue::Integer(sql_sequence(indexed_hi)?),
            ];
            let mut statement = connection.prepare(sql).map_err(error)?;
            let mut rows = statement
                .query(params_from_iter(&parameters))
                .map_err(error)?;
            while let Some(row) = rows.next().map_err(error)? {
                let sequence = read_sequence(row, 0).map_err(error)?;
                let last_sequence = read_sequence(row, 1).map_err(error)?;
                let kind: String = row.get(2).map_err(error)?;
                if !indexed(&kind, "data") {
                    continue;
                }
                let body: String = row.get(3).map_err(error)?;
                let parsed: Row = serde_json::from_str(&body).map_err(error)?;
                let matched = match parsed {
                    Row::Event { mut record } => {
                        decoded_data(connection, &scope.key.session_id, &mut record)?;
                        let text = record.event["data"].to_string().to_lowercase();
                        terms.iter().all(|term| text.contains(term))
                    }
                    Row::Output {
                        turn_id,
                        request_id,
                        records,
                        ..
                    } => {
                        let mut matched = false;
                        for mut record in records {
                            let Some(event_sequence) = record.event["sequence"].as_u64() else {
                                continue;
                            };
                            if event_sequence < lo || event_sequence > indexed_hi {
                                continue;
                            }
                            decoded_data(connection, &scope.key.session_id, &mut record)?;
                            let mut data = record.event["data"].clone();
                            if let Some(data) = data.as_object_mut() {
                                data.insert("turn_id".into(), json!(turn_id));
                                data.insert("request_id".into(), json!(request_id));
                            }
                            let text = data.to_string().to_lowercase();
                            if terms.iter().all(|term| text.contains(term)) {
                                matched = true;
                                break;
                            }
                        }
                        matched
                    }
                };
                if matched {
                    insert
                        .execute(params![
                            ordinal as i64,
                            sql_sequence(sequence)?,
                            sql_sequence(last_sequence)?
                        ])
                        .map_err(error)?;
                }
            }
            drop(rows);
            #[cfg(feature = "testing")]
            super::query::record_statement(
                statistics,
                connection,
                &statement,
                sql,
                &parameters,
                "text_candidates",
            )?;
        }
        let tail_lo = lo.saturating_sub(1).max(w_eff);
        if tail_lo < hi {
            let tail_start = tail_lo.saturating_add(1);
            let sql = format!(
                "INSERT OR IGNORE INTO {table}(ord, seq, last_seq) \
                 SELECT ?3, e.sequence, e.last_sequence \
                 FROM timeline_events e \
                 WHERE e.session_id=?1 AND e.branch_id=?2 AND {data_filter} \
                   AND e.sequence>=coalesce((SELECT max(p.sequence) FROM timeline_events p \
                       WHERE p.session_id=?1 AND p.branch_id=?2 AND p.sequence<=?4), ?4) \
                   AND e.sequence<=?5 AND e.last_sequence>=?4"
            );
            connection
                .prepare(&sql)
                .map_err(error)?
                .execute(params![
                    scope.key.session_id,
                    segment.branch_id,
                    ordinal as i64,
                    sql_sequence(tail_start)?,
                    sql_sequence(hi)?
                ])
                .map_err(error)?;
        }
        let mut insert_tail = connection
            .prepare(&format!(
                "INSERT OR IGNORE INTO {table}(ord, seq, last_seq) VALUES(?1,?2,?2)"
            ))
            .map_err(error)?;
        for event in &segment.tail {
            if event.sequence > segment.stored_through
                && event.sequence >= segment.from
                && event.sequence <= segment.through
            {
                insert_tail
                    .execute(params![ordinal as i64, sql_sequence(event.sequence)?])
                    .map_err(error)?;
            }
        }
    }
    Ok(true)
}

pub(super) fn populate_candidates(
    connection: &Connection,
    scope: &TimelineReadScope,
    field: &str,
    partition: &[String],
    terms: &[String],
    table: &str,
    #[cfg(feature = "testing")] statistics: &super::query::Statistics,
) -> Result<bool> {
    if !supported(field, partition, scope.segments.len()) {
        return Ok(false);
    }
    let Some(grams) = trigrams(terms) else {
        return Ok(false);
    };
    let prop = property_code(field).expect("validated text property");
    let data_filter = data_index_sql("e.kind");

    for (ordinal, segment) in scope.segments.iter().enumerate() {
        let lo = segment.from;
        let hi = segment.through.min(segment.stored_through);
        let w_eff = watermark(connection, &scope.key.session_id, &segment.branch_id)?;
        let indexed_hi = hi.min(w_eff);

        if lo <= indexed_hi {
            let mut parameters = vec![
                SqlValue::Text(scope.key.session_id.clone()),
                SqlValue::Text(segment.branch_id.clone()),
                SqlValue::Integer(prop),
                SqlValue::Integer(ordinal as i64),
                SqlValue::Integer(sql_sequence(lo)?),
                SqlValue::Integer(sql_sequence(indexed_hi)?),
            ];
            let group = if partition.is_empty() {
                "t.id"
            } else {
                "t.partition_key"
            };
            let mut intersections = Vec::with_capacity(grams.len());
            for gram in &grams {
                parameters.push(SqlValue::Text(gram.clone()));
                let param_idx = parameters.len();
                let range_clause = if partition.is_empty() {
                    " AND t.first_sequence<=?6 AND t.last_sequence>=?5"
                } else {
                    ""
                };
                intersections.push(format!(
                    "SELECT DISTINCT {group} FROM timeline_text_fts \
                     CROSS JOIN timeline_text t ON t.id=timeline_text_fts.rowid \
                     WHERE timeline_text_fts MATCH ?{param_idx} \
                       AND t.session_id=?1 AND t.branch_id=?2 AND t.property=?3{range_clause}"
                ));
            }
            let matching = intersections.join(" INTERSECT ");
            let membership = if partition.is_empty() {
                "m.id=hit.id"
            } else {
                "m.partition_key=hit.partition_key"
            };
            let kind_clause = if prop == PROPERTY_DELTA {
                "AND e.kind='step/text' AND e.request_id=m.partition_key"
            } else {
                "AND (m.first_sequence=m.last_sequence OR (e.kind IN ('step/text','step/thinking') AND e.request_id=m.partition_key))"
            };
            let sql = format!(
                "WITH matching AS MATERIALIZED ({matching}) \
                 INSERT OR IGNORE INTO {table}(ord, seq, last_seq) \
                 SELECT ?4, e.sequence, e.last_sequence \
                 FROM matching hit \
                 CROSS JOIN timeline_text m \
                   ON m.session_id=?1 AND m.branch_id=?2 AND m.property=?3 AND {membership} \
                 CROSS JOIN timeline_events e \
                   ON e.session_id=?1 AND e.branch_id=?2 \
                  AND e.sequence BETWEEN m.first_sequence AND m.last_sequence \
                 WHERE m.first_sequence<=?6 AND m.last_sequence>=?5 \
                   AND e.sequence<=?6 AND e.last_sequence>=?5 {kind_clause}"
            );
            let mut statement = connection.prepare(&sql).map_err(error)?;
            statement
                .execute(params_from_iter(&parameters))
                .map_err(error)?;
            #[cfg(feature = "testing")]
            super::query::record_statement(
                statistics,
                connection,
                &statement,
                &sql,
                &parameters,
                "text_candidates",
            )?;
        }

        let tail_lo = lo.saturating_sub(1).max(w_eff);
        if tail_lo < hi {
            let tail_start = tail_lo.saturating_add(1);
            let kind_clause = if prop == PROPERTY_DELTA {
                "e.kind='step/text'".to_owned()
            } else {
                data_filter.clone()
            };
            let sql = format!(
                "INSERT OR IGNORE INTO {table}(ord, seq, last_seq) \
                 SELECT ?3, e.sequence, e.last_sequence \
                 FROM timeline_events e \
                 WHERE e.session_id=?1 AND e.branch_id=?2 AND {kind_clause} \
                   AND e.sequence>=coalesce((SELECT max(p.sequence) FROM timeline_events p \
                       WHERE p.session_id=?1 AND p.branch_id=?2 AND p.sequence<=?4), ?4) \
                   AND e.sequence<=?5 AND e.last_sequence>=?4"
            );
            connection
                .prepare(&sql)
                .map_err(error)?
                .execute(params![
                    scope.key.session_id,
                    segment.branch_id,
                    ordinal as i64,
                    sql_sequence(tail_start)?,
                    sql_sequence(hi)?
                ])
                .map_err(error)?;
        }

        if prop == PROPERTY_DELTA && lo <= indexed_hi {
            let tail_reqs = tail_request_ids(connection, &scope.key.session_id, segment, w_eff)?;
            if !tail_reqs.is_empty() {
                let mut stmt = connection
                    .prepare(&format!(
                        "INSERT OR IGNORE INTO {table}(ord, seq, last_seq) \
                         SELECT ?4, e.sequence, e.last_sequence \
                         FROM timeline_events e INDEXED BY timeline_events_requests \
                         WHERE e.session_id=?1 AND e.branch_id=?2 AND e.kind='step/text' \
                           AND e.request_id IS NOT NULL AND e.request_id=?3 \
                           AND e.sequence<=?6 AND e.last_sequence>=?5"
                    ))
                    .map_err(error)?;
                for req in tail_reqs {
                    stmt.execute(params![
                        scope.key.session_id,
                        segment.branch_id,
                        req,
                        ordinal as i64,
                        sql_sequence(lo)?,
                        sql_sequence(indexed_hi)?
                    ])
                    .map_err(error)?;
                }
            }
        }

        let mut insert_tail = connection
            .prepare(&format!(
                "INSERT OR IGNORE INTO {table}(ord, seq, last_seq) VALUES(?1,?2,?2)"
            ))
            .map_err(error)?;
        for event in &segment.tail {
            if event.sequence > segment.stored_through
                && event.sequence >= segment.from
                && event.sequence <= segment.through
            {
                insert_tail
                    .execute(params![ordinal as i64, sql_sequence(event.sequence)?])
                    .map_err(error)?;
            }
        }
    }
    Ok(true)
}

pub(super) fn trigrams(terms: &[String]) -> Option<Vec<String>> {
    let grams = text_candidate_terms(terms)
        .into_iter()
        .filter(|term| term.chars().count() >= 3)
        .map(|term| {
            term.chars()
                .collect::<Vec<_>>()
                .windows(3)
                .map(|window| format!("\"{}\"", window.iter().collect::<String>()))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(" AND ")
        })
        .collect::<Vec<_>>();
    (!grams.is_empty()).then_some(grams)
}
