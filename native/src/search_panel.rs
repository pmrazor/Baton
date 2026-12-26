//! Text search in the folder. Every folder keeps its own query and results.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    time::Duration,
};

use baton_bridge::{
    FsError, LineMatch, ReplacePreviewCount, ReplaceRequest, ReplaceResult, SearchMatcher, SearchOptions,
    SearchResult, SingleMatchTarget, UndoEntry, UndoResult,
};
use gpui::{prelude::*, *};
use gpui_component::{
    Icon, Sizable as _, VirtualListScrollHandle, WindowExt as _,
    button::ButtonVariant,
    input::{self, Enter, Input, InputEvent, InputState, MoveDown, MoveUp},
    menu::ContextMenuExt as _,
    notification::Notification,
    v_virtual_list,
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, CodeEvent, Doc, Place},
    code_diff::line_counts,
    composer::attach_to_chat,
    file_icons::{self, FileIcons},
    file_tree::{file_icon, menu_item},
    file_tree_rows::join_native_path,
    shell_menu::{Trigger, tip},
    theme::{Tokens, text, tokens},
    toast,
};

const DEBOUNCE: Duration = Duration::from_millis(300);
/// Typing searches by itself once the query is this long (in UTF-16 units, as in `searchHelpers.ts`).
const AUTO_SEARCH_MIN_CHARS: usize = 2;
const FILE_ROW: Pixels = px(24.);
const LINE_ROW: Pixels = px(22.);
/// A first match further into the line than this has the head of the line cut off.
const HEAD_LIMIT: usize = 24;
const HEAD_KEPT: usize = 12;
/// Maximum source characters included in a replacement preview line (matches `search.rs`).
const PREVIEW_CHARS: usize = 200;
/// Cap on old + new file contents held in memory for undo (50 MiB).
const UNDO_BUDGET_BYTES: usize = 50 * 1024 * 1024;
/// Maximum changed files reported to edit history per replace/undo operation.
const HISTORY_SAVED_LIMIT: usize = 50;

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
/// `(path, added, removed)` line counts for edit history.
type SavedCounts = Vec<(String, u32, u32)>;

#[derive(Default)]
struct Folder {
    request: Request,
    replacement: String,
    /// The inputs for files to include and exclude are shown.
    globs: bool,
    /// The request `reply` answers.
    answered: Option<Request>,
    reply: Option<Result<SearchResult, FsError>>,
    /// Compiled matcher for `answered`, reused for inline replacement previews.
    matcher: Option<SearchMatcher>,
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
        (self.answered, self.reply, self.matcher, self.selected) = (None, None, None, None);
        self.collapsed.clear();
        self.rows.clear();
        self.sizes = Rc::default();
    }
}

struct LastReplace {
    folder: String,
    entries: Vec<UndoEntry>,
}

pub struct SearchPanel {
    code: Entity<Code>,
    query: Entity<InputState>,
    replace: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    /// Whether the replace row is expanded; kept across folder switches while the app runs.
    replace_open: bool,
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
    /// Folder currently running a dry-run count, replace, or undo.
    replacing: Option<String>,
    replace_generation: u64,
    /// Previous contents of the last replacement for one-step undo.
    undo: Option<LastReplace>,
    _subscriptions: Vec<Subscription>,
}

