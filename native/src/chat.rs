//! The chat pane: a virtualised transcript plus the composer.
//!
//! Every turn is flattened into rows (message, process header, one row per step, answer, …), so an
//! expanded "작업 과정" with hundreds of tool calls stays virtualised too.

use std::time::Duration;

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, h_flex,
    input::{InputEvent, Textarea, TextareaState},
    message_scroller::{MessageScroller, MessageScrollerState},
    text::{TextView, TextViewState},
    v_flex,
};

use crate::transcript::{Item, Transcript, Turn, group_turns};

pub const CHUNK_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, PartialEq)]
enum Row {
    User(usize),
    Marker(usize, usize),
    ProcessHead(usize),
    Step(usize, usize),
    Answer(usize),
    Notice(usize, usize),
}

struct TurnView {
    turn: Turn,
    open: bool,
    /// The parsed answer. Kept for the whole session: a text view parses more than 4 KB in the
    /// background, so building it on scroll would show an empty row first.
    answer: Option<Entity<TextViewState>>,
}

pub struct ChatView {
    title: SharedString,
    turns: Vec<TurnView>,
    rows: Vec<Row>,
    scroller: Entity<MessageScrollerState>,
    composer: Entity<TextareaState>,
    stream: Option<Task<()>>,
    _composer_events: Subscription,
}

fn turn_rows(ix: usize, view: &TurnView) -> Vec<Row> {
    let turn = &view.turn;
    let mut rows = Vec::new();
    rows.extend(turn.user.is_some().then_some(Row::User(ix)));
    rows.extend((0..turn.markers.len()).map(|i| Row::Marker(ix, i)));
    if !turn.process.is_empty() {
        rows.push(Row::ProcessHead(ix));
        if view.open {
            rows.extend((0..turn.process.len()).map(|i| Row::Step(ix, i)));
        }
    }
    rows.extend(view.answer.is_some().then_some(Row::Answer(ix)));
    rows.extend((0..turn.notices.len()).map(|i| Row::Notice(ix, i)));
    rows
}

