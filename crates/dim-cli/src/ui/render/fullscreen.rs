use std::collections::HashMap;
use std::io::Write;
use std::time::{Duration, Instant};

use ratatui::layout::{Position, Rect};

use crate::ui::render::Frame;
use crate::ui::render::panel::{clip, escape_len, strip_escapes};
use crate::ui::render::screen::{ActivityChip, scrub};
use crate::ui::terminal::{MouseEvent, MouseKind};
use crate::ui::text::{MARGIN_MARKS, THINKING_BAR, display_width};
use crate::ui::theme::Palette;
use crate::ui::theme::ansi::{Paint, fg, paint};

const BEGIN_SYNC: &[u8] = b"\x1b[?2026h";
const END_SYNC: &[u8] = b"\x1b[?2026l";
const CURSOR_SHOW: &[u8] = b"\x1b[?25h";
const CURSOR_HIDE: &[u8] = b"\x1b[?25l";
const ERASE_LINE: &[u8] = b"\x1b[2K";
pub const MIN_VIEW_ROWS: usize = 3;
const MULTI_CLICK: Duration = Duration::from_millis(400);
const WORD_SEPARATORS: &str = "!\"#$%&'()*+,-./:;<=>?@[\\]^`{|}~";
const SCROLLBAR_TRACK: &str = "│";
const SCROLLBAR_THUMB: &str = "┃";
const PICK_HINTS: [&str; 2] = ["e edit · b branch · f fork", "e edit"];

#[derive(Clone)]
pub struct ToolOffsets {
    pub starts: Vec<usize>,
    pub height: usize,
}

pub struct BlockRows {
    pub rows: Vec<String>,
    pub tools: Option<ToolOffsets>,
}

#[derive(Clone, Copy)]
pub struct Layout<'a> {
    pub cols: usize,
    pub tools: Option<&'a ToolOffsets>,
}

