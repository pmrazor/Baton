//! How the quick-open dialog looks: its box, its rows, and what it says when there are none.

use std::{
    ops::Range,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::{prelude::*, *};
use gpui_component::{
    Icon,
    input::{Enter, Escape, Input, MoveDown, MoveUp},
};
use gpui_kit_assets::IconName;

use crate::{
    code_lsp::kind_name,
    file_icons,
    fuzzy,
    git_model::relative_time,
    quick_open::{Mode, QuickOpen, Target, mode_of, parse},
    theme::{Tokens, text, tokens},
};

const ROW_HEIGHT: Pixels = px(26.);
const SHOWN_ROWS: usize = 12;

impl QuickOpen {
    fn row(&self, at: usize, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let t = tokens(cx);
        let hit = self.hits.get(at)?;
        let can_choose = hit.can_choose();
        let row = div()
            .id(("quick-open-row", at))
            .debug_selector(|| format!("quick-open-row-{at}"))
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .h(ROW_HEIGHT)
            .px(px(10.))
            .rounded(px(5.))
            .overflow_hidden()
            .whitespace_nowrap()
            .when(can_choose, |d| {
                d.cursor_pointer()
                    .when(self.selected == at, |d| d.bg(t.accent_soft))
                    .when(self.selected != at, |d| d.hover(|d| d.bg(t.hover)))
                    .on_click(cx.listener(move |this, _, window, cx| this.choose(at, window, cx)))
            });
        let icon = |name| Icon::new(name).size(px(13.)).flex_none().text_color(t.muted);
        let small = || div().flex_none().text_size(text(11.)).text_color(t.muted);
        let pill = |text: &'static str| small().px(px(6.)).rounded(px(999.)).bg(t.surface_2).child(text);
        let label = || div().min_w_0().truncate().child(highlighted(&hit.label, &hit.matched, &t));
        Some(match &hit.target {
            Target::Chat(_) => row.child(icon(IconName::MessageSquare)).child(label()),
            Target::File(path) | Target::Line(path) => {
                let (name, in_name, dir, in_dir) = fuzzy::split_path(&hit.label, &hit.matched);
                let name = match (&hit.target, self.line) {
                    (Target::Line(_), Some(line)) => div().flex_none().child(format!("{line}번째 줄로 이동 · {name}")),
                    _ => div().flex_none().child(highlighted(name, &in_name, &t)),
                };
                let folder = div().flex_1().min_w_0().truncate().text_size(text(11.)).text_color(t.muted);
                let muted = t.muted;
                let file_icon = file_icons::element(
                    path,
                    false,
                    false,
                    px(13.),
                    1.0,
                    move || Icon::new(IconName::File).size(px(13.)).flex_none().text_color(muted).into_any_element(),
                    cx,
                );
                row.child(file_icon).child(name).child(folder.child(highlighted(dir, &in_dir, &t)))
            }
            Target::Command(_) => {
                let command = self.commands.get(at)?;
                row.child(icon(IconName::ChevronRight))
                    .child(small().child(command.category.clone()))
                    .child(label().flex_1())
                    .when(!command.shortcut.is_empty(), |d| d.child(small().child(command.shortcut)))
            }
            Target::SearchChats => row.child(icon(IconName::Search)).child(label()),
            &Target::Heading(group) => {
                let chat = &self.found.groups.get(group)?.chat;
                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                let age = relative_time((chat.updated_at / 1000) as i64, now as i64);
                row.child(icon(IconName::MessageSquare))
                    .child(label().font_weight(FontWeight::SEMIBOLD))
                    .when(chat.is_task, |d| d.child(pill("하위 작업")))
                    .child(div().flex_1())
                    .child(small().child(format!("{} · {age}", chat.workspace)))
            }
            &Target::Message(group, message) => {
                // Made only for the rows on screen.
                let snippet = self.found.groups.get(group)?.chat.snippet(message, &self.found.terms)?;
                let text = StyledText::new(snippet.text).with_highlights(marks(snippet.matched, &t));
                row.pl(px(31.))
                    .child(div().flex_1().min_w_0().truncate().text_size(crate::theme::text(12.5)).text_color(t.text_2).child(text))
                    .when(message.is_none(), |d| d.child(pill("제목")))
            }
            Target::More(_) => row.pl(px(31.)).child(small().child(hit.label.clone())),
            &Target::Symbol(at) => {
                let symbol = self.symbols.row(at)?;
                row.pl(px(10. + 16. * symbol.depth.min(8) as f32))
                    .child(label().flex_none().max_w(relative(0.7)))
                    .child(small().flex_1().min_w_0().truncate().child(symbol.detail.clone()))
                    .child(small().child(kind_name(symbol.kind)))
            }
            &Target::FolderSymbol(at) => {
                let symbol = self.symbols.found.get(at)?;
                let path = symbol.relative_path.as_deref().unwrap_or_default();
                let line = symbol.range.map(|range| format!(":{}", range.start.line + 1)).unwrap_or_default();
                let within = symbol.container_name.as_deref().filter(|name| !name.is_empty());
                let within = within.map(|name| format!("{name} · ")).unwrap_or_default();
                row.child(label().flex_none().max_w(relative(0.6)))
                    .child(small().flex_1().min_w_0().truncate().child(format!("{within}{path}{line}")))
                    .child(small().child(kind_name(symbol.kind)))
            }
            &Target::Place(at) => {
                let found = self.symbols.place(at)?;
                let (name, _, dir, _) = fuzzy::split_path(&found.path, &[]);
                let muted = t.muted;
                let file_icon = file_icons::element(
                    &found.path,
                    false,
                    false,
                    px(13.),
                    1.0,
                    move || Icon::new(IconName::File).size(px(13.)).flex_none().text_color(muted).into_any_element(),
                    cx,
                );
                row.child(file_icon)
                    .child(div().flex_none().child(format!("{name}:{}", found.place.line)))
                    .child(div().flex_1().min_w_0().truncate().text_size(text(12.)).text_color(t.text_2).child(found.text.clone()))
                    .child(small().max_w(relative(0.35)).truncate().child(dir.to_owned()))
            }
        })
    }

    /// What is said instead of, or below, the rows.
    fn note(&self, cx: &App) -> Option<String> {
        let typed = self.input.read(cx).value();
        let (mode, query) = mode_of(&typed);
        let nothing = self.hits.is_empty();
        if self.symbols.places.is_some() {
            return nothing.then(|| "일치하는 곳이 없어요.".to_owned());
        }
        let note = match mode {
            Mode::Commands => nothing.then_some("일치하는 명령이 없어요."),
            Mode::Chats if query.is_empty() => Some("찾을 단어를 입력해 주세요"),
            Mode::Chats => (nothing && !self.is_searching()).then_some("일치하는 대화 내용이 없어요."),
            Mode::Symbols | Mode::FolderSymbols if nothing && self.symbols.message.is_some() => {
                return self.symbols.message.clone();
            }
            Mode::Symbols if self.is_asking() => Some("심볼을 불러오는 중…"),
            Mode::Symbols => nothing.then_some("일치하는 심볼이 없어요."),
            Mode::FolderSymbols if self.is_searching() => nothing.then_some("찾는 중…"),
            Mode::FolderSymbols => nothing.then_some("일치하는 심볼이 없어요."),
            Mode::Names if self.error.is_some() => return self.error.clone(),
            Mode::Names if typed.trim() == ":" => Some("이동할 줄 번호를 입력해 주세요"),
            Mode::Names if parse(query).0.is_empty() && self.line.is_some() => {
                nothing.then_some("앞에 열어 둔 파일이 없어요.")
            }
            Mode::Names if self.loading => Some("파일을 불러오는 중…"),
            Mode::Names => (nothing && !self.is_searching()).then_some("찾는 항목이 없어요."),
        };
        note.map(str::to_owned)
    }
}

fn marks(ranges: Vec<Range<usize>>, t: &Tokens) -> impl Iterator<Item = (Range<usize>, HighlightStyle)> + use<> {
    let style =
        HighlightStyle { color: Some(t.accent.into()), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    ranges.into_iter().map(move |range| (range, style))
}

fn highlighted(text: &str, matched: &[usize], t: &Tokens) -> StyledText {
    StyledText::new(text.to_owned()).with_highlights(marks(fuzzy::byte_ranges(text, matched), t))
}

impl Render for QuickOpen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let height = ROW_HEIGHT * self.hits.len().min(SHOWN_ROWS) as f32;
        let list = uniform_list(
            "quick-open-rows",
            self.hits.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range.filter_map(|at| this.row(at, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .h(height.min(window.viewport_size().height * 0.6));
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(4.))
            .p(px(6.))
            .text_size(text(13.))
            .text_color(t.text)
            // The input passes Enter on; left alone it would be typed over a selection.
            .on_action(|_: &Enter, _, _| {})
            // Before the input, which would move its cursor or commit marked text.
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(true, cx);
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                let composing = this.input.update(cx, |input, cx| input.marked_text_range(window, cx).is_some());
                if !composing {
                    cx.stop_propagation();
                    this.close(window, cx);
                }
            }))
            .child(Input::new(&self.input).focus_bordered(false))
            .child(list)
            .when_some(self.note(cx), |d, note| {
                d.child(div().px(px(10.)).py(px(4.)).text_size(text(12.)).text_color(t.muted).child(note))
            })
    }
}
