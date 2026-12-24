//! Drawing of a terminal's cells: shapes characters one cell at a time, so that no ligature or
//! fallback font can shift the grid, keeps what it shaped, and draws lines and blocks itself.

use std::{collections::HashMap, rc::Rc};

use baton_term::{CellStyle, Colour, Cursor, CursorShape, Frame, Run, Underline};
use gpui::*;

use crate::theme::TerminalColours;

pub const FONT_SIZE: Pixels = px(13.);
/// Times the font's own height, like xterm's `lineHeight`.
const LINE_HEIGHT: f32 = 1.2;
/// Shaped characters kept before starting over (only CJK text or emoji get anywhere near).
const MAX_CLUSTERS: usize = 20_000;

/// Sizes of the grid. Everything is a whole number of device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub cell: Size<Pixels>,
    /// From the top of a cell.
    baseline: Pixels,
    x_height: Pixels,
    scale: f32,
}

impl Metrics {
    pub fn new(font: &Font, window: &Window) -> Self {
        let text = window.text_system();
        let (id, scale) = (text.resolve_font(font), window.scale_factor());
        let snap = |value: Pixels| px((f32::from(value) * scale).round().max(1.) / scale);
        let width = text.ch_advance(id, FONT_SIZE).ok().filter(|width| *width > px(1.)).unwrap_or(px(8.));
        // `descent` is negative in some font backends.
        let natural = text.ascent(id, FONT_SIZE) + text.descent(id, FONT_SIZE).abs();
        let height = snap((natural * LINE_HEIGHT).max(FONT_SIZE));
        Self {
            cell: size(snap(width), height),
            baseline: snap((height - natural) / 2. + text.ascent(id, FONT_SIZE)),
            x_height: text.x_height(id, FONT_SIZE),
            scale,
        }
    }

    pub fn area(&self, origin: Point<Pixels>, row: usize, col: usize, cols: usize) -> Bounds<Pixels> {
        let at = origin + point(self.cell.width * col as f32, self.cell.height * row as f32);
        Bounds::new(at, size(self.cell.width * cols as f32, self.cell.height))
    }

    /// The thinnest line that is one pixel wide on a normal screen.
    fn stroke(&self) -> Pixels {
        px(self.scale.round().max(1.) / self.scale)
    }
}

struct Glyph {
    font: FontId,
    id: GlyphId,
    offset: Point<Pixels>,
    emoji: bool,
}

enum Ink {
    Glyphs(Rc<[Glyph]>),
    /// Drawn by us, see [`shape_of`].
    Shape(char),
}

struct Mark {
    col: usize,
    wide: bool,
    colour: Hsla,
    ink: Ink,
}

struct Rule {
    col: usize,
    cols: usize,
    underline: Underline,
    underline_colour: Hsla,
    strikethrough: Option<Hsla>,
}

/// One row, ready to draw.
#[derive(Default)]
pub struct Row {
    fills: Vec<(usize, usize, Hsla)>,
    marks: Vec<Mark>,
    rules: Vec<Rule>,
}

/// How far apart a character without a bold face is drawn twice.
const BOLD_SHIFT: Pixels = px(0.5);

pub struct Painter {
    font: Font,
    pub metrics: Metrics,
    pub colours: TerminalColours,
    pub frame: Frame,
    pub rows: Vec<Rc<Row>>,
    /// Shaped characters: regular, bold, italic, bold italic; each narrow and wide.
    clusters: [HashMap<String, Rc<[Glyph]>>; 8],
}

impl Painter {
    pub fn new(font: Font, metrics: Metrics, colours: TerminalColours) -> Self {
        Self { font, metrics, colours, frame: Frame::default(), rows: Vec::new(), clusters: Default::default() }
    }

    /// Takes over what is on screen now; rows that stayed the same are not shaped again.
    pub fn update(&mut self, frame: Frame, window: &Window) {
        self.rows.truncate(frame.rows.len());
        for (index, runs) in frame.rows.iter().enumerate() {
            if index < self.rows.len() && self.frame.rows.get(index) == Some(runs) {
                continue;
            }
            let row = Rc::new(self.shape(runs, window));
            match self.rows.get_mut(index) {
                Some(old) => *old = row,
                None => self.rows.push(row),
            }
        }
        self.frame = frame;
    }

