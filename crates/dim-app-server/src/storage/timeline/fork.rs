use super::*;

pub(in crate::storage) struct ForkRecord {
    config: String,
    defer_owner: bool,
}

impl SqliteTimelineStore {
    pub async fn fork_session(
        &self,
        source: &str,
        fork: &str,
        at: u64,
        config: &str,
    ) -> Result<()> {
        self.copy_root(source, fork, at, config, false).await
    }

    pub(super) async fn copy_root(
        &self,
        source: &str,
        fork: &str,
        at: u64,
        config: &str,
        defer_owner: bool,
    ) -> Result<()> {
        let (references, arrays) = fork_references(&self.db, source, at).await?;
        let content: Vec<String> = content_closure(&self.db, source, references)
            .await?
            .into_keys()
            .collect();
        let (source, fork) = (source.to_owned(), fork.to_owned());
        let record = ForkRecord {
            config: config.to_owned(),
            defer_owner,
        };
        let reset = fork.clone();
        let output_root = self.db.output_root.clone();
        let copied = self
            .db
            .run_copy(move |connection| {
                copy_fork(
                    connection,
                    &output_root,
                    &source,
                    &fork,
                    at,
                    &content,
                    &arrays,
                    &record,
                )
            })
            .await;
        if copied.is_ok() {
            self.db
                .defaults
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(reset, ROOT_BRANCH_ID.into());
        }
        copied
    }

