//! How tall the rows of a conversation are, for its scrollbar.
//!
//! The list below the transcript only knows rows it has laid out, and gives its scrollbar no way to be
//! told more: `MessageScrollerState` takes one height for all rows and keeps its `ListState` private.
//! So the transcript has a scrollbar of its own ([`ChatHeights`] is its handle) that goes by a table of
//! heights: estimated from the content first, replaced by the real one whenever a row is drawn.
//! The list itself still places the rows, so an estimate never moves what is in view.

use std::{
    cell::RefCell,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use baton_model::ChatItem;
use gpui::{Bounds, Font, ListOffset, Pixels, Point, SharedString, Size, Window, point, px, size};
use gpui_component::scroll::ScrollbarHandle;

use crate::chat_rows::Row;

/// Main-thread time one round of reading texts may take.
const BUDGET: Duration = Duration::from_millis(1);
/// Space above every row but the first and the steps of a process.
const ROW_GAP: f32 = 14.;
/// Text narrower than this fits on one line in any pane.
const ALWAYS_FITS: f32 = 160.;

// ---- the text of a font ----

/// Width of a character by its first UTF-8 byte (in em), and whether a line may break at it. Bytes that
/// continue a character count for nothing, so a text's width is a sum over its bytes.
type Widths = [(f32, f32); 256];

fn widths(advance: impl Fn(char) -> f32) -> Widths {
    let (narrow, symbol, hangul) = (advance('é'), advance('…'), advance('가'));
    std::array::from_fn(|byte| match byte {
        0x20 => (advance(' '), 1.),
        0x21..0x7f => (advance(byte as u8 as char), 0.),
        0xc2..=0xdf => (narrow, 0.),
        0xe2 => (symbol, 0.),
        0xe1 | 0xe3..=0xef => (hangul, 1.),
        // Emoji come from the system's font.
        0xf0..=0xf4 => (1.25, 1.),
        _ => (0., 0.),
    })
}

/// What the look of the app adds to the estimates.
pub struct Look {
    /// The interface font as is, and in markdown, where `*` and `` ` `` are marks.
    plain: Widths,
    marked: Widths,
    mono: Widths,
    /// Line height of text that sets none, relative to its size.
    leading: f32,
    /// `rem` in px; the gap between paragraphs follows it.
    rem: f32,
}

impl Look {
    fn new(leading: f32, rem: f32, ui: impl Fn(char) -> f32, mono: impl Fn(char) -> f32) -> Self {
        let plain = widths(ui);
        let mut marked = plain;
        marked[b'*' as usize].0 = 0.;
        marked[b'`' as usize].0 = 0.;
        Self { plain, marked, mono: widths(mono), leading, rem }
    }

    fn of(window: &Window, mono: &SharedString) -> Self {
        let style = window.text_style();
        let rem = window.rem_size();
        let size = style.font_size.to_pixels(rem);
        let leading = style.line_height.to_pixels(size.into(), rem) / size;
        let advance = |font: Font| {
            let system = window.text_system().clone();
            let id = system.resolve_font(&font);
            // Characters the font lacks are about as wide as a Hangul syllable.
            move |ch| system.advance(id, px(100.), ch).map_or(0.9, |advance| advance.width.as_f32() / 100.)
        };
        Self::new(leading, rem.as_f32(), advance(style.font()), advance(gpui::font(mono.clone())))
    }

    /// Scales a base pixel size (designed at 14 px rem) to the current rem size.
    fn scale(&self, size: f32) -> f32 {
        size * (self.rem / crate::theme::BASE_FONT_SIZE)
    }

    /// Height of a line of text of this size. Line heights are whole pixels.
    fn text(&self, size: f32) -> f32 {
        (self.scale(size) * self.leading).round()
    }
}

// ---- the shape of a row ----

/// Text that wraps to the pane's width.
#[derive(Debug, PartialEq)]
struct Wrapped {
    /// On one line.
    width: f32,
    /// Its average piece without a line break opportunity.
    piece: f32,
    /// How much narrower than the row the text's column is.
    inset: f32,
    /// The text's share of the row's width.
    share: f32,
    line: f32,
}

impl Wrapped {
    fn height(&self, width: f32) -> f32 {
        lines(self.width, self.piece, width * self.share - self.inset) * self.line
    }
}

/// On average half a piece is left over at the end of every line.
fn lines(width: f32, piece: f32, room: f32) -> f32 {
    let room = room.max(ALWAYS_FITS / 2.);
    if width <= room { 1. } else { (width / (room - (piece / 2.).min(room / 3.))).ceil() }
}

/// A table: columns that fit keep their width, the widest shrink to a common one.
#[derive(Debug, PartialEq)]
struct Table {
    columns: usize,
    /// The width and average piece of every cell's text, row by row.
    cells: Vec<(f32, f32)>,
    inset: f32,
    line: f32,
}

/// Horizontal and vertical padding of a cell.
const CELL: (f32, f32) = (20., 10.);

impl Table {
    fn height(&self, width: f32) -> f32 {
        let mut columns = vec![0f32; self.columns];
        for row in self.cells.chunks(self.columns) {
            for (column, (cell, _)) in columns.iter_mut().zip(row) {
                *column = column.max(cell + CELL.0 + 1.);
            }
        }
        let mut sorted = columns.clone();
        sorted.sort_by(f32::total_cmp);
        let mut room = width - self.inset - 2.;
        let mut widest = f32::INFINITY;
        for (ix, column) in sorted.iter().enumerate() {
            let share = room / (sorted.len() - ix) as f32;
            if *column > share {
                widest = share;
                break;
            }
            room -= column;
        }
        let row_height = |row: &[(f32, f32)]| {
            let cells = row.iter().zip(&columns);
            let lines = cells.map(|((cell, piece), column)| lines(*cell, *piece, column.min(widest) - CELL.0));
            lines.fold(1., f32::max) * self.line + CELL.1 + 1.
        };
        self.cells.chunks(self.columns).map(row_height).sum::<f32>() + 1.
    }
}

/// What a row's height is made of; its height for any width follows from it without the text.
#[derive(Debug, Default, PartialEq)]
pub struct Shape {
    fixed: f32,
    wrapped: Vec<Wrapped>,
    tables: Vec<Table>,
}

impl Shape {
    fn height(&self, width: f32) -> f32 {
        let wrapped = self.wrapped.iter().map(|text| text.height(width)).sum::<f32>();
        self.fixed + wrapped + self.tables.iter().map(|table| table.height(width)).sum::<f32>()
    }

    fn wrap(&mut self, (width, piece): (f32, f32), inset: f32, share: f32, line: f32) {
        // Bold and rounding make a text a little wider than its characters.
        if width + inset < ALWAYS_FITS * share {
            self.fixed += line;
        } else {
            self.wrapped.push(Wrapped { width, piece, inset, share, line });
        }
    }

    /// Text shown as it is, line by line.
    fn plain(&mut self, text: &str, size: f32, line: f32, inset: f32, share: f32, look: &Look) {
        for part in text.split('\n') {
            self.wrap(measure(part, &look.plain, size), inset, share, line);
        }
    }

    /// Markdown as `chat_pane::markdown` shows it: `body` is the base size of its text.
    fn markdown(&mut self, text: &str, body: f32, inset: f32, look: &Look) {
        Markdown::new(self, look.scale(body), inset, look).read(text);
    }
}

/// The width of `text` on one line, and of its average piece between break opportunities.
fn measure(text: &str, widths: &Widths, size: f32) -> (f32, f32) {
    let (mut width, mut breaks) = (0., 1.);
    let mut bytes = text.as_bytes();
    // The address of a link isn't shown.
    let is_marked = widths[b'*' as usize].0 == 0.;
    while let Some((&byte, rest)) = bytes.split_first() {
        let (advance, may_break) = widths[byte as usize];
        width += advance;
        breaks += may_break;
        bytes = rest;
        if byte == b']'
            && is_marked
            && rest.first() == Some(&b'(')
            && let Some(end) = rest.iter().position(|&b| b == b')')
        {
            width -= widths[b'[' as usize].0 + advance;
            bytes = &rest[end + 1..];
        }
    }
    (width * size, width * size / breaks)
}

#[derive(Clone, Copy, PartialEq)]
enum Block {
    Heading(f32),
    Rule,
    Item,
    Other,
}

/// Reads markdown line by line, the way the text view lays its blocks out (`gpui-base`'s `text/node.rs`).
struct Markdown<'a> {
    shape: &'a mut Shape,
    look: &'a Look,
    body: f32,
    line: f32,
    inset: f32,
    /// Between two blocks.
    gap: f32,
    /// The block before; the gap below it is added when another one follows.
    last: Option<Block>,
    /// The paragraph being read: its width, its number of pieces and its inset.
    paragraph: Option<(f32, f32, f32)>,
    /// Indentation of the lists being read.
    lists: Vec<usize>,
    table: Option<Table>,
}

