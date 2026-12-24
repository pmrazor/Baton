//! Selecting text.

use alacritty_terminal::{
    grid::Dimensions,
    index::{Boundary, Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::{cell::LineLength, viewport_to_point},
};

use crate::{Cell, Emulator};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    /// Character by character (drag).
    Simple,
    /// Whole words (double click).
    Word,
    /// Whole lines, following wrapped ones (triple click).
    Line,
    /// A rectangle (alt-drag).
    Block,
}

impl Emulator {
    /// `right_half`: the pointer is on the right half of the cell.
    pub fn select_start(&mut self, kind: SelectionKind, at: Cell, right_half: bool) {
        let ty = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
            SelectionKind::Block => SelectionType::Block,
        };
        let side = if right_half { Side::Right } else { Side::Left };
        self.term.selection = Some(Selection::new(ty, self.cell_to_point(at), side));
    }

    pub fn select_to(&mut self, at: Cell, right_half: bool) {
        let point = self.cell_to_point(at);
        let side = if right_half { Side::Right } else { Side::Left };
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, side);
        }
    }

    pub fn select_all(&mut self) {
        let top = self.term.topmost_line();
        let last_non_empty = (top.0..=self.term.bottommost_line().0)
            .rev()
            .map(Line)
            .find(|&line| self.term.grid()[line].line_length() > Column(0));
        let Some(end_line) = last_non_empty else {
            self.term.selection = None;
            return;
        };
        let mut selection = Selection::new(SelectionType::Simple, Point::new(top, Column(0)), Side::Left);
        selection.update(Point::new(end_line, self.term.last_column()), Side::Right);
        self.term.selection = Some(selection);
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    /// `None` when nothing is selected. Wrapped lines are joined and trailing blanks dropped.
    pub fn selected_text(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.is_empty())
    }

    fn cell_to_point(&self, at: Cell) -> Point {
        let row = at.row.min(self.term.screen_lines().saturating_sub(1));
        let col = at.col.min(self.term.columns().saturating_sub(1));
        viewport_to_point(self.term.grid().display_offset(), Point::new(row, Column(col)))
            .grid_clamp(&self.term, Boundary::Grid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_word_line_and_block_selections() {
        let mut term = Emulator::new(12, 5);
        term.feed("hello world\r\n");
        term.feed("안녕 세상!\r\n");
        term.feed("1234567890abcd");

        // Simple selection.
        term.select_start(SelectionKind::Simple, Cell { row: 0, col: 0 }, false);
        term.select_to(Cell { row: 0, col: 4 }, true);
        assert_eq!(term.selected_text().as_deref(), Some("hello"));

        // Word selection (ASCII and Korean).
        term.select_start(SelectionKind::Word, Cell { row: 0, col: 7 }, false);
        assert_eq!(term.selected_text().as_deref(), Some("world"));
        term.select_start(SelectionKind::Word, Cell { row: 1, col: 1 }, false);
        assert_eq!(term.selected_text().as_deref(), Some("안녕"));

        // Line selection follows wrapped line (row 2 wraps onto row 3).
        term.select_start(SelectionKind::Line, Cell { row: 2, col: 2 }, false);
        assert_eq!(term.selected_text().as_deref(), Some("1234567890abcd\n"));

        // Block selection includes whole wide char when its spacer falls inside the range.
        term.select_start(SelectionKind::Block, Cell { row: 0, col: 1 }, false);
        term.select_to(Cell { row: 2, col: 3 }, true);
        assert_eq!(term.selected_text().as_deref(), Some("ell\n안녕\n234"));
    }

    #[test]
    fn empty_clear_and_select_all() {
        let mut term = Emulator::new(10, 4);
        assert_eq!(term.selected_text(), None);
        term.select_all();
        assert_eq!(term.selected_text(), None);

        term.feed("abc\r\ndef");
        // Click without dragging is empty.
        term.select_start(SelectionKind::Simple, Cell { row: 0, col: 0 }, false);
        assert_eq!(term.selected_text(), None);
        // Right half of col 0 to left half of col 1 is empty.
        term.select_to(Cell { row: 0, col: 1 }, true);
        term.select_start(SelectionKind::Simple, Cell { row: 0, col: 0 }, true);
        term.select_to(Cell { row: 0, col: 1 }, false);
        assert_eq!(term.selected_text(), None);
        // Drag over empty space returns None.
        term.select_start(SelectionKind::Simple, Cell { row: 3, col: 0 }, false);
        term.select_to(Cell { row: 3, col: 5 }, true);
        assert_eq!(term.selected_text(), None);

        term.select_all();
        assert_eq!(term.selected_text().as_deref(), Some("abc\ndef"));
        term.clear_selection();
        assert_eq!(term.selected_text(), None);

        // Includes scrollback.
        for i in 0..6 {
            term.feed(&format!("\r\nL{i}"));
        }
        term.select_all();
        assert_eq!(term.selected_text().as_deref(), Some("abc\ndef\nL0\nL1\nL2\nL3\nL4\nL5"));
    }

    #[test]
    fn selection_tracks_scroll_and_clamps_bounds() {
        let mut term = Emulator::new(20, 3);
        term.feed("line0\r\nline1\r\nline2");
        term.select_start(SelectionKind::Simple, Cell { row: 1, col: 0 }, false);
        term.select_to(Cell { row: 1, col: 4 }, true);
        assert_eq!(term.selected_text().as_deref(), Some("line1"));

        // New output scrolls line1 up into scrollback; selection stays on line1.
        term.feed("\r\nline3\r\nline4");
        assert_eq!(term.selected_text().as_deref(), Some("line1"));

        // Scrolling the view keeps selection on line1.
        term.scroll(2);
        assert_eq!(term.selected_text().as_deref(), Some("line1"));

        // Selecting while scrolled up grabs the visible history text.
        term.select_start(SelectionKind::Simple, Cell { row: 0, col: 0 }, false);
        term.select_to(Cell { row: 0, col: 4 }, true);
        assert_eq!(term.selected_text().as_deref(), Some("line0"));

        // Out-of-bounds cell clamps safely without panicking.
        term.scroll_to_bottom();
        term.select_start(SelectionKind::Simple, Cell { row: 999, col: 0 }, false);
        term.select_to(Cell { row: 999, col: 999 }, true);
        assert_eq!(term.selected_text().as_deref(), Some("line4"));
    }
}