    pub fn shape(&mut self, runs: &[Run], window: &Window) -> Row {
        let mut row = Row::default();
        for run in runs {
            let style = &run.style;
            let colour = self.text_colour(style);
            if style.bg != Colour::Background {
                row.fills.push((run.col, run.cols, self.colour(style.bg)));
            }
            if style.underline != Underline::None || style.strikethrough {
                row.rules.push(Rule {
                    col: run.col,
                    cols: run.cols,
                    underline: style.underline,
                    underline_colour: style.underline_colour.map_or(colour, |c| self.colour(c)),
                    strikethrough: style.strikethrough.then_some(colour),
                });
            }
            let step = if run.wide { 2 } else { 1 };
            for (index, cluster) in clusters(&run.text, run.cols / step).into_iter().enumerate() {
                let first = cluster.chars().next().unwrap_or(' ');
                if first == ' ' && cluster.len() == 1 {
                    continue;
                }
                let ink = if is_drawn(first) { Ink::Shape(first) } else { Ink::Glyphs(self.glyphs(cluster, run.wide, style, window)) };
                row.marks.push(Mark { col: run.col + index * step, wide: run.wide, colour, ink });
            }
        }
        row
    }

    fn glyphs(&mut self, cluster: &str, wide: bool, style: &CellStyle, window: &Window) -> Rc<[Glyph]> {
        let slot = usize::from(style.bold) + 2 * usize::from(style.italic) + 4 * usize::from(wide);
        if let Some(glyphs) = self.clusters[slot].get(cluster) {
            return glyphs.clone();
        }
        let mut font = self.font.clone();
        // D2Coding has no bold face: its characters are drawn twice, a little apart.
        let mut doubled = None;
        if style.bold {
            let regular = window.text_system().resolve_font(&font);
            font = font.bold();
            doubled = Some(regular).filter(|regular| window.text_system().resolve_font(&font) == *regular);
        }
        if style.italic {
            font = font.italic();
        }
        let run = TextRun { len: cluster.len(), font, ..TextRun::default() };
        let line = window.text_system().layout_line(cluster, FONT_SIZE, &[run], None);
        // Characters of a fallback font are rarely as wide as the cells they are given.
        let space = self.metrics.cell.width * if wide { 2. } else { 1. } - line.width;
        let shift = if wide || space > px(1.) { space / 2. } else { px(0.) };
        let glyphs: Rc<[Glyph]> = line
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|glyph| (run.font_id, glyph)))
            .flat_map(|(font, glyph)| {
                let drawn = move |by| Glyph { font, id: glyph.id, offset: glyph.position + point(shift + by, px(0.)), emoji: glyph.is_emoji };
                let again = doubled == Some(font) && !glyph.is_emoji;
                std::iter::once(drawn(px(0.))).chain(again.then(|| drawn(BOLD_SHIFT)))
            })
            .collect();
        if self.clusters[slot].len() >= MAX_CLUSTERS {
            self.clusters[slot].clear();
        }
        self.clusters[slot].insert(cluster.to_owned(), glyphs.clone());
        glyphs
    }

    fn colour(&self, colour: Colour) -> Hsla {
        let c = &self.colours;
        match colour {
            Colour::Foreground => c.foreground.into(),
            Colour::Background => c.background.into(),
            Colour::Ansi(index) => c.ansi[usize::from(index) % 16].into(),
            Colour::Rgb(hex) => rgb(hex).into(),
        }
    }

    fn text_colour(&self, style: &CellStyle) -> Hsla {
        let colour = self.colour(match style.fg {
            // As in xterm; without it bold black is hard to see.
            Colour::Ansi(index @ 0..8) if style.bold => Colour::Ansi(index + 8),
            colour => colour,
        });
        // Mixed, not transparent: overlapping parts of a drawn line would show.
        if style.dim { colour.blend(self.colour(style.bg).opacity(0.5)) } else { colour }
    }

    /// Backgrounds, selection, text. `link`: cells to underline, `(row, first, end)`.
    pub fn paint(&self, origin: Point<Pixels>, link: &[(usize, usize, usize)], window: &mut Window) {
        let m = self.metrics;
        // Things in one layer must not overlap; that spares GPUI from sorting out thousands of glyphs.
        window.paint_layer(|window| {
            for (y, row) in self.rows.iter().enumerate() {
                for &(col, cols, colour) in &row.fills {
                    window.paint_quad(fill(m.area(origin, y, col, cols), colour));
                }
            }
        });
        window.paint_layer(|window| {
            for &(y, first, end) in &self.frame.selection {
                window.paint_quad(fill(m.area(origin, y, first, end - first), self.colours.selection));
            }
        });
        window.paint_layer(|window| {
            for (y, row) in self.rows.iter().enumerate() {
                self.paint_row(row, m.area(origin, y, 0, 0).origin, window);
            }
            for &(y, first, end) in link {
                let area = m.area(origin, y, first, end - first);
                self.paint_line(area, self.underline_top(1.), self.colours.foreground.into(), window);
            }
        });
    }

    /// Text and lines of one row whose first cell is at `origin`.
    fn paint_row(&self, row: &Row, origin: Point<Pixels>, window: &mut Window) {
        for mark in &row.marks {
            self.paint_mark(mark, mark.colour, origin, window);
        }
        for rule in &row.rules {
            let area = self.metrics.area(origin, 0, rule.col, rule.cols);
            let stroke = self.metrics.stroke();
            match rule.underline {
                Underline::None => {}
                Underline::Single => self.paint_line(area, self.underline_top(1.), rule.underline_colour, window),
                Underline::Double => {
                    let top = self.underline_top(3.);
                    self.paint_line(area, top, rule.underline_colour, window);
                    self.paint_line(area, top + stroke * 2., rule.underline_colour, window);
                }
                Underline::Curly => {
                    let style = UnderlineStyle { thickness: stroke, color: Some(rule.underline_colour), wavy: true };
                    window.paint_underline(area.origin + point(px(0.), self.underline_top(3.)), area.size.width, &style);
                }
            }
            if let Some(colour) = rule.strikethrough {
                self.paint_line(area, self.metrics.baseline - self.metrics.x_height / 2., colour, window);
            }
        }
    }

    /// Where an underline of so many strokes starts, below the text but inside the cell.
    fn underline_top(&self, strokes: f32) -> Pixels {
        let m = &self.metrics;
        (m.baseline + m.stroke() * 2.).min(m.cell.height - m.stroke() * strokes)
    }

    fn paint_line(&self, area: Bounds<Pixels>, top: Pixels, colour: Hsla, window: &mut Window) {
        let top = window.pixel_snap(area.top() + top);
        window.paint_quad(fill(Bounds::new(point(area.left(), top), size(area.size.width, self.metrics.stroke())), colour));
    }

    fn paint_mark(&self, mark: &Mark, colour: Hsla, origin: Point<Pixels>, window: &mut Window) {
        let area = self.metrics.area(origin, 0, mark.col, if mark.wide { 2 } else { 1 });
        match &mark.ink {
            Ink::Glyphs(glyphs) => {
                for glyph in glyphs.iter() {
                    let at = area.origin + point(px(0.), self.metrics.baseline) + glyph.offset;
                    // An unpaintable glyph is left out, as in GPUI's own text.
                    let _ = if glyph.emoji {
                        window.paint_emoji(at, glyph.font, glyph.id, FONT_SIZE)
                    } else {
                        window.paint_glyph(at, glyph.font, glyph.id, FONT_SIZE, colour)
                    };
                }
            }
            Ink::Shape(c) => paint_shape(*c, area, self.metrics.scale, colour, window),
        }
    }

    pub fn paint_cursor(&self, cursor: Cursor, focused: bool, origin: Point<Pixels>, window: &mut Window) {
        let m = self.metrics;
        let area = m.area(origin, cursor.at.row, cursor.at.col, if cursor.wide { 2 } else { 1 });
        let colour: Hsla = self.colours.foreground.into();
        let thick = m.stroke() * 2.;
        window.paint_layer(|window| {
            let part = match cursor.shape {
                _ if !focused => return window.paint_quad(outline(area, colour, BorderStyle::Solid)),
                CursorShape::Block => area,
                CursorShape::Bar => Bounds::new(area.origin, size(thick, area.size.height)),
                CursorShape::Underline => Bounds::new(area.bottom_left() - point(px(0.), thick), size(area.size.width, thick)),
            };
            window.paint_quad(fill(part, colour));
        });
        if focused && cursor.shape == CursorShape::Block {
            let marks = self.rows.get(cursor.at.row).map_or(&[][..], |row| &row.marks);
            if let Ok(index) = marks.binary_search_by_key(&cursor.at.col, |mark| mark.col) {
                let origin = m.area(origin, cursor.at.row, 0, 0).origin;
                window.paint_layer(|window| self.paint_mark(&marks[index], self.colours.background.into(), origin, window));
            }
        }
    }

    /// Text over the cells, such as what the IME is composing.
    pub fn paint_over(&self, row: &Row, cols: usize, at: Point<Pixels>, window: &mut Window) {
        window.paint_layer(|window| window.paint_quad(fill(self.metrics.area(at, 0, 0, cols), self.colours.background)));
        window.paint_layer(|window| self.paint_row(row, at, window));
    }
}