    pub async fn session_config_text(&self, session_id: &str) -> Result<Option<String>> {
        let session = session_id.to_owned();
        self.db
            .run_read(move |connection| {
                connection
                    .query_row(
                        "SELECT config FROM agent_sessions WHERE session_id=?1",
                        [&session],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(error)
            })
            .await
    }

    pub(in crate::storage) async fn delete_session_rows(&self, session_id: &str) -> Result<()> {
        let session = session_id.to_owned();
        let released = self
            .db
            .run_copy(move |connection| drop_session(connection, &session))
            .await?;
        self.forget(session_id);
        self.admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failures
            .remove(session_id);
        if released > 0 {
            self.sweep_files.notify_one();
        }
        Ok(())
    }
}

pub(in crate::storage) const COPY_EVENTS: u64 = 256;
pub(in crate::storage) const COPY_SNAPSHOTS: u64 = 256;
pub(in crate::storage) const COPY_CONTENT: usize = 1024;

pub(in crate::storage) fn chunk<T>(
    connection: &mut Connection,
    step: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    chunk_with_yield(connection, true, step)
}

pub(in crate::storage) fn chunk_with_yield<T>(
    connection: &mut Connection,
    yield_after: bool,
    step: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(error)?;
    let value = step(&tx)?;
    tx.commit().map_err(error)?;
    if yield_after {
        std::thread::sleep(Duration::from_millis(2));
    }
    Ok(value)
}

pub(in crate::storage) fn admission_chunk<T>(
    connection: &mut Connection,
    output_root: &Path,
    resolved: &mut Option<OutputRoot>,
    mut step: impl FnMut(&Connection, Option<&OutputRoot>) -> Result<(T, bool)>,
) -> Result<T> {
    loop {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let (value, needs) = step(&tx, resolved.as_ref())?;
        if !needs {
            tx.commit().map_err(error)?;
            std::thread::sleep(Duration::from_millis(2));
            return Ok(value);
        }
        if resolved.is_some() {
            return Err(error(
                "the admission needed the output root after it was resolved",
            ));
        }
        tx.rollback().map_err(error)?;
        *resolved = Some(output_root_destinations(output_root));
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one parameter per piece of the copy"
)]
pub(in crate::storage) fn copy_fork(
    connection: &mut Connection,
    output_root: &Path,
    source: &str,
    fork: &str,
    at: u64,
    content: &[String],
    arrays: &BTreeMap<String, u64>,
    record: &ForkRecord,
) -> Result<()> {
    let committed = Cell::new(false);
    let copied = copy_fork_rows(
        connection,
        output_root,
        source,
        fork,
        at,
        content,
        arrays,
        record,
        &committed,
    );
    if copied.is_err() && committed.get() {
        discard_failed_fork(connection, fork);
    }
    copied
}

pub(in crate::storage) fn discard_failed_fork(connection: &mut Connection, fork: &str) {
    match drop_fork_rows(connection, fork) {
        Ok(true) => {}
        Ok(false) => {
            tracing::error!(
                session_id = fork,
                "Incomplete fork rows were kept: a Session of that id was committed during the copy"
            )
        }
        Err(error) => {
            tracing::error!(session_id = fork, error = %error, "Incomplete fork rows were kept")
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one parameter per piece of the fork"
)]
pub(in crate::storage) fn copy_branch_fork(
    connection: &mut Connection,
    output_root: &Path,
    source: &str,
    fork: &str,
    segments: &[(String, u64)],
    facts: &crate::storage::fork_chain::ForkFacts,
    record: &ForkRecord,
    budget: usize,
    binary_hashes: bool,
    encoded: bool,
) -> Result<()> {
    let committed = Cell::new(false);
    let copied = copy_branch_fork_rows(
        connection,
        output_root,
        source,
        fork,
        segments,
        facts,
        record,
        budget,
        binary_hashes,
        encoded,
        &committed,
    );
    if copied.is_err() && committed.get() {
        discard_failed_fork(connection, fork);
    }
    copied
}

#[expect(
    clippy::too_many_arguments,
    reason = "one parameter per piece of the fork plus its commit report"
)]
pub(in crate::storage) fn copy_branch_fork_rows(
    connection: &mut Connection,
    output_root: &Path,
    source: &str,
    fork: &str,
    segments: &[(String, u64)],
    facts: &crate::storage::fork_chain::ForkFacts,
    record: &ForkRecord,
    budget: usize,
    binary_hashes: bool,
    encoded: bool,
    committed: &Cell<bool>,
) -> Result<()> {
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(error)?;
    let mut resolved = None;
    admission_chunk(connection, output_root, &mut resolved, |tx, root| {
        if reject_conflicting_id(tx, root, fork)? {
            return Ok(((), true));
        }
        fork_branch_skeleton(tx, source, fork, segments)?;
        Ok(((), false))
    })?;
    committed.set(true);
    let mut reader = Reader::without_request_bodies_with_format(budget, binary_hashes, encoded);
    let mut flattener = Flattener::new(segments, facts.clone())?;
    let mut sources: BTreeMap<usize, WireEvent> = BTreeMap::new();
    let mut pending: Vec<FlatEvent> = Vec::new();
    let mut counter = 0usize;
    for (branch, through) in segments {
        let mut after = 0u64;
        while after < *through {
            after = chunk(connection, |tx| {
                let page = read_fork_page(tx, source, branch, after, *through)?;
                let Some(last) = page.last().map(|row| row.last) else {
                    return Ok(*through);
                };
                let mut hashes = BTreeMap::new();
                for row in page {
                    for mut wire in row.wires {
                        let batch_end = wire.batch_end;
                        inline_fork_changes(tx, source, &mut wire, &mut reader, binary_hashes)?;
                        let value = std::mem::take(&mut wire.event);
                        let event: AgentEvent = serde_json::from_value(value).map_err(error)?;
                        let index = counter;
                        sources.insert(index, wire);
                        counter += 1;
                        flattener.push(
                            branch,
                            ChainEvent {
                                index: Some(index),
                                id: event.id,
                                sequence: event.sequence,
                                create_at: event.create_at,
                                tags: event.tags,
                                parent_call_id: event.parent_call_id,
                                kind: event.kind,
                            },
                            batch_end,
                            &mut pending,
                        )?;
                        for flat in pending.drain(..) {
                            write_flat_event(tx, fork, &mut sources, flat, &mut hashes)?;
                        }
                        for index in flattener.take_dropped() {
                            sources.remove(&index);
                        }
                    }
                }
                copy_fork_content(tx, source, fork, &hashes)?;
                Ok(last)
            })?;
        }
    }
    let head = chunk(connection, |tx| {
        let head = flattener.finish(&mut pending)?;
        let mut hashes = BTreeMap::new();
        for flat in pending.drain(..) {
            write_flat_event(tx, fork, &mut sources, flat, &mut hashes)?;
        }
        copy_fork_content(tx, source, fork, &hashes)?;
        Ok(head)
    })?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(error)?;
    admission_chunk(connection, output_root, &mut resolved, |tx, root| {
        if reject_conflicting_id(tx, root, fork)? {
            return Ok(((), true));
        }
        insert_fork_session(tx, source, fork, record)?;
        set_root_head(tx, fork, head)?;
        finish_fork_session(tx, source, fork)?;
        Ok(((), false))
    })
}