pub trait Document {
    fn overlay_item(&self, _row: usize) -> Option<(std::ops::Range<usize>, String)> {
        None
    }
    fn dropped(&self) -> usize;
    fn len(&self) -> usize;
    fn layout(&self, index: usize, cols: usize) -> BlockRows;
    fn is_tool_group(&self, _index: usize) -> bool {
        false
    }
    fn estimate(&self, index: usize, cols: usize) -> usize;
    fn message(&self, index: usize) -> Option<&str>;
    fn copy_message(&self, index: usize) -> Option<(&str, bool)>;
    fn cut(&self, index: usize) -> Option<u64>;
    fn branch(&self, _index: usize) -> Option<&str> {
        None
    }
    fn cards(&self, index: usize) -> Vec<String>;
    fn card_rows(&self, index: usize, layout: Layout<'_>, card: &str) -> Option<(usize, usize)>;
    fn card_at(&self, index: usize, layout: Layout<'_>, row: usize) -> Option<String>;
    fn disclosure(
        &self,
        _block: Option<usize>,
        _layout: Layout<'_>,
        _row: usize,
    ) -> Option<String> {
        None
    }
    fn collapsible_body(
        &self,
        _block: Option<usize>,
        _layout: Layout<'_>,
        _row: usize,
    ) -> Option<(String, usize)> {
        None
    }
    fn has_detail_rail(&self, _block: Option<usize>, _row: usize) -> bool {
        false
    }
    fn panel_thought(&self, _key: &str, _body: bool) -> bool {
        false
    }
    fn tool_rows(&self, _index: usize, _layout: Layout<'_>) -> Vec<usize> {
        Vec::new()
    }
    fn rewritten(&self, since: u64) -> (u64, Option<Vec<usize>>);
}

type CopyButtons<'a> = (usize, &'a str, [(usize, &'static str); 2]);

#[derive(Debug, PartialEq, Eq)]
pub enum MouseOutcome {
    Ignored,
    Redraw,
    Earlier,
    Copy(String),
    CopyMessage {
        block: usize,
        text: String,
        media: bool,
    },
    Overlay(isize),
    OverlayPick {
        row: usize,
        id: String,
    },
    Open(String),
    Activity(ActivityChip),
    Models,
    Composer {
        cell: Position,
        area: Rect,
    },
    Thought {
        key: String,
        body: bool,
    },
    Click {
        block: Option<usize>,
        row: usize,
    },
}

#[derive(Debug, Clone, Copy)]
struct Anchor {
    block: usize,
    offset: usize,
}

#[derive(PartialEq, Eq)]
struct Disclosure {
    block: Option<usize>,
    key: String,
}

struct Press {
    spot: MouseOutcome,
    text: String,
    target: Option<Disclosure>,
    body: Option<String>,
    link: Option<String>,
    cell: (usize, usize),
}

struct PendingClick {
    key: String,
    spot: MouseOutcome,
    deadline: Instant,
}

struct Clicks {
    when: Instant,
    cell: (usize, usize),
    text: String,
    count: u8,
    panel: bool,
}

#[derive(PartialEq, Eq)]
struct PanelThought {
    columns: std::ops::Range<usize>,
    key: String,
    body: bool,
    text: String,
}

impl PanelThought {
    fn copy_columns(&self) -> std::ops::Range<usize> {
        let plain = strip_escapes(&self.text);
        let content = columns_of(&plain, self.columns.start, self.columns.end);
        let margin = usize::from(content.starts_with(' '));
        let text = content.strip_prefix(' ').unwrap_or(&content);
        let inset = MARGIN_MARKS
            .iter()
            .copied()
            .chain(self.body.then_some(THINKING_BAR))
            .find_map(|mark| {
                text.strip_prefix(mark)
                    .map(|rest| margin + display_width(mark) + usize::from(rest.starts_with(' ')))
            })
            .unwrap_or(margin);
        self.columns.start + inset..self.columns.end
    }
}

#[derive(Clone, PartialEq, Eq)]
enum FocusStop {
    Message,
    Card(String),
    Tool(usize),
}

#[derive(Debug, Clone, Copy)]
struct Selection {
    anchor: (usize, usize),
    head: (usize, usize),
    dragged: bool,
    panel: bool,
}

impl Selection {
    fn ordered(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    fn columns(&self, row: usize, inset: usize) -> Option<(usize, usize)> {
        let ((r0, c0), (r1, c1)) = self.ordered();
        if row < r0 || row > r1 {
            return None;
        }
        let start = if row == r0 { c0 } else { 0 };
        let end = if row == r1 { c1 + 1 } else { usize::MAX };
        Some((start.max(inset), end))
    }
}

pub struct FullScreen {
    size: (u16, u16),
    layout_cols: usize,
    base: usize,
    rewrites: u64,
    heights: Vec<usize>,
    measured: Vec<bool>,
    starts: Vec<usize>,
    cache: HashMap<usize, BlockRows>,
    tail: Vec<String>,
    activity_chips: Vec<(usize, std::ops::Range<usize>, ActivityChip)>,
    thought_rows: HashMap<usize, PanelThought>,
    model_label: Option<(usize, std::ops::Range<usize>)>,
    composer: Option<(Rect, usize)>,
    press: Option<Press>,
    pointer: Option<(usize, usize)>,
    hovered: Option<Disclosure>,
    clicked: Option<Disclosure>,
    clicks: Option<Clicks>,
    pending: Option<PendingClick>,
    pinned: Option<Anchor>,
    floor: usize,
    view_rows: usize,
    overlay_area: Option<Rect>,
    overlay_press: Option<(usize, String)>,
    selection: Option<Selection>,
    thumb_drag: Option<(usize, usize)>,
    focus: Option<usize>,
    focus_card: Option<String>,
    focus_tool: Option<(usize, String)>,
    painted_view: Option<(usize, usize, String, String)>,
    scroll_region: Option<(usize, usize)>,
    painted: Vec<Option<PaintedRow>>,
    cursor_visible: Option<bool>,
    cursor_at: Option<(u16, u16)>,
    synchronized: bool,
}

impl FullScreen {
    pub fn new(size: (u16, u16), synchronized: bool) -> Self {
        Self {
            size,
            layout_cols: size.0 as usize,
            base: 0,
            rewrites: 0,
            heights: Vec::new(),
            measured: Vec::new(),
            starts: vec![0],
            cache: HashMap::new(),
            tail: Vec::new(),
            activity_chips: Vec::new(),
            thought_rows: HashMap::new(),
            model_label: None,
            composer: None,
            press: None,
            pointer: None,
            hovered: None,
            clicked: None,
            clicks: None,
            pending: None,
            pinned: None,
            floor: 0,
            view_rows: 0,
            overlay_area: None,
            overlay_press: None,
            selection: None,
            thumb_drag: None,
            focus: None,
            focus_card: None,
            focus_tool: None,
            painted_view: None,
            scroll_region: None,
            painted: Vec::new(),
            cursor_visible: None,
            cursor_at: None,
            synchronized,
        }
    }

    pub fn resize(&mut self, size: (u16, u16)) -> bool {
        if size == self.size {
            return false;
        }
        self.cancel_click();
        self.size = size;
        self.press = None;
        self.selection = None;
        self.thumb_drag = None;
        self.clicks = None;
        self.activity_chips.clear();
        self.thought_rows.clear();
        self.model_label = None;
        self.composer = None;
        self.invalidate();
        true
    }

    pub fn layout_cols(&self) -> u16 {
        self.layout_cols as u16
    }

    pub fn relayout(&mut self, cols: u16) {
        self.cancel_click();
        let cols = (cols as usize).max(1);
        if let Some(anchor) = &mut self.pinned {
            anchor.offset = anchor.offset * self.layout_cols / cols;
        }
        self.floor = 0;
        self.layout_cols = cols;
        self.heights.clear();
        self.measured.clear();
        self.starts = vec![0];
        self.cache.clear();
        self.thought_rows.clear();
        self.selection = None;
        self.press = None;
        self.hovered = None;
        self.clicks = None;
        self.invalidate();
    }

    pub fn invalidate(&mut self) {
        self.painted_view = None;
        self.scroll_region = None;
        self.painted.clear();
        self.cursor_at = None;
        self.cursor_visible = None;
    }

    pub fn leave(&mut self) -> Vec<u8> {
        self.cancel_click();
        self.cursor_visible = Some(true);
        CURSOR_SHOW.to_vec()
    }

    pub fn scroll(&mut self, rows: isize) {
        self.cancel_click();
        let max_top = self.max_top();
        let next = (self.top() as isize + rows).clamp(0, max_top as isize) as usize;
        self.pin(next);
    }

    pub fn at_top(&self) -> bool {
        self.top() == 0
    }

    pub fn page(&mut self, down: bool) {
        let step = self.view_rows.saturating_sub(2).max(1) as isize;
        self.scroll(if down { step } else { -step });
    }

    pub fn scroll_to_top(&mut self) {
        self.cancel_click();
        self.pin(0);
    }

    pub fn follow(&mut self) {
        self.cancel_click();
        self.pinned = None;
        self.floor = 0;
    }

    pub fn hold(&mut self) {
        self.floor = 0;
        self.pinned = Some(self.anchor_at(self.top()));
    }

    fn hold_header(&mut self, block: Option<usize>, header_row: usize) {
        let anchor = self.anchor_at(self.top());
        let target_block = block.unwrap_or(self.base + self.heights.len());
        self.floor = 0;
        self.pinned = Some(
            if anchor.block == target_block && anchor.offset > header_row {
                Anchor {
                    block: target_block,
                    offset: header_row,
                }
            } else {
                anchor
            },
        );
    }

    fn pin(&mut self, top: usize) {
        self.floor = 0;
        self.pinned = (top < self.max_top()).then(|| self.anchor_at(top));
    }

    fn anchor_at(&self, top: usize) -> Anchor {
        let blocks = self.heights.len();
        if top >= self.starts[blocks] {
            return Anchor {
                block: self.base + blocks,
                offset: top - self.starts[blocks],
            };
        }
        let index = self.starts.partition_point(|&s| s <= top) - 1;
        Anchor {
            block: self.base + index,
            offset: top - self.starts[index],
        }
    }

    pub fn focused(&self) -> bool {
        self.focus.is_some()
    }

    pub fn focus_older(&mut self, doc: &dyn Document) {
        self.sync(doc);
        let from = match self.focus {
            Some(id) => {
                let index = id.saturating_sub(doc.dropped()).min(doc.len());
                let stops = if index < doc.len() {
                    self.stops(doc, index)
                } else {
                    Vec::new()
                };
                if let Some(at) = stops.iter().position(|stop| *stop == self.focus_stop())
                    && at > 0
                {
                    self.set_focus_stop(stops[at - 1].clone(), doc);
                    self.reveal_focus(doc);
                    return;
                }
                index
            }
            None => doc.len(),
        };
        for index in (0..from.min(doc.len())).rev() {
            if let Some(stop) = self.stops(doc, index).pop() {
                self.focus = Some(doc.dropped() + index);
                self.set_focus_stop(stop, doc);
                self.reveal_focus(doc);
                return;
            }
        }
    }

    pub fn focus_newer(&mut self, doc: &dyn Document) {
        self.sync(doc);
        let Some(id) = self.focus else { return };
        let index = id.saturating_sub(doc.dropped());
        if index < doc.len() {
            let stops = self.stops(doc, index);
            if let Some(at) = stops.iter().position(|stop| *stop == self.focus_stop())
                && at + 1 < stops.len()
            {
                self.set_focus_stop(stops[at + 1].clone(), doc);
                self.reveal_focus(doc);
                return;
            }
        }
        for index in index + 1..doc.len() {
            if let Some(stop) = self.stops(doc, index).into_iter().next() {
                self.focus = Some(doc.dropped() + index);
                self.set_focus_stop(stop, doc);
                self.reveal_focus(doc);
                return;
            }
        }
        self.clear_focus();
        self.follow();
    }

    pub fn selecting(&self) -> bool {
        self.selection.is_some_and(|s| s.dragged)
    }

    pub fn clear_selection(&mut self) {
        self.cancel_click();
        self.selection = None;
    }

    pub fn cancel_click(&mut self) {
        self.pending = None;
        self.overlay_press = None;
        if self.press.as_ref().is_some_and(|press| {
            press.body.is_some()
                || matches!(
                    press.spot,
                    MouseOutcome::Thought { .. } | MouseOutcome::Composer { .. }
                )
        }) {
            self.press = None;
        }
    }

    pub fn click_wait(&self, now: Instant) -> Option<Duration> {
        self.pending
            .as_ref()
            .map(|click| click.deadline.saturating_duration_since(now))
    }

    pub fn pending_click(&mut self, doc: &dyn Document, now: Instant) -> Option<MouseOutcome> {
        self.sync(doc);
        let deadline = self.pending.as_ref()?.deadline;
        if self.overlay_area.is_some() || self.selecting() || self.press.is_some() {
            self.cancel_click();
            return None;
        }
        if deadline > now {
            return None;
        }
        let click = self.pending.take()?;
        match click.spot {
            MouseOutcome::Click { block, row } => {
                if let Some((_, header)) = doc.collapsible_body(block, self.layout_for(block), row)
                {
                    self.hold_header(block, header);
                } else {
                    self.hold();
                }
            }
            _ => self.hold(),
        }
        Some(click.spot)
    }

    pub fn clear_focus(&mut self) {
        self.focus = None;
        self.focus_card = None;
        self.focus_tool = None;
    }

    fn stops(&mut self, doc: &dyn Document, index: usize) -> Vec<FocusStop> {
        let id = self.base + index;
        if !self.cache.contains_key(&id) && doc.is_tool_group(index) {
            self.measure(doc, index);
            self.restart();
        }
        let layout = self.layout_for(Some(id));
        if doc.message(index).is_some() {
            vec![FocusStop::Message]
        } else {
            let mut stops: Vec<_> = doc.cards(index).into_iter().map(FocusStop::Card).collect();
            let tools = doc.tool_rows(index, layout);
            if tools.is_empty() {
                return stops;
            }
            stops.extend(tools.into_iter().map(FocusStop::Tool));
            stops.sort_by_key(|stop| match stop {
                FocusStop::Card(card) => doc
                    .card_rows(index, layout, card)
                    .map_or(0, |(start, _)| start),
                FocusStop::Tool(row) => *row,
                FocusStop::Message => 0,
            });
            stops
        }
    }

    fn focus_stop(&self) -> FocusStop {
        match (&self.focus_card, &self.focus_tool) {
            (Some(card), _) => FocusStop::Card(card.clone()),
            (_, Some((row, _))) => FocusStop::Tool(*row),
            _ => FocusStop::Message,
        }
    }

    fn set_focus_stop(&mut self, stop: FocusStop, doc: &dyn Document) {
        self.focus_card = None;
        self.focus_tool = None;
        match stop {
            FocusStop::Message => {}
            FocusStop::Card(card) => self.focus_card = Some(card),
            FocusStop::Tool(row) => {
                self.focus_tool = doc
                    .disclosure(self.focus, self.layout_for(self.focus), row)
                    .map(|key| (row, key));
            }
        }
    }

    pub fn focused_tool(&self) -> Option<(Option<usize>, usize)> {
        self.focus_tool.as_ref().map(|(row, _)| (self.focus, *row))
    }

    pub fn pick_block(&mut self, id: usize, doc: &dyn Document) {
        self.sync(doc);
        let Some(index) = id.checked_sub(doc.dropped()).filter(|i| *i < doc.len()) else {
            return;
        };
        if doc.message(index).is_none() {
            return;
        }
        self.focus = Some(id);
        self.focus_card = None;
        self.focus_tool = None;
        self.reveal_focus(doc);
    }

    pub fn show_before_block(&mut self, id: usize, doc: &dyn Document) {
        self.sync(doc);
        if let Some(start) = id
            .checked_sub(self.base)
            .and_then(|index| self.starts.get(index))
        {
            self.pin(
                start
                    .saturating_sub(self.view_rows.saturating_sub(2))
                    .min(self.max_top()),
            );
        }
    }

    pub fn show_tall_block(&mut self, id: usize, doc: &dyn Document) {
        self.sync(doc);
        let Some(index) = id
            .checked_sub(self.base)
            .filter(|index| index + 1 < self.starts.len())
        else {
            return;
        };
        let start = self.starts[index];
        if self.starts[index + 1].saturating_sub(start) > self.view_rows {
            self.pin(start.min(self.max_top()));
        }
    }

    pub fn focused_text(&self, doc: &dyn Document) -> Option<String> {
        if self.focus_card.is_some() || self.focus_tool.is_some() {
            return None;
        }
        let index = self.focus?.checked_sub(doc.dropped())?;
        (index < doc.len())
            .then(|| doc.message(index))
            .flatten()
            .map(str::to_owned)
    }

    pub fn focused_cut(&self, doc: &dyn Document) -> Option<u64> {
        if self.focus_card.is_some() || self.focus_tool.is_some() {
            return None;
        }
        let index = self.focus?.checked_sub(doc.dropped())?;
        (index < doc.len()).then(|| doc.cut(index)).flatten()
    }

    pub fn focused_branch(&self, doc: &dyn Document) -> Option<String> {
        if self.focus_card.is_some() || self.focus_tool.is_some() {
            return None;
        }
        let index = self.focus?.checked_sub(doc.dropped())?;
        (index < doc.len())
            .then(|| doc.branch(index))
            .flatten()
            .map(str::to_owned)
    }

    pub fn focused_card(&self) -> Option<&str> {
        self.focus_card.as_deref()
    }

    pub fn card_at(&self, doc: &dyn Document, block: usize, row: usize) -> Option<String> {
        let index = block
            .checked_sub(doc.dropped())
            .filter(|index| *index < doc.len())?;
        doc.card_at(index, self.layout_for(Some(block)), row)
    }

    fn reveal_focus(&mut self, doc: &dyn Document) {
        let Some(index) = self.focus.and_then(|id| id.checked_sub(self.base)) else {
            return;
        };
        let rows = match self.focus_tool.as_ref() {
            Some((row, _)) => self
                .starts
                .get(index)
                .map(|start| (start + row, start + row + 1)),
            None => match self.focus_card {
                Some(_) => self.card_focus_rows(doc),
                None => self
                    .starts
                    .get(index)
                    .zip(self.starts.get(index + 1))
                    .map(|(s, e)| (*s, *e)),
            },
        };
        let Some((start, end)) = rows else {
            return;
        };
        let top = self.top();
        if start < top || end >= top + self.view_rows {
            self.pin(start.min(self.max_top()));
        }
    }

    fn layout_for(&self, block: Option<usize>) -> Layout<'_> {
        Layout {
            cols: self.layout_cols,
            tools: block.and_then(|id| self.cache.get(&id)?.tools.as_ref()),
        }
    }

    fn disclosure_at(&self, index: usize, doc: &dyn Document) -> Option<Disclosure> {
        let MouseOutcome::Click { block, row } = self.spot(index) else {
            return None;
        };
        doc.disclosure(block, self.layout_for(block), row)
            .map(|key| Disclosure { block, key })
    }

    fn pointer_index(&self) -> Option<usize> {
        let (column, row) = self.pointer?;
        (row < self.view_rows && column < content_width(self.size.0 as usize))
            .then(|| self.at(row))
            .flatten()
    }

    fn pointer_row(&self, doc: &dyn Document) -> Option<(usize, &str, MouseOutcome)> {
        let (column, row) = self.pointer?;
        if let Some(thought) = self.thought_rows.get(&row)
            && thought.columns.contains(&column)
            && doc.panel_thought(&thought.key, thought.body)
        {
            return Some((
                row,
                &thought.text,
                MouseOutcome::Thought {
                    key: thought.key.clone(),
                    body: thought.body,
                },
            ));
        }
        let index = self.pointer_index()?;
        Some((index, self.row(index)?, self.spot(index)))
    }

    fn grab_thumb(&mut self, column: usize, row: usize) -> bool {
        let content = self.content_rows();
        let Some(thumb) = Thumb::new(self.view_rows, content) else {
            return false;
        };
        if self.size.0 <= 1 || column + 1 != self.size.0 as usize || row >= self.view_rows {
            return false;
        }
        let start = thumb.start(self.top(), self.view_rows, content);
        if !(row * 8 < start + thumb.size && start < row * 8 + 8) {
            let centre = (row * 8 + 4).saturating_sub(thumb.size / 2);
            self.pin(thumb.top_at(centre, self.view_rows, content));
        }
        self.thumb_drag = Some((row, self.top()));
        true
    }

    fn drag_thumb(&mut self, row: usize, (from, top): (usize, usize)) {
        let content = self.content_rows();
        let Some(thumb) = Thumb::new(self.view_rows, content) else {
            return;
        };
        let max_top = content - self.view_rows;
        let next = if row >= self.view_rows {
            max_top
        } else if row == from || thumb.room == 0 {
            top
        } else if row == 0 {
            0
        } else if row + 1 == self.view_rows {
            max_top
        } else {
            let rows = (row as isize - from as isize) * 8 * max_top as isize;
            let room = thumb.room as isize;
            let delta = (rows + rows.signum() * room / 2) / room;
            (top as isize + delta).clamp(0, max_top as isize) as usize
        };
        self.pin(next);
    }

    fn copy_buttons<'a>(&self, index: usize, doc: &'a dyn Document) -> Option<CopyButtons<'a>> {
        if self
            .focus_rows()
            .is_some_and(|(start, end)| (start..=end).contains(&index))
        {
            return None;
        }
        let block = self.starts.binary_search(&index).ok()?;
        if block >= doc.len() {
            return None;
        }
        let (text, media) = doc
            .copy_message(block)
            .filter(|(text, _)| !text.is_empty())?;
        let label = crate::ui::i18n::t("[Copy]");
        let left = self.layout_cols.checked_sub(display_width(label) + 2)?;
        let mut buttons = [(left, label), (0, "")];
        if media {
            let rich = crate::ui::i18n::t("[Copy with attachments]");
            if let Some(at) = left.checked_sub(display_width(rich) + 1) {
                buttons[1] = (at, rich);
            }
        }
        Some((block, text, buttons))
    }

    fn button_action(&self, column: usize, row: usize, doc: &dyn Document) -> Option<MouseOutcome> {
        if row < self.view_rows
            && let Some(index) = self.at(row)
            && let Some((block, text, buttons)) = self.copy_buttons(index, doc)
            && let Some(button) = buttons
                .iter()
                .position(|&(left, label)| (left..left + display_width(label)).contains(&column))
        {
            return Some(MouseOutcome::CopyMessage {
                block,
                text: text.to_owned(),
                media: button == 1,
            });
        }
        if self
            .model_label
            .as_ref()
            .is_some_and(|(y, columns)| *y == row && columns.contains(&column))
        {
            return Some(MouseOutcome::Models);
        }
        if let Some((_, _, chip)) = self
            .activity_chips
            .iter()
            .find(|(y, cells, _)| *y == row && cells.contains(&column))
        {
            return Some(MouseOutcome::Activity(*chip));
        }
        let (area, skipped_rows) = self.composer?;
        let dock_row = row.checked_sub(self.view_rows)? + skipped_rows;
        let cell = Position::new(column as u16, u16::try_from(dock_row).ok()?);
        area.contains(cell)
            .then_some(MouseOutcome::Composer { cell, area })
    }

    fn hover(&mut self, doc: &dyn Document) -> bool {
        let next = if self.overlay_area.is_some() || self.selecting() {
            None
        } else {
            self.pointer_index().and_then(|index| {
                let (column, _) = self.pointer?;
                if link_at(self.row(index)?, column).is_some() {
                    return None;
                }
                self.disclosure_at(index, doc)
            })
        };
        let changed = self.hovered != next;
        self.hovered = next;
        changed
    }

    pub fn transcript_wheel(&self, event: MouseEvent) -> bool {
        event.is_wheel()
            && self.overlay_area.is_none()
            && usize::from(event.row) < self.view_rows
            && usize::from(event.column) < content_width(self.size.0.into())
    }

    pub fn mouse(&mut self, event: MouseEvent, doc: &dyn Document) -> MouseOutcome {
        self.mouse_at(event, doc, Instant::now())
    }

    fn mouse_at(&mut self, event: MouseEvent, doc: &dyn Document, now: Instant) -> MouseOutcome {
        let row = event.row as usize;
        let column = event.column as usize;
        if event.kind == MouseKind::Move && self.pointer == Some((column, row)) {
            self.thumb_drag = None;
            return MouseOutcome::Ignored;
        }
        self.sync(doc);
        if matches!(
            event.kind,
            MouseKind::Press | MouseKind::Drag | MouseKind::WheelUp | MouseKind::WheelDown
        ) {
            self.cancel_click();
        }
        self.pointer = Some((column, row));
        if let Some(start) = self.thumb_drag {
            match event.kind {
                MouseKind::Drag => {
                    self.drag_thumb(row, start);
                    return MouseOutcome::Redraw;
                }
                MouseKind::Release => {
                    self.thumb_drag = None;
                    return if self.hover(doc) {
                        MouseOutcome::Redraw
                    } else {
                        MouseOutcome::Ignored
                    };
                }
                _ => self.thumb_drag = None,
            }
        }
        let hovered = self.hover(doc);
        if self.overlay_area.is_some() {
            match event.kind {
                MouseKind::Press => {
                    self.overlay_press = self.overlay_item(column, row, doc);
                    return MouseOutcome::Ignored;
                }
                MouseKind::Release => {
                    let pressed = self.overlay_press.take();
                    return match pressed {
                        Some((at, id))
                            if self.overlay_item(column, row, doc) == Some((at, id.clone())) =>
                        {
                            MouseOutcome::OverlayPick { row: at, id }
                        }
                        _ => MouseOutcome::Ignored,
                    };
                }
                MouseKind::WheelUp => {
                    self.press = None;
                    return MouseOutcome::Overlay(-1);
                }
                MouseKind::WheelDown => {
                    self.press = None;
                    return MouseOutcome::Overlay(1);
                }
                MouseKind::Move => return MouseOutcome::Ignored,
                _ => {
                    self.press = None;
                    return MouseOutcome::Ignored;
                }
            }
        }
        match event.kind {
            MouseKind::Move => {
                if hovered {
                    MouseOutcome::Redraw
                } else {
                    MouseOutcome::Ignored
                }
            }
            MouseKind::WheelUp | MouseKind::WheelDown => {
                self.press = None;
                let top = self.top();
                let blocks = self.blocks_between(top.saturating_sub(1), top + self.view_rows + 1);
                if self.measured[blocks].contains(&false) {
                    self.load(doc);
                }
                let up = event.kind == MouseKind::WheelUp;
                if up && row < self.view_rows && self.at_top() {
                    return MouseOutcome::Earlier;
                }
                self.scroll(if up { -1 } else { 1 });
                MouseOutcome::Redraw
            }
            MouseKind::Press if self.grab_thumb(column, row) => {
                self.press = None;
                self.selection = None;
                self.clicks = None;
                MouseOutcome::Redraw
            }
            MouseKind::Press => {
                let shown = self.selection.take().is_some_and(|s| s.dragged)
                    || hovered
                    || self.press.as_ref().is_some_and(|p| p.target.is_some());
                self.press = None;
                if let Some(spot) = self.button_action(column, row, doc) {
                    self.clicks = None;
                    self.press = Some(Press {
                        spot,
                        text: String::new(),
                        target: None,
                        body: None,
                        link: None,
                        cell: (column, row),
                    });
                    return if shown {
                        MouseOutcome::Redraw
                    } else {
                        MouseOutcome::Ignored
                    };
                }
                let Some((index, text, spot)) = self
                    .pointer_row(doc)
                    .map(|(index, text, spot)| (index, text.to_owned(), spot))
                else {
                    self.clicks = None;
                    return if shown {
                        MouseOutcome::Redraw
                    } else {
                        MouseOutcome::Ignored
                    };
                };
                let panel = matches!(spot, MouseOutcome::Thought { .. });
                let count = match &self.clicks {
                    Some(clicks)
                        if now.duration_since(clicks.when) < MULTI_CLICK
                            && clicks.cell.0 == index
                            && clicks.cell.1.abs_diff(column) <= 1
                            && clicks.panel == panel
                            && clicks.text == text =>
                    {
                        clicks.count % 3 + 1
                    }
                    _ => 1,
                };
                let link = link_at(&text, column);
                let target = (link.is_none() && !panel)
                    .then(|| self.disclosure_at(index, doc))
                    .flatten();
                let pressing = target.is_some();
                let body = match &spot {
                    MouseOutcome::Click { block, row } if link.is_none() && target.is_none() => doc
                        .collapsible_body(*block, self.layout_for(*block), *row)
                        .map(|(key, _)| key),
                    MouseOutcome::Thought { key, body: true } if link.is_none() => {
                        Some(key.clone())
                    }
                    _ => None,
                };
                self.press = Some(Press {
                    spot,
                    text: text.clone(),
                    target,
                    body,
                    link,
                    cell: (column, row),
                });
                let width = content_width(self.layout_cols);
                let plain = strip_escapes(&text);
                let bounds = if panel {
                    self.thought_rows[&row].copy_columns()
                } else {
                    self.text_inset(index, &plain, doc)..width
                };
                let inset = bounds.start;
                let span = match count {
                    2 if column >= inset => word_at(&plain, column),
                    3 => Some((inset, bounds.end)),
                    _ => None,
                }
                .map(|(start, end)| (start.max(inset), end.min(bounds.end)));
                self.clicks = Some(Clicks {
                    when: now,
                    cell: (index, column),
                    text,
                    count,
                    panel,
                });
                self.selection = Some(match span {
                    Some((start, end)) => Selection {
                        anchor: (index, start),
                        head: (index, end.saturating_sub(1).max(start)),
                        dragged: true,
                        panel,
                    },
                    None => Selection {
                        anchor: (index, column),
                        head: (index, column),
                        dragged: false,
                        panel,
                    },
                });
                if shown || span.is_some() || pressing {
                    MouseOutcome::Redraw
                } else {
                    MouseOutcome::Ignored
                }
            }
            MouseKind::Drag => {
                let Some(selection) = self.selection else {
                    self.press = None;
                    return MouseOutcome::Ignored;
                };
                if selection.panel {
                    if !selection.dragged && selection.anchor == (row, column) {
                        return MouseOutcome::Ignored;
                    }
                    self.press = None;
                    self.clicks = None;
                    let Some((&index, _)) = self
                        .thought_rows
                        .iter()
                        .filter(|(_, thought)| doc.panel_thought(&thought.key, thought.body))
                        .min_by_key(|(index, _)| index.abs_diff(row))
                    else {
                        return MouseOutcome::Ignored;
                    };
                    self.selection = Some(Selection {
                        head: (index, column),
                        dragged: true,
                        ..selection
                    });
                    return MouseOutcome::Redraw;
                }
                let row = row.min(self.view_rows.saturating_sub(1));
                if !selection.dragged
                    && (self.at(row), column) == (Some(selection.anchor.0), selection.anchor.1)
                {
                    return MouseOutcome::Ignored;
                }
                self.press = None;
                self.hovered = None;
                self.clicks = None;
                if row == 0 {
                    self.scroll(-1);
                } else if row + 1 >= self.view_rows {
                    self.scroll(1);
                }
                let Some(index) = self.at(row) else {
                    return MouseOutcome::Ignored;
                };
                self.selection = Some(Selection {
                    head: (index, column),
                    dragged: true,
                    ..selection
                });
                MouseOutcome::Redraw
            }
            MouseKind::Release => {
                let press = self.press.take();
                if let Some(press) = &press
                    && press.cell == (column, row)
                    && let Some(action) = self.button_action(column, row, doc)
                    && action == press.spot
                {
                    return action;
                }
                let changed = hovered || press.as_ref().is_some_and(|p| p.target.is_some());
                let Some(selection) = self.selection else {
                    return if changed {
                        MouseOutcome::Redraw
                    } else {
                        MouseOutcome::Ignored
                    };
                };
                if selection.dragged {
                    let text = self.selected_text(&selection, doc);
                    if !text.is_empty() {
                        return MouseOutcome::Copy(text);
                    }
                    self.selection = None;
                    return MouseOutcome::Redraw;
                }
                self.selection = None;
                if let Some(press) = press
                    && let Some((_, text, spot)) = self.pointer_row(doc)
                    && press.spot == spot
                    && (press.target.is_some() || press.text == text)
                    && press.cell.1 == row
                    && press.link == link_at(text, column)
                    && press.target == self.hovered
                    && (press.target.is_some() || press.link.is_some() || press.cell.0 == column)
                {
                    if let Some(url) = press.link {
                        return MouseOutcome::Open(url);
                    }
                    if let Some(key) = press.body {
                        if let Some(Clicks { when, count: 1, .. }) = self.clicks.as_ref() {
                            self.pending = Some(PendingClick {
                                key,
                                spot: press.spot,
                                deadline: *when + MULTI_CLICK,
                            });
                        }
                        return MouseOutcome::Ignored;
                    }
                    self.clicked = press.target;
                    return press.spot;
                }
                self.clicks = None;
                if changed {
                    MouseOutcome::Redraw
                } else {
                    MouseOutcome::Ignored
                }
            }
        }
    }

    fn overlay_item(
        &self,
        column: usize,
        row: usize,
        doc: &dyn Document,
    ) -> Option<(usize, String)> {
        let area = self.overlay_area?;
        if column <= usize::from(area.x) || column + 1 >= usize::from(area.right()) {
            return None;
        }
        let row = row.checked_sub(usize::from(area.y))?;
        (row < usize::from(area.height))
            .then(|| {
                doc.overlay_item(row)
                    .filter(|(cells, _)| cells.contains(&(column - usize::from(area.x))))
                    .map(|(_, id)| (row, id))
            })
            .flatten()
    }

    pub fn render(
        &mut self,
        frame: &Frame,
        size: (u16, u16),
        palette: &Palette,
        doc: &dyn Document,
    ) -> Vec<u8> {
        self.resize(size);
        let (cols, rows) = (size.0 as usize, size.1.max(1) as usize);
        let width = content_width(cols);
        self.sync(doc);
        let split = frame.dock.min(frame.live.len());
        self.tail = frame.live[..split]
            .iter()
            .flat_map(|row| wrap_row(row, width))
            .collect();
        let dock = &frame.live[split..];
        let dock_rows = dock
            .len()
            .min(super::live_row_budget(rows, MIN_VIEW_ROWS))
            .max(1);
        let dock_skip = dock.len().saturating_sub(dock_rows);
        self.view_rows = rows - dock_rows.min(rows);
        self.composer = frame.composer.map(|area| (area, dock_skip));
        let model_label = frame.model_label.as_ref().and_then(|(row, columns)| {
            row.checked_sub(split + dock_skip)
                .filter(|row| *row < dock_rows)
                .map(|row| (self.view_rows + row, columns.clone()))
        });
        if self.model_label != model_label
            && self
                .press
                .as_ref()
                .is_some_and(|press| press.spot == MouseOutcome::Models)
        {
            self.press = None;
        }
        self.model_label = model_label;
        let overlay = frame.overlay.as_ref().map(|panel| {
            let (x, y) = overlay_origin(panel, cols, rows, self.view_rows);
            (panel, x, y)
        });
        let overlay_area = overlay.map(|(panel, x, y)| {
            Rect::new(
                x as u16,
                y as u16,
                panel.rows.first().map_or(0, |row| clip(row, usize::MAX).1) as u16,
                panel.rows.len() as u16,
            )
        });
        if self.overlay_area != overlay_area
            || self.overlay_press.as_ref().is_some_and(|(row, id)| {
                doc.overlay_item(*row).as_ref().map(|(_, id)| id) != Some(id)
            })
        {
            self.overlay_press = None;
        }
        self.overlay_area = overlay_area;
        self.activity_chips = frame
            .activity_chips
            .iter()
            .filter_map(|(row, cells, chip)| {
                row.checked_sub(split + dock_skip)
                    .filter(|row| *row < dock_rows && cells.end <= width)
                    .map(|row| (self.view_rows + row, cells.clone(), *chip))
            })
            .collect();
        let thought_rows: HashMap<usize, PanelThought> = frame
            .thought_rows
            .iter()
            .filter_map(|(row, columns, key, body)| {
                let offset = row
                    .checked_sub(split + dock_skip)
                    .filter(|row| *row < dock_rows)?;
                let columns = columns.start..columns.end.min(cols);
                (columns.start < columns.end).then(|| {
                    (
                        self.view_rows + offset,
                        PanelThought {
                            columns,
                            key: key.clone(),
                            body: *body,
                            text: frame.live[*row].clone(),
                        },
                    )
                })
            })
            .collect();
        let changed = |row| self.thought_rows.get(&row) != thought_rows.get(&row);
        if self.selection.is_some_and(|selection| {
            selection.panel
                && (selection.anchor.0.min(selection.head.0)
                    ..=selection.anchor.0.max(selection.head.0))
                    .any(changed)
        }) {
            self.selection = None;
        }
        if self
            .clicks
            .as_ref()
            .is_some_and(|clicks| clicks.panel && changed(clicks.cell.0))
        {
            self.clicks = None;
        }
        self.thought_rows = thought_rows;
        if self.pending.as_ref().is_some_and(|click| {
            matches!(click.spot, MouseOutcome::Thought { .. })
                && !self
                    .thought_rows
                    .values()
                    .any(|thought| thought.body && thought.key == click.key)
        }) {
            self.cancel_click();
        }
        let blocks = self.load(doc);
        self.cache.retain(|id, _| {
            blocks.contains(&id.wrapping_sub(self.base)) || Some(*id) == self.focus
        });
        let top = self.top();
        if self.pinned.is_none() {
            self.floor = top + self.view_rows.min(self.content_rows());
        }

        let dim = frame.overlay.is_some();
        if dim {
            self.pending = None;
            self.press = None;
            self.thumb_drag = None;
            self.clicks = None;
            self.clicked = None;
        }
        self.hover(doc);
        if self.press.as_ref().is_some_and(|press| {
            if press.spot == MouseOutcome::Models {
                return false;
            }
            let (column, row) = press.cell;
            if matches!(
                press.spot,
                MouseOutcome::Activity(_)
                    | MouseOutcome::Composer { .. }
                    | MouseOutcome::CopyMessage { .. }
            ) {
                return self.button_action(column, row, doc).as_ref() != Some(&press.spot);
            }
            if let MouseOutcome::Thought { key, body } = &press.spot {
                return self.thought_rows.get(&row).is_none_or(|thought| {
                    thought.key != *key
                        || thought.body != *body
                        || thought.text != press.text
                        || !thought.columns.contains(&press.cell.0)
                });
            }
            row >= self.view_rows
                || self.at(row).is_none_or(|index| {
                    self.spot(index) != press.spot
                        || (press.target.is_none() && self.row(index) != Some(press.text.as_str()))
                        || (press.link.is_none() && self.disclosure_at(index, doc) != press.target)
                })
        }) {
            self.press = None;
        }
        if self.clicked.as_ref().is_some_and(|clicked| {
            !(0..self.view_rows)
                .filter_map(|y| self.at(y))
                .any(|index| self.disclosure_at(index, doc).as_ref() == Some(clicked))
        }) {
            self.clicked = None;
        }
        if let Some((_, key)) = &self.focus_tool {
            let next = self
                .focus
                .and_then(|id| id.checked_sub(self.base))
                .filter(|index| *index < doc.len())
                .and_then(|index| {
                    doc.tool_rows(index, self.layout_for(self.focus))
                        .into_iter()
                        .find(|row| {
                            doc.disclosure(self.focus, self.layout_for(self.focus), *row)
                                .as_ref()
                                == Some(key)
                        })
                });
            match next {
                Some(row) => self.focus_tool.as_mut().unwrap().0 = row,
                None => self.clear_focus(),
            }
        }
        let view = (split == 0
            && frame.home.is_empty()
            && !dim
            && self.focus.is_none()
            && self.selection.is_none()
            && self.hovered.is_none()
            && self.clicked.is_none())
        .then(|| {
            (
                top,
                self.view_rows,
                palette.scroll_thumb.clone(),
                palette.scroll_track.clone(),
            )
        });
        let first = if view.is_some() && view == self.painted_view {
            self.view_rows
        } else {
            0
        };
        self.painted_view = view;
        let bar = if cols > 1 && first < self.view_rows {
            scrollbar(
                self.view_rows,
                self.content_rows(),
                top.min(self.max_top()),
                palette,
            )
        } else {
            None
        };
        let focus = self.focus_rows();
        let card = self.card_focus_rows(doc);
        let blank_rows = self.view_rows.saturating_sub(self.content_rows());
        let compact_home;
        let home = if frame.home.len() > blank_rows && blank_rows > 0 {
            compact_home = [fg("DIM", &palette.accent)];
            &compact_home[..]
        } else {
            &frame.home[..]
        };
        let home_top = (blank_rows.saturating_sub(home.len())) / 2;
        let home_left = width.saturating_sub(home.first().map_or(0, |row| clip(row, width).1)) / 2;
        let mut screen: Vec<String> = Vec::with_capacity(rows - first);
        for y in first..self.view_rows {
            let body = match self.at(y) {
                None => y
                    .checked_sub(home_top)
                    .and_then(|row| home.get(row))
                    .map_or_else(String::new, |row| format!("{}{row}", " ".repeat(home_left))),
                Some(index) => {
                    let row = self.row(index).unwrap_or("");
                    match focus {
                        Some((start, end)) if (start..=end).contains(&index) => {
                            focus_row(row, index - start, end - start, cols, palette)
                        }
                        _ if card.is_some_and(|(start, end)| (start..end).contains(&index)) => {
                            card_focus_row(row, width, palette)
                        }
                        _ if let Some((_, _, [(left, label), (at, rich)])) =
                            self.copy_buttons(index, doc) =>
                        {
                            let mut line = " ".repeat(at);
                            line.push_str(rich);
                            line.push_str(&" ".repeat(left - at - display_width(rich)));
                            line.push_str(label);
                            fg(&line, &palette.muted)
                        }
                        _ => match self
                            .selection
                            .filter(|s| s.dragged && !s.panel)
                            .and_then(|s| {
                                s.columns(index, self.text_inset(index, &strip_escapes(row), doc))
                            }) {
                            Some(range) => highlight(row, range, width),
                            None => {
                                let row = clip(row, width).0;
                                let target = (self.hovered.is_some() || self.clicked.is_some())
                                    .then(|| self.disclosure_at(index, doc))
                                    .flatten();
                                let focused = self.focused_tool().is_some_and(|(block, row)| {
                                    self.spot(index) == MouseOutcome::Click { block, row }
                                });
                                let pressed = target.is_some()
                                    && self.press.as_ref().is_some_and(|p| {
                                        p.target == target && self.hovered == target
                                    });
                                if pressed
                                    || focused
                                    || target.is_some()
                                        && (self.hovered == target || self.clicked == target)
                                {
                                    let background = palette
                                        .surface
                                        .as_deref()
                                        .or(palette.tool_hover.as_deref());
                                    header_feedback(
                                        &row,
                                        Paint {
                                            fg: Some(&palette.text),
                                            bg: background,
                                            bold: pressed || focused,
                                            underline: background.is_none(),
                                            ..Paint::default()
                                        },
                                    )
                                } else {
                                    row
                                }
                            }
                        },
                    }
                }
            };
            let row = match &bar {
                Some(bar) => {
                    let pad = cols.saturating_sub(1 + clip(&body, width).1);
                    format!("{body}\x1b[0m{}{}", " ".repeat(pad), bar[y])
                }
                None => body,
            };
            screen.push(if dim { faint(&row) } else { row });
        }
        for row in dock.iter().skip(dock_skip) {
            let selected = self
                .selection
                .filter(|s| s.panel && s.dragged)
                .and_then(|selection| {
                    self.panel_selection_columns(&selection, first + screen.len())
                });
            screen.push(match selected {
                Some(range) => highlight(row, range, cols),
                None => clip(row, cols).0,
            });
        }
        screen.truncate(rows - first);
        let screen = screen
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let base = scrub(&row);
                if let Some((panel, x, y)) = overlay
                    && let Some(text) = (first + i)
                        .checked_sub(y)
                        .and_then(|offset| panel.rows.get(offset))
                {
                    let edge = bar.as_deref().and_then(|b| b.get(first + i));
                    composite(&base, text, x, cols, edge.map(String::as_str))
                } else {
                    PaintedRow::Plain(base.into_owned())
                }
            })
            .collect();

        let mut cursor = frame.cursor.and_then(|(row, column)| {
            let row = (row as usize).checked_sub(split + dock_skip)?;
            Some((column, (self.view_rows + row).min(rows - 1) as u16))
        });
        if let Some((panel, x, y)) = overlay
            && let Some((row, column)) = panel.cursor
        {
            cursor = Some(((x + column as usize) as u16, (y + row as usize) as u16));
        }
        let view = (cols > 1 && !dim && self.content_rows() > self.view_rows)
            .then_some((top, self.view_rows));
        let shift = match (self.scroll_region, view) {
            (Some((old, h)), Some((new, height))) if h == height && first == 0 => {
                new as isize - old as isize
            }
            _ => 0,
        };
        self.scroll_region = view;
        self.paint(
            first,
            screen,
            cursor,
            bar.as_deref().filter(|_| !dim),
            shift,
        )
    }

