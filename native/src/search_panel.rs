//! Text search in the folder. Every folder keeps its own query and results.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    time::Duration,
};

use baton_bridge::{FsError, LineMatch, SearchOptions, SearchResult};
use gpui::{prelude::*, *};
use gpui_component::{
    Icon, Sizable as _, VirtualListScrollHandle,
    input::{self, Enter, Input, InputEvent, InputState, MoveDown, MoveUp},
    menu::ContextMenuExt as _,
    v_virtual_list,
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, CodeEvent, Doc, Place},
    composer::attach_to_chat,
    file_tree::{file_icon, menu_item},
    file_tree_rows::join_native_path,
    shell_menu::Trigger,
    theme::{Tokens, text, tokens},
};

const DEBOUNCE: Duration = Duration::from_millis(300);
/// Typing searches by itself once the query is this long (in UTF-16 units, as in `searchHelpers.ts`).
const AUTO_SEARCH_MIN_CHARS: usize = 2;
const FILE_ROW: Pixels = px(24.);
const LINE_ROW: Pixels = px(22.);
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
    /// Too short to be searched without Enter.
    fn is_short(&self) -> bool {
        self.query.encode_utf16().count() < AUTO_SEARCH_MIN_CHARS
    }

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

/// Where the list of one folder is scrolled to.
struct Scroll(VirtualListScrollHandle);