/// Splits a run's text into what belongs to each of its cells.
fn clusters(text: &str, cells: usize) -> Vec<&str> {
    if text.len() == cells {
        // ASCII, the usual case.
        return (0..cells).filter_map(|at| text.get(at..at + 1)).collect();
    }
    let count = text.chars().count();
    let mut extra = count.saturating_sub(cells);
    let mut starts = Vec::with_capacity(cells + 1);
    for (left, (at, c)) in (1..=count).rev().zip(text.char_indices()) {
        // The last characters must be extra ones if they weren't recognized as such.
        if !starts.is_empty() && extra > 0 && (is_combining(c) || left <= extra && starts.len() >= cells) {
            extra -= 1;
        } else {
            starts.push(at);
        }
    }
    starts.push(text.len());
    starts.windows(2).map(|pair| &text[pair[0]..pair[1]]).collect()
}

/// Characters that add to the one before. Needed only for text that is known to have some.
pub fn is_combining(c: char) -> bool {
    matches!(u32::from(c),
        0x300..=0x36f | 0x483..=0x489 | 0x591..=0x5c7 | 0x610..=0x61a | 0x64b..=0x65f | 0x670 | 0x6d6..=0x6ed
        | 0x711 | 0x730..=0x74a | 0x7a6..=0x7b0 | 0x7eb..=0x7f3 | 0x816..=0x82d | 0x859..=0x85b | 0x8d3..=0x903
        | 0x93a..=0x93c | 0x93e..=0x94f | 0x951..=0x957 | 0x962..=0x963 | 0x981..=0x983 | 0x9bc..=0x9cd
        | 0xa01..=0xa03 | 0xa3c..=0xa51 | 0xa81..=0xa83 | 0xabc..=0xacd | 0xb01..=0xb03 | 0xb3c..=0xb57
        | 0xb82 | 0xbbe..=0xbcd | 0xc00..=0xc04 | 0xc3e..=0xc56 | 0xc81..=0xc83 | 0xcbc..=0xcd6
        | 0xd00..=0xd03 | 0xd3b..=0xd4d | 0xd81..=0xd83 | 0xdca..=0xddf | 0xe31 | 0xe34..=0xe3a | 0xe47..=0xe4e
        | 0xeb1 | 0xeb4..=0xebc | 0xec8..=0xecd | 0xf18..=0xf19 | 0xf35 | 0xf37 | 0xf39 | 0xf71..=0xf84 | 0xf8d..=0xfbc
        | 0x102b..=0x103e | 0x1056..=0x1059 | 0x135d..=0x135f | 0x1712..=0x1714 | 0x17b4..=0x17d3 | 0x180b..=0x180f
        // Vowels and final consonants of decomposed Hangul (file names on macOS).
        | 0x1160..=0x11ff | 0xd7b0..=0xd7ff
        | 0x1ab0..=0x1aff | 0x1b00..=0x1b04 | 0x1b34..=0x1b44 | 0x1dc0..=0x1dff | 0x200b..=0x200f | 0x202a..=0x202e
        | 0x2060..=0x2064 | 0x20d0..=0x20f0 | 0x302a..=0x302f | 0x3099..=0x309a | 0xa66f..=0xa67d | 0xa69e..=0xa69f
        | 0xa6f0..=0xa6f1 | 0xa802 | 0xa806 | 0xa80b | 0xa823..=0xa827 | 0xa8e0..=0xa8f1 | 0xfe00..=0xfe0f
        | 0xfe20..=0xfe2f | 0xfeff | 0x1f3fb..=0x1f3ff | 0xe0001..=0xe01ef)
}

