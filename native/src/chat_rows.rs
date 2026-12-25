//! Which rows a conversation is shown as. Pure logic.
//!
//! Every turn is flattened into rows (message, process header, one row per step, answer, …), so an
//! expanded "작업 과정" with hundreds of tool calls stays virtualised too.

use std::{collections::HashMap, ops::Range};

use baton_model::{ChatItem, TaskInfo, Turn};

/// A row's turn, and the transcript item it shows where a turn has several of its kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    User(usize),
    Marker(usize, usize),
    Reply(usize, usize),
    ProcessHead(usize),
    Step(usize, usize),
    /// The card of the tasks a lead handed out in this turn.
    Tasks(usize),
    Answer(usize),
    Notice(usize, usize),
    /// "응답 중…": the agent works and has nothing to show yet.
    Typing(usize),
    /// The permission requests and questions that wait, at the end of the transcript.
    Pending,
}

impl Row {
    pub fn turn(self) -> usize {
        match self {
            Self::User(t) | Self::ProcessHead(t) | Self::Tasks(t) | Self::Answer(t) => t,
            Self::Marker(t, _) | Self::Reply(t, _) | Self::Step(t, _) | Self::Notice(t, _) => t,
            Self::Typing(t) => t,
            // After every turn.
            Self::Pending => usize::MAX,
        }
    }
}

/// The ids of the tasks each turn shows: those its message started. A task of no listed turn goes to
/// the last one.
pub fn tasks_by_turn(turns: &[Turn], items: &[ChatItem], tasks: &[TaskInfo]) -> Vec<Vec<String>> {
    let mut grouped = vec![Vec::new(); turns.len()];
    let Some(last) = turns.len().checked_sub(1).filter(|_| !tasks.is_empty()) else { return grouped };
    let messages = turns.iter().enumerate().filter_map(|(ix, turn)| Some((turn.user_item(items)?.id()?, ix)));
    let messages: HashMap<&str, usize> = messages.collect();
    for task in tasks {
        let turn = task.turn_id.as_deref().and_then(|id| messages.get(id).copied());
        grouped[turn.unwrap_or(last)].push(task.id.clone());
    }
    grouped
}

