//! Index-based turn grouping over `&[ChatItem]`, mirroring `groupTurns` in `src/components/Turn.tsx`.
//!
//! Turns store indices rather than cloned items so streaming updates can regroup only the affected
//! trailing turn cheaply.

use crate::types::{ChatItem, DELIVERED_TAG};

/// One grouped turn referencing indices into the session's `items` slice.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Turn {
    pub key: String,
    /// Inclusive start index in `items`.
    pub start: usize,
    /// Exclusive end index in `items`.
    pub end: usize,
    /// Index of the starting `User` or `Brief` item, if any.
    pub user: Option<usize>,
    /// Indices of `Compaction` items shown right under the message that triggered them.
    pub markers: Vec<usize>,
    /// Indices of early `Assistant` replies in a delivered-message turn, shown right under the message.
    pub replies: Vec<usize>,
    /// Indices of interim thoughts, tool calls, plans, and non-trailing assistant text.
    pub process: Vec<usize>,
    /// Index of the trailing `Assistant` item in this turn, if any.
    pub answer: Option<usize>,
    /// Indices of `Notice` items; shown where they happened: before the answer when their index is lower.
    pub notices: Vec<usize>,
}

impl Turn {
    /// Borrow the starting user or brief item.
    pub fn user_item<'a>(&self, items: &'a [ChatItem]) -> Option<&'a ChatItem> {
        self.user.and_then(|i| items.get(i))
    }

    /// Borrow the trailing assistant answer item.
    pub fn answer_item<'a>(&self, items: &'a [ChatItem]) -> Option<&'a ChatItem> {
        self.answer.and_then(|i| items.get(i))
    }

    /// Borrow the trailing assistant answer text.
    pub fn answer_text<'a>(&self, items: &'a [ChatItem]) -> Option<&'a str> {
        self.answer_item(items).and_then(ChatItem::text)
    }

    /// Borrow the early reply items for this turn.
    pub fn reply_items<'a>(&self, items: &'a [ChatItem]) -> Vec<&'a ChatItem> {
        self.replies.iter().filter_map(|&i| items.get(i)).collect()
    }

    /// Borrow the process items for this turn.
    pub fn process_items<'a>(&self, items: &'a [ChatItem]) -> Vec<&'a ChatItem> {
        self.process.iter().filter_map(|&i| items.get(i)).collect()
    }

    /// Borrow the notice items for this turn.
    pub fn notice_items<'a>(&self, items: &'a [ChatItem]) -> Vec<&'a ChatItem> {
        self.notices.iter().filter_map(|&i| items.get(i)).collect()
    }

    /// Borrow the compaction marker items for this turn.
    pub fn marker_items<'a>(&self, items: &'a [ChatItem]) -> Vec<&'a ChatItem> {
        self.markers.iter().filter_map(|&i| items.get(i)).collect()
    }
}

/// Split a transcript into turns, each starting at a `User` or `Brief` item.
pub fn group_turns(items: &[ChatItem]) -> Vec<Turn> {
    group_turns_from(items, 0)
}

/// Group items starting at `start_index` into [`Turn`] values carrying absolute indices.
pub fn group_turns_from(items: &[ChatItem], start_index: usize) -> Vec<Turn> {
    let mut turns = Vec::new();
    let mut current: Option<Turn> = None;
    let mut first_rest_id: Option<&str> = None;

    for (idx, item) in items.iter().enumerate().skip(start_index) {
        match item {
            ChatItem::User { id, .. } | ChatItem::Brief { id, .. } => {
                if let Some(mut turn) = current.take() {
                    turn.end = idx;
                    finish_turn(&mut turns, turn, items, first_rest_id.take());
                }
                current = Some(Turn {
                    key: id.clone(),
                    start: idx,
                    end: idx + 1,
                    user: Some(idx),
                    ..Turn::default()
                });
                first_rest_id = None;
            }
            ChatItem::Unknown(_) => {
                if let Some(turn) = current.as_mut() {
                    turn.end = idx + 1;
                }
            }
            ChatItem::Notice { .. } => {
                let turn = current.get_or_insert_with(|| Turn {
                    start: idx,
                    end: idx + 1,
                    ..Turn::default()
                });
                if turn.user.is_none() && first_rest_id.is_none() {
                    first_rest_id = item.id();
                }
                turn.notices.push(idx);
                turn.end = idx + 1;
            }
            ChatItem::Compaction { .. } => {
                let turn = current.get_or_insert_with(|| Turn {
                    start: idx,
                    end: idx + 1,
                    ..Turn::default()
                });
                if turn.user.is_none() && first_rest_id.is_none() {
                    first_rest_id = item.id();
                }
                turn.markers.push(idx);
                turn.end = idx + 1;
            }
            _ => {
                let turn = current.get_or_insert_with(|| Turn {
                    start: idx,
                    end: idx + 1,
                    ..Turn::default()
                });
                if turn.user.is_none() && first_rest_id.is_none() {
                    first_rest_id = item.id();
                }
                turn.process.push(idx);
                turn.end = idx + 1;
            }
        }
    }

    if let Some(mut turn) = current {
        turn.end = items.len();
        finish_turn(&mut turns, turn, items, first_rest_id);
    }

    turns
}