/// Columns a character takes. For text being composed; the grid knows the width of its own cells.
pub fn columns(c: char) -> usize {
    match u32::from(c) {
        _ if is_combining(c) => 0,
        0x1100..=0x115f | 0x2e80..=0x303e | 0x3041..=0xa4cf | 0xa960..=0xa97f | 0xac00..=0xd7a3 | 0xf900..=0xfaff
        | 0xfe30..=0xfe6f | 0xff01..=0xff60 | 0xffe0..=0xffe6 | 0x1f300..=0x1f64f | 0x1f680..=0x1f6ff | 0x1f900..=0x1faff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

/// Text as runs of the given style from column 0 on, and the columns it takes.
pub fn runs_of(text: &str, style: CellStyle) -> (Vec<Run>, usize) {
    let (mut runs, mut col) = (Vec::<Run>::new(), 0);
    for c in text.chars() {
        let cols = columns(c);
        match runs.last_mut() {
            Some(run) if cols == 0 || run.wide == (cols == 2) => {
                run.text.push(c);
                run.cols += cols;
            }
            _ => runs.push(Run { col, cols: cols.max(1), wide: cols == 2, text: c.into(), style }),
        }
        col = runs.last().map_or(0, |run| run.col + run.cols);
    }
    (runs, col)
}

/// A filled rectangle in device pixels from the cell's top left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Part {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    alpha: f32,
}

#[derive(Debug, PartialEq)]
enum Shape {
    Parts(Vec<Part>),
    /// A rounded corner whose ends point to the right (or left) and down (or up).
    Corner { right: bool, down: bool },
}

/// Lines and blocks except the diagonals, which the font draws.
fn is_drawn(c: char) -> bool {
    matches!(c, '\u{2500}'..='\u{259f}') && !matches!(c, '╱' | '╲' | '╳')
}

fn paint_shape(c: char, area: Bounds<Pixels>, scale: f32, colour: Hsla, window: &mut Window) {
    let device = |value: Pixels| (f32::from(value) * scale).round() as i32;
    let logical = |value: i32| px(value as f32 / scale);
    let (w, h) = (device(area.size.width), device(area.size.height));
    match shape_of(c, w, h) {
        Shape::Parts(parts) => {
            for part in parts {
                let at = area.origin + point(logical(part.x), logical(part.y));
                window.paint_quad(fill(Bounds::new(at, size(logical(part.w), logical(part.h))), colour.opacity(part.alpha)));
            }
        }
        Shape::Corner { right, down } => {
            // One corner of a rounded frame; the rest of the frame is outside the cell.
            let t = light(w);
            let (x, y) = (middle(w, t), middle(h, t));
            let radius = (if right { w - x } else { x + t }).min(if down { h - y } else { y + t });
            let left = if right { x } else { x + t - 2 * w };
            let top = if down { y } else { y + t - 2 * h };
            let frame = Bounds::new(area.origin + point(logical(left), logical(top)), size(logical(2 * w), logical(2 * h)));
            window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
                window.paint_quad(quad(frame, logical(radius), transparent_black(), logical(t), colour, BorderStyle::Solid));
            });
        }
    }
}

