pub type RenderFn<'a> = dyn Fn(&str, usize) -> Vec<String> + 'a;
use super::split::{
    Scanner, closes_fence, is_diagram, shared_prefix_split, split_streaming_markdown,
};
use crate::ui::render::markdown::{FenceFactory, FenceMachine};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct TextBlock<'a> {
    pub id: &'a str,
    pub text: &'a str,
    pub base: usize,
    pub revision: u64,
}

#[derive(Clone, Copy)]
struct Input<'a> {
    text: &'a str,
    base: usize,
    revision: u64,
}

impl<'a> Input<'a> {
    fn end(&self) -> usize {
        self.base + self.text.len()
    }

    fn slice(&self, from: usize, to: usize) -> &'a str {
        debug_assert!(
            self.base <= from && to <= self.end(),
            "input covers only [{}, {}), slicing {from}..{to}",
            self.base,
            self.end()
        );
        if self.base <= from && from <= to && to <= self.end() {
            &self.text[from - self.base..to - self.base]
        } else {
            ""
        }
    }

    fn tail_from(&self, from: usize) -> &'a str {
        self.slice(from.max(self.base), self.end())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchSource {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Batch {
    pub lines: Vec<String>,
    pub source: Option<BatchSource>,
    pub continues: bool,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub finalized: HashMap<String, Batch>,
    pub active: Vec<Batch>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Hash(u64);

#[cfg(test)]
thread_local! {
    static HASH_INPUT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn take_hashed_bytes() -> usize {
    HASH_INPUT_BYTES.with(|cell| cell.replace(0))
}

#[cfg(test)]
pub(crate) fn hashed_bytes() -> usize {
    HASH_INPUT_BYTES.with(|cell| cell.get())
}

#[cfg(test)]
thread_local! {
    static BATCH_SOURCE_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_batch_source_bytes() -> usize {
    BATCH_SOURCE_BYTES.with(|cell| cell.replace(0))
}

impl Default for Hash {
    fn default() -> Self {
        Self::new()
    }
}

impl Hash {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn bytes(mut self, bytes: &[u8]) -> Self {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self
    }

    fn of(bytes: &[u8]) -> Self {
        #[cfg(test)]
        HASH_INPUT_BYTES.with(|cell| cell.set(cell.get() + bytes.len()));
        Self::new().bytes(bytes)
    }
}

#[derive(Default)]
struct ActiveStream {
    id: String,
    consumed: usize,
    consumed_hash: Hash,
    committed_hash: Hash,
    committed_len: usize,
    open_rows: usize,
    fence: Option<Box<dyn FenceMachine>>,
    fence_width: usize,
    window_start: usize,
    marker: String,
    line_ends: std::collections::VecDeque<usize>,
    fed_through: usize,
    fence_body_start: usize,
    open_fence: Option<String>,
    open_diagram: bool,
    window: String,
    tail_cache: Option<(usize, usize, usize, Vec<String>)>,
    stable_len: usize,
    scanner: Scanner,
    revision: u64,
    batch_sources: bool,
}

impl ActiveStream {
    fn wrote(&self) -> bool {
        self.committed_len > 0 || self.open_rows > 0
    }

    fn advance(&mut self, input: Input, end: usize) {
        debug_assert!(
            end <= input.end(),
            "advance end {end} exceeded input end {}",
            input.end()
        );
        if end <= self.consumed {
            return;
        }
        self.consumed_hash = self
            .consumed_hash
            .bytes(input.slice(self.consumed, end).as_bytes());
        self.consumed = end;
    }

    fn commit_to(&mut self, input: Input, end: usize) {
        debug_assert!(
            end >= self.committed_len && end <= input.end(),
            "commit_to end {end} out of monotonic range {}..={}",
            self.committed_len,
            input.end()
        );
        if input.base <= self.committed_len && self.committed_len < end {
            self.committed_hash = self
                .committed_hash
                .bytes(input.slice(self.committed_len, end).as_bytes());
        }
        self.committed_len = end;
        self.stable_len = end;
    }

    fn consistent_with(&self, input: Input) -> bool {
        if input.end() < self.consumed {
            return false;
        }
        if input.base > 0 {
            return input.base <= self.committed_len;
        }
        Hash::of(input.slice(0, self.consumed).as_bytes()) == self.consumed_hash
    }

    fn admits(&self, input: Input) -> bool {
        if input.revision == self.revision {
            return self.consistent_with(input);
        }
        input.base <= self.committed_len
            && self.committed_len <= input.end()
            && input.base <= rollback_scan(self, input).1
            && (input.base > 0
                || Hash::of(input.slice(0, self.committed_len).as_bytes()) == self.committed_hash)
    }
}

pub struct Pending<'a> {
    pub text: &'a str,
    pub written: usize,
    pub open_fence: Option<&'a str>,
    pub diagram: bool,
    pub tail_rows: Option<&'a [String]>,
    pub stable_len: usize,
    pub trim_floor: usize,
}

pub fn render_open(
    text: &str,
    open_fence: Option<&str>,
    render: &dyn Fn(&str) -> Vec<String>,
) -> Vec<String> {
    let Some(run) = open_fence else {
        return render(text);
    };
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    let mut rows = render(&format!("{text}{newline}{run}"));
    rows.pop();
    rows
}

pub struct StreamPlanner {
    active: Vec<ActiveStream>,
    parked: Vec<ActiveStream>,
    revision: u64,
    started: bool,
    fence: Option<Box<FenceFactory>>,
    batch_sources: bool,
}

impl Default for StreamPlanner {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamPlanner {
    pub fn new() -> Self {
        Self {
            active: Vec::new(),
            parked: Vec::new(),
            revision: 0,
            started: false,
            fence: None,
            batch_sources: true,
        }
    }

    pub fn without_batch_sources(mut self) -> Self {
        self.batch_sources = false;
        self
    }

    pub fn with_fence_factory(factory: Box<FenceFactory>) -> Self {
        Self {
            fence: Some(factory),
            ..Self::new()
        }
    }

    pub fn reset(&mut self) {
        self.active.clear();
        self.parked.clear();
    }

    pub fn restart_from(
        &mut self,
        planner_revision: u64,
        id: &str,
        committed: &str,
        revised: &str,
        revision: u64,
        width: usize,
    ) -> usize {
        self.reset();
        self.started = true;
        self.revision = planner_revision;
        let split = shared_prefix_split(committed, revised);
        let mut resume_at = split.resume_at;
        let mut fence_marker = None;
        let mut fence_machine = None;
        let mut window_start = 0usize;
        let mut fence_body_start = 0usize;
        let mut open_rows = 0usize;
        let mut marker = String::new();
        if let Some(fence) = &split.fence
            && fence.body_end == resume_at
            && let Some(factory) = self.fence.as_deref()
        {
            let opener = &committed[fence.window_start..fence.opener_end];
            if let Some(mut machine) = factory(opener, width) {
                machine.feed_line(&committed[fence.window_start..fence.opener_end + 1]);
                let mut at = fence.opener_end + 1;
                while at < fence.body_end {
                    let nl = committed[at..fence.body_end]
                        .find('\n')
                        .map(|at| at + 1)
                        .unwrap_or(fence.body_end - at);
                    machine.feed_line(&committed[at..at + nl]);
                    at += nl;
                }
                machine.feed_line("\n");
                let (rows, _) = machine.drain_committed();
                open_rows = rows.len();
                machine.rewind();
                window_start = fence.window_start;
                fence_body_start = fence.opener_end + 1;
                marker = fence.marker.clone();
                fence_marker = Some(fence.marker.clone());
                fence_machine = Some(machine);
            } else {
                resume_at = split.block_end;
            }
        }
        if resume_at == 0 {
            return 0;
        }
        let hash = Hash::new().bytes(&revised.as_bytes()[..resume_at]);
        self.active.push(ActiveStream {
            id: id.to_owned(),
            consumed: resume_at,
            consumed_hash: hash,
            committed_hash: hash,
            committed_len: resume_at,
            open_rows,
            fence: fence_machine,
            fence_width: width,
            window_start,
            marker,
            line_ends: std::collections::VecDeque::new(),
            fed_through: resume_at,
            fence_body_start,
            open_fence: fence_marker.clone(),
            open_diagram: false,
            window: String::new(),
            tail_cache: None,
            stable_len: resume_at,
            scanner: Scanner::rewound(resume_at, fence_marker),
            revision,
            batch_sources: self.batch_sources,
        });
        resume_at
    }

    pub fn plan(
        &mut self,
        revision: u64,
        live: &[TextBlock],
        settled: &[TextBlock],
        width: usize,
        render: &RenderFn<'_>,
    ) -> Plan {
        if !self.started || self.revision != revision {
            self.started = true;
            self.revision = revision;
            self.reset();
        }
        self.transfer_reidentified(live);

        let live_ids: Vec<&str> = live.iter().map(|b| b.id).collect();
        let (still, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.active)
            .into_iter()
            .partition(|s| live_ids.contains(&s.id.as_str()));
        self.active = still;
        for stream in gone {
            if stream.wrote() {
                self.parked.push(stream);
            }
        }

        let mut plan = Plan::default();
        let mut used_settled: Vec<&str> = Vec::new();
        for mut stream in std::mem::take(&mut self.parked) {
            let unused = |b: &&TextBlock| !used_settled.contains(&b.id);
            fn input_of<'a>(b: &TextBlock<'a>) -> Input<'a> {
                Input {
                    text: b.text,
                    base: b.base,
                    revision: b.revision,
                }
            }
            let twin = settled
                .iter()
                .filter(unused)
                .find(|b| b.id == stream.id && stream.admits(input_of(b)))
                .or_else(|| {
                    settled
                        .iter()
                        .filter(unused)
                        .find(|b| stream.admits(input_of(b)))
                });
            match twin {
                None => self.parked.push(stream),
                Some(block) => {
                    used_settled.push(block.id);
                    let batch = plan_blocks(
                        &mut stream,
                        input_of(block),
                        width,
                        true,
                        render,
                        self.fence.as_deref(),
                    );
                    plan.finalized.insert(block.id.to_owned(), batch);
                }
            }
        }

        for block in live {
            let input = Input {
                text: block.text,
                base: block.base,
                revision: block.revision,
            };
            let existing = self.take_active(block.id);
            let mut stream = match existing {
                Some(stream)
                    if input.revision == stream.revision && input.end() >= stream.consumed
                        || stream.admits(input) =>
                {
                    stream
                }
                other => {
                    drop(other);
                    let unparked = self.unpark(input, block.id);
                    match unparked {
                        Some(stream) => stream,
                        None => {
                            self.parked.clear();
                            ActiveStream {
                                id: block.id.to_owned(),
                                revision: block.revision,
                                batch_sources: self.batch_sources,
                                ..ActiveStream::default()
                            }
                        }
                    }
                }
            };
            let batch = plan_blocks(
                &mut stream,
                input,
                width,
                false,
                render,
                self.fence.as_deref(),
            );
            debug_assert!(
                stream.committed_len <= input.end()
                    && stream.consumed <= input.end()
                    && input.base <= stream.scanner.position()
                    && stream.scanner.position() <= input.end(),
                "stream {}: base={} committed={} consumed={} scan={} end={}",
                stream.id,
                input.base,
                stream.committed_len,
                stream.consumed,
                stream.scanner.position(),
                input.end(),
            );
            if !batch.lines.is_empty() {
                plan.active.push(batch);
            }
            self.active.push(stream);
        }
        plan
    }

    pub fn pending(&self, id: &str) -> Option<Pending<'_>> {
        let stream = self.active.iter().find(|s| s.id == id)?;
        let machine = stream.fence.is_some();
        Some(Pending {
            text: &stream.window,
            written: if machine { 0 } else { stream.open_rows },
            open_fence: stream.open_fence.as_deref(),
            diagram: stream.open_diagram,
            tail_rows: stream.tail_cache.as_ref().map(|(_, _, _, rows)| {
                if machine {
                    rows.as_slice()
                } else {
                    &rows[stream.open_rows.min(rows.len())..]
                }
            }),
            stable_len: if machine {
                stream.committed_len
            } else {
                stream.stable_len
            },
            trim_floor: stream.committed_len.min(stream.stable_len),
        })
    }

    fn take_active(&mut self, id: &str) -> Option<ActiveStream> {
        let index = self.active.iter().position(|s| s.id == id)?;
        Some(self.active.remove(index))
    }

    fn unpark(&mut self, input: Input, id: &str) -> Option<ActiveStream> {
        let index = self.parked.iter().position(|s| s.id == id)?;
        if !self.parked[index].admits(input) {
            return None;
        }
        Some(self.parked.remove(index))
    }

    fn transfer_reidentified(&mut self, live: &[TextBlock]) {
        let live_ids: Vec<&str> = live.iter().map(|b| b.id).collect();
        for block in live {
            if self.active.iter().any(|s| s.id == block.id) {
                continue;
            }
            let input = Input {
                text: block.text,
                base: block.base,
                revision: block.revision,
            };
            let candidate = self
                .active
                .iter()
                .enumerate()
                .filter(|(_, s)| !live_ids.contains(&s.id.as_str()) && s.wrote() && s.admits(input))
                .max_by_key(|(_, s)| s.committed_len)
                .map(|(i, _)| i);
            if let Some(index) = candidate {
                let stream = &mut self.active[index];
                stream.id = block.id.to_owned();
            }
        }
    }
}

pub fn close_open_fence(text: &str) -> String {
    let split = split_streaming_markdown(text);
    let Some(run) = split.open_fence else {
        return text.to_owned();
    };
    if is_diagram(split.open_fence_info.as_deref()) {
        return text.to_owned();
    }
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    format!("{text}{newline}{run}")
}

fn rollback_scan(stream: &ActiveStream, input: Input) -> (bool, usize) {
    let end = input.end();
    let machine =
        stream.fence.is_some() && stream.window_start < end && end >= stream.committed_len;
    if machine {
        (
            true,
            stream.committed_len.max(stream.fence_body_start).min(end),
        )
    } else {
        let scan_pos = input
            .slice(input.base.min(end), end)
            .rfind('\n')
            .map_or(input.base.min(end), |at| input.base.min(end) + at + 1);
        (false, scan_pos)
    }
}

fn roll_back(stream: &mut ActiveStream, input: Input) {
    let end = input.end();
    let (machine, scan_pos) = rollback_scan(stream, input);
    if machine {
        stream.fence.as_mut().expect("fence machine").rewind();
        stream.consumed = scan_pos;
        stream.fed_through = scan_pos;
        stream.line_ends.clear();
        stream.scanner = Scanner::rewound(scan_pos, Some(stream.marker.clone()));
    } else {
        if stream.fence.is_some() {
            stream.fence = None;
        }
        stream.consumed = scan_pos;
        stream.fed_through = stream.fed_through.min(end);
        stream.line_ends.clear();
        stream.scanner = Scanner::rewound(scan_pos, None);
    }
    debug_assert!(
        stream.committed_len <= end,
        "the committed watermark never retracts: committed={} end={end}",
        stream.committed_len,
    );
    stream.committed_len = stream.committed_len.min(end);
    stream.open_rows = 0;
    stream.stable_len = stream.stable_len.min(end);
    stream.tail_cache = None;
    stream.revision = input.revision;
    if input.base == 0 {
        stream.consumed_hash = Hash::of(input.slice(0, stream.consumed).as_bytes());
    }
}

fn plan_blocks(
    stream: &mut ActiveStream,
    input: Input,
    width: usize,
    finalize: bool,
    render: &RenderFn<'_>,
    factory: Option<&FenceFactory>,
) -> Batch {
    let rolled = input.revision != stream.revision;
    if rolled {
        roll_back(stream, input);
    }
    let split = stream.scanner.advance(input.text, input.base);
    if !finalize || rolled {
        stream.open_diagram = is_diagram(split.open_fence_info.as_deref());
        stream.open_fence = split.open_fence.clone().filter(|_| !stream.open_diagram);
    }
    let mut end = if finalize {
        input.end()
    } else {
        split.settled_len
    };
    if end > stream.committed_len && stream.fence.is_some() {
        let mut at_line = stream.window_start.max(stream.consumed).max(input.base);
        let mut scanned = input.tail_from(at_line);
        scanned = &scanned[..(end - at_line).min(scanned.len())];
        let mut first = at_line == stream.window_start;
        while !scanned.is_empty() {
            let len = match scanned.find('\n') {
                Some(at) => at + 1,
                None if finalize => scanned.len(),
                None => break,
            };
            let (line, tail) = scanned.split_at(len);
            if !first && closes_fence(line.trim_end_matches('\n'), &stream.marker) {
                end = at_line + line.len();
                break;
            }
            first = false;
            at_line += line.len();
            scanned = tail;
        }
    }
    let batch = if end > stream.committed_len {
        commit_block(stream, input, end, width, finalize, render)
    } else if stream.fence.is_some() || (stream.open_fence.is_some() && !stream.open_diagram) {
        feed_open_fence(stream, input, width, finalize, render, factory)
    } else {
        refresh_window(stream, input, width, render);
        Batch::default()
    };
    if finalize && stream.committed_len < input.end() {
        let mut batch = batch;
        while stream.committed_len < input.end() {
            let next = commit_block(stream, input, input.end(), width, true, render);
            if next.lines.is_empty() && next.source.is_none() {
                break;
            }
            batch.lines.extend(next.lines);
            batch.source = next.source.or(batch.source);
        }
        return batch;
    }
    batch
}

fn refresh_window(stream: &mut ActiveStream, input: Input, width: usize, render: &RenderFn<'_>) {
    stream.window = input.tail_from(stream.committed_len).to_owned();
    stream.stable_len = if stream.open_fence.is_some() {
        stream.scanner.position().max(stream.committed_len)
    } else {
        stream.committed_len
    };
    if stream.open_diagram {
        stream.tail_cache = None;
        return;
    }
    let key = (width, stream.committed_len, input.end());
    if stream
        .tail_cache
        .as_ref()
        .is_some_and(|(w, c, l, _)| (*w, *c, *l) == key)
    {
        return;
    }
    let rows = render_open(&stream.window, stream.open_fence.as_deref(), &|t| {
        render(t, width)
    });
    stream.tail_cache = Some((width, stream.committed_len, input.end(), rows));
}

fn commit_block(
    stream: &mut ActiveStream,
    input: Input,
    end: usize,
    width: usize,
    finalize: bool,
    render: &RenderFn<'_>,
) -> Batch {
    let machine = stream.fence.is_some();
    let start = if machine {
        stream.window_start
    } else {
        stream.committed_len
    };
    let source_owned;
    let mut source = if machine && finalize {
        ""
    } else {
        input.slice(start.min(input.end()).max(input.base), end.min(input.end()))
    };
    if finalize {
        source_owned = close_open_fence(source);
        source = &source_owned;
    }
    let batch_source = if stream.batch_sources {
        #[cfg(test)]
        BATCH_SOURCE_BYTES.with(|cell| cell.set(cell.get() + source.len()));
        Some(BatchSource {
            text: source.to_owned(),
        })
    } else {
        None
    };
    let (lines, skip) = if machine {
        let mut machine = stream.fence.take().expect("fence machine");
        let fed = stream.fed_through.max(stream.window_start);
        let mut remainder = input.slice(fed.min(end), end).to_owned();
        if !remainder.is_empty() && !remainder.ends_with('\n') {
            remainder.push('\n');
        }
        (machine.finish(&remainder), 0)
    } else {
        (render(source, width), stream.open_rows)
    };
    let out = Batch {
        lines: lines[skip.min(lines.len())..].to_vec(),
        source: batch_source,
        continues: stream.open_rows > 0,
    };
    stream.advance(input, end);
    stream.commit_to(input, end);
    stream.stable_len = end;
    stream.open_rows = 0;
    stream.tail_cache = None;
    stream.line_ends.clear();
    stream.fed_through = end;
    stream.window = input.tail_from(end).to_owned();
    out
}

fn feed_open_fence(
    stream: &mut ActiveStream,
    input: Input,
    width: usize,
    finalize: bool,
    render: &RenderFn<'_>,
    factory: Option<&FenceFactory>,
) -> Batch {
    let stable = stream.scanner.position();
    if stream.fence.is_none()
        && stream.consumed < stable
        && let Some(factory) = factory
        && let Some(at) = input.tail_from(stream.committed_len).find('\n')
    {
        let opener_end = stream.committed_len + at;
        let machine = factory(input.slice(stream.committed_len, opener_end), width);
        if let Some(mut machine) = machine {
            machine.feed_line(input.slice(stream.committed_len, opener_end + 1));
            stream.advance(input, opener_end + 1);
            stream.fed_through = opener_end + 1;
            stream.fence_body_start = opener_end + 1;
            stream.fence = Some(machine);
            stream.fence_width = width;
            stream.window_start = stream.committed_len;
            let opener = input.slice(stream.committed_len, opener_end);
            stream.marker = opener
                .trim_start_matches([' ', '\t'])
                .chars()
                .take_while(|c| matches!(c, '`' | '~'))
                .collect::<String>();
        }
    }
    if stream.fence.is_some() && stream.fence_width != width {
        rebuild_machine(stream, width);
    }
    if stream.fence.is_none() {
        return legacy_open_fence(stream, input, width, render);
    }
    let marker = stream.marker.clone();
    let mut closing: Option<usize> = None;
    let scan_end = if finalize {
        input.end()
    } else {
        stable.max(stream.consumed)
    };
    let mut rest = input.slice(stream.consumed.min(scan_end), scan_end);
    {
        let machine = stream.fence.as_mut().expect("fence machine");
        let mut at_line = stream.consumed;
        while let Some(at) = rest.find('\n') {
            let (line, tail) = rest.split_at(at + 1);
            if closes_fence(line.trim_end_matches('\n'), &marker) {
                closing = Some(at_line + line.len());
                break;
            }
            machine.feed_line(line);
            at_line += line.len();
            stream.line_ends.push_back(at_line);
            stream.fed_through = at_line;
            rest = tail;
        }
        if closing.is_none()
            && finalize
            && !rest.is_empty()
            && closes_fence(rest.trim_end_matches('\n'), &marker)
        {
            closing = Some(at_line + rest.len());
        }
    }
    if let Some(end) = closing {
        return finish_fence(stream, input, end);
    }
    if finalize {
        return Batch::default();
    }
    stream.advance(input, stable);
    let partial = input.tail_from(stable).to_owned();
    let machine = stream.fence.as_mut().expect("fence machine");
    let (rows, lines) = machine.drain_committed();
    let tail_rows = machine.tail(&partial);
    stream.window = partial.clone();
    stream.tail_cache = Some((width, stream.consumed, input.end(), tail_rows));
    if rows.is_empty() {
        return Batch::default();
    }
    for _ in 0..lines {
        if let Some(end) = stream.line_ends.pop_front() {
            stream.commit_to(input, end);
        }
    }
    stream.open_rows += rows.len();
    let continues = stream.open_rows > rows.len();
    let source = if stream.batch_sources {
        let text = input
            .slice(stream.window_start.max(input.base), stream.committed_len)
            .to_owned();
        #[cfg(test)]
        BATCH_SOURCE_BYTES.with(|cell| cell.set(cell.get() + text.len()));
        Some(BatchSource { text })
    } else {
        None
    };
    Batch {
        lines: rows,
        source,
        continues,
    }
}

fn finish_fence(stream: &mut ActiveStream, input: Input, end: usize) -> Batch {
    let mut machine = stream.fence.take().expect("fence machine");
    let fed = stream.fed_through.max(stream.window_start);
    let mut lines = machine.finish(input.slice(fed.min(end), end));
    stream.advance(input, end);
    stream.commit_to(input, end);
    stream.line_ends.clear();
    stream.fed_through = end;
    stream.window = input.tail_from(end).to_owned();
    stream.tail_cache = None;
    stream.open_fence = None;
    stream.open_diagram = false;
    if lines.is_empty() {
        return Batch::default();
    }
    let continues = stream.open_rows > 0;
    stream.open_rows = 0;
    let source = if stream.batch_sources {
        let text = input
            .slice(stream.window_start.max(input.base), end)
            .to_owned();
        #[cfg(test)]
        BATCH_SOURCE_BYTES.with(|cell| cell.set(cell.get() + text.len()));
        Some(BatchSource { text })
    } else {
        None
    };
    Batch {
        lines: std::mem::take(&mut lines),
        source,
        continues,
    }
}

fn rebuild_machine(stream: &mut ActiveStream, width: usize) {
    stream.fence.as_mut().expect("fence machine").rewind();
    stream.fence.as_mut().expect("fence machine").resized(width);
    let scan_pos = stream
        .committed_len
        .max(stream.fence_body_start)
        .min(stream.consumed);
    stream.consumed = scan_pos;
    stream.fed_through = scan_pos;
    stream.line_ends.clear();
    stream.fence_width = width;
    stream.tail_cache = None;
}

fn legacy_open_fence(
    stream: &mut ActiveStream,
    input: Input,
    width: usize,
    render: &RenderFn<'_>,
) -> Batch {
    let Some(run) = stream.open_fence.clone() else {
        refresh_window(stream, input, width, render);
        return Batch::default();
    };
    let stable = stream.scanner.position();
    if stable <= stream.committed_len {
        refresh_window(stream, input, width, render);
        return Batch::default();
    }
    let source = input.slice(stream.committed_len, stable);
    let lines = render_open(source, Some(&run), &|text| render(text, width));
    if lines.len() <= stream.open_rows {
        refresh_window(stream, input, width, render);
        return Batch::default();
    }
    #[cfg(test)]
    BATCH_SOURCE_BYTES.with(|cell| cell.set(cell.get() + source.len()));
    let out = Batch {
        lines: lines[stream.open_rows.min(lines.len())..].to_vec(),
        source: stream.batch_sources.then(|| BatchSource {
            text: source.to_owned(),
        }),
        continues: stream.open_rows > 0,
    };
    stream.open_rows = lines.len();
    refresh_window(stream, input, width, render);
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::transcript::blocks::render_plain;

    fn render_marked(source: &str, width: usize) -> Vec<String> {
        render_plain(source, width)
    }

    const W: usize = 40;

    fn block<'a>(id: &'a str, text: &'a str) -> TextBlock<'a> {
        TextBlock {
            id,
            text,
            base: 0,
            revision: 0,
        }
    }

    fn plan(planner: &mut StreamPlanner, live: &[TextBlock], settled: &[TextBlock]) -> Plan {
        planner.plan(1, live, settled, W, &render_marked)
    }

    fn text_of(batches: &[Batch]) -> Vec<String> {
        batches
            .iter()
            .flat_map(|b| b.lines.iter().map(|l| l.trim().to_owned()))
            .collect()
    }

    #[test]
    fn only_closed_blocks_stream_out_and_only_once() {
        let mut p = StreamPlanner::new();
        assert!(
            plan(&mut p, &[block("a", "First para")], &[])
                .active
                .is_empty()
        );
        let out = plan(&mut p, &[block("a", "First para\n\nSecond")], &[]);
        assert_eq!(text_of(&out.active), vec!["First para"]);
        let again = plan(&mut p, &[block("a", "First para\n\nSecond")], &[]);
        assert!(again.active.is_empty());
        let out = plan(&mut p, &[block("a", "First para\n\nSecond\n\nThird")], &[]);
        assert_eq!(text_of(&out.active), vec!["Second"]);
    }

    #[test]
    fn an_open_fence_writes_its_finished_lines_as_they_come() {
        let mut p = StreamPlanner::new();
        let fence = "Intro\n\n```rust\nfn a() {}\nfn b";
        let out = plan(&mut p, &[block("a", fence)], &[]);
        assert_eq!(text_of(&out.active), vec!["Intro"]);
        let out = plan(&mut p, &[block("a", fence)], &[]);
        assert_eq!(text_of(&out.active), vec!["```rust", "fn a() {}"]);
        assert!(!out.active[0].continues);
        assert_eq!(p.pending("a").map(|pending| pending.written), Some(2));
        let more = "Intro\n\n```rust\nfn a() {}\nfn b() {}\n";
        let out = plan(&mut p, &[block("a", more)], &[]);
        assert_eq!(text_of(&out.active), vec!["fn b() {}"]);
        assert!(out.active[0].continues);
        let source = out.active[0].source.as_ref().unwrap();
        assert_eq!(source.text, "```rust\nfn a() {}\nfn b() {}\n");
        let done = "Intro\n\n```rust\nfn a() {}\nfn b() {}\n```";
        let out = plan(&mut p, &[], &[block("msg", done)]);
        let batch = out.finalized.get("msg").expect("finalized");
        assert!(batch.continues);
        assert_eq!(text_of(std::slice::from_ref(batch)), vec!["```"]);
    }

    #[test]
    fn a_diagram_fence_waits_for_its_whole_source() {
        let mut p = StreamPlanner::new();
        let open = "```mermaid\nflowchart LR\nA --> B\n";
        assert!(plan(&mut p, &[block("a", open)], &[]).active.is_empty());
        let pending = p.pending("a").expect("live");
        assert_eq!((pending.written, pending.open_fence), (0, None));
        assert!(pending.diagram);
    }

    #[test]
    fn an_answer_cut_off_inside_a_fence_closes_it() {
        let mut p = StreamPlanner::new();
        let cut = "```prolog\nfib(0, 0).\nfib(N, F) :- N >";
        plan(&mut p, &[block("a", cut)], &[]);
        let out = plan(&mut p, &[], &[block("msg", cut)]);
        let batch = out.finalized.get("msg").expect("finalized");
        assert_eq!(
            text_of(std::slice::from_ref(batch)),
            vec!["fib(N, F) :- N >", "```"]
        );
        assert!(batch.source.as_ref().unwrap().text.ends_with("N >\n```"));
    }

    #[test]
    fn settling_writes_only_the_remainder() {
        let mut p = StreamPlanner::new();
        plan(&mut p, &[block("live", "One.\n\nTwo")], &[]);
        let out = plan(&mut p, &[], &[block("msg", "One.\n\nTwo\n\nThree.")]);
        let batch = out.finalized.get("msg").expect("finalized");
        assert_eq!(
            text_of(std::slice::from_ref(batch)),
            vec!["Two", "", "Three."]
        );
    }

    #[test]
    fn a_parked_stream_waits_for_its_twin() {
        let mut p = StreamPlanner::new();
        plan(&mut p, &[block("live", "A.\n\nB")], &[]);
        let out = plan(&mut p, &[], &[]);
        assert!(out.finalized.is_empty() && out.active.is_empty());
        let out = plan(&mut p, &[], &[block("msg", "A.\n\nB")]);
        assert!(out.finalized.contains_key("msg"));
        assert!(
            !text_of(&[out.finalized["msg"].clone()])
                .iter()
                .any(|l| l.contains("A."))
        );
    }

    #[test]
    fn a_stream_that_never_wrote_anything_takes_the_normal_path() {
        let mut p = StreamPlanner::new();
        plan(&mut p, &[block("live", "short")], &[]);
        let out = plan(&mut p, &[], &[block("msg", "short")]);
        assert!(
            out.finalized.is_empty(),
            "the settled block commits whole elsewhere"
        );
    }

    #[test]
    fn a_reidentified_stream_keeps_its_watermark() {
        let mut p = StreamPlanner::new();
        plan(&mut p, &[block("old", "Done.\n\nMore")], &[]);
        let out = plan(&mut p, &[block("new", "Done.\n\nMore\n\nEven more")], &[]);
        let rows = text_of(&out.active);
        assert!(!rows.iter().any(|l| l.contains("Done.")), "{rows:?}");
        assert!(rows.iter().any(|l| l.contains("More")));
    }

    #[test]
    fn a_new_session_revision_forgets_everything() {
        let mut p = StreamPlanner::new();
        p.plan(1, &[block("a", "X.\n\nY")], &[], W, &render_marked);
        let out = p.plan(2, &[block("a", "X.\n\nY")], &[], W, &render_marked);
        assert_eq!(text_of(&out.active).len(), 1, "committed again from zero");
    }

    #[test]
    fn identical_answers_in_sequence_commit_once_each() {
        use crate::ui::transcript::commit::CommitState;

        let mut answer = String::from("## Heading\n\n");
        for i in 1..=40 {
            answer.push_str(&format!("- item {i}\n"));
        }
        answer.push_str("\nDone.");

        let mut planner = StreamPlanner::new();
        let mut commits = CommitState::default();
        let mut settled: Vec<&str> = Vec::new();
        let mut written: Vec<String> = Vec::new();
        let mut frame = |live: &[TextBlock], settled: &[&str], written: &mut Vec<String>| {
            let ids: Vec<String> = settled.iter().map(|id| id.to_string()).collect();
            let fresh = commits.plan(&ids, || false).fresh;
            let unwritten: Vec<TextBlock> = settled
                .iter()
                .filter(|id| fresh.iter().any(|f| f == *id))
                .map(|id| block(id, &answer))
                .collect();
            let mut plan = planner.plan(1, live, &unwritten, W, &render_marked);
            for id in fresh {
                let lines = match plan.finalized.remove(&id) {
                    Some(batch) => batch.lines,
                    None => render_marked(&answer, W),
                };
                written.extend(lines);
            }
            assert!(plan.finalized.is_empty(), "a remainder had no fresh row");
            for batch in plan.active {
                written.extend(batch.lines);
            }
        };

        for id in ["assistant-r1", "assistant-r2"] {
            for end in answer.char_indices().map(|(i, c)| i + c.len_utf8()) {
                frame(&[block(id, &answer[..end])], &settled, &mut written);
            }
            settled.push(id);
            frame(&[], &settled, &mut written);
            frame(&[], &settled, &mut written);
        }

        for phrase in ["Heading", "item 1", "item 40", "Done."] {
            let count = written
                .iter()
                .filter(|l| l.trim().ends_with(phrase))
                .count();
            assert_eq!(count, 2, "{phrase:?} once per answer: {written:#?}");
        }
    }

    #[test]
    fn rewritten_input_republishes_nothing_committed() {
        fn frame(p: &mut StreamPlanner, written: &mut Vec<String>, text: &str) {
            let out = plan(p, &[block("s", text)], &[]);
            for batch in out.active.iter().chain(
                [out.finalized.get("s").cloned().unwrap_or_default()]
                    .iter()
                    .filter(|batch| !batch.lines.is_empty()),
            ) {
                written.extend(batch.lines.iter().cloned());
            }
        }

        let mut p = StreamPlanner::new();
        let mut written: Vec<String> = Vec::new();
        frame(&mut p, &mut written, "One.\n\nTwo.");
        frame(&mut p, &mut written, "One.\n\nTwo.\n\nThree.");
        assert!(written.iter().any(|l| l.contains("One.")), "{written:?}");
        let committed = written.len();
        for text in ["One.\n\nT", "DIFFERENT.\n\nDIFFERENT-TWO."] {
            frame(&mut p, &mut written, text);
            for line in &written[committed..] {
                assert!(
                    !line.contains("Two."),
                    "{text:?} republished a committed row {line:?}: {written:?}"
                );
            }
        }
    }

    #[test]
    fn a_reidentification_with_rewritten_text_starts_over() {
        let mut p = StreamPlanner::new();
        plan(&mut p, &[block("old", "Done.\n\nMore")], &[]);
        let out = plan(&mut p, &[block("new", "DIFFERENT.\n\nMore")], &[]);
        assert!(
            text_of(&out.active)
                .iter()
                .any(|l| l.contains("DIFFERENT.")),
            "the rewritten text must start over: {:?}",
            out.active
        );
    }

    #[test]
    fn a_reidentification_rewritten_inside_the_consumed_tail_starts_over() {
        use crate::ui::render::markdown::{MarkdownRenderer, OpenFenceRows};
        use crate::ui::theme::{Appearance, ColorMode, Theme};

        fn planner() -> StreamPlanner {
            let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
            let fence_renderer = MarkdownRenderer::new(&theme);
            StreamPlanner::with_fence_factory(Box::new(move |opener: &str, width: usize| {
                OpenFenceRows::new(&fence_renderer, opener, width).map(|machine| {
                    Box::new(machine) as Box<dyn crate::ui::render::markdown::FenceMachine>
                })
            }))
        }

        fn frame(p: &mut StreamPlanner, written: &mut Vec<String>, id: &str, text: &str) {
            let out = p.plan(1, &[block(id, text)], &[], W, &render_marked);
            for batch in out.active.iter().chain(
                [out.finalized.get(id).cloned().unwrap_or_default()]
                    .iter()
                    .filter(|batch| !batch.lines.is_empty()),
            ) {
                written.extend(batch.lines.iter().cloned());
            }
        }

        let stream_text = |tail: &str| {
            let mut text = String::from("intro paragraph.\n\n```rust\n");
            for n in 0..3 {
                text.push_str(&format!("let item_{n} = compute(item_{n});\n"));
            }
            text.push_str(tail);
            text
        };
        let rewritten_text = |tail: &str| stream_text(tail).replace("item_2", "other_2");

        let mut p = planner();
        let mut written: Vec<String> = Vec::new();
        frame(&mut p, &mut written, "old", &stream_text("partial"));
        frame(&mut p, &mut written, "old", &stream_text("partial"));
        frame(&mut p, &mut written, "new", &rewritten_text("partial"));
        frame(&mut p, &mut written, "new", &rewritten_text("partial"));
        frame(
            &mut p,
            &mut written,
            "new",
            &rewritten_text("partial\nlet item_3 = compute(item_3);\n"),
        );
        assert!(
            written.iter().any(|l| l.contains("other_2")),
            "the rewrite inside the consumed tail must reach scrollback — adoption feeds only lines past the consumed watermark, so the rewrite is silently dropped: {written:?}"
        );

        let mut same = planner();
        let mut written: Vec<String> = Vec::new();
        frame(&mut same, &mut written, "old", &stream_text("partial"));
        frame(&mut same, &mut written, "old", &stream_text("partial"));
        let before = written.len();
        frame(&mut same, &mut written, "new", &stream_text("partial"));
        frame(&mut same, &mut written, "new", &stream_text("partial"));
        assert!(
            !written[before..]
                .iter()
                .any(|l| l.contains("intro paragraph.")),
            "an unrewritten continuation republishes nothing committed: {written:?}"
        );
    }

    fn assert_rolling_matches_full(texts: &[&str], width: usize) {
        use crate::ui::render::markdown::{MarkdownRenderer, OpenFenceRows};
        use crate::ui::theme::{Appearance, ColorMode, Theme};

        let factory_of = || {
            let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
            let fence_renderer = MarkdownRenderer::new(&theme);
            Box::new(move |opener: &str, width: usize| {
                OpenFenceRows::new(&fence_renderer, opener, width).map(|machine| {
                    Box::new(machine) as Box<dyn crate::ui::render::markdown::FenceMachine>
                })
            }) as Box<crate::ui::render::markdown::FenceFactory>
        };
        let mut full = StreamPlanner::with_fence_factory(factory_of());
        let mut rolling = StreamPlanner::with_fence_factory(factory_of());
        let mut buffer = String::new();
        let mut base = 0usize;
        let mut fed = 0usize;
        for (frame, text) in texts.iter().enumerate() {
            buffer.push_str(&text[fed..]);
            fed = text.len();
            let full_plan = full.plan(1, &[block("s", text)], &[], width, &render_marked);
            let rolling_plan = rolling.plan(
                1,
                &[TextBlock {
                    id: "s",
                    text: &buffer,
                    base,
                    revision: 0,
                }],
                &[],
                width,
                &render_marked,
            );
            let shape = |batches: &HashMap<String, Batch>| {
                batches
                    .iter()
                    .map(|(id, b)| (id.clone(), b.lines.clone(), b.continues))
                    .collect::<Vec<_>>()
            };
            let active_shape = |batches: &[Batch]| {
                batches
                    .iter()
                    .map(|b| (b.lines.clone(), b.continues))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                active_shape(&full_plan.active),
                active_shape(&rolling_plan.active),
                "frame {frame}: active batches differ"
            );
            assert_eq!(
                shape(&full_plan.finalized),
                shape(&rolling_plan.finalized),
                "frame {frame}: finalized batches differ"
            );
            match (full.pending("s"), rolling.pending("s")) {
                (None, None) => {}
                (Some(f), Some(r)) => {
                    assert_eq!(f.text, r.text, "frame {frame}: pending text");
                    assert_eq!(f.written, r.written, "frame {frame}: written");
                    assert_eq!(f.open_fence, r.open_fence);
                    assert_eq!(f.diagram, r.diagram);
                    assert_eq!(f.tail_rows, r.tail_rows, "frame {frame}: tail rows");
                    assert_eq!(f.stable_len, r.stable_len, "frame {frame}: stable len");
                }
                (a, b) => panic!(
                    "frame {frame}: pending mismatch: {:?} vs {:?}",
                    a.map(|p| p.text),
                    b.map(|p| p.text)
                ),
            }
            if let Some(pending) = rolling.pending("s") {
                let floor = pending.trim_floor;
                if floor > base {
                    buffer.drain(..floor - base);
                    base = floor;
                }
            }
        }
    }

    #[test]
    fn an_unparked_stream_adopts_a_revision_rollback() {
        use crate::ui::render::markdown::{MarkdownRenderer, OpenFenceRows};
        use crate::ui::theme::{Appearance, ColorMode, Theme};

        let factory_of = || {
            let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
            let fence_renderer = MarkdownRenderer::new(&theme);
            Box::new(move |opener: &str, width: usize| {
                OpenFenceRows::new(&fence_renderer, opener, width).map(|machine| {
                    Box::new(machine) as Box<dyn crate::ui::render::markdown::FenceMachine>
                })
            }) as Box<crate::ui::render::markdown::FenceFactory>
        };
        let mut p = StreamPlanner::with_fence_factory(factory_of());
        let mut written: Vec<String> = Vec::new();
        let mut frame = |live: &[TextBlock], settled: &[TextBlock], written: &mut Vec<String>| {
            let out = plan(&mut p, live, settled);
            let ids: Vec<&str> = live.iter().chain(settled.iter()).map(|b| b.id).collect();
            for batch in out.active.iter().chain(
                ids.iter()
                    .filter_map(|id| out.finalized.get(*id))
                    .collect::<Vec<_>>(),
            ) {
                written.extend(batch.lines.iter().cloned());
            }
        };
        let full = "```rust\nalpha()\nbeta()\ngamma()\ndelta()\n";
        frame(&[block("s", full)], &[], &mut written);
        frame(&[], &[], &mut written);
        let retracted = TextBlock {
            id: "s",
            text: "```rust\nalpha()\nbeta()\ngamma()\ndelta",
            base: 0,
            revision: 1,
        };
        frame(std::slice::from_ref(&retracted), &[], &mut written);
        frame(&[], &[retracted], &mut written);
        for needle in ["alpha", "beta", "gamma"] {
            let count = written.iter().filter(|line| line.contains(needle)).count();
            assert_eq!(
                count, 1,
                "{needle:?} must commit exactly once, the rollback must not restart the stream: {written:?}"
            );
        }
        let count = written.iter().filter(|line| line.contains("delta")).count();
        assert_eq!(
            count, 1,
            "the youngest line commits exactly once, at the settlement: {written:?}"
        );
    }

    #[test]
    fn a_retraction_past_the_committed_watermark_restarts_the_stream() {
        let mut p = StreamPlanner::default();
        let mut written: Vec<String> = Vec::new();
        let mut frame = |live: &[TextBlock], settled: &[TextBlock], written: &mut Vec<String>| {
            let out = plan(&mut p, live, settled);
            let ids: Vec<&str> = live.iter().chain(settled.iter()).map(|b| b.id).collect();
            for batch in out.active.iter().chain(
                ids.iter()
                    .filter_map(|id| out.finalized.get(*id))
                    .collect::<Vec<_>>(),
            ) {
                written.extend(batch.lines.iter().cloned());
            }
        };
        frame(
            &[block("s", "weighing the options.\n\nprogress fills tail")],
            &[],
            &mut written,
        );
        frame(&[], &[], &mut written);
        frame(
            &[TextBlock {
                id: "s",
                text: "weighing the o",
                base: 0,
                revision: 1,
            }],
            &[],
            &mut written,
        );
        let regrown = TextBlock {
            id: "s",
            text: "weighing the options.\n\ndurable answer.\n",
            base: 0,
            revision: 1,
        };
        frame(std::slice::from_ref(&regrown), &[], &mut written);
        frame(&[], &[regrown], &mut written);
        for line in written.iter() {
            assert!(
                !(line.contains("weighing the o") && !line.contains("weighing the options.")),
                "the displaced fragment must never print as a row of its own: {line:?} in {written:?}"
            );
        }
        assert_eq!(
            written
                .iter()
                .filter(|line| line.contains("weighing the options."))
                .count(),
            2,
            "the restart replays the committed line whole, exactly once more: {written:?}"
        );
        assert_eq!(
            written
                .iter()
                .filter(|line| line.contains("durable answer."))
                .count(),
            1,
            "the durable continuation prints exactly once: {written:?}"
        );
    }

    #[test]
    fn a_rolling_input_plans_like_the_whole_text() {
        let prose: Vec<String> = {
            let mut text = String::new();
            let mut frames = Vec::new();
            for line in [
                "First paragraph here.\n",
                "\n",
                "Second paragraph starts\n",
                " and continues.\n",
                "\n",
                "Third.",
            ] {
                text.push_str(line);
                frames.push(text.clone());
            }
            frames
        };
        assert_rolling_matches_full(&prose.iter().map(String::as_str).collect::<Vec<_>>(), W);

        let fence: Vec<String> = {
            let mut text = String::from("intro\n\n");
            let mut frames = vec![text.clone()];
            text.push_str("```rust\n");
            frames.push(text.clone());
            for n in 0..6 {
                text.push_str(&format!("fn body_{n}() {{ work({n}); }}\n"));
                frames.push(text.clone());
            }
            text.push_str("```\n");
            frames.push(text.clone());
            text.push_str("\nafter the fence.\n");
            frames.push(text.clone());
            text.push_str("\nmore.");
            frames.push(text);
            frames
        };
        assert_rolling_matches_full(&fence.iter().map(String::as_str).collect::<Vec<_>>(), W);
    }

    #[test]
    fn a_rolling_input_survives_a_resize_inside_the_fence() {
        use crate::ui::render::markdown::{MarkdownRenderer, OpenFenceRows};
        use crate::ui::theme::{Appearance, ColorMode, Theme};

        let factory_of = || {
            let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
            let fence_renderer = MarkdownRenderer::new(&theme);
            Box::new(move |opener: &str, width: usize| {
                OpenFenceRows::new(&fence_renderer, opener, width).map(|machine| {
                    Box::new(machine) as Box<dyn crate::ui::render::markdown::FenceMachine>
                })
            }) as Box<crate::ui::render::markdown::FenceFactory>
        };
        let mut text = String::from("intro\n\n```rust\n");
        for n in 0..5 {
            text.push_str(&format!("fn resize_{n}() {{ work({n}); }}\n"));
        }
        let mut full = StreamPlanner::with_fence_factory(factory_of());
        let mut rolling = StreamPlanner::with_fence_factory(factory_of());
        let end = text.len() / 2;
        let mut buffer = text[..end].to_owned();
        let mut base = 0usize;
        full.plan(1, &[block("s", &text[..end])], &[], 60, &render_marked);
        rolling.plan(
            1,
            &[TextBlock {
                id: "s",
                text: &buffer,
                base,
                revision: 0,
            }],
            &[],
            60,
            &render_marked,
        );
        if let Some(pending) = rolling.pending("s") {
            let floor = pending.trim_floor;
            if floor > base {
                buffer.drain(..floor - base);
                base = floor;
            }
        }
        buffer.push_str(&text[end..]);
        let full_plan = full.plan(1, &[block("s", &text)], &[], 30, &render_marked);
        let rolling_plan = rolling.plan(
            1,
            &[TextBlock {
                id: "s",
                text: &buffer,
                base,
                revision: 0,
            }],
            &[],
            30,
            &render_marked,
        );
        let lines_of = |plan: &Plan| {
            plan.active
                .iter()
                .flat_map(|b| b.lines.iter().cloned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            lines_of(&full_plan),
            lines_of(&rolling_plan),
            "resize frame"
        );
        text.push_str("```\n\ndone.\n\nfinal");
        buffer.push_str("```\n\ndone.\n\nfinal");
        let full_plan = full.plan(1, &[block("s", &text)], &[], 30, &render_marked);
        let rolling_plan = rolling.plan(
            1,
            &[TextBlock {
                id: "s",
                text: &buffer,
                base,
                revision: 0,
            }],
            &[],
            30,
            &render_marked,
        );
        assert_eq!(
            lines_of(&full_plan),
            lines_of(&rolling_plan),
            "closing frame"
        );
    }

    #[test]
    fn frame_cost_is_independent_of_the_committed_prefix() {
        use crate::ui::render::markdown::{MarkdownRenderer, OpenFenceRows};
        use crate::ui::theme::{Appearance, ColorMode, Theme};

        fn measure(prefix: &str, tail: &str, append: bool) -> (usize, usize) {
            let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
            let fence_renderer = MarkdownRenderer::new(&theme);
            let renderer = MarkdownRenderer::new(&theme);
            let factory = Box::new(move |opener: &str, width: usize| {
                OpenFenceRows::new(&fence_renderer, opener, width).map(|machine| {
                    Box::new(machine) as Box<dyn crate::ui::render::markdown::FenceMachine>
                })
            }) as Box<crate::ui::render::markdown::FenceFactory>;
            let rendered_bytes = std::cell::Cell::new(0usize);
            let render = |source: &str, width: usize| {
                rendered_bytes.set(rendered_bytes.get() + source.len());
                renderer.render(source, width, 0)
            };
            let mut p = StreamPlanner::with_fence_factory(factory);
            let mut text = format!("{prefix}{tail}");
            p.plan(1, &[block("s", &text)], &[], W, &render);
            p.plan(1, &[block("s", &text)], &[], W, &render);
            rendered_bytes.set(0);
            take_hashed_bytes();
            for _ in 0..20 {
                if append {
                    text.push('x');
                }
                p.plan(1, &[block("s", &text)], &[], W, &render);
            }
            (take_hashed_bytes(), rendered_bytes.get())
        }

        let prose_prefix = |paras: usize| -> String {
            (1..=paras)
                .map(|n| format!("committed paragraph {n}."))
                .collect::<Vec<_>>()
                .join("\n\n")
                + "\n\n"
        };
        let fence_tail = "```rust\nfn one() {}\nfn live()";
        for (name, tail, append) in [
            ("prose unchanged", "tail line", false),
            ("prose appended", "tail line", true),
            ("open fence unchanged", fence_tail, false),
            ("open fence appended", fence_tail, true),
        ] {
            let short = measure(&prose_prefix(2), tail, append);
            let long = measure(&prose_prefix(120), tail, append);
            assert_eq!(
                short, long,
                "{name}: the cost must not grow with the committed prefix: short={short:?} long={long:?}"
            );
        }
    }

    #[test]
    fn character_stream_commits_each_block_once_through_the_screen() {
        use crate::ui::render::testterm::Emu;
        use crate::ui::render::{Frame, Screen};

        let answer = "## Title\n\nFirst paragraph here.\n\n- one\n- two\n\n```ts\nlet x = 1;\n```\n\nLast line.";
        let (cols, rows) = (50u16, 14u16);
        let mut screen = Screen::new((cols, rows), true);
        let mut emu = Emu::new(cols as usize, rows as usize);
        let width = cols as usize - 3;
        let mut planner = StreamPlanner::new();
        let mut live_text = String::new();

        let step = |planner: &mut StreamPlanner,
                    live: &[TextBlock],
                    settled: &[TextBlock],
                    emu: &mut Emu,
                    screen: &mut Screen| {
            let plan = planner.plan(1, live, settled, width, &render_marked);
            let mut commits: Vec<String> = Vec::new();
            for (_, batch) in plan.finalized {
                commits.push(batch.lines.join("\n"));
            }
            for batch in plan.active {
                commits.push(batch.lines.join("\n"));
            }
            let mut tail = Vec::new();
            for block in live {
                if let Some(Pending { text: rest, .. }) = planner.pending(block.id) {
                    tail.extend(rest.lines().map(|l| format!("~{l}")));
                }
            }
            tail.push("composer".to_owned());
            let frame = Frame {
                commits,
                live: tail,
                cursor: None,
                ..Frame::default()
            };
            emu.feed(&screen.render(&frame, (cols, rows)));
        };

        step(&mut planner, &[], &[], &mut emu, &mut screen);
        for ch in answer.chars() {
            live_text.push(ch);
            step(
                &mut planner,
                &[block("s", &live_text)],
                &[],
                &mut emu,
                &mut screen,
            );
        }
        step(
            &mut planner,
            &[],
            &[block("s", answer)],
            &mut emu,
            &mut screen,
        );

        let transcript = emu.transcript();
        for phrase in [
            "Title",
            "First paragraph here.",
            "one",
            "two",
            "let x = 1;",
            "Last line.",
        ] {
            let count = transcript
                .iter()
                .filter(|l| l.contains(phrase) && !l.starts_with('~'))
                .count();
            assert_eq!(
                count, 1,
                "{phrase:?} must be committed exactly once: {transcript:#?}"
            );
        }
        let positions: Vec<usize> = [
            "Title",
            "First paragraph here.",
            "one",
            "let x = 1;",
            "Last line.",
        ]
        .iter()
        .map(|p| transcript.iter().position(|l| l.contains(p)).unwrap())
        .collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{positions:?}");
        assert!(!emu.rows_text().iter().any(|r| r.starts_with('~')));
    }

    #[test]
    fn streamed_batches_compose_the_whole_rendering() {
        use crate::ui::render::markdown::MarkdownRenderer;
        use crate::ui::render::panel::strip_escapes;
        use crate::ui::theme::{Appearance, ColorMode, Theme};

        let theme = Theme::system(ColorMode::TrueColor, Appearance::Dark, None);
        let renderer = MarkdownRenderer::new(&theme);
        const WIDTH: usize = 44;
        let render = |source: &str, width: usize| renderer.render(source, width, 0);
        let nonempty = |rows: &[String]| {
            rows.iter()
                .filter(|row| !strip_escapes(row).trim().is_empty())
                .cloned()
                .collect::<Vec<_>>()
        };
        let scenarios: [(&str, &str); 9] = [
            (
                "mixed",
                "# Title\n\nFirst paragraph here with **bold** and `code`.\n\n- one\n- two\n\n```rust\nlet x = 1;\n```\n\nLast line.",
            ),
            (
                "setext",
                "A setext title\n===============\n\nBody after the heading.",
            ),
            (
                "lazy-list",
                "- item one\ncontinued lazily\n- item two\n\nAfter the list.",
            ),
            (
                "table",
                "| a | b |\n|---|---|\n| 1 | 2 |\n\nAfter the table.",
            ),
            (
                "loose-list-fence",
                "- item\n\n  ```\n  inside\n  ```\n\nAfter.",
            ),
            ("html-block", "<div>\nmarkup\n</div>\n\nAfter the block."),
            (
                "softbreak-lines",
                "line one\nline two\nline three\n\nnext block.",
            ),
            ("hardbreak-lines", "line one  \nline two\n\nnext block."),
            (
                "quote-para",
                "> quoted first\n> quoted second\n\nplain after.",
            ),
        ];
        for (name, document) in scenarios {
            let mut planner = StreamPlanner::new();
            let mut batches: Vec<String> = Vec::new();
            let mut frames: Vec<&str> = Vec::new();
            let mut at = 0;
            while at < document.len() {
                at = (at + 7).min(document.len());
                while !document.is_char_boundary(at) {
                    at += 1;
                }
                frames.push(&document[..at]);
            }
            if frames.last().copied() != Some(document) {
                frames.push(document);
            }
            for text in frames {
                let plan = planner.plan(1, &[block("s", text)], &[], WIDTH, &render);
                for batch in plan.active {
                    batches.extend(batch.lines);
                }
            }
            let plan = planner.plan(1, &[], &[block("s", document)], WIDTH, &render);
            for batch in plan.finalized.into_values() {
                batches.extend(batch.lines);
            }
            assert_eq!(
                nonempty(&batches),
                nonempty(&renderer.render(document, WIDTH, 0)),
                "{name}: batches must compose the whole rendering"
            );
        }

        let document = "before\n\n```rust\nfn a() {}\nfn b() {}\n";
        let mut planner = StreamPlanner::new();
        let mut batches: Vec<String> = Vec::new();
        let mut at = 0;
        while at < document.len() {
            at = (at + 5).min(document.len());
            let plan = planner.plan(1, &[block("s", &document[..at])], &[], WIDTH, &render);
            for batch in plan.active {
                batches.extend(batch.lines);
            }
        }
        let plan = planner.plan(1, &[], &[block("s", document)], WIDTH, &render);
        for batch in plan.finalized.into_values() {
            batches.extend(batch.lines);
        }
        let whole: Vec<String> = renderer
            .render("before\n\n```rust\nfn a() {}\nfn b() {}\n```\n", WIDTH, 0)
            .into_iter()
            .filter(|row| !strip_escapes(row).trim().is_empty())
            .collect();
        assert_eq!(
            batches
                .iter()
                .filter(|row| !strip_escapes(row).trim().is_empty())
                .count(),
            whole.len(),
            "an unclosed fence commits the same rows the closed block renders"
        );
        assert!(
            batches
                .iter()
                .any(|row| strip_escapes(row).contains("fn a()")),
            "{batches:?}"
        );

        let document = "see [the reference] for details.\n\nmore text follows.\n\n[the reference]: https://example.com";
        let mut planner = StreamPlanner::new();
        let mut batches: Vec<String> = Vec::new();
        let mut at = 0;
        while at < document.len() {
            at = (at + 5).min(document.len());
            let plan = planner.plan(1, &[block("s", &document[..at])], &[], WIDTH, &render);
            for batch in plan.active {
                batches.extend(batch.lines);
            }
        }
        let plan = planner.plan(1, &[], &[block("s", document)], WIDTH, &render);
        for batch in plan.finalized.into_values() {
            batches.extend(batch.lines);
        }
        let joined = batches.join("\n");
        assert!(
            joined.contains("see [the reference] for details."),
            "the reference stays literal in the committed rows: {joined}"
        );
        assert!(
            joined.contains("https://example.com"),
            "the definition line is committed too: {joined}"
        );
    }
}
