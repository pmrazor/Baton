//! A tool call: what it shows expanded, small labels, and its row in the chat and the panel's 활동 tab.

use std::rc::Rc;

use baton_model::{ChatItem, ToolCallContent};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    spinner::Spinner,
    v_flex,
};
use gpui_kit_assets::IconName;

use crate::{chat_pane::OpenDiff, code::Doc, shell_menu::tip, theme::{text, tokens}};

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
    /// The file a diff is of.
    Path(SharedString),
    /// What can't be shown.
    Note(SharedString),
    Text(SharedString),
    /// Neighbouring lines of one kind, each with its sign. Runs of one diff follow each other.
    Lines(Mark, SharedString),
}

/// A file the call touched.
#[derive(Clone, Debug, PartialEq)]
pub struct Location {
    /// `path:line`, as the agent gave it.
    pub label: SharedString,
    /// The path inside the chat's folder, if it is in there.
    pub inside: Option<String>,
}

pub struct Details {
    pub locations: Vec<Location>,
    /// The call changed files, so the changes of those inside the folder can be shown.
    pub edit: bool,
    pub blocks: Vec<Block>,
    pub cut: bool,
}

/// An absolute path as a `/`-separated path below `root`, unless it is outside of it. Port of
/// `relativeToRoot` in `codeHelpers.ts`; `..` is refused rather than resolved.
pub fn relative_to(root: &str, path: &str) -> Option<String> {
    let normal = |path: &str| {
        let mut path = path.replace('\\', "/");
        while path.contains("//") {
            path = path.replace("//", "/");
        }
        // Drive letters don't differ by case.
        if path.as_bytes().get(1) == Some(&b':') {
            path[..1].make_ascii_lowercase();
        }
        path
    };
    let (root, path) = (normal(root), normal(path));
    if root.is_empty() {
        return None;
    }
    let root = root.trim_end_matches('/');
    let rest = path.strip_prefix(root)?.strip_prefix('/')?;
    let parts: Vec<&str> = rest.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    (!parts.is_empty() && !parts.contains(&"..")).then(|| parts.join("/"))
}