/// Thickness of a light line.
fn light(w: i32) -> i32 {
    ((w as f32 / 8.).round() as i32).max(1)
}

/// Where a line of thickness `t` starts so that it is in the middle.
fn middle(length: i32, t: i32) -> i32 {
    (length - t) / 2
}

/// Lines from the middle up, right, down and left: 1 light, 2 heavy, 3 double. From U+250C on.
const CORNERS_TO_CROSS: &[u8; 256] = b"\
01100210012002200011001200210022110012002100220010011002200120021110121021101120212022101220222010111012201110212021201210222022\
01110112021102120121012202210222110111021201120221012102220122021111111212111212211111212121211222111122122122121222212222212222";
/// From U+2550 on.
const DOUBLES: &[u8; 116] = b"03033030031001300330001300310033130031003300100330013003131031303330101330313033031301310333130331013303131331313333";
/// From U+2574 on.
const HALVES: &[u8; 48] = b"000110000100001000022000020000200201102001022010";

fn arms(table: &[u8], index: usize) -> [u8; 4] {
    std::array::from_fn(|arm| table[index * 4 + arm] - b'0')
}

fn shape_of(c: char, w: i32, h: i32) -> Shape {
    let code = u32::from(c) as usize;
    let dashes = |count: i32, thick: bool, vertical: bool| {
        let t = if thick { heavy(w) } else { light(w) };
        let length = if vertical { h } else { w };
        let gap = (length / count / 3).max(1);
        let parts = (0..count).map(|n| {
            let (from, to) = (length * n / count + gap / 2, length * (n + 1) / count - (gap - gap / 2));
            let to = to.max(from + 1);
            if vertical {
                Part { x: middle(w, t), y: from, w: t, h: to - from, alpha: 1. }
            } else {
                Part { x: from, y: middle(h, t), w: to - from, h: t, alpha: 1. }
            }
        });
        Shape::Parts(parts.collect())
    };
    match code {
        0x2500 => lines([0, 1, 0, 1], w, h),
        0x2501 => lines([0, 2, 0, 2], w, h),
        0x2502 => lines([1, 0, 1, 0], w, h),
        0x2503 => lines([2, 0, 2, 0], w, h),
        0x2504..=0x250b => dashes(if code < 0x2508 { 3 } else { 4 }, code % 2 == 1, code & 2 != 0),
        0x250c..=0x254b => lines(arms(CORNERS_TO_CROSS, code - 0x250c), w, h),
        0x254c..=0x254f => dashes(2, code % 2 == 1, code & 2 != 0),
        0x2550..=0x256c => lines(arms(DOUBLES, code - 0x2550), w, h),
        0x256d..=0x2570 => Shape::Corner { right: matches!(c, '╭' | '╰'), down: matches!(c, '╭' | '╮') },
        0x2574..=0x257f => lines(arms(HALVES, code - 0x2574), w, h),
        _ => Shape::Parts(blocks(code, w, h)),
    }
}