impl<'a> Markdown<'a> {
    fn new(shape: &'a mut Shape, body: f32, inset: f32, look: &'a Look) -> Self {
        let gap = 9. / 14. * look.rem;
        Self { shape, look, body, line: (body * 1.75).round(), inset, gap, last: None, paragraph: None, lists: vec![], table: None }
    }

    fn read(mut self, text: &str) {
        let mut fence: Option<&str> = None;
        for line in text.lines() {
            let trimmed = line.trim_start();
            let indent = line.len() - trimmed.len();
            if let Some(mark) = fence {
                if trimmed.starts_with(mark) && trimmed.trim_end().bytes().all(|b| b == mark.as_bytes()[0]) {
                    fence = None;
                } else {
                    // `.code_block(…)`: 11 px on lines of 19.375 px, padding 14 and 44, border 1.
                    let inset = self.inset + self.list_inset() + 60.;
                    self.shape.wrap(measure(line, &self.look.mono, self.look.scale(11.)), inset, 1., self.look.scale(19.375).round());
                }
                continue;
            }
            let Some(&first) = trimmed.as_bytes().first() else {
                self.end_block();
                continue;
            };
            if indent == 0 && !self.lists.is_empty() && self.paragraph.is_none() && !is_item(trimmed) {
                self.lists.clear();
            }
            match first {
                b'`' | b'~' if trimmed.starts_with("```") || trimmed.starts_with("~~~") => {
                    self.end_block();
                    self.begin(Block::Other);
                    // border (2) + pt (12) + pb (22 scaled).
                    self.shape.fixed += 2. + 12. + self.look.scale(22.);
                    fence = Some(&trimmed[..3]);
                }
                b'#' if heading(trimmed).is_some() => {
                    self.end_block();
                    let (level, title) = heading(trimmed).unwrap_or_default();
                    self.heading(level, title);
                }
                b'|' => self.table_row(trimmed),
                b'-' | b'*' | b'_' if self.paragraph.is_none() && is_rule(trimmed) => {
                    self.end_block();
                    let space = self.body * 1.6;
                    self.begin(Block::Rule);
                    self.shape.fixed += space - self.gap + 1.;
                }
                b'>' => {
                    let quoted = trimmed.trim_start_matches(['>', ' ']);
                    if quoted.is_empty() {
                        self.end_block();
                    } else {
                        self.text(quoted, 15.);
                    }
                }
                _ if is_item(trimmed) => self.item(indent, trimmed),
                _ => self.text(trimmed, 0.),
            }
            // Two spaces or a backslash at the end break the line.
            if self.paragraph.is_some() && (line.ends_with("  ") || line.ends_with('\\')) {
                self.end_line();
            }
        }
        self.end_block();
    }