impl ChatView {
    pub fn new(transcript: Transcript, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let turns: Vec<TurnView> = group_turns(transcript.items)
            .into_iter()
            .map(|mut turn| {
                let answer = turn.answer.take().map(|text| cx.new(|cx| TextViewState::markdown(&text, cx)));
                TurnView { turn, open: false, answer }
            })
            .collect();
        let rows: Vec<Row> = turns.iter().enumerate().flat_map(|(ix, t)| turn_rows(ix, t)).collect();
        let scroller = cx.new(|cx| MessageScrollerState::new(rows.len(), cx));
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder("메시지를 입력해 주세요")
        });
        let events = cx.subscribe_in(&composer, window, |this, _, event, window, cx| {
            // With `submit_on_enter`, Shift+Enter has already inserted its newline.
            if let InputEvent::PressEnter { shift: false, .. } = event {
                this.send(window, cx);
            }
        });
        Self {
            title: transcript.title.into(),
            turns,
            rows,
            scroller,
            composer,
            stream: None,
            _composer_events: events,
        }
    }

    pub fn composer(&self) -> &Entity<TextareaState> {
        &self.composer
    }

    /// The text of every message the user sent, oldest first.
    #[cfg(test)]
    fn user_messages(&self) -> Vec<&str> {
        self.turns
            .iter()
            .filter_map(|t| match &t.turn.user {
                Some(Item::User { text }) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The input method gets Enter first; if it still holds marked text, Enter belongs to it.
        let text = self.composer.update(cx, |composer, cx| {
            let composing = composer.marked_text_range(window, cx).is_some();
            (!composing).then(|| composer.value().trim().to_owned())
        });
        let Some(text) = text.filter(|t| !t.is_empty()) else { return };
        self.composer.update(cx, |composer, cx| composer.set_value("", window, cx));

        let turn = Turn { user: Some(Item::User { text }), ..Turn::default() };
        self.turns.push(TurnView { turn, open: false, answer: None });
        self.rows.push(Row::User(self.turns.len() - 1));
        self.scroller.update(cx, |scroller, cx| {
            scroller.append(1, cx);
            scroller.scroll_to_end(cx);
        });
        self.stream = Some(cx.spawn(async move |this, cx| {
            for chunk in demo_answer() {
                cx.background_executor().timer(CHUNK_INTERVAL).await;
                if this.update(cx, |this, cx| this.append_chunk(&chunk, cx)).is_err() {
                    return;
                }
            }
        }));
        cx.notify();
    }

    /// Appends streamed markdown to the last turn's answer, creating the answer if there is none.
    pub fn append_chunk(&mut self, chunk: &str, cx: &mut Context<Self>) {
        let Some(turn) = self.turns.last_mut() else { return };
        if let Some(answer) = &turn.answer {
            answer.update(cx, |answer, cx| answer.push_str(chunk, cx));
            return;
        }
        turn.answer = Some(cx.new(|cx| TextViewState::markdown(chunk, cx)));
        self.sync_rows(self.turns.len() - 1, cx);
    }

    /// The last answer's source as currently parsed, i.e. what the next frame paints.
    pub fn painted_answer_len(&self, cx: &App) -> usize {
        let answer = self.turns.last().and_then(|t| t.answer.as_ref());
        answer.map_or(0, |a| a.read(cx).rendered_text().source().len())
    }

    /// The row at the top of the viewport.
    pub fn top_row(&self, cx: &App) -> usize {
        self.scroller.read(cx).logical_scroll_top().item_ix
    }

    /// Replaces the rows of one turn after its shape changed.
    fn sync_rows(&mut self, ix: usize, cx: &mut Context<Self>) {
        let is_own = |row: &Row| match *row {
            Row::User(t) | Row::ProcessHead(t) | Row::Answer(t) => t == ix,
            Row::Marker(t, _) | Row::Step(t, _) | Row::Notice(t, _) => t == ix,
        };
        let Some(start) = self.rows.iter().position(is_own) else { return };
        let old = self.rows[start..].iter().take_while(|r| is_own(r)).count();
        let new = turn_rows(ix, &self.turns[ix]);
        // Splice only what differs, so unchanged rows keep their measured height.
        let same = self.rows[start..start + old].iter().zip(&new).take_while(|(a, b)| a == b).count();
        let count = new.len() - same;
        let changed = start + same..start + old;
        self.rows.splice(changed.clone(), new.into_iter().skip(same));
        self.scroller.update(cx, |scroller, cx| scroller.splice(changed, count, cx));
        cx.notify();
    }

    fn toggle_process(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.turns[ix].open = !self.turns[ix].open;
        self.sync_rows(ix, cx);
    }

    fn render_row(&mut self, row_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(&row) = self.rows.get(row_ix) else { return Empty.into_any_element() };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let line = |text: String, color: Hsla| {
            div().py_1().text_size(px(13.)).text_color(color).child(text).into_any_element()
        };
        match row {
            Row::User(t) => {
                let (label, text) = match &self.turns[t].turn.user {
                    Some(Item::User { text }) => (None, text.clone()),
                    Some(Item::Brief { label, text }) => (Some(label.clone()), text.clone()),
                    _ => (None, String::new()),
                };
                v_flex()
                    .items_end()
                    .gap_1()
                    .pt_6()
                    .pb_3()
                    .children(label.map(|l| div().text_size(px(12.)).text_color(muted).child(l)))
                    .child(
                        div()
                            .max_w(relative(0.78))
                            .px_4()
                            .py(px(10.))
                            .rounded(px(20.))
                            .bg(theme.secondary)
                            .text_size(px(15.))
                            .child(text),
                    )
                    .into_any_element()
            }
            Row::Marker(t, i) => {
                let done = matches!(&self.turns[t].turn.markers[i], Item::Compaction { status } if status == "completed");
                line(if done { "이전 대화를 요약했어요" } else { "이전 대화를 요약하지 못했어요" }.into(), muted)
            }
            Row::ProcessHead(t) => {
                let view = &self.turns[t];
                let icon = if view.open { IconName::ChevronDown } else { IconName::ChevronRight };
                h_flex()
                    .id(("process", t))
                    .gap_2()
                    .py_1()
                    .text_color(muted)
                    .hover(|s| s.text_color(theme.foreground))
                    .cursor_pointer()
                    .child(format!("작업 과정 · {}단계", view.turn.process.len()))
                    .child(Icon::new(icon).size(px(14.)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_process(t, cx)))
                    .into_any_element()
            }
            Row::Step(t, i) => div()
                .ml_2()
                .pl_4()
                .border_l_2()
                .border_color(theme.border)
                .child(match &self.turns[t].turn.process[i] {
                    Item::Tool { title, status } => h_flex()
                        .gap_2()
                        .py_1()
                        .text_size(px(13.))
                        .text_color(muted)
                        .child(div().flex_1().min_w_0().truncate().child(first_line(title)))
                        .child(status_label(status))
                        .into_any_element(),
                    Item::Assistant { text } => {
                        markdown(TextView::markdown(("note", row_ix), text.clone())).text_size(px(13.5)).into_any_element()
                    }
                    Item::Thought { text } => line(text.clone(), muted),
                    Item::Plan { entries } => {
                        let mark = |status: &str| if status == "completed" { "✓" } else { "·" };
                        let lines: Vec<_> = entries.iter().map(|(text, s)| format!("{} {text}", mark(s))).collect();
                        line(lines.join("\n"), muted)
                    }
                    _ => Empty.into_any_element(),
                })
                .into_any_element(),
            Row::Answer(t) => match &self.turns[t].answer {
                Some(state) => markdown(TextView::new(state)).py_2().text_size(px(15.)).into_any_element(),
                None => Empty.into_any_element(),
            },
            Row::Notice(t, i) => match &self.turns[t].turn.notices[i] {
                Item::Notice { text, error } => line(text.clone(), if *error { theme.danger } else { muted }),
                _ => Empty.into_any_element(),
            },
        }
    }
}

/// Selectable markdown whose links open in the system browser; other schemes are ignored.
fn markdown(view: TextView) -> TextView {
    view.selectable(true).line_height(relative(1.7)).on_link_click(|url, _, _, cx| {
        if ["https://", "http://", "mailto:"].iter().any(|scheme| url.starts_with(scheme)) {
            cx.open_url(url);
        }
    })
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().to_owned()
}

fn status_label(status: &str) -> &'static str {
    match status {
        "completed" => "완료",
        "failed" => "실패",
        "in_progress" => "실행 중",
        "cancelled" => "취소됨",
        _ => "대기 중",
    }
}