fn heavy(w: i32) -> i32 {
    light(w) + light(w).max(2)
}

/// Lines from the middle to the edges; `arms` as in [`CORNERS_TO_CROSS`].
fn lines(arms: [u8; 4], w: i32, h: i32) -> Shape {
    let t = light(w);
    // How far the lines of a double one are from the middle.
    let apart = (t * 3 + 1) / 2;
    let thickness = |arm: u8| if arm == 2 { heavy(w) } else { t };
    let mut parts = Vec::new();
    for (arm, &weight) in arms.iter().enumerate().filter(|(_, weight)| **weight > 0) {
        let vertical = arm % 2 == 0;
        let forward = arm == 1 || arm == 2;
        // The arms crossing this one: the one towards the top or left, and its opposite.
        let (before, after) = if vertical { (arms[3], arms[1]) } else { (arms[0], arms[2]) };
        let opposite = arms[(arm + 2) % 4];
        let (length, breadth) = if vertical { (h, w) } else { (w, h) };
        // Lines as their distance from the middle, and where they start, outward along the arm.
        let across: &[(i32, i32)] = &match weight {
            3 => {
                let start = |inner: u8, outer: u8| if inner == 3 { apart } else if outer == 3 { -apart } else { 0 };
                [(-apart, start(before, after)), (apart, start(after, before))]
            }
            _ => {
                let start = match (before == 3, after == 3) {
                    (true, true) if opposite == 0 || opposite == 3 => apart,
                    (false, false) | (true, true) => 0,
                    _ => -apart,
                };
                [(0, start); 2]
            }
        }[..if weight == 3 { 2 } else { 1 }];
        let t = thickness(weight);
        // Reaches over the crossing lines, so that corners are filled.
        let crossing = if before == 3 || after == 3 || weight == 3 { light(w) } else { thickness(before.max(after)) };
        for &(offset, start) in across {
            let (side, from) = (middle(breadth, t) + offset, middle(length, crossing));
            let (from, to) = if forward { (from + start, length) } else { (0, from + crossing - start) };
            let (from, to) = (from.max(0), to.min(length));
            parts.push(if vertical {
                Part { x: side, y: from, w: t, h: to - from, alpha: 1. }
            } else {
                Part { x: from, y: side, w: to - from, h: t, alpha: 1. }
            });
        }
    }
    Shape::Parts(parts)
}