/// Incrementally update `turns` after `items` changed at or after `changed_from`.
pub fn regroup_from(items: &[ChatItem], turns: &mut Vec<Turn>, changed_from: usize) {
    while turns.last().is_some_and(|t| t.end > changed_from) {
        turns.pop();
    }
    if let Some(last) = turns.last()
        && !matches!(
            items.get(last.end),
            Some(ChatItem::User { .. } | ChatItem::Brief { .. }) | None
        )
    {
        turns.pop();
    }
    let rescan_start = turns.last().map_or(0, |t| t.end);
    turns.extend(group_turns_from(items, rescan_start));
}

/// Whether `title` names Baton's `wait` MCP tool across agent title formats:
/// `mcp__baton__wait` (Claude), `mcp_baton_wait` / `Run mcp_baton_wait` (Antigravity),
/// `baton.wait`, `baton/wait`, `Baton: wait`, `baton::wait`, `baton wait`,
/// and parenthesised server forms such as `wait (baton MCP Server)` or `wait (baton)`.
fn is_baton_wait(title: &str) -> bool {
    const SERVER: &str = "baton";
    const TOOL: &str = "wait";
    let lower = title.to_ascii_lowercase();
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let prefixed = lower.match_indices(SERVER).any(|(i, _)| {
        if lower[..i].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric()) {
            return false;
        }
        let after = &lower[i + SERVER.len()..];
        let mut sep_chars = 0usize;
        let mut sep_bytes = 0usize;
        for ch in after.chars() {
            if ch.is_ascii_alphanumeric() {
                break;
            }
            sep_chars += 1;
            sep_bytes += ch.len_utf8();
            if sep_chars > 3 {
                return false;
            }
        }
        if sep_chars == 0 {
            return false;
        }
        let rest = &after[sep_bytes..];
        rest.starts_with(TOOL) && !rest[TOOL.len()..].starts_with(word)
    });
    if prefixed {
        return true;
    }
    lower.match_indices(TOOL).any(|(i, _)| {
        if lower[..i].chars().next_back().is_some_and(word) {
            return false;
        }
        let after = &lower[i + TOOL.len()..];
        if after.starts_with(word) {
            return false;
        }
        let Some(inside) = after.trim_start().strip_prefix('(') else {
            return false;
        };
        let Some(rest) = inside.trim_start().strip_prefix(SERVER) else {
            return false;
        };
        rest.chars().next().is_some_and(|c| c == ')' || c.is_whitespace()) && rest.contains(')')
    })
}