    fn paint(
        &mut self,
        first: usize,
        screen: Vec<PaintedRow>,
        cursor: Option<(u16, u16)>,
        bar: Option<&[String]>,
        shift: isize,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        if self.painted.len() != first + screen.len() {
            self.painted.truncate(first);
            self.painted.resize_with(first + screen.len(), || None);
        }
        let changed = screen
            .iter()
            .zip(&self.painted[first..])
            .any(|(row, old)| old.as_ref() != Some(row));
        let visible = cursor.is_some();
        if !changed && cursor == self.cursor_at && self.cursor_visible == Some(visible) {
            return out;
        }
        if self.synchronized {
            out.extend_from_slice(BEGIN_SYNC);
        } else if self.cursor_visible != Some(false) {
            out.extend_from_slice(CURSOR_HIDE);
            self.cursor_visible = Some(false);
        }
        let height = self.view_rows;
        let count = shift.unsigned_abs();
        if count > 0 && count < height {
            let matches = |new: usize, old: usize| {
                screen[new..height]
                    .iter()
                    .zip(&self.painted[old..height])
                    .filter(|(new, old)| old.as_ref() == Some(*new))
                    .count()
            };
            let (new, old) = if shift > 0 { (0, count) } else { (count, 0) };
            if matches(new, old) > matches(0, 0) {
                let _ = write!(out, "\x1b[0m\x1b[1;{height}r");
                if shift > 0 {
                    let _ = write!(out, "\x1b[{height};1H");
                    out.extend(std::iter::repeat_n(b'\n', count));
                    self.painted[..height].rotate_left(count);
                    self.painted[height - count..height].fill_with(|| None);
                } else {
                    out.extend_from_slice(b"\x1b[1;1H");
                    for _ in 0..count {
                        out.extend_from_slice(b"\x1bM");
                    }
                    self.painted[..height].rotate_right(count);
                    self.painted[..count].fill_with(|| None);
                }
                out.extend_from_slice(b"\x1b[r");
                self.cursor_at = None;
            }
        }
        for (i, row) in (first..).zip(screen) {
            let old = self.painted[i].as_ref();
            if old == Some(&row) {
                continue;
            }
            match (&row, old) {
                (PaintedRow::Plain(new), Some(PaintedRow::Plain(old)))
                    if let Some((col, text, blanks)) =
                        plain_row_patch(old, new).or_else(|| {
                            let bar = bar?;
                            let cell = bar.get(i)?;
                            if shift != 0
                                && self.size.0 > 1
                                && let Some(previous) = old.strip_prefix(new.strip_suffix(cell)?)
                                && bar.iter().any(|part| part == previous)
                            {
                                return Some((self.size.0 - 1, cell.as_str(), 0));
                            }
                            let (col, added) = padded_append(old, new, cell)?;
                            Some((col, added, 0))
                        }) =>
                {
                    push_move(&mut out, col, i as u16);
                    out.extend_from_slice(text.as_bytes());
                    out.extend(std::iter::repeat_n(b' ', blanks));
                }
                (PaintedRow::Plain(text), _) => {
                    push_move(&mut out, 0, i as u16);
                    out.extend_from_slice(ERASE_LINE);
                    out.extend_from_slice(text.as_bytes());
                    out.extend_from_slice(b"\x1b[0m");
                }
                (PaintedRow::Panel { margins, x, text }, old) => {
                    if let Some(PaintedRow::Panel {
                        margins: prev,
                        x: left,
                        text: old_text,
                    }) = old
                        && x == left
                        && margins == prev
                        && strip_escapes(text) == strip_escapes(old_text)
                    {
                        push_move(&mut out, *x, i as u16);
                        out.extend_from_slice(b"\x1b[?7l");
                    } else {
                        push_move(&mut out, 0, i as u16);
                        out.extend_from_slice(ERASE_LINE);
                        out.extend_from_slice(margins.as_bytes());
                        let _ = write!(out, "\x1b[{}G", usize::from(*x) + 1);
                    }
                    out.extend_from_slice(b"\x1b[0m");
                    out.extend_from_slice(text.as_bytes());
                    out.extend_from_slice(b"\x1b[?7h\x1b[0m");
                }
            }
            self.painted[i] = Some(row);
            self.cursor_at = None;
        }
        if let Some(at) = cursor
            && self.cursor_at != Some(at)
        {
            push_move(&mut out, at.0, at.1);
            self.cursor_at = Some(at);
        }
        if self.cursor_visible != Some(visible) {
            out.extend_from_slice(if visible { CURSOR_SHOW } else { CURSOR_HIDE });
            self.cursor_visible = Some(visible);
        }
        if self.synchronized {
            out.extend_from_slice(END_SYNC);
        }
        out
    }

    fn sync(&mut self, doc: &dyn Document) {
        let dropped = doc.dropped();
        let gone = dropped.saturating_sub(self.base).min(self.heights.len());
        let mut changed = false;
        if gone > 0 {
            self.heights.drain(..gone);
            self.measured.drain(..gone);
            self.selection = None;
            self.cache.retain(|id, _| *id >= dropped);
            changed = true;
        }
        if let Some(anchor) = &mut self.pinned
            && anchor.block < dropped
        {
            *anchor = Anchor {
                block: dropped,
                offset: 0,
            };
        }
        if self.focus.is_some_and(|id| id < dropped) {
            self.clear_focus();
        }
        self.base = dropped;
        if self.heights.len() > doc.len() {
            self.heights.truncate(doc.len());
            self.measured.truncate(doc.len());
            self.cache.retain(|id, _| *id < dropped + doc.len());
            changed = true;
        }
        let known = self.heights.len();
        let (rewrites, ids) = doc.rewritten(self.rewrites);
        let mut rewritten = Vec::new();
        if rewrites != self.rewrites {
            self.rewrites = rewrites;
            rewritten = ids.unwrap_or_else(|| (dropped..dropped + known).collect());
            rewritten.sort_unstable();
            rewritten.dedup();
        }
        self.heights.resize(doc.len(), 0);
        self.measured.resize(doc.len(), false);
        let updates = rewritten
            .into_iter()
            .filter_map(|id| id.checked_sub(dropped).filter(|i| *i < known));
        for index in updates.chain(known..doc.len()) {
            if doc.is_tool_group(index) {
                self.measure(doc, index);
            } else {
                self.cache.remove(&(dropped + index));
                self.heights[index] = doc.estimate(index, self.layout_cols);
                self.measured[index] = false;
            }
            changed = true;
        }
        if changed {
            self.restart();
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|click| match &click.spot {
                MouseOutcome::Click { block, row } => {
                    block.is_some_and(|block| block < dropped || block - dropped >= doc.len())
                        || doc
                            .collapsible_body(*block, self.layout_for(*block), *row)
                            .as_ref()
                            .map(|(key, _)| key)
                            != Some(&click.key)
                }
                MouseOutcome::Thought { .. } => !doc.panel_thought(&click.key, true),
                _ => true,
            })
            || self.press.as_ref().is_some_and(|press| {
                if let MouseOutcome::Thought { key, body } = &press.spot {
                    return !doc.panel_thought(key, *body);
                }
                let Some(key) = &press.body else {
                    return false;
                };
                let MouseOutcome::Click { block, row } = press.spot else {
                    return true;
                };
                doc.collapsible_body(block, self.layout_for(block), row)
                    .as_ref()
                    .map(|(key, _)| key)
                    != Some(key)
            })
        {
            self.cancel_click();
        }
    }

    fn restart(&mut self) {
        self.painted_view = None;
        self.starts.clear();
        self.starts.push(0);
        let mut total = 0;
        for height in &self.heights {
            total += height;
            self.starts.push(total);
        }
    }

    fn layout(&self, doc: &dyn Document, index: usize) -> BlockRows {
        let width = content_width(self.layout_cols);
        let BlockRows { rows, tools } = doc.layout(index, self.layout_cols);
        BlockRows {
            rows: rows.iter().flat_map(|row| wrap_row(row, width)).collect(),
            tools,
        }
    }

    fn measure(&mut self, doc: &dyn Document, index: usize) {
        let block = self.layout(doc, index);
        self.heights[index] = block.rows.len();
        self.measured[index] = true;
        self.cache.insert(self.base + index, block);
    }

    fn load(&mut self, doc: &dyn Document) -> std::ops::Range<usize> {
        let view = self.view_rows.max(1);
        let focused = self
            .focus
            .filter(|_| self.focus_tool.is_some() || self.focus_card.is_some())
            .and_then(|id| id.checked_sub(self.base))
            .filter(|i| *i < doc.len());
        loop {
            let top = self.top();
            let blocks = self.blocks_between(top.saturating_sub(view), top + 2 * view);
            let mut changed = false;
            for index in blocks.clone().chain(focused) {
                if !self.cache.contains_key(&(self.base + index)) {
                    changed |= !self.measured[index];
                    self.measure(doc, index);
                }
            }
            if !changed {
                break blocks;
            }
            self.restart();
        }
    }

    fn blocks_between(&self, from: usize, to: usize) -> std::ops::Range<usize> {
        let total = self.heights.len();
        let first = self
            .starts
            .partition_point(|&s| s <= from)
            .saturating_sub(1);
        let last = self.starts.partition_point(|&s| s < to).min(total);
        first.min(total)..last
    }

    fn content_rows(&self) -> usize {
        self.starts.last().copied().unwrap_or(0) + self.tail.len()
    }

    fn max_top(&self) -> usize {
        self.content_rows().saturating_sub(self.view_rows)
    }

    fn at(&self, y: usize) -> Option<usize> {
        let top = self.top();
        let pad = match top {
            0 => self.view_rows.saturating_sub(self.content_rows()),
            _ => 0,
        };
        Some(top + y.checked_sub(pad)?).filter(|&row| row < self.content_rows())
    }

    fn top(&self) -> usize {
        let max_top = self.max_top();
        let Some(anchor) = self.pinned else {
            let floor = self.floor.saturating_sub(self.view_rows);
            return max_top.max(floor.min(self.content_rows().saturating_sub(1)));
        };
        let start = anchor
            .block
            .checked_sub(self.base)
            .and_then(|index| self.starts.get(index))
            .copied()
            .unwrap_or(0);
        (start + anchor.offset).min(max_top)
    }

    fn row(&self, index: usize) -> Option<&str> {
        let blocks = self.starts.last().copied().unwrap_or(0);
        if index >= blocks {
            return self.tail.get(index - blocks).map(String::as_str);
        }
        let block = self.starts.partition_point(|&s| s <= index) - 1;
        self.cache
            .get(&(self.base + block))?
            .rows
            .get(index - self.starts[block])
            .map(String::as_str)
    }

    fn spot(&self, index: usize) -> MouseOutcome {
        let blocks = self.starts.last().copied().unwrap_or(0);
        if index >= blocks {
            return MouseOutcome::Click {
                block: None,
                row: index - blocks,
            };
        }
        let block = self.starts.partition_point(|&s| s <= index) - 1;
        MouseOutcome::Click {
            block: Some(self.base + block),
            row: index - self.starts[block],
        }
    }

