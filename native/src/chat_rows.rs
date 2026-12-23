//! Which rows a conversation is shown as. Pure logic.
//!
//! Every turn is flattened into rows (message, process header, one row per step, answer, …), so an
//! expanded "작업 과정" with hundreds of tool calls stays virtualised too.

use std::ops::Range;

use baton_model::Turn;

/// A row's turn, and the transcript item it shows where a turn has several of its kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    User(usize),
    Marker(usize, usize),
    ProcessHead(usize),
    Step(usize, usize),
    Answer(usize),
    Notice(usize, usize),
}

impl Row {
    pub fn turn(self) -> usize {
        match self {
            Self::User(t) | Self::ProcessHead(t) | Self::Answer(t) => t,
            Self::Marker(t, _) | Self::Step(t, _) | Self::Notice(t, _) => t,
        }
    }
}

/// `running`: the agent is working on this turn. `open`: its steps are listed.
pub fn turn_rows(ix: usize, turn: &Turn, running: bool, open: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    rows.extend(turn.user.map(|_| Row::User(ix)));
    rows.extend(turn.markers.iter().map(|&item| Row::Marker(ix, item)));
    // A running turn shows that something happens even before its first step.
    if !turn.process.is_empty() || (running && turn.answer.is_none()) {
        rows.push(Row::ProcessHead(ix));
        if open {
            rows.extend(turn.process.iter().map(|&item| Row::Step(ix, item)));
        }
    }
    rows.extend(turn.answer.map(|_| Row::Answer(ix)));
    rows.extend(turn.notices.iter().map(|&item| Row::Notice(ix, item)));
    rows
}

/// The rows of `old` to replace and how many of `new` go there. Unchanged rows around them keep their
/// measured height, and the list its scroll position.
pub fn difference(old: &[Row], new: &[Row]) -> Option<(Range<usize>, Range<usize>)> {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (old, new) = (head..old.len() - tail, head..new.len() - tail);
    (!old.is_empty() || !new.is_empty()).then_some((old, new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_turn_has_a_header_before_its_first_step() {
        let mut turn = Turn { user: Some(0), ..Turn::default() };
        assert_eq!(turn_rows(0, &turn, false, false), [Row::User(0)]);
        assert_eq!(turn_rows(0, &turn, true, true), [Row::User(0), Row::ProcessHead(0)]);
        turn.answer = Some(1);
        assert_eq!(turn_rows(0, &turn, true, true), [Row::User(0), Row::Answer(0)]);
    }

    #[test]
    fn only_the_rows_that_differ_are_replaced() {
        let old = [Row::User(0), Row::ProcessHead(0), Row::Step(0, 1), Row::Notice(0, 3)];
        let new = [Row::User(0), Row::ProcessHead(0), Row::Step(0, 1), Row::Step(0, 2), Row::Notice(0, 3)];
        assert_eq!(difference(&old, &new), Some((3..3, 3..4)));
        assert_eq!(difference(&new, &old), Some((3..4, 3..3)));
        assert_eq!(difference(&old, &old), None);
        assert_eq!(difference(&[], &old), Some((0..0, 0..4)));
    }
}
