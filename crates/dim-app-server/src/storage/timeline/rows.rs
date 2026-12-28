use super::*;

#[derive(Serialize, Deserialize)]
#[serde(tag = "encoding", rename_all = "lowercase", deny_unknown_fields)]
pub(in crate::storage) enum Row {
    Event {
        record: Box<WireEvent>,
    },
    Output {
        turn_id: String,
        request_id: String,
        started_at: u64,
        records: Vec<WireEvent>,
    },
}
impl Row {
    pub(in crate::storage) fn wires_mut(&mut self) -> &mut [WireEvent] {
        match self {
            Row::Event { record } => std::slice::from_mut(record),
            Row::Output { records, .. } => records,
        }
    }
    pub(in crate::storage) fn wires(&self) -> &[WireEvent] {
        match self {
            Row::Event { record } => std::slice::from_ref(record),
            Row::Output { records, .. } => records,
        }
    }
}
pub(in crate::storage) fn output_row(kind: &str) -> bool {
    matches!(kind, "step/text" | "step/thinking")
}
pub(in crate::storage) fn head(connection: &Connection, key: &TimelineKey) -> Result<u64> {
    connection
        .prepare_cached(
            "SELECT sequence FROM timeline_branches WHERE session_id = ?1 AND branch_id = ?2",
        )
        .map_err(error)?
        .query_row(params![key.session_id, key.branch_id], |row| {
            read_sequence(row, 0)
        })
        .map_err(error)
}
pub(in crate::storage) fn read_sequence(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}
pub(in crate::storage) fn sql_sequence(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(error)
}
pub(in crate::storage) fn sequence_value(value: i64) -> Result<u64> {
    u64::try_from(value).map_err(|_| error("invalid Timeline sequence"))
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::storage) enum OutputDirty {
    Clean,
    Insert,
    Update,
}

pub(in crate::storage) struct OutputRow {
    pub(in crate::storage) sequence: u64,
    pub(in crate::storage) last_sequence: u64,
    pub(in crate::storage) batch_end: u64,
    pub(in crate::storage) kind: String,
    pub(in crate::storage) flags: (bool, bool),
    pub(in crate::storage) bytes: usize,
    pub(in crate::storage) dirty: OutputDirty,
    pub(in crate::storage) row: Row,
}

#[expect(
    clippy::too_many_arguments,
    reason = "single shared v62 timeline_events row writer"
)]
pub(in crate::storage) fn insert_timeline_event_row(
    connection: &Connection,
    session: &str,
    branch: &str,
    sequence: u64,
    last_sequence: u64,
    batch_end: u64,
    kind: &str,
    body: &str,
    flags: (bool, bool),
    cols: &crate::storage::compact::EventColumns,
) -> Result<()> {
    connection
        .prepare_cached(
            "INSERT INTO timeline_events (\
                session_id, branch_id, sequence, last_sequence, batch_end, kind, body, \
                uuid_id, event_id, context_render, context_state, \
                request_id, turn_id, input_id, submission_id, \
                scope_kind, scope_timeline, scope_id, scope_status, \
                epoch, source_branch, source_sequence, \
                branch_interrupt, has_user\
             ) VALUES (\
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, \
                ?8, ?9, ?10, ?11, \
                ?12, ?13, ?14, ?15, \
                ?16, ?17, ?18, ?19, \
                ?20, ?21, ?22, \
                ?23, ?24\
             )",
        )
        .map_err(error)?
        .execute(params![
            session,
            branch,
            sql_sequence(sequence)?,
            sql_sequence(last_sequence)?,
            sql_sequence(batch_end.max(last_sequence))?,
            kind,
            body,
            cols.uuid_id,
            cols.event_id,
            i64::from(flags.0),
            i64::from(flags.1),
            cols.request_id,
            cols.turn_id,
            cols.input_id,
            cols.submission_id,
            cols.scope_kind,
            cols.scope_timeline,
            cols.scope_id,
            cols.scope_status,
            cols.epoch,
            cols.source_branch,
            cols.source_sequence,
            cols.branch_interrupt,
            cols.has_user,
        ])
        .map_err(error)?;
    Ok(())
}