    /// Room for the gap between the block before and this one.
    fn begin(&mut self, block: Block) {
        let gap = match (self.last, block) {
            (None, _) => 0.,
            (Some(Block::Item), Block::Item) => self.body * 0.25,
            (Some(Block::Heading(size)), Block::Heading(next)) => size * 0.35 + next * 0.25,
            (Some(Block::Heading(size)), _) => size * 0.35,
            (Some(Block::Rule), _) => self.body * 1.6,
            // Blocks of a list item follow each other closely.
            (Some(Block::Item), Block::Other) if !self.lists.is_empty() => 0.,
            _ => self.gap,
        };
        self.shape.fixed += gap;
        self.last = Some(if self.lists.is_empty() { block } else { Block::Item });
    }

    fn list_inset(&self) -> f32 {
        // The marker's column, and an indent for each list around this one.
        if self.lists.is_empty() { 0. } else { 36. + (self.lists.len() - 1) as f32 * self.body * 1.4 }
    }

    fn heading(&mut self, level: usize, title: &str) {
        let (scale, line, above) = match level {
            1 => (2., 1.25, 1.1),
            2 => (1.5, 1.35, 1.6),
            3 => (1.17, 1.35, 1.4),
            4 => (1., 1.35, 1.4),
            5 => (0.83, 1.35, 1.4),
            _ => (0.67, 1.35, 1.4),
        };
        let size = self.body * scale;
        self.lists.clear();
        if matches!(self.last, Some(Block::Item | Block::Other)) {
            self.shape.fixed += (size * above - self.gap).max(0.);
        }
        self.begin(Block::Heading(size));
        self.shape.wrap(measure(title, &self.look.marked, size), self.inset, 1., (size * line).round());
    }

    fn item(&mut self, indent: usize, line: &str) {
        self.end_block();
        while self.lists.last().is_some_and(|&outer| outer > indent) && self.lists.len() > 1 {
            self.lists.pop();
        }
        if self.lists.last().is_none_or(|&outer| indent >= outer + 2) {
            let nested = !self.lists.is_empty();
            self.lists.push(indent);
            if nested {
                // The first item of a list inside another has no gap above it.
                self.shape.fixed -= self.body * 0.25;
            } else if self.last == Some(Block::Item) {
                self.last = Some(Block::Other);
            }
        }
        self.begin(Block::Item);
        let text = line.split_once(' ').map_or("", |(_, text)| text.trim_start());
        self.paragraph = Some((0., 1., self.list_inset()));
        self.add(text);
    }

    fn text(&mut self, line: &str, inset: f32) {
        if self.table.is_some() {
            self.end_block();
        }
        if self.paragraph.is_none() {
            self.begin(Block::Other);
            self.paragraph = Some((0., 1., self.list_inset() + inset));
        }
        self.add(line);
    }

