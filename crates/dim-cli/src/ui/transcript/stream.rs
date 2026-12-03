//! Commits a streaming answer one Markdown block at a time (port of the
//! `createStreamingCommitPlanner` contract).
//!
//! The planner remembers, per stream, how much of the text already went into
//! scrollback (`committed_len`). Each frame it reports the newly closed
//! batches of live streams, and for streams that finished (their settled twin
//! arrived) only the remainder — never the part already written.
//!
//! A code fence still open at the end of the text commits its finished lines
//! as they arrive. Those rows come from a [`FenceMachine`] fed each line
//! once, not from re-rendering the fence's whole source every frame: the
//! machine's rows are byte-identical to the batch render of the closed fence
//! (the tests in `render/markdown.rs` pin that contract), and the planner
//! keeps no copy of the source it already consumed.

/// Lays out one batch of Markdown source at a width.
pub type RenderFn<'a> = dyn Fn(&str, usize) -> Vec<String> + 'a;
use super::split::{
    Scanner, closes_fence, is_diagram, shared_prefix_split, split_streaming_markdown,
};
use crate::ui::render::markdown::{FenceFactory, FenceMachine};
use std::collections::HashMap;

/// An assistant text block as the projection sees it.
///
/// `base` is the absolute position of `text[0]` in the stream's own text:
/// zero for the full text, further in when the caller keeps only the
/// uncommitted tail. Positions the planner reports — `stable_len`, the
/// committed watermark — are always absolute in the stream's text, never
/// relative to `text`.
#[derive(Debug, Clone)]
pub struct TextBlock<'a> {
    pub id: &'a str,
    pub text: &'a str,
    pub base: usize,
    /// The revision of the row's text the producer reports: zero while the
    /// text only ever grows by appending, bumped when a write was not a pure
    /// append. A change the planner already consumed is unreadable to it, so
    /// a bump retracts the rows not yet written and rebuilds the stream's
    /// live state on the new text instead of building on rows other text
    /// wrote.
    pub revision: u64,
}

/// One block's input inside the planner: the text and the absolute position
/// it starts at. Every slice inside the pipeline is by absolute position;
/// the input must cover what is sliced.
#[derive(Clone, Copy)]
struct Input<'a> {
    text: &'a str,
    base: usize,
    revision: u64,
}

impl<'a> Input<'a> {
    /// Absolute end of the input: where the stream's text stands now.
    fn end(&self) -> usize {
        self.base + self.text.len()
    }

    /// The absolute range `from..to` of the stream's text. Both ends must be
    /// covered by the input; slicing outside the coverage is a pipeline bug.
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

    /// The input from absolute position `from` to its end.
    fn tail_from(&self, from: usize) -> &'a str {
        self.slice(from.max(self.base), self.end())
    }
}

/// What a committed batch was rendered from, kept so it can be laid out again
/// at another width (resize, 2.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchSource {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Batch {
    pub lines: Vec<String>,
    pub source: Option<BatchSource>,
    /// The rows extend the block the previous batch began (an open code
    /// fence commits line by line): no blank row before them, and `source`
    /// is the whole block so far, replacing the earlier one.
    pub continues: bool,
}

#[derive(Debug, Default)]
pub struct Plan {
    /// Settled block id -> the remainder to write for it.
    pub finalized: HashMap<String, Batch>,
    /// Batches of live streams that closed this frame, in stream order.
    pub active: Vec<Batch>,
}

/// FNV-1a: the consumed prefix is compared by hash instead of byte by byte
/// on every frame, so the planner never keeps the source it already consumed
/// just to detect a rewrite.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Hash(u64);