fn finish_turn(turns: &mut Vec<Turn>, mut turn: Turn, items: &[ChatItem], first_rest_id: Option<&str>) {
    let has_content = turn.user.is_some()
        || !turn.markers.is_empty()
        || !turn.process.is_empty()
        || !turn.notices.is_empty();
    if !has_content {
        return;
    }
    if turn.user.is_none() {
        turn.key = format!("pre-{}", first_rest_id.unwrap_or(""));
    }
    if let Some(&last_idx) = turn.process.last()
        && matches!(items.get(last_idx), Some(ChatItem::Assistant { .. }))
    {
        turn.process.pop();
        turn.answer = Some(last_idx);
    }
    if let Some(ChatItem::User { tag: Some(tag), .. }) = turn.user_item(items)
        && tag == DELIVERED_TAG
        && !turn.process.is_empty()
    {
        let is_reply = |&idx: &usize| {
            matches!(items.get(idx), Some(ChatItem::Assistant { text, .. }) if !text.trim().is_empty())
        };
        let wait_pos = turn.process.iter().position(|&idx| {
            matches!(items.get(idx), Some(ChatItem::Tool { title, .. }) if is_baton_wait(title))
        });
        match wait_pos {
            Some(w) => {
                turn.replies = turn.process[..w].iter().copied().filter(is_reply).collect();
            }
            None => {
                if let Some(&idx) = turn.process.iter().find(|idx| is_reply(idx)) {
                    turn.replies.push(idx);
                }
            }
        }
        if !turn.replies.is_empty() {
            turn.process.retain(|idx| !turn.replies.contains(idx));
        }
    }
    turns.push(turn);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{NoticeTone, PlanEntry, Session};
    use serde_json::{Map, json};

    fn user(id: &str, text: &str) -> ChatItem {
        ChatItem::User {
            id: id.to_owned(),
            text: text.to_owned(),
            started_at: None,
            duration_ms: None,
            attachments: Vec::new(),
            tag: None,
            extra: Map::new(),
        }
    }

    fn assistant(id: &str, text: &str) -> ChatItem {
        ChatItem::Assistant {
            id: id.to_owned(),
            text: text.to_owned(),
            extra: Map::new(),
        }
    }

    fn tool(id: &str, title: &str) -> ChatItem {
        ChatItem::Tool {
            id: id.to_owned(),
            tool_call_id: id.to_owned(),
            title: title.to_owned(),
            tool_kind: "read".to_owned(),
            status: "completed".to_owned(),
            content: Vec::new(),
            locations: Vec::new(),
            raw_input: None,
            extra: Map::new(),
        }
    }

    fn notice(id: &str, text: &str) -> ChatItem {
        ChatItem::Notice {
            id: id.to_owned(),
            text: text.to_owned(),
            tone: NoticeTone::Info,
            link: None,
            extra: Map::new(),
        }
    }

    fn compaction(id: &str, status: &str) -> ChatItem {
        ChatItem::Compaction {
            id: id.to_owned(),
            compaction_id: id.to_owned(),
            status: status.to_owned(),
            summary: String::new(),
            error: None,
            extra: Map::new(),
        }
    }

    #[test]
    fn parses_every_kind() {
        let session = Session::from_saved_str(
            r#"{"key":"a:1","agentId":"a","sessionId":"1","cwd":"/w","title":"예시","items":[
                {"kind":"user","id":"1","text":"안녕"},
                {"kind":"brief","id":"2","text":"해 주세요","label":"리드"},
                {"kind":"thought","id":"3","text":"음"},
                {"kind":"tool","id":"4","title":"Read a.rs","status":"completed","rawOutput":[1,{"x":2}]},
                {"kind":"plan","id":"5","entries":[{"content":"하나","status":"pending"}]},
                {"kind":"notice","id":"6","text":"끊겼어요","tone":"error"},
                {"kind":"compaction","id":"7","status":"completed","summary":"…"},
                {"kind":"assistant","id":"8","text":"네"}]}"#,
        )
        .unwrap();
        assert_eq!(session.title, "예시");
        let kinds: Vec<&str> = session.items.iter().map(ChatItem::kind_name).collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "brief",
                "thought",
                "tool",
                "plan",
                "notice",
                "compaction",
                "assistant"
            ]
        );
        assert_eq!(session.items[0].text(), Some("안녕"));
        match &session.items[1] {
            ChatItem::Brief { label, text, .. } => {
                assert_eq!(label, "리드");
                assert_eq!(text, "해 주세요");
            }
            other => panic!("unexpected {other:?}"),
        }
        match &session.items[4] {
            ChatItem::Plan { entries, .. } => {
                assert_eq!(
                    entries,
                    &[PlanEntry {
                        content: "하나".to_owned(),
                        priority: None,
                        status: "pending".to_owned(),
                        extra: Map::new(),
                    }]
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        match &session.items[5] {
            ChatItem::Notice { tone, .. } => assert_eq!(*tone, NoticeTone::Error),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn tolerates_missing_and_unknown_fields() {
        let session = Session::from_saved_str(
            r#"{"key":"a:1","agentId":"a","sessionId":"1","cwd":"/w","items":[
                {"kind":"tool"},
                {"kind":"future"},
                {"id":"x"},
                7,
                {"kind":"user","text":3}
            ]}"#,
        )
        .unwrap();
        assert_eq!(session.items.len(), 5);
        match &session.items[0] {
            ChatItem::Tool { title, status, .. } => {
                assert_eq!(title, "");
                assert_eq!(status, "");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(session.items[1], ChatItem::Unknown(_)));
        assert!(matches!(session.items[2], ChatItem::Unknown(_)));
        assert!(matches!(session.items[3], ChatItem::Unknown(_)));
        assert_eq!(session.items[4].text(), Some(""));
        assert!(Session::from_saved_str("not json").is_err());
    }

    #[test]
    fn groups_process_answer_and_notices() {
        let items = vec![
            user("u1", "q"),
            assistant("a1", "먼저 볼게요"),
            tool("t1", "Read"),
            notice("n1", "n"),
            compaction("c1", "completed"),
            assistant("a2", "답"),
        ];
        let turns = group_turns(&items);
        assert_eq!(turns.len(), 1);
        let t = &turns[0];
        assert_eq!(t.key, "u1");
        assert_eq!(t.start, 0);
        assert_eq!(t.end, 6);
        assert_eq!(t.user, Some(0));
        assert_eq!(t.markers, vec![4]);
        assert_eq!(t.process, vec![1, 2]);
        assert_eq!(t.answer, Some(5));
        assert_eq!(t.answer_text(&items), Some("답"));
        assert_eq!(t.notices, vec![3]);
    }

    #[test]
    fn a_turn_ending_in_a_tool_has_no_answer() {
        let items = vec![user("u1", "q"), assistant("a1", "a"), tool("t1", "t")];
        let turns = group_turns(&items);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].answer, None);
        assert_eq!(turns[0].process, vec![1, 2]);
    }

    #[test]
    fn items_before_the_first_message_form_their_own_turn() {
        let items = vec![assistant("a0", "인사"), user("u1", "q"), user("u2", "q2")];
        let turns = group_turns(&items);
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0].key, "pre-a0");
        assert_eq!(turns[0].user, None);
        assert_eq!(turns[0].answer_text(&items), Some("인사"));
        assert_eq!(turns[1].user, Some(1));
        assert_eq!(turns[2].user, Some(2));
        assert!(group_turns(&[]).is_empty());
    }

    #[test]
    fn regroup_from_matches_full_group_turns_while_streaming() {
        let mut items = vec![
            user("u1", "first"),
            assistant("a1", "done"),
            user("u2", "second"),
        ];
        let mut turns = group_turns(&items);
        let first_turn_clone = turns[0].clone();

        // Append assistant text inside turn 2.
        items.push(assistant("a2", "Hel"));
        regroup_from(&items, &mut turns, 3);
        assert_eq!(turns, group_turns(&items));
        assert_eq!(turns[0], first_turn_clone);

        // Mutate trailing assistant in place.
        if let ChatItem::Assistant { text, .. } = &mut items[3] {
            text.push_str("lo");
        }
        regroup_from(&items, &mut turns, 3);
        assert_eq!(turns, group_turns(&items));
        assert_eq!(turns[1].answer_text(&items), Some("Hello"));

        // Append an unknown item and a new turn.
        items.push(ChatItem::Unknown(json!({ "kind": "future", "id": "x" })));
        regroup_from(&items, &mut turns, 4);
        assert_eq!(turns, group_turns(&items));

        items.push(user("u3", "third"));
        regroup_from(&items, &mut turns, 5);
        assert_eq!(turns, group_turns(&items));
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[2].key, "u3");
    }

    fn delivered(id: &str, text: &str) -> ChatItem {
        ChatItem::User {
            id: id.to_owned(),
            text: text.to_owned(),
            started_at: None,
            duration_ms: None,
            attachments: Vec::new(),
            tag: Some(DELIVERED_TAG.to_owned()),
            extra: Map::new(),
        }
    }

    #[test]
    fn recognises_baton_wait_titles() {
        for yes in [
            "mcp__baton__wait",
            "Run mcp_baton_wait",
            "baton.wait",
            "baton/wait",
            "Baton: wait",
            "baton::wait",
            "baton wait",
            "baton — wait",
            "wait (baton MCP Server)",
            "wait (baton)",
        ] {
            assert!(is_baton_wait(yes), "{yes}");
        }
        for no in [
            "mcp__baton__delegate",
            "mcp_other_wait",
            "rm -rf baton_wait_x",
            "mybaton_wait",
            "baton_waits",
            "baton",
            "wait",
            "wait (other MCP Server)",
            "await (baton)",
            "wait (baton-other)",
            "wait (baton MCP Server",
        ] {
            assert!(!is_baton_wait(no), "{no}");
        }
    }

    #[test]
    fn delivered_turn_promotes_replies_before_wait() {
        let items = vec![
            delivered("u1", "q"),
            assistant("a1", "확인했어요"),
            tool("t1", "mcp__baton__wait"),
            assistant("a2", "최종 답"),
        ];
        let turns = group_turns(&items);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].replies, vec![1]);
        assert_eq!(turns[0].process, vec![2]);
        assert_eq!(turns[0].answer, Some(3));
        assert_eq!(turns[0].reply_items(&items).len(), 1);

        // Two texts before wait are both replies; intervening non-wait tool stays in process.
        let items = vec![
            delivered("u1", "q"),
            assistant("a1", "첫 답"),
            tool("r1", "Read a.rs"),
            assistant("a2", "둘째 답"),
            tool("w1", "wait (baton MCP Server)"),
            assistant("a3", "중간 보고"),
            assistant("a4", "최종 답"),
        ];
        let turns = group_turns(&items);
        assert_eq!(turns[0].replies, vec![1, 3]);
        assert_eq!(turns[0].process, vec![2, 4, 5]);
        assert_eq!(turns[0].answer, Some(6));
    }

    #[test]
    fn delivered_turn_without_wait_promotes_only_first_reply() {
        let items = vec![
            delivered("u1", "q"),
            assistant("a1", "첫 답"),
            tool("t1", "Read a.rs"),
            assistant("a2", "둘째"),
            assistant("a3", "최종"),
        ];
        let turns = group_turns(&items);
        assert_eq!(turns[0].replies, vec![1]);
        assert_eq!(turns[0].process, vec![2, 3]);
        assert_eq!(turns[0].answer, Some(4));

        // Only a trailing text stays as answer with no replies.
        let items = vec![delivered("u1", "q"), assistant("a1", "답")];
        let turns = group_turns(&items);
        assert!(turns[0].replies.is_empty());
        assert!(turns[0].process.is_empty());
        assert_eq!(turns[0].answer, Some(1));
    }

    #[test]
    fn normal_turns_and_blank_replies_stay_unchanged() {
        let items = vec![
            user("u1", "q"),
            assistant("a1", "먼저 볼게요"),
            tool("w1", "mcp__baton__wait"),
            assistant("a2", "답"),
        ];
        let turns = group_turns(&items);
        assert!(turns[0].replies.is_empty());
        assert_eq!(turns[0].process, vec![1, 2]);
        assert_eq!(turns[0].answer, Some(3));

        // Blank assistant items before wait are left in process.
        let items = vec![
            delivered("u1", "q"),
            assistant("a1", "   \n"),
            assistant("a2", "진짜 답"),
            tool("w1", "baton.wait"),
            assistant("a3", "끝"),
        ];
        let turns = group_turns(&items);
        assert_eq!(turns[0].replies, vec![2]);
        assert_eq!(turns[0].process, vec![1, 3]);
        assert_eq!(turns[0].answer, Some(4));

        // Blank assistant without wait is skipped in favour of the first non-blank one.
        let items = vec![
            delivered("u1", "q"),
            assistant("a1", ""),
            assistant("a2", "진짜 답"),
            assistant("a3", "나중"),
            assistant("a4", "끝"),
        ];
        let turns = group_turns(&items);
        assert_eq!(turns[0].replies, vec![2]);
        assert_eq!(turns[0].process, vec![1, 3]);
        assert_eq!(turns[0].answer, Some(4));
    }

    #[test]
    fn regroup_from_matches_full_group_turns_for_delivered_turn() {
        let sequence = vec![
            user("u0", "start"),
            assistant("a0", "working"),
            delivered("u1", "ping"),
            assistant("a1", "   "),
            assistant("a2", "ack"),
            tool("r1", "Read a.rs"),
            assistant("a3", "note"),
            tool("w1", "도구 실행"),
            assistant("a4", "after wait"),
            assistant("a5", "final"),
        ];
        let mut items = Vec::new();
        let mut turns = Vec::new();
        for item in sequence {
            let at = items.len();
            items.push(item);
            regroup_from(&items, &mut turns, at);
            assert_eq!(turns, group_turns(&items), "after appending index {at}");
        }

        // Updating the tool title in place to wait promotes a3 into replies.
        if let ChatItem::Tool { title, .. } = &mut items[7] {
            *title = "mcp__baton__wait".to_owned();
        }
        regroup_from(&items, &mut turns, 7);
        assert_eq!(turns, group_turns(&items));
        assert_eq!(turns[1].replies, vec![4, 6]);
        assert_eq!(turns[1].process, vec![3, 5, 7, 8]);

        // Filling blank assistant text in place promotes it too.
        if let ChatItem::Assistant { text, .. } = &mut items[3] {
            text.push_str("filled");
        }
        regroup_from(&items, &mut turns, 3);
        assert_eq!(turns, group_turns(&items));
        assert_eq!(turns[1].replies, vec![3, 4, 6]);
    }
}