impl Render for ChatView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .child(
                div()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .truncate()
                    .child(self.title.clone()),
            )
            .child(
                div().flex_1().min_h_0().child(
                    MessageScroller::new("chat", self.scroller.clone(), move |ix, _, cx| {
                        this.update(cx, |this, cx| this.render_row(ix, cx))
                    })
                    .with_row_style(StyleRefinement::default().px(px(24.)).pb(px(0.)))
                    .with_jump_button_label("맨 아래로"),
                ),
            )
            .child(div().p_3().child(Textarea::new(&self.composer).rounded(px(14.))))
    }
}

/// A canned markdown answer cut into small pieces, as an agent would stream it.
fn demo_answer() -> Vec<String> {
    let text = "## 시험 답변이에요\n\n에이전트가 연결돼 있지 않아서 **미리 써 둔 글**을 흘려보내고 있어요.\n\n\
        1. 목록도 있고\n2. `인라인 코드`도 있고\n3. [링크](https://zed.dev)도 있어요\n\n\
        ```rust\nfn main() {\n    let 이름 = \"바통\";\n    println!(\"안녕, {이름}!\");\n}\n```\n\n\
        | 항목 | 값 |\n| --- | --- |\n| 조각 간격 | 16 ms |\n| 조각 크기 | 6글자 |\n\n\
        ```ts\nexport const add = (a: number, b: number) => a + b;\n```\n\n여기까지예요.\n";
    let chars: Vec<char> = text.chars().collect();
    chars.chunks(6).map(|c| c.iter().collect()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::Root;
    // `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
    use std::prelude::v1::test;

    fn open(items: Vec<Item>, cx: &mut TestAppContext) -> (Entity<ChatView>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let mut chat = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| ChatView::new(Transcript { title: "예시".into(), items }, window, cx));
            chat = Some(view.clone());
            view.read(cx).composer.clone().update(cx, |composer, cx| composer.focus(window, cx));
            Root::new(view, window, cx)
        });
        (chat.unwrap(), cx)
    }

    /// What macOS does while a syllable is composed: the marked text is replaced in place.
    fn mark(chat: &Entity<ChatView>, text: &str, cx: &mut VisualTestContext) {
        let composer = chat.read_with(cx, |chat, _| chat.composer.clone());
        composer.update_in(cx, |c, window, cx| c.replace_and_mark_text_in_range(None, text, None, window, cx));
    }

    fn commit(chat: &Entity<ChatView>, text: &str, cx: &mut VisualTestContext) {
        let composer = chat.read_with(cx, |chat, _| chat.composer.clone());
        composer.update_in(cx, |c, window, cx| c.replace_text_in_range(None, text, window, cx));
    }

    #[gpui::test]
    fn enter_sends_only_after_the_syllable_is_committed(cx: &mut TestAppContext) {
        let (chat, cx) = open(vec![], cx);
        for step in ["ㅎ", "하", "한"] {
            mark(&chat, step, cx);
        }
        cx.simulate_keystrokes("enter");
        assert!(chat.read_with(cx, |chat, _| chat.user_messages().is_empty()));

        commit(&chat, "한", cx);
        for step in ["ㄱ", "그", "글"] {
            mark(&chat, step, cx);
        }
        commit(&chat, "글", cx);
        cx.simulate_keystrokes("enter");
        chat.read_with(cx, |chat, cx| {
            assert_eq!(chat.user_messages(), ["한글"]);
            assert_eq!(chat.composer.read(cx).value(), "");
        });
    }

    #[gpui::test]
    fn shift_enter_makes_a_new_line(cx: &mut TestAppContext) {
        let (chat, cx) = open(vec![], cx);
        commit(&chat, "하나", cx);
        cx.simulate_keystrokes("shift-enter");
        commit(&chat, "둘", cx);
        assert!(chat.read_with(cx, |chat, _| chat.user_messages().is_empty()));
        cx.simulate_keystrokes("enter");
        chat.read_with(cx, |chat, _| assert_eq!(chat.user_messages(), ["하나\n둘"]));
    }

    #[gpui::test]
    fn streaming_follows_the_tail_until_the_user_scrolls_up(cx: &mut TestAppContext) {
        let items = (0..60).map(|i| Item::User { text: format!("질문 {i}") }).collect();
        let (chat, cx) = open(items, cx);
        let top = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            chat.read_with(cx, |chat, cx| chat.scroller.read(cx).logical_scroll_top())
        };
        let stream = |cx: &mut VisualTestContext| {
            for _ in 0..40 {
                chat.update(cx, |chat, cx| chat.append_chunk("- 줄\n", cx));
                cx.run_until_parked();
            }
        };
        let before = top(cx);
        stream(cx);
        let followed = top(cx);
        assert!(followed.item_ix > before.item_ix, "{before:?} -> {followed:?}");

        cx.simulate_event(ScrollEvent {
            position: point(px(200.), px(200.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(300.))),
            ..Default::default()
        });
        let scrolled = top(cx);
        assert!(scrolled.item_ix < followed.item_ix, "{followed:?} -> {scrolled:?}");
        stream(cx);
        let after = top(cx);
        assert_eq!((scrolled.item_ix, scrolled.offset_in_item), (after.item_ix, after.offset_in_item));
    }

    #[gpui::test]
    fn the_process_group_opens_and_closes(cx: &mut TestAppContext) {
        let tool = |i| Item::Tool { title: format!("Read {i}"), status: "completed".into() };
        let mut items = vec![Item::User { text: "질문".into() }];
        items.extend((0..5).map(tool));
        items.push(Item::Assistant { text: "답".into() });
        let (chat, cx) = open(items, cx);
        let rows = |cx: &mut VisualTestContext| {
            chat.read_with(cx, |chat, cx| (chat.rows.len(), chat.scroller.read(cx).item_count()))
        };
        assert_eq!(rows(cx), (3, 3));
        chat.update(cx, |chat, cx| chat.toggle_process(0, cx));
        assert_eq!(rows(cx), (8, 8));
        chat.update(cx, |chat, cx| chat.toggle_process(0, cx));
        assert_eq!(rows(cx), (3, 3));
    }
}