#[cfg(test)]
thread_local! {
    /// Bytes passed to `Hash::of` in the current thread: the measure the
    /// per-frame work tests count. Incremental extension hashing (`advance`,
    /// `commit_to`) never re-reads the prefix, so it does not count here.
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
    /// Bytes copied into [`BatchSource`]s in the current thread: the
    /// per-frame work tests count them. A batch source is committed history,
    /// so copying it must stay proportional to what the frame commits, not
    /// to what scrollback already holds.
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
        // Byte at a time: only this order composes across the extension
        // boundaries consumption advances at.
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
    /// Byte length of the text already consumed: committed blocks plus the
    /// finished fence lines fed to the machine.
    consumed: usize,
    /// Hash of the consumed prefix when it was consumed, extended as
    /// consumption advances. Compared against the live text each frame, so
    /// a stream whose committed rows came from other text starts over
    /// instead of building on them.
    consumed_hash: Hash,
    /// Hash of the committed prefix, extended as the watermark advances.
    /// The watermark never moves back, so the prefix it covers is always the
    /// one the hash was built from; a rewritten input whose committed rows
    /// diverge fails validation instead of slicing the mismatch mid-line.
    committed_hash: Hash,
    /// Byte length of the text committed into scrollback as whole blocks.
    committed_len: usize,
    /// Rows of the block at `committed_len` already written (an open fence's
    /// finished lines).
    open_rows: usize,
    /// The machine of the fence open at the end of the text, and the width
    /// it was built for.
    fence: Option<Box<dyn FenceMachine>>,
    fence_width: usize,
    /// Offset where the fence window (its opener line) starts in the full
    /// text: batch sources of fence commits span the whole window.
    window_start: usize,
    /// The machine fence's marker run. `open_fence` reports a fence still
    /// open at the end of the text, so it cannot serve here: the machine
    /// must recognize its closing line in the frame it arrives, when the
    /// split no longer reports an open fence.
    marker: String,
    /// End offset of every fed fence line whose rows have not committed yet,
    /// in order; `committed_len` is the end of the last released one.
    line_ends: std::collections::VecDeque<usize>,
    /// End offset of the last line fed to the machine, committed or not:
    /// released lines drop out of `line_ends`, so the watermark alone cannot
    /// say how much of the window the machine already holds.
    fed_through: usize,
    /// End offset of the opener line: where the first body line starts.
    /// A rewind re-feeds from here at the earliest, so the opener never
    /// passes through the machine twice.
    fence_body_start: usize,
    /// The marker run of the fence open at the end of the text.
    open_fence: Option<String>,
    /// The fence open at the end of the text is a diagram (mermaid).
    open_diagram: bool,
    /// The source whose rows the live region shows: everything after the
    /// committed watermark for the legacy path, the unfinished trailing
    /// line for a machine-served fence. Never a copy of what scrollback
    /// already has rows for.
    window: String,
    /// Rows of the live region laid out once per change, keyed by
    /// (width, committed watermark, text length, hash of the window): an
    /// unchanged frame at the same width does not lay out again.
    tail_cache: Option<(usize, usize, usize, Vec<String>)>,
    /// Byte length of the text scrollback covers: the committed blocks, and
    /// for a fence still open at the end also its finished lines, since
    /// their rows are already written. The history entry of a resize carries
    /// exactly this prefix.
    stable_len: usize,
    /// The incremental scan of the text: settlement state — fence context,
    /// the watermark — folded from every completed line exactly once. All
    /// positions in it are absolute in the stream's own text.
    scanner: Scanner,
    /// The text revision this stream's state was built on: a different
    /// revision in the input means the producer rewrote the text in place,
    /// and the watermarks retract before any further planning.
    revision: u64,
    /// Whether this stream's batches carry their committed source.
    batch_sources: bool,
}

impl ActiveStream {
    /// Some of the stream is in scrollback: whole blocks, or the finished
    /// lines of an open fence.
    fn wrote(&self) -> bool {
        self.committed_len > 0 || self.open_rows > 0
    }

    /// Extends the consumed watermark to `end`, which must extend the
    /// prefix already consumed and be covered by the input.
    fn advance(&mut self, input: Input, end: usize) {
        if end <= self.consumed {
            return;
        }
        self.consumed_hash = self
            .consumed_hash
            .bytes(input.slice(self.consumed, end).as_bytes());
        self.consumed = end;
    }

    /// Marks the blocks up to `end` committed into scrollback. The
    /// scrollback coverage watermark moves with it: rows of everything up to
    /// `end` are written, so the input may trim up to here.
    fn commit_to(&mut self, input: Input, end: usize) {
        if input.base <= self.committed_len && self.committed_len < end {
            self.committed_hash = self
                .committed_hash
                .bytes(input.slice(self.committed_len, end).as_bytes());
        }
        self.committed_len = end;
        self.stable_len = end;
    }

    /// The input still is the same stream's text. A full input validates the
    /// consumed prefix byte for byte (by hash); a trimmed input — the
    /// caller's rolling suffix of an append-only stream — can only validate
    /// structural continuity: it must reach from at or before the committed
    /// watermark to at or past the consumed one. The dropped prefix is
    /// unverifiable by construction; the producer of trimmed input is the
    /// caller's own append-only buffer, and every rewrite of already shown
    /// text arrives with a revision bump instead (the contract on `plan`).
    fn consistent_with(&self, input: Input) -> bool {
        if input.end() < self.consumed {
            return false;
        }
        if input.base > 0 {
            return input.base <= self.committed_len;
        }
        Hash::of(input.slice(0, self.consumed).as_bytes()) == self.consumed_hash
    }