impl SearchPanel {
    pub fn new(code: Entity<Code>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |placeholder: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let query = input("검색");
        let replace = input("바꿀 내용");
        let include = input("예: src/**, *.ts");
        let exclude = input("예: dist, *.test.ts");
        let mut subscriptions = vec![
            cx.observe_in(&code, window, |this, _, window, cx| this.sync_folder(window, cx)),
            cx.observe_global::<FileIcons>(|_, cx| cx.notify()),
            cx.subscribe(&code, |this, _, event: &CodeEvent, cx| {
                if let CodeEvent::DiskChanged { folder } = event
                    && this.folder.as_ref() == Some(folder)
                {
                    this.refresh(cx);
                }
            }),
            cx.subscribe_in(&replace, window, |this, state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.replace_edited(cx),
                InputEvent::Focus | InputEvent::Blur => {}
                InputEvent::PressEnter { secondary: true, .. } => {
                    if state.update(cx, |state, cx| state.marked_text_range(window, cx).is_none()) {
                        this.start_replace_all(window, cx);
                    }
                }
                InputEvent::PressEnter { secondary: false, .. } => {}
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
            replace,
            include,
            exclude,
            replace_open: false,
            folder: None,
            folders: HashMap::new(),
            typing: None,
            running: None,
            generation: 0,
            again: false,
            replacing: None,
            replace_generation: 0,
            undo: None,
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

    fn is_replacing(&self) -> bool {
        self.replacing.is_some() && self.replacing == self.folder
    }

    fn sync_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.code.read(cx).folder().map(str::to_owned);
        if folder == self.folder {
            return;
        }
        self.folder = folder;
        self.undo = None;
        let (request, replacement) = self
            .current_mut()
            .map(|data| (data.request.clone(), data.replacement.clone()))
            .unwrap_or_default();
        for (input, value) in [
            (&self.query, request.query),
            (&self.replace, replacement),
            (&self.include, request.include),
            (&self.exclude, request.exclude),
        ] {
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
        let is_empty = data.request.query.is_empty();
        let is_short = data.request.is_short();
        self.undo = None;
        if is_empty {
            self.run(cx);
            return;
        }
        if is_short {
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

    fn replace_edited(&mut self, cx: &mut Context<Self>) {
        let value = self.replace.read(cx).value().to_string();
        let Some(data) = self.current_mut() else { return };
        if data.replacement == value {
            return;
        }
        data.replacement = value;
        self.undo = None;
        cx.notify();
    }

    fn toggle(&mut self, change: impl FnOnce(&mut Request), cx: &mut Context<Self>) {
        if let Some(data) = self.current_mut() {
            change(&mut data.request);
            self.undo = None;
            self.run(cx);
        }
    }

    fn toggle_replace(&mut self, cx: &mut Context<Self>) {
        self.replace_open = !self.replace_open;
        cx.notify();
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
        let Some(data) = self.current() else { return };
        if data.request.query.is_empty() {
            return;
        }
        // A short query that was never entered stays unsearched.
        if data.request.is_short() && data.answered.as_ref() != Some(&data.request) {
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
        if request.query.is_empty() {
            data.forget_results();
            cx.notify();
            return;
        }
        if data.answered.as_ref() != Some(&request) {
            cx.notify();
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
        data.matcher = if reply.is_ok() { SearchMatcher::new(&request.query, &request.options()).ok() } else { None };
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

    fn dirty_files(&self, folder: &str, cx: &App) -> Vec<String> {
        self.code
            .read(cx)
            .all()
            .filter(|(f, open)| *f == folder && open.dirty && open.doc.is_file())
            .map(|(_, open)| open.doc.path.clone())
            .collect()
    }

    fn replace_request(&self, folder: &str, request: &Request, replacement: &str, cx: &App) -> ReplaceRequest {
        ReplaceRequest {
            query: request.query.clone(),
            replacement: replacement.to_owned(),
            options: request.options(),
            excluded_paths: self.dirty_files(folder, cx),
            undo_budget_bytes: UNDO_BUDGET_BYTES,
        }
    }

    fn start_replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_replacing() {
            return;
        }
        let (Some(folder), Some(data)) = (self.folder.clone(), self.current()) else { return };
        if data.request.query.is_empty() {
            return;
        }
        let request = data.request.clone();
        let replacement = data.replacement.clone();
        let req = self.replace_request(&folder, &request, &replacement, cx);
        let work = self.code.read(cx).work.clone();
        self.replace_generation += 1;
        let op_gen = self.replace_generation;
        self.replacing = Some(folder.clone());
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let reply = work.count_replace(&folder, req).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.replace_generation == op_gen {
                    this.replacing = None;
                }
                if this.folder.as_deref() != Some(folder.as_str()) {
                    cx.notify();
                    return;
                }
                cx.notify();
                match reply {
                    Err(err) => toast::push(window, Notification::error(err.message), cx),
                    Ok(preview) if preview.files == 0 || preview.matches == 0 => {
                        let note = if preview.skipped_dirty > 0 {
                            Notification::warning(format!(
                                "바꿀 항목이 없어요. 저장하지 않은 파일 {}개는 건너뛰었어요.",
                                preview.skipped_dirty
                            ))
                        } else {
                            Notification::info("바꿀 항목이 없어요.")
                        };
                        toast::push(window, note, cx);
                    }
                    Ok(preview) => this.confirm_replace_all(folder, request, replacement, preview, window, cx),
                }
            });
        })
        .detach();
    }

    fn confirm_replace_all(
        &mut self,
        folder: String,
        request: Request,
        replacement: String,
        preview: ReplacePreviewCount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let description = confirm_replace_message(&preview, UNDO_BUDGET_BYTES as u64);
        let panel = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (panel, folder, request, replacement) =
                    (panel.clone(), folder.clone(), request.clone(), replacement.clone());
                dialog
                    .centered()
                    .title("모두 바꾸기")
                    .description(description.clone())
                    .confirm()
                    .ok_text("바꾸기")
                    .ok_variant(ButtonVariant::Primary)
                    .cancel_text("취소")
                    .on_ok(move |_, window, cx| {
                        let _ = panel.update(cx, |this, cx| {
                            this.run_replace_all(folder.clone(), request.clone(), replacement.clone(), window, cx);
                        });
                        true
                    })
            });
        });
    }

    fn run_replace_all(
        &mut self,
        folder: String,
        request: Request,
        replacement: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_replacing() || self.folder.as_deref() != Some(folder.as_str()) {
            return;
        }
        let req = self.replace_request(&folder, &request, &replacement, cx);
        let work = self.code.read(cx).work.clone();
        let fut = work.replace_all(&folder, req);
        self.run_replace_op(folder, fut, window, cx);
    }

    fn replace_file(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_replacing() {
            return;
        }
        let (Some(folder), Some(data)) = (self.folder.clone(), self.current()) else { return };
        let request = data.answered.clone().unwrap_or_else(|| data.request.clone());
        if request.query.is_empty() {
            return;
        }
        let req = self.replace_request(&folder, &request, &data.replacement, cx);
        let work = self.code.read(cx).work.clone();
        let fut = work.replace_in_file(&folder, &path, req);
        self.run_replace_op(folder, fut, window, cx);
    }

    fn replace_line(&mut self, path: String, found: LineMatch, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_replacing() {
            return;
        }
        let Some(target) = single_match_target(&found) else { return };
        let (Some(folder), Some(data)) = (self.folder.clone(), self.current()) else { return };
        let request = data.answered.clone().unwrap_or_else(|| data.request.clone());
        if request.query.is_empty() {
            return;
        }
        let req = self.replace_request(&folder, &request, &data.replacement, cx);
        let work = self.code.read(cx).work.clone();
        let fut = work.replace_match(&folder, &path, req, target);
        self.run_replace_op(folder, fut, window, cx);
    }

    fn run_replace_op<Fut>(&mut self, folder: String, fut: Fut, window: &mut Window, cx: &mut Context<Self>)
    where
        Fut: std::future::Future<Output = Result<ReplaceResult, FsError>> + Send + 'static,
    {
        self.replace_generation += 1;
        let op_gen = self.replace_generation;
        self.replacing = Some(folder.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let reply = fut.await;
            let computed = match reply {
                Ok(result) => {
                    // Diff line counts off the UI thread before updating the history view.
                    let (result, counts) = cx
                        .background_executor()
                        .spawn(async move {
                            let counts = replace_history_counts(&result);
                            (result, counts)
                        })
                        .await;
                    Ok((result, counts))
                }
                Err(err) => Err(err),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_replace(folder, op_gen, computed, window, cx);
            });
        })
        .detach();
    }

    fn finish_replace(
        &mut self,
        folder: String,
        op_gen: u64,
        reply: Result<(ReplaceResult, SavedCounts), FsError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.replace_generation == op_gen {
            self.replacing = None;
        }
        let same_folder = self.folder.as_deref() == Some(folder.as_str());
        match reply {
            Err(err) => {
                if same_folder {
                    toast::push(window, Notification::error(err.message), cx);
                    self.run(cx);
                }
            }
            Ok((result, counts)) => {
                if result.files_changed > 0 {
                    self.code.update(cx, |code, cx| {
                        for (path, added, removed) in counts {
                            code.saved(&folder, &path, added, removed, cx);
                        }
                        code.disk_changed(&folder, cx);
                    });
                }
                if same_folder {
                    if result.files_changed > 0 {
                        self.undo = (!result.undo_overflow && !result.undo_files.is_empty()).then(|| LastReplace {
                            folder: folder.clone(),
                            entries: result
                                .undo_files
                                .iter()
                                .map(|file| UndoEntry {
                                    path: file.path.clone(),
                                    old_text: file.old_text.clone(),
                                    written_text: file.new_text.clone(),
                                })
                                .collect(),
                        });
                    }
                    toast::push(window, replace_toast(&result), cx);
                    if result.files_changed > 0 && self.running.is_none() && self.typing.is_none() {
                        self.run(cx);
                    }
                }
            }
        }
        cx.notify();
    }

    fn undo_last_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_replacing() {
            return;
        }
        let Some(last) = self.undo.take() else { return };
        if self.folder.as_deref() != Some(last.folder.as_str()) {
            cx.notify();
            return;
        }
        let folder = last.folder;
        let entries = last.entries;
        let excluded = self.dirty_files(&folder, cx);
        let work = self.code.read(cx).work.clone();
        self.replace_generation += 1;
        let op_gen = self.replace_generation;
        self.replacing = Some(folder.clone());
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let reply = work.undo_replace(&folder, entries.clone(), excluded).await;
            let computed = match reply {
                Ok(result) => {
                    let (result, counts) = cx
                        .background_executor()
                        .spawn(async move {
                            let counts = undo_history_counts(&entries, &result.restored);
                            (result, counts)
                        })
                        .await;
                    Ok((result, counts))
                }
                Err(err) => Err(err),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_undo(folder, op_gen, computed, window, cx);
            });
        })
        .detach();
    }

    fn finish_undo(
        &mut self,
        folder: String,
        op_gen: u64,
        reply: Result<(UndoResult, SavedCounts), FsError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.replace_generation == op_gen {
            self.replacing = None;
        }
        let same_folder = self.folder.as_deref() == Some(folder.as_str());
        match reply {
            Err(err) => {
                if same_folder {
                    toast::push(window, Notification::error(err.message), cx);
                }
            }
            Ok((result, counts)) => {
                if !result.restored.is_empty() {
                    self.code.update(cx, |code, cx| {
                        for (path, added, removed) in counts {
                            code.saved(&folder, &path, added, removed, cx);
                        }
                        code.disk_changed(&folder, cx);
                    });
                }
                if same_folder {
                    toast::push(window, undo_toast(&result), cx);
                    if !result.restored.is_empty() && self.running.is_none() && self.typing.is_none() {
                        self.run(cx);
                    }
                }
            }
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

        let chevron_icon = if self.replace_open { IconName::ChevronDown } else { IconName::ChevronRight };
        let chevron_name = if self.replace_open { "바꾸기 숨기기" } else { "바꾸기 보기" };
        let mut chevron = Trigger::new("search-replace-toggle")
            .justify_center()
            .w(px(18.))
            .h(px(26.))
            .rounded(px(4.))
            .cursor_pointer()
            .text_color(t.muted)
            .named(chevron_name)
            .child(Icon::new(chevron_icon).size(px(14.)));
        chevron.hovered = Some((t.hover.into(), t.text.into()));
        let chevron = chevron.on_click(cx.listener(|this, _, _, cx| this.toggle_replace(cx)));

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

        let busy = self.is_replacing();
        let can_replace_all = !busy
            && !request.query.is_empty()
            && !matches!(data.reply, Some(Err(_)))
            && data.result().is_none_or(|r| !r.files.is_empty());
        let replace_row = self.replace_open.then(|| {
            let mut replace_all = Trigger::new("search-replace-all")
                .justify_center()
                .size(px(22.))
                .rounded(px(5.))
                .text_color(t.muted)
                .named("모두 바꾸기")
                .child(Icon::new(IconName::ReplaceAll).size(px(15.)));
            if can_replace_all {
                replace_all.hovered = Some((t.hover.into(), t.text.into()));
                replace_all = replace_all
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| this.start_replace_all(window, cx)));
            } else {
                replace_all = replace_all.opacity(0.45);
            }
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .on_action(|_: &Enter, _, _| {})
                .child(input_box(&self.replace, t).flex_1().min_w_0().h(px(26.)))
                .child(replace_all)
        });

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
        let fields = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .child(query)
            .children(replace_row)
            .children(filters);
        div()
            .flex()
            .items_start()
            .flex_none()
            .gap(px(4.))
            .pt(px(8.))
            .pr(px(8.))
            .pb(px(6.))
            .pl(px(6.))
            .child(chevron)
            .child(fields)
    }

    fn undo_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let undo = self.undo.as_ref()?;
        if self.folder.as_deref() != Some(undo.folder.as_str()) {
            return None;
        }
        let t = tokens(cx);
        let enabled = !self.is_replacing();
        let mut button = Trigger::new("search-replace-undo")
            .gap(px(4.))
            .px(px(6.))
            .h(px(22.))
            .rounded(px(5.))
            .text_size(text(11.5))
            .text_color(t.accent)
            .child(Icon::new(IconName::Undo2).size(px(12.)))
            .child("방금 바꾼 내용 되돌리기");
        if enabled {
            button.hovered = Some((t.accent_soft.into(), t.accent.into()));
            button = button
                .cursor_pointer()
                .on_click(cx.listener(|this, _, window, cx| this.undo_last_replace(window, cx)));
        } else {
            button = button.opacity(0.45);
        }
        Some(div().flex().flex_none().items_center().px(px(6.)).pb(px(4.)).child(button))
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
        let hover_group = SharedString::from(format!("search-row-group-{at}"));
        let enabled = !self.is_replacing();
        let base = div()
            .id(("search-row", at))
            .debug_selector(|| format!("search-row-{at}"))
            .group(hover_group.clone())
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
                let action = self.replace_open.then(|| {
                    let path = file.path.clone();
                    let btn = row_button(
                        SharedString::from(format!("search-replace-file-{at}")),
                        IconName::ReplaceAll,
                        "이 파일에서 모두 바꾸기",
                        enabled,
                        t,
                    )
                    .when(enabled, |b| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.replace_file(path.clone(), window, cx);
                        }))
                    });
                    row_actions(format!("search-file-actions-{at}"), hover_group, 5., vec![btn.into_any_element()])
                });
                let row = file_row(base, &t, &file.path, count, data.collapsed.contains(&file.path), action, cx);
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
                let file = files.get(file)?;
                let found = file.matches.get(line)?;
                let run = if self.replace_open && !data.request.query.is_empty() {
                    match data.matcher.as_ref() {
                        Some(matcher) => replace_preview_run(found, matcher, &data.replacement),
                        None => search_preview_run(found),
                    }
                } else {
                    search_preview_run(found)
                };
                let action = self.replace_open.then(|| {
                    let path = file.path.clone();
                    let found = found.clone();
                    let btn = row_button(
                        SharedString::from(format!("search-replace-line-{at}")),
                        IconName::Replace,
                        "이 항목 바꾸기",
                        enabled,
                        t,
                    )
                    .when(enabled, |b| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.replace_line(path.clone(), found.clone(), window, cx);
                        }))
                    });
                    row_actions(format!("search-line-actions-{at}"), hover_group, 5., vec![btn.into_any_element()])
                });
                base.h(LINE_ROW)
                    .pl(px(40.))
                    .child(preview_line(run, &t))
                    .children(action)
                    .into_any_element()
            }
        })
    }
}