pub(in crate::storage) fn fork_branch_skeleton(
    connection: &Connection,
    source: &str,
    fork: &str,
    segments: &[(String, u64)],
) -> Result<()> {
    let stored: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1)",
            [source],
            |row| row.get(0),
        )
        .map_err(error)?;
    if !stored {
        return Err(AgentError::Closed(source.to_owned()));
    }
    let mut previous: Option<(&str, u64)> = None;
    for (branch, through) in segments {
        if previous.is_none() && branch != ROOT_BRANCH_ID {
            return Err(AgentError::InvalidInput(
                "a fork chain starts at the root branch".into(),
            ));
        }
        let row: Option<(String, i64)> = connection
            .prepare_cached(
                "SELECT info, sequence FROM timeline_branches \
                 WHERE session_id=?1 AND branch_id=?2",
            )
            .map_err(error)?
            .query_row(params![source, branch], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()
            .map_err(error)?;
        let Some((info, head)) = row else {
            return Err(AgentError::Closed(source.to_owned()));
        };
        if *through > u64::try_from(head).map_err(error)? {
            return Err(AgentError::InvalidInput(
                "fork cut exceeds branch head".into(),
            ));
        }
        let record: BranchRecord = serde_json::from_str(&info).map_err(error)?;
        if let Some((parent, cut)) = previous
            && (record.parent.as_deref() != Some(parent) || record.branch_point != Some(cut))
        {
            return Err(AgentError::InvalidInput(
                "the fork chain does not follow branch ancestry".into(),
            ));
        }
        previous = Some((branch, *through));
    }
    connection
        .execute(
            "INSERT INTO timeline_branches VALUES (?1, 'main', '{\"id\":\"main\"}', 0)",
            [fork],
        )
        .map_err(error)?;
    crate::storage::members::branch(connection, fork, ROOT_BRANCH_ID)?;
    crate::storage::text::seed_watermark(connection, fork, ROOT_BRANCH_ID)?;
    Ok(())
}

pub(in crate::storage) fn insert_fork_session(
    connection: &Connection,
    source: &str,
    fork: &str,
    record: &ForkRecord,
) -> Result<()> {
    connection
        .execute(
            "INSERT INTO agent_sessions (session_id, config, created_at_ms, origin) \
             VALUES (?1, ?2, ?3, ?4)",
            params![
                fork,
                record.config,
                sql_sequence(dim_agent_runtime::core::unix_millis())?,
                SessionOrigin::Client.as_str()
            ],
        )
        .map_err(error)?;
    let stored: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1)",
            [source],
            |row| row.get(0),
        )
        .map_err(error)?;
    if !stored {
        return Err(AgentError::Closed(source.to_owned()));
    }
    if !record.defer_owner {
        connection
            .execute(
                "INSERT INTO session_owners(session_id, agent_id, protocol_version)
             SELECT ?2, agent_id, protocol_version FROM session_owners WHERE session_id=?1",
                params![source, fork],
            )
            .map_err(error)?;
    }
    Ok(())
}

pub(in crate::storage) fn set_root_head(
    connection: &Connection,
    fork: &str,
    head: u64,
) -> Result<()> {
    connection
        .execute(
            "UPDATE timeline_branches SET sequence=?2 \
             WHERE session_id=?1 AND branch_id='main'",
            params![fork, sql_sequence(head)?],
        )
        .map_err(error)?;
    Ok(())
}

pub(in crate::storage) fn finish_fork_session(
    connection: &Connection,
    source: &str,
    fork: &str,
) -> Result<()> {
    crate::storage::catalog::initialize_session_catalog(connection, fork)?;
    files::share(connection, source, fork).map_err(error)?;
    files::share_output(connection, source, fork).map_err(error)?;
    Ok(())
}