    /// Whether the stream may adopt the input as the continuation of its
    /// text. At the same revision this is exactly `consistent_with`. A
    /// different revision is the producer's declaration that the text was
    /// rewritten in place, and the input validates structurally instead:
    /// it must reach from at or before the committed watermark to at or
    /// past it — the watermark indexes rows already written, a rollback
    /// behind it would slice new text from the middle of a committed line
    /// — and it must cover the scan position the rollback rewinds to,
    /// because the rescan and a surviving fence machine's re-feed read
    /// from there. A full input, whose committed prefix is in hand, also
    /// validates it byte for byte against the hash the watermark was built
    /// on: a rewrite diverging inside rows already committed restarts the
    /// stream instead of building new rows on top of them. A trimmed input
    /// cannot re-read the prefix it dropped, so it validates structurally
    /// only — the same limit `consistent_with` accepts for it.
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

/// The live part of a stream (see [`StreamPlanner::pending`]).
pub struct Pending<'a> {
    /// The uncommitted source: the unfinished block, or only the fence's
    /// unfinished trailing line when a machine serves the fence (`tail_rows`
    /// carries its rows then).
    pub text: &'a str,
    /// Rendered rows of the open block already committed: the live region
    /// skips them in a whole-window render. Zero for a machine-served fence,
    /// whose `tail_rows` are already the remainder.
    pub written: usize,
    /// The marker run of a fence still open at the end of the text.
    pub open_fence: Option<&'a str>,
    /// The tail is an open diagram fence: it is drawn only once it closes.
    pub diagram: bool,
    /// The live rows of a machine-served fence, already laid out at the
    /// current width. `None` otherwise: the caller renders `text` through
    /// [`render_open`].
    pub tail_rows: Option<&'a [String]>,
    /// How much of the stream's text the rows in scrollback cover.
    pub stable_len: usize,
    /// The absolute position the caller may trim the input to: the committed
    /// watermark. Everything before it is in scrollback rows or in the
    /// machine, which a resize rebuilds from width-independent state instead
    /// of the window's source.
    pub trim_floor: usize,
}

/// Lays out `text` whose last fence is still open as the code block it will
/// be: the fence is closed for the renderer (an unclosed fence would read as
/// plain text) and the closing row dropped again.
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
    /// Streams whose live row is gone but whose settled twin has not arrived:
    /// forgetting them would commit the settled block whole on top of the rows
    /// already streamed.
    parked: Vec<ActiveStream>,
    revision: u64,
    started: bool,
    fence: Option<Box<FenceFactory>>,
    /// Whether batches carry their committed source. Callers whose input is
    /// the rolling tail of a stream cannot slice the fence's whole window out
    /// of it, and callers that extend their history block in place never read
    /// batch sources; both need them off.
    batch_sources: bool,
}

impl Default for StreamPlanner {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamPlanner {
    /// A planner without a fence renderer: open fences commit through
    /// [`render_open`], re-rendering their window. Production wiring uses
    /// [`with_fence_factory`](Self::with_fence_factory).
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

    /// Batches carry no committed source: the caller assembles its history
    /// block from the input itself, so the source copy would be dead weight —
    /// and with a rolling input it could not even be sliced.
    pub fn without_batch_sources(mut self) -> Self {
        self.batch_sources = false;
        self
    }

    /// A planner whose open fences stream through machines built by
    /// `factory`, one machine per fence window.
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

    /// Restarts the stream `id` over a rewrite that reached into rows already
    /// written, resuming at `resume_at`: the furthest offset the rows in
    /// scrollback stand for in both the published text `committed` and the
    /// revised text — the last block boundary both sides close, or the last
    /// finished body line of a fence still open in both. Returns `resume_at`;
    /// zero means no shared closed boundary survives and the caller falls
    /// back to a wholesale restart.
    ///
    /// The seeded stream stands exactly where the rows already written left
    /// it: the committed watermark covers the shared prefix, the scanner
    /// resumes at its end, and inside a fence the machine is re-fed the
    /// shared finished lines once so its highlight state is the one their
    /// predecessors fixed — their rows are drained and dropped (scrollback
    /// already holds them), never emitted a second time. Because the stream
    /// counts as written, a settlement whose text arrives without further
    /// growth still pairs with it and commits only the revised remainder
    /// instead of replaying the whole text or printing nothing.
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
                // A finished blank line behind the shared body lines makes
                // the drain release every row they produced: scrollback
                // already holds them, so they are counted and dropped. The
                // rewind then discards the blank line itself, leaving the
                // machine at the exact state the last shared line fixed,
                // its checkpoint consumed so a resize rewinds nothing more.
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
                // A fence the renderer does not draw line by line cannot
                // resume inside its window: fall back to the boundary
                // before it.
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