impl Default for Scroll {
    fn default() -> Self {
        Self(VirtualListScrollHandle::new())
    }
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
    /// The height of each row, for the virtual list.
    sizes: Rc<Vec<Size<Pixels>>>,
    selected: Option<usize>,
    scroll: Scroll,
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
        let height = |row: &Row| if matches!(row, Row::File(_)) { FILE_ROW } else { LINE_ROW };
        self.sizes = Rc::new(rows.iter().map(|row| size(px(0.), height(row))).collect());
        self.rows = rows;
    }

    fn all_collapsed(&self) -> bool {
        let files = self.result().map_or(&[][..], |result| &result.files);
        !files.is_empty() && files.iter().all(|file| self.collapsed.contains(&file.path))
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
        self.sizes = Rc::default();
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
        let exclude = input("예: dist, *.test.ts");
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
                    InputEvent::Focus | InputEvent::Blur => {}
                    InputEvent::PressEnter { .. } => {
                        // Enter belongs to the input method while it is composing.
                        if state.update(cx, |state, cx| state.marked_text_range(window, cx).is_none()) {
                            this.submit(is_query, cx);
                        }
                    }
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
        if data.request.is_short() {
            // The results of the last search stay until Enter or a longer query.
            self.typing = None;
            cx.notify();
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
        // A short query that was never entered stays unsearched.
        let waiting = self.current().is_some_and(|d| d.request.is_short() && d.answered.as_ref() != Some(&d.request));
        if waiting {
            return;
        }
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
            data.scroll.0.scroll_to_item(0, ScrollStrategy::Top);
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
        data.scroll.0.scroll_to_item(at, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        let Some(data) = self.current_mut() else { return };
        if data.all_collapsed() {
            data.collapsed.clear();
        } else {
            let paths: Vec<String> = data.result().map_or_else(Vec::new, |r| r.files.iter().map(|f| f.path.clone()).collect());
            data.collapsed.extend(paths);
        }
        data.selected = None;
        data.rebuild_rows();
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
        let toggle = |id, icon: IconName, name: &'static str, on: bool| {
            let mut button = Trigger::new(id)
                .justify_center()
                .w(px(22.))
                .h(px(20.))
                .rounded(px(4.))
                .border_1()
                .border_color(if on { t.accent } else { transparent_black().into() })
                .cursor_pointer()
                .text_color(if on { t.accent } else { t.muted })
                .when(on, |d| d.bg(t.accent_soft))
                .named(name)
                .child(Icon::new(icon).size(px(15.)));
            button.hovered = (!on).then(|| (t.hover.into(), t.text.into()));
            button
        };
        let request = &data.request;
        let case = toggle("search-case", IconName::CaseSensitive, "대소문자 구분", request.case_sensitive)
            .on_click(cx.listener(|this, _, _, cx| this.toggle(|r| r.case_sensitive = !r.case_sensitive, cx)));
        let word = toggle("search-word", IconName::WholeWord, "단어 단위", request.whole_word)
            .on_click(cx.listener(|this, _, _, cx| this.toggle(|r| r.whole_word = !r.whole_word, cx)));
        let regex = toggle("search-regex", IconName::Regex, "정규식", request.regex)
            .on_click(cx.listener(|this, _, _, cx| this.toggle(|r| r.regex = !r.regex, cx)));

        let filtered = !request.include.trim().is_empty() || !request.exclude.trim().is_empty();
        let name = if data.globs { "파일 조건 숨기기" } else { "파일 조건 보기" };
        let color = if filtered { t.accent } else if data.globs { t.text } else { t.muted };
        let mut more = Trigger::new("search-globs")
            .justify_center()
            .size(px(22.))
            .rounded(px(5.))
            .cursor_pointer()
            .text_color(color)
            .when(data.globs, |d| d.bg(t.hover))
            .named(name)
            .child(Icon::new(IconName::Ellipsis).size(px(15.)));
        more.hovered = Some((t.hover.into(), if filtered { t.accent } else { t.text }.into()));
        let more = more.on_click(cx.listener(|this, _, _, cx| {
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
            // Escape empties the query.
            .capture_action(cx.listener(|this, _: &input::Escape, window, cx| {
                let keeps = this.query.update(cx, |query, cx| {
                    query.marked_text_range(window, cx).is_some() || query.value().is_empty()
                });
                if !keeps {
                    cx.stop_propagation();
                    this.query.update(cx, |query, cx| query.set_value("", window, cx));
                    this.edited(cx);
                }
            }))
            .child(
                input_box(&self.query, t)
                    .flex_1()
                    .min_w_0()
                    .h(px(26.))
                    .gap(px(1.))
                    .pr(px(3.))
                    .child(case)
                    .child(word)
                    .child(regex),
            )
            .child(more);
        let glob = |label: &'static str, input: &Entity<InputState>| {
            div()
                .on_action(|_: &Enter, _, _| {})
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(text(11.5)).line_height(text(18.)).text_color(t.muted).child(label))
                .child(input_box(input, t).h(px(24.)))
        };
        let filters = data.globs.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                // As wide as the query's box, not under the "…" button.
                .mr(px(26.))
                .child(glob("포함할 파일", &self.include))
                .child(glob("제외할 파일", &self.exclude))
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .pt(px(8.))
            .pr(px(8.))
            .pb(px(6.))
            .pl(px(10.))
            .child(query)
            .children(filters)
    }

    /// Whether a search whose results are not on screen yet is on its way. Looking again after a
    /// change on disk is not shown.
    fn loading(&self, data: &Folder) -> bool {
        self.running.as_ref().is_some_and(|running| data.answered.as_ref() != Some(running))
    }

    fn summary_line(&self, data: &Folder, cx: &mut Context<Self>) -> Option<Div> {
        let t = tokens(cx);
        let loading = self.loading(data);
        let (text, color, invalid) = match &data.reply {
            _ if data.request.query.is_empty() => return None,
            _ if loading => ("찾는 중...".into(), t.muted, false),
            Some(Ok(result)) => (summary(result).into(), t.muted, false),
            Some(Err(error)) => (SharedString::from(error.message.clone()), t.danger, error.kind == "invalid_query"),
            None => return None,
        };
        let text = div().min_w_0().line_height(crate::theme::text(16.)).text_color(color).child(text);
        let text = if invalid { text.debug_selector(|| "search-query-error".into()) } else { text };
        let button = data.result().filter(|result| !loading && !result.files.is_empty()).map(|_| {
            let all = data.all_collapsed();
            let (icon, name) = if all {
                (IconName::ChevronsUpDown, "모두 펼치기")
            } else {
                (IconName::ChevronsDownUp, "모두 접기")
            };
            let mut button = Trigger::new("search-collapse")
                .justify_center()
                .size(px(20.))
                .rounded(px(5.))
                .cursor_pointer()
                .text_color(t.muted)
                .named(name)
                .child(Icon::new(icon).size(px(13.)));
            button.hovered = Some((t.hover.into(), t.text.into()));
            button.on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx)))
        });
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .min_h(px(22.))
                .pl(px(10.))
                .pr(px(6.))
                .pb(px(2.))
                .text_size(crate::theme::text(11.5))
                .child(text)
                .children(button),
        )
    }

    fn body(&self, data: &Folder, cx: &mut Context<Self>) -> AnyElement {
        if data.request.query.is_empty() || data.result().is_none() {
            return div().into_any_element();
        }
        let list = v_virtual_list(cx.entity(), "search-rows", data.sizes.clone(), |this, range, _, cx| {
            range.filter_map(|at| this.row(at, cx)).collect::<Vec<_>>()
        })
        .track_scroll(&data.scroll.0)
        .size_full()
        .pt(px(2.))
        .pb(px(4.));
        div()
            .flex_1()
            .min_h_0()
            .when(self.loading(data), |d| d.opacity(0.6))
            .child(list)
            .into_any_element()
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let data = self.current()?;
        let files = &data.result()?.files;
        let base = div()
            .id(("search-row", at))
            .debug_selector(|| format!("search-row-{at}"))
            .flex()
            .items_center()
            .gap(px(5.))
            .w_full()
            .pr(px(8.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_size(text(12.5))
            .cursor_pointer()
            .when(data.selected == Some(at), |d| d.bg(t.accent_soft))
            .when(data.selected != Some(at), |d| d.hover(|d| d.bg(t.hover)))
            .on_click(cx.listener(move |this, _, _, cx| this.activate(at, cx)));
        Some(match *data.rows.get(at)? {
            Row::File(file) => {
                let file = files.get(file)?;
                let count = file.matches.iter().map(|found| found.ranges.len()).sum();
                let row = file_row(base, &t, &file.path, count, data.collapsed.contains(&file.path));
                let (path, folder, code) = (file.path.clone(), self.folder.clone()?, self.code.clone());
                row.context_menu(move |menu, _, _| {
                    let abs = join_native_path(&folder, &path);
                    let (code, path, abs_text) = (code.clone(), path.clone(), abs.display().to_string());
                    menu.min_w(px(210.))
                        .item(menu_item("파일 열기", "", false, false).on_click(move |_, _, cx| {
                            code.update(cx, |code, cx| code.open(Doc::file(path.clone()), None, cx));
                        }))
                        .separator()
                        .item(menu_item("경로 복사", "", false, false).on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(abs_text.clone()));
                        }))
                        .separator()
                        .item(menu_item("채팅에 첨부", "", false, false).on_click(move |_, _, cx| {
                            attach_to_chat(vec![abs.clone()], cx);
                        }))
                })
                .into_any_element()
            }
            Row::Line(file, line) => {
                let (text, ranges) = shown_preview(files.get(file)?.matches.get(line)?);
                base.h(LINE_ROW).pl(px(40.)).child(preview_line(text, ranges, &t)).into_any_element()
            }
        })
    }
}