    /// Adds a line to the paragraph; its lines flow together.
    fn add(&mut self, line: &str) {
        let (width, piece) = measure(line, &self.look.marked, self.body);
        if let Some((total, pieces, _)) = &mut self.paragraph {
            *total += width;
            if piece > 0. {
                *pieces += width / piece;
            }
        }
    }

    /// Ends the line of a paragraph that goes on.
    fn end_line(&mut self) {
        if let Some((width, pieces, inset)) = self.paragraph.take() {
            self.shape.wrap((width, width / pieces), self.inset + inset, 1., self.line);
        }
        // Whatever follows of the paragraph has no gap above it.
        self.shape.fixed -= if self.lists.is_empty() { self.gap } else { 0. };
    }

    fn end_block(&mut self) {
        if let Some((width, pieces, inset)) = self.paragraph.take() {
            self.shape.wrap((width, width / pieces), self.inset + inset, 1., self.line);
        }
        self.shape.tables.extend(self.table.take());
    }

    fn table_row(&mut self, line: &str) {
        let inner = line.trim_end().trim_start_matches('|');
        let inner = inner.strip_suffix('|').unwrap_or(inner);
        if self.table.is_none() {
            self.end_block();
            self.begin(Block::Other);
        }
        let inset = self.inset + self.list_inset();
        let columns = inner.split('|').count();
        let table = self.table.get_or_insert(Table { columns, cells: vec![], inset, line: self.line });
        if inner.bytes().all(|b| b"|-: ".contains(&b)) && !table.cells.is_empty() {
            return;
        }
        let cells = inner.split('|').map(|cell| measure(cell.trim(), &self.look.marked, self.body));
        table.cells.extend(cells.chain(std::iter::repeat((0., 0.))).take(table.columns));
    }
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let title = line.trim_start_matches('#');
    let level = line.len() - title.len();
    (level <= 6 && title.starts_with(' ')).then(|| (level, title.trim()))
}

fn is_rule(line: &str) -> bool {
    let mut marks = line.bytes().filter(|b| *b != b' ');
    let first = marks.next();
    let mut count = 1;
    marks.all(|b| Some(b) == first && { count += 1; true }) && count >= 3
}

fn is_item(line: &str) -> bool {
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    match line.len() - rest.len() {
        0 => ["- ", "* ", "+ "].iter().any(|mark| line.starts_with(mark)),
        digits => digits < 10 && (rest.starts_with(". ") || rest.starts_with(") ")),
    }
}

// ---- rows ----

/// What a row's height depends on besides its item.
#[derive(Clone, Copy, Default)]
pub struct RowContext {
    pub first: bool,
    /// The next row is a step of the same process.
    pub before_step: bool,
    /// The user opened the step or summary.
    pub open: bool,
    /// How many tasks the row's card lists.
    pub tasks: usize,
}

/// The shape of a row as `ChatPane::render_row` draws it.
pub fn row_shape(row: Row, item: Option<&ChatItem>, at: RowContext, look: &Look) -> Shape {
    let mut shape = Shape::default();
    if !at.first && !matches!(row, Row::Step(..)) {
        shape.fixed += ROW_GAP;
    }
    match (row, item) {
        (Row::User(_), Some(ChatItem::User { text, tag, attachments, .. })) => {
            shape.fixed += 26.; // the copy button
            if !text.is_empty() {
                shape.fixed += 24.;
                let size = look.scale(15.);
                shape.plain(text, size, (size * 1.6).round(), 32., 0.78, look);
            }
            shape.fixed += tag.as_ref().map_or(0., |_| look.text(12.) + 4.);
            shape.fixed += if attachments.is_empty() { 0. } else { look.text(12.5) + 12. };
        }
        (Row::User(_), Some(ChatItem::Brief { text, attachments, .. })) => {
            shape.fixed += 26. + look.text(12.5) + 4.;
            shape.fixed += if attachments.is_empty() { 0. } else { look.text(12.5) + 16. };
            shape.markdown(text, 14.5, 30., look);
        }
        (Row::Answer(_) | Row::Reply(..), Some(item)) => {
            shape.fixed += 34.; // the copy button
            shape.markdown(item.text().unwrap_or_default(), 15., 0., look);
        }
        (Row::Step(..), Some(item)) => {
            shape.fixed += if at.before_step { 6. } else { 8. };
            step(&mut shape, item, at.open, look);
        }
        (Row::Marker(..), Some(ChatItem::Compaction { summary, .. })) => {
            shape.fixed += look.text(12.5) + 8.;
            if at.open {
                shape.fixed += 30.;
                shape.markdown(summary, 13.5, 30., look);
            }
        }
        (Row::Notice(..), Some(ChatItem::Notice { text, .. })) => {
            shape.fixed += 6.;
            shape.plain(text, look.scale(12.), look.text(12.), 24., 1., look);
        }
        (Row::ProcessHead(_), _) => shape.fixed += look.text(14.) + 6.,
        (Row::Typing(_), _) => shape.fixed += look.text(13.),
        (Row::Tasks(_), _) => shape.fixed += look.text(13.) + 23. + look.scale(76.) * at.tasks as f32,
        (Row::Pending, _) => shape.fixed += 150.,
        _ => {}
    }
    shape
}