pub(in crate::storage) fn reject_conflicting_id(
    connection: &Connection,
    output_root: Option<&OutputRoot>,
    candidate: &str,
) -> Result<bool> {
    let conflicts = case_conflicts(connection, candidate)?;
    if conflicts.iter().any(|stored| stored == candidate) {
        return Err(error(format!("Session id {candidate} already exists")));
    }
    if !conflicts.is_empty() {
        return Err(AgentError::InvalidInput(format!(
            "Session id {candidate} differs from a stored one only by case"
        )));
    }
    let rows = non_ascii_word_conflicts(connection)?;
    if rows.is_empty() {
        return Ok(false);
    }
    let Some(root) = output_root else {
        return Ok(true);
    };
    for stored in rows {
        if shares_output_directory(root, &stored, candidate) {
            return Err(AgentError::InvalidInput(format!(
                "Session id {candidate} would share an output directory with stored Session {stored}"
            )));
        }
    }
    Ok(false)
}

#[expect(
    clippy::too_many_arguments,
    reason = "one parameter per piece of the copy plus its commit report"
)]
pub(in crate::storage) fn copy_fork_rows(
    connection: &mut Connection,
    output_root: &Path,
    source: &str,
    fork: &str,
    at: u64,
    content: &[String],
    arrays: &BTreeMap<String, u64>,
    record: &ForkRecord,
    committed: &Cell<bool>,
) -> Result<()> {
    let cut = sql_sequence(at)?;
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(error)?;
    let mut resolved = None;
    let mut branches = Vec::new();
    admission_chunk(connection, output_root, &mut resolved, |tx, root| {
        if reject_conflicting_id(tx, root, fork)? {
            return Ok(((), true));
        }
        let (stored, rooted): (bool, bool) = tx
            .prepare(
                "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1), \
                 EXISTS(SELECT 1 FROM timeline_branches WHERE session_id=?1 AND branch_id=?2)",
            )
            .map_err(error)?
            .query_row(params![source, ROOT_BRANCH_ID], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(error)?;
        if !rooted {
            return Err(if stored {
                error("fork source has no root branch")
            } else {
                AgentError::Closed(source.to_owned())
            });
        }
        branches = tx
            .prepare("SELECT branch_id, info FROM timeline_branches WHERE session_id=?1")
            .map_err(error)?
            .query_map([source], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        for (id, info) in &branches {
            let parsed: BranchRecord = serde_json::from_str(info).map_err(error)?;
            let head = if id == ROOT_BRANCH_ID {
                cut
            } else if parsed.parent.as_deref() == Some(ROOT_BRANCH_ID)
                && parsed.create_anchor.is_some_and(|anchor| anchor <= at)
            {
                0
            } else {
                continue;
            };
            tx.execute(
                "INSERT INTO timeline_branches VALUES (?1, ?2, ?3, ?4)",
                params![fork, id, info, head],
            )
            .map_err(error)?;
            crate::storage::members::branch(tx, fork, id)?;
            crate::storage::text::seed_watermark(tx, fork, id)?;
        }
        Ok(((), false))
    })?;
    committed.set(true);
    for (array, length) in arrays {
        let array_blob = crate::storage::compact::decode_hex32(array)?;
        let mut after = 0;
        while after < *length {
            let end = after.saturating_add(COPY_CONTENT as u64).min(*length);
            chunk(connection, |tx| {
                let copied=tx.execute("INSERT INTO timeline_array_elements(session_id,array_id,element_index,content_ref,array_length) SELECT ?2,array_id,element_index,content_ref,array_length FROM timeline_array_elements WHERE session_id=?1 AND array_id=?3 AND element_index>=?4 AND element_index<?5",params![source,fork,&array_blob[..],sql_sequence(after)?,sql_sequence(end)?]).map_err(error)?;
                if u64::try_from(copied).map_err(error)? != end - after {
                    return Err(error("incomplete array during fork"));
                }
                Ok(())
            })?;
            after = end;
        }
    }
    for hashes in content.chunks(COPY_CONTENT) {
        let hashes = serde_json::to_string(hashes).map_err(error)?;
        chunk(connection, |tx| {
            tx.execute(
                "INSERT INTO timeline_content (session_id, hash, kind, body, refs, encoding) \
                 SELECT ?2, hash, kind, body, refs, encoding FROM timeline_content \
                 WHERE session_id=?1 AND hash IN (SELECT unhex(value) FROM json_each(?3) WHERE unhex(value) IS NOT NULL)",
                params![source, fork, hashes],
            )
            .map_err(error)?;
            Ok(())
        })?;
    }
    let mut after = 0;
    while after < at {
        let end = (after + COPY_EVENTS).min(at);
        chunk(connection, |tx| {
            tx.execute(
                "INSERT INTO timeline_events (\
                    session_id, branch_id, sequence, last_sequence, batch_end, kind, body, \
                    uuid_id, event_id, context_render, context_state, \
                    request_id, turn_id, input_id, submission_id, \
                    scope_kind, scope_timeline, scope_id, scope_status, \
                    epoch, source_branch, source_sequence, \
                    branch_interrupt, has_user\
                 ) \
                 SELECT ?2, branch_id, sequence, last_sequence, batch_end, kind, body, \
                        uuid_id, event_id, context_render, context_state, \
                        request_id, turn_id, input_id, submission_id, \
                        scope_kind, scope_timeline, scope_id, scope_status, \
                        epoch, source_branch, source_sequence, \
                        branch_interrupt, has_user \
                 FROM timeline_events \
                 WHERE session_id=?1 AND branch_id='main' AND sequence>?3 AND sequence<=?4",
                params![source, fork, sql_sequence(after)?, sql_sequence(end)?],
            )
            .map_err(error)?;
            tx.execute(
                "INSERT INTO timeline_output_ids (session_id, uuid_id, event_id, branch_id, physical_sequence, logical_sequence) \
                 SELECT ?2, uuid_id, event_id, branch_id, physical_sequence, logical_sequence FROM timeline_output_ids \
                 WHERE session_id=?1 AND branch_id='main' AND physical_sequence>?3 AND physical_sequence<=?4 AND logical_sequence<=?5",
                params![source, fork, sql_sequence(after)?, sql_sequence(end)?, cut],
            )
            .map_err(error)?;
            let mut statement = tx
                .prepare("SELECT kind,body FROM timeline_events WHERE session_id=?1 AND branch_id='main' AND sequence>?2 AND sequence<=?3 ORDER BY sequence")
                .map_err(error)?;
            let mut rows = statement
                .query(params![fork, sql_sequence(after)?, sql_sequence(end)?])
                .map_err(error)?;
            while let Some(row) = rows.next().map_err(error)? {
                let kind: String = row.get(0).map_err(error)?;
                if !crate::storage::members::needs_kind(&kind) {
                    continue;
                }
                let body: String = row.get(1).map_err(error)?;
                crate::storage::members::row(tx, fork, ROOT_BRANCH_ID, &kind, &body)?;
            }
            Ok(())
        })?;
        after = end;
    }
    let has_snapshots: bool = connection
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM timeline_snapshots \
             WHERE session_id=?1 AND branch_id='main' AND sequence<=?2)",
        )
        .map_err(error)?
        .query_row(params![source, cut], |row| row.get(0))
        .map_err(error)?;
    if has_snapshots {
        let mut after = 0;
        while after < at {
            let end = (after + COPY_SNAPSHOTS).min(at);
            chunk(connection, |tx| {
                tx.execute(
                    "INSERT INTO timeline_snapshots (session_id, branch_id, sequence, interpreter, uuid_id, event_id, state) \
                     SELECT ?2, branch_id, sequence, interpreter, uuid_id, event_id, state FROM timeline_snapshots \
                     WHERE session_id=?1 AND branch_id='main' AND sequence>?3 AND sequence<=?4",
                    params![source, fork, sql_sequence(after)?, sql_sequence(end)?],
                )
                .map_err(error)?;
                Ok(())
            })?;
            after = end;
        }
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(error)?;
    admission_chunk(connection, output_root, &mut resolved, |tx, root| {
        if reject_conflicting_id(tx, root, fork)? {
            return Ok(((), true));
        }
        insert_fork_session(tx, source, fork, record)?;
        if at > 0 {
            let forked = StoredEvent {
                event: Arc::new(AgentEvent {
                    id: uuid::Uuid::now_v7().to_string(),
                    sequence: at + 1,
                    create_at: dim_agent_runtime::core::unix_millis(),
                    tags: None,
                    parent_call_id: None,
                    kind: EventKind::SessionForked(SessionForkedData {}),
                }),
                trace: None,
                batch_end: at + 1,
            };
            let key = TimelineKey {
                session_id: fork.to_owned(),
                branch_id: ROOT_BRANCH_ID.into(),
            };
            let wire = codec::encode(&forked, std::iter::empty())?;
            insert_event(
                tx,
                &key,
                at + 1,
                forked.event.kind.key(),
                forked.event.context_flags(),
                &Row::Event {
                    record: Box::new(wire),
                },
            )?;
            tx.execute(
                "UPDATE timeline_branches SET sequence = ?2 WHERE session_id = ?1 AND branch_id = 'main'",
                params![fork, sql_sequence(at + 1)?],
            )
            .map_err(error)?;
        }
        finish_fork_session(tx, source, fork)?;
        Ok(((), false))
    })
}

pub(in crate::storage) struct ForkRow {
    pub(in crate::storage) last: u64,
    pub(in crate::storage) wires: Vec<WireEvent>,
}

pub(in crate::storage) fn read_fork_page(
    connection: &Connection,
    session: &str,
    branch: &str,
    after: u64,
    through: u64,
) -> Result<Vec<ForkRow>> {
    let rows: Vec<(u64, String)> = {
        let mut statement = connection
            .prepare_cached(
                "SELECT last_sequence, body FROM timeline_events \
                 WHERE session_id=?1 AND branch_id=?2 AND sequence>?3 AND sequence<=?4 \
                 ORDER BY sequence LIMIT 256",
            )
            .map_err(error)?;
        statement
            .query_map(
                params![
                    session,
                    branch,
                    sql_sequence(after)?,
                    sql_sequence(through)?
                ],
                |row| Ok((read_sequence(row, 0)?, row.get::<_, String>(1)?)),
            )
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?
    };
    rows.into_iter()
        .map(|(last, body)| {
            let row: Row = serde_json::from_str(&body).map_err(error)?;
            let wires = match row {
                Row::Event { record } => vec![*record],
                Row::Output {
                    turn_id,
                    request_id,
                    mut records,
                    ..
                } => {
                    if records.is_empty() {
                        return Err(error("output row has no records"));
                    }
                    for wire in &mut records {
                        let data = wire
                            .event
                            .get_mut("data")
                            .and_then(serde_json::Value::as_object_mut)
                            .ok_or_else(|| error("output data is missing"))?;
                        data.insert("turn_id".into(), turn_id.clone().into());
                        data.insert("request_id".into(), request_id.clone().into());
                    }
                    records
                }
            };
            Ok(ForkRow { last, wires })
        })
        .collect()
}

pub(in crate::storage) fn write_flat_event(
    connection: &Connection,
    session: &str,
    sources: &mut BTreeMap<usize, WireEvent>,
    flat: FlatEvent,
    hashes: &mut BTreeMap<String, &'static str>,
) -> Result<()> {
    let FlatEvent {
        index,
        event,
        batch_end,
        rewritten,
    } = flat;
    let mut wire = match index {
        Some(index) => sources
            .remove(&index)
            .ok_or_else(|| error("fork event source is missing"))?,
        None => WireEvent::plain(serde_json::Value::Null, batch_end),
    };
    wire.event = serde_json::to_value(&event).map_err(error)?;
    wire.batch_end = batch_end;
    if rewritten {
        wire.changes = None;
    }
    wire.externalize_arrays(connection, session)?;
    wire.externalize_response_output(connection, session)?;
    let row = Row::Event {
        record: Box::new(wire),
    };
    let body = serde_json::to_string(&row).map_err(error)?;
    let kind = event.kind.key();
    for (kind, hash) in row.wires()[0].references() {
        hashes.insert(hash.to_owned(), kind);
    }
    let columns = crate::storage::compact::EventColumns::from_row(kind, &row)?;
    insert_timeline_event_row(
        connection,
        session,
        ROOT_BRANCH_ID,
        event.sequence,
        event.sequence,
        batch_end,
        kind,
        &body,
        event.context_flags(),
        &columns,
    )?;
    if crate::storage::members::needs_kind(kind) {
        crate::storage::members::row(connection, session, ROOT_BRANCH_ID, kind, &body)?;
    }
    Ok(())
}

pub(in crate::storage) fn inline_fork_changes(
    connection: &Connection,
    session: &str,
    wire: &mut WireEvent,
    reader: &mut Reader,
    binary_hashes: bool,
) -> Result<()> {
    for (event, reference) in wire.arrays_mut() {
        let Some(array) = reference.take() else {
            continue;
        };
        crate::storage::arrays::check(connection, session, &array, binary_hashes)?;
        let changes = loop {
            if let Some(changes) = reader.array(connection, session, &array)? {
                break changes;
            }
            reader.begin_hold();
        };
        event
            .get_mut("data")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(|| error("event with changes has no data"))?
            .insert("changes".into(), changes);
    }
    Ok(())
}

pub(in crate::storage) fn copy_fork_content(
    connection: &Connection,
    source: &str,
    fork: &str,
    roots: &BTreeMap<String, &'static str>,
) -> Result<()> {
    if roots.is_empty() {
        return Ok(());
    }
    let closure = crate::storage::reclaim::closure(connection, source, roots)?;
    let hashes: Vec<&String> = closure.keys().collect();
    for chunk in hashes.chunks(COPY_CONTENT) {
        let encoded = serde_json::to_string(chunk).map_err(error)?;
        connection
            .execute(
                "INSERT OR IGNORE INTO timeline_content (session_id, hash, kind, body, refs, encoding) \
                 SELECT ?2, hash, kind, body, refs, encoding FROM timeline_content \
                 WHERE session_id=?1 AND hash IN (SELECT unhex(value) FROM json_each(?3) WHERE unhex(value) IS NOT NULL)",
                params![source, fork, encoded],
            )
            .map_err(error)?;
    }
    Ok(())
}

pub(in crate::storage) fn drop_visible_rows(tx: &Connection, session: &str) -> Result<usize> {
    let released = files::release(tx, session).map_err(error)?;
    tx.execute(
        "UPDATE agent_sessions SET leader_session_id=NULL WHERE leader_session_id=?1
         AND CASE WHEN json_valid(config) THEN json_extract(config, '$.collaborationRole') END IS NOT 'member'",
        [session],
    )
    .map_err(error)?;
    for table in [
        "session_output_owners",
        "session_grants",
        "session_worktrees",
        "session_metadata",
        "session_catalog",
        "session_owners",
        "timeline_branches",
        "agent_sessions",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE session_id=?1"),
            [session],
        )
        .map_err(error)?;
    }
    Ok(released)
}

