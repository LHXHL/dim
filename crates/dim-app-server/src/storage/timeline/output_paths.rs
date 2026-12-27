use super::*;

pub(in crate::storage) fn case_conflicts(
    connection: &Connection,
    candidate: &str,
) -> Result<Vec<String>> {
    let mut rows = Vec::new();
    let mut statement = connection
        .prepare_cached(
            "SELECT session_id FROM agent_sessions WHERE session_id = ?1 COLLATE NOCASE",
        )
        .map_err(error)?;
    for row in statement
        .query_map([candidate], |row| row.get::<_, String>(0))
        .map_err(error)?
    {
        rows.push(row.map_err(error)?);
    }
    Ok(rows)
}

pub(in crate::storage) fn non_ascii_word_conflicts(connection: &Connection) -> Result<Vec<String>> {
    let mut rows = Vec::new();
    let mut statement = connection
        .prepare_cached(
            "SELECT session_id FROM agent_sessions WHERE session_id GLOB '*[^0-9A-Za-z_-]*'",
        )
        .map_err(error)?;
    for row in statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(error)?
    {
        rows.push(row.map_err(error)?);
    }
    Ok(rows)
}

pub(in crate::storage) fn casefold_name(name: &str) -> String {
    name.chars()
        .filter(|c| !is_default_ignorable(*c))
        .collect::<String>()
        .to_lowercase()
        .to_uppercase()
        .to_ascii_lowercase()
}

pub(in crate::storage) fn is_default_ignorable(c: char) -> bool {
    matches!(c as u32,
        0x00AD | 0x034F | 0x061C | 0x115F..=0x1160 | 0x17B4..=0x17B5 | 0x180B..=0x180F
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0x3164
        | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFF8
        | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0000..=0xE0FFF)
}

pub(in crate::storage) fn windows_lower(stored: &str) -> String {
    stored
        .chars()
        .map(|c| match c {
            'A'..='Z' => c.to_ascii_lowercase(),
            '\u{130}' | '\u{131}' => 'i',
            '\u{17F}' => 's',
            '\u{212A}' => 'k',
            other => other,
        })
        .collect()
}

pub(in crate::storage) fn windows_names_share(one: &str, other: &str) -> bool {
    let windows_name = |name: &str| {
        windows_lower(
            name.split(':')
                .next()
                .unwrap_or(name)
                .trim_end_matches(['.', ' ']),
        )
    };
    let (one, other) = (windows_name(one), windows_name(other));
    one == other || windows_8_3_share(&one, &other) || windows_8_3_share(&other, &one)
}

pub(in crate::storage) fn windows_8_3_share(short: &str, long: &str) -> bool {
    long.len() > 8 && short.len() <= 8 && windows_8_3_collides(short, long)
}

pub(in crate::storage) fn components_share(one: &str, other: &str) -> bool {
    casefold_name(one) == casefold_name(other) || windows_names_share(one, other)
}

pub(in crate::storage) fn windows_8_3_collides(stem: &str, candidate: &str) -> bool {
    let Some((stem, tail)) = stem.rsplit_once('~') else {
        return false;
    };
    if stem.is_empty()
        || !matches!(tail.bytes().next(), Some(b'1'..=b'9'))
        || !tail.bytes().all(|digit| digit.is_ascii_digit())
    {
        return false;
    }
    if candidate.starts_with(stem) {
        return true;
    }
    let letters: Vec<char> = stem.chars().collect();
    letters.len() >= 5
        && letters[letters.len() - 4..]
            .iter()
            .all(|c| c.is_ascii_hexdigit())
        && candidate.starts_with(&letters[..letters.len() - 4].iter().collect::<String>())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::storage) enum VolumeAnchor {
    Posix,
    Disk(char),
    Unc(String, String),
    Volume,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::storage) struct Destination {
    pub(in crate::storage) anchor: VolumeAnchor,
    pub(in crate::storage) segments: Vec<String>,
    pub(in crate::storage) undecidable: bool,
}