pub(in crate::storage) struct PreparedImport {
    pub(in crate::storage) lists: Vec<Vec<Option<ListReferences>>>,
    pub(in crate::storage) content: Vec<ContentRow>,
}

pub(in crate::storage) fn prepare_import_events(records: &[StoredEvent]) -> Result<PreparedImport> {
    let mut lists = Vec::with_capacity(records.len());
    let mut content = Vec::new();
    let mut fresh: HashMap<String, Option<String>> = HashMap::new();
    let mut previous: Option<Previous> = None;
    for record in records {
        let Some(request) = codec::request(&record.event.kind) else {
            lists.push(Vec::new());
            continue;
        };
        let keep = previous
            .as_ref()
            .map_or(0, |prev| codec::prefix(prev, request));
        let parent = match &previous {
            Some(prev) if keep > 0 => {
                let mut address = prev
                    .refs
                    .list
                    .clone()
                    .ok_or_else(|| error("request list length mismatch"))?;
                let mut steps = prev.refs.length - keep;
                while steps > 0 {
                    address = fresh
                        .get(&address)
                        .and_then(|parent| parent.clone())
                        .ok_or_else(|| error("request list length mismatch"))?;
                    steps -= 1;
                }
                Some(address)
            }
            _ => None,
        };
        let refs = codec::encode_list_sqlite(
            request,
            keep,
            parent,
            previous.as_ref(),
            &mut content,
            &mut fresh,
        )?;
        let current = Previous {
            sequence: record.event.sequence,
            values: Values::Written(request.clone()),
            refs: refs.clone(),
        };
        let mut record_lists = vec![Some(refs)];
        for draft in codec::drafts(&record.trace) {
            let list = codec::request(&draft.kind)
                .map(|draft_req| {
                    let keep = codec::prefix(&current, draft_req);
                    let parent = if keep > 0 {
                        let mut address = current
                            .refs
                            .list
                            .clone()
                            .ok_or_else(|| error("request list length mismatch"))?;
                        let mut steps = current.refs.length - keep;
                        while steps > 0 {
                            address = fresh
                                .get(&address)
                                .and_then(|parent| parent.clone())
                                .ok_or_else(|| error("request list length mismatch"))?;
                            steps -= 1;
                        }
                        Some(address)
                    } else {
                        None
                    };
                    codec::encode_list_sqlite(
                        draft_req,
                        keep,
                        parent,
                        Some(&current),
                        &mut content,
                        &mut fresh,
                    )
                })
                .transpose()?;
            record_lists.push(list);
        }
        lists.push(record_lists);
        previous = Some(current);
    }
    Ok(PreparedImport { lists, content })
}

pub fn insert_imported_event(
    connection: &Connection,
    session: &str,
    branch: &str,
    record: &StoredEvent,
) -> Result<()> {
    let event = &record.event;
    let sequence = event.sequence;
    let batch_end = record.batch_end.max(sequence);
    let mut value = serde_json::to_value(event.as_ref()).map_err(error)?;
    let row = match &event.kind {
        EventKind::Text(data) | EventKind::Thinking(data) => {
            let fields = value["data"]
                .as_object_mut()
                .ok_or_else(|| error("output data is missing in imported event"))?;
            fields.remove("turn_id");
            fields.remove("request_id");
            Row::Output {
                turn_id: data.turn_id.clone(),
                request_id: data.request_id.clone(),
                started_at: event.create_at,
                records: vec![WireEvent::plain(value, batch_end)],
            }
        }
        _ => Row::Event {
            record: Box::new(WireEvent::plain(value, batch_end)),
        },
    };
    let kind = event.kind.key();
    let cols = crate::storage::compact::EventColumns::from_row(kind, &row)?;
    let body = serde_json::to_string(&row).map_err(error)?;
    insert_timeline_event_row(
        connection,
        session,
        branch,
        sequence,
        sequence,
        batch_end,
        kind,
        &body,
        event.context_flags(),
        &cols,
    )
}