pub(in crate::storage) fn drop_timeline_rows(
    connection: &mut Connection,
    session: &str,
    owned: impl Fn(&Connection) -> Result<bool>,
) -> Result<Option<()>> {
    for table in [
        "timeline_output_ids",
        "timeline_member_roots",
        "timeline_member_origins",
        "timeline_member_terminals",
        "timeline_member_nodes",
        "timeline_text",
        "timeline_text_watermarks",
        "timeline_snapshots",
        "timeline_events",
        "timeline_content",
        "timeline_array_elements",
    ] {
        let sql = format!(
            "DELETE FROM {table} WHERE rowid IN \
             (SELECT rowid FROM {table} WHERE session_id=?1 LIMIT 256)"
        );
        loop {
            let Some(deleted) = chunk_with_yield(connection, false, |tx| {
                if !owned(tx)? {
                    return Ok(None);
                }
                tx.prepare_cached(&sql)
                    .map_err(error)?
                    .execute([session])
                    .map_err(error)
                    .map(Some)
            })?
            else {
                return Ok(None);
            };
            if deleted == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    Ok(Some(()))
}

pub(in crate::storage) fn drop_session(
    connection: &mut Connection,
    session: &str,
) -> Result<usize> {
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(error)?;
    let released = chunk(connection, |tx| drop_visible_rows(tx, session))?;
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(error)?;
    drop_timeline_rows(connection, session, |_| Ok(true))?;
    Ok(released)
}

pub(in crate::storage) fn drop_fork_rows(connection: &mut Connection, fork: &str) -> Result<bool> {
    let unclaimed = |connection: &Connection, id: &str| -> Result<bool> {
        connection
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1)",
                [id],
                |row| row.get(0),
            )
            .map_err(error)
    };
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(error)?;
    if !chunk(connection, |tx| {
        if !unclaimed(tx, fork)? {
            return Ok(false);
        }
        drop_visible_rows(tx, fork)?;
        Ok(true)
    })? {
        return Ok(false);
    }
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(error)?;
    Ok(drop_timeline_rows(connection, fork, |tx| unclaimed(tx, fork))?.is_some())
}