fn step(shape: &mut Shape, item: &ChatItem, open: bool, look: &Look) {
    // Behind the line that joins the steps.
    const INSET: f32 = 25.;
    match item {
        ChatItem::Assistant { text, .. } => shape.markdown(text, 13.5, INSET, look),
        ChatItem::Tool { .. } => shape.fixed += look.text(13.) + 4. + if open { 300. } else { 0. },
        ChatItem::Thought { text, .. } => {
            shape.fixed += look.text(14.) + 4.;
            if open {
                shape.fixed += 10.;
                shape.plain(text.trim(), look.scale(13.5), look.text(13.5), INSET * 2., 1., look);
            }
        }
        ChatItem::Plan { entries, .. } => {
            shape.fixed += 34. + look.text(13.) + entries.len() as f32 * (look.text(14.) + 4.);
        }
        _ => {}
    }
}

/// A first idea of a row's height, from no more than the length of its text.
fn guess(row: Row, item: Option<&ChatItem>, width: f32) -> f32 {
    let text = match (row, item) {
        (Row::User(_) | Row::Answer(_) | Row::Reply(..), Some(item)) => item.text(),
        (Row::Step(..), Some(ChatItem::Assistant { text, .. })) => Some(text.as_str()),
        _ => None,
    };
    let Some(text) = text else { return 36. };
    // About 5.5 px a byte in any language, and a third more for gaps, lists and code.
    74. + (text.len() as f32 * 5.5 * 1.35 / width).floor() * 26.
}

// ---- the table ----

#[derive(Clone, Copy, Debug, PartialEq)]
enum Known {
    /// Just added.
    New,
    /// To be estimated from its content.
    Guessed,
    Estimated,
    Measured,
}

struct RowHeight {
    height: f32,
    known: Known,
    /// Kept so that another width costs no reading.
    shape: Option<Shape>,
}

struct HeightTable {
    rows: Vec<RowHeight>,
    /// Every guessed row is before this one.
    guessed_to: usize,
    /// The fonts it was made from, and the look.
    look: Option<(Font, SharedString, Look)>,
    /// Of the text column.
    width: f32,
    /// Above the first and below the last row.
    padding: (f32, f32),
    viewport: Bounds<Pixels>,
    top: ListOffset,
    /// The rows drawn in the last frame.
    drawn: Range<usize>,
    /// The content's height when the thumb was grabbed: the thumb keeps its size while it is dragged.
    grabbed: Option<f32>,
    /// Where the scrollbar was dragged or clicked to, until the list shows it or, while dragging, the
    /// thumb is let go.
    asked: Option<f32>,
    /// `asked` still has to reach the list.
    moved: bool,
    #[cfg(test)]
    costs: Vec<Duration>,
}

/// Thousands of small numbers: added up as `f32` they would be off by pixels.
fn sum(rows: &[RowHeight]) -> f32 {
    rows.iter().map(|row| f64::from(row.height)).sum::<f64>() as f32
}

impl HeightTable {
    fn total(&self) -> f32 {
        self.padding.0 + sum(&self.rows) + self.padding.1
    }

    /// How far the content is scrolled.
    fn position(&self) -> f32 {
        let above = sum(&self.rows[..self.top.item_ix.min(self.rows.len())]);
        let padding = if self.top.item_ix > 0 { self.padding.0 } else { 0. };
        padding + above + self.top.offset_in_item.as_f32()
    }

    fn most(&self, total: f32) -> f32 {
        (total - self.viewport.size.height.as_f32()).max(0.)
    }

    fn row_at(&self, position: f32) -> ListOffset {
        let (position, mut start) = (f64::from(position), 0.);
        for (ix, row) in self.rows.iter().enumerate() {
            let height = f64::from(row.height + if ix == 0 { self.padding.0 } else { 0. });
            if position < start + height {
                return ListOffset { item_ix: ix, offset_in_item: px((position - start) as f32) };
            }
            start += height;
        }
        ListOffset { item_ix: self.rows.len(), offset_in_item: px(0.) }
    }