    /// `settled` holds the settled assistant blocks that have not been
    /// written to scrollback yet; a parked stream pairs only with one of them.
    ///
    /// The text of a live block must only ever grow by appending: bytes the
    /// planner already consumed are not re-read, so a rewrite in place would
    /// go unnoticed. When the source rewrote rows already shown — a history
    /// page prepending older text, a new projection — the caller passes a new
    /// `revision` instead, which starts every stream over and re-validates.
    /// Re-identified rows, unparked streams and settled twins still validate
    /// their consumed prefix themselves.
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
            // The row keeps its id when it settles; a prefix match is only for
            // a stream that was re-identified, and an earlier answer with the
            // same text must never be taken for the twin.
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
                // A stream still active under its own id is the caller's
                // append-only stream: at the same revision only a shrink of
                // the input below what was already consumed can break it,
                // and the input stays on the zero-cost fast path — the
                // projection the planner serves only ever extends a live
                // row's text. A rewrite of already consumed rows comes with
                // a revision bump instead (the contract on `plan`), and the
                // bump is exactly what re-validating costs nothing extra
                // against: a cross-revision input goes through `admits`, so
                // a retraction reaching into committed rows fails the
                // pairing instead of slicing new rows out of their middle.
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
            // A rollback may land the scan position behind the committed
            // watermark: the watermark clamps to the retraction's end, while
            // the rescan rewinds to the line boundary behind it, so the
            // pre-rollback invariant committed ≤ consumed holds again only
            // once scanning catches up — never against rows already written.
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

    /// The live part of a stream: its uncommitted source, whether its tail
    /// is an open fence or diagram, and for a machine-served fence its rows
    /// already laid out at the current width. The live region renders rows
    /// through the same pipeline the commit uses, so a row never changes
    /// shape when it moves from the live region into scrollback.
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
            // The machine's committed prefix stops at the last line whose
            // rows went out; the legacy path counts the finished lines of a
            // fence still open, so both are the watermark the live region
            // must not repeat.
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