impl Destination {
    pub(in crate::storage) fn decided(anchor: VolumeAnchor, segments: Vec<String>) -> Self {
        Self {
            anchor,
            segments,
            undecidable: false,
        }
    }
    pub(in crate::storage) fn undecidable() -> Self {
        Self {
            anchor: VolumeAnchor::Volume,
            segments: Vec::new(),
            undecidable: true,
        }
    }
}

pub(in crate::storage) struct OutputRoot {
    pub(in crate::storage) posix: Vec<Destination>,
    pub(in crate::storage) windows: Vec<Destination>,
}

pub(in crate::storage) enum Prefix {
    Disk(char),
    Unc(String, String),
    Rooted,
    Device,
    DriveRelative(char),
    Malformed,
    Join,
}

pub(in crate::storage) fn ascii_prefix_insensitive(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

pub(in crate::storage) fn split_unc(text: &str) -> Option<(Prefix, &str)> {
    let mut parts = text.splitn(3, ['/', '\\']);
    let host = parts.next()?;
    let share = parts.next()?;
    if host.is_empty() || share.is_empty() {
        return None;
    }
    let rest = parts.next().unwrap_or("");
    Some((Prefix::Unc(host.to_lowercase(), share.to_lowercase()), rest))
}

pub(in crate::storage) fn windows_prefix(text: &str) -> (Prefix, &str) {
    let separator = |byte: u8| byte == b'/' || byte == b'\\';
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && separator(bytes[0]) && separator(bytes[1]) {
        let rest = text[2..].trim_start_matches(['/', '\\']);
        if let Some(device) = rest.strip_prefix('?') {
            let device = device.trim_start_matches(['/', '\\']);
            if ascii_prefix_insensitive(device, "unc") {
                let after = device[3..].trim_start_matches(['/', '\\']);
                if let Some((anchor, tail)) = split_unc(after) {
                    return (anchor, tail);
                }
                return (Prefix::Device, "");
            }
            let device_bytes = device.as_bytes();
            if device_bytes.len() >= 2
                && device_bytes[1] == b':'
                && device_bytes[0].is_ascii_alphabetic()
            {
                let tail = device[2..].trim_start_matches(['/', '\\']);
                return (
                    Prefix::Disk((device_bytes[0] as char).to_ascii_uppercase()),
                    tail,
                );
            }
            return (Prefix::Device, "");
        }
        if rest.starts_with('.') {
            return (Prefix::Device, "");
        }
        if let Some((anchor, tail)) = split_unc(rest) {
            return (anchor, tail);
        }
        return (Prefix::Malformed, "");
    }
    if bytes.first().is_some_and(|byte| separator(*byte)) {
        return (Prefix::Rooted, text[1..].trim_start_matches(['/', '\\']));
    }
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        if bytes.len() >= 3 && separator(bytes[2]) {
            return (
                Prefix::Disk(letter),
                text[3..].trim_start_matches(['/', '\\']),
            );
        }
        return (Prefix::DriveRelative(letter), &text[2..]);
    }
    (Prefix::Join, text)
}

pub(in crate::storage) const RESOLUTION_STATES: usize = 16;

pub(in crate::storage) fn advance_windows(
    states: Vec<Vec<String>>,
    segment: &str,
) -> Option<Vec<Vec<String>>> {
    let trimmed = segment.trim_end_matches(['.', ' ']);
    if trimmed.is_empty()
        && !matches!(segment, "" | "." | "..")
        && states.len() * 2 > RESOLUTION_STATES
    {
        return None;
    }
    let mut advanced = Vec::new();
    for state in states {
        if segment.is_empty() || segment == "." {
            advanced.push(state);
            continue;
        }
        if segment == ".." {
            let mut state = state;
            state.pop();
            advanced.push(state);
            continue;
        }
        if trimmed.is_empty() {
            let mut resolved = state.clone();
            if segment.starts_with("..") {
                resolved.pop();
            }
            advanced.push(resolved);
            let mut literal = state;
            literal.push(segment.into());
            advanced.push(literal);
            continue;
        }
        let mut state = state;
        state.push(segment.into());
        advanced.push(state);
    }
    Some(advanced)
}