    /// See [`ChatHeights::estimate`].
    fn estimate<'a>(
        &mut self,
        describe: impl Fn(usize) -> Option<(Row, Option<&'a ChatItem>, RowContext)>,
        started: Instant,
    ) -> bool {
        let Some((.., look)) = &self.look else { return false };
        if self.width <= 0. {
            return false;
        }
        for (ix, row) in self.rows.iter_mut().enumerate().filter(|(_, row)| row.known == Known::New) {
            row.height = describe(ix).map_or(0., |(row, item, _)| guess(row, item, self.width));
            row.known = Known::Guessed;
        }
        while let Some(ix) = self.guessed_to.checked_sub(1) {
            if let Some(row) = self.rows.get_mut(ix).filter(|row| row.known == Known::Guessed) {
                if started.elapsed() > BUDGET {
                    return false;
                }
                if let Some((kind, item, at)) = describe(ix) {
                    let shape = row_shape(kind, item, at, look);
                    row.height = shape.height(self.width);
                    row.shape = Some(shape);
                }
                row.known = Known::Estimated;
            }
            self.guessed_to = ix;
        }
        true
    }

    /// Everything is to be read again.
    fn forget(&mut self) {
        for row in &mut self.rows {
            row.shape = None;
            if row.known != Known::New {
                row.known = Known::Guessed;
            }
        }
        self.guessed_to = self.rows.len();
    }
}

/// Where the user moved the scrollbar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Jump {
    To(ListOffset),
    End,
}

/// The heights of a transcript's rows, and the handle of the scrollbar that goes by them.
#[derive(Clone)]
pub struct ChatHeights(Rc<RefCell<HeightTable>>);

impl ChatHeights {
    pub fn new() -> Self {
        Self(Rc::new(RefCell::new(HeightTable {
            rows: Vec::new(),
            guessed_to: 0,
            look: None,
            width: 0.,
            padding: (0., 0.),
            viewport: Bounds::default(),
            top: ListOffset::default(),
            drawn: 0..0,
            grabbed: None,
            asked: None,
            moved: false,
            #[cfg(test)]
            costs: Vec::new(),
        })))
    }

    /// The transcript's rows in `old` were replaced by `count` others.
    pub fn splice(&self, old: Range<usize>, count: usize) {
        let table = &mut *self.0.borrow_mut();
        let new = || RowHeight { height: 0., known: Known::New, shape: None };
        table.rows.splice(old.clone(), std::iter::repeat_with(new).take(count));
        let moved = |ix: usize| if ix >= old.end { ix - old.len() + count } else { ix.min(old.start) };
        table.drawn = moved(table.drawn.start)..moved(table.drawn.end);
        table.guessed_to = moved(table.guessed_to).max(old.start + count);
    }

    /// The content of a row changed.
    pub fn changed(&self, row: usize) {
        let table = &mut *self.0.borrow_mut();
        let is_drawn = table.drawn.contains(&row);
        let Some(entry) = table.rows.get_mut(row) else { return };
        entry.shape = None;
        // A row in view is measured again with the next frame.
        if !is_drawn && entry.known != Known::New {
            entry.known = Known::Guessed;
            table.guessed_to = table.guessed_to.max(row + 1);
        }
    }

    /// Follows the fonts; the pane's text style is only known while it renders.
    pub fn follow_fonts(&self, window: &Window, mono: &SharedString) {
        let table = &mut *self.0.borrow_mut();
        let font = window.text_style().font();
        let rem = window.rem_size().as_f32();
        if table.look.as_ref().is_none_or(|(ui, code, look)| *ui != font || code != mono || (look.rem - rem).abs() > 0.01) {
            #[cfg(test)]
            let started = Instant::now();
            let look = Look::of(window, mono);
            #[cfg(test)]
            table.costs.push(started.elapsed());
            table.look = Some((font, mono.clone(), look));
            table.forget();
        }
    }

    /// The transcript is about to be laid out with a text column of this width.
    pub fn set_width(&self, width: f32, padding: (f32, f32)) {
        let table = &mut *self.0.borrow_mut();
        table.padding = padding;
        table.drawn = 0..0;
        if (table.width - width).abs() < 0.5 {
            return;
        }
        table.width = width;
        for (ix, row) in table.rows.iter_mut().enumerate() {
            if let Some(shape) = &row.shape {
                row.height = shape.height(width);
                row.known = Known::Estimated;
            } else if row.known != Known::New {
                row.known = Known::Guessed;
                table.guessed_to = table.guessed_to.max(ix + 1);
            }
        }
    }