    /// A live block under a new id continues the stream that already wrote
    /// part of the same text: take over its watermark. The consumed prefix
    /// validates whole: a rewrite anywhere in it — inside the committed rows
    /// or in the gap still ahead of them — restarts the stream instead of
    /// building new rows on top of rows other text wrote.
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

/// `text` with the marker run of a non-diagram fence still open at its end
/// appended, so it renders as the code block it is. A settled stream has no
/// more input coming: without the closer the unfinished tail renders as plain
/// text, losing the shape the lines already written had. Diagram fences are
/// not closed: they draw only from their whole source, and an unfinished one
/// stays literal. `text` must start at a block boundary (the fence it ends
/// in opened inside it).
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

/// The scan position a rollback to `input` rewinds to, and whether the
/// fence machine's window survives it. Shared by `roll_back` itself and by
/// `admits`, which needs the same position to know whether the input even
/// covers the region the rollback re-scans — an input trimmed past it could
/// never feed the rewind.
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

/// The producer rewrote the stream's text in place (its revision bumped):
/// everything the watermarks held past the text's new end retracts, and the
/// live state rebuilds on the new text. Rows already written to scrollback
/// stay — terminal history is append-only — and nothing they came from is
/// fed or emitted a second time: the committed watermark never moves back
/// over a line whose rows went out, the machine rewinds only the youngest
/// body line it holds, and scanning resumes at the retracted watermark, so
/// the frame emits nothing and the next growth feeds exactly the tail the
/// watermark does not cover. Positions inside a fence the machine serves
/// stay exact — its watermark always ends a finished line; a retraction into
/// the middle of a line is an approximation the scanner rewinds to the line
/// boundary behind it, and blocks the rewrite cut through re-scan from
/// there.
fn roll_back(stream: &mut ActiveStream, input: Input) {
    let end = input.end();
    let (machine, scan_pos) = rollback_scan(stream, input);
    if machine {
        // The machine rewinds to before its youngest body line: the state
        // that line's predecessors fixed, without re-reading the committed
        // source. The uncommitted lines feed again through the ordinary
        // scan — never before the opener — so `line_ends` and the watermarks
        // rebuild exactly, and rows the drain already released are not
        // emitted again.
        stream.fence.as_mut().expect("fence machine").rewind();
        stream.consumed = scan_pos;
        stream.fed_through = scan_pos;
        stream.line_ends.clear();
        stream.scanner = Scanner::rewound(scan_pos, Some(stream.marker.clone()));
    } else {
        if stream.fence.is_some() {
            // The retraction reached into rows the machine already released
            // (or removed the window whole): its checkpoint cannot serve
            // past them, so the machine goes. Rows already written stay in
            // scrollback by the append-only contract, and the window's
            // remainder renders through the fence-less tail, an
            // approximation this contradictory input accepts.
            stream.fence = None;
        }
        // Rows already in scrollback stay: the watermarks never move before
        // them. Only the uncommitted tail rewinds — the scanner resumes at
        // the last line boundary `end` covers, so a mid-line retraction loses
        // no fragment before it.
        stream.consumed = scan_pos;
        stream.fed_through = stream.fed_through.min(end);
        stream.line_ends.clear();
        stream.scanner = Scanner::rewound(scan_pos, None);
    }
    // The committed watermark never moves back: `admits` rejects a
    // retraction behind it, because rows of that text are already written
    // and growth over them would slice new blocks out of their middle. The
    // clamp below then never shrinks it — it stands for trimmed inputs the
    // structural check alone let through.
    debug_assert!(
        stream.committed_len <= end,
        "the committed watermark never retracts: committed={} end={end}",
        stream.committed_len,
    );
    // Every watermark clamps to the retracted end: the rows past it that
    // already reached scrollback stay physically, but the stream carries no
    // state over them — the settlement's assembly truncates the history
    // block to the new text, and the planner never re-emits what the
    // retraction left behind.
    stream.committed_len = stream.committed_len.min(end);
    stream.open_rows = 0;
    stream.stable_len = stream.stable_len.min(end);
    stream.tail_cache = None;
    stream.revision = input.revision;
    // The consumed hash indexed the pre-rewrite text: every position in it
    // past the new end is meaningless, and a full input arriving at this
    // revision in a later frame compares against it in `consistent_with`.
    // A full input re-seeds the hash over exactly the prefix the rollback
    // consumed; a trimmed input cannot re-hash what it no longer carries,
    // and continues validating structurally instead.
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
    // The scan folds the input's newly completed lines into the stream's
    // scanner and reports the settlement of the whole text; folding the same
    // lines once is byte-for-byte the scan of the whole buffer. A finalizing
    // frame keeps the previous frame's fence state and commits to the end
    // of the text, as it always did — except right after a rollback: the
    // scan position and any rebuilt fence machine are new state the rescan
    // already observed, so the fence flags refresh with it.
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
        // The fence settles at its closing line first: the machine's window
        // ends there, and the blocks behind the closer commit through the
        // ordinary path in the frames that follow. The scan mirrors
        // `closes_fence` the way the machine's own finish does: over the
        // settled region's finished lines, plus the settled text's final
        // line once the stream ends. Lines before the consumed watermark
        // held no closer — a closer line ends the machine the frame it is
        // scanned — so the scan starts there.
        let mut at_line = stream.window_start.max(stream.consumed).max(input.base);
        let mut scanned = input.tail_from(at_line);
        scanned = &scanned[..(end - at_line).min(scanned.len())];
        // The opener line is never its own closing fence; untagged fences
        // would otherwise end at the opener they started with.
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
    } else if stream.fence.is_some() {
        // A machine is alive until its closing line passes through it,
        // whether the fence still ends the text or closed in an earlier
        // frame inside a frame's scanned lines.
        feed_open_fence(stream, input, width, finalize, render, factory)
    } else if stream.open_fence.is_some() && !stream.open_diagram {
        feed_open_fence(stream, input, width, finalize, render, factory)
    } else {
        refresh_window(stream, input, width, render);
        Batch::default()
    };
    // The machine's commit stops at the closing fence line; a live stream
    // picks the blocks behind it up in the frames that follow. A finalizing
    // stream has no next frame: its one batch must carry every block the
    // text closes, or the rows behind the closer never reach scrollback.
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

/// The rows of the tail the live region draws, laid out once per change:
/// the same width and the same text redraw the same rows. The legacy tail is
/// everything after the committed watermark: the rows already written are a
/// prefix of what it renders, and the live region skips exactly that many.
fn refresh_window(stream: &mut ActiveStream, input: Input, width: usize, render: &RenderFn<'_>) {
    stream.window = input.tail_from(stream.committed_len).to_owned();
    // The finished lines of a fence still open are written already, so the
    // committed source of a resize reaches past the block watermark. The
    // scan position is the end of the last completed line — the same offset
    // a scan of the text's last newline gives, read in constant time.
    stream.stable_len = if stream.open_fence.is_some() {
        stream.scanner.position().max(stream.committed_len)
    } else {
        stream.committed_len
    };
    if stream.open_diagram {
        // An unfinished diagram never shows its source: no cached rows, so
        // the live region falls back to the placeholder instead.
        stream.tail_cache = None;
        return;
    }
    // The window is a suffix of the caller's append-only text, so its width,
    // the watermark it starts at and the length the text reached already
    // key it: bytes behind the watermark cannot change without a restart.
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

/// Renders and commits the blocks closing at `end`; for the block a
/// machine-served fence ends in, the machine yields the remaining rows.
fn commit_block(
    stream: &mut ActiveStream,
    input: Input,
    end: usize,
    width: usize,
    finalize: bool,
    render: &RenderFn<'_>,
) -> Batch {
    // A machine-served fence's block starts at the window's opener, not at
    // the watermark the drain advanced: the history entry must carry the
    // whole window so a resize reproduces every row.
    let machine = stream.fence.is_some();
    let start = if machine {
        stream.window_start
    } else {
        stream.committed_len
    };
    let source_owned;
    // The machine serves its rows itself: the window-spanning slice exists
    // only for the source a batch carries, and for the window's own render
    // in the fence-less path. A machine batch is the whole window once —
    // when the closer arrives — and a trimmed input no longer holds the
    // window's committed prefix, whose single copy the history block owns,
    // so that batch's source stays empty and resize re-highlights from the
    // history block's source instead.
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
        // The machine holds everything up to the last line fed into it;
        // released lines no longer sit in `line_ends`, so only the feed
        // watermark says where the remainder starts. Only the remainder is
        // sliced out of the input: the lines already fed are the machine's,
        // wherever the input begins.
        let fed = stream.fed_through.max(stream.window_start);
        let mut remainder = input.slice(fed.min(end), end).to_owned();
        // `finish` scans newline-terminated lines only, and a fence's last
        // line is a finished line even at the end of the input: the closing
        // marker `close_open_fence` appends (or the document's own final
        // closer) must pass through the machine, not render as a body row.
        if !remainder.is_empty() && !remainder.ends_with('\n') {
            remainder.push('\n');
        }
        // The machine's rows are already past everything it committed
        // mid-stream: `finish` emits only what the drain held back. The
        // commit end never passes the closing fence: `plan_blocks` caps it
        // there, so the remainder is the window's and nothing after it.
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

/// Feeds the fence machine every finished line not yet consumed and commits
/// the rows that became stable. Without a machine (no factory, or a fence
/// the renderer does not draw line by line) the window renders whole through
/// [`render_open`], as before.
fn feed_open_fence(
    stream: &mut ActiveStream,
    input: Input,
    width: usize,
    finalize: bool,
    render: &RenderFn<'_>,
    factory: Option<&FenceFactory>,
) -> Batch {
    // The end of the last completed line, in constant time from the scan.
    let stable = stream.scanner.position();
    if stream.fence.is_none()
        && stream.consumed < stable
        && let Some(factory) = factory
        && let Some(at) = input.tail_from(stream.committed_len).find('\n')
    {
        let opener_end = stream.committed_len + at;
        let machine = factory(input.slice(stream.committed_len, opener_end), width);
        if let Some(mut machine) = machine {
            // The opener is fed exactly once, here at creation: leaving it
            // to the scan would mix it into `line_ends` (whose entries count
            // body lines against the machine's drain) and a renderer that
            // cannot serve it must fall back before any state moved.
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
    // Feed finished lines up to the closing fence line. The closer ends
    // the machine: it emits the rows it held back plus the closer's, the
    // whole fence is committed source, and the text after it flows through
    // the ordinary block machinery in the frames that follow.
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
        if closing.is_none() && finalize && !rest.is_empty() {
            // The settled text's final line is a finished line even without
            // its newline: the closer ending the stream must close the
            // machine, not join the body rows.
            if closes_fence(rest.trim_end_matches('\n'), &marker) {
                closing = Some(at_line + rest.len());
            }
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
    // The drain releases every finished line but the youngest: the rows it
    // emits commit then.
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

/// The closing fence line completes: the machine finishes its window at the
/// closer (so its rows are the rows the batch render of the closed fence
/// gives), the fence's whole source commits, and the machine is gone.
fn finish_fence(stream: &mut ActiveStream, input: Input, end: usize) -> Batch {
    let mut machine = stream.fence.take().expect("fence machine");
    // The scan may have fed lines of this frame already: the remainder
    // starts after everything fed, committed or not, so none of the body
    // lines pass through the machine twice. Only the remainder comes out of
    // the input; the lines already fed are the machine's own.
    let fed = stream.fed_through.max(stream.window_start);
    let mut lines = machine.finish(input.slice(fed.min(end), end));
    // Held-back rows in the live region belong to lines already visible;
    // the drain rows of this finish are the remainder, so all of them go
    // out now.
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
    // The fence window is over: the rows the next blocks commit are a new
    // region, never a continuation of this batch, and nothing of them is
    // already written.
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

/// A resize rewinds the machine's youngest body line and re-wraps it in
/// place: the width-independent highlight state carries over, the lines the
/// committed watermark does not cover feed again through the ordinary scan,
/// and the rows of the lines already in scrollback are never re-read or
/// re-emitted — a resize replays them from the history blocks instead.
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

/// The pre-machine open-fence path: the whole finished window re-renders
/// every time a line completes. Kept for planners without a fence factory.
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
    // The consumed watermark stays at the committed blocks: the rows of the
    // finished fence lines are counted in `open_rows`, and the live tail
    // re-renders everything after the watermark with exactly that many rows
    // skipped.
    refresh_window(stream, input, width, render);
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::transcript::blocks::render_plain;

    /// Test renderer: plain wrapped text.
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

    /// A block whose text is the input's tail starting at absolute `base`:
    /// the rolling-input shape the caller's trimmed buffer takes.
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

    /// Two answers with identical text in one session, each streamed and
    /// settled under its own row id the way `App::transcript` drives the
    /// planner and the commit state: each answer goes out exactly once.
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
            let fresh = commits.plan(&ids).fresh;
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
            // The model output ends: the same row flips to a settled answer.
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

    /// Rows that were already committed must publish nothing when the
    /// source rewrites them in place: a shortened text and an in-place
    /// replacement both restart the stream instead of being swallowed by the
    /// watermark.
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

    /// The watermark follows a re-identification only while the row still
    /// carries the same bytes. After a rewrite, the stream starts over.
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

    /// A re-identified stream whose rewrite sits in the consumed but not yet
    /// committed region — the youngest finished fence line, fed to the
    /// machine but held back from the rows it drains — starts over exactly
    /// like a rewrite of the committed prefix. Validation that stops at the
    /// committed watermark adopts the stream, and adoption feeds only the
    /// lines past the consumed watermark to the machine: the rewritten line
    /// never enters it, and the rewrite is silently dropped from scrollback.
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

        // The fence ends at item_2: it is the youngest finished line, fed to
        // the machine but held back from draining — inside the consumed tail
        // and past the committed watermark exactly where validation used to
        // stop looking.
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
        // The youngest line drains once another line completes behind it:
        // the rewrite must surface with it.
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

        // The control: the same re-identification without the rewrite adopts
        // the stream, and nothing already committed is published again.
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

    /// Drives one stream of snapshots through two planners: one fed the
    /// whole text every frame, one fed only the rolling uncommitted tail,
    /// trimmed behind the planner's own trim floor the way the terminal
    /// keeps its input. Asserts the rolling stream's batches, watermarks and
    /// tails are byte-for-byte the full stream's at every frame.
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
            // The rolling input: extend the buffer with the new tail, plan,
            // then trim behind the planner's floor — never ahead of the
            // assembled history.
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

    /// A parked stream whose row reappears live with a bumped revision is
    /// adopted through the rollback, not restarted: the rollback's rescan
    /// covers the retracted region and the watermarks clamp to the new end,
    /// so nothing already committed is emitted again — neither when the row
    /// streams on nor when it settles. A restart instead (the outcome of
    /// validating the shrunken text against the old consumed watermark)
    /// commits the committed lines a second time. The retraction lands
    /// inside the machine's unfinished youngest line: past the committed
    /// watermark, behind the consumed one — the rollback rewinds exactly to
    /// the watermark and the youngest body line scans and feeds again.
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
        // Four finished body lines stream in one frame: the drain commits
        // alpha, beta and gamma — `committed_len` is the end of gamma at
        // byte 31 — and the machine holds the youngest line `delta()`, the
        // consumed watermark at the input's end, byte 39.
        let full = "```rust\nalpha()\nbeta()\ngamma()\ndelta()\n";
        frame(&[block("s", full)], &[], &mut written);
        frame(&[], &[], &mut written);
        // The row reappears live under its own id, retracted into the
        // machine's unfinished youngest line (end 36, between the committed
        // watermark 31 and the consumed one 39), its revision bumped.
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

    /// A retraction ending behind the committed watermark — the new text
    /// stops mid-line inside rows the stream already emitted — is no
    /// rollback the planner may adopt: growth over it would slice rows out
    /// of the middle of lines scrollback already carries, so the pairing
    /// rejects the input and the stream starts the rewritten text over.
    /// Where `an_unparked_stream_adopts_a_revision_rollback` pins the
    /// adoption side, this pins the rejection side of the same gate — and
    /// the restart's price with it: the unchanged prefix replays as whole
    /// lines, never a fragment cut loose mid-line.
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
        // Two finished paragraphs stream: the first commits into scrollback
        // (the watermark at the end of `weighing the options.\n\n`, byte
        // 23), the scan consumes the unfinished `progress fills tail`.
        frame(
            &[block("s", "weighing the options.\n\nprogress fills tail")],
            &[],
            &mut written,
        );
        frame(&[], &[], &mut written);
        // The durable rewrite diverges inside the committed first line and
        // ends inside it, at byte 14 — behind the committed watermark: a
        // retraction no rollback may adopt.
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
        // The text regrows past the watermark and settles: the restart
        // replays the unchanged prefix whole — `weighing the options.` a
        // second time — while nothing slices `weighing the o` out of the
        // committed line's middle as a fragment of its own.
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

    /// A rolling input — the trimmed tail of an append-only stream — plans
    /// byte-for-byte the same batches as the whole text, for prose, fenced
    /// code and a fence closing mid-stream.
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

    /// A rolling input resized in the middle of an open fence rebuilds the
    /// machine from the window lines it still holds, and still plans the
    /// full stream's batches.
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
        // Trim behind the floor, then resize: the machine rebuilds from the
        // lines the rolling input still holds.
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

    /// Per-frame validation and rendering work stays with the new input, not
    /// with what the stream already committed. Two streams of equal shape,
    /// one behind a short committed prefix and one behind a long one, must
    /// cost the same bytes — so the cost is independent of the committed
    /// length.
    #[test]
    fn frame_cost_is_independent_of_the_committed_prefix() {
        use crate::ui::render::markdown::{MarkdownRenderer, OpenFenceRows};
        use crate::ui::theme::{Appearance, ColorMode, Theme};

        /// Runs `frames` frames against one planner and returns the (hashed,
        /// rendered) bytes over the measured frames. `append` grows the text
        /// by one character per frame; with `newline` the frames end the
        /// tail line once, pushing one fresh fence line through the machine.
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
            // Reach the steady state: the prefix is committed and the tail
            // window is open, before the measure starts.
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
        // The committed prefix is prose that closes ahead of the tail. The
        // fence tail never closes, so its lines stay in the pending window:
        // the measure compares the cost of the committed prose behind it,
        // not of the window itself.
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

    /// The whole path: a streamed answer fed one character at a time through
    /// the planner and the screen leaves every block in scrollback exactly
    /// once, in order, and the unclosed tail only in the live region.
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

    /// The commit-composition contract (#2301): the non-empty rows of the
    /// batches a stream commits paragraph by paragraph are the non-empty
    /// rows of the whole document rendered once, in order. Widths match, so
    /// a committed row is the row the settled block ends with.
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

        // A fence still open at the end of the stream commits each finished
        // line as it arrives; the settled remainder renders it closed, so the
        // batch rows and the whole rendering still compose line by line.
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

        // A reference whose definition arrives after the reference stays
        // literal in the batches: nothing retroactively links what is already
        // committed. The definition line itself renders in both shapes.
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