pub(in crate::storage) fn json_len<T: Serialize>(value: &T) -> Result<usize> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).map_err(error)?;
    Ok(counter.0)
}

pub(in crate::storage) fn flush_output(
    connection: &Connection,
    session: &str,
    branch: &str,
    output: &mut OutputRow,
) -> Result<()> {
    match output.dirty {
        OutputDirty::Clean => return Ok(()),
        OutputDirty::Insert => {
            let body = serde_json::to_string(&output.row).map_err(error)?;
            debug_assert_eq!(body.len(), output.bytes);
            let cols = crate::storage::compact::EventColumns::from_row(&output.kind, &output.row)?;
            insert_timeline_event_row(
                connection,
                session,
                branch,
                output.sequence,
                output.last_sequence,
                output.batch_end,
                &output.kind,
                &body,
                output.flags,
                &cols,
            )?;
        }
        OutputDirty::Update => {
            let body = serde_json::to_string(&output.row).map_err(error)?;
            debug_assert_eq!(body.len(), output.bytes);
            connection
                .prepare_cached(
                    "UPDATE timeline_events SET last_sequence = ?3, batch_end = ?4, body = ?5 WHERE session_id = ?1 AND branch_id = ?2 AND sequence = ?6",
                )
                .map_err(error)?
                .execute(params![
                    session,
                    branch,
                    sql_sequence(output.last_sequence)?,
                    sql_sequence(output.batch_end.max(output.last_sequence))?,
                    body,
                    sql_sequence(output.sequence)?,
                ])
                .map_err(error)?;
        }
    }
    output.dirty = OutputDirty::Clean;
    Ok(())
}