    fn focus_rows(&self) -> Option<(usize, usize)> {
        if self.focus_card.is_some() || self.focus_tool.is_some() {
            return None;
        }
        let index = self.focus?.checked_sub(self.base)?;
        let start = *self.starts.get(index)?;
        let end = *self.starts.get(index + 1)?;
        Some((start, end.min(self.content_rows())))
    }

    fn card_focus_rows(&self, doc: &dyn Document) -> Option<(usize, usize)> {
        let card = self.focus_card.as_deref()?;
        let index = self.focus?.checked_sub(self.base)?;
        let start = *self.starts.get(index)?;
        let (first, last) = doc.card_rows(index, self.layout_for(self.focus), card)?;
        Some((start + first, start + last))
    }

    fn text_inset(&self, index: usize, plain: &str, doc: &dyn Document) -> usize {
        use unicode_segmentation::UnicodeSegmentation;
        let Some(content) = plain.strip_prefix(' ') else {
            return 0;
        };
        match content.graphemes(true).next() {
            Some(mark) if MARGIN_MARKS.contains(&mark) => 1 + display_width(mark),
            Some(THINKING_BAR)
                if let MouseOutcome::Click { block, row } = self.spot(index)
                    && doc.has_detail_rail(block, row) =>
            {
                1 + display_width(THINKING_BAR)
            }
            _ => 1,
        }
    }

    fn selected_text(&self, selection: &Selection, doc: &dyn Document) -> String {
        let ((r0, _), (r1, _)) = selection.ordered();
        let mut rendered: HashMap<usize, Vec<String>> = HashMap::new();
        let mut lines = Vec::new();
        for index in r0..=r1 {
            if selection.panel {
                if let Some(thought) = self.thought_rows.get(&index)
                    && doc.panel_thought(&thought.key, thought.body)
                    && let Some((start, end)) = self.panel_selection_columns(selection, index)
                {
                    lines.push(
                        columns_of(&strip_escapes(&thought.text), start, end)
                            .trim_end()
                            .to_owned(),
                    );
                }
                continue;
            }
            let row = match self.row(index) {
                Some(row) => row.to_owned(),
                None => {
                    let block = self.starts.partition_point(|&s| s <= index) - 1;
                    rendered
                        .entry(block)
                        .or_insert_with(|| self.layout(doc, block).rows)
                        .get(index - self.starts[block])
                        .cloned()
                        .unwrap_or_default()
                }
            };
            let plain = strip_escapes(&row);
            let (start, end) = selection
                .columns(index, self.text_inset(index, &plain, doc))
                .unwrap_or((0, 0));
            lines.push(columns_of(&plain, start, end).trim_end().to_owned());
        }
        lines.join("\n")
    }

    fn panel_selection_columns(&self, selection: &Selection, row: usize) -> Option<(usize, usize)> {
        let bounds = self.thought_rows.get(&row)?.copy_columns();
        let (start, end) = selection.columns(row, bounds.start)?;
        Some((start.min(bounds.end), end.min(bounds.end)))
    }
}

fn link_at(row: &str, column: usize) -> Option<String> {
    use unicode_segmentation::UnicodeSegmentation;
    let mut target: Option<&str> = None;
    let mut at = 0;
    let mut rest = row;
    while !rest.is_empty() {
        if let Some(body) = rest.strip_prefix("\x1b]8;") {
            let (end, skip) = match (body.find('\x07'), body.find("\x1b\\")) {
                (Some(b), Some(s)) if s < b => (s, 2),
                (Some(b), _) => (b, 1),
                (None, Some(s)) => (s, 2),
                (None, None) => break,
            };
            let url = body[..end].split_once(';').map_or("", |(_, url)| url);
            target = (!url.is_empty()).then_some(url);
            rest = &body[end + skip..];
            continue;
        }
        if rest.starts_with('\x1b') {
            rest = &rest[escape_len(rest)..];
            continue;
        }
        let next = rest.find('\x1b').unwrap_or(rest.len());
        for cluster in rest[..next].graphemes(true) {
            let width = display_width(cluster);
            if column < at + width.max(1) {
                if let Some(url) = target {
                    return Some(url.to_owned());
                }
                return bare_url(&strip_escapes(row), column);
            }
            at += width;
        }
        rest = &rest[next..];
    }
    None
}

fn bare_url(text: &str, column: usize) -> Option<String> {
    let mut at = 0;
    for word in text.split(' ') {
        let width = display_width(word);
        if column < at + width {
            let url = word.trim_end_matches(['.', ',', ';', ':', ')', ']', '>', '"', '\'']);
            let url = url.trim_start_matches(['(', '[', '<', '"', '\'']);
            let lower = url.to_ascii_lowercase();
            return (lower.starts_with("https://") || lower.starts_with("http://"))
                .then(|| url.to_owned());
        }
        at += width + 1;
    }
    None
}

fn content_width(cols: usize) -> usize {
    cols.saturating_sub(1).max(1)
}

fn wrap_row(row: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = row;
    loop {
        let (piece, _) = clip(rest, width);
        if piece.len() >= rest.len() {
            out.push(piece);
            return out;
        }
        if piece.is_empty() {
            let next = rest.chars().next().map_or(rest.len(), char::len_utf8);
            out.push(rest[..next].to_owned());
            rest = &rest[next..];
        } else {
            rest = &rest[piece.len()..];
            out.push(piece);
        }
        if rest.is_empty() {
            return out;
        }
    }
}

fn word_at(text: &str, column: usize) -> Option<(usize, usize)> {
    use unicode_segmentation::UnicodeSegmentation;
    let mut spans = Vec::new();
    let mut at = 0;
    for cluster in text.graphemes(true) {
        let cells = display_width(cluster);
        spans.push((at, at + cells, cluster));
        at += cells;
    }
    let is_word = |&(_, _, g): &(usize, usize, &str)| {
        !g.chars()
            .all(|c| c.is_whitespace() || WORD_SEPARATORS.contains(c))
    };
    let hit = spans
        .iter()
        .position(|&(start, end, _)| column >= start && column < end)?;
    let (start, end, cluster) = spans[hit];
    if !is_word(&spans[hit]) {
        return (!cluster.trim().is_empty()).then_some((start, end));
    }
    let first = spans[..hit]
        .iter()
        .rposition(|s| !is_word(s))
        .map_or(0, |i| i + 1);
    let last = spans[hit..]
        .iter()
        .position(|s| !is_word(s))
        .map_or(spans.len(), |i| hit + i);
    Some((spans[first].0, spans[last - 1].1))
}

fn columns_of(text: &str, start: usize, end: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let mut out = String::new();
    let mut column = 0;
    for cluster in text.graphemes(true) {
        let width = display_width(cluster);
        if column >= end {
            break;
        }
        if column + width > start {
            out.push_str(cluster);
        }
        column += width;
    }
    out
}

fn highlight(row: &str, (start, end): (usize, usize), width: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    const BAND: &str = "\x1b[0;7m";
    let (row, _) = clip(row, width);
    let mut out = String::with_capacity(row.len() + 16);
    let mut style = String::new();
    let mut column = 0;
    let mut inside = false;
    let mut rest = row.as_str();
    while !rest.is_empty() {
        let len = escape_len(rest);
        if len > 0 {
            let escape = &rest[..len];
            match escape
                .strip_prefix("\x1b[")
                .and_then(|e| e.strip_suffix('m'))
            {
                Some(params) => {
                    if matches!(params.split(';').next(), Some("" | "0")) {
                        style.clear();
                    }
                    style.push_str(escape);
                    if !inside {
                        out.push_str(escape);
                    }
                }
                None => out.push_str(escape),
            }
            rest = &rest[len..];
            continue;
        }
        let text = rest.find('\x1b').unwrap_or(rest.len());
        for cluster in rest[..text].graphemes(true) {
            let cells = display_width(cluster);
            let selected = column < end && column + cells.max(1) > start;
            if selected != inside {
                inside = selected;
                if selected {
                    out.push_str(BAND);
                } else {
                    out.push_str("\x1b[0m");
                    out.push_str(&style);
                }
            }
            out.push_str(cluster);
            column += cells;
        }
        rest = &rest[text..];
    }
    let pad_to = end.min(width);
    if pad_to > column.max(start) {
        if !inside {
            out.push_str(&" ".repeat(start.saturating_sub(column)));
            out.push_str(BAND);
        }
        out.push_str(&" ".repeat(pad_to - column.max(start)));
        inside = true;
    }
    if inside {
        out.push_str("\x1b[0m");
    }
    out
}

fn focus_row(row: &str, offset: usize, last: usize, cols: usize, p: &Palette) -> String {
    let outer = cols.saturating_sub(3).max(4);
    let inner = outer - 2;
    let edge = |s: &str| fg(s, &p.accent);
    if offset == 0 {
        return format!(" {}", edge(&format!("┏{}┓", "━".repeat(inner))));
    }
    if offset == last {
        let hint = PICK_HINTS
            .iter()
            .map(|hint| crate::ui::i18n::t(hint))
            .find(|hint| inner > display_width(hint) + 1)
            .unwrap_or("");
        let fill = inner.saturating_sub(1 + display_width(hint));
        return format!(
            " {}{}{}",
            edge("┗━"),
            fg(hint, &p.text),
            edge(&format!("{}┛", "━".repeat(fill)))
        );
    }
    let text = columns_of(&strip_escapes(row), 2, 1 + outer - 1);
    let pad = inner.saturating_sub(display_width(&text));
    format!(
        " {}{}{}{}",
        edge("┃"),
        fg(&text, &p.text),
        " ".repeat(pad),
        edge("┃")
    )
}

fn card_focus_row(row: &str, width: usize, p: &Palette) -> String {
    let rest = row.trim_prefix(' ');
    format!(
        "{}{}",
        fg("▌", &p.accent),
        clip(rest, width.saturating_sub(1)).0
    )
}

fn header_feedback(row: &str, style: Paint<'_>) -> String {
    let mut text = String::with_capacity(row.len());
    let mut rest = row;
    while !rest.is_empty() {
        let len = escape_len(rest);
        if len > 0 {
            let escape = &rest[..len];
            if !(escape.starts_with("\x1b[") && escape.ends_with('m')) {
                text.push_str(escape);
            }
            rest = &rest[len..];
        } else {
            let end = rest.find('\x1b').unwrap_or(rest.len()).max(1);
            text.push_str(&rest[..end]);
            rest = &rest[end..];
        }
    }
    paint(&text, style)
}