    /// Reads rows not known yet, the last ones first, for about a millisecond. Returns whether that was all.
    /// `describe` gives a row, its item and what it depends on.
    pub fn estimate<'a>(&self, describe: impl Fn(usize) -> Option<(Row, Option<&'a ChatItem>, RowContext)>) -> bool {
        let table = &mut *self.0.borrow_mut();
        let started = Instant::now();
        let done = table.estimate(describe, started);
        #[cfg(test)]
        table.costs.push(started.elapsed());
        done
    }

    /// A row was drawn. `complete`: with all of its text.
    pub fn measured(&self, row: usize, height: Pixels, complete: bool) {
        let table = &mut *self.0.borrow_mut();
        let Some(entry) = table.rows.get_mut(row) else { return };
        entry.height = height.as_f32();
        entry.known = if complete { Known::Measured } else { Known::Guessed };
        if !complete {
            table.guessed_to = table.guessed_to.max(row + 1);
        }
        let drawn = &mut table.drawn;
        *drawn = if drawn.start == drawn.end { row..row + 1 } else { drawn.start.min(row)..drawn.end.max(row + 1) };
    }

    /// The heights of all rows with the padding, once all have been drawn, and the height of the view.
    #[cfg(test)]
    pub fn drawn_heights(&self) -> (Vec<f32>, f32) {
        let table = self.0.borrow();
        let missed: Vec<_> = table.rows.iter().enumerate().filter(|(_, row)| row.known != Known::Measured).collect();
        let missed: Vec<_> = missed.iter().map(|(ix, row)| (ix, row.known, row.height)).collect();
        assert!(missed.is_empty(), "{} of {}: {:?}", missed.len(), table.rows.len(), &missed[..missed.len().min(9)]);
        let mut heights: Vec<f32> = table.rows.iter().map(|row| row.height).collect();
        heights[0] += table.padding.0;
        *heights.last_mut().unwrap() += table.padding.1;
        (heights, table.viewport.size.height.as_f32())
    }

    #[cfg(test)]
    pub fn heights(&self) -> Vec<f32> {
        self.0.borrow().rows.iter().map(|row| row.height).collect()
    }

    /// Where the row is, from the top of the view, if the list has this at its top.
    #[cfg(test)]
    pub fn top_of(&self, row: usize, top: ListOffset) -> f32 {
        let heights = self.heights();
        let start = |ix: usize| if ix == 0 { 0. } else { self.0.borrow().padding.0 + heights[..ix].iter().sum::<f32>() };
        start(row) - start(top.item_ix) - top.offset_in_item.as_f32()
    }

    /// How long the rounds of estimating took; the first is reading the fonts.
    #[cfg(test)]
    pub fn costs(&self) -> String {
        let costs = &self.0.borrow().costs;
        let longest = costs.iter().max().copied().unwrap_or_default();
        let (count, first, all) = (costs.len(), costs.first(), costs.iter().sum::<Duration>());
        format!("{count} rounds, longest {longest:?}, fonts {first:?}, together {all:?}")
    }

    /// The transcript was laid out.
    pub fn laid_out(&self, viewport: Bounds<Pixels>, top: ListOffset) {
        let table = &mut *self.0.borrow_mut();
        table.viewport = viewport;
        table.top = top;
        if table.grabbed.is_none() && !table.moved {
            table.asked = None;
        }
    }

    /// Where the user moved the scrollbar since the last call.
    pub fn take_jump(&self) -> Option<Jump> {
        let table = &mut *self.0.borrow_mut();
        let asked = table.asked.filter(|_| std::mem::take(&mut table.moved))?;
        let (total, seen) = (table.total(), table.grabbed.unwrap_or_else(|| table.total()));
        let most = table.most(seen);
        if asked >= most - 1. {
            return Some(Jump::End);
        }
        // Heights may have changed since the thumb was grabbed.
        let position = if total == seen { asked } else { asked / most * table.most(total) };
        let to = table.row_at(position);
        Some(if to.item_ix < table.rows.len() { Jump::To(to) } else { Jump::End })
    }
}

