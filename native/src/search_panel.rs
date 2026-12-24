//! Text search in the folder. Every folder keeps its own query and results.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    time::Duration,
};

use baton_bridge::{FsError, LineMatch, SearchOptions, SearchResult};
use gpui::{prelude::*, *};
use gpui_component::{
    Icon, Sizable as _,
    input::{Enter, Input, InputEvent, InputState, MoveDown, MoveUp},
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, CodeEvent, Doc, Place},
    shell_menu::Trigger,
    theme::{Tokens, tokens},
};

const DEBOUNCE: Duration = Duration::from_millis(250);
const ROW_HEIGHT: Pixels = px(22.);
/// A first match further into the line than this has the head of the line cut off.
const HEAD_LIMIT: usize = 24;
const HEAD_KEPT: usize = 12;

/// What is searched for.
#[derive(Clone, Default, PartialEq)]
struct Request {
    query: String,
    include: String,
    exclude: String,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
}

impl Request {
    fn options(&self) -> SearchOptions {
        SearchOptions {
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            regex: self.regex,
            include: self.include.clone(),
            exclude: self.exclude.clone(),
            max_results: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Row {
    File(usize),
    Line(usize, usize),
}

/// A row by what it shows, to find it again in new results.
type RowId = (String, Option<usize>);

#[derive(Default)]
struct Folder {
    request: Request,
    /// The inputs for files to include and exclude are shown.
    globs: bool,
    /// The request `reply` answers.
    answered: Option<Request>,
    reply: Option<Result<SearchResult, FsError>>,
    collapsed: HashSet<String>,
    rows: Vec<Row>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
}

impl Folder {
    fn result(&self) -> Option<&SearchResult> {
        self.reply.as_ref()?.as_ref().ok()
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::new();
        if let Some(Ok(result)) = &self.reply {
            for (file, found) in result.files.iter().enumerate() {
                rows.push(Row::File(file));
                if !self.collapsed.contains(&found.path) {
                    rows.extend((0..found.matches.len()).map(|line| Row::Line(file, line)));
                }
            }
        }
        self.selected = self.selected.filter(|&at| at < rows.len());
        self.rows = rows;
    }

    fn id(&self, row: Row) -> Option<RowId> {
        let files = &self.result()?.files;
        Some(match row {
            Row::File(file) => (files.get(file)?.path.clone(), None),
            Row::Line(file, line) => {
                let file = files.get(file)?;
                (file.path.clone(), Some(file.matches.get(line)?.line))
            }
        })
    }

    fn forget_results(&mut self) {
        (self.answered, self.reply, self.selected) = (None, None, None);
        self.collapsed.clear();
        self.rows.clear();
    }
}

pub struct SearchPanel {
    code: Entity<Code>,
    query: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    folder: Option<String>,
    folders: HashMap<String, Folder>,
    /// Waits for the typing to stop.
    typing: Option<Task<()>>,
    /// The request on its way.
    running: Option<Request>,
    /// Counts the searches started; only the last one's reply is used.
    generation: u64,
    /// The disk changed while searching: look once more.
    again: bool,
    _subscriptions: Vec<Subscription>,
}

impl SearchPanel {
    pub fn new(code: Entity<Code>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |placeholder: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let query = input("검색");
        let include = input("예: src/**, *.ts");
        let exclude = input("예: dist, *.lock");
        let mut subscriptions = vec![
            cx.observe_in(&code, window, |this, _, window, cx| this.sync_folder(window, cx)),
            cx.subscribe(&code, |this, _, event: &CodeEvent, cx| {
                if let CodeEvent::DiskChanged { folder } = event
                    && this.folder.as_ref() == Some(folder)
                {
                    this.refresh(cx);
                }
            }),
        ];
        for state in [&query, &include, &exclude] {
            let is_query = *state == query;
            subscriptions.push(cx.subscribe_in(state, window, move |this, state, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => this.edited(cx),
                    InputEvent::PressEnter { .. } => {
                        // Enter belongs to the input method while it is composing.
                        if state.update(cx, |state, cx| state.marked_text_range(window, cx).is_none()) {
                            this.submit(is_query, cx);
                        }
                    }
                    _ => {}
                }
            }));
        }
        let mut this = Self {
            code,
            query,
            include,
            exclude,
            folder: None,
            folders: HashMap::new(),
            typing: None,
            running: None,
            generation: 0,
            again: false,
            _subscriptions: subscriptions,
        };
        this.sync_folder(window, cx);
        this
    }

    /// Gives the keyboard to the query.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |query, cx| {
            query.focus(window, cx);
            query.select_all(window, cx);
        });
    }

    fn current(&self) -> Option<&Folder> {
        self.folders.get(self.folder.as_ref()?)
    }

    fn current_mut(&mut self) -> Option<&mut Folder> {
        let folder = self.folder.clone()?;
        Some(self.folders.entry(folder).or_default())
    }

    fn sync_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.code.read(cx).folder().map(str::to_owned);
        if folder == self.folder {
            return;
        }
        self.folder = folder;
        let request = self.current_mut().map(|data| data.request.clone()).unwrap_or_default();
        for (input, value) in
            [(&self.query, request.query), (&self.include, request.include), (&self.exclude, request.exclude)]
        {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        self.run(cx);
        cx.notify();
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let (query, include, exclude) = (text(&self.query), text(&self.include), text(&self.exclude));
        let Some(data) = self.current_mut() else { return };
        let request = Request { query, include, exclude, ..data.request.clone() };
        if request == data.request {
            return;
        }
        data.request = request;
        if data.request.query.is_empty() {
            self.run(cx);
            return;
        }
        self.typing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.run(cx));
        }));
        cx.notify();
    }

    fn toggle(&mut self, change: impl FnOnce(&mut Request), cx: &mut Context<Self>) {
        if let Some(data) = self.current_mut() {
            change(&mut data.request);
            self.run(cx);
        }
    }

    /// Enter: searches at once, or opens the selected result of what is already searched.
    fn submit(&mut self, from_query: bool, cx: &mut Context<Self>) {
        let Some(data) = self.current() else { return };
        let request = Some(&data.request);
        if self.typing.is_some() || (data.answered.as_ref() != request && self.running.as_ref() != request) {
            self.run(cx);
        } else if from_query {
            let at = data.selected.or_else(|| data.rows.iter().position(|row| matches!(row, Row::Line(..))));
            if let Some(at) = at {
                self.activate(at, cx);
            }
        }
    }

    /// Searches again without clearing anything: the files changed.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.again = true;
        } else if self.typing.is_none() {
            self.run(cx);
        }
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        self.typing = None;
        self.running = None;
        self.again = false;
        self.generation += 1;
        let Some(folder) = self.folder.clone() else { return };
        let data = self.folders.entry(folder.clone()).or_default();
        let request = data.request.clone();
        cx.notify();
        if request.query.is_empty() {
            data.forget_results();
            return;
        }
        self.running = Some(request.clone());
        let generation = self.generation;
        let work = self.code.read(cx).work.clone();
        cx.spawn(async move |this, cx| {
            let reply = work.search(&folder, &request.query, request.options()).await;
            let _ = this.update(cx, |this, cx| {
                // A later search has replaced this one, which also stopped it half way.
                if generation == this.generation {
                    this.answer(folder, request, reply, cx);
                }
            });
        })
        .detach();
    }

    fn answer(
        &mut self,
        folder: String,
        request: Request,
        reply: Result<SearchResult, FsError>,
        cx: &mut Context<Self>,
    ) {
        self.running = None;
        let data = self.folders.entry(folder).or_default();
        let same = data.answered.as_ref() == Some(&request);
        let selected = data.selected.and_then(|at| data.id(*data.rows.get(at)?)).filter(|_| same);
        if !same {
            data.collapsed.clear();
            data.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        data.answered = Some(request);
        data.reply = Some(reply);
        data.selected = None;
        data.rebuild_rows();
        data.selected = selected.and_then(|id| data.rows.iter().position(|&row| data.id(row).as_ref() == Some(&id)));
        if std::mem::take(&mut self.again) {
            self.run(cx);
        }
        cx.notify();
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(data) = self.current_mut() else { return };
        let Some(last) = data.rows.len().checked_sub(1) else { return };
        let at = match data.selected {
            None if down => 0,
            None => last,
            Some(at) if down => (at + 1).min(last),
            Some(at) => at.saturating_sub(1),
        };
        data.selected = Some(at);
        data.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// A click or Enter on a row: folds a file, or opens a line.
    fn activate(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(data) = self.current_mut() else { return };
        let Some(&row) = data.rows.get(at) else { return };
        let Some((path, _)) = data.id(row) else { return };
        data.selected = Some(at);
        cx.notify();
        match row {
            Row::File(_) => {
                if !data.collapsed.remove(&path) {
                    data.collapsed.insert(path);
                }
                data.rebuild_rows();
            }
            Row::Line(file, line) => {
                let found = data.result().map(|result| result.files[file].matches[line].clone());
                if let Some(found) = found {
                    self.open(path, found, cx);
                }
            }
        }
    }

    fn open(&mut self, path: String, found: LineMatch, cx: &mut Context<Self>) {
        let line = found.line;
        let code = self.code.clone();
        let open = move |path: String, column, cx: &mut App| {
            code.update(cx, |code, cx| code.open(Doc::file(path), Some(Place { line, column }), cx));
        };
        if let Some(column) = column_from_preview(&found) {
            open(path, column, cx);
            return;
        }
        // The head of a long line was cut off: count its characters in the file.
        let Some(folder) = self.folder.clone() else { return };
        let read = self.code.read(cx).work.read_file(&folder, &path);
        cx.spawn(async move |this, cx| {
            let content = read.await.ok();
            let text = content.as_ref().and_then(|content| content.text.lines().nth(line - 1));
            let column = text.map_or(found.column, |text| column_in_line(text, found.column));
            let _ = this.update(cx, |this, cx| {
                if this.folder == Some(folder) {
                    open(path, column, cx);
                }
            });
        })
        .detach();
    }

    fn form(&self, data: &Folder, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let toggle = |id, label: &'static str, name: &'static str, on: bool| {
            let mut button = Trigger::new(id)
                .justify_center()
                .h(px(18.))
                .min_w(px(20.))
                .px(px(2.))
                .rounded(px(4.))
                .text_size(px(11.))
                .cursor_pointer()
                .text_color(if on { t.accent } else { t.muted })
                .when(on, |d| d.bg(t.accent_soft))
                .named(name)
                .child(label);
            button.hovered = (!on).then(|| (t.hover.into(), t.text.into()));
            button
        };
        let request = &data.request;
        let toggles = div()
            .flex()
            .flex_none()
            .gap(px(1.))
            .child(
                toggle("search-case", "Aa", "대소문자 구분", request.case_sensitive)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(|r| r.case_sensitive = !r.case_sensitive, cx))),
            )
            .child(
                toggle("search-word", "ab", "단어 단위", request.whole_word)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(|r| r.whole_word = !r.whole_word, cx))),
            )
            .child(
                toggle("search-regex", ".*", "정규식", request.regex)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(|r| r.regex = !r.regex, cx))),
            );
        let filtered = !request.include.trim().is_empty() || !request.exclude.trim().is_empty();
        let name = if data.globs { "파일 조건 숨기기" } else { "파일 조건 보기" };
        let more = toggle("search-globs", "…", name, data.globs || filtered).on_click(cx.listener(|this, _, _, cx| {
            if let Some(data) = this.current_mut() {
                data.globs = !data.globs;
                cx.notify();
            }
        }));
        let query = div()
            .flex()
            .items_center()
            .gap(px(4.))
            // The input passes Enter on; left alone it would be typed over a selected query.
            .on_action(|_: &Enter, _, _| {})
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(true, cx);
            }))
            .child(div().flex_1().min_w_0().child(Input::new(&self.query).small().suffix(toggles)))
            .child(more);
        let glob = |label: &'static str, input: &Entity<InputState>| {
            div()
                .on_action(|_: &Enter, _, _| {})
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(11.)).text_color(t.muted).child(label))
                .child(Input::new(input).small())
        };
        let error = data.reply.as_ref().and_then(|reply| reply.as_ref().err());
        let error = error.filter(|error| error.kind == "invalid_query");
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .px(px(8.))
            .py(px(6.))
            .text_size(px(12.))
            .child(query)
            .when_some(error, |d, error| {
                let line = div().debug_selector(|| "search-query-error".into()).text_color(t.danger);
                d.child(line.child(error.message.clone()))
            })
            .when(data.globs, |d| d.child(glob("포함할 파일", &self.include)).child(glob("제외할 파일", &self.exclude)))
    }

    fn body(&self, data: &Folder, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let note =
            |text: String, color: Rgba| div().px(px(10.)).py(px(4.)).text_size(px(12.)).text_color(color).child(text);
        let result = match &data.reply {
            _ if data.request.query.is_empty() => return div().into_any_element(),
            Some(Ok(result)) => result,
            // Shown under the input.
            Some(Err(error)) if error.kind == "invalid_query" => return div().into_any_element(),
            Some(Err(error)) => return note(error.message.clone(), t.danger).into_any_element(),
            None => return note("검색 중…".into(), t.muted).into_any_element(),
        };
        let list = uniform_list(
            "search-rows",
            data.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range.filter_map(|at| this.row(at, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&data.scroll)
        .flex_1()
        .min_h_0();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(note(summary(result), t.muted))
            .when(result.truncated, |d| d.child(note("결과가 많아서 일부만 보여요".into(), t.warn)))
            .child(list)
            .into_any_element()
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let t = tokens(cx);
        let data = self.current()?;
        let files = &data.result()?.files;
        let base = div()
            .id(("search-row", at))
            .debug_selector(|| format!("search-row-{at}"))
            .flex()
            .items_center()
            .gap(px(4.))
            .w_full()
            .h(ROW_HEIGHT)
            .pr(px(8.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_size(px(12.))
            .cursor_pointer()
            .when(data.selected == Some(at), |d| d.bg(t.accent_soft))
            .when(data.selected != Some(at), |d| d.hover(|d| d.bg(t.hover)))
            .on_click(cx.listener(move |this, _, _, cx| this.activate(at, cx)));
        Some(match *data.rows.get(at)? {
            Row::File(file) => {
                let file = files.get(file)?;
                let (dir, name) = file.path.rsplit_once('/').unwrap_or(("", &file.path));
                file_row(base, &t, name, dir, file.matches.len(), data.collapsed.contains(&file.path))
            }
            Row::Line(file, line) => {
                let (text, ranges) = shown_preview(files.get(file)?.matches.get(line)?);
                let style = HighlightStyle { background_color: Some(t.selection.into()), ..Default::default() };
                let text = StyledText::new(text).with_highlights(ranges.into_iter().map(|range| (range, style)));
                base.pl(px(24.)).text_color(t.text_2).child(text)
            }
        })
    }
}

fn file_row(base: Stateful<Div>, t: &Tokens, name: &str, dir: &str, count: usize, collapsed: bool) -> Stateful<Div> {
    let chevron = if collapsed { IconName::ChevronRight } else { IconName::ChevronDown };
    base.pl(px(6.))
        .child(Icon::new(chevron).size(px(12.)).text_color(t.muted))
        .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(name.to_owned()))
        .child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(t.muted).child(dir.to_owned()))
        .child(div().flex_none().px(px(5.)).rounded(px(6.)).bg(t.surface_3).text_size(px(10.)).child(count.to_string()))
}

fn summary(result: &SearchResult) -> String {
    if result.files.is_empty() {
        return "결과가 없어요".into();
    }
    let matches = result.files.iter().flat_map(|file| &file.matches);
    let count: usize = matches.map(|found| found.ranges.len().max(1)).sum();
    format!("{}개 파일에서 {count}개 결과", result.files.len())
}

/// The byte offset of a UTF-16 offset in `text`; one inside a surrogate pair goes to the start of
/// its character, or with `up` to its end.
fn byte_at(text: &str, utf16: usize, up: bool) -> usize {
    let mut seen = 0;
    for (at, c) in text.char_indices() {
        if seen >= utf16 || (!up && seen + c.len_utf16() > utf16) {
            return at;
        }
        seen += c.len_utf16();
    }
    text.len()
}

/// The 1-based character column of the first match, unless the preview doesn't start the line.
/// Only the indentation is missing from it then, and that is one UTF-16 unit per character.
fn column_from_preview(found: &LineMatch) -> Option<usize> {
    if found.preview.starts_with('…') {
        return None;
    }
    let start = found.ranges.first()?[0];
    let indent = found.column.checked_sub(start + 1)?;
    Some(indent + found.preview[..byte_at(&found.preview, start, false)].chars().count() + 1)
}

/// The 1-based character column of a 1-based UTF-16 column.
fn column_in_line(line: &str, utf16_column: usize) -> usize {
    line[..byte_at(line, utf16_column.saturating_sub(1), false)].chars().count() + 1
}

/// The line as drawn and the byte ranges to highlight in it. The side bar is narrow, so a long head
/// before the first match is left out.
fn shown_preview(found: &LineMatch) -> (String, Vec<Range<usize>>) {
    let mut text = found.preview.replace('\t', " ");
    let mut ranges: Vec<Range<usize>> = found
        .ranges
        .iter()
        .map(|&[start, end]| byte_at(&text, start, false)..byte_at(&text, end, true))
        .filter(|range| range.start < range.end)
        .collect();
    let head = ranges.first().map_or("", |first| &text[..first.start]);
    let length = head.chars().count();
    if length > HEAD_LIMIT
        && let Some((cut, _)) = head.char_indices().nth(length - HEAD_KEPT)
    {
        text.replace_range(..cut, "…");
        for range in &mut ranges {
            *range = range.start - cut + '…'.len_utf8()..range.end - cut + '…'.len_utf8();
        }
    }
    (text, ranges)
}

impl Render for SearchPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(30.))
            .px(px(10.))
            .border_b_1()
            .border_color(t.border)
            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_2).child("검색"));
        let panel = div().flex().flex_col().size_full().min_w_0().min_h_0().bg(t.sidebar).text_color(t.text);
        let Some(data) = self.current() else {
            let none = div().px(px(12.)).py(px(8.)).text_size(px(12.)).text_color(t.muted);
            return panel.child(header).child(none.child("열린 폴더가 없어요."));
        };
        panel.child(header).child(self.form(data, cx)).child(self.body(data, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::tests::{TempFolder, code_on};
    use gpui_component::Root;
    use std::{cell::RefCell, prelude::v1::test, rc::Rc};

    fn found(preview: &str, column: usize, ranges: &[[usize; 2]]) -> LineMatch {
        LineMatch { line: 1, column, preview: preview.into(), ranges: ranges.to_vec() }
    }

    #[test]
    fn utf16_offsets_become_bytes_and_characters() {
        let line = "  한글😀 찾기 😀";
        // UTF-16: two spaces, 한, 글, 😀 (two units), space, 찾 at 7.
        let preview = found(line.trim_start(), 8, &[[5, 7]]);
        let (text, ranges) = shown_preview(&preview);
        assert_eq!(&text[ranges[0].clone()], "찾기");
        assert_eq!(column_from_preview(&preview), Some(7));
        assert_eq!(column_in_line(line, 8), 7);

        assert_eq!(&line[byte_at(line, 5, false)..byte_at(line, 5, true)], "😀", "inside a pair");
        assert_eq!(byte_at(line, 99, false), line.len());
        assert_eq!(column_from_preview(&found("…x", 90, &[[1, 2]])), None);
    }

    #[test]
    fn a_long_head_is_cut_before_the_match() {
        let line = format!("{}😀끝", "가".repeat(40));
        let (text, ranges) = shown_preview(&found(&line, 41, &[[40, 42]]));
        assert!(text.starts_with('…') && text.chars().count() == HEAD_KEPT + 3, "{text}");
        assert_eq!(&text[ranges[0].clone()], "😀");
    }

    /// Core stops the running search when another starts, so tests that search take turns.
    static SEARCHING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn mount(code: Entity<Code>, cx: &mut TestAppContext) -> (Entity<SearchPanel>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let mut panel = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| SearchPanel::new(code.clone(), window, cx));
            panel = Some(view.clone());
            Root::new(view, window, cx)
        });
        let panel: Entity<SearchPanel> = panel.unwrap();
        panel.update_in(cx, |panel, window, cx| panel.focus(window, cx));
        cx.run_until_parked();
        (panel, cx)
    }

    fn wait(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.executor().advance_clock(DEBOUNCE * 2);
        cx.run_until_parked();
    }

    fn paths(panel: &Entity<SearchPanel>, cx: &mut VisualTestContext) -> Vec<String> {
        panel.read_with(cx, |panel, _| {
            let result = panel.current().and_then(Folder::result);
            result.map_or_else(Vec::new, |result| result.files.iter().map(|file| file.path.clone()).collect())
        })
    }

    #[gpui::test]
    fn typing_finds_a_line_and_a_click_goes_to_it(cx: &mut TestAppContext) {
        let _turn = SEARCHING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let folder = TempFolder::new("search-type", &[("src/a.txt", "one\n  한😀 needle here\n"), ("b.txt", "no")]);
        let code = code_on(&folder, cx);
        let went = Rc::new(RefCell::new(Vec::new()));
        let seen = went.clone();
        cx.update(|cx| {
            cx.subscribe(&code, move |_, event: &CodeEvent, _| {
                if let CodeEvent::Goto { place, .. } = event {
                    seen.borrow_mut().push(*place);
                }
            })
            .detach();
        });
        let (panel, cx) = mount(code.clone(), cx);

        cx.simulate_input("needle");
        assert!(paths(&panel, cx).is_empty(), "not before typing stops");
        wait(cx);
        assert_eq!(paths(&panel, cx), ["src/a.txt"]);

        let line = cx.debug_bounds("search-row-1").expect("the match is drawn").center();
        cx.simulate_click(line, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(code.read_with(cx, |code, _| code.front().cloned()), Some(Doc::file("src/a.txt")));
        assert_eq!(*went.borrow(), [Place { line: 2, column: 6 }]);

        // The keyboard does the same from the query.
        panel.update_in(cx, |panel, window, cx| panel.focus(window, cx));
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(went.borrow().len(), 2);

        // A change on disk searches again and keeps the file folded.
        panel.update(cx, |panel, cx| panel.activate(0, cx));
        folder.write("c.txt", "needle");
        code.update(cx, |code, cx| code.disk_changed(folder.path(), cx));
        cx.run_until_parked();
        assert_eq!(paths(&panel, cx).len(), 2);
        panel.read_with(cx, |panel, _| assert!(panel.current().unwrap().collapsed.contains("src/a.txt")));

        cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-a backspace" } else { "ctrl-a backspace" });
        cx.run_until_parked();
        assert!(paths(&panel, cx).is_empty(), "an empty query clears at once");
    }

    #[gpui::test]
    fn an_invalid_expression_says_so_and_every_folder_has_its_own_query(cx: &mut TestAppContext) {
        let _turn = SEARCHING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let a = TempFolder::new("search-a", &[("a.txt", "alpha (")]);
        let b = TempFolder::new("search-b", &[("b.txt", "beta")]);
        let code = code_on(&a, cx);
        let (panel, cx) = mount(code.clone(), cx);
        let show = |folder: &TempFolder, cx: &mut VisualTestContext| {
            code.update(cx, |code, cx| code.set_folder(Some(folder.path().to_owned()), cx));
            wait(cx);
        };
        let query = |cx: &mut VisualTestContext| panel.read_with(cx, |p, cx| p.query.read(cx).value().to_string());

        cx.simulate_input("(");
        wait(cx);
        assert_eq!(paths(&panel, cx), ["a.txt"]);
        panel.update(cx, |panel, cx| panel.toggle(|r| r.regex = true, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("search-query-error").is_some());

        show(&b, cx);
        assert_eq!(query(cx), "");
        assert!(cx.debug_bounds("search-query-error").is_none());
        cx.simulate_input("beta");
        wait(cx);
        assert_eq!(paths(&panel, cx), ["b.txt"]);

        show(&a, cx);
        assert_eq!(query(cx), "(");
        assert!(cx.debug_bounds("search-query-error").is_some());
        show(&b, cx);
        assert_eq!((query(cx), paths(&panel, cx)), ("beta".to_owned(), vec!["b.txt".to_owned()]));
    }
}