/// `.search-input-wrap` and `.search-input.boxed`: a bordered box with no focus highlight or ring.
fn input_box(input: &Entity<InputState>, t: Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .rounded(px(5.))
        .border_1()
        .border_color(t.border)
        .bg(t.surface)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).appearance(false).small().px(px(7.)).text_size(text(12.5))),
        )
}

fn file_row(base: Stateful<Div>, t: &Tokens, path: &str, count: usize, collapsed: bool) -> Stateful<Div> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let chevron = if collapsed { IconName::ChevronRight } else { IconName::ChevronDown };
    let chevron = Icon::new(chevron).size(px(13.)).text_color(t.muted);
    base.h(FILE_ROW)
        .pl(px(6.))
        .child(div().flex().flex_none().justify_center().w(px(14.)).child(chevron))
        .child(Icon::new(file_icon(path)).flex_none().size(px(14.)).text_color(t.muted))
        .child(div().flex_none().max_w(relative(0.7)).truncate().child(name.to_owned()))
        .child(div().flex_1().min_w_0().truncate().text_size(text(11.5)).text_color(t.muted).child(dir.to_owned()))
        .child(
            div()
                .flex()
                .flex_none()
                .justify_center()
                .items_center()
                .min_w(px(18.))
                .h(text(16.))
                .px(px(5.))
                .rounded(px(8.))
                .bg(t.surface_3)
                .text_color(t.text_2)
                .text_size(text(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .child(count.to_string()),
        )
}

/// A line with a box as high as its text behind each match. It stays one run of text, so a long
/// line is cut off with "…"; the boxes are painted from where the run put its characters.
fn preview_line(text: String, ranges: Vec<Range<usize>>, t: &Tokens) -> Div {
    let color = t.search_match;
    let style = HighlightStyle { color: Some(t.text.into()), ..Default::default() };
    let styled = StyledText::new(text.clone()).with_highlights(ranges.iter().map(|range| (range.clone(), style)));
    let layout = styled.layout().clone();
    let marks = canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let shown = shown_bytes(&text, &layout.text());
            for range in &ranges {
                let (start, end) = (range.start.min(shown), range.end.min(shown));
                if start == end {
                    continue;
                }
                if let (Some(from), Some(to)) = (layout.position_for_index(start), layout.position_for_index(end)) {
                    let bounds = Bounds::from_corners(from, point(to.x, from.y + layout.line_height()));
                    window.paint_quad(fill(bounds, color).corner_radii(px(2.)));
                }
            }
        },
    )
    .absolute();
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .line_height(crate::theme::text(15.))
        .text_color(t.text_2)
        .child(marks)
        .child(styled)
}