fn faint(row: &str) -> String {
    let mut out = String::from("\x1b[2m");
    let mut rest = row;
    while let Some(start) = rest.find("\x1b[") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find(|c: char| ('\u{40}'..='\u{7e}').contains(&c)) else {
            rest = &rest[start..];
            break;
        };
        let params = &after[..end];
        match &after[end..end + 1] {
            "m" if params.is_empty() => out.push_str("\x1b[0;2m"),
            "m" => out.push_str(&format!("\x1b[{params};2m")),
            _ => out.push_str(&rest[start..start + 2 + end + 1]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn overlay_origin(
    overlay: &crate::ui::render::Overlay,
    cols: usize,
    rows: usize,
    view: usize,
) -> (usize, usize) {
    let width = overlay.rows.first().map_or(0, |r| clip(r, usize::MAX).1);
    let height = overlay.rows.len();
    let x = cols.saturating_sub(width) / 2;
    let y = if height <= view {
        (view - height) / 2
    } else {
        rows.saturating_sub(height) / 2
    };
    (x, y)
}

#[derive(PartialEq, Eq)]
enum PaintedRow {
    Plain(String),
    Panel {
        margins: String,
        x: u16,
        text: String,
    },
}

fn composite(base: &str, row: &str, x: usize, cols: usize, bar: Option<&str>) -> PaintedRow {
    let plain = strip_escapes(base);
    let width = clip(row, usize::MAX).1;
    let right = x + width;
    let right_margin = match bar {
        Some(bar) if right < cols => format!("{}{}", cells(&plain, right, cols - 1), faint(bar)),
        _ => cells(&plain, right, cols),
    };
    let margins = format!(
        "\x1b[?7l\x1b[2m{}\x1b[{}G{}",
        cells(&plain, 0, x),
        right + 1,
        right_margin,
    );
    PaintedRow::Panel {
        margins,
        x: x as u16,
        text: scrub(row).into_owned(),
    }
}

fn cells(text: &str, start: usize, end: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    if start >= end {
        return String::new();
    }
    let mut out = String::new();
    let mut column = 0;
    for cluster in text.graphemes(true) {
        let width = display_width(cluster);
        if column >= end {
            break;
        }
        if column >= start && column + width <= end {
            out.push_str(cluster);
        } else if column + width > start {
            out.push_str(&" ".repeat((column + width).min(end) - column.max(start)));
        }
        column += width;
    }
    if column < end {
        out.push_str(&" ".repeat(end - column.max(start)));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Thumb {
    size: usize,
    room: usize,
}

impl Thumb {
    fn new(view: usize, content: usize) -> Option<Self> {
        if content <= view || view == 0 {
            return None;
        }
        let total = view * 8;
        let size = (total * view / content).max(8);
        Some(Self {
            size,
            room: total - size,
        })
    }

    fn start(self, top: usize, view: usize, content: usize) -> usize {
        self.room * top / (content - view)
    }

    fn top_at(self, start: usize, view: usize, content: usize) -> usize {
        match self.room {
            0 => 0,
            room => (start.min(room) * (content - view) + room / 2) / room,
        }
    }
}

fn scrollbar(view: usize, content: usize, top: usize, palette: &Palette) -> Option<Vec<String>> {
    let bar = Thumb::new(view, content)?;
    let start = bar.start(top, view, content);
    let end = start + bar.size;
    let track = fg(SCROLLBAR_TRACK, &palette.scroll_track);
    let thumb = fg(SCROLLBAR_THUMB, &palette.scroll_thumb);
    Some(
        (0..view)
            .map(|y| {
                let (lo, hi) = (y * 8, y * 8 + 8);
                if lo < end && start < hi {
                    thumb.clone()
                } else {
                    track.clone()
                }
            })
            .collect(),
    )
}

fn padded_append<'a>(old: &str, new: &'a str, bar: &str) -> Option<(u16, &'a str)> {
    let (prefix, old_pad) = old.strip_suffix(bar)?.split_once("\x1b[0m")?;
    let (added, new_pad) = new
        .strip_prefix(prefix)?
        .strip_suffix(bar)?
        .split_once("\x1b[0m")?;
    if added.is_empty()
        || !old_pad.bytes().all(|b| b == b' ')
        || !prefix
            .chars()
            .chain(added.chars())
            .all(|c| matches!(c, ' '..='~' | '\u{4e00}'..='\u{9fff}'))
        || display_width(added) != old_pad.strip_suffix(new_pad)?.len()
    {
        return None;
    }
    Some((display_width(prefix) as u16, added))
}

fn plain_row_patch<'a>(old: &str, new: &'a str) -> Option<(u16, &'a str, usize)> {
    let mut old_chars = old.chars();
    let mut new_chars = new.char_indices();
    let mut first_border = None;
    let mut start = None;
    let mut end = 0;
    let mut stop = 0;
    for col in 0.. {
        let before = old_chars.next();
        let after = new_chars.next();
        if before.is_none() && after.is_none() {
            break;
        }
        let before = before.unwrap_or(' ');
        let (offset, after) = after.unwrap_or((new.len(), ' '));
        if before == after && matches!(after, '\u{2500}'..='\u{257f}') {
            first_border.get_or_insert((col, offset));
        } else if !matches!(before, ' '..='~') || !matches!(after, ' '..='~') {
            return None;
        }
        if before != after {
            start.get_or_insert(first_border.unwrap_or((col, offset)));
            end = (offset + after.len_utf8()).min(new.len());
            stop = col + 1;
        }
    }
    let (col, offset) = start?;
    let text = &new[offset..end];
    let blanks = stop - col - text.chars().count();
    (text.len() + blanks <= new.len()).then_some((col as u16, text, blanks))
}

fn push_move(out: &mut Vec<u8>, column: u16, row: u16) {
    let _ = write!(out, "\x1b[{};{}H", row + 1, column + 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::render::Overlay;
    use crate::ui::render::testterm::Emu;
    use crate::ui::theme::{Appearance, ColorMode, palette::terminal_palette};

    const SIZE: (u16, u16) = (30, 8);

    struct Doc {
        blocks: Vec<(bool, Vec<String>)>,
        dropped: usize,
        revision: u64,
        headers: HashMap<(Option<usize>, usize), String>,
        bodies: HashMap<(Option<usize>, usize), String>,
        panel: HashMap<String, bool>,
        cards: Vec<(usize, String, usize, usize)>,
        laid: std::cell::Cell<usize>,
    }

    impl Doc {
        fn new() -> Self {
            Self {
                blocks: Vec::new(),
                dropped: 0,
                revision: 0,
                headers: HashMap::new(),
                bodies: HashMap::new(),
                panel: HashMap::new(),
                cards: Vec::new(),
                laid: std::cell::Cell::new(0),
            }
        }

        fn say(&mut self, rows: &[&str]) {
            self.blocks
                .push((false, rows.iter().map(|r| r.to_string()).collect()));
        }

        fn user(&mut self, text: &str) {
            self.blocks.push((true, vec![format!(" › {text}")]));
        }

        fn thought() -> Self {
            let mut doc = Self::new();
            doc.say(&[
                " ◆ Thinking",
                " │ alpha beta",
                " │",
                " │ https://example.com",
            ]);
            doc.headers.insert((Some(0), 1), "thought".into());
            for row in 2..=4 {
                doc.bodies
                    .insert((Some(0), row), "view/session/branch/request/thought".into());
            }
            doc
        }
    }

    impl Document for Doc {
        fn dropped(&self) -> usize {
            self.dropped
        }
        fn len(&self) -> usize {
            self.blocks.len()
        }
        fn layout(&self, index: usize, _cols: usize) -> BlockRows {
            self.laid.set(self.laid.get() + 1);
            BlockRows {
                rows: std::iter::once(String::new())
                    .chain(self.blocks[index].1.iter().cloned())
                    .collect(),
                tools: None,
            }
        }
        fn estimate(&self, _index: usize, _cols: usize) -> usize {
            2
        }
        fn rewritten(&self, since: u64) -> (u64, Option<Vec<usize>>) {
            (self.revision, (since == self.revision).then(Vec::new))
        }
        fn cards(&self, index: usize) -> Vec<String> {
            self.cards
                .iter()
                .filter(|(block, _, _, _)| *block == index)
                .map(|(_, card, _, _)| card.clone())
                .collect()
        }
        fn card_rows(
            &self,
            index: usize,
            _layout: Layout<'_>,
            card: &str,
        ) -> Option<(usize, usize)> {
            self.cards
                .iter()
                .find(|(block, id, _, _)| *block == index && id == card)
                .map(|(_, _, start, end)| (*start, *end))
        }
        fn card_at(&self, _index: usize, _layout: Layout<'_>, _row: usize) -> Option<String> {
            None
        }
        fn disclosure(
            &self,
            block: Option<usize>,
            _layout: Layout<'_>,
            row: usize,
        ) -> Option<String> {
            self.headers.get(&(block, row)).cloned()
        }
        fn collapsible_body(
            &self,
            block: Option<usize>,
            _layout: Layout<'_>,
            row: usize,
        ) -> Option<(String, usize)> {
            let key = self.bodies.get(&(block, row))?.clone();
            let header = self
                .headers
                .keys()
                .filter_map(|(b, r)| (*b == block && *r < row).then_some(*r))
                .max()
                .unwrap_or(1);
            Some((key, header))
        }
        fn has_detail_rail(&self, block: Option<usize>, row: usize) -> bool {
            self.bodies.contains_key(&(block, row))
        }
        fn panel_thought(&self, key: &str, body: bool) -> bool {
            self.panel
                .get(key)
                .is_some_and(|expanded| !body || *expanded)
        }
        fn tool_rows(&self, index: usize, _layout: Layout<'_>) -> Vec<usize> {
            let mut rows: Vec<_> = self
                .headers
                .keys()
                .filter_map(|(block, row)| (*block == Some(self.dropped + index)).then_some(*row))
                .collect();
            rows.sort_unstable();
            rows
        }
        fn message(&self, index: usize) -> Option<&str> {
            let (user, rows) = &self.blocks[index];
            user.then(|| rows[0].trim_start_matches(" › "))
        }
        fn copy_message(&self, index: usize) -> Option<(&str, bool)> {
            self.message(index).map(|text| (text, false))
        }
        fn cut(&self, index: usize) -> Option<u64> {
            self.blocks[index].0.then_some(index as u64)
        }
    }

    fn frame(tail: &[&str], dock: &[&str]) -> Frame {
        let mut live: Vec<String> = tail.iter().map(|s| s.to_string()).collect();
        live.extend(dock.iter().map(|s| s.to_string()));
        Frame {
            cursor: Some((tail.len() as u16, 2)),
            live,
            dock: tail.len(),
            ..Frame::default()
        }
    }

    fn draw(screen: &mut FullScreen, emu: &mut Emu, f: &Frame, doc: &Doc) -> Vec<u8> {
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        let bytes = screen.render(f, SIZE, &palette, doc);
        emu.feed(&bytes);
        bytes
    }

    fn setup() -> (FullScreen, Emu) {
        (
            FullScreen::new(SIZE, false),
            Emu::new(SIZE.0 as usize, SIZE.1 as usize),
        )
    }

    const DOCK: [&str; 2] = ["> x", "status"];

    #[test]
    fn fullscreen_draw_keeps_transcript_text_when_scrolling_one_column() {
        let size = (1, 8);
        let mut screen = FullScreen::new(size, false);
        let mut emu = Emu::new(1, 8);
        let mut doc = Doc::new();
        doc.blocks
            .push((false, ('A'..='T').map(|c| c.to_string()).collect()));
        let f = frame(&[], &[">", "s"]);
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        emu.feed(&screen.render(&f, size, &palette, &doc));
        screen.scroll(-1);
        emu.feed(&screen.render(&f, size, &palette, &doc));
        assert_eq!(&emu.rows_text()[..6], ["N", "O", "P", "Q", "R", "S"]);
    }

    #[test]
    fn fullscreen_draw_scrolls_wrapped_selection_inside_the_transcript() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        let rows: Vec<_> = (0..10)
            .map(|i| format!("\x1b[44mline {i} 界\x1b[0m {} end {i}", "wrap ".repeat(5)))
            .collect();
        doc.blocks.push((false, rows));
        let f = frame(&[], &DOCK);
        draw(&mut screen, &mut emu, &f, &doc);
        for (kind, row) in [
            (MouseKind::Press, 2),
            (MouseKind::Drag, 4),
            (MouseKind::Release, 4),
        ] {
            screen.mouse(
                MouseEvent {
                    kind,
                    column: 4,
                    row,
                },
                &doc,
            );
        }
        assert!(screen.selecting());
        draw(&mut screen, &mut emu, &f, &doc);
        for delta in [-1, -2, 2, 1] {
            screen.scroll(delta);
            let bytes = draw(&mut screen, &mut emu, &f, &doc);
            assert!(String::from_utf8_lossy(&bytes).contains("\x1b[1;6r"));
            screen.invalidate();
            let mut fresh = setup().1;
            draw(&mut screen, &mut fresh, &f, &doc);
            assert_eq!(emu.screen, fresh.screen);
            assert_eq!(emu.styles, fresh.styles);
            assert_eq!(
                (emu.cx, emu.cy, emu.cursor_visible),
                (fresh.cx, fresh.cy, fresh.cursor_visible)
            );
        }
    }

    #[test]
    fn following_streamed_rows_keeps_the_dock_and_does_not_resend_retained_text() {
        let mut doc = Doc::new();
        doc.say(&["history"; 20]);
        let rows = [
            "alpha", "bravo", "charlie", "delta", "echo", "界", "golf", "hotel",
        ];
        for synchronized in [false, true] {
            let mut screen = FullScreen::new(SIZE, synchronized);
            let mut emu = Emu::new(SIZE.0.into(), SIZE.1.into());
            draw(&mut screen, &mut emu, &frame(&rows[..6], &DOCK), &doc);
            let patch = draw(&mut screen, &mut emu, &frame(&rows, &DOCK), &doc);
            assert_eq!(patch.starts_with(BEGIN_SYNC), synchronized);
            assert_eq!(patch.ends_with(END_SYNC), synchronized);
            assert!(!String::from_utf8_lossy(&patch).contains("delta"));
            let after = (emu.rows_text(), emu.cx, emu.cy);
            screen.invalidate();
            draw(&mut screen, &mut emu, &frame(&rows, &DOCK), &doc);
            assert_eq!(after, (emu.rows_text(), emu.cx, emu.cy));
            assert_eq!(emu.row(6), DOCK[0]);
            assert_eq!(emu.row(7), DOCK[1]);
        }
    }

    #[test]
    fn streaming_text_appends_beside_an_unchanged_scrollbar() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.say(&["history"; 12]);
        for (old, new, added) in [
            ("ans", "answer", "wer"),
            ("答", "答复", "复"),
            (
                "123456789012345678901234567",
                "123456789012345678901234567界",
                "界",
            ),
        ] {
            draw(&mut screen, &mut emu, &frame(&[old], &DOCK), &doc);
            let f = frame(&[new], &DOCK);
            let bytes = draw(&mut screen, &mut emu, &f, &doc);
            let patch = String::from_utf8(bytes).unwrap();
            assert!(patch.contains(added) && !patch.contains(old) && !patch.contains("\x1b[2K"));
            let after = emu.rows_text();
            screen.invalidate();
            draw(&mut screen, &mut emu, &f, &doc);
            assert_eq!(after, emu.rows_text());
        }
        draw(&mut screen, &mut emu, &frame(&["ans"], &DOCK), &doc);
        let bytes = draw(
            &mut screen,
            &mut emu,
            &frame(&["ans\x1b[1mwer\x1b[0m"], &DOCK),
            &doc,
        );
        assert!(String::from_utf8_lossy(&bytes).contains("\x1b[1mwer"));
    }

    #[test]
    fn rewriting_a_link_target_updates_a_stationary_transcript() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.say(&["\x1b]8;;https://old.test\x1b\\link\x1b]8;;\x1b\\"]);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        let edited = frame(&[], &["> xy", "status"]);
        draw(&mut screen, &mut emu, &edited, &doc);
        doc.blocks[0].1[0] = "\x1b]8;;https://new.test\x1b\\link\x1b]8;;\x1b\\".into();
        doc.revision += 1;
        let bytes = draw(&mut screen, &mut emu, &edited, &doc);
        assert!(String::from_utf8_lossy(&bytes).contains("https://new.test"));
        assert_eq!(emu.row(5), "link");
    }

    #[test]
    fn editing_a_plain_row_preserves_its_borders_and_clears_deleted_text() {
        let (mut screen, mut emu) = setup();
        let doc = Doc::new();
        for (old, new, patch) in [
            ("│ draft     │", "│ draftx    │", "\x1b[8;1H│ draftx"),
            ("│ draftx    │", "│ draft     │", "\x1b[8;1H│ draft "),
            ("draft stale", "draft", "\x1b[8;7H     "),
            ("    │ abc   x", "    │ abc", "\x1b[8;5H│ abc    "),
            ("draft  ", "Draft", "\x1b[8;1HD"),
        ] {
            draw(&mut screen, &mut emu, &frame(&[], &[old]), &doc);
            let bytes = draw(&mut screen, &mut emu, &frame(&[], &[new]), &doc);
            assert_eq!(emu.row(SIZE.1 as usize - 1), new);
            assert!(!bytes.windows(ERASE_LINE.len()).any(|s| s == ERASE_LINE));
            assert!(String::from_utf8_lossy(&bytes).contains(patch));
        }
        for (old, new) in [("│ abc │", "╭ abc ╮"), ("ab界", "abc")] {
            draw(&mut screen, &mut emu, &frame(&[], &[old]), &doc);
            let bytes = draw(&mut screen, &mut emu, &frame(&[], &[new]), &doc);
            assert!(bytes.windows(ERASE_LINE.len()).any(|s| s == ERASE_LINE));
            assert_eq!(emu.row(SIZE.1 as usize - 1), new);
        }
    }

    fn thought_panel() -> Frame {
        let mut f = frame(
            &[],
            &[
                "  ╭──────────────────────╮",
                "  │ ◆ Thinking           │",
                "  │ │alpha beta          │",
                "  ╰──────────────────────╯",
                "> x",
            ],
        );
        f.thought_rows = vec![
            (1, 4..14, "panel/thought".into(), false),
            (2, 4..15, "panel/thought".into(), true),
        ];
        f
    }

    #[test]
    fn panel_thought_headers_click_immediately_and_bodies_defer_by_identity() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.panel.insert("panel/thought".into(), true);
        let mut f = thought_panel();
        draw(&mut screen, &mut emu, &f, &doc);
        assert!(emu.row(5).contains("│alpha beta"));
        let at = |kind, column, row| MouseEvent { kind, column, row };
        screen.mouse(at(MouseKind::Press, 7, 4), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 7, 4), &doc),
            MouseOutcome::Thought {
                key: "panel/thought".into(),
                body: false,
            }
        );
        assert_eq!(screen.click_wait(Instant::now()), None);
        screen.mouse(at(MouseKind::Press, 4, 5), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 4, 5), &doc),
            MouseOutcome::Ignored
        );
        let now = Instant::now();
        let due = now + screen.click_wait(now).unwrap();
        assert_eq!(
            screen.pending_click(&doc, due - Duration::from_nanos(1)),
            None
        );
        f.live.push("status".into());
        draw(&mut screen, &mut emu, &f, &doc);
        assert!(emu.row(4).contains("│alpha beta"));
        assert_eq!(
            screen.pending_click(&doc, due),
            Some(MouseOutcome::Thought {
                key: "panel/thought".into(),
                body: true,
            })
        );
        assert_eq!(screen.pending_click(&doc, due), None);
        assert_eq!(screen.click_wait(due), None);
    }

    #[test]
    fn panel_thought_selection_copies_content_without_borders_or_gutters() {
        for column in [4, 7] {
            let (mut screen, mut emu) = setup();
            let mut doc = Doc::new();
            doc.panel.insert("panel/thought".into(), true);
            let mut f = thought_panel();
            draw(&mut screen, &mut emu, &f, &doc);
            let at = |kind| MouseEvent {
                kind,
                column,
                row: 5,
            };
            screen.mouse(at(MouseKind::Press), &doc);
            screen.mouse(at(MouseKind::Release), &doc);
            f.live[1] = f.live[1].replace("Thinking", "Thinking…");
            draw(&mut screen, &mut emu, &f, &doc);
            screen.mouse(at(MouseKind::Press), &doc);
            let double = screen.mouse(at(MouseKind::Release), &doc);
            if column == 7 {
                assert_eq!(double, MouseOutcome::Copy("alpha".into()));
            } else {
                assert_eq!(double, MouseOutcome::Ignored);
            }
            assert_eq!(
                screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
                None
            );
            screen.mouse(at(MouseKind::Press), &doc);
            assert_eq!(
                screen.mouse(at(MouseKind::Release), &doc),
                MouseOutcome::Copy("alpha beta".into())
            );
            f.live[1] = f.live[1].replace("Thinking…", "Thinking");
            let before = emu.rows_text();
            let bytes = draw(&mut screen, &mut emu, &f, &doc);
            assert!(String::from_utf8_lossy(&bytes).contains("\x1b[0;7m"));
            assert_eq!(
                emu.rows_text()[5],
                before[5],
                "selection changes styling, not panel text"
            );
            assert_eq!(screen.click_wait(Instant::now()), None);
        }
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.panel.insert("panel/thought".into(), true);
        let f = thought_panel();
        draw(&mut screen, &mut emu, &f, &doc);
        let at = |kind, column, row| MouseEvent { kind, column, row };
        screen.mouse(at(MouseKind::Press, 4, 4), &doc);
        screen.mouse(at(MouseKind::Drag, 29, 5), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 29, 5), &doc),
            MouseOutcome::Copy("Thinking\nalpha beta".into())
        );
        assert_eq!(
            screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
            None
        );
    }

    #[test]
    fn panel_thought_links_and_noncontent_cells_do_not_schedule_actions() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        let mut f = thought_panel();
        draw(&mut screen, &mut emu, &f, &doc);
        let at = |kind, column, row| MouseEvent { kind, column, row };
        screen.mouse(at(MouseKind::Press, 7, 5), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 7, 5), &doc),
            MouseOutcome::Ignored,
            "metadata alone is not current authority"
        );
        doc.panel.insert("panel/thought".into(), true);
        for (column, row) in [(2, 4), (3, 5), (15, 5), (25, 5), (6, 3), (6, 6), (6, 7)] {
            screen.mouse(at(MouseKind::Press, column, row), &doc);
            assert_eq!(
                screen.mouse(at(MouseKind::Release, column, row), &doc),
                MouseOutcome::Ignored
            );
            assert_eq!(screen.click_wait(Instant::now()), None);
        }
        let link = crate::ui::render::osc8::hyperlink("https://example.com", "alpha beta");
        f.live[2] = format!("  │ │{link}          │");
        draw(&mut screen, &mut emu, &f, &doc);
        screen.mouse(at(MouseKind::Press, 7, 5), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 7, 5), &doc),
            MouseOutcome::Open("https://example.com".into())
        );
        assert_eq!(screen.click_wait(Instant::now()), None);
        screen.mouse(at(MouseKind::Press, 4, 5), &doc);
        screen.mouse(at(MouseKind::Release, 5, 5), &doc);
        assert_eq!(
            screen.click_wait(Instant::now()),
            None,
            "release must remain in the same cell"
        );
    }

    #[test]
    fn panel_thought_metadata_is_limited_to_visible_dock_rows() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.panel.insert("panel/thought".into(), true);
        let mut f = thought_panel();
        f.dock = 2;
        draw(&mut screen, &mut emu, &f, &doc);
        let at = |kind, row| MouseEvent {
            kind,
            column: 7,
            row,
        };
        screen.mouse(at(MouseKind::Press, 4), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 4), &doc),
            MouseOutcome::Click {
                block: None,
                row: 1
            }
        );
        assert_eq!(
            screen.click_wait(Instant::now()),
            None,
            "tail metadata is not a panel hit"
        );
        f.dock = 0;
        f.live.extend((0..6).map(|_| "other dock text".into()));
        draw(&mut screen, &mut emu, &f, &doc);
        for row in 0..SIZE.1 {
            screen.mouse(at(MouseKind::Press, row), &doc);
            assert!(!matches!(
                screen.mouse(at(MouseKind::Release, row), &doc),
                MouseOutcome::Thought { .. }
            ));
            assert_eq!(
                screen.click_wait(Instant::now()),
                None,
                "clipped metadata cannot redirect to visible dock text"
            );
        }
    }

    #[test]
    fn panel_thought_revalidates_without_painting_and_cancels_on_reset() {
        for released in [false, true] {
            for change in 0..9 {
                let (mut screen, mut emu) = setup();
                let mut doc = Doc::new();
                doc.panel.insert("panel/thought".into(), true);
                let mut f = thought_panel();
                draw(&mut screen, &mut emu, &f, &doc);
                let at = |kind| MouseEvent {
                    kind,
                    column: 7,
                    row: 5,
                };
                screen.mouse(at(MouseKind::Press), &doc);
                if released {
                    screen.mouse(at(MouseKind::Release), &doc);
                }
                match change {
                    0 => {
                        doc.panel.remove("panel/thought");
                    }
                    1 => {
                        doc.panel.insert("panel/thought".into(), false);
                    }
                    2 => screen.cancel_click(),
                    3 => screen.clear_selection(),
                    4 => screen.scroll(1),
                    5 => {
                        screen.resize((SIZE.0 + 1, SIZE.1));
                    }
                    6 => screen.relayout(SIZE.0),
                    7 => {
                        f.overlay = Some(Overlay {
                            rows: vec!["picker".into()],
                            cursor: None,
                        });
                        draw(&mut screen, &mut emu, &f, &doc);
                    }
                    8 => {
                        f.thought_rows.clear();
                        draw(&mut screen, &mut emu, &f, &doc);
                    }
                    _ => unreachable!(),
                }
                if !released {
                    assert!(!matches!(
                        screen.mouse(at(MouseKind::Release), &doc),
                        MouseOutcome::Thought { .. }
                    ));
                }
                assert_eq!(
                    screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
                    None,
                    "released={released}, change={change}"
                );
                doc.panel.insert("panel/thought".into(), true);
                assert_eq!(
                    screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
                    None
                );
            }
        }
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.panel.insert("panel/thought".into(), true);
        draw(&mut screen, &mut emu, &thought_panel(), &doc);
        let at = |kind| MouseEvent {
            kind,
            column: 7,
            row: 4,
        };
        screen.mouse(at(MouseKind::Press), &doc);
        doc.panel.clear();
        assert_eq!(
            screen.mouse(at(MouseKind::Release), &doc),
            MouseOutcome::Ignored,
            "headers also revalidate without a frame"
        );
    }

    #[test]
    fn panel_and_transcript_thoughts_share_one_pending_slot() {
        for panel_last in [false, true] {
            let (mut screen, mut emu) = setup();
            let mut doc = Doc::thought();
            doc.panel.insert("panel/thought".into(), true);
            draw(&mut screen, &mut emu, &thought_panel(), &doc);
            let rows = if panel_last { [0, 5] } else { [5, 0] };
            for row in rows {
                screen.mouse(
                    MouseEvent {
                        kind: MouseKind::Press,
                        column: 7,
                        row,
                    },
                    &doc,
                );
                assert_eq!(screen.click_wait(Instant::now()), None);
                screen.mouse(
                    MouseEvent {
                        kind: MouseKind::Release,
                        column: 7,
                        row,
                    },
                    &doc,
                );
                assert!(screen.click_wait(Instant::now()).is_some());
            }
            let expected = if panel_last {
                MouseOutcome::Thought {
                    key: "panel/thought".into(),
                    body: true,
                }
            } else {
                MouseOutcome::Click {
                    block: Some(0),
                    row: 2,
                }
            };
            assert_eq!(
                screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
                Some(expected)
            );
            assert_eq!(
                screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
                None
            );
        }
    }

    #[test]
    fn thinking_body_single_click_waits_from_press_and_holds_the_committed_target_once() {
        for (column, row, body_row) in [(0, 3, 2), (8, 3, 2), (28, 3, 2), (1, 4, 3)] {
            let (mut screen, mut emu) = setup();
            let doc = Doc::thought();
            draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
            assert_eq!(emu.row(3).trim_end(), " │ alpha beta");
            let at = |kind| MouseEvent { kind, column, row };
            let before = Instant::now();
            screen.mouse(at(MouseKind::Press), &doc);
            let after = Instant::now();
            assert_eq!(screen.click_wait(after), None);
            assert_eq!(screen.pending_click(&doc, after + MULTI_CLICK), None);
            assert_eq!(
                screen.mouse(at(MouseKind::Release), &doc),
                MouseOutcome::Ignored
            );
            let now = Instant::now();
            let deadline = now + screen.click_wait(now).expect("body click is deferred");
            assert!((before + MULTI_CLICK..=after + MULTI_CLICK).contains(&deadline));
            assert_eq!(
                screen.pending_click(&doc, deadline - Duration::from_nanos(1)),
                None
            );
            draw(&mut screen, &mut emu, &frame(&["new output"], &DOCK), &doc);
            assert_eq!(screen.click_wait(deadline), Some(Duration::ZERO));
            assert_eq!(
                screen.pending_click(&doc, deadline),
                Some(MouseOutcome::Click {
                    block: Some(0),
                    row: body_row
                })
            );
            assert_eq!(screen.pending_click(&doc, deadline + MULTI_CLICK), None);
            assert_eq!(screen.click_wait(deadline), None);
            let before = emu.rows_text();
            draw(
                &mut screen,
                &mut emu,
                &frame(&["new output", "more output"], &DOCK),
                &doc,
            );
            let content = |rows: &[String]| {
                rows[..5]
                    .iter()
                    .map(|row| columns_of(row, 0, 29).trim_end().to_owned())
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                content(&emu.rows_text()),
                content(&before),
                "confirmation holds the viewport"
            );
        }
    }

    #[test]
    fn thinking_body_multi_clicks_keep_word_line_and_empty_gutter_selection() {
        for (column, row) in [(6, 3), (0, 3), (0, 4)] {
            let (mut screen, mut emu) = setup();
            let doc = Doc::thought();
            draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
            let at = |kind| MouseEvent { kind, column, row };
            screen.mouse(at(MouseKind::Press), &doc);
            assert_eq!(
                screen.mouse(at(MouseKind::Release), &doc),
                MouseOutcome::Ignored
            );
            assert!(screen.click_wait(Instant::now()).is_some());
            screen.mouse(at(MouseKind::Press), &doc);
            assert_eq!(screen.click_wait(Instant::now()), None);
            let double = screen.mouse(at(MouseKind::Release), &doc);
            if column == 6 {
                assert_eq!(double, MouseOutcome::Copy("alpha".into()));
            } else {
                assert!(!matches!(
                    double,
                    MouseOutcome::Click { .. } | MouseOutcome::Copy(_)
                ));
            }
            assert_eq!(
                screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
                None
            );
            screen.mouse(at(MouseKind::Press), &doc);
            let triple = screen.mouse(at(MouseKind::Release), &doc);
            if row == 3 {
                assert_eq!(triple, MouseOutcome::Copy(" alpha beta".into()));
            } else {
                assert_eq!(triple, MouseOutcome::Redraw);
            }
            assert_eq!(screen.click_wait(Instant::now()), None);
            assert_eq!(
                screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
                None
            );
        }
    }

    #[test]
    fn thinking_body_selection_keeps_a_literal_bar_inside_the_text() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::thought();
        doc.blocks[0].1[1] = " │ alpha │ beta".into();
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        let at = |kind, column, row| MouseEvent { kind, column, row };
        screen.mouse(at(MouseKind::Press, 6, 3), &doc);
        screen.mouse(at(MouseKind::Release, 6, 3), &doc);
        assert!(screen.click_wait(Instant::now()).is_some());
        screen.mouse(at(MouseKind::Press, 6, 3), &doc);
        assert_eq!(screen.click_wait(Instant::now()), None);
        screen.mouse(at(MouseKind::Release, 6, 3), &doc);
        assert_eq!(
            screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
            None
        );
        screen.mouse(at(MouseKind::Press, 6, 3), &doc);
        let triple = screen.mouse(at(MouseKind::Release, 6, 3), &doc);
        assert_eq!(triple, MouseOutcome::Copy(" alpha │ beta".into()));
        assert_eq!(screen.click_wait(Instant::now()), None);
    }

    #[test]
    fn thinking_body_drag_link_and_header_keep_their_existing_actions() {
        let (mut screen, mut emu) = setup();
        let doc = Doc::thought();
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        let at = |kind, column, row| MouseEvent { kind, column, row };
        screen.mouse(at(MouseKind::Press, 3, 3), &doc);
        screen.mouse(at(MouseKind::Drag, 7, 3), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 7, 3), &doc),
            MouseOutcome::Copy("alpha".into())
        );
        assert_eq!(
            screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
            None
        );
        screen.mouse(at(MouseKind::Press, 8, 5), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 8, 5), &doc),
            MouseOutcome::Open("https://example.com".into())
        );
        assert_eq!(screen.click_wait(Instant::now()), None);
        screen.mouse(at(MouseKind::Press, 3, 2), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 3, 2), &doc),
            MouseOutcome::Click {
                block: Some(0),
                row: 1
            }
        );
        assert_eq!(screen.click_wait(Instant::now()), None);
        for (column, row) in [(4, 0), (4, 1), (4, 6), (SIZE.0 - 1, 3)] {
            screen.mouse(at(MouseKind::Press, column, row), &doc);
            screen.mouse(at(MouseKind::Release, column, row), &doc);
            assert_eq!(screen.click_wait(Instant::now()), None);
        }
        screen.mouse(at(MouseKind::Press, 3, 3), &doc);
        screen.mouse(at(MouseKind::Release, 4, 3), &doc);
        assert_eq!(
            screen.click_wait(Instant::now()),
            None,
            "release must match the pressed cell"
        );
    }

    #[test]
    fn thinking_body_pending_click_is_cancelled_by_input_and_view_changes() {
        for change in 0..13 {
            let (mut screen, mut emu) = setup();
            let doc = Doc::thought();
            let mut f = frame(&[], &DOCK);
            draw(&mut screen, &mut emu, &f, &doc);
            let at = |kind, column, row| MouseEvent { kind, column, row };
            screen.mouse(at(MouseKind::Press, 6, 3), &doc);
            screen.mouse(at(MouseKind::Release, 6, 3), &doc);
            assert!(screen.click_wait(Instant::now()).is_some());
            match change {
                0 => {
                    screen.mouse(at(MouseKind::Press, 4, 0), &doc);
                }
                1 => {
                    screen.mouse(at(MouseKind::WheelDown, 6, 3), &doc);
                }
                2 => {
                    screen.mouse(at(MouseKind::WheelUp, 6, 3), &doc);
                }
                3 => screen.scroll(1),
                4 => {
                    screen.resize((SIZE.0 + 1, SIZE.1));
                }
                5 => screen.relayout(SIZE.0),
                6 => screen.clear_selection(),
                7 => screen.cancel_click(),
                8 => {
                    f.overlay = Some(Overlay {
                        rows: vec!["picker".into()],
                        cursor: None,
                    });
                    draw(&mut screen, &mut emu, &f, &doc);
                    f.overlay = None;
                    draw(&mut screen, &mut emu, &f, &doc);
                }
                9 => {
                    screen.mouse(at(MouseKind::Press, SIZE.0 - 1, 3), &doc);
                }
                10 => screen.scroll_to_top(),
                11 => screen.follow(),
                12 => {
                    screen.mouse(at(MouseKind::Drag, 6, 3), &doc);
                }
                _ => unreachable!(),
            }
            assert_eq!(
                screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
                None,
                "change {change}"
            );
            assert_eq!(screen.click_wait(Instant::now()), None, "change {change}");
        }
    }

    #[test]
    fn thinking_body_target_invalidation_cancels_before_release_and_before_timeout() {
        for released in [false, true] {
            for change in 0..4 {
                let (mut screen, mut emu) = setup();
                let mut doc = Doc::thought();
                let f = frame(&[], &DOCK);
                draw(&mut screen, &mut emu, &f, &doc);
                let at = |kind| MouseEvent {
                    kind,
                    column: 6,
                    row: 3,
                };
                screen.mouse(at(MouseKind::Press), &doc);
                if released {
                    screen.mouse(at(MouseKind::Release), &doc);
                }
                match change {
                    0 => {
                        doc.bodies
                            .insert((Some(0), 2), "another/view/or/block".into());
                    }
                    1 => {
                        doc.bodies.remove(&(Some(0), 2));
                    }
                    2 => {
                        doc.blocks.clear();
                    }
                    3 => {
                        doc.dropped = 1;
                    }
                    _ => unreachable!(),
                }
                if released {
                    assert_eq!(screen.pending_click(&doc, Instant::now()), None);
                } else {
                    draw(&mut screen, &mut emu, &f, &doc);
                }
                doc.bodies
                    .insert((Some(0), 2), "view/session/branch/request/thought".into());
                if !released {
                    assert!(!matches!(
                        screen.mouse(at(MouseKind::Release), &doc),
                        MouseOutcome::Click { .. }
                    ));
                }
                assert_eq!(
                    screen.pending_click(&doc, Instant::now() + MULTI_CLICK),
                    None,
                    "released={released}, change={change}"
                );
                assert_eq!(screen.click_wait(Instant::now()), None);
            }
        }
    }

    #[test]
    fn disclosure_feedback_only_repaints_the_exact_header_and_deduplicates_motion() {
        for (mode, appearance, id, style) in [
            (ColorMode::Ansi16, Appearance::Dark, "system", "4"),
            (ColorMode::Ansi16, Appearance::Light, "system", "4"),
            (
                ColorMode::TrueColor,
                Appearance::Dark,
                "system",
                "48;2;28;28;28",
            ),
            (
                ColorMode::TrueColor,
                Appearance::Light,
                "system",
                "48;2;245;245;245",
            ),
            (ColorMode::Ansi256, Appearance::Dark, "system", "48;5;234"),
            (ColorMode::Ansi256, Appearance::Light, "system", "48;5;255"),
            (
                ColorMode::TrueColor,
                Appearance::Dark,
                "carsar",
                "38;2;228;228;228;48;2;36;36;36",
            ),
        ] {
            let palette = crate::ui::theme::Theme::named(id, mode, appearance, None).palette;
            let draw = |screen: &mut FullScreen, emu: &mut Emu, f: &Frame, doc: &Doc| {
                let bytes = screen.render(f, SIZE, &palette, doc);
                emu.feed(&bytes);
                bytes
            };
            let (mut screen, mut emu) = setup();
            let mut doc = Doc::new();
            doc.say(&["parent", " child", "body"]);
            doc.headers.insert((Some(0), 1), "parent".into());
            doc.headers.insert((Some(0), 2), "child".into());
            let f = frame(&[], &DOCK);
            draw(&mut screen, &mut emu, &f, &doc);
            let before = emu.rows_text();
            let at = |kind, row| MouseEvent {
                kind,
                column: 2,
                row,
            };
            assert_eq!(
                screen.mouse(at(MouseKind::Move, 4), &doc),
                MouseOutcome::Redraw
            );
            let bytes = String::from_utf8(draw(&mut screen, &mut emu, &f, &doc)).unwrap();
            assert!(
                bytes.contains(&format!("\x1b[{style}m child\x1b[0m")),
                "{id} {mode:?} {appearance:?}: {bytes:?}"
            );
            assert!(
                !bytes.contains("parent") && !bytes.contains("body"),
                "{bytes:?}"
            );
            assert_eq!(
                screen.mouse(at(MouseKind::Move, 4), &doc),
                MouseOutcome::Ignored
            );
            assert!(draw(&mut screen, &mut emu, &f, &doc).is_empty());
            assert_eq!(
                screen.mouse(at(MouseKind::Press, 4), &doc),
                MouseOutcome::Redraw
            );
            let bytes = String::from_utf8(draw(&mut screen, &mut emu, &f, &doc)).unwrap();
            assert!(
                bytes.contains(&format!("\x1b[1;{style}m child\x1b[0m")),
                "{id} {mode:?} {appearance:?}: {bytes:?}"
            );
            assert_eq!(
                screen.mouse(at(MouseKind::Release, 4), &doc),
                MouseOutcome::Click {
                    block: Some(0),
                    row: 2
                }
            );
            screen.mouse(at(MouseKind::Move, 5), &doc);
            let bytes = String::from_utf8(draw(&mut screen, &mut emu, &f, &doc)).unwrap();
            assert!(
                bytes.contains(&format!("\x1b[{style}m child\x1b[0m")),
                "{id} {mode:?} {appearance:?}: {bytes:?}"
            );
            assert!(
                !bytes.contains("parent") && !bytes.contains("body"),
                "{bytes:?}"
            );
            assert_eq!(emu.rows_text(), before);
            screen.focus_older(&doc);
            assert_eq!(screen.focused_tool(), Some((Some(0), 2)));
            let bytes = String::from_utf8(draw(&mut screen, &mut emu, &f, &doc)).unwrap();
            assert!(
                bytes.contains(&format!("\x1b[1;{style}m child\x1b[0m")),
                "{id} {mode:?} {appearance:?}: {bytes:?}"
            );
            doc.headers.remove(&(Some(0), 2));
            let bytes = String::from_utf8(draw(&mut screen, &mut emu, &f, &doc)).unwrap();
            assert!(bytes.contains("\x1b[2K child"), "{bytes:?}");
            screen.mouse(at(MouseKind::Move, 4), &doc);
            assert!(draw(&mut screen, &mut emu, &f, &doc).is_empty());
        }
    }

    #[test]
    fn disclosure_release_elsewhere_and_dragging_never_click() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.say(&["parent", " child", "body"]);
        doc.headers.insert((Some(0), 1), "parent".into());
        doc.headers.insert((Some(0), 2), "child".into());
        let f = frame(&[], &DOCK);
        draw(&mut screen, &mut emu, &f, &doc);
        let at = |kind, row| MouseEvent {
            kind,
            column: 2,
            row,
        };
        screen.mouse(at(MouseKind::Press, 4), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 3), &doc),
            MouseOutcome::Redraw
        );
        screen.mouse(at(MouseKind::Press, 4), &doc);
        screen.mouse(at(MouseKind::Drag, 5), &doc);
        screen.mouse(at(MouseKind::Drag, 4), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 4), &doc),
            MouseOutcome::Copy("h".into())
        );
        screen.clear_selection();
        screen.mouse(at(MouseKind::Press, 4), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 6), &doc),
            MouseOutcome::Redraw
        );
        screen.mouse(at(MouseKind::Press, 4), &doc);
        assert_eq!(
            screen.mouse(
                MouseEvent {
                    kind: MouseKind::Release,
                    column: SIZE.0 - 1,
                    row: 4
                },
                &doc
            ),
            MouseOutcome::Redraw
        );
    }

    #[test]
    fn reflow_overlay_and_resize_cancel_old_disclosure_presses() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.headers.insert((None, 0), "live".into());
        let mut f = frame(&["live header"], &DOCK);
        draw(&mut screen, &mut emu, &f, &doc);
        let at = |kind| MouseEvent {
            kind,
            column: 2,
            row: 5,
        };
        screen.mouse(at(MouseKind::Press), &doc);
        f.live[0] = "updated spinner header".into();
        draw(&mut screen, &mut emu, &f, &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release), &doc),
            MouseOutcome::Click {
                block: None,
                row: 0
            }
        );
        screen.mouse(at(MouseKind::Press), &doc);
        screen.relayout(SIZE.0);
        draw(&mut screen, &mut emu, &f, &doc);
        assert!(!matches!(
            screen.mouse(at(MouseKind::Release), &doc),
            MouseOutcome::Click { .. }
        ));
        screen.mouse(at(MouseKind::Press), &doc);
        doc.headers.insert((None, 0), "replacement".into());
        draw(&mut screen, &mut emu, &f, &doc);
        assert!(!matches!(
            screen.mouse(at(MouseKind::Release), &doc),
            MouseOutcome::Click { .. }
        ));
        screen.mouse(at(MouseKind::Press), &doc);
        f.overlay = Some(Overlay {
            rows: vec!["picker".into()],
            cursor: None,
        });
        draw(&mut screen, &mut emu, &f, &doc);
        f.overlay = None;
        draw(&mut screen, &mut emu, &f, &doc);
        assert!(!matches!(
            screen.mouse(at(MouseKind::Release), &doc),
            MouseOutcome::Click { .. }
        ));
        screen.mouse(at(MouseKind::Press), &doc);
        screen.render(
            &f,
            (SIZE.0 + 1, SIZE.1),
            &terminal_palette(ColorMode::TrueColor, Appearance::Dark),
            &doc,
        );
        assert!(!matches!(
            screen.mouse(at(MouseKind::Release), &doc),
            MouseOutcome::Click { .. }
        ));
    }

    #[test]
    fn tool_keyboard_stops_follow_visible_headers_and_keep_message_actions_separate() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.user("message");
        doc.say(&["parent", " child", "body"]);
        doc.headers.insert((Some(1), 1), "parent".into());
        doc.headers.insert((Some(1), 2), "child".into());
        doc.cards.push((1, "member".into(), 3, 4));
        let f = frame(&[], &DOCK);
        draw(&mut screen, &mut emu, &f, &doc);
        screen.focus_older(&doc);
        assert_eq!(screen.focused_card(), Some("member"));
        assert_eq!(screen.focused_tool(), None);
        assert_eq!(screen.focused_text(&doc), None);
        screen.focus_older(&doc);
        assert_eq!(screen.focused_tool(), Some((Some(1), 2)));
        assert_eq!(screen.focused_text(&doc), None);
        assert_eq!(screen.focused_cut(&doc), None);
        assert_eq!(screen.focused_card(), None);
        draw(&mut screen, &mut emu, &f, &doc);
        screen.focus_older(&doc);
        assert_eq!(screen.focused_tool(), Some((Some(1), 1)));
        screen.focus_older(&doc);
        assert_eq!(screen.focused_text(&doc).as_deref(), Some("message"));
        assert_eq!(screen.focused_tool(), None);
        screen.focus_newer(&doc);
        assert_eq!(screen.focused_tool(), Some((Some(1), 1)));
        doc.headers.remove(&(Some(1), 1));
        doc.headers.insert((Some(1), 3), "parent".into());
        screen.relayout(SIZE.0);
        draw(&mut screen, &mut emu, &f, &doc);
        assert_eq!(screen.focused_tool(), Some((Some(1), 3)));
        doc.headers.remove(&(Some(1), 3));
        draw(&mut screen, &mut emu, &f, &doc);
        assert!(!screen.focused());
    }

    #[test]
    fn a_short_transcript_sits_on_the_dock_and_a_shrinking_tail_moves_nothing() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.say(&["a", "b"]);
        draw(&mut screen, &mut emu, &frame(&["tail"], &DOCK), &doc);
        let rows = emu.rows_text();
        assert_eq!(&rows[..6], &["", "", "", "a", "b", "tail"]);
        assert_eq!(&rows[6..], &DOCK);
        assert_eq!((emu.cy, emu.cx), (6, 2));
        assert!(draw(&mut screen, &mut emu, &frame(&["tail"], &DOCK), &doc).is_empty());

        doc.say(&["c", "d"]);
        let view = |emu: &Emu| -> Vec<String> {
            (0..6)
                .map(|y| {
                    emu.row(y)
                        .chars()
                        .take(20)
                        .collect::<String>()
                        .trim_end()
                        .to_owned()
                })
                .collect()
        };
        let tall = ["t1", "t2", "t3", "t4"];
        draw(&mut screen, &mut emu, &frame(&tall, &DOCK), &doc);
        assert_eq!(view(&emu), ["c", "d", "t1", "t2", "t3", "t4"]);
        draw(&mut screen, &mut emu, &frame(&["t1"], &DOCK), &doc);
        assert_eq!(view(&emu), ["c", "d", "t1", "", "", ""]);
        screen.follow();
        draw(&mut screen, &mut emu, &frame(&["t1"], &DOCK), &doc);
        assert_eq!(view(&emu)[5], "t1");
    }

    #[test]
    fn overflow_follows_the_bottom_until_scrolled_and_keeps_the_view_pinned() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        for i in 0..10 {
            doc.say(&[&format!("row {i}")]);
        }
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(5).starts_with("row 9"));
        assert!(emu.row(5).ends_with('┃'));
        screen.page(false);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(5).starts_with("row 7"));
        doc.say(&["more"]);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(5).starts_with("row 7"));
        screen.follow();
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(5).starts_with("more "));
        assert_eq!(&emu.rows_text()[6..], &DOCK);
    }

    #[test]
    fn only_blocks_near_the_viewport_keep_rendered_rows() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        for i in 0..2_000 {
            doc.say(&[&format!("row {i}")]);
        }
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(screen.cache.len() <= 12, "{}", screen.cache.len());
        screen.scroll(-100_000);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(1).starts_with("row 0"));
        assert!(screen.cache.len() <= 12, "{}", screen.cache.len());
        screen.scroll(40);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(1).starts_with("row 20"), "{:?}", emu.rows_text());
        doc.blocks.drain(..10);
        doc.dropped = 10;
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(1).starts_with("row 20"), "{:?}", emu.rows_text());
    }

    #[test]
    fn a_long_transcript_is_laid_out_near_the_view_only_and_keeps_its_place() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        for i in 0..2_000 {
            doc.say(&[&format!("row {i}"), "detail"]);
        }
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(4).starts_with("row 1999"), "{:?}", emu.rows_text());
        assert!(emu.row(5).starts_with("detail"));
        assert!(doc.laid.get() < 20, "{}", doc.laid.get());
        screen.scroll(-100_000);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(1).starts_with("row 0"), "{:?}", emu.rows_text());
        for _ in 0..10 {
            screen.scroll(3);
            draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        }
        assert!(emu.row(1).starts_with("row 10"), "{:?}", emu.rows_text());
        doc.laid.set(0);
        screen.relayout(SIZE.0);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(emu.row(1).starts_with("row 10"), "{:?}", emu.rows_text());
        assert!(doc.laid.get() < 20, "{}", doc.laid.get());
    }

    #[test]
    fn a_drag_selects_whole_graphemes_past_the_gutter_and_stays_until_the_next_press() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.say(&[" ◆\x1b[1mhello\x1b[0m world", " ◆分析仓库 ok"]);
        draw(&mut screen, &mut emu, &frame(&[], &["> x"]), &doc);
        let before = emu.rows_text();
        let at = |kind, column, row| MouseEvent { kind, column, row };
        assert_eq!(
            screen.mouse(at(MouseKind::Press, 8, 5), &doc),
            MouseOutcome::Ignored
        );
        assert!(draw(&mut screen, &mut emu, &frame(&[], &["> x"]), &doc).is_empty());
        assert_eq!(
            screen.mouse(at(MouseKind::Drag, 3, 6), &doc),
            MouseOutcome::Redraw
        );
        let bytes = draw(&mut screen, &mut emu, &frame(&[], &["> x"]), &doc);
        assert_eq!(emu.rows_text(), before);
        let bytes = String::from_utf8(bytes).unwrap();
        assert!(
            bytes.contains("\x1b[1mhello\x1b[0m \x1b[0;7mworld"),
            "{bytes:?}"
        );
        assert!(bytes.contains("◆\x1b[0;7m分\x1b[0m析"), "{bytes:?}");
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 3, 6), &doc),
            MouseOutcome::Copy("world\n分".to_owned())
        );
        assert!(screen.selecting());
        assert_eq!(
            screen.mouse(at(MouseKind::Press, 4, 5), &doc),
            MouseOutcome::Redraw
        );
        assert!(!screen.selecting());
        draw(&mut screen, &mut emu, &frame(&[], &["> x"]), &doc);
        assert_eq!(emu.rows_text(), before);
    }

    #[test]
    fn selection_on_a_wide_screen_keeps_the_first_column_of_text() {
        let size = (80, 12);
        let mut screen = FullScreen::new(size, false);
        let mut emu = Emu::new(size.0 as usize, size.1 as usize);
        let mut doc = Doc::new();
        let code = format!("{}code", " ".repeat(5));
        doc.say(&[
            " - if only darwin",
            " n missing-package",
            &code,
            " \u{2503} user text",
            " 关键在",
        ]);
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        let dock = ["> x"];
        emu.feed(&screen.render(&frame(&[], &dock), size, &palette, &doc));
        let at = |kind, column, row| MouseEvent { kind, column, row };
        screen.mouse(at(MouseKind::Press, 0, 6), &doc);
        screen.mouse(at(MouseKind::Drag, 20, 10), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 20, 10), &doc),
            MouseOutcome::Copy(
                "- if only darwin\nn missing-package\n    code\n user text\n关键在".to_owned()
            )
        );
        let mut click = |column, row| {
            screen.mouse(at(MouseKind::Press, column, row), &doc);
            screen.mouse(at(MouseKind::Release, column, row), &doc)
        };
        click(1, 7);
        assert_eq!(click(1, 7), MouseOutcome::Copy("n".to_owned()));
        assert_eq!(
            click(1, 7),
            MouseOutcome::Copy("n missing-package".to_owned())
        );
    }

    #[test]
    fn selection_on_a_wide_screen_keeps_ambiguous_marks() {
        let size = (80, 13);
        let mut screen = FullScreen::new(size, false);
        let mut emu = Emu::new(size.0 as usize, size.1 as usize);
        let mut doc = Doc::new();
        doc.say(&[
            " \u{25c6} Thought for 3.2s",
            " \u{25a0} something failed",
            " \u{25e6} status note",
            " $ cargo test",
            " $10 kept",
            " ✓ installed",
            " │ kept",
        ]);
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        let dock = ["> x"];
        emu.feed(&screen.render(&frame(&[], &dock), size, &palette, &doc));
        let at = |kind, column, row| MouseEvent { kind, column, row };
        screen.mouse(at(MouseKind::Press, 0, 5), &doc);
        screen.mouse(at(MouseKind::Drag, 24, 11), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release, 24, 11), &doc),
            MouseOutcome::Copy(
                " Thought for 3.2s\n something failed\n status note\n$ cargo test\n$10 kept\n✓ installed\n│ kept"
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_double_click_copies_the_word_and_a_triple_click_the_row() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.say(&[" ◆see foo-bar.rs now", " ◆分析仓库, ok"]);
        draw(&mut screen, &mut emu, &frame(&[], &["> x"]), &doc);
        let at = |kind, column, row| MouseEvent { kind, column, row };
        let mut click = |column, row| {
            screen.mouse(at(MouseKind::Press, column, row), &doc);
            screen.mouse(at(MouseKind::Release, column, row), &doc)
        };
        assert_eq!(
            click(11, 5),
            MouseOutcome::Click {
                block: Some(0),
                row: 1
            }
        );
        assert_eq!(click(11, 5), MouseOutcome::Copy("bar".to_owned()));
        assert_eq!(
            click(11, 5),
            MouseOutcome::Copy("see foo-bar.rs now".to_owned())
        );
        click(5, 6);
        assert_eq!(click(5, 6), MouseOutcome::Copy("分析仓库".to_owned()));
    }

    #[test]
    fn tab_boxes_user_messages_on_their_blank_rows() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.user("first");
        doc.user("second");
        doc.say(&["reply"]);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        let before = emu.rows_text();
        screen.focus_older(&doc);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        let rows = emu.rows_text();
        assert_eq!(rows[1], before[1]);
        assert!(rows[2].starts_with(" ┏━"), "{rows:?}");
        assert!(rows[3].starts_with(" ┃ second"), "{rows:?}");
        assert!(rows[4].starts_with(" ┗━e edit━"), "{rows:?}");
        assert_eq!(rows[5], before[5]);
        assert_eq!(screen.focused_text(&doc).as_deref(), Some("second"));
        assert_eq!(screen.focused_cut(&doc), Some(1));
        screen.focus_older(&doc);
        assert_eq!(screen.focused_text(&doc).as_deref(), Some("first"));
        screen.focus_older(&doc);
        assert_eq!(screen.focused_text(&doc).as_deref(), Some("first"));
        screen.focus_newer(&doc);
        screen.focus_newer(&doc);
        assert!(!screen.focused());
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert_eq!(emu.rows_text(), before);
    }

    #[test]
    fn an_overlay_is_centred_over_the_dimmed_transcript_and_owns_the_wheel() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.say(&["", "", "", "", "behind the box"]);
        let mut f = frame(&[], &DOCK);
        f.overlay = Some(Overlay {
            rows: vec!["┌──┐".into(), "│> │".into(), "└──┘".into()],
            cursor: Some((1, 2)),
        });
        let bytes = draw(&mut screen, &mut emu, &f, &doc);
        let rows = emu.rows_text();
        assert_eq!(
            &rows[1..4],
            &[
                "             ┌──┐",
                "             │> │",
                "             └──┘"
            ]
        );
        assert_eq!(rows[5], "behind the box");
        assert_eq!((emu.cy, emu.cx), (2, 15));
        assert!(String::from_utf8_lossy(&bytes).contains("\x1b[2m"));
        let wheel = MouseEvent {
            kind: MouseKind::WheelDown,
            column: 0,
            row: 0,
        };
        assert_eq!(screen.mouse(wheel, &doc), MouseOutcome::Overlay(1));
    }

    #[test]
    fn an_overlay_stays_in_place_over_emoji_with_legacy_terminal_widths() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.say(&[
            "🇯🇵 0123456789ABC right",
            "👍🏽 0123456789ABC right",
            "👨‍👩‍👧‍👦 0123456789ABC right",
            "unchanged",
            "behind the box",
        ]);
        let mut f = frame(&[], &DOCK);
        draw(&mut screen, &mut emu, &f, &doc);
        let before = emu.rows_text();
        f.overlay = Some(Overlay {
            rows: vec!["┌──┐".into(), "│> │".into(), "└──┘".into()],
            cursor: Some((1, 2)),
        });
        draw(&mut screen, &mut emu, &f, &doc);
        for (y, border) in [(1, "┌──┐"), (2, "│> │"), (3, "└──┘")] {
            assert_eq!(emu.screen[y][13..17].iter().collect::<String>(), border);
            assert_eq!(emu.screen[y][17..22].iter().collect::<String>(), "right");
        }
        assert_eq!((emu.cy, emu.cx), (2, 15));
        assert_eq!(emu.row(4), "unchanged");
        assert_eq!(emu.row(5), "behind the box");
        assert!(draw(&mut screen, &mut emu, &f, &doc).is_empty());
        f.overlay.as_mut().unwrap().rows[1] = "│\x1b[7m> \x1b[0m│".into();
        let bytes = draw(&mut screen, &mut emu, &f, &doc);
        assert!(!bytes.windows(ERASE_LINE.len()).any(|s| s == ERASE_LINE));
        assert_eq!(
            emu.screen[2][13..22].iter().collect::<String>(),
            "│> │right"
        );
        doc.blocks[0].1[1] = "👍🏽 0123456789ABC newer".into();
        doc.revision += 1;
        draw(&mut screen, &mut emu, &f, &doc);
        assert_eq!(
            emu.screen[2][13..22].iter().collect::<String>(),
            "│> │newer"
        );
        f.overlay = None;
        draw(&mut screen, &mut emu, &f, &doc);
        let mut expected = before;
        expected[2] = expected[2].replace("right", "newer");
        assert_eq!(emu.rows_text(), expected);
    }

    fn wheel_steps(down: usize, gap_ms: u64, reverse: bool) {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        doc.say(&["row"; 256]);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        screen.scroll_to_top();
        let mut now = Instant::now();
        let mut step = |kind, gap, expected| {
            now += Duration::from_millis(gap);
            let event = MouseEvent {
                kind,
                column: 2,
                row: 1,
            };
            assert_eq!(screen.mouse_at(event, &doc, now), MouseOutcome::Redraw);
            assert_eq!(screen.top(), expected, "{kind:?} after {gap}ms");
        };
        for row in 1..=down {
            step(MouseKind::WheelDown, gap_ms, row);
        }
        if reverse {
            step(MouseKind::WheelUp, 35, down - 1);
        }
    }

    #[test]
    fn fullscreen_wheel_slow_reports_move_twelve_rows() {
        wheel_steps(12, 120, false);
    }

    #[test]
    fn fullscreen_wheel_fast_reports_move_twenty_rows() {
        wheel_steps(20, 35, false);
    }

    #[test]
    fn fullscreen_wheel_reverses_by_one_row() {
        wheel_steps(10, 10, true);
    }

    #[test]
    fn fullscreen_wheel_three_simultaneous_reports_move_three_rows() {
        wheel_steps(3, 0, false);
    }

    #[test]
    fn a_dock_that_grows_or_shrinks_keeps_the_transcript_on_it() {
        let tall = ["panel", "panel", "> x", "status"];
        for blocks in [1, 4] {
            let (mut screen, mut emu) = setup();
            let mut doc = Doc::new();
            for n in 0..blocks {
                doc.say(&[&format!("line {n}")]);
            }
            let last = format!("line {}", blocks - 1);
            for dock in [&DOCK[..], &tall, &DOCK] {
                draw(&mut screen, &mut emu, &frame(&[], dock), &doc);
                let rows = emu.rows_text();
                let above = rows[SIZE.1 as usize - dock.len() - 1]
                    .trim_end_matches(|c: char| c == ' ' || "│┃".contains(c));
                assert_eq!(above, last, "{blocks} blocks, dock {}", dock.len());
            }
        }
    }

    #[test]
    fn a_relayout_that_shortens_the_transcript_fills_the_view_again() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        for n in 0..6 {
            let rows: Vec<String> = Vec::from_fn(4, |r| format!("block {n} row {r}"));
            let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
            doc.say(&rows);
        }
        let text = |rows: &[String]| -> Vec<String> {
            rows[..6]
                .iter()
                .map(|row| row.trim_end_matches(|c: char| c == ' ' || "│┃".contains(c)))
                .map(str::to_owned)
                .collect()
        };
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert_eq!(text(&emu.rows_text())[5], "block 5 row 3");
        for block in &mut doc.blocks {
            block.1.truncate(1);
        }
        screen.relayout(SIZE.0);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        let rows = text(&emu.rows_text());
        assert_eq!(
            rows,
            [
                "",
                "block 3 row 0",
                "",
                "block 4 row 0",
                "",
                "block 5 row 0"
            ],
        );
    }

    #[test]
    fn a_click_lands_where_it_was_pressed_unless_the_row_moved_meanwhile() {
        let (mut screen, mut emu) = setup();
        let doc = Doc::new();
        let at = |kind| MouseEvent {
            kind,
            column: 1,
            row: 5,
        };
        draw(&mut screen, &mut emu, &frame(&["· Running ▸"], &DOCK), &doc);
        screen.mouse(at(MouseKind::Press), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Release), &doc),
            MouseOutcome::Click {
                block: None,
                row: 0
            }
        );
        screen.mouse(at(MouseKind::Press), &doc);
        draw(
            &mut screen,
            &mut emu,
            &frame(&["◆ new answer"], &DOCK),
            &doc,
        );
        assert_eq!(
            screen.mouse(at(MouseKind::Release), &doc),
            MouseOutcome::Ignored
        );
    }

    #[test]
    fn a_click_on_a_link_opens_its_target() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        let link = crate::ui::render::osc8::hyperlink("https://a.example/x", "docs");
        doc.say(&[
            &format!("see \x1b[32m{link}\x1b[0m or"),
            "(https://b.example/y).",
        ]);
        doc.headers.insert((Some(0), 1), "header-with-link".into());
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert_eq!(
            screen.mouse(
                MouseEvent {
                    kind: MouseKind::Move,
                    column: 5,
                    row: 4
                },
                &doc
            ),
            MouseOutcome::Ignored
        );
        assert!(draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc).is_empty());
        screen.mouse(
            MouseEvent {
                kind: MouseKind::Move,
                column: 1,
                row: 4,
            },
            &doc,
        );
        let bytes = draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert!(String::from_utf8_lossy(&bytes).contains(&link));
        screen.mouse(
            MouseEvent {
                kind: MouseKind::Press,
                column: 5,
                row: 4,
            },
            &doc,
        );
        assert_eq!(
            screen.mouse(
                MouseEvent {
                    kind: MouseKind::Release,
                    column: 1,
                    row: 4
                },
                &doc
            ),
            MouseOutcome::Redraw
        );
        let mut click = |column, row| {
            let at = |kind| MouseEvent { kind, column, row };
            screen.mouse(at(MouseKind::Press), &doc);
            screen.mouse(at(MouseKind::Release), &doc)
        };
        assert_eq!(
            click(5, 4),
            MouseOutcome::Open("https://a.example/x".into())
        );
        assert_eq!(
            click(1, 4),
            MouseOutcome::Click {
                block: Some(0),
                row: 1
            }
        );
        assert_eq!(
            click(8, 5),
            MouseOutcome::Open("https://b.example/y".into())
        );
    }

    #[test]
    fn dragging_the_scrollbar_thumb_moves_the_view_with_the_pointer() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        for i in 0..10 {
            doc.say(&[&format!("row {i}")]);
        }
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        let bar = SIZE.0 - 1;
        let at = |kind, column, row| MouseEvent { kind, column, row };
        assert!(emu.row(5).ends_with('┃'));
        assert_eq!(
            screen.mouse(at(MouseKind::Press, bar, 5), &doc),
            MouseOutcome::Redraw
        );
        assert_eq!(screen.top(), 14, "grabbing does not move the view");
        screen.mouse(at(MouseKind::Drag, bar, 0), &doc);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert_eq!(screen.top(), 0);
        assert!(emu.row(1).starts_with("row 0"), "{:?}", emu.rows_text());
        screen.mouse(at(MouseKind::Drag, 10, 3), &doc);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert_eq!(screen.top(), 7, "{:?}", emu.rows_text());
        assert!(!screen.selecting());
        screen.mouse(at(MouseKind::Drag, bar, 7), &doc);
        assert!(screen.pinned.is_none());
        screen.mouse(at(MouseKind::Release, bar, 7), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Drag, bar, 0), &doc),
            MouseOutcome::Ignored,
            "the release ends the drag"
        );
        assert!(screen.pinned.is_none());
    }

    #[test]
    fn a_track_press_centres_the_thumb_and_a_lost_release_ends_the_drag() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        for i in 0..10 {
            doc.say(&[&format!("row {i}")]);
        }
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        let bar = SIZE.0 - 1;
        let at = |kind, column, row| MouseEvent { kind, column, row };
        screen.mouse(at(MouseKind::Press, bar, 0), &doc);
        assert_eq!(screen.top(), 0, "the first track row is the top");
        screen.mouse(at(MouseKind::Release, bar, 0), &doc);
        screen.mouse(at(MouseKind::Press, bar, 1), &doc);
        assert_eq!(screen.top(), 0, "a press on the thumb holds it");
        screen.mouse(at(MouseKind::Move, 5, 1), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Drag, bar, 5), &doc),
            MouseOutcome::Ignored
        );
        assert_eq!(screen.top(), 0);
        screen.mouse(at(MouseKind::Press, bar, 1), &doc);
        assert_eq!(
            screen.mouse(at(MouseKind::Move, bar, 1), &doc),
            MouseOutcome::Ignored
        );
        assert_eq!(
            screen.mouse(at(MouseKind::Drag, bar, 5), &doc),
            MouseOutcome::Ignored
        );
        let mut short = Doc::new();
        short.say(&["only"]);
        let (mut screen, mut emu) = setup();
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &short);
        screen.mouse(at(MouseKind::Press, bar, 5), &short);
        assert_eq!(screen.thumb_drag, None);
    }

    #[test]
    fn a_partly_covered_thumb_moves_only_as_far_as_the_pointer() {
        let (mut screen, mut emu) = setup();
        let mut doc = Doc::new();
        for i in 0..1_000 {
            doc.say(&[&format!("row {i}")]);
        }
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        screen.scroll(-994);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert_eq!(screen.top(), 1000);
        let bar = SIZE.0 - 1;
        let at = |kind, column, row| MouseEvent { kind, column, row };
        let thumb_on = |emu: &Emu, row: usize| emu.row(row).ends_with('┃');
        assert!(thumb_on(&emu, 2) && thumb_on(&emu, 3) && !thumb_on(&emu, 4));
        screen.mouse(at(MouseKind::Press, bar, 2), &doc);
        screen.mouse(at(MouseKind::Drag, bar - 3, 2), &doc);
        assert_eq!(screen.top(), 1000, "a sideways drag never scrolls");
        screen.mouse(at(MouseKind::Drag, bar, 3), &doc);
        draw(&mut screen, &mut emu, &frame(&[], &DOCK), &doc);
        assert_eq!(screen.top(), 1399, "one row of track");
        assert!(!thumb_on(&emu, 2) && thumb_on(&emu, 3) && thumb_on(&emu, 4));
        screen.mouse(at(MouseKind::Drag, bar, 2), &doc);
        assert_eq!(screen.top(), 1000, "back to the grab row, back to its view");
        screen.mouse(at(MouseKind::Drag, bar, 0), &doc);
        assert_eq!(screen.top(), 0);
    }

    #[test]
    fn scrollbar_thumb_tracks_the_view_in_eighths() {
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        let plain = |bar: Vec<String>| -> String { bar.iter().map(|c| strip_escapes(c)).collect() };
        assert!(scrollbar(4, 4, 0, &palette).is_none());
        assert_eq!(plain(scrollbar(4, 8, 0, &palette).unwrap()), "┃┃││");
        assert_eq!(plain(scrollbar(4, 8, 4, &palette).unwrap()), "││┃┃");
        assert_eq!(plain(scrollbar(4, 8, 1, &palette).unwrap()), "┃┃┃│");
    }

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    struct EdgeCell {
        ch: char,
        fg: Option<String>,
        has_bg: bool,
        faint: bool,
    }

    fn apply_sgr(params: &str, style: &mut EdgeCell) {
        let nums: Vec<usize> = if params.is_empty() {
            vec![0]
        } else {
            params.split(';').map(|p| p.parse().unwrap_or(0)).collect()
        };
        let mut k = 0;
        while k < nums.len() {
            match nums[k] {
                0 => *style = EdgeCell::default(),
                2 => style.faint = true,
                22 => style.faint = false,
                7 | 40..=47 | 100..=107 => style.has_bg = true,
                27 | 49 => style.has_bg = false,
                30..=37 | 90..=97 => style.fg = Some(nums[k].to_string()),
                39 => style.fg = None,
                38 if nums.get(k + 1) == Some(&5) && k + 2 < nums.len() => {
                    style.fg = Some(format!("38;5;{}", nums[k + 2]));
                    k += 2;
                }
                38 if nums.get(k + 1) == Some(&2) && k + 4 < nums.len() => {
                    let (r, g, b) = (nums[k + 2], nums[k + 3], nums[k + 4]);
                    style.fg = Some(format!("38;2;{r};{g};{b}"));
                    k += 4;
                }
                48 if nums.get(k + 1) == Some(&5) && k + 2 < nums.len() => {
                    style.has_bg = true;
                    k += 2;
                }
                48 if nums.get(k + 1) == Some(&2) && k + 4 < nums.len() => {
                    style.has_bg = true;
                    k += 4;
                }
                _ => {}
            }
            k += 1;
        }
    }

    struct EdgeScreen {
        emu: Emu,
        edge: Vec<EdgeCell>,
        style: EdgeCell,
    }

    impl EdgeScreen {
        fn new(size: (u16, u16)) -> Self {
            let (cols, rows) = (size.0 as usize, size.1 as usize);
            let blank = EdgeCell {
                ch: ' ',
                ..EdgeCell::default()
            };
            Self {
                emu: Emu::new(cols, rows),
                edge: vec![blank; rows],
                style: EdgeCell::default(),
            }
        }

        fn feed(&mut self, bytes: &[u8]) {
            let last_col = self.emu.cols - 1;
            let text = String::from_utf8_lossy(bytes);
            let mut rest = text.as_ref();
            while !rest.is_empty() {
                let len = escape_len(rest);
                if len > 0 {
                    let len = if len == 1 {
                        rest.chars().take(2).map(char::len_utf8).sum()
                    } else {
                        len
                    };
                    let seq = &rest[..len];
                    if let Some(csi) = seq.strip_prefix("\x1b[") {
                        if let Some(params) = csi.strip_suffix('m') {
                            apply_sgr(params, &mut self.style);
                        } else if let Some(params) = csi.strip_suffix('K') {
                            let mode: usize = params.parse().unwrap_or(0);
                            if mode != 1 || self.emu.cx == last_col {
                                self.edge[self.emu.cy] = EdgeCell {
                                    ch: ' ',
                                    ..self.style.clone()
                                };
                            }
                        }
                    }
                    self.emu.feed(seq.as_bytes());
                    rest = &rest[len..];
                    continue;
                }
                let ch = rest.chars().next().unwrap();
                let ch_len = ch.len_utf8();
                let before = (self.emu.cy, self.emu.cx, self.emu.wrap_pending);
                self.emu.feed(&rest.as_bytes()[..ch_len]);
                if self.emu.wrap_pending
                    && self.emu.cx == last_col
                    && (self.emu.cy, self.emu.cx, self.emu.wrap_pending) != before
                {
                    self.edge[self.emu.cy] = EdgeCell {
                        ch: self.emu.screen[self.emu.cy][last_col],
                        ..self.style.clone()
                    };
                }
                rest = &rest[ch_len..];
            }
        }
    }

    fn assert_normal_scrollbar(edge: &[EdgeCell], mode: ColorMode, label: &str) {
        assert!(
            edge.iter().all(|cell| !cell.has_bg),
            "{label}: rightmost column must not paint background"
        );
        assert!(
            edge.iter().all(|cell| matches!(cell.ch, '│' | '┃')),
            "{label}: {:?}",
            edge.iter().map(|c| c.ch).collect::<String>()
        );
        assert_eq!(edge[0].ch, '│', "{label}: expected track at top");
        assert_eq!(edge[5].ch, '┃', "{label}: expected thumb at bottom");
        match mode {
            ColorMode::TrueColor => {
                for (y, cell) in edge.iter().enumerate() {
                    assert!(
                        cell.fg.as_deref().is_some_and(|fg| fg.starts_with("38;2;")),
                        "{label} row {y}: expected RGB foreground, got {:?}",
                        cell.fg
                    );
                    assert!(
                        !cell.faint,
                        "{label} row {y}: normal TrueColor scrollbar must not be faint"
                    );
                    let expected = if cell.ch == '│' {
                        &edge[0].fg
                    } else {
                        &edge[5].fg
                    };
                    assert_eq!(&cell.fg, expected, "{label} row {y}: inconsistent fg");
                }
                assert_ne!(
                    edge[0].fg, edge[5].fg,
                    "{label}: track and thumb fg must differ"
                );
            }
            ColorMode::Ansi256 | ColorMode::Ansi16 => {
                for (y, cell) in edge.iter().enumerate() {
                    assert!(
                        cell.fg.is_none(),
                        "{label} row {y}: unexpected fg {:?}",
                        cell.fg
                    );
                    assert_eq!(
                        cell.faint,
                        cell.ch == '│',
                        "{label} row {y}: only low-color track should be faint"
                    );
                }
            }
        }
    }

    #[test]
    fn scrollbar_renders_foreground_thin_lines_without_right_edge_background() {
        let mut doc = Doc::new();
        for i in 0..10 {
            doc.say(&[&format!("\x1b[48;2;230;230;230mrow {i}")]);
        }
        for mode in [ColorMode::TrueColor, ColorMode::Ansi256, ColorMode::Ansi16] {
            for (appearance, bg, ids) in [
                (Appearance::Light, Some("#ffffff"), ["system", "dim-light"]),
                (Appearance::Dark, Some("#1e1e1e"), ["system", "dim-dark"]),
            ] {
                for id in ids {
                    let theme = crate::ui::theme::Theme::named(id, mode, appearance, bg);
                    let mut screen = FullScreen::new(SIZE, false);
                    let bytes = screen.render(&frame(&[], &DOCK), SIZE, &theme.palette, &doc);
                    assert!(screen.pinned.is_none());
                    let mut emu = EdgeScreen::new(SIZE);
                    emu.feed(&bytes);
                    assert_normal_scrollbar(
                        &emu.edge[..6],
                        mode,
                        &format!("{id} {mode:?} {appearance:?}"),
                    );
                }
            }
        }
    }

    #[test]
    fn an_overlay_dims_the_scrollbar_along_with_the_transcript() {
        let mut doc = Doc::new();
        for i in 0..10 {
            doc.say(&[&format!("row {i}               right")]);
        }
        let overlay = Overlay {
            rows: vec!["┌──┐".into(), "│> │".into(), "│  │".into(), "└──┘".into()],
            cursor: Some((1, 2)),
        };
        for (mode, appearance, id, bg) in [
            (
                ColorMode::TrueColor,
                Appearance::Light,
                "system",
                Some("#ffffff"),
            ),
            (
                ColorMode::TrueColor,
                Appearance::Dark,
                "dim-dark",
                Some("#1e1e1e"),
            ),
            (
                ColorMode::Ansi256,
                Appearance::Light,
                "system",
                Some("#ffffff"),
            ),
            (ColorMode::Ansi16, Appearance::Dark, "system", None),
        ] {
            let theme = crate::ui::theme::Theme::named(id, mode, appearance, bg);
            let mut screen = FullScreen::new(SIZE, false);
            let mut emu = EdgeScreen::new(SIZE);
            let mut f = frame(&[], &DOCK);
            let before = screen.render(&f, SIZE, &theme.palette, &doc);
            emu.feed(&before);
            let baseline = emu.edge[..6].to_vec();
            let label = format!("{mode:?} {appearance:?}");
            assert_normal_scrollbar(&baseline, mode, &format!("{label} before"));
            f.overlay = Some(overlay.clone());
            let bytes = screen.render(&f, SIZE, &theme.palette, &doc);
            emu.feed(&bytes);
            let overlaid = emu.edge[..6].to_vec();
            assert!(overlaid[1..5].iter().any(|cell| cell.ch == '│'));
            assert!(overlaid[1..5].iter().any(|cell| cell.ch == '┃'));
            assert_eq!(emu.emu.screen[1][13..17].iter().collect::<String>(), "┌──┐");
            assert_eq!(
                emu.emu.screen[1][20..25].iter().collect::<String>(),
                "right"
            );
            assert!(emu.emu.row(1).starts_with("row 7"));
            for (y, (cell, base)) in overlaid.iter().zip(&baseline).enumerate() {
                assert_eq!(cell.ch, base.ch, "{label} row {y}");
                assert_eq!(cell.fg, base.fg, "{label} row {y} fg");
                assert!(cell.faint, "{label} row {y} faint");
                assert!(!cell.has_bg, "{label} row {y} bg");
            }
            f.overlay = None;
            let after = screen.render(&f, SIZE, &theme.palette, &doc);
            emu.feed(&after);
            assert_normal_scrollbar(&emu.edge[..6], mode, &format!("{label} after"));
            assert_eq!(emu.edge[..6], baseline[..], "{label}");
        }
    }

    #[test]
    fn a_full_width_overlay_hides_the_scrollbar_on_covered_rows() {
        let mut doc = Doc::new();
        for i in 0..10 {
            doc.say(&[&format!("row {i}               right")]);
        }
        let border = format!("+{}+", "-".repeat(SIZE.0 as usize - 2));
        let full_width = Overlay {
            rows: vec![
                border.clone(),
                format!("|{:^28}|", "login url"),
                format!("|{:^28}|", "copy"),
                border,
            ],
            cursor: None,
        };
        for (mode, appearance, id, bg) in [
            (
                ColorMode::TrueColor,
                Appearance::Light,
                "system",
                Some("#ffffff"),
            ),
            (
                ColorMode::TrueColor,
                Appearance::Dark,
                "dim-dark",
                Some("#1e1e1e"),
            ),
            (
                ColorMode::Ansi256,
                Appearance::Light,
                "system",
                Some("#ffffff"),
            ),
            (ColorMode::Ansi16, Appearance::Dark, "system", None),
        ] {
            let theme = crate::ui::theme::Theme::named(id, mode, appearance, bg);
            let mut screen = FullScreen::new(SIZE, false);
            let mut emu = EdgeScreen::new(SIZE);
            let mut f = frame(&[], &DOCK);
            let before = screen.render(&f, SIZE, &theme.palette, &doc);
            emu.feed(&before);
            let baseline = emu.edge[..6].to_vec();
            let label = format!("{mode:?} {appearance:?}");
            assert_normal_scrollbar(&baseline, mode, &format!("{label} before"));
            assert!(baseline[1..5].iter().any(|cell| cell.ch == '│'));
            assert!(baseline[1..5].iter().any(|cell| cell.ch == '┃'));
            f.overlay = Some(full_width.clone());
            let bytes = screen.render(&f, SIZE, &theme.palette, &doc);
            emu.feed(&bytes);
            let output = String::from_utf8(bytes).unwrap();
            let occluded = output
                .split_once("\x1b[2;1H")
                .and_then(|(_, rest)| rest.split_once("\x1b[6;1H"))
                .expect("full-width overlay rows 1..5 painted")
                .0;
            assert!(
                !occluded.contains('│') && !occluded.contains('┃'),
                "{label}: full-width overlay rows must not emit scrollbar: {occluded:?}"
            );
            if mode == ColorMode::TrueColor {
                assert!(
                    !occluded.contains("38;2;"),
                    "{label}: full-width overlay rows must not emit scrollbar RGB: {occluded:?}"
                );
            }
            for (y, expected_row) in (1..5).zip(&full_width.rows) {
                assert_eq!(emu.emu.row(y), *expected_row, "{label} row {y}");
                let expected_ch = expected_row.chars().last().unwrap();
                assert_eq!(
                    emu.edge[y],
                    EdgeCell {
                        ch: expected_ch,
                        fg: None,
                        has_bg: false,
                        faint: false,
                    },
                    "{label} row {y} rightmost cell belongs to overlay"
                );
            }
            for y in [0, 5] {
                assert_eq!(emu.edge[y].ch, baseline[y].ch, "{label} row {y}");
                assert_eq!(emu.edge[y].fg, baseline[y].fg, "{label} row {y} fg");
                assert!(emu.edge[y].faint, "{label} row {y} faint");
                assert!(!emu.edge[y].has_bg, "{label} row {y} bg");
            }
            f.overlay = None;
            let after = screen.render(&f, SIZE, &theme.palette, &doc);
            emu.feed(&after);
            assert_normal_scrollbar(&emu.edge[..6], mode, &format!("{label} after"));
            assert_eq!(emu.edge[..6], baseline[..], "{label}");
        }
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            if n == 0 { 0 } else { self.next() % n }
        }
        fn rows(&mut self, most: u64, width: u16) -> Vec<String> {
            (0..self.below(most + 1))
                .map(|n| {
                    format!(
                        "{n}{}",
                        "y".repeat(self.below(u64::from(width) * 2 + 2) as usize)
                    )
                })
                .collect()
        }
    }

    #[test]
    fn random_documents_frames_and_input_at_any_size_never_panic() {
        let palette = terminal_palette(ColorMode::TrueColor, Appearance::Dark);
        let seeds: u64 = std::env::var("DIM_STRESS_SEEDS")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(300);
        for seed in 1..=seeds {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut size = (1 + rng.below(90) as u16, 1 + rng.below(40) as u16);
            let mut screen = FullScreen::new(size, rng.below(2) == 0);
            let mut doc = Doc::new();
            for _ in 0..40 {
                if rng.below(8) == 0 {
                    size = (1 + rng.below(90) as u16, 1 + rng.below(40) as u16);
                }
                match rng.below(14) {
                    0 => doc.user(&"u".repeat(rng.below(200) as usize)),
                    1 => {
                        let rows = rng.rows(3 * u64::from(size.1), size.0);
                        doc.blocks.push((false, rows));
                    }
                    2 if !doc.blocks.is_empty() => {
                        let drop = 1 + rng.below(doc.blocks.len() as u64) as usize;
                        doc.blocks.drain(..drop);
                        doc.dropped += drop;
                    }
                    3 => screen.scroll(rng.below(200) as isize - 100),
                    4 => screen.page(rng.below(2) == 0),
                    5 => screen.scroll_to_top(),
                    6 => screen.follow(),
                    7 => screen.focus_older(&doc),
                    8 => screen.focus_newer(&doc),
                    9 => {
                        let kinds = [
                            MouseKind::Press,
                            MouseKind::Drag,
                            MouseKind::Move,
                            MouseKind::Release,
                            MouseKind::WheelUp,
                            MouseKind::WheelDown,
                        ];
                        let event = MouseEvent {
                            kind: kinds[rng.below(kinds.len() as u64) as usize],
                            column: rng.below(u64::from(size.0) + 3) as u16,
                            row: rng.below(u64::from(size.1) + 3) as u16,
                        };
                        screen.mouse(event, &doc);
                    }
                    10 => screen.relayout(1 + rng.below(90) as u16),
                    _ => {
                        let mut live = rng.rows(u64::from(size.1) + 5, size.0);
                        let dock = rng.below(live.len() as u64 + 2) as usize;
                        if live.is_empty() {
                            live.push(String::new());
                        }
                        let overlay = (rng.below(4) == 0).then(|| Overlay {
                            rows: rng.rows(u64::from(size.1) + 4, size.0),
                            cursor: (rng.below(2) == 0).then(|| {
                                (
                                    rng.below(50) as u16,
                                    rng.below(u64::from(size.0) + 3) as u16,
                                )
                            }),
                        });
                        let cursor = (rng.below(3) > 0).then(|| {
                            (
                                rng.below(live.len() as u64 + 2) as u16,
                                rng.below(u64::from(size.0) + 2) as u16,
                            )
                        });
                        let frame = Frame {
                            live,
                            cursor,
                            dock,
                            anchor: dock,
                            overlay,
                            ..Frame::default()
                        };
                        screen.render(&frame, size, &palette, &doc);
                    }
                }
                let _ = screen.focused_text(&doc);
            }
            screen.leave();
        }
    }
}