impl ScrollbarHandle for ChatHeights {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().viewport
    }

    fn offset(&self) -> Point<Pixels> {
        let table = self.0.borrow();
        point(px(0.), px(-table.asked.unwrap_or_else(|| table.position())))
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        let table = &mut *self.0.borrow_mut();
        table.asked = Some((-offset.y.as_f32()).max(0.));
        table.moved = true;
    }

    fn content_size(&self) -> Size<Pixels> {
        let table = self.0.borrow();
        size(table.viewport.size.width, px(table.grabbed.unwrap_or_else(|| table.total())))
    }

    fn start_drag(&self) {
        let table = &mut *self.0.borrow_mut();
        table.grabbed = Some(table.total());
    }

    fn end_drag(&self) {
        // `take_jump` needs what the last position was relative to.
        let table = &mut *self.0.borrow_mut();
        if let (Some(seen), Some(asked), true) = (table.grabbed.take(), table.asked, table.moved) {
            let total = table.total();
            table.asked = Some(asked / table.most(seen).max(1.) * table.most(total));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Latin letters are half as wide as Hangul; other text has lines of 1.6 its size.
    fn look() -> Look {
        let advance = |ch: char| if ch.is_ascii() { 0.5 } else { 1. };
        Look::new(1.6, 14., advance, advance)
    }

    /// The height of markdown of 15 px in a column of this width.
    fn markdown(text: &str, width: f32) -> f32 {
        let mut shape = Shape::default();
        shape.markdown(text, 15., 0., &look());
        shape.height(width)
    }

    #[test]
    fn hangul_takes_twice_the_lines_of_latin() {
        // 100 characters of 15 and of 7.5 px in lines of 300 px, less what is left over at their ends.
        assert_eq!(markdown(&"가".repeat(100), 300.), 6. * 26.);
        assert_eq!(markdown(&"a b ".repeat(25), 300.), 3. * 26.);
        assert_eq!(markdown(&"가".repeat(100), 2000.), 26.);
        // Marks and the address of a link aren't shown.
        let link = format!("**굵게** [이름](https://example.com/{})", "a".repeat(300));
        assert_eq!(markdown(&link, 300.), 26.);
        // The lines of a paragraph flow together unless they end in two spaces.
        assert_eq!(markdown("하나\n둘", 300.), 26.);
        assert_eq!(markdown("하나  \n둘", 300.), 52.);
    }

    #[test]
    fn blocks_add_their_own_room() {
        let near = |text: &str, expected: f32| {
            let height = markdown(text, 700.);
            assert!((height - expected).abs() < 0.1, "{text}: {height} for {expected}");
        };
        near("", 0.);
        near("하나\n\n\n둘", 26. + 9. + 26.);
        near("```rust\na\n\n# b\n```\n끝", 36. + 3. * 19. + 9. + 26.);
        // Not closed yet, while it streams.
        near("```\na", 36. + 19.);
        near("## 제목\n본문", 30. + 22.5 * 0.35 + 26.);
        near("- 하나\n- 둘\n  - 셋\n\n끝", 26. + (3.75 + 26.) + 26. + 9. + 26.);
        near("하나\n\n---\n\n둘", 26. + 24. + 1. + 24. + 26.);
        near("| a | b |\n|---|---|\n| c | d |", 2. * 37. + 1.);
    }

    #[test]
    fn a_table_wraps_its_widest_column() {
        let table = format!("| 이름 | 설명 |\n|---|---|\n| 줄 | {} |", "가".repeat(60));
        assert_eq!(markdown(&table, 1200.), 2. * 37. + 1.);
        let narrow = markdown(&table, 500.);
        assert_eq!(narrow, 2. * 37. + 2. * 26. + 1.);
    }

    #[test]
    fn rows_by_kind() {
        let item = |value| serde_json::from_value::<ChatItem>(value).unwrap();
        let height = |row, item: &ChatItem, open| {
            let at = RowContext { open, ..RowContext::default() };
            row_shape(row, Some(item), at, &look()).height(700.)
        };
        let user = item(json!({ "kind": "user", "id": "u", "text": "하나\n둘" }));
        assert_eq!(height(Row::User(1), &user, false), 14. + 20. + 2. * 24. + 4. + 26.);
        let answer = item(json!({ "kind": "assistant", "id": "a", "text": "답" }));
        assert_eq!(height(Row::Answer(1), &answer, false), 14. + 26. + 34.);
        assert_eq!(height(Row::Reply(1, 2), &answer, false), height(Row::Answer(1), &answer, false));
        assert_eq!(guess(Row::Reply(1, 2), Some(&answer), 700.), guess(Row::Answer(1), Some(&answer), 700.));
        let thought = item(json!({ "kind": "thought", "id": "t", "text": "생각\n둘" }));
        assert_eq!(height(Row::Step(1, 1), &thought, false), 8. + 22. + 4.);
        assert_eq!(height(Row::Step(1, 1), &thought, true), 8. + 26. + 10. + 2. * 22.);
    }

    #[test]
    fn rows_are_estimated_once_and_follow_the_width() {
        let item = serde_json::from_value(json!({ "kind": "assistant", "id": "a", "text": "가".repeat(200) })).unwrap();
        let heights = ChatHeights::new();
        heights.0.borrow_mut().look = Some((gpui::font("a"), "b".into(), look()));
        heights.splice(0..0, 3);
        heights.set_width(700., (10., 10.));
        let read = std::cell::Cell::new(0);
        let estimate = || {
            heights.estimate(|ix| {
                read.set(read.get() + 1);
                Some((Row::Answer(ix), Some(&item), RowContext::default()))
            })
        };
        assert!(estimate());
        let one = heights.heights()[0];
        assert_eq!(heights.heights(), [one; 3]);
        assert_eq!(heights.content_size().height, px(one * 3. + 20.));
        let count = read.get();
        assert!(estimate());
        assert_eq!(read.get(), count);

        // A real height counts until the width changes.
        heights.measured(1, px(500.), true);
        assert_eq!(heights.heights(), [one, 500., one]);
        heights.set_width(350., (10., 10.));
        let narrow = heights.heights();
        assert!(narrow[1] > one && narrow == [narrow[1]; 3]);
        assert_eq!(read.get(), count);
        // Rows around replaced ones keep what is known.
        heights.splice(1..2, 2);
        assert!(estimate());
        assert_eq!(heights.heights(), [narrow[1]; 4]);
    }
}