/// How many bytes of `text` are on screen when `shown` is what was drawn: all, or a head of it
/// followed by "…".
fn shown_bytes(text: &str, shown: &str) -> usize {
    if shown == text { text.len() } else { shown.strip_suffix('…').unwrap_or(shown).len() }
}

/// `summaryText` of `searchHelpers.ts`.
fn summary(result: &SearchResult) -> String {
    if result.truncated {
        return "결과가 많아 일부만 보여요".into();
    }
    let matches = result.files.iter().flat_map(|file| &file.matches);
    let count: usize = matches.map(|found| found.ranges.len()).sum();
    if count == 0 {
        return "결과가 없어요".into();
    }
    format!("파일 {}개에서 {count}개 찾음", result.files.len())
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
        let panel = div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            // Inside the card's corners: GPUI does not clip children to them.
            .rounded_b(px(9.))
            .bg(t.sidebar)
            .text_color(t.text)
            .text_size(text(12.5));
        let Some(data) = self.current() else {
            let none = div().px(px(12.)).py(px(8.)).text_size(text(12.)).text_color(t.muted);
            return panel.child(none.child("열린 폴더가 없어요."));
        };
        let form = self.form(data, cx);
        let summary = self.summary_line(data, cx);
        panel.child(form).children(summary).child(self.body(data, cx))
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

    #[test]
    fn summaries_and_the_shown_part_of_a_cut_line() {
        let result = |truncated, matches: Vec<LineMatch>| SearchResult {
            files: vec![baton_bridge::FileMatches { path: "a".into(), matches }],
            truncated,
            ..Default::default()
        };
        let two = vec![found("aa", 1, &[[0, 1], [1, 2]])];
        assert_eq!(summary(&result(false, two.clone())), "파일 1개에서 2개 찾음");
        assert_eq!(summary(&result(true, two)), "결과가 많아 일부만 보여요");
        assert_eq!(summary(&SearchResult::default()), "결과가 없어요");

        assert_eq!(shown_bytes("abc", "abc"), 3);
        assert_eq!(shown_bytes("abcdef", "abc…"), 3);
    }

    #[test]
    fn every_search_icon_is_bundled() {
        for icon in [
            IconName::CaseSensitive,
            IconName::ChevronsDownUp,
            IconName::ChevronsUpDown,
            IconName::Ellipsis,
            IconName::Regex,
            IconName::WholeWord,
        ] {
            assert!(crate::shell_menu::ShellAssets.load(&icon.path()).unwrap().is_some(), "{icon:?} missing");
        }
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

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(paths(&panel, cx).is_empty(), "an empty query clears at once");
        assert_eq!(panel.read_with(cx, |panel, cx| panel.query.read(cx).value().to_string()), "");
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
        assert!(paths(&panel, cx).is_empty(), "one character waits for Enter");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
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

    #[gpui::test]
    fn focused_search_box_keeps_its_neutral_border(cx: &mut TestAppContext) {
        let folder = TempFolder::new("search-border", &[("a.txt", "alpha")]);
        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code, cx);
        let (query, t) = panel.read_with(cx, |panel, cx| (panel.query.clone(), tokens(cx)));
        assert!(cx.update(|window, cx| query.focus_handle(cx).contains_focused(window, cx)));
        assert_eq!(input_box(&query, t).style().border_color, Some(t.border.into()));
    }
}