/// `running`: the agent is working on this turn. `open`: its steps are listed. `tasks`: it has a task card.
/// `waiting`: a permission prompt or non-late question blocks this turn.
pub fn turn_rows(ix: usize, turn: &Turn, running: bool, open: bool, tasks: bool, waiting: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    rows.extend(turn.user.map(|_| Row::User(ix)));
    rows.extend(turn.markers.iter().map(|&item| Row::Marker(ix, item)));
    rows.extend(turn.replies.iter().map(|&item| Row::Reply(ix, item)));
    if !turn.process.is_empty() {
        rows.push(Row::ProcessHead(ix));
        if open {
            rows.extend(turn.process.iter().map(|&item| Row::Step(ix, item)));
        }
    }
    // A notice sits where it happened: those before the answer (an answered question, say) come before it.
    let before = |item: &usize| turn.answer.is_none_or(|answer| *item < answer);
    rows.extend(turn.notices.iter().filter(|item| before(item)).map(|&item| Row::Notice(ix, item)));
    rows.extend(tasks.then_some(Row::Tasks(ix)));
    rows.extend(turn.answer.map(|_| Row::Answer(ix)));
    rows.extend(turn.notices.iter().filter(|item| !before(item)).map(|&item| Row::Notice(ix, item)));
    // A running turn shows that something happens even before its first step, unless a card waits.
    rows.extend((running && !waiting && turn.process.is_empty() && turn.answer.is_none()).then_some(Row::Typing(ix)));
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
    fn a_running_turn_says_it_is_answering_until_it_has_something_to_show() {
        let mut turn = Turn { user: Some(0), ..Turn::default() };
        assert_eq!(turn_rows(0, &turn, false, false, false, false), [Row::User(0)]);
        assert_eq!(turn_rows(0, &turn, true, true, false, false), [Row::User(0), Row::Typing(0)]);
        assert_eq!(turn_rows(0, &turn, true, true, false, true), [Row::User(0)]);
        turn.process = vec![1];
        assert_eq!(turn_rows(0, &turn, true, true, false, false), [Row::User(0), Row::ProcessHead(0), Row::Step(0, 1)]);
        turn.process.clear();
        turn.answer = Some(1);
        assert_eq!(turn_rows(0, &turn, true, true, false, false), [Row::User(0), Row::Answer(0)]);
        assert_eq!(Row::Pending.turn(), usize::MAX);
    }

    #[test]
    fn the_task_card_sits_between_the_process_and_the_answer() {
        let turn = Turn { user: Some(0), process: vec![1], answer: Some(2), notices: vec![3], ..Turn::default() };
        let rows = turn_rows(0, &turn, false, true, true, false);
        let expected =
            [Row::User(0), Row::ProcessHead(0), Row::Step(0, 1), Row::Tasks(0), Row::Answer(0), Row::Notice(0, 3)];
        assert_eq!(rows, expected);
    }

    #[test]
    fn a_notice_stays_on_its_side_of_the_answer() {
        let turn = Turn { user: Some(0), process: vec![1, 3], answer: Some(4), notices: vec![2, 5], ..Turn::default() };
        let rows = turn_rows(0, &turn, false, true, false, false);
        let expected = [
            Row::User(0),
            Row::ProcessHead(0),
            Row::Step(0, 1),
            Row::Step(0, 3),
            Row::Notice(0, 2),
            Row::Answer(0),
            Row::Notice(0, 5),
        ];
        assert_eq!(rows, expected);
    }

    #[test]
    fn a_notice_of_a_turn_without_an_answer_comes_before_the_card_and_keeps_typing_away() {
        let turn = Turn { user: Some(0), notices: vec![1], ..Turn::default() };
        assert_eq!(turn_rows(0, &turn, true, true, true, false), [Row::User(0), Row::Notice(0, 1), Row::Tasks(0), Row::Typing(0)]);
        assert_eq!(turn_rows(0, &turn, false, true, false, false), [Row::User(0), Row::Notice(0, 1)]);
    }

    #[test]
    fn tasks_go_to_their_turn_and_the_rest_to_the_last() {
        let message = |id: &str| ChatItem::User {
            id: id.into(),
            text: String::new(),
            started_at: None,
            duration_ms: None,
            attachments: vec![],
            tag: None,
            extra: Default::default(),
        };
        let items = [message("a"), message("b"), message("c")];
        let turns: Vec<Turn> =
            (0..3).map(|ix| Turn { start: ix, end: ix + 1, user: Some(ix), ..Turn::default() }).collect();
        let task = |id: &str, turn: Option<&str>| TaskInfo {
            id: id.into(),
            turn_id: turn.map(Into::into),
            ..TaskInfo::default()
        };
        let tasks = [task("1", Some("b")), task("2", None), task("3", Some("gone")), task("4", Some("b"))];
        let grouped = tasks_by_turn(&turns, &items, &tasks);
        assert_eq!(grouped, [vec![], vec!["1".to_owned(), "4".into()], vec!["2".into(), "3".into()]]);
        assert!(tasks_by_turn(&[], &[], &tasks).is_empty());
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

    #[test]
    fn reply_rows_sit_before_the_process_folded_and_open() {
        let turn = Turn {
            user: Some(0),
            markers: vec![1],
            replies: vec![2],
            process: vec![3],
            answer: Some(4),
            ..Turn::default()
        };
        assert_eq!(
            turn_rows(0, &turn, false, false, false, false),
            [Row::User(0), Row::Marker(0, 1), Row::Reply(0, 2), Row::ProcessHead(0), Row::Answer(0)]
        );
        assert_eq!(
            turn_rows(0, &turn, false, true, false, false),
            [Row::User(0), Row::Marker(0, 1), Row::Reply(0, 2), Row::ProcessHead(0), Row::Step(0, 3), Row::Answer(0)]
        );
        assert_eq!(Row::Reply(2, 5).turn(), 2);

        let running_only_reply = Turn { user: Some(0), replies: vec![1], ..Turn::default() };
        assert_eq!(
            turn_rows(0, &running_only_reply, true, true, false, false),
            [Row::User(0), Row::Reply(0, 1), Row::Typing(0)]
        );
    }
}
