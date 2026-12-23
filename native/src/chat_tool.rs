//! What an expanded tool call shows, and small labels. Pure logic.

use baton_model::{ChatItem, ToolCallContent, ToolLocation};
use gpui::SharedString;

/// `(lines, bytes)` shown at first and after each "더 보기". One row isn't virtualised, so there is an end.
const LIMITS: [(usize, usize); 3] = [(60, 6_000), (600, 60_000), (2_000, 200_000)];
/// Unchanged lines shown around a change.
const CONTEXT: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    Same,
    Removed,
    Added,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    /// A muted line: a file, or what can't be shown.
    Label(SharedString),
    Text(SharedString),
    /// Neighbouring lines of one kind, each with its sign.
    Lines(Mark, SharedString),
}

pub struct Details {
    pub blocks: Vec<Block>,
    pub cut: bool,
}

/// Whether "더 보기" was pressed as often as it helps.
pub fn is_last_level(level: usize) -> bool {
    level + 1 >= LIMITS.len()
}

/// Shortens text to the limits, on a character boundary.
fn cap(text: &str, (lines, bytes): (usize, usize)) -> (&str, bool) {
    let by_lines = text.match_indices('\n').nth(lines.saturating_sub(1)).map_or(text.len(), |(at, _)| at);
    let end = text.floor_char_boundary(by_lines.min(bytes));
    (&text[..end], end < text.trim_end().len())
}

fn location(l: &ToolLocation) -> String {
    match l.line {
        Some(line) => format!("{}:{line}", l.path),
        None => l.path.clone(),
    }
}

/// Changed lines with their common start and end cut off, like `DiffView` in `src/components/Messages.tsx`.
fn diff(old: &str, new: &str) -> Vec<(Mark, String)> {
    let a: Vec<&str> = if old.is_empty() { vec![] } else { old.split('\n').collect() };
    let b: Vec<&str> = new.split('\n').collect();
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (end_a, end_b) = (a.len() - end, b.len() - end);
    let parts = [
        (Mark::Same, ' ', &a[start.saturating_sub(CONTEXT)..start]),
        (Mark::Removed, '-', &a[start..end_a]),
        (Mark::Added, '+', &b[start..end_b]),
        (Mark::Same, ' ', &b[end_b..(end_b + CONTEXT).min(b.len())]),
    ];
    let signed = |sign: char, lines: &[&str]| lines.iter().map(|l| format!("{sign} {l}")).collect::<Vec<_>>().join("\n");
    parts.into_iter().filter(|(.., lines)| !lines.is_empty()).map(|(mark, sign, lines)| (mark, signed(sign, lines))).collect()
}

pub fn has_details(item: &ChatItem) -> bool {
    matches!(item, ChatItem::Tool { content, raw_input, .. } if !content.is_empty() || raw_input.is_some())
}

/// `level`: how often "더 보기" was pressed.
pub fn details(item: &ChatItem, level: usize) -> Details {
    let limit = LIMITS[level.min(LIMITS.len() - 1)];
    let mut out = Details { blocks: Vec::new(), cut: false };
    let ChatItem::Tool { content, locations, raw_input, .. } = item else { return out };
    if !locations.is_empty() {
        let lines: Vec<_> = locations.iter().map(location).collect();
        out.blocks.push(Block::Label(lines.join("\n").into()));
    }
    let mut capped = |text: &str| {
        let (text, cut) = cap(text, limit);
        out.cut |= cut;
        SharedString::from(text.to_owned())
    };
    let json = |value: &serde_json::Value| serde_json::to_string_pretty(value).unwrap_or_default();
    for part in content {
        match part {
            ToolCallContent::Diff { path, old_text, new_text, .. } => {
                out.blocks.push(Block::Label(path.clone().into()));
                let changes = diff(old_text.as_deref().unwrap_or_default(), new_text);
                out.blocks.extend(changes.iter().map(|(mark, lines)| Block::Lines(*mark, capped(lines))));
            }
            ToolCallContent::Terminal { terminal_id, .. } => {
                out.blocks.push(Block::Label(format!("터미널 출력 ({terminal_id})").into()));
            }
            other => {
                let text = other.as_text().map(str::to_owned);
                let text = text.unwrap_or_else(|| json(&serde_json::to_value(other).unwrap_or_default()));
                out.blocks.push(Block::Text(capped(&text)));
            }
        }
    }
    if let (true, Some(input)) = (content.is_empty(), raw_input) {
        out.blocks.push(Block::Text(capped(&json(input))));
    }
    out
}

pub fn status_label(status: &str) -> &'static str {
    match status {
        "completed" => "완료",
        "failed" => "실패",
        "in_progress" => "실행 중",
        "cancelled" => "취소됨",
        _ => "대기 중",
    }
}

pub fn duration_label(ms: u64) -> String {
    let seconds = (ms + 500) / 1000;
    match seconds {
        0..60 => format!("{}.{}초", ms / 1000, ms % 1000 / 100),
        _ => format!("{}분 {}초", seconds / 60, seconds % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn tool(content: Value, input: Value) -> ChatItem {
        serde_json::from_value(json!({
            "kind": "tool", "id": "1", "toolCallId": "c", "title": "Edit", "toolKind": "edit", "status": "completed",
            "content": content, "locations": [{ "path": "a.rs", "line": 3 }], "rawInput": input,
        }))
        .unwrap()
    }

    #[test]
    fn a_diff_shows_only_what_changed() {
        let item = tool(json!([{ "type": "diff", "path": "a.rs", "oldText": "1\n2\n3\n4\n5\n6", "newText": "1\n2\n3\nfour\n5\n6" }]), json!({}));
        assert_eq!(
            details(&item, 0).blocks,
            [
                Block::Label("a.rs:3".into()),
                Block::Label("a.rs".into()),
                Block::Lines(Mark::Same, "  2\n  3".into()),
                Block::Lines(Mark::Removed, "- 4".into()),
                Block::Lines(Mark::Added, "+ four".into()),
                Block::Lines(Mark::Same, "  5\n  6".into()),
            ]
        );
        assert_eq!(diff("", "새 파일"), [(Mark::Added, "+ 새 파일".to_owned())]);
    }

    #[test]
    fn long_output_is_cut_until_more_is_asked_for() {
        let long = "한 줄\n".repeat(500);
        let item = tool(json!([{ "type": "content", "content": { "type": "text", "text": long } }]), json!(null));
        let shown = |level| {
            let Details { blocks, cut } = details(&item, level);
            match &blocks[1] {
                Block::Text(text) => (text.lines().count(), cut),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(shown(0), (60, true));
        assert_eq!(shown(1), (500, false));
        // One endless line is cut by size, between characters.
        assert_eq!(cap("한글", (9, 4)), ("한", true));
        assert_eq!(cap("끝\n", (1, 99)), ("끝", false));
    }

    #[test]
    fn a_call_without_output_shows_its_input() {
        let item = tool(json!([]), json!({ "command": "ls" }));
        assert_eq!(details(&item, 0).blocks[1], Block::Text("{\n  \"command\": \"ls\"\n}".into()));
    }

    #[test]
    fn durations() {
        assert_eq!(duration_label(12_345), "12.3초");
        assert_eq!(duration_label(59_700), "1분 0초");
        assert_eq!(duration_label(125_000), "2분 5초");
    }
}