pub(in crate::storage) async fn fork_references(
    db: &Arc<SqliteStorage>,
    source: &str,
    at: u64,
) -> Result<(BTreeMap<String, &'static str>, BTreeMap<String, u64>)> {
    let mut references = BTreeMap::new();
    let mut arrays = BTreeMap::new();
    let mut after = 0;
    loop {
        let (session, start, limit) = (source.to_owned(), after, sql_sequence(at)?);
        let rows = db
            .run_read(move |connection| {
                let mut query = connection
                    .prepare_cached(
                        "SELECT last_sequence, body FROM timeline_events \
                         WHERE session_id=?1 AND branch_id='main' AND sequence>?2 AND sequence<=?3 \
                         ORDER BY sequence LIMIT 256",
                    )
                    .map_err(error)?;
                query
                    .query_map(params![session, sql_sequence(start)?, limit], |row| {
                        Ok((read_sequence(row, 0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(error)
            })
            .await?;
        let Some((last, _)) = rows.last() else {
            break;
        };
        for (_, body) in &rows {
            if !crate::storage::codec::holds_references(body)? {
                continue;
            }
            let row: Row = serde_json::from_str(body).map_err(error)?;
            crate::storage::reclaim::collect_row_roots(&row, &mut references, &mut arrays)?;
        }
        after = *last;
    }
    for (id, length) in &arrays {
        let array = crate::storage::arrays::Reference {
            id: id.clone(),
            length: *length,
        };
        let session = source.to_owned();
        db.run_read(move |connection| {
            crate::storage::arrays::check(connection, &session, &array, true)
        })
        .await?;
        let mut after = 0;
        while after < *length {
            let end = after.saturating_add(COPY_CONTENT as u64).min(*length);
            let (session, id) = (source.to_owned(), id.clone());
            let hashes = db
                .run_read(move |connection| {
                    crate::storage::reclaim::array_element_refs_chunk(
                        connection, &session, &id, after, end,
                    )
                })
                .await?;
            for hash in hashes {
                crate::storage::reclaim::insert_expected(&mut references, hash, "array-element")?;
            }
            after = end;
        }
    }
    Ok((references, arrays))
}

impl SqliteTimelineStore {
    pub(crate) async fn fork_branch_session(
        &self,
        source: &str,
        fork: &str,
        segments: &[(String, u64)],
        facts: &crate::storage::fork_chain::ForkFacts,
        config: &str,
        defer_owner: bool,
    ) -> Result<()> {
        let (source, fork, record, segments, facts) = (
            source.to_owned(),
            fork.to_owned(),
            ForkRecord {
                config: config.to_owned(),
                defer_owner,
            },
            segments.to_vec(),
            facts.clone(),
        );
        let reset = fork.clone();
        let output_root = self.db.output_root.clone();
        let binary_hashes =
            self.db.format >= crate::storage::sqlite::FORMAT_BEFORE_CONTENT_COMPRESSION;
        let encoded = self.db.format > crate::storage::sqlite::FORMAT_BEFORE_CONTENT_COMPRESSION;
        let budget = self.content_budget;
        let copied = self
            .db
            .run_copy(move |connection| {
                copy_branch_fork(
                    connection,
                    &output_root,
                    &source,
                    &fork,
                    &segments,
                    &facts,
                    &record,
                    budget,
                    binary_hashes,
                    encoded,
                )
            })
            .await;
        if copied.is_ok() {
            self.db
                .defaults
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(reset, ROOT_BRANCH_ID.into());
        }
        copied
    }
}

pub(in crate::storage) async fn content_closure(
    db: &Arc<SqliteStorage>,
    source: &str,
    roots: BTreeMap<String, &'static str>,
) -> Result<BTreeMap<String, &'static str>> {
    if roots.is_empty() {
        return Ok(roots);
    }
    let source = source.to_owned();
    db.run_read(move |connection| crate::storage::reclaim::closure(connection, &source, &roots))
        .await
}