pub(in crate::storage) fn advance_posix(state: &mut Vec<String>, segment: &str) {
    if segment.is_empty() || segment == "." {
        return;
    }
    if segment == ".." {
        state.pop();
        return;
    }
    state.push(segment.into());
}

pub(in crate::storage) fn posix_destination(root: &Destination, stored: &str) -> Destination {
    let (mut segments, anchor) = if stored.starts_with('/') {
        (Vec::new(), VolumeAnchor::Posix)
    } else {
        (root.segments.clone(), root.anchor.clone())
    };
    for segment in stored.split('/') {
        advance_posix(&mut segments, segment);
    }
    Destination::decided(anchor, segments)
}

pub(in crate::storage) fn windows_destinations(
    root: &Destination,
    stored: &str,
) -> Vec<Destination> {
    let (prefix, text) = windows_prefix(stored);
    if let Prefix::DriveRelative(letter) = prefix {
        if root.anchor == VolumeAnchor::Disk(letter) || root.anchor == VolumeAnchor::Volume {
            return vec![Destination::undecidable()];
        }
        return Vec::new();
    }
    if matches!(prefix, Prefix::Device | Prefix::Malformed) {
        return vec![Destination::undecidable()];
    }
    let anchor = match &prefix {
        Prefix::Join | Prefix::Rooted => root.anchor.clone(),
        Prefix::Disk(letter) => VolumeAnchor::Disk(*letter),
        Prefix::Unc(host, share) => VolumeAnchor::Unc(host.clone(), share.clone()),
        Prefix::DriveRelative(_) | Prefix::Device | Prefix::Malformed => {
            unreachable!()
        }
    };
    if anchors_disjoint(&anchor, &root.anchor) {
        return Vec::new();
    }
    let mut states = if matches!(prefix, Prefix::Join) {
        vec![root.segments.clone()]
    } else {
        vec![Vec::new()]
    };
    for segment in text.split(['/', '\\']) {
        let Some(advanced) = advance_windows(states, segment) else {
            return vec![Destination::undecidable()];
        };
        states = advanced;
    }
    states
        .into_iter()
        .map(|segments| Destination::decided(anchor.clone(), segments))
        .collect()
}

pub(in crate::storage) fn windows_root(text: &str) -> Destination {
    let (prefix, rest) = windows_prefix(text);
    let mut segments: Vec<String> = Vec::new();
    for segment in rest.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            segments.pop();
            continue;
        }
        segments.push(segment.into());
    }
    let anchor = match prefix {
        Prefix::Disk(letter) => VolumeAnchor::Disk(letter),
        Prefix::Unc(host, share) => VolumeAnchor::Unc(host, share),
        _ => VolumeAnchor::Volume,
    };
    Destination::decided(anchor, segments)
}

pub(in crate::storage) fn posix_root(text: &str) -> Destination {
    let mut segments: Vec<String> = Vec::new();
    for segment in text.split('/') {
        advance_posix(&mut segments, segment);
    }
    Destination::decided(VolumeAnchor::Posix, segments)
}

pub(in crate::storage) fn real_root_forms(output_root: &Path) -> Vec<PathBuf> {
    let absolute = std::env::current_dir()
        .map(|cwd| cwd.join(output_root))
        .unwrap_or_else(|_| output_root.to_path_buf());
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut existing = absolute.as_path();
    loop {
        match existing.canonicalize() {
            Ok(canonical) => {
                let mut form = canonical;
                for component in missing.iter().rev() {
                    form.push(component);
                }
                let mut forms = vec![absolute];
                if form != forms[0] {
                    forms.push(form);
                }
                return forms;
            }
            Err(_) => {
                let Some(parent) = existing.parent() else {
                    return vec![absolute];
                };
                match existing.file_name() {
                    Some(name) => missing.push(name.to_os_string()),
                    None => return vec![absolute],
                }
                existing = parent;
            }
        }
    }
}