/// Block elements, U+2580–259F.
fn blocks(code: usize, w: i32, h: i32) -> Vec<Part> {
    let part = |x: i32, y: i32, right: i32, bottom: i32| Part { x, y, w: right - x, h: bottom - y, alpha: 1. };
    let eighth = |length: i32, n: usize| ((length * n as i32) as f32 / 8.).round() as i32;
    let (half_w, half_h) = (eighth(w, 4), eighth(h, 4));
    match code {
        0x2580 => vec![part(0, 0, w, half_h)],
        0x2581..=0x2588 => vec![part(0, eighth(h, 0x2588 - code).min(h - 1), w, h)],
        0x2589..=0x258f => vec![part(0, 0, eighth(w, 0x2590 - code).max(1), h)],
        0x2590 => vec![part(half_w, 0, w, h)],
        0x2591..=0x2593 => vec![Part { alpha: (code - 0x2590) as f32 / 4., ..part(0, 0, w, h) }],
        0x2594 => vec![part(0, 0, w, eighth(h, 1).max(1))],
        0x2595 => vec![part(eighth(w, 7).min(w - 1), 0, w, h)],
        _ => {
            // Quarters: 1 upper left, 2 upper right, 4 lower left, 8 lower right.
            const QUARTERS: [u8; 10] = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14];
            let quarters = QUARTERS.get(code.wrapping_sub(0x2596)).copied().unwrap_or(0);
            [part(0, 0, half_w, half_h), part(half_w, 0, w, half_h), part(0, half_h, half_w, h), part(half_w, half_h, w, h)]
                .into_iter()
                .enumerate()
                .filter_map(|(bit, part)| (quarters & (1 << bit) != 0).then_some(part))
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;

    /// Whether a pixel is inked.
    fn inked(c: char, w: i32, h: i32, x: i32, y: i32) -> bool {
        let Shape::Parts(parts) = shape_of(c, w, h) else { panic!("{c} is a corner") };
        parts.iter().any(|p| (p.x..p.x + p.w).contains(&x) && (p.y..p.y + p.h).contains(&y))
    }

    #[test]
    fn lines_reach_the_edges_they_point_to() {
        for (w, h) in [(8, 18), (16, 36), (17, 37), (12, 27)] {
            for c in ('\u{2500}'..='\u{2503}').chain('\u{250c}'..='\u{254b}').chain('\u{2550}'..='\u{256c}').chain('\u{2574}'..='\u{257f}') {
                let edge = |x: Option<i32>, y: Option<i32>| match (x, y) {
                    (Some(x), _) => (0..h).filter(|&y| inked(c, w, h, x, y)).collect::<Vec<_>>(),
                    (_, y) => (0..w).filter(|&x| inked(c, w, h, x, y.unwrap())).collect(),
                };
                let edges = [edge(None, Some(0)), edge(Some(w - 1), None), edge(None, Some(h - 1)), edge(Some(0), None)];
                let code = u32::from(c) as usize;
                let arms = match code {
                    0x2500..=0x2503 => [[0, 1, 0, 1], [0, 2, 0, 2], [1, 0, 1, 0], [2, 0, 2, 0]][code - 0x2500],
                    0x250c..=0x254b => arms(CORNERS_TO_CROSS, code - 0x250c),
                    0x2550..=0x256c => arms(DOUBLES, code - 0x2550),
                    _ => arms(HALVES, code - 0x2574),
                };
                for (arm, inked) in arms.iter().zip(&edges) {
                    let expected = [0, light(w), heavy(w), 2 * light(w)][usize::from(*arm)];
                    assert_eq!(inked.len(), expected as usize, "{c} at {w}x{h}");
                }
                let Shape::Parts(parts) = shape_of(c, w, h) else { unreachable!() };
                assert!(parts.iter().all(|p| p.w > 0 && p.h > 0 && p.x >= 0 && p.y >= 0 && p.x + p.w <= w && p.y + p.h <= h), "{c}");
            }
        }
    }

    #[test]
    fn known_shapes() {
        assert_eq!(arms(CORNERS_TO_CROSS, '┼' as usize - 0x250c), [1, 1, 1, 1]);
        assert_eq!(arms(CORNERS_TO_CROSS, '┡' as usize - 0x250c), [2, 2, 1, 0]);
        assert_eq!(arms(DOUBLES, '╔' as usize - 0x2550), [0, 3, 3, 0]);
        assert_eq!(arms(DOUBLES, '╪' as usize - 0x2550), [1, 3, 1, 3]);
        assert_eq!(shape_of('╰', 16, 36), Shape::Corner { right: true, down: false });
        // The middle of a double cross stays empty, that of a single one doesn't.
        assert!(!inked('╬', 16, 36, 8, 18) && inked('┼', 16, 36, 8, 18));
        assert_eq!(blocks(0x2588, 16, 36), [Part { x: 0, y: 0, w: 16, h: 36, alpha: 1. }]);
        assert_eq!(blocks(0x258c, 16, 36), [Part { x: 0, y: 0, w: 8, h: 36, alpha: 1. }]);
        assert_eq!(blocks(0x259f, 16, 36).len(), 3);
        // Halves of odd cells still meet.
        assert_eq!(blocks(0x2580, 17, 37)[0].h, blocks(0x2584, 17, 37)[0].y);
        assert!(('\u{2500}'..='\u{259f}').filter(|c| is_drawn(*c)).all(|c| shape_of(c, 16, 36) != Shape::Parts(vec![])));
    }

    #[test]
    fn combining_characters_stay_with_their_cell() {
        assert_eq!(clusters("abc", 3), ["a", "b", "c"]);
        assert_eq!(clusters("한글", 2), ["한", "글"]);
        assert_eq!(clusters("e\u{301}x", 2), ["e\u{301}", "x"]);
        assert_eq!(clusters("\u{1112}\u{1161}\u{11ab}글", 2), ["\u{1112}\u{1161}\u{11ab}", "글"]);
        // One we don't know.
        assert_eq!(clusters("ab\u{10a0f}", 2), ["a", "b\u{10a0f}"]);
    }

    #[test]
    fn composed_text_is_split_by_width() {
        let (runs, cols) = runs_of("a한ㄱ!", CellStyle::default());
        let split: Vec<_> = runs.iter().map(|run| (run.col, run.cols, run.wide, run.text.as_str())).collect();
        assert_eq!(split, [(0, 1, false, "a"), (1, 4, true, "한ㄱ"), (5, 1, false, "!")]);
        assert_eq!(cols, 6);
    }
}