/// Some agents (dsh) report shell tools as kind "other"; they are recognised by name.
pub fn tool_icon(kind: &str, title: &str) -> IconName {
    const SHELLS: [&str; 9] = ["bash", "sh", "zsh", "shell", "pwsh", "powershell", "terminal", "exec", "run_command"];
    let icon = match kind {
        "read" => Some(IconName::FileText),
        "edit" => Some(IconName::FilePen),
        "delete" => Some(IconName::Trash),
        "move" | "switch_mode" => Some(IconName::ArrowLeftRight),
        "search" => Some(IconName::Search),
        "execute" => Some(IconName::Terminal),
        "think" => Some(IconName::Atom),
        "fetch" => Some(IconName::Globe),
        _ => None,
    };
    let first = title.split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or_default();
    let shell = SHELLS.iter().any(|name| first.eq_ignore_ascii_case(name));
    icon.unwrap_or(if shell { IconName::Terminal } else { IconName::Wrench })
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

/// `level`: how often "더 보기" was pressed. `root`: the folder the chat works in.
pub fn details(item: &ChatItem, level: usize, root: &str) -> Details {
    let limit = LIMITS[level.min(LIMITS.len() - 1)];
    let mut out = Details { locations: Vec::new(), edit: false, blocks: Vec::new(), cut: false };
    let ChatItem::Tool { tool_kind, content, locations, raw_input, .. } = item else { return out };
    out.edit = tool_kind == "edit" || content.iter().any(|part| matches!(part, ToolCallContent::Diff { .. }));
    out.locations = locations
        .iter()
        .map(|l| {
            let label = match l.line {
                Some(line) if line != 0 => format!("{}:{line}", l.path),
                _ => l.path.clone(),
            };
            Location { label: label.into(), inside: relative_to(root, &l.path) }
        })
        .collect();
    let mut capped = |text: &str| {
        let (text, cut) = cap(text, limit);
        out.cut |= cut;
        SharedString::from(text.to_owned())
    };
    let json = |value: &serde_json::Value| serde_json::to_string_pretty(value).unwrap_or_default();
    for part in content {
        match part {
            ToolCallContent::Diff { path, old_text, new_text, .. } => {
                out.blocks.push(Block::Path(path.clone().into()));
                let changes = diff(old_text.as_deref().unwrap_or_default(), new_text);
                out.blocks.extend(changes.iter().map(|(mark, lines)| Block::Lines(*mark, capped(lines))));
            }
            ToolCallContent::Terminal { terminal_id, .. } => {
                out.blocks.push(Block::Note(format!("터미널 출력 ({terminal_id})").into()));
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

/// A running call shows a spinner instead of the word.
pub fn status_label(status: &str) -> &str {
    match status {
        "pending" => "대기",
        "in_progress" => "실행 중",
        "completed" => "완료",
        "failed" => "실패",
        other => other,
    }
}

/// `fmtDuration` of `Turn.tsx`.
pub fn duration_label(ms: u64) -> String {
    match ms {
        0..60_000 => format!("{:.1}초", ms as f64 / 1000.),
        _ => format!("{}분 {}초", ms / 60_000, (ms % 60_000 + 500) / 1000),
    }
}

// ---- the row ----

/// A view that shows tool calls. What the user expanded is kept there, by item.
pub trait ToolHost: EventEmitter<OpenDiff> + Sized {
    /// `row`: where the view shows the item.
    fn toggle_item(&mut self, row: usize, item: usize, open: bool, cx: &mut Context<Self>);
    fn show_more(&mut self, row: usize, item: usize, cx: &mut Context<Self>);
}

/// One tool call. `opened`: how often "더 보기" was pressed and what to show, if it is expanded.
pub fn tool_row<V: ToolHost>(
    row: usize,
    ix: usize,
    item: &ChatItem,
    opened: Option<(usize, Rc<Details>)>,
    cx: &Context<V>,
) -> AnyElement {
    let ChatItem::Tool { title, tool_kind, status, .. } = item else { return Empty.into_any_element() };
    let t = tokens(cx);
    let mono = cx.theme().mono_font_family.clone();
    let status_el = if status == "in_progress" {
        Spinner::new().xsmall().color(t.accent.into()).into_any_element()
    } else {
        let color = match status.as_str() {
            "completed" => t.ok,
            "failed" => t.danger,
            "pending" => t.warn,
            _ => t.muted,
        };
        div().flex_none().text_size(text(12.)).text_color(color).child(status_label(status).to_owned()).into_any_element()
    };
    let head = h_flex()
        .id(("step", ix))
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(8.))
        .py(px(2.))
        .text_color(t.muted)
        .child(Icon::new(tool_icon(tool_kind, title)).size(px(15.)).flex_none())
        .child(div().flex_1().min_w_0().truncate().font_family(mono).text_size(text(13.)).child(first_line(title)))
        .child(status_el);
    if !has_details(item) {
        return head.into_any_element();
    }
    let open = opened.is_some();
    let head = head
        .cursor_pointer()
        .hover(|s| s.text_color(t.text_2))
        .child(chevron(open))
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_item(row, ix, !open, cx)));
    let Some((level, shown)) = opened else { return head.into_any_element() };
    v_flex().w_full().child(head).child(render_details(row, ix, level, &shown, cx)).into_any_element()
}

fn render_details<V: ToolHost>(row: usize, ix: usize, level: usize, shown: &Details, cx: &Context<V>) -> Div {
    let t = tokens(cx);
    let mono = cx.theme().mono_font_family.clone();
    let mut body = v_flex()
        .mt(px(6.))
        .mb(px(4.))
        .ml(px(7.))
        .pl(px(16.))
        .border_l_2()
        .border_color(t.border);

    if !shown.locations.is_empty() {
        let locations = shown.locations.iter().enumerate().map(|(loc_ix, loc)| {
            let id_base = ix * 64 + loc_ix;
            let path_el = match loc.inside.clone() {
                Some(rel) => div()
                    .id(("tool-loc", id_base))
                    .font_family(mono.clone())
                    .text_size(text(12.))
                    .text_color(t.muted)
                    .cursor_pointer()
                    .hover(|s| s.text_color(t.accent).underline())
                    .tooltip(tip("코드 편집기에서 열기"))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenDiff(Doc::file(rel.clone())))))
                    .child(loc.label.clone())
                    .into_any_element(),
                None => div()
                    .font_family(mono.clone())
                    .text_size(text(12.))
                    .text_color(t.muted)
                    .child(loc.label.clone())
                    .into_any_element(),
            };
            let diff_btn = shown.edit.then_some(loc.inside.clone()).flatten().map(|rel| {
                div()
                    .id(("tool-diff", id_base))
                    .px(px(6.))
                    .py(px(1.))
                    .border_1()
                    .border_color(t.border)
                    .rounded(px(4.))
                    .text_size(text(11.))
                    .text_color(t.muted)
                    .cursor_pointer()
                    .hover(|s| s.text_color(t.accent).border_color(t.accent))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenDiff(Doc::diff(rel.clone(), false)))))
                    .child("변경 보기")
            });
            h_flex().items_center().gap(px(6.)).max_w_full().child(path_el).children(diff_btn)
        });
        body = body.child(h_flex().flex_wrap().gap(px(6.)).children(locations));
    }

    let mut i = 0;
    while i < shown.blocks.len() {
        match &shown.blocks[i] {
            Block::Path(path) => {
                body = body.child(div().mt(px(4.)).font_family(mono.clone()).text_size(text(12.)).text_color(t.muted).child(path.clone()));
                i += 1;
            }
            Block::Note(note) => {
                body = body.child(div().text_size(text(12.)).text_color(t.muted).child(note.clone()));
                i += 1;
            }
            Block::Text(text) => {
                body = body.child(
                    div()
                        .w_full()
                        .my(px(8.))
                        .px(px(14.))
                        .py(px(12.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(t.border)
                        .bg(t.code_bg)
                        .font_family(mono.clone())
                        .text_size(crate::theme::text(12.5))
                        .line_height(relative(1.55))
                        .text_color(t.muted)
                        .child(text.clone()),
                );
                i += 1;
            }
            Block::Lines(_, _) => {
                let mut box_el = v_flex()
                    .w_full()
                    .my(px(8.))
                    .px(px(14.))
                    .py(px(12.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.code_bg)
                    .font_family(mono.clone())
                    .text_size(text(12.5))
                    .line_height(relative(1.55))
                    .text_color(t.muted);
                while let Some(Block::Lines(mark, text)) = shown.blocks.get(i) {
                    let line = div().px(px(4.)).w_full().child(text.clone());
                    let line = match mark {
                        Mark::Same => line,
                        Mark::Removed => line.bg(t.del_bg),
                        Mark::Added => line.bg(t.add_bg),
                    };
                    box_el = box_el.child(line);
                    i += 1;
                }
                body = body.child(box_el);
            }
        }
    }

    match (shown.cut, is_last_level(level)) {
        (false, _) => body,
        (true, true) => body.child(div().pt_1().text_size(text(12.)).text_color(t.muted).child("너무 길어서 여기까지만 보여 줘요")),
        (true, false) => body.child(
            h_flex().pt_1().child(
                Button::new(("more", ix))
                    .ghost()
                    .xsmall()
                    .label("더 보기")
                    .on_click(cx.listener(move |this, _, _, cx| this.show_more(row, ix, cx))),
            ),
        ),
    }
}

pub fn chevron(open: bool) -> Icon {
    Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(14.))
}

pub fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;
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
            details(&item, 0, "/w").blocks,
            [
                Block::Path("a.rs".into()),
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
            let Details { blocks, cut, .. } = details(&item, level, "/w");
            match &blocks[0] {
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
        assert_eq!(details(&item, 0, "/w").blocks[0], Block::Text("{\n  \"command\": \"ls\"\n}".into()));
    }

    #[test]
    fn only_paths_inside_the_folder_become_relative() {
        let inside = |path| relative_to("/work/app", path);
        assert_eq!(inside("/work/app/src/a.rs").as_deref(), Some("src/a.rs"));
        assert_eq!(inside("/work/app//./src/a.rs").as_deref(), Some("src/a.rs"));
        assert_eq!(relative_to("/work/app/", "/work/app/a.txt").as_deref(), Some("a.txt"));
        assert_eq!(relative_to("C:\\Work\\App", "c:/Work/App/src/lib.rs").as_deref(), Some("src/lib.rs"));
        assert_eq!(relative_to("/", "/a").as_deref(), Some("a"));
        for outside in ["/work/app", "/work/app/", "/work/app2/a.txt", "/work/a.txt", "/work/app/../b", "src/a.rs", ""] {
            assert_eq!(inside(outside), None, "{outside}");
        }
        assert_eq!(relative_to("", "a.rs"), None);
        assert_eq!(relative_to("", "/a"), None);
    }

    #[test]
    fn locations_tell_whether_they_are_in_the_folder() {
        let item = tool(json!([]), json!(null));
        let shown = details(&item, 0, "/w");
        assert_eq!(shown.locations, [Location { label: "a.rs:3".into(), inside: None }]);
        assert!(shown.edit);
    }

    #[test]
    fn tools_have_an_icon_by_kind_and_shells_by_name() {
        let icons = [("read", "Read a"), ("edit", "Edit a"), ("other", "bash -c ls"), ("other", "shipping"), ("", "Run_Command: x")];
        let expected =
            [IconName::FileText, IconName::FilePen, IconName::Terminal, IconName::Wrench, IconName::Terminal];
        for ((kind, title), expected) in icons.into_iter().zip(expected) {
            assert_eq!(tool_icon(kind, title).path(), expected.path(), "{title}");
        }
    }

    #[test]
    fn durations() {
        assert_eq!(duration_label(12_345), "12.3초");
        assert_eq!(duration_label(59_700), "59.7초");
        assert_eq!(duration_label(125_000), "2분 5초");
    }
}