pub(in crate::storage) fn output_root_destinations(output_root: &Path) -> OutputRoot {
    #[cfg(feature = "testing")]
    testing::resolution(output_root);
    let mut posix = Vec::new();
    let mut windows = Vec::new();
    for form in real_root_forms(output_root) {
        let text = form.to_string_lossy().into_owned();
        for destination in [posix_root(&text), windows_root(&text)] {
            let targets = if destination.anchor == VolumeAnchor::Posix {
                &mut posix
            } else {
                &mut windows
            };
            if !targets.contains(&destination) {
                targets.push(destination);
            }
        }
    }
    OutputRoot { posix, windows }
}

pub(in crate::storage) fn anchors_disjoint(one: &VolumeAnchor, other: &VolumeAnchor) -> bool {
    match (one, other) {
        (VolumeAnchor::Posix, anchor) | (anchor, VolumeAnchor::Posix) => {
            *anchor != VolumeAnchor::Posix
        }
        (VolumeAnchor::Disk(a), VolumeAnchor::Disk(b)) => a != b,
        (VolumeAnchor::Unc(host_a, share_a), VolumeAnchor::Unc(host_b, share_b)) => {
            host_a != host_b || share_a != share_b
        }
        _ => false,
    }
}

pub(in crate::storage) fn branch_overlaps_candidate(
    branch: &Destination,
    root: &Destination,
    candidate: &str,
) -> bool {
    if branch.undecidable {
        return true;
    }
    if anchors_disjoint(&branch.anchor, &root.anchor) {
        return false;
    }
    let unc = |anchor: &VolumeAnchor| matches!(anchor, VolumeAnchor::Unc(_, _));
    if unc(&branch.anchor) != unc(&root.anchor) {
        return true;
    }
    let length = branch.segments.len().min(root.segments.len() + 1);
    for position in 0..length {
        let root_component = if position < root.segments.len() {
            root.segments[position].as_str()
        } else {
            candidate
        };
        if !components_share(&branch.segments[position], root_component) {
            return false;
        }
    }
    true
}

pub(in crate::storage) fn shares_output_directory(
    root: &OutputRoot,
    stored: &str,
    candidate: &str,
) -> bool {
    for form in &root.posix {
        let branch = posix_destination(form, stored);
        if branch_overlaps_candidate(&branch, form, candidate) {
            return true;
        }
    }
    for form in &root.windows {
        for branch in windows_destinations(form, stored) {
            if branch_overlaps_candidate(&branch, form, candidate) {
                return true;
            }
        }
    }
    false
}