pub(in crate::storage) fn write_batch(
    connection: &Connection,
    batch: &TimelineBatch,
    lists: &[Vec<Option<ListReferences>>],
    default: &str,
    outputs: &mut BTreeMap<String, OutputRow>,
    non_output_branches: &mut BTreeSet<String>,
) -> Result<()> {
    #[cfg(test)]
    if let Some(fault) = batch.fault {
        fault("write");
    }
    let mut sequence = head(connection, &batch.key)?;
    for (record, lists) in batch.events.iter().zip(lists) {
        if record.event.sequence != sequence + 1 {
            return Err(error("Timeline sequence is not contiguous"));
        }
        sequence += 1;
        let mut wire = codec::encode(record, lists.iter().cloned())?;
        let kind = record.event.kind.key();
        if !output_row(kind) {
            non_output_branches.insert(batch.key.branch_id.clone());
        }
        wire.externalize_arrays(connection, &batch.key.session_id)?;
        wire.externalize_response_output(connection, &batch.key.session_id)?;
        match &record.event.kind {
            EventKind::Text(data) | EventKind::Thinking(data) => {
                if !outputs.contains_key(&batch.key.branch_id) {
                    let previous: Option<(u64, u64, u64, String, String, i64, i64)> = connection
                        .prepare_cached("SELECT sequence, last_sequence, batch_end, kind, body, context_render, context_state FROM timeline_events WHERE session_id = ?1 AND branch_id = ?2 ORDER BY sequence DESC LIMIT 1")
                        .map_err(error)?
                        .query_row(params![batch.key.session_id, batch.key.branch_id], |row| {
                            Ok((
                                read_sequence(row, 0)?,
                                read_sequence(row, 1)?,
                                read_sequence(row, 2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                                row.get(6)?,
                            ))
                        })
                        .optional()
                        .map_err(error)?;
                    if let Some((
                        sequence,
                        last_sequence,
                        batch_end,
                        previous_kind,
                        body,
                        render,
                        state,
                    )) = previous
                        && previous_kind == kind
                        && body.len() < 4096
                    {
                        let row: Row = serde_json::from_str(&body).map_err(error)?;
                        let bytes = json_len(&row)?;
                        outputs.insert(
                            batch.key.branch_id.clone(),
                            OutputRow {
                                sequence,
                                last_sequence,
                                batch_end,
                                kind: previous_kind,
                                flags: (render != 0, state != 0),
                                bytes,
                                dirty: OutputDirty::Clean,
                                row,
                            },
                        );
                    }
                }
                let merge_sequence = outputs.get(&batch.key.branch_id).and_then(|previous| {
                    let Row::Output {
                        turn_id,
                        request_id,
                        started_at,
                        ..
                    } = &previous.row
                    else {
                        return None;
                    };
                    (previous.kind == kind
                        && previous.bytes < 4096
                        && *turn_id == data.turn_id
                        && *request_id == data.request_id
                        && record.event.create_at.saturating_sub(*started_at) < 1000)
                        .then_some(previous.sequence)
                });
                let physical = merge_sequence.unwrap_or(sequence);
                let output_data = wire.event["data"]
                    .as_object_mut()
                    .ok_or_else(|| error("output data is missing in event encoding"))?;
                output_data.remove("turn_id");
                output_data.remove("request_id");
                crate::storage::identities::insert(
                    connection,
                    &batch.key.session_id,
                    &batch.key.branch_id,
                    physical,
                    &record.event.id,
                    sequence,
                )?;
                if merge_sequence.is_some() {
                    let previous = outputs
                        .get_mut(&batch.key.branch_id)
                        .expect("merge target exists");
                    let added = 1 + json_len(&wire)?;
                    let Row::Output { records, .. } = &mut previous.row else {
                        unreachable!("output cache holds output rows")
                    };
                    records.push(wire);
                    previous.last_sequence = sequence;
                    previous.batch_end = previous.batch_end.max(record.batch_end.max(sequence));
                    previous.bytes += added;
                    if previous.dirty == OutputDirty::Clean {
                        previous.dirty = OutputDirty::Update;
                    }
                    continue;
                }
                if let Some(mut previous) = outputs.remove(&batch.key.branch_id) {
                    flush_output(
                        connection,
                        &batch.key.session_id,
                        &batch.key.branch_id,
                        &mut previous,
                    )?;
                }
                let row = Row::Output {
                    turn_id: data.turn_id.clone(),
                    request_id: data.request_id.clone(),
                    started_at: record.event.create_at,
                    records: vec![wire],
                };
                let bytes = json_len(&row)?;
                outputs.insert(
                    batch.key.branch_id.clone(),
                    OutputRow {
                        sequence,
                        last_sequence: sequence,
                        batch_end: record.batch_end.max(sequence),
                        kind: kind.into(),
                        flags: record.event.context_flags(),
                        bytes,
                        dirty: OutputDirty::Insert,
                        row,
                    },
                );
            }
            _ => {
                if let Some(mut previous) = outputs.remove(&batch.key.branch_id) {
                    flush_output(
                        connection,
                        &batch.key.session_id,
                        &batch.key.branch_id,
                        &mut previous,
                    )?;
                }
                insert_event(
                    connection,
                    &batch.key,
                    sequence,
                    kind,
                    record.event.context_flags(),
                    &Row::Event {
                        record: Box::new(wire),
                    },
                )?;
            }
        }
        crate::storage::members::event(
            connection,
            &batch.key.session_id,
            &batch.key.branch_id,
            &record.event,
        )?;
        if let EventKind::BranchCreate(data) = &record.event.kind {
            let info = BranchRecord {
                id: data.branch.clone(),
                parent: Some(batch.key.branch_id.clone()),
                branch_point: Some(match data.at {
                    BranchCreateAt::Sequence { sequence } => sequence,
                    BranchCreateAt::Create {} => sequence,
                }),
                create_anchor: Some(sequence),
                title: Some(dim_agent_types::branch_title(
                    data.title.as_deref(),
                    &data.prompt,
                )),
            };
            insert_branch(connection, &batch.key.session_id, &info)?;
        }
        if let EventKind::BranchDefault(data) = &record.event.kind {
            if let Some(output) = outputs.get_mut(&data.branch) {
                flush_output(connection, &batch.key.session_id, &data.branch, output)?;
            }
            crate::storage::catalog::refresh_activity(
                connection,
                &batch.key.session_id,
                &data.branch,
            )?;
        }
    }
    connection
        .prepare_cached(
            "UPDATE timeline_branches SET sequence = ?3 WHERE session_id = ?1 AND branch_id = ?2",
        )
        .map_err(error)?
        .execute(params![
            batch.key.session_id,
            batch.key.branch_id,
            sql_sequence(sequence)?
        ])
        .map_err(error)?;
    if batch.key.branch_id == default
        && let Some(last) = batch
            .events
            .iter()
            .rev()
            .find(|record| crate::storage::catalog::activity(&record.event.kind))
    {
        connection
            .execute(
                "UPDATE session_catalog SET updated_at_ms=?2 WHERE session_id=?1",
                params![batch.key.session_id, sql_sequence(last.event.create_at)?],
            )
            .map_err(error)?;
    }
    if batch.key.branch_id == ROOT_BRANCH_ID
        && batch.events.first().is_some_and(|record| record.event.sequence <= 256)
        && batch.events.iter().any(|record| {
            matches!(&record.event.kind, EventKind::InputMessage(input) if input.user.is_some())
        })
    {
        if let Some(output) = outputs.get_mut(ROOT_BRANCH_ID) {
            flush_output(connection, &batch.key.session_id, ROOT_BRANCH_ID, output)?;
        }
        crate::storage::catalog::refresh_preview(connection, &batch.key.session_id)?;
    }
    Ok(())
}
pub(in crate::storage) fn insert_event(
    connection: &Connection,
    key: &TimelineKey,
    sequence: u64,
    kind: &str,
    flags: (bool, bool),
    row: &Row,
) -> Result<usize> {
    let body = serde_json::to_string(row).map_err(error)?;
    let batch_end = match row {
        Row::Event { record } => record.batch_end.max(sequence),
        Row::Output { .. } => sequence,
    };
    let cols = crate::storage::compact::EventColumns::from_row(kind, row)?;
    insert_timeline_event_row(
        connection,
        &key.session_id,
        &key.branch_id,
        sequence,
        sequence,
        batch_end,
        kind,
        &body,
        flags,
        &cols,
    )?;
    Ok(body.len())
}
pub(in crate::storage) struct Fetched {
    pub(in crate::storage) first: u64,
    pub(in crate::storage) last: u64,
    pub(in crate::storage) kind: String,
    pub(in crate::storage) wires: VecDeque<WireEvent>,
    pub(in crate::storage) records: Vec<StoredEvent>,
}
impl Fetched {
    pub(in crate::storage) fn parse(
        first: u64,
        last: u64,
        kind: String,
        body: &str,
    ) -> Result<Self> {
        let row: Row = serde_json::from_str(body).map_err(error)?;
        let wires = match row {
            Row::Event { record } => VecDeque::from([*record]),
            Row::Output {
                turn_id,
                request_id,
                records,
                ..
            } => {
                if !output_row(&kind) {
                    return Err(error("output row has invalid event kind"));
                }
                records
                    .into_iter()
                    .map(|mut wire| {
                        let data = wire.event["data"]
                            .as_object_mut()
                            .ok_or_else(|| error("output data is missing"))?;
                        data.insert("turn_id".into(), turn_id.clone().into());
                        data.insert("request_id".into(), request_id.clone().into());
                        Ok(wire)
                    })
                    .collect::<Result<_>>()?
            }
        };
        Ok(Self {
            first,
            last,
            kind,
            wires,
            records: vec![],
        })
    }
}
pub(in crate::storage) struct Rows {
    pub(in crate::storage) fetched: VecDeque<Fetched>,
    pub(in crate::storage) decoded: Vec<Fetched>,
}
impl Rows {
    pub(in crate::storage) fn fetch(
        connection: &Connection,
        key: &TimelineKey,
        range: &RangeInclusive<u64>,
    ) -> Result<Self> {
        let mut query = connection.prepare_cached("SELECT sequence, last_sequence, kind, body FROM timeline_events WHERE session_id = ?1 AND branch_id = ?2 AND sequence >= coalesce((SELECT max(sequence) FROM timeline_events WHERE session_id = ?1 AND branch_id = ?2 AND sequence <= ?3), ?3) AND sequence <= ?4 AND last_sequence >= ?3 ORDER BY sequence").map_err(error)?;
        let rows = query
            .query_map(
                params![
                    key.session_id,
                    key.branch_id,
                    sql_sequence(*range.start())?,
                    sql_sequence(*range.end())?
                ],
                |row| {
                    Ok((
                        read_sequence(row, 0)?,
                        read_sequence(row, 1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .map_err(error)?;
        let fetched = rows
            .map(|row| {
                let (first, last, kind, body) = row.map_err(error)?;
                Fetched::parse(first, last, kind, &body)
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            fetched,
            decoded: vec![],
        })
    }
    pub(in crate::storage) fn advance(
        &mut self,
        connection: &Connection,
        session: &str,
        reader: &mut Reader,
    ) -> Result<bool> {
        while let Some(row) = self.fetched.front_mut() {
            while let Some(wire) = row.wires.pop_front() {
                match reader.decode(connection, session, wire)? {
                    Ok(record) => row.records.push(record),
                    Err(wire) => {
                        row.wires.push_front(wire);
                        return Ok(false);
                    }
                }
            }
            let row = self.fetched.pop_front().expect("row is being decoded");
            if row.records.is_empty()
                || row
                    .records
                    .iter()
                    .any(|record| record.event.kind.key() != row.kind)
            {
                return Err(error("stored event kind does not match row"));
            }
            self.decoded.push(row);
        }
        Ok(true)
    }
    pub(in crate::storage) fn records(
        &mut self,
        range: &RangeInclusive<u64>,
        boundary: bool,
    ) -> Result<Vec<StoredEvent>> {
        let mut records = vec![];
        for row in std::mem::take(&mut self.decoded) {
            if row.records.first().unwrap().event.sequence != row.first
                || row.records.last().unwrap().event.sequence != row.last
                || row
                    .records
                    .windows(2)
                    .any(|pair| pair[0].event.sequence + 1 != pair[1].event.sequence)
            {
                return Err(error("stored output sequence range is invalid"));
            }
            records.extend(
                row.records
                    .into_iter()
                    .filter(|record| range.contains(&record.event.sequence)),
            );
        }
        if boundary
            && records
                .last()
                .is_some_and(|record| record.batch_end > *range.end())
        {
            return Err(AgentError::InvalidInput(format!(
                "sequence {} is inside an atomic batch",
                range.end()
            )));
        }
        if boundary && *range.start() > 0 && records.len() as u64 != range.end() - range.start() + 1
        {
            return Err(error("Timeline read contains a sequence gap"));
        }
        Ok(records)
    }
}
pub(in crate::storage) async fn holds<S: Send + 'static>(
    db: &Arc<SqliteStorage>,
    reader: &mut Reader,
    state: S,
    step: impl Fn(&Connection, &mut Reader, &mut S) -> Result<bool> + Send + Sync + 'static,
) -> Result<S> {
    let step = Arc::new(step);
    let mut state = state;
    loop {
        let (step, mut owned) = (step.clone(), std::mem::take(reader));
        let (result, owned, returned) = db
            .run_read(move |connection| {
                owned.begin_hold();
                let result = step(connection, &mut owned, &mut state);
                Ok((result, owned, state))
            })
            .await?;
        *reader = owned;
        state = returned;
        if result? {
            return Ok(state);
        }
    }
}
pub(in crate::storage) async fn read_range(
    db: &Arc<SqliteStorage>,
    reader: &mut Reader,
    key: &TimelineKey,
    range: RangeInclusive<u64>,
    boundary: bool,
) -> Result<Vec<StoredEvent>> {
    if range.is_empty() {
        return Ok(vec![]);
    }
    let (key, fetch) = (key.clone(), range.clone());
    let rows = holds(
        db,
        reader,
        None,
        move |connection, reader, rows: &mut Option<Rows>| {
            let rows = match rows {
                Some(rows) => rows,
                None => rows.insert(Rows::fetch(connection, &key, &fetch)?),
            };
            rows.advance(connection, &key.session_id, reader)
        },
    )
    .await?;
    rows.expect("a finished read fetched its rows")
        .records(&range, boundary)
}