fn row_button(id: impl Into<ElementId>, icon: IconName, label: &'static str, enabled: bool, t: Tokens) -> Stateful<Div> {
    let id = id.into();
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(20.))
        .rounded(px(4.))
        .text_color(t.muted)
        .aria_label(label)
        .tooltip(tip(label))
        .map(|d| if enabled { d.cursor_pointer().hover(move |s| s.bg(t.hover).text_color(t.text)) } else { d.opacity(0.45) })
        // The row below must not take the click, also when the button is disabled.
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(Icon::new(icon).size(px(13.)))
}

/// The hover action slot of a row, taking room only under the pointer.
fn row_actions(id: String, group: SharedString, gap: f32, buttons: Vec<AnyElement>) -> AnyElement {
    let count = buttons.len() as f32;
    div()
        .id(SharedString::from(id))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(1.))
        .w_0()
        .ml(px(-gap))
        .overflow_hidden()
        .group_hover(group, move |s| s.w(px(count * 20. + (count - 1.))).ml_0())
        .children(buttons)
        .into_any_element()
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

fn file_row(
    base: Stateful<Div>,
    t: &Tokens,
    path: &str,
    count: usize,
    collapsed: bool,
    action: Option<AnyElement>,
    cx: &App,
) -> Stateful<Div> {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let chevron = if collapsed { IconName::ChevronRight } else { IconName::ChevronDown };
    let chevron = Icon::new(chevron).size(px(13.)).text_color(t.muted);
    let fallback = file_icon(path);
    let muted = t.muted;
    let icon_el = file_icons::element(
        path,
        false,
        false,
        px(14.),
        1.0,
        move || Icon::new(fallback).flex_none().size(px(14.)).text_color(muted).into_any_element(),
        cx,
    );
    base.h(FILE_ROW)
        .pl(px(6.))
        .child(div().flex().flex_none().justify_center().w(px(14.)).child(chevron))
        .child(icon_el)
        .child(div().flex_none().max_w(relative(0.7)).truncate().child(name.to_owned()))
        .child(div().flex_1().min_w_0().truncate().text_size(text(11.5)).text_color(t.muted).child(dir.to_owned()))
        .children(action)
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentKind {
    Plain,
    Match,
    Removed,
    Added,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreviewSegment {
    range: Range<usize>,
    kind: SegmentKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreviewRun {
    text: String,
    segments: Vec<PreviewSegment>,
}

/// A line with a box as high as its text behind each match or diff segment. It stays one run of
/// text, so a long line is cut off with "…"; the boxes are painted from where the run put its
/// characters.
fn preview_line(run: PreviewRun, t: &Tokens) -> Div {
    let match_style = HighlightStyle { color: Some(t.text.into()), ..Default::default() };
    let removed_style = HighlightStyle {
        color: Some(t.danger.into()),
        strikethrough: Some(StrikethroughStyle { thickness: px(1.), color: Some(t.danger.into()) }),
        ..Default::default()
    };
    let added_style = HighlightStyle { color: Some(t.ok.into()), ..Default::default() };
    let highlights = run.segments.iter().filter_map(|seg| {
        let style = match seg.kind {
            SegmentKind::Plain => return None,
            SegmentKind::Match => match_style,
            SegmentKind::Removed => removed_style,
            SegmentKind::Added => added_style,
        };
        Some((seg.range.clone(), style))
    });
    let boxes: Vec<(Range<usize>, Rgba)> = run
        .segments
        .iter()
        .filter_map(|seg| {
            let color = match seg.kind {
                SegmentKind::Plain => return None,
                SegmentKind::Match => t.search_match,
                SegmentKind::Removed => t.del_bg,
                SegmentKind::Added => t.add_bg,
            };
            Some((seg.range.clone(), color))
        })
        .collect();
    let text = run.text;
    let styled = StyledText::new(text.clone()).with_highlights(highlights);
    let layout = styled.layout().clone();
    let marks = canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let shown = shown_bytes(&text, &layout.text());
            for (range, color) in &boxes {
                let (start, end) = (range.start.min(shown), range.end.min(shown));
                if start == end {
                    continue;
                }
                if let (Some(from), Some(to)) = (layout.position_for_index(start), layout.position_for_index(end)) {
                    let bounds = Bounds::from_corners(from, point(to.x, from.y + layout.line_height()));
                    window.paint_quad(fill(bounds, *color).corner_radii(px(2.)));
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

fn push_segment(text: &mut String, segments: &mut Vec<PreviewSegment>, piece: &str, kind: SegmentKind) {
    if piece.is_empty() {
        return;
    }
    let start = text.len();
    text.push_str(piece);
    let end = text.len();
    if kind == SegmentKind::Plain
        && let Some(last) = segments.last_mut()
        && last.kind == SegmentKind::Plain
    {
        last.range.end = end;
        return;
    }
    segments.push(PreviewSegment { range: start..end, kind });
}

fn sanitize_preview(s: &str) -> String {
    s.chars().map(|c| if matches!(c, '\t' | '\r' | '\n') { ' ' } else { c }).collect()
}

/// Preview run when the replace box is closed: normal match highlights.
fn search_preview_run(found: &LineMatch) -> PreviewRun {
    let (text, ranges) = shown_preview(found);
    let mut segments = Vec::new();
    let mut cursor = 0usize;
    for range in ranges {
        if range.start > cursor {
            segments.push(PreviewSegment { range: cursor..range.start, kind: SegmentKind::Plain });
        }
        segments.push(PreviewSegment { range: range.clone(), kind: SegmentKind::Match });
        cursor = range.end;
    }
    if cursor < text.len() {
        segments.push(PreviewSegment { range: cursor..text.len(), kind: SegmentKind::Plain });
    }
    PreviewRun { text, segments }
}

/// Pure replacement preview segments: old text marked `Removed` followed by expanded replacement
/// marked `Added`, keeping head/tail trimming for long lines.
fn replace_preview_run(found: &LineMatch, matcher: &SearchMatcher, replacement: &str) -> PreviewRun {
    let line = if found.line_text.is_empty() { found.preview.as_str() } else { found.line_text.as_str() };
    let reps = matcher.line_replacements(line, replacement);
    if reps.is_empty() {
        return search_preview_run(found);
    }
    let first = reps[0].0;
    let lead = (line.len() - line.trim_start().len()).min(first);
    let head = &line[lead..first];
    let head_chars = head.chars().count();
    let (start, prefix) = if head_chars > HEAD_LIMIT {
        let cut = head.char_indices().nth(head_chars - HEAD_KEPT).map_or(lead, |(i, _)| lead + i);
        (cut, true)
    } else {
        (lead, false)
    };
    let (end, suffix) = match line[start..].char_indices().nth(PREVIEW_CHARS) {
        Some((i, _)) => (start + i, true),
        None => (line.len(), false),
    };

    let mut text = String::new();
    let mut segments = Vec::new();
    if prefix {
        push_segment(&mut text, &mut segments, "…", SegmentKind::Plain);
    }
    let mut cursor = start;
    for (m_start, m_end, rep) in reps {
        if m_end <= start {
            continue;
        }
        if m_start >= end {
            break;
        }
        let s = m_start.max(start);
        let e = m_end.min(end);
        if s > cursor {
            push_segment(&mut text, &mut segments, &sanitize_preview(&line[cursor..s]), SegmentKind::Plain);
        }
        push_segment(&mut text, &mut segments, &sanitize_preview(&line[s..e]), SegmentKind::Removed);
        if m_end <= end && !rep.is_empty() {
            push_segment(&mut text, &mut segments, &sanitize_preview(&rep), SegmentKind::Added);
        }
        cursor = e;
    }
    if cursor < end {
        push_segment(&mut text, &mut segments, &sanitize_preview(&line[cursor..end]), SegmentKind::Plain);
    }
    if suffix {
        push_segment(&mut text, &mut segments, "…", SegmentKind::Plain);
    }
    PreviewRun { text, segments }
}

fn single_match_target(found: &LineMatch) -> Option<SingleMatchTarget> {
    let first = found.line_ranges.first()?;
    let last = found.line_ranges.last()?;
    Some(SingleMatchTarget { line: found.line, columns: [first[0], last[1]], expected_line: found.line_text.clone() })
}

fn confirm_replace_message(preview: &ReplacePreviewCount, undo_budget_bytes: u64) -> String {
    let mut msg = format!("파일 {}개에서 {}곳을 바꿀까요?", preview.files, preview.matches);
    if preview.undo_bytes > undo_budget_bytes {
        msg.push_str("\n바꿀 내용이 커서 실행 후 되돌릴 수 없어요.");
    }
    msg
}

fn replace_toast_text(result: &ReplaceResult) -> String {
    let mut parts = Vec::new();
    if result.files_changed > 0 {
        parts.push(format!("파일 {}개에서 {}곳을 바꿨어요.", result.files_changed, result.replacements));
    } else if result.skipped_dirty == 0 && result.failed_files.is_empty() {
        parts.push("바꿀 항목이 없어요.".into());
    }
    if result.skipped_dirty > 0 {
        parts.push(format!("저장하지 않은 파일 {}개는 건너뛰었어요.", result.skipped_dirty));
    }
    if !result.failed_files.is_empty() {
        parts.push(format!("파일 {}개는 바꾸지 못했어요.", result.failed_files.len()));
    }
    parts.join(" ")
}

fn replace_toast(result: &ReplaceResult) -> Notification {
    let msg = replace_toast_text(result);
    if !result.failed_files.is_empty() && result.files_changed == 0 {
        Notification::error(msg)
    } else if !result.failed_files.is_empty() || result.skipped_dirty > 0 {
        Notification::warning(msg)
    } else if result.files_changed > 0 {
        Notification::success(msg)
    } else {
        Notification::info(msg)
    }
}

fn undo_toast_text(result: &UndoResult) -> String {
    let mut parts = Vec::new();
    if !result.restored.is_empty() {
        parts.push(format!("파일 {}개를 되돌렸어요.", result.restored.len()));
    } else if result.skipped_dirty == 0 && result.skipped_changed == 0 && result.failed_files.is_empty() {
        parts.push("되돌릴 파일이 없어요.".into());
    }
    if result.skipped_dirty > 0 {
        parts.push(format!("저장하지 않은 파일 {}개는 건너뛰었어요.", result.skipped_dirty));
    }
    if result.skipped_changed > 0 {
        parts.push(format!("바뀐 파일 {}개는 건너뛰었어요.", result.skipped_changed));
    }
    if !result.failed_files.is_empty() {
        parts.push(format!("파일 {}개는 되돌리지 못했어요.", result.failed_files.len()));
    }
    parts.join(" ")
}

fn undo_toast(result: &UndoResult) -> Notification {
    let msg = undo_toast_text(result);
    if !result.failed_files.is_empty() && result.restored.is_empty() {
        Notification::error(msg)
    } else if !result.failed_files.is_empty() || result.skipped_dirty > 0 || result.skipped_changed > 0 {
        Notification::warning(msg)
    } else if !result.restored.is_empty() {
        Notification::success(msg)
    } else {
        Notification::info(msg)
    }
}

fn replace_history_counts(result: &ReplaceResult) -> SavedCounts {
    if !result.undo_files.is_empty() {
        result
            .undo_files
            .iter()
            .take(HISTORY_SAVED_LIMIT)
            .map(|f| {
                let (added, removed) = line_counts(&f.old_text, &f.new_text);
                (f.path.clone(), added, removed)
            })
            .collect()
    } else {
        result
            .history_samples
            .iter()
            .take(HISTORY_SAVED_LIMIT)
            .map(|(path, old, new)| {
                let (added, removed) = line_counts(old, new);
                (path.clone(), added, removed)
            })
            .collect()
    }
}

fn undo_history_counts(entries: &[UndoEntry], restored: &[String]) -> SavedCounts {
    let restored: HashSet<&str> = restored.iter().map(String::as_str).collect();
    entries
        .iter()
        .filter(|entry| restored.contains(entry.path.as_str()))
        .take(HISTORY_SAVED_LIMIT)
        .map(|entry| {
            let (added, removed) = line_counts(&entry.written_text, &entry.old_text);
            (entry.path.clone(), added, removed)
        })
        .collect()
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
        let undo = self.undo_bar(cx);
        panel.child(form).children(summary).children(undo).child(self.body(data, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::tests::{TempFolder, code_on};
    use gpui_component::Root;
    use std::{cell::RefCell, prelude::v1::test, rc::Rc};

    fn found(preview: &str, column: usize, ranges: &[[usize; 2]]) -> LineMatch {
        LineMatch {
            line: 1,
            column,
            preview: preview.into(),
            ranges: ranges.to_vec(),
            line_text: preview.into(),
            line_ranges: ranges.to_vec(),
        }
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
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::ChevronsDownUp,
            IconName::ChevronsUpDown,
            IconName::Ellipsis,
            IconName::Regex,
            IconName::Replace,
            IconName::ReplaceAll,
            IconName::Undo2,
            IconName::WholeWord,
        ] {
            assert!(crate::shell_menu::ShellAssets.load(&icon.path()).unwrap().is_some(), "{icon:?} missing");
        }
    }

    #[test]
    fn replace_preview_segments_cover_literal_regex_deletion_and_long_lines() {
        fn parts(run: &PreviewRun) -> Vec<(&str, SegmentKind)> {
            run.segments.iter().map(|s| (&run.text[s.range.clone()], s.kind)).collect()
        }

        // Literal mode keeps $ verbatim and shows removed + added for each match on the line.
        let matcher = SearchMatcher::new("foo", &SearchOptions::default()).unwrap();
        let line = found("  let foo = foo;", 7, &[[4, 7], [10, 13]]);
        let run = replace_preview_run(&line, &matcher, "$1");
        assert_eq!(
            parts(&run),
            [
                ("let ", SegmentKind::Plain),
                ("foo", SegmentKind::Removed),
                ("$1", SegmentKind::Added),
                (" = ", SegmentKind::Plain),
                ("foo", SegmentKind::Removed),
                ("$1", SegmentKind::Added),
                (";", SegmentKind::Plain),
            ]
        );

        // Empty replacement shows only Removed without Added.
        let run = replace_preview_run(&line, &matcher, "");
        assert_eq!(
            parts(&run),
            [
                ("let ", SegmentKind::Plain),
                ("foo", SegmentKind::Removed),
                (" = ", SegmentKind::Plain),
                ("foo", SegmentKind::Removed),
                (";", SegmentKind::Plain),
            ]
        );

        // Regex mode expands captures and $$.
        let regex_matcher = SearchMatcher::new(r"(?P<k>[a-z]+)_(\d+)", &SearchOptions { regex: true, ..Default::default() }).unwrap();
        let regex_line = found("val a_7!", 5, &[[4, 7]]);
        let run = replace_preview_run(&regex_line, &regex_matcher, "$$$2-${k}");
        assert_eq!(
            parts(&run),
            [
                ("val ", SegmentKind::Plain),
                ("a_7", SegmentKind::Removed),
                ("$7-a", SegmentKind::Added),
                ("!", SegmentKind::Plain),
            ]
        );

        // Long head before the first match is cut with "…" just like search preview.
        let long = format!("{}😀끝", "가".repeat(40));
        let emoji_matcher = SearchMatcher::new("😀", &SearchOptions::default()).unwrap();
        let run = replace_preview_run(&found(&long, 41, &[[40, 42]]), &emoji_matcher, "별");
        assert!(run.text.starts_with('…'), "{}", run.text);
        assert_eq!(
            parts(&run),
            [
                (&format!("…{}", "가".repeat(HEAD_KEPT))[..], SegmentKind::Plain),
                ("😀", SegmentKind::Removed),
                ("별", SegmentKind::Added),
                ("끝", SegmentKind::Plain),
            ]
        );
    }

    #[test]
    fn confirm_and_toast_messages_format_counts_and_warnings() {
        let preview = ReplacePreviewCount { files: 3, matches: 12, skipped_dirty: 0, undo_bytes: 100 };
        assert_eq!(confirm_replace_message(&preview, UNDO_BUDGET_BYTES as u64), "파일 3개에서 12곳을 바꿀까요?");
        let big = ReplacePreviewCount { undo_bytes: UNDO_BUDGET_BYTES as u64 + 1, ..preview };
        assert!(confirm_replace_message(&big, UNDO_BUDGET_BYTES as u64).contains("되돌릴 수 없어요"));

        let res = ReplaceResult {
            files_changed: 3,
            replacements: 12,
            skipped_dirty: 1,
            failed_files: vec!["x.txt".into()],
            ..Default::default()
        };
        assert_eq!(
            replace_toast_text(&res),
            "파일 3개에서 12곳을 바꿨어요. 저장하지 않은 파일 1개는 건너뛰었어요. 파일 1개는 바꾸지 못했어요."
        );

        let undo = UndoResult {
            restored: vec!["a.txt".into()],
            skipped_dirty: 1,
            skipped_changed: 2,
            failed_files: Vec::new(),
        };
        assert_eq!(
            undo_toast_text(&undo),
            "파일 1개를 되돌렸어요. 저장하지 않은 파일 1개는 건너뛰었어요. 바뀐 파일 2개는 건너뛰었어요."
        );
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

        // DiskChanged with no query does nothing.
        let gen_before = panel.read_with(cx, |panel, _| panel.generation);
        code.update(cx, |code, cx| code.disk_changed(folder.path(), cx));
        cx.run_until_parked();
        assert_eq!(panel.read_with(cx, |panel, _| panel.generation), gen_before);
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

    #[gpui::test]
    fn replace_toggle_preview_single_file_and_undo(cx: &mut TestAppContext) {
        let _turn = SEARCHING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let folder = TempFolder::new(
            "search-replace-single",
            &[("a.txt", "foo one\nfoo two\n"), ("b.txt", "foo three\nfoo four\n")],
        );
        let code = code_on(&folder, cx);
        let saved = Rc::new(RefCell::new(Vec::new()));
        let seen = saved.clone();
        cx.update(|cx| {
            cx.subscribe(&code, move |_, event: &CodeEvent, _| {
                if let CodeEvent::Saved { path, added, removed, .. } = event {
                    seen.borrow_mut().push((path.clone(), *added, *removed));
                }
            })
            .detach();
        });
        let (panel, cx) = mount(code.clone(), cx);

        // Search for "foo" and expand the replace input via the chevron.
        cx.simulate_input("foo");
        wait(cx);
        assert_eq!(paths(&panel, cx), ["a.txt", "b.txt"]);
        assert!(cx.debug_bounds("search-replace-all").is_none());

        let toggle = cx.debug_bounds("search-replace-toggle").expect("chevron drawn").center();
        cx.simulate_click(toggle, Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("search-replace-all").is_some());

        panel.update_in(cx, |panel, window, cx| {
            panel.replace.update(cx, |input, cx| input.set_value("bar", window, cx));
            panel.replace_edited(cx);
        });
        cx.run_until_parked();

        // Preview reflects the replacement while open.
        panel.read_with(cx, |panel, _| {
            let data = panel.current().unwrap();
            let line = &data.result().unwrap().files[0].matches[0];
            let run = replace_preview_run(line, data.matcher.as_ref().unwrap(), &data.replacement);
            assert!(run.segments.iter().any(|s| s.kind == SegmentKind::Removed && &run.text[s.range.clone()] == "foo"));
            assert!(run.segments.iter().any(|s| s.kind == SegmentKind::Added && &run.text[s.range.clone()] == "bar"));
        });

        // Plain Enter in the replace input does nothing destructive.
        panel.update_in(cx, |panel, window, cx| {
            panel.replace.update(cx, |_, cx| cx.emit(InputEvent::PressEnter { secondary: false, shift: false }));
            let _ = window;
        });
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(folder.read("a.txt"), "foo one\nfoo two\n");

        // Replace a single match row in a.txt.
        let first_match = panel.read_with(cx, |panel, _| panel.current().unwrap().result().unwrap().files[0].matches[0].clone());
        panel.update_in(cx, |panel, window, cx| panel.replace_line("a.txt".into(), first_match, window, cx));
        cx.run_until_parked();
        assert_eq!(folder.read("a.txt"), "bar one\nfoo two\n");
        assert_eq!(folder.read("b.txt"), "foo three\nfoo four\n");
        assert!(cx.debug_bounds("search-replace-undo").is_some(), "undo bar shown");
        assert_eq!(*saved.borrow(), [("a.txt".to_owned(), 1, 1)]);

        // Undo restores a.txt and hides the undo bar.
        let undo_btn = cx.debug_bounds("search-replace-undo").expect("undo button").center();
        cx.simulate_click(undo_btn, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(folder.read("a.txt"), "foo one\nfoo two\n");
        assert!(cx.debug_bounds("search-replace-undo").is_none());

        // Replace all matches in one file (b.txt) without confirm dialog.
        panel.update_in(cx, |panel, window, cx| panel.replace_file("b.txt".into(), window, cx));
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(folder.read("a.txt"), "foo one\nfoo two\n");
        assert_eq!(folder.read("b.txt"), "bar three\nbar four\n");
        assert!(cx.debug_bounds("search-replace-undo").is_some());
    }

    #[gpui::test]
    fn replace_all_confirms_cancels_skips_dirty_and_undoes_unchanged(cx: &mut TestAppContext) {
        let _turn = SEARCHING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let folder = TempFolder::new(
            "search-replace-all",
            &[("a.txt", "foo a\n"), ("b.txt", "foo b\n"), ("dirty.txt", "foo dirty\n")],
        );
        let code = code_on(&folder, cx);
        code.update(cx, |code, cx| {
            code.open(Doc::file("dirty.txt"), None, cx);
            code.set_dirty(folder.path(), &Doc::file("dirty.txt"), true, cx);
        });
        let (panel, cx) = mount(code.clone(), cx);

        cx.simulate_input("foo");
        wait(cx);
        panel.update_in(cx, |panel, window, cx| {
            panel.toggle_replace(cx);
            panel.replace.update(cx, |input, cx| input.set_value("baz", window, cx));
            panel.replace_edited(cx);
        });
        cx.run_until_parked();

        // Trigger replace-all via Cmd/Ctrl+Enter in the replace input -> opens confirm dialog.
        panel.update_in(cx, |panel, window, cx| {
            panel.replace.update(cx, |_, cx| cx.emit(InputEvent::PressEnter { secondary: true, shift: false }));
            let _ = window;
        });
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));

        // Cancel changes nothing.
        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        assert_eq!(folder.read("a.txt"), "foo a\n");
        assert_eq!(folder.read("b.txt"), "foo b\n");
        assert_eq!(folder.read("dirty.txt"), "foo dirty\n");

        // Running confirmed replace-all updates clean files and skips dirty.txt.
        let req = panel.read_with(cx, |panel, _| panel.current().unwrap().request.clone());
        panel.update_in(cx, |panel, window, cx| {
            panel.run_replace_all(folder.path().to_owned(), req, "baz".into(), window, cx);
        });
        cx.run_until_parked();
        assert_eq!(folder.read("a.txt"), "baz a\n");
        assert_eq!(folder.read("b.txt"), "baz b\n");
        assert_eq!(folder.read("dirty.txt"), "foo dirty\n", "dirty file skipped");
        assert!(cx.debug_bounds("search-replace-undo").is_some());

        // Externally modify b.txt before undo: only a.txt is restored.
        folder.write("b.txt", "changed outside\n");
        panel.update_in(cx, |panel, window, cx| panel.undo_last_replace(window, cx));
        cx.run_until_parked();
        assert_eq!(folder.read("a.txt"), "foo a\n");
        assert_eq!(folder.read("b.txt"), "changed outside\n");
        assert_eq!(folder.read("dirty.txt"), "foo dirty\n");
    }
}