pub(in crate::storage) fn create_session(
    connection: &Connection,
    output_root: Option<&OutputRoot>,
    session: &str,
    config: &SessionConfig,
    leader: Option<&str>,
    origin: SessionOrigin,
) -> Result<bool> {
    dim_agent_runtime::check_new_session_id(session)?;
    if reject_conflicting_id(connection, output_root, session)? {
        return Ok(true);
    }
    let config = serde_json::to_string(config).map_err(error)?;
    connection
        .execute(
            "INSERT INTO agent_sessions (session_id, config, created_at_ms, leader_session_id, origin) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                session,
                config,
                sql_sequence(dim_agent_runtime::core::unix_millis())?,
                leader,
                origin.as_str()
            ],
        )
        .map_err(error)?;
    let info = BranchRecord {
        id: ROOT_BRANCH_ID.into(),
        parent: None,
        branch_point: None,
        create_anchor: None,
        title: None,
    };
    insert_branch(connection, session, &info)?;
    crate::storage::catalog::create(connection, session)?;
    Ok(false)
}
pub(in crate::storage) fn origin_from_stored(text: &str) -> Result<SessionOrigin> {
    SessionOrigin::from_stored(text)
        .ok_or_else(|| error(format!("Session origin {text:?} is not a stored origin")))
}
pub(in crate::storage) fn stored_origin(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> Result<SessionOrigin> {
    origin_from_stored(&row.get::<_, String>(index).map_err(error)?)
}
pub(in crate::storage) fn insert_branch(
    connection: &Connection,
    session: &str,
    info: &BranchRecord,
) -> Result<()> {
    connection
        .prepare_cached("INSERT INTO timeline_branches VALUES (?1, ?2, ?3, 0)")
        .map_err(error)?
        .execute(params![
            session,
            info.id,
            serde_json::to_string(info).map_err(error)?
        ])
        .map_err(error)?;
    crate::storage::members::branch(connection, session, &info.id)?;
    crate::storage::text::seed_watermark(connection, session, &info.id)?;
    Ok(())
}
pub(in crate::storage) fn writer_operation<T>(operation: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(operation)).unwrap_or_else(|panic| {
        Err(error(format!(
            "Timeline writer operation panicked: {}",
            panic_message(panic)
        )))
    })
}
pub(in crate::storage) fn transaction<'a>(
    connection: &mut Connection,
    path: &std::path::Path,
    mut sessions: impl Iterator<Item = (&'a [&'a TimelineBatch], &'a Prepared, &'a str)>,
) -> Result<()> {
    writer_operation(|| {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|failure| {
                tracing::error!(db_path = %path.display(), adapter = "rust", phase = "BEGIN", pid = std::process::id(), sqlite_code = ?failure.sqlite_error_code(), %failure, "storage.transaction");
                error(failure)
            })?;
        let written: Result<()> = sessions.try_for_each(|(batches, prepared, default)| {
            let session = &batches[0].key.session_id;
            for row in &prepared.content {
                codec::insert_content(&tx, session, &row.hash, row.kind, &row.body, true)?;
            }
            let mut outputs = BTreeMap::new();
            let mut non_output_branches = BTreeSet::new();
            let mut written_seqs: BTreeMap<String, u64> = BTreeMap::new();
            batches
                .iter()
                .zip(&prepared.lists)
                .try_for_each(|(batch, lists)| {
                    *written_seqs.entry(batch.key.branch_id.clone()).or_default() +=
                        batch.events.len() as u64;
                    write_batch(
                        &tx,
                        batch,
                        lists,
                        default,
                        &mut outputs,
                        &mut non_output_branches,
                    )
                })?;
            for (branch, output) in &mut outputs {
                flush_output(&tx, session, branch, output)?;
            }
            for branch in non_output_branches {
                let budget = crate::storage::text::CATCH_UP_LIMIT
                    .max(written_seqs.get(&branch).copied().unwrap_or(0));
                crate::storage::text::catch_up_branch(&tx, session, &branch, budget)?;
            }
            Ok(())
        });
        match written {
        Ok(()) => tx.commit().map_err(|failure| {
            tracing::error!(db_path = %path.display(), adapter = "rust", phase = "COMMIT", pid = std::process::id(), sqlite_code = ?failure.sqlite_error_code(), %failure, "storage.transaction");
            error(failure)
        }),
        Err(failure) => {
            tracing::error!(db_path = %path.display(), adapter = "rust", phase = "callback", pid = std::process::id(), %failure, "storage.transaction");
            if let Err(rollback) = tx.rollback() {
                tracing::error!(db_path = %path.display(), adapter = "rust", phase = "ROLLBACK", pid = std::process::id(), sqlite_code = ?rollback.sqlite_error_code(), %rollback, "storage.transaction");
                return Err(failure.with_cleanup(error(rollback)));
            }
            Err(failure)
        }
    }
    })
}
