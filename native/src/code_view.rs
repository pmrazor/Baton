//! The shown file or diff: editing, saving, and what changed on disk.

use std::{
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use baton_core::{
    files::{FileContent, FsError},
    gitblame::BlameHunk,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, Theme, WindowExt as _,
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffFile, DiffMode, DiffState},
    input::{
        Editor, EditorState, Escape, GutterColumn, InputEvent, InputHit, InputHitArea, LineDecoration,
        LineDecorationProvider, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Rope,
        RopeExt as _, TabSize, default_context_menu, spelling_context_menu,
    },
    native_menu::NativeMenu,
};
#[cfg(target_os = "macos")]
use gpui_component::input::Replace;
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, CodeEvent, Doc, DocKind, Place, is_within},
    code_brackets::{self, Pair},
    code_diff,
    code_edit::{self, EditCommand, Selection},
    code_indent,
    code_text::{self, Hunk, Mark, MarkKind, blame_line, from_disk, language, marks_in, offset_of, to_disk},
    code_words,
    composer_menu::shadow,
    prefs::Prefs,
    run_commands,
    shell_menu::{Trigger, icon_button},
    terminals::Terminals,
    theme::{Tokens, text, tokens},
};
#[cfg(target_os = "macos")]
use crate::shell_menu::ShowSearch;

#[path = "code_view_run.rs"]
mod run;
#[path = "code_view_lsp.rs"]
mod servers;

const KEY_CONTEXT: &str = "CodeView";
const EDITOR_CONTEXT: &str = "CodeView > Input && !SearchPanel";
const COMPARE_DELAY: Duration = Duration::from_millis(150);
const MARKS_DELAY: Duration = Duration::from_millis(300);
const WORDS_DELAY: Duration = Duration::from_millis(150);
const WRAP_PREF: &str = "codeWrap";
/// Files larger than this skip bracket pair highlighting.
const MAX_BRACKET_BYTES: usize = 2 * 1024 * 1024;
/// How long a reload may look for where the cursor's text went.
const FOLLOW_TIME: Duration = Duration::from_millis(100);

actions!(
    baton_code_view,
    [
        Save,
        Run,
        ToggleComment,
        SelectNextOccurrence,
        MoveLinesUp,
        MoveLinesDown,
        CopyLinesUp,
        CopyLinesDown,
        ToggleWrap,
        NextChange,
        PrevChange,
        RevertChange,
        SendToChat
    ]
);

/// Registers the editor's shortcuts. Must come after the app's own bindings.
pub fn bind_keys(cx: &mut App) {
    let (save, comment, next, send) = if cfg!(target_os = "macos") {
        ("cmd-s", "cmd-/", "cmd-d", "cmd-l")
    } else {
        ("ctrl-s", "ctrl-/", "ctrl-d", "ctrl-l")
    };
    cx.bind_keys([
        KeyBinding::new(save, Save, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-f5", Run, Some(KEY_CONTEXT)),
        KeyBinding::new(comment, ToggleComment, Some(EDITOR_CONTEXT)),
        KeyBinding::new(next, SelectNextOccurrence, Some(EDITOR_CONTEXT)),
        KeyBinding::new("alt-up", MoveLinesUp, Some(EDITOR_CONTEXT)),
        KeyBinding::new("alt-down", MoveLinesDown, Some(EDITOR_CONTEXT)),
        KeyBinding::new("shift-alt-up", CopyLinesUp, Some(EDITOR_CONTEXT)),
        KeyBinding::new("shift-alt-down", CopyLinesDown, Some(EDITOR_CONTEXT)),
        KeyBinding::new("alt-z", ToggleWrap, Some(KEY_CONTEXT)),
        KeyBinding::new("alt-f5", NextChange, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-alt-f5", PrevChange, Some(KEY_CONTEXT)),
        KeyBinding::new(send, SendToChat, Some(EDITOR_CONTEXT)),
    ]);
    servers::bind_keys(cx);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        // gpui-base binds cmd-shift-f to Replace in Input; let ⇧⌘F open workspace search instead.
        KeyBinding::new("cmd-shift-f", ShowSearch, Some("CodeView > Input")),
        KeyBinding::new("cmd-alt-f", Replace, Some("CodeView > Input")),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WrapPrefs {
    markdown: bool,
    code: bool,
}

impl WrapPrefs {
    fn read(cx: &App) -> Self {
        let value = Prefs::get(WRAP_PREF, cx);
        Self {
            markdown: value.get("markdown").and_then(serde_json::Value::as_bool).unwrap_or(true),
            code: value.get("code").and_then(serde_json::Value::as_bool).unwrap_or(false),
        }
    }

    fn for_path(self, path: &str) -> bool {
        if language(path) == "markdown" { self.markdown } else { self.code }
    }

    fn save(self, cx: &mut App) {
        Prefs::set(WRAP_PREF, serde_json::json!({ "markdown": self.markdown, "code": self.code }), cx);
    }
}

/// Why the file on disk and the text need the user's decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bar {
    Conflict,
    Deleted,
}

/// An open file. Found by `id` when a command ends, because its path may have changed meanwhile.
struct Buffer {
    id: u64,
    folder: String,
    path: String,
    /// `None` until the file is loaded.
    editor: Option<Entity<EditorState>>,
    /// Why there is no editor.
    error: Option<String>,
    /// The text as last read or written, with `\n` line ends if `crlf`.
    saved: String,
    crlf: bool,
    /// The file had `\r\n` line ends until a change on disk mixed them. Text that is free of `\r`
    /// again, as after undoing that change, is saved with them.
    was_crlf: bool,
    /// Where a reload scrolled to, until the editor is drawn and has really gone there.
    scroll: Option<Point<Pixels>>,
    mtime: u64,
    dirty: bool,
    /// Grows with every edit.
    edits: u64,
    bar: Option<Bar>,
    saving: bool,
    /// Save once more when the running save ends.
    save_again: bool,
    /// The last save found another modification time: save again if the text on disk turns out to be the known one.
    retry: bool,
    close_when_saved: bool,
    /// Run command waiting for a clean save before launching in the terminal panel.
    run_when_saved: Option<run::PendingRun>,
    /// Nearest `Cargo.toml` directory relative to workspace for `.rs` files.
    cargo_dir: Option<String>,
    /// Cached `package main` flag for `.go` files so the header updates on edit.
    go_main: bool,
    cargo_task: Task<()>,
    /// Where to go when the file is loaded.
    goto: Option<Place>,
    /// How many more draws have to scroll to the cursor: the first finds the row, the second the column.
    reveal: u8,
    /// The cursor's line, from 0.
    line: usize,
    /// Selections last set by a whole-word `SelectNextOccurrence` sequence; cleared on any other change.
    select_next_whole_word: Option<Vec<Selection>>,
    /// The text in Git's index, which the marks compare with.
    base: Option<Arc<str>>,
    marks: Marks,
    hunks: Vec<Hunk>,
    /// Next `on_edit` recomputes marks without the typing debounce (e.g. after reverting a hunk).
    marks_now: bool,
    /// Matched bracket pairs for `brackets_edits`, sorted by opening offset.
    brackets: Vec<Pair>,
    brackets_edits: Option<u64>,
    bracket_shown: Option<Pair>,
    bracket_color: Option<Rgba>,
    bracket_marks: Option<RangeDecorationCollection>,
    soft_wrap: bool,
    /// Same-word / same-selection highlights.
    word_target: Option<code_words::Target>,
    word_edits: Option<u64>,
    word_ranges: Vec<Range<usize>>,
    word_color: Option<Rgba>,
    word_marks: Option<RangeDecorationCollection>,
    /// The answer of `git blame`, or why there is none.
    blame: Option<Result<Vec<BlameHunk>, String>>,
    /// `base` and `blame` have to be read again when the file is shown.
    git_stale: bool,
    // Replacing a task stops the one before it.
    read_task: Task<()>,
    compare_task: Task<()>,
    marks_task: Task<()>,
    brackets_task: Task<()>,
    words_task: Task<()>,
    base_task: Task<()>,
    blame_task: Task<()>,
    /// What the language servers have to do with it.
    lsp: Option<servers::Attached>,
    _subscriptions: Vec<Subscription>,
}

impl Buffer {
    fn new(id: u64, folder: String, path: String) -> Self {
        Self {
            id,
            folder,
            path,
            editor: None,
            error: None,
            saved: String::new(),
            crlf: false,
            was_crlf: false,
            scroll: None,
            mtime: 0,
            dirty: false,
            edits: 0,
            bar: None,
            saving: false,
            save_again: false,
            retry: false,
            close_when_saved: false,
            run_when_saved: None,
            cargo_dir: None,
            go_main: false,
            cargo_task: Task::ready(()),
            goto: None,
            reveal: 0,
            line: 0,
            select_next_whole_word: None,
            base: None,
            marks: Marks::default(),
            hunks: Vec::new(),
            marks_now: false,
            brackets: Vec::new(),
            brackets_edits: None,
            bracket_shown: None,
            bracket_color: None,
            bracket_marks: None,
            soft_wrap: false,
            word_target: None,
            word_edits: None,
            word_ranges: Vec::new(),
            word_color: None,
            word_marks: None,
            blame: None,
            git_stale: true,
            read_task: Task::ready(()),
            compare_task: Task::ready(()),
            marks_task: Task::ready(()),
            brackets_task: Task::ready(()),
            words_task: Task::ready(()),
            base_task: Task::ready(()),
            blame_task: Task::ready(()),
            lsp: None,
            _subscriptions: Vec::new(),
        }
    }

    fn doc(&self) -> Doc {
        Doc::file(self.path.clone())
    }

    fn is(&self, folder: &str, doc: &Doc) -> bool {
        doc.is_file() && self.folder == folder && self.path == doc.path
    }

    /// Whether the text differs from the saved one, whatever `dirty` says.
    fn differs(&self, cx: &App) -> bool {
        self.editor.as_ref().is_some_and(|editor| !same(editor.read(cx).text(), &self.saved))
    }
}

/// Gives the editor the text read from disk as one step of its undo history, replacing only the
/// lines that differ. The cursor, the selection and the first visible line stay on their text.
/// `scrolled` is where an earlier reload scrolled, if the editor wasn't drawn since. Returns where
/// this one scrolls.
fn reload(
    editor: &mut EditorState,
    text: &str,
    scrolled: Option<Point<Pixels>>,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> Point<Pixels> {
    // It would otherwise take the place of the composed text.
    if editor.is_composing() {
        editor.unmark_text(window, cx);
    }
    let mut scroll = scrolled.unwrap_or_else(|| editor.scroll_offset());
    let old = editor.text().to_string();
    let Some(change) = code_text::changed_lines(&old, text) else { return scroll };
    let selected = editor.selected_range();
    let reversed = !selected.is_empty() && editor.cursor() == selected.start;
    // Unknown until the editor was drawn once, and then it hasn't scrolled.
    let line_height = editor.cursor_layout().map(|(_, height)| height);
    let top = line_height.map_or(0, |height| (-scroll.y / height).max(0.) as usize);
    let top = top.min(editor.text().lines_len() - 1);
    let offsets = [selected.start, selected.end, editor.text().line_start_offset(top)];
    let deadline = Instant::now() + FOLLOW_TIME;
    let [start, end, top_after] = code_text::follow(&old, text, &change, offsets, deadline);

    let (before, after) = change;
    if before == (0..old.len()) {
        editor.replace_all(text.to_owned(), window, cx);
    } else {
        // Not `replace`, which works on the selection: undo would then select the replaced lines
        // instead of putting the cursor back.
        let rope = editor.text();
        let range = rope.offset_to_offset_utf16(before.start)..rope.offset_to_offset_utf16(before.end);
        editor.replace_text_in_range(Some(range), &text[after], window, cx);
    }

    editor.set_selected_range_with_direction(start..end, reversed, cx);
    if let Some(height) = line_height {
        let row = editor.text().offset_to_point(top_after).row;
        scroll.y -= height * (row as f32 - top as f32);
    }
    editor.set_scroll_offset(scroll, cx);
    scroll
}

/// Frames the two brackets of a matched pair.
fn bracket_decorations(pair: Pair, accent: Rgba) -> Vec<RangeDecoration> {
    let frame = Hsla::from(accent).opacity(0.55);
    vec![
        RangeDecoration::new(pair.open..pair.open + 1).with_style(RangeDecorationStyle::Frame).with_color(frame),
        RangeDecoration::new(pair.close..pair.close + 1).with_style(RangeDecorationStyle::Frame).with_color(frame),
    ]
}

/// Builds neutral fills for matching word/selection occurrences.
fn word_decorations(ranges: &[Range<usize>], text: Rgba) -> Vec<RangeDecoration> {
    let fill = Hsla::from(text).opacity(0.10);
    ranges
        .iter()
        .cloned()
        .map(|range| RangeDecoration::new(range).with_style(RangeDecorationStyle::Fill).with_color(fill))
        .collect()
}

fn word_target(editor: &EditorState) -> Option<code_words::Target> {
    let text = editor.text();
    if text.len() > code_words::MAX_BYTES {
        return None;
    }
    let selections = editor.selections();
    if selections.len() != 1 {
        return None;
    }
    let range = selections[0].0.clone();
    let start = text.offset_to_point(range.start);
    if !range.is_empty() && text.offset_to_point(range.end).row != start.row {
        return None;
    }
    let line_start = text.line_start_offset(start.row);
    let line = text.slice_line(start.row).to_string();
    code_words::target_on_line(&line, line_start, range)
}

/// Compares without copying the text.
fn same(rope: &Rope, text: &str) -> bool {
    let mut rest = text.as_bytes();
    rope.len() == text.len()
        && rope.chunks().all(|chunk| {
            let (head, tail) = rest.split_at(chunk.len());
            rest = tail;
            head == chunk.as_bytes()
        })
}

enum DiffBody {
    Loading,
    Message(String),
    Ready { patch: String, state: Entity<DiffState> },
}

struct DiffTab {
    folder: String,
    doc: Doc,
    body: DiffBody,
    /// Has to be read again when it is shown.
    stale: bool,
    task: Task<()>,
}

/// The changed lines, shared with the editor that draws them.
#[derive(Clone, Default)]
struct Marks(Rc<RefCell<Vec<Mark>>>);

impl LineDecorationProvider for Marks {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let t = tokens(cx);
        let marks = self.0.borrow();
        marks_in(&marks, rows.clone())
            .iter()
            .flat_map(|mark| {
                let (icon, color) = match mark.kind {
                    MarkKind::Added => ("icons/tally-1.svg", t.ok),
                    MarkKind::Modified => ("icons/tally-1.svg", t.warn),
                    MarkKind::Deleted => ("icons/minus.svg", t.danger),
                };
                let shown = mark.rows.start.max(rows.start)..mark.rows.end.min(rows.end);
                shown.map(move |row| LineDecoration::new(row).with_gutter_icon(icon, color.into()))
            })
            .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

/// An open gutter-mark popover showing the Git base lines of one hunk.
#[derive(Clone, Copy, Debug)]
struct HunkPopover {
    buffer_id: u64,
    hunk_index: usize,
    position: Point<Pixels>,
}

/// Builds the editor's context menu, keeping spelling suggestions and built-in clipboard items.
fn editor_context_menu(
    menu: NativeMenu,
    state: &EditorState,
    in_change: bool,
    servers: Option<&Rc<servers::EditorLsp>>,
    cx: &App,
) -> NativeMenu {
    let menu = spelling_context_menu(menu, state.context_menu_misspelling(cx).as_ref());
    let mut menu = menu.menu("선택한 코드를 채팅으로 보내기", Box::new(SendToChat));
    if in_change {
        menu = menu.menu("이 변경 되돌리기", Box::new(RevertChange));
    }
    let menu = servers::context_menu(menu.separator(), servers, cx);
    default_context_menu(menu, state.context_menu_capabilities())
}

/// Notifies per-group [`DocPane`]s when their document or a shared display setting changes.
pub enum CodeViewEvent {
    DocChanged { folder: String, doc: Doc },
    AllChanged,
}

impl EventEmitter<CodeViewEvent> for CodeView {}

pub struct CodeView {
    code: Entity<Code>,
    terminals: Option<Entity<Terminals>>,
    /// Snapshot of `runCommands` pref so changes redraw open headers.
    run_prefs: serde_json::Value,
    /// Has the keyboard while there is no text that could.
    focus: FocusHandle,
    buffers: Vec<Buffer>,
    diffs: Vec<DiffTab>,
    /// Documents currently shown across split panes; when `visible_explicit` is false, falls back to `Code::front()`.
    visible: Vec<(String, Doc)>,
    visible_explicit: bool,
    next_id: u64,
    split: bool,
    blame: bool,
    /// The question about unsaved changes is open.
    asking: bool,
    /// Open gutter-mark preview/revert popover, if any.
    hunk_popover: Option<HunkPopover>,
    /// Looks at the modification times, per folder.
    checks: HashMap<String, Task<()>>,
    #[cfg(test)]
    pub renders: usize,
    _subscriptions: Vec<Subscription>,
}

impl CodeView {
    #[cfg(test)]
    pub fn new(code: Entity<Code>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_inner(code, None, window, cx)
    }

    pub fn with_terminals(
        code: Entity<Code>,
        terminals: Entity<Terminals>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_inner(code, Some(terminals), window, cx)
    }

    fn new_inner(
        code: Entity<Code>,
        terminals: Option<Entity<Terminals>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![
            cx.observe_in(&code, window, |this, _, window, cx| this.sync(window, cx)),
            cx.subscribe_in(&code, window, |this, _, event, window, cx| this.on_code(event, window, cx)),
            cx.observe_global::<Theme>(|this, cx| {
                let ids: Vec<u64> = this.buffers.iter().map(|buffer| buffer.id).collect();
                for id in ids {
                    this.sync_brackets(id, false, cx);
                    this.recolor_words(id, cx);
                    this.recolor_problems(id, cx);
                }
            }),
            cx.observe_global_in::<Prefs>(window, |this, window, cx| {
                this.sync_wrap(window, cx);
                let next_run = Prefs::get(run_commands::PREF_KEY, cx);
                if next_run != this.run_prefs {
                    this.run_prefs = next_run;
                    this.notify_all(cx);
                }
            }),
        ];
        if let Some(terminals) = &terminals {
            subscriptions.push(cx.observe(terminals, |this, _, cx| this.notify_all(cx)));
        }
        subscriptions.extend(Self::follow_servers(window, cx));
        let run_prefs = Prefs::get(run_commands::PREF_KEY, cx);
        let mut this = Self {
            code,
            terminals,
            run_prefs,
            focus: cx.focus_handle(),
            buffers: Vec::new(),
            diffs: Vec::new(),
            visible: Vec::new(),
            visible_explicit: false,
            next_id: 0,
            split: false,
            blame: false,
            asking: false,
            hunk_popover: None,
            checks: HashMap::new(),
            #[cfg(test)]
            renders: 0,
            _subscriptions: subscriptions,
        };
        this.sync(window, cx);
        this
    }

    /// Tells the store which documents are currently visible on screen so each gets its base/marks/diff.
    pub fn set_visible(&mut self, docs: Vec<(String, Doc)>, window: &mut Window, cx: &mut Context<Self>) {
        if self.visible_explicit && self.visible == docs {
            return;
        }
        self.visible = docs;
        self.visible_explicit = true;
        if let Some(popover) = self.hunk_popover
            && !self.is_buffer_visible(popover.buffer_id, cx)
        {
            self.hunk_popover = None;
            self.notify_buffer(popover.buffer_id, cx);
        }
        self.refresh_visible(window, cx);
    }

    fn visible_docs(&self, cx: &App) -> Vec<(String, Doc)> {
        if self.visible_explicit {
            self.visible.clone()
        } else {
            self.front(cx).into_iter().collect()
        }
    }

    fn is_buffer_visible(&self, id: u64, cx: &App) -> bool {
        let Some(buffer) = self.buffers.iter().find(|b| b.id == id) else { return false };
        self.visible_docs(cx).iter().any(|(folder, doc)| buffer.is(folder, doc))
    }

    fn notify_doc(&self, folder: String, doc: Doc, cx: &mut Context<Self>) {
        cx.emit(CodeViewEvent::DocChanged { folder, doc });
        cx.notify();
    }

    fn notify_buffer(&self, id: u64, cx: &mut Context<Self>) {
        if let Some(buffer) = self.buffers.iter().find(|b| b.id == id) {
            self.notify_doc(buffer.folder.clone(), buffer.doc(), cx);
        } else {
            cx.notify();
        }
    }

    fn notify_all(&self, cx: &mut Context<Self>) {
        cx.emit(CodeViewEvent::AllChanged);
        cx.notify();
    }

    /// Gives the keyboard to the text of `(folder, doc)`.
    pub fn focus_doc(
        &self,
        folder: &str,
        doc: &Doc,
        fallback: Option<&FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.buffer_at(folder, doc).and_then(|at| self.buffers[at].editor.clone()) {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        } else if let Some(DiffBody::Ready { state, .. }) = self.diff_at(folder, doc).map(|at| &self.diffs[at].body) {
            state.focus_handle(cx).focus(window, cx);
        } else {
            fallback.unwrap_or(&self.focus).focus(window, cx);
        }
    }

    #[cfg(test)]
    pub fn doc_has_focus(&self, folder: &str, doc: &Doc, window: &Window, cx: &App) -> bool {
        if let Some(editor) = self.buffer_at(folder, doc).and_then(|at| self.buffers[at].editor.as_ref()) {
            return editor.focus_handle(cx).is_focused(window);
        }
        if let Some(DiffBody::Ready { state, .. }) = self.diff_at(folder, doc).map(|at| &self.diffs[at].body) {
            return state.focus_handle(cx).contains_focused(window, cx);
        }
        false
    }

    /// Gives the keyboard to the front document's text.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((folder, doc)) = self.front(cx) {
            self.focus_doc(&folder, &doc, None, window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    fn front(&self, cx: &App) -> Option<(String, Doc)> {
        let code = self.code.read(cx);
        Some((code.folder()?.to_owned(), code.front()?.clone()))
    }

    fn buffer_at(&self, folder: &str, doc: &Doc) -> Option<usize> {
        self.buffers.iter().position(|buffer| buffer.is(folder, doc))
    }

    fn diff_at(&self, folder: &str, doc: &Doc) -> Option<usize> {
        self.diffs.iter().position(|diff| diff.folder == folder && diff.doc == *doc)
    }

    fn front_buffer(&self, cx: &App) -> Option<usize> {
        let (folder, doc) = self.front(cx)?;
        self.buffer_at(&folder, &doc)
    }

    fn front_diff(&self, cx: &App) -> Option<usize> {
        let (folder, doc) = self.front(cx)?;
        self.diff_at(&folder, &doc)
    }

    fn buffer(&mut self, id: u64) -> Option<&mut Buffer> {
        self.buffers.iter_mut().find(|buffer| buffer.id == id)
    }

    /// Follows the open tabs.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open: Vec<_> = self.code.read(cx).all().map(|(folder, open)| (folder.to_owned(), open.doc.clone())).collect();
        self.detach_servers(&open, cx);
        self.buffers.retain(|buffer| open.iter().any(|(folder, doc)| buffer.is(folder, doc)));
        self.diffs.retain(|diff| open.iter().any(|(folder, doc)| diff.folder == *folder && diff.doc == *doc));
        for (folder, doc) in open {
            if doc.is_file() && !self.buffers.iter().any(|buffer| buffer.is(&folder, &doc)) {
                self.next_id += 1;
                let id = self.next_id;
                self.buffers.push(Buffer::new(id, folder, doc.path));
                self.read(id, false, window, cx);
                self.refresh_cargo_dir(id, cx);
            }
        }
        if let Some(popover) = self.hunk_popover
            && !self.is_buffer_visible(popover.buffer_id, cx)
        {
            self.hunk_popover = None;
            self.notify_buffer(popover.buffer_id, cx);
        }
        self.refresh_visible(window, cx);
        cx.notify();
    }

    /// Reads what every visible document needs and doesn't have yet.
    fn refresh_visible(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (folder, doc) in self.visible_docs(cx) {
            if let Some(at) = self.buffer_at(&folder, &doc) {
                let buffer = &mut self.buffers[at];
                if buffer.editor.is_none() {
                    continue;
                }
                let id = buffer.id;
                let stale = std::mem::take(&mut buffer.git_stale);
                let blame = self.blame && (stale || buffer.blame.is_none());
                if stale {
                    self.read_base(id, cx);
                }
                if blame {
                    self.read_blame(id, cx);
                } else if stale {
                    self.buffers[at].blame = None;
                }
            } else if !doc.is_file() && !doc.is_virtual() {
                let at = self.diff_at(&folder, &doc).unwrap_or_else(|| {
                    self.diffs.push(DiffTab { folder, doc, body: DiffBody::Loading, stale: true, task: Task::ready(()) });
                    self.diffs.len() - 1
                });
                if std::mem::take(&mut self.diffs[at].stale) {
                    self.read_diff(at, window, cx);
                }
            }
        }
    }

    fn on_code(&mut self, event: &CodeEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            CodeEvent::Goto { folder, doc, place } => {
                self.sync(window, cx);
                if let Some(buffer) = self.buffers.iter_mut().find(|buffer| buffer.is(folder, doc)) {
                    buffer.goto = Some(*place);
                    let id = buffer.id;
                    self.go(id, cx);
                    self.focus_doc(folder, doc, None, window, cx);
                }
            }
            CodeEvent::AskClose { folder, doc } => self.ask_close(folder, doc, window, cx),
            CodeEvent::DiskChanged { folder } => {
                self.servers_disk_changed(folder, None, cx);
                self.check(folder, window, cx);
            }
            CodeEvent::Moved { folder, from, to } => self.follow(folder, from, to, window, cx),
            CodeEvent::Save => self.save_shown(&Save, window, cx),
            CodeEvent::ToggleBlame => self.toggle_blame(window, cx),
            CodeEvent::Edit(command) => self.run_edit(*command, window, cx),
            CodeEvent::ToggleWrap => self.toggle_wrap(window, cx),
            CodeEvent::NextChange => self.jump_change_shown(true, cx),
            CodeEvent::PrevChange => self.jump_change_shown(false, cx),
            CodeEvent::RevertChange => self.revert_shown(&RevertChange, window, cx),
            CodeEvent::SendSelectionToChat => self.send_to_chat_shown(&SendToChat, window, cx),
            CodeEvent::Language(command) => self.language_command(*command, window, cx),
            CodeEvent::RevealInTree { .. }
            | CodeEvent::Saved { .. }
            | CodeEvent::SendToChat(_)
            | CodeEvent::Note(_)
            | CodeEvent::Places(_)
            | CodeEvent::Problem(_) => {}
        }
    }

    fn follow(&mut self, folder: &str, from: &str, to: &str, window: &mut Window, cx: &mut Context<Self>) {
        let wrap = WrapPrefs::read(cx);
        let (mut unread, mut rebracket) = (Vec::new(), Vec::new());
        for buffer in self.buffers.iter_mut().filter(|b| b.folder == folder && is_within(&b.path, from)) {
            let path = format!("{to}{}", &buffer.path[from.len()..]);
            let old = std::mem::replace(&mut buffer.path, path);
            buffer.git_stale = true;
            let lang_changed = language(&old) != language(&buffer.path);
            let default_changed = code_indent::default_for(&old) != code_indent::default_for(&buffer.path);
            match &buffer.editor {
                Some(editor) => {
                    if lang_changed {
                        let next_wrap = wrap.for_path(&buffer.path);
                        buffer.soft_wrap = next_wrap;
                        editor.update(cx, |editor, cx| {
                            editor.set_highlighter(language(&buffer.path), cx);
                            editor.set_soft_wrap(next_wrap, window, cx);
                        });
                        buffer.brackets_edits = None;
                        rebracket.push(buffer.id);
                    }
                    if lang_changed || default_changed {
                        let text = editor.read(cx).text().to_string();
                        let indent = code_indent::detect(&text, &buffer.path);
                        editor.update(cx, |editor, cx| {
                            editor.set_tab_size(TabSize { tab_size: indent.size, hard_tabs: indent.hard_tabs }, cx);
                        });
                    }
                }
                None => unread.push(buffer.id),
            }
        }
        let moved_ids: Vec<u64> = self
            .buffers
            .iter()
            .filter(|b| b.folder == folder && is_within(&b.path, to))
            .map(|b| b.id)
            .collect();
        for id in moved_ids {
            self.refresh_cargo_dir(id, cx);
            self.update_go_main(id, cx);
        }
        unread.into_iter().for_each(|id| self.read(id, false, window, cx));
        rebracket.into_iter().for_each(|id| self.compute_brackets(id, cx));
        self.servers_follow(folder, from, to, cx);
        self.notify_all(cx);
    }

    // ---- reading ----

    /// Reads the file. Unsaved text is only replaced if `replace` is set and nothing is typed meanwhile.
    fn read(&mut self, id: u64, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let work = self.code.read(cx).work.clone();
        let Some(buffer) = self.buffer(id) else { return };
        let (reading, edits) = (work.read_file(&buffer.folder, &buffer.path), buffer.edits);
        buffer.read_task = cx.spawn_in(window, async move |this, cx| {
            let result = reading.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let replace = replace && this.buffer(id).is_some_and(|buffer| buffer.edits == edits);
                this.on_read(id, result, replace, window, cx);
            });
        });
    }

    fn on_read(
        &mut self,
        id: u64,
        result: Result<FileContent, FsError>,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(buffer) = self.buffers.iter_mut().find(|buffer| buffer.id == id) else { return };
        // Text that an input method is still putting together counts, even if it looks saved.
        let composing = buffer.editor.as_ref().is_some_and(|editor| editor.read(cx).is_composing());
        let unsaved = composing || buffer.differs(cx);
        let retry = std::mem::take(&mut buffer.retry);
        let content = match result {
            Ok(content) => content,
            Err(err) => {
                if buffer.editor.is_none() {
                    buffer.error = Some(err.message);
                } else {
                    buffer.bar = Some(if err.kind == "not_found" { Bar::Deleted } else { Bar::Conflict });
                }
                return self.notify_buffer(id, cx);
            }
        };
        let (text, crlf) = from_disk(content.text);
        let retry = retry && text == buffer.saved && crlf == buffer.crlf;
        let created = buffer.editor.is_none();
        if let Some(editor) = buffer.editor.clone() {
            let known = text == buffer.saved && crlf == buffer.crlf;
            if unsaved && !replace && !known && !same(editor.read(cx).text(), &text) {
                buffer.bar = Some(Bar::Conflict);
                return self.notify_buffer(id, cx);
            }
            if (!unsaved || replace) && !same(editor.read(cx).text(), &text) {
                let scroll = buffer.scroll;
                let servers = buffer.lsp.as_ref().map(servers::Attached::shared);
                buffer.scroll = Some(Self::quietly(servers, || {
                    editor.update(cx, |editor, cx| reload(editor, &text, scroll, window, cx))
                }));
                if code_indent::detect_from_text(&buffer.saved).is_none() {
                    let indent = code_indent::detect(&text, &buffer.path);
                    editor.update(cx, |editor, cx| {
                        editor.set_tab_size(TabSize { tab_size: indent.size, hard_tabs: indent.hard_tabs }, cx);
                    });
                }
                // The change event marks the buffer as edited. This runs right after it.
                cx.defer_in(window, move |this, _, cx| {
                    this.compare(id, cx);
                });
            }
        } else {
            let language = language(&buffer.path);
            let wrap = WrapPrefs::read(cx).for_path(&buffer.path);
            let indent = code_indent::detect(&text, &buffer.path);
            let editor = cx.new(|cx| {
                let mut state = EditorState::new(window, cx).language(language).soft_wrap(wrap).default_value(text.clone());
                state.set_tab_size(TabSize { tab_size: indent.size, hard_tabs: indent.hard_tabs }, cx);
                state
            });
            buffer.soft_wrap = wrap;
            let marks = Rc::new(buffer.marks.clone());
            let (bracket_marks, word_marks) = editor.update(cx, |editor, cx| {
                editor.create_line_decorations_collection(marks, cx);
                (
                    editor.create_range_decorations_collection(Vec::new(), cx),
                    editor.create_range_decorations_collection(Vec::new(), cx),
                )
            });
            buffer.bracket_marks = Some(bracket_marks);
            buffer.word_marks = Some(word_marks);
            buffer._subscriptions = vec![
                cx.subscribe_in(&editor, window, move |this, _, event: &InputEvent, _, cx| {
                    if let InputEvent::Change = event {
                        this.on_edit(id, cx);
                    }
                }),
                cx.observe(&editor, move |this, editor, cx| {
                    let line = editor.read(cx).cursor_position().line as usize;
                    let blame = this.blame;
                    if let Some(buffer) = this.buffer(id) {
                        if buffer.select_next_whole_word.as_ref().is_some_and(|saved| *saved != editor.read(cx).selections()) {
                            buffer.select_next_whole_word = None;
                        }
                        if buffer.line != line {
                            buffer.line = line;
                            if blame {
                                this.notify_buffer(id, cx);
                            }
                        }
                    }
                    this.sync_brackets(id, false, cx);
                    this.sync_words(id, cx);
                }),
            ];
            buffer.editor = Some(editor);
            buffer.error = None;
        }
        buffer.was_crlf = !crlf && (buffer.crlf || buffer.was_crlf) && text.contains('\r');
        buffer.saved = text;
        buffer.crlf = crlf;
        buffer.mtime = content.mtime;
        buffer.bar = None;
        buffer.git_stale = true;
        if created {
            self.attach_servers(id, window, cx);
            self.compute_brackets(id, cx);
        }
        self.compare(id, cx);
        self.update_go_main(id, cx);
        self.go(id, cx);
        if created {
            self.sync_words(id, cx);
        }
        self.refresh_visible(window, cx);
        if retry {
            self.save(id, false, window, cx);
        }
        // The keyboard waited for the text.
        if self.focus.is_focused(window) {
            self.focus(window, cx);
        }
        self.notify_buffer(id, cx);
    }

    /// Moves the cursor to where it was asked to go, if the text is there.
    fn go(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffer(id) else { return };
        let Some(editor) = buffer.editor.clone() else { return };
        let Some(place) = buffer.goto.take() else { return };
        buffer.reveal = 2;
        editor.update(cx, |editor, cx| {
            let offset = offset_of(editor.text(), place);
            editor.set_selected_range(offset..offset, cx);
        });
        self.notify_buffer(id, cx);
    }

    /// Scrolls to the cursor. Only works once the text has been drawn.
    fn reveal(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffer(id).filter(|buffer| buffer.reveal > 0) else { return };
        buffer.reveal -= 1;
        if let Some(editor) = buffer.editor.clone() {
            editor.update(cx, |editor, cx| {
                let cursor = editor.cursor();
                editor.set_selected_range(cursor..cursor, cx);
            });
        }
        if self.buffer(id).is_some_and(|buffer| buffer.reveal == 0) {
            self.tell_problem(id, cx);
        }
        self.notify_buffer(id, cx);
    }

    /// Looks for files of the folder that changed on disk.
    fn check(&mut self, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        for diff in self.diffs.iter_mut().filter(|diff| diff.folder == folder) {
            diff.stale |= !matches!(diff.doc.kind, DocKind::Commit { .. });
        }
        let (mut ids, mut paths, mut failed) = (Vec::new(), Vec::new(), Vec::new());
        for buffer in self.buffers.iter_mut().filter(|buffer| buffer.folder == folder) {
            buffer.git_stale = true;
            if buffer.editor.is_some() {
                ids.push(buffer.id);
                paths.push(buffer.path.clone());
            } else if buffer.error.is_some() {
                failed.push(buffer.id);
            }
        }
        for id in ids.iter().copied() {
            self.refresh_cargo_dir(id, cx);
        }
        failed.into_iter().for_each(|id| self.read(id, false, window, cx));
        self.refresh_visible(window, cx);
        if ids.is_empty() {
            return;
        }
        let stat = self.code.read(cx).work.stat_files(folder, &paths);
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(times) = stat.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                for ((id, path), mtime) in ids.into_iter().zip(paths).zip(times) {
                    this.on_stat(id, &path, mtime, window, cx);
                }
            });
        });
        self.checks.insert(folder.to_owned(), task);
    }

    fn on_stat(&mut self, id: u64, path: &str, mtime: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        // A running save looks again when it ends.
        let Some(buffer) = self.buffer(id).filter(|buffer| !buffer.saving && buffer.path == path) else { return };
        let bar = match mtime {
            None => Some(Bar::Deleted),
            Some(mtime) if mtime == buffer.mtime => None,
            Some(_) => {
                let folder = buffer.folder.clone();
                self.servers_disk_changed(&folder, Some(path), cx);
                return self.read(id, false, window, cx);
            }
        };
        if buffer.bar != bar {
            buffer.bar = bar;
            self.notify_buffer(id, cx);
        }
    }

    // ---- editing and saving ----

    fn on_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.hunk_popover.is_some_and(|p| p.buffer_id == id) {
            self.hunk_popover = None;
            self.notify_buffer(id, cx);
        }
        let Some(buffer) = self.buffer(id) else { return };
        buffer.edits += 1;
        buffer.select_next_whole_word = None;
        // Only a text of the same length can be the saved one, which is worth a comparison after a pause.
        let len = buffer.editor.as_ref().map_or(0, |editor| editor.read(cx).text().len());
        buffer.compare_task = if len == buffer.saved.len() {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COMPARE_DELAY).await;
                let _ = this.update(cx, |this, cx| this.compare(id, cx));
            })
        } else {
            Task::ready(())
        };
        self.servers_edited(id, cx);
        let Some(buffer) = self.buffer(id) else { return };
        let marks_delay = if std::mem::take(&mut buffer.marks_now) { Duration::ZERO } else { MARKS_DELAY };
        self.set_dirty(id, true, cx);
        if self.update_go_main(id, cx) {
            self.notify_buffer(id, cx);
        }
        self.compute_marks(id, marks_delay, cx);
        self.compute_brackets(id, cx);
        self.sync_words(id, cx);
    }

    /// Finds out whether there are unsaved changes.
    fn compare(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let dirty = self.buffers.iter().any(|buffer| buffer.id == id && buffer.differs(cx));
        self.set_dirty(id, dirty, cx);
        dirty
    }

    fn set_dirty(&mut self, id: u64, dirty: bool, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffer(id).filter(|buffer| buffer.dirty != dirty) else { return };
        buffer.dirty = dirty;
        let (folder, doc) = (buffer.folder.clone(), buffer.doc());
        self.code.update(cx, |code, cx| code.set_dirty(&folder, &doc, dirty, cx));
        self.notify_doc(folder, doc, cx);
    }

    fn save_shown(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            self.save(self.buffers[at].id, false, window, cx);
        }
    }

    pub fn save_doc(&mut self, folder: &str, doc: &Doc, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.buffer_at(folder, doc) {
            self.save(self.buffers[at].id, false, window, cx);
        }
    }

    fn run_edit(&mut self, command: EditCommand, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            self.run_edit_at(at, command, window, cx);
        }
    }

    pub fn run_edit_doc(&mut self, folder: &str, doc: &Doc, command: EditCommand, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.buffer_at(folder, doc) {
            self.run_edit_at(at, command, window, cx);
        }
    }

    fn run_edit_at(&mut self, at: usize, command: EditCommand, window: &mut Window, cx: &mut Context<Self>) {
        let (id, path, editor, whole_word) = {
            let buffer = &self.buffers[at];
            let Some(editor) = buffer.editor.clone() else { return };
            (buffer.id, buffer.path.clone(), editor, buffer.select_next_whole_word.clone())
        };
        if editor.read(cx).is_composing() {
            return;
        }
        if command == EditCommand::SelectNextOccurrence {
            let (text, selections) = {
                let editor = editor.read(cx);
                (editor.text().to_string(), editor.selections())
            };
            let whole_word = whole_word.as_ref() == Some(&selections);
            let Some((next, next_whole_word)) = code_edit::select_next_occurrence(&text, &selections, whole_word) else {
                return;
            };
            editor.update(cx, |editor, cx| editor.set_selections(next, cx));
            let applied = editor.read(cx).selections();
            if let Some(buffer) = self.buffer(id) {
                buffer.select_next_whole_word = next_whole_word.then_some(applied);
            }
            return;
        }
        if !editor.read(cx).is_editable() {
            return;
        }
        let (text, selections) = {
            let editor = editor.read(cx);
            (editor.text().to_string(), editor.selections())
        };
        let edit = match command {
            EditCommand::ToggleComment => code_edit::toggle_comment(&text, &selections, language(&path), &path),
            EditCommand::MoveLinesUp => code_edit::move_lines(&text, &selections, true),
            EditCommand::MoveLinesDown => code_edit::move_lines(&text, &selections, false),
            EditCommand::CopyLinesUp => code_edit::copy_lines(&text, &selections, false),
            EditCommand::CopyLinesDown => code_edit::copy_lines(&text, &selections, true),
            EditCommand::SelectNextOccurrence => unreachable!(),
        };
        let Some(edit) = edit else { return };
        editor.update(cx, |editor, cx| {
            // Break prior typing coalescing while keeping the pre-edit active selection for undo.
            editor.set_selections(selections, cx);
            let rope = editor.text();
            let range = rope.offset_to_offset_utf16(edit.range.start)..rope.offset_to_offset_utf16(edit.range.end);
            editor.replace_text_in_range(Some(range), &edit.text, window, cx);
            editor.set_selections(edit.selections, cx);
        });
    }

    /// `overwrite`: whatever is on disk now.
    fn save(&mut self, id: u64, overwrite: bool, window: &mut Window, cx: &mut Context<Self>) {
        let dirty = self.compare(id, cx);
        let work = self.code.read(cx).work.clone();
        let Some(buffer) = self.buffer(id) else { return };
        let Some(editor) = &buffer.editor else { return };
        if buffer.saving {
            buffer.save_again = true;
            return;
        }
        if !dirty && !overwrite && buffer.bar.is_none() {
            return self.finish_save(id, window, cx);
        }
        let text = editor.read(cx).text().to_string();
        let expected = (!overwrite && buffer.bar != Some(Bar::Deleted)).then_some(buffer.mtime);
        let folder = buffer.folder.clone();
        let crlf = buffer.crlf || (buffer.was_crlf && !text.contains('\r'));
        let writing = work.write_file(&folder, &buffer.path, &to_disk(&text, crlf), expected);
        buffer.saving = true;
        // What is being read is older than what is written now.
        buffer.read_task = Task::ready(());
        cx.spawn_in(window, async move |this, cx| {
            let result = writing.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(mtime) => {
                        let saved = this.buffer(id).map(|buffer| {
                            let old = std::mem::replace(&mut buffer.saved, text);
                            buffer.crlf = crlf;
                            buffer.was_crlf &= !crlf;
                            buffer.mtime = mtime;
                            buffer.bar = None;
                            buffer.saving = false;
                            (buffer.path.clone(), old, buffer.saved.clone())
                        });
                        if let Some((path, old, new)) = saved {
                            this.servers_saved(&folder, &path, cx);
                            let (code, folder) = (this.code.clone(), folder.clone());
                            cx.spawn(async move |_, cx| {
                                let (added, removed) =
                                    cx.background_spawn(async move { crate::code_diff::line_counts(&old, &new) }).await;
                                code.update(cx, |code, cx| code.saved(&folder, &path, added, removed, cx));
                            })
                            .detach();
                        }
                        this.compare(id, cx);
                        this.finish_save(id, window, cx);
                    }
                    Err(err) => this.save_failed(id, err, cx),
                }
                // Also after a failure: the file may be gone, or unchanged except for its time.
                this.code.update(cx, |code, cx| code.disk_changed(&folder, cx));
                this.notify_buffer(id, cx);
            });
        })
        .detach();
    }

    fn finish_save(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffer(id) else { return };
        if std::mem::take(&mut buffer.save_again) {
            return self.save(id, false, window, cx);
        }
        if std::mem::take(&mut buffer.close_when_saved) && !buffer.dirty {
            let (folder, doc) = (buffer.folder.clone(), buffer.doc());
            self.code.update(cx, |code, cx| code.close_now(&folder, &doc, cx));
            return;
        }
        let pending = buffer.run_when_saved.take();
        let ready = !buffer.dirty && buffer.bar.is_none();
        let folder = buffer.folder.clone();
        if ready && let Some(pending) = pending {
            self.launch_run(&folder, pending, cx);
        }
    }

    fn save_failed(&mut self, id: u64, err: FsError, cx: &mut Context<Self>) {
        let conflict = err.kind == "conflict";
        if let Some(buffer) = self.buffer(id) {
            buffer.saving = false;
            buffer.save_again = false;
            buffer.run_when_saved = None;
            let closing = std::mem::take(&mut buffer.close_when_saved);
            if conflict {
                buffer.bar = Some(Bar::Conflict);
                buffer.retry = true;
            }
            let (folder, doc) = (buffer.folder.clone(), buffer.doc());
            // Show why the tab stays.
            if closing && self.code.read(cx).folder() == Some(&folder) {
                self.code.update(cx, |code, cx| code.open(doc, None, cx));
            }
            if conflict {
                return;
            }
        }
        self.code.update(cx, |code, cx| code.problem(err.message, cx));
    }

    fn ask_close(&mut self, folder: &str, doc: &Doc, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.buffers.iter().find(|buffer| buffer.is(folder, doc)).map(|buffer| buffer.id);
        let Some(id) = id.filter(|id| self.compare(*id, cx)) else {
            return self.code.update(cx, |code, cx| code.close_now(folder, doc, cx));
        };
        if std::mem::replace(&mut self.asking, true) {
            return;
        }
        let view = cx.weak_entity();
        let name = doc.path.rsplit('/').next().unwrap_or(&doc.path).to_owned();
        window.defer(cx, move |window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let button = |name: &'static str, label: &'static str, answer: Answer| {
                    let view = view.clone();
                    Button::new(name).debug_selector(move || name.into()).label(label).on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let _ = view.update(cx, |this, cx| this.answer_close(id, answer, window, cx));
                    })
                };
                let buttons = div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(8.))
                    .child(button("close-cancel", "취소", Answer::Stay))
                    .child(button("close-discard", "저장하지 않고 닫기", Answer::Discard).danger())
                    .child(button("close-save", "저장하고 닫기", Answer::Save).primary());
                let (entered, closed) = (view.clone(), view.clone());
                dialog
                    .centered()
                    .title("저장하지 않은 변경이 있어요")
                    .description(format!("'{name}'에서 고친 내용을 저장할까요?"))
                    .footer(buttons)
                    .on_ok(move |_, window, cx| {
                        let _ = entered.update(cx, |this, cx| this.answer_close(id, Answer::Save, window, cx));
                        true
                    })
                    .on_close(move |_, _, cx| {
                        let _ = closed.update(cx, |this, _| this.asking = false);
                    })
            });
        });
    }

    fn answer_close(&mut self, id: u64, answer: Answer, window: &mut Window, cx: &mut Context<Self>) {
        self.asking = false;
        let Some(buffer) = self.buffer(id) else { return };
        match answer {
            Answer::Stay => {}
            Answer::Discard => {
                let (folder, doc) = (buffer.folder.clone(), buffer.doc());
                self.code.update(cx, |code, cx| code.close_now(&folder, &doc, cx));
            }
            Answer::Save => {
                buffer.close_when_saved = true;
                self.save(id, false, window, cx);
            }
        }
    }

    // ---- Git ----

    fn read_base(&mut self, id: u64, cx: &mut Context<Self>) {
        let work = self.code.read(cx).work.clone();
        let Some(buffer) = self.buffer(id) else { return };
        let reading = work.git_diff_texts(&buffer.folder, &buffer.path, false);
        buffer.base_task = cx.spawn(async move |this, cx| {
            let original = reading.await.ok().and_then(|texts| texts.original);
            let _ = this.update(cx, |this, cx| {
                let Some(buffer) = this.buffer(id) else { return };
                buffer.base = original.map(|text| from_disk(text).0.into());
                this.compute_marks(id, Duration::ZERO, cx);
            });
        });
    }

    fn compute_marks(&mut self, id: u64, delay: Duration, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffer(id) else { return };
        buffer.marks_task = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let texts = this.update(cx, |this, cx| {
                let buffer = this.buffer(id)?;
                Some((buffer.base.clone(), buffer.editor.as_ref()?.read(cx).text().clone()))
            });
            let Ok(Some((base, text))) = texts else { return };
            let compared = cx.background_spawn(async move {
                let deadline = Instant::now() + Duration::from_millis(500);
                base.map_or_else(Vec::new, |base| code_text::diff_hunks(&base, &text.to_string(), deadline))
            });
            let hunks = compared.await;
            let _ = this.update(cx, |this, cx| {
                let marks: Vec<Mark> = hunks.iter().map(|h| h.mark.clone()).collect();
                let changed = {
                    let Some(buffer) = this.buffer(id) else { return };
                    let changed = buffer.hunks != hunks;
                    buffer.hunks = hunks;
                    buffer.marks.0.replace(marks);
                    if let Some(editor) = &buffer.editor {
                        editor.update(cx, |_, cx| cx.notify());
                    }
                    changed
                };
                if this.hunk_popover.is_some_and(|p| {
                    p.buffer_id == id
                        && this.buffers.iter().find(|b| b.id == id).is_none_or(|b| p.hunk_index >= b.hunks.len())
                }) {
                    this.hunk_popover = None;
                }
                if changed {
                    this.notify_buffer(id, cx);
                }
            });
        });
    }

    fn compute_brackets(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffer(id) else { return };
        let Some(editor) = &buffer.editor else { return };
        let text = editor.read(cx).text().clone();
        let edits = buffer.edits;
        if text.len() > MAX_BRACKET_BYTES {
            buffer.brackets_task = Task::ready(());
            buffer.brackets.clear();
            buffer.brackets_edits = Some(edits);
            self.sync_brackets(id, true, cx);
            return;
        }
        let lang = language(&buffer.path);
        buffer.brackets_task = cx.spawn(async move |this, cx| {
            let pairs = cx.background_spawn(async move { code_brackets::pairs(&text.to_string(), lang) }).await;
            let _ = this.update(cx, |this, cx| {
                let Some(buffer) = this.buffer(id).filter(|buffer| buffer.edits == edits) else { return };
                buffer.brackets = pairs;
                buffer.brackets_edits = Some(edits);
                this.sync_brackets(id, true, cx);
            });
        });
    }

    fn sync_brackets(&mut self, id: u64, force: bool, cx: &mut Context<Self>) {
        let accent = tokens(cx).accent;
        let Some(buffer) = self.buffer(id) else { return };
        if buffer.brackets_edits != Some(buffer.edits) {
            return;
        }
        let (Some(editor), Some(marks)) = (&buffer.editor, &buffer.bracket_marks) else { return };
        let pair = {
            let editor = editor.read(cx);
            editor
                .selected_range()
                .is_empty()
                .then(|| code_brackets::around(&buffer.brackets, editor.cursor()))
                .flatten()
        };
        let color = pair.map(|_| accent);
        if force && pair.is_none() && buffer.bracket_shown.is_none() {
            return;
        }
        if !force && buffer.bracket_shown == pair && buffer.bracket_color == color {
            return;
        }
        buffer.bracket_shown = pair;
        buffer.bracket_color = color;
        let marks = marks.clone();
        let decorations = pair.map_or_else(Vec::new, |pair| bracket_decorations(pair, accent));
        marks.set(decorations, cx);
    }

    fn sync_words(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffer(id) else { return };
        let Some(editor) = &buffer.editor else { return };
        let target = word_target(editor.read(cx));
        let edits = buffer.edits;
        if buffer.word_target == target && buffer.word_edits == Some(edits) {
            return;
        }
        buffer.word_target = target.clone();
        buffer.word_edits = Some(edits);
        if !buffer.word_ranges.is_empty() {
            buffer.word_ranges.clear();
            buffer.word_color = None;
            if let Some(marks) = buffer.word_marks.clone() {
                marks.set(Vec::new(), cx);
            }
        }
        let Some(target) = target else {
            buffer.words_task = Task::ready(());
            return;
        };
        let text = editor.read(cx).text().clone();
        buffer.words_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WORDS_DELAY).await;
            let search = target.clone();
            let ranges = cx
                .background_spawn(async move { code_words::find(&text.to_string(), &search, code_words::MAX_MATCHES) })
                .await;
            let _ = this.update(cx, |this, cx| this.apply_words(id, edits, &target, ranges, cx));
        });
    }

    fn apply_words(
        &mut self,
        id: u64,
        edits: u64,
        target: &code_words::Target,
        ranges: Vec<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        let color = tokens(cx).text;
        let Some(buffer) =
            self.buffer(id).filter(|buffer| buffer.edits == edits && buffer.word_target.as_ref() == Some(target))
        else {
            return;
        };
        if buffer.word_ranges == ranges && (ranges.is_empty() || buffer.word_color == Some(color)) {
            return;
        }
        buffer.word_ranges = ranges;
        buffer.word_color = (!buffer.word_ranges.is_empty()).then_some(color);
        if let Some(marks) = buffer.word_marks.clone() {
            marks.set(word_decorations(&buffer.word_ranges, color), cx);
        }
    }

    fn recolor_words(&mut self, id: u64, cx: &mut Context<Self>) {
        let color = tokens(cx).text;
        let Some(buffer) = self.buffer(id) else { return };
        if buffer.word_ranges.is_empty() || buffer.word_color == Some(color) {
            return;
        }
        buffer.word_color = Some(color);
        if let Some(marks) = buffer.word_marks.clone() {
            marks.set(word_decorations(&buffer.word_ranges, color), cx);
        }
    }

    fn toggle_wrap_shown(&mut self, _: &ToggleWrap, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_wrap(window, cx);
    }

    fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.front_buffer(cx) else { return };
        let path = self.buffers[at].path.clone();
        self.toggle_wrap_for_path(&path, window, cx);
    }

    pub fn toggle_wrap_doc(&mut self, folder: &str, doc: &Doc, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.buffer_at(folder, doc) {
            let path = self.buffers[at].path.clone();
            self.toggle_wrap_for_path(&path, window, cx);
        }
    }

    fn toggle_wrap_for_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let markdown = language(path) == "markdown";
        let mut prefs = WrapPrefs::read(cx);
        if markdown {
            prefs.markdown = !prefs.markdown;
        } else {
            prefs.code = !prefs.code;
        }
        prefs.save(cx);
        self.sync_wrap(window, cx);
    }

    fn sync_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prefs = WrapPrefs::read(cx);
        let mut changed = false;
        for buffer in &mut self.buffers {
            let wrap = prefs.for_path(&buffer.path);
            if buffer.soft_wrap != wrap {
                buffer.soft_wrap = wrap;
                if let Some(editor) = &buffer.editor {
                    editor.update(cx, |editor, cx| editor.set_soft_wrap(wrap, window, cx));
                }
                changed = true;
            }
        }
        if changed {
            self.notify_all(cx);
        }
    }

    fn read_blame(&mut self, id: u64, cx: &mut Context<Self>) {
        let work = self.code.read(cx).work.clone();
        let Some(buffer) = self.buffer(id) else { return };
        let reading = work.git_blame(&buffer.folder, &buffer.path);
        buffer.blame_task = cx.spawn(async move |this, cx| {
            let result = reading.await.map_err(|err| err.message);
            let _ = this.update(cx, |this, cx| {
                if let Some(buffer) = this.buffer(id) {
                    buffer.blame = Some(result);
                    this.notify_buffer(id, cx);
                }
            });
        });
    }

    fn toggle_blame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blame = !self.blame;
        self.refresh_visible(window, cx);
        self.notify_all(cx);
    }

    /// Who wrote the cursor's line, while that is switched on and known.
    fn blame_text(&self, buffer: &Buffer) -> Option<String> {
        let hunks = match buffer.blame.as_ref().filter(|_| self.blame)? {
            Ok(hunks) => hunks,
            Err(message) => return Some(message.clone()),
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_secs() as i64);
        let line = if buffer.dirty { None } else { blame_line(hunks, buffer.line + 1, now) };
        Some(line.unwrap_or_else(|| "아직 커밋하지 않은 줄이에요".into()))
    }

    fn read_diff(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let work = self.code.read(cx).work.clone();
        let (folder, doc) = (self.diffs[at].folder.clone(), self.diffs[at].doc.clone());
        self.diffs[at].task = cx.spawn_in(window, async move |this, cx| {
            let (path, mut orig) = (doc.path.clone(), None);
            let texts = match &doc.kind {
                DocKind::Commit { hash, orig_path } => {
                    orig.clone_from(orig_path);
                    work.git_diff_commit_texts(&folder, hash, &path, orig_path.as_deref()).await
                }
                kind => {
                    let staged = *kind == DocKind::Diff { staged: true };
                    work.git_diff_texts(&folder, &path, staged).await.map_err(|err| err.message)
                }
            };
            let compared = cx.background_spawn(async move { code_diff::compare(&path, orig.as_deref(), &texts?) });
            let result = compared.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let at = this.diffs.iter().position(|diff| diff.folder == folder && diff.doc == doc);
                if let Some(at) = at {
                    this.on_diff(at, result, window, cx);
                }
            });
        });
    }

    fn on_diff(
        &mut self,
        at: usize,
        result: Result<(String, Vec<DiffFile>), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode = self.mode();
        let (folder, doc) = (self.diffs[at].folder.clone(), self.diffs[at].doc.clone());
        let body = &mut self.diffs[at].body;
        match (result, &mut *body) {
            (Ok((new, _)), DiffBody::Ready { patch, .. }) if new == *patch => return,
            (Ok((new, files)), DiffBody::Ready { patch, state }) => {
                *patch = new;
                state.update(cx, |state, cx| state.set_files(files, cx));
            }
            (Ok((patch, files)), _) => {
                let state = cx.new(|cx| DiffState::new(files, cx).with_mode(mode).with_context_lines(Some(3)));
                // It learns its width while it is drawn, too late for that drawing: without another one
                // the lines would be coloured only as far as their text goes.
                let (f, d) = (folder.clone(), doc.clone());
                cx.observe(&state, move |this, _, cx| this.notify_doc(f.clone(), d.clone(), cx)).detach();
                *body = DiffBody::Ready { patch, state };
            }
            (Err(message), _) => *body = DiffBody::Message(message),
        }
        if self.focus.is_focused(window) {
            self.focus(window, cx);
        }
        self.notify_doc(folder, doc, cx);
    }

    fn mode(&self) -> DiffMode {
        if self.split { DiffMode::Split } else { DiffMode::Unified }
    }

    fn toggle_split(&mut self, cx: &mut Context<Self>) {
        self.split = !self.split;
        let mode = self.mode();
        for diff in &self.diffs {
            if let DiffBody::Ready { state, .. } = &diff.body {
                state.update(cx, |state, cx| state.set_mode(mode, cx));
            }
        }
        self.notify_all(cx);
    }

    fn step_change_in(&mut self, diff_at: usize, next: bool, cx: &mut Context<Self>) {
        if let Some(DiffBody::Ready { state, .. }) = self.diffs.get(diff_at).map(|diff| &diff.body) {
            state.update(cx, |state, cx| if next { state.next_change(cx) } else { state.previous_change(cx) });
        }
    }

    fn jump_change_shown(&mut self, next: bool, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            let id = self.buffers[at].id;
            self.jump_change_in(id, next, cx);
        } else if let Some(at) = self.front_diff(cx) {
            self.step_change_in(at, next, cx);
        }
    }

    pub fn jump_change_doc(&mut self, folder: &str, doc: &Doc, next: bool, cx: &mut Context<Self>) {
        if let Some(at) = self.buffer_at(folder, doc) {
            let id = self.buffers[at].id;
            self.jump_change_in(id, next, cx);
        } else if let Some(at) = self.diff_at(folder, doc) {
            self.step_change_in(at, next, cx);
        }
    }

    /// Moves the cursor to the first line of the next or previous Git change in buffer `id`,
    /// wrapping around at either end and scrolling the target line near the centre.
    fn jump_change_in(&mut self, id: u64, next: bool, cx: &mut Context<Self>) -> Option<usize> {
        let (editor, soft_wrap, target_idx, target_row) = {
            let buffer = self.buffers.iter().find(|buffer| buffer.id == id)?;
            let editor = buffer.editor.clone()?;
            let marks = buffer.marks.0.borrow();
            let current = editor.read(cx).cursor_position().line as usize;
            let idx = code_text::next_mark(&marks, current, next)?;
            (editor, buffer.soft_wrap, idx, marks[idx].rows.start)
        };
        self.scroll_to_row(id, &editor, soft_wrap, target_row, cx);
        Some(target_idx)
    }

    fn scroll_to_row(
        &mut self,
        id: u64,
        editor: &Entity<EditorState>,
        soft_wrap: bool,
        row: usize,
        cx: &mut Context<Self>,
    ) {
        let mut centered = false;
        editor.update(cx, |editor, cx| {
            let offset = offset_of(editor.text(), Place { line: row + 1, column: 1 });
            editor.set_selected_range(offset..offset, cx);
            if !soft_wrap
                && let Some(lh) = editor.line_height()
            {
                let viewport_h = editor.input_bounds().size.height;
                if viewport_h > px(0.) {
                    let target_y = (lh * row as f32 - viewport_h * 0.5 + lh * 0.5).max(px(0.));
                    let x = editor.scroll_offset().x;
                    editor.set_scroll_offset(point(x, -target_y), cx);
                    centered = true;
                }
            }
        });
        if !centered
            && let Some(buffer) = self.buffer(id)
        {
            buffer.reveal = 2;
        }
        self.notify_buffer(id, cx);
    }

    fn revert_shown(&mut self, _: &RevertChange, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            let id = self.buffers[at].id;
            self.revert_in(id, None, window, cx);
        }
    }

    pub fn revert_doc(&mut self, folder: &str, doc: &Doc, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.buffer_at(folder, doc) {
            let id = self.buffers[at].id;
            self.revert_in(id, None, window, cx);
        }
    }

    /// Reverts the Git change(s) touching `rows` (or the current cursor/selections when `None`)
    /// in buffer `id` as a single undo step without saving.
    fn revert_in(&mut self, id: u64, rows: Option<Vec<Range<usize>>>, window: &mut Window, cx: &mut Context<Self>) {
        let (base, editor) = {
            let Some(buffer) = self.buffers.iter().find(|buffer| buffer.id == id) else { return };
            let (Some(base), Some(editor)) = (buffer.base.clone(), buffer.editor.clone()) else { return };
            (base, editor)
        };
        if editor.read(cx).is_composing() || !editor.read(cx).is_editable() {
            return;
        }
        let (text, selections) = {
            let editor = editor.read(cx);
            (editor.text().to_string(), editor.selections())
        };
        let target_rows = rows.unwrap_or_else(|| code_edit::touched_rows(&text, &selections));
        let deadline = Instant::now() + Duration::from_millis(500);
        let Some(edit) = code_edit::revert_change(&base, &text, &target_rows, deadline) else { return };
        if self.hunk_popover.is_some_and(|p| p.buffer_id == id) {
            self.hunk_popover = None;
        }
        if let Some(buffer) = self.buffer(id) {
            buffer.marks_now = true;
        }
        editor.update(cx, |editor, cx| {
            // Break prior typing coalescing while keeping the pre-edit active selection for undo.
            editor.set_selections(selections, cx);
            let rope = editor.text();
            let range = rope.offset_to_offset_utf16(edit.range.start)..rope.offset_to_offset_utf16(edit.range.end);
            editor.replace_text_in_range(Some(range), &edit.text, window, cx);
            editor.set_selections(edit.selections, cx);
        });
        self.notify_buffer(id, cx);
    }

    fn send_to_chat_shown(&mut self, _: &SendToChat, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            let id = self.buffers[at].id;
            self.send_to_chat_in(id, cx);
        }
    }

    pub fn send_to_chat_doc(&mut self, folder: &str, doc: &Doc, cx: &mut Context<Self>) {
        if let Some(at) = self.buffer_at(folder, doc) {
            let id = self.buffers[at].id;
            self.send_to_chat_in(id, cx);
        }
    }

    pub fn close_popover_for(&mut self, folder: &str, doc: &Doc, cx: &mut Context<Self>) -> bool {
        let Some(popover) = self.hunk_popover else { return false };
        if self.buffer_at(folder, doc).is_some_and(|at| self.buffers[at].id == popover.buffer_id) {
            self.hunk_popover = None;
            self.notify_buffer(popover.buffer_id, cx);
            return true;
        }
        false
    }

    fn send_to_chat_in(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffers.iter().find(|buffer| buffer.id == id) else { return };
        let Some(editor) = buffer.editor.clone() else { return };
        let (text, selection) = {
            let editor = editor.read(cx);
            (editor.text().to_string(), editor.selected_range())
        };
        let snippet = code_text::format_chat_snippet(&buffer.path, &text, selection);
        self.code.update(cx, |code, cx| code.send_to_chat(snippet, cx));
    }

    fn on_editor_mouse_down(&mut self, id: u64, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        let Some(buffer) = self.buffers.iter().find(|buffer| buffer.id == id) else { return };
        let Some(editor) = buffer.editor.clone() else { return };
        let Some(InputHit {
            area: InputHitArea::Gutter { column: Some(GutterColumn::Icons), .. },
            row: Some(row),
            spacer: false,
            ..
        }) = editor.read(cx).hit_test(event.position)
        else {
            return;
        };
        let Some(hunk_index) = buffer.hunks.iter().position(|hunk| hunk.mark.rows.contains(&row)) else { return };
        window.prevent_default();
        cx.stop_propagation();
        let prev_popover = self.hunk_popover;
        if self.hunk_popover.is_some_and(|p| p.buffer_id == id && p.hunk_index == hunk_index) {
            self.hunk_popover = None;
        } else {
            let position = Self::hunk_popover_position(&editor, &buffer.hunks[hunk_index], event.position, cx);
            self.hunk_popover = Some(HunkPopover { buffer_id: id, hunk_index, position });
        }
        if let Some(prev) = prev_popover
            && prev.buffer_id != id
        {
            self.notify_buffer(prev.buffer_id, cx);
        }
        self.notify_buffer(id, cx);
    }

    fn hunk_popover_position(
        editor: &Entity<EditorState>,
        hunk: &Hunk,
        fallback: Point<Pixels>,
        cx: &App,
    ) -> Point<Pixels> {
        let state = editor.read(cx);
        if let Some(bounds) = state.row_bounds(hunk.mark.rows.start) {
            let x = state.text_bounds().map_or(bounds.left() + px(48.), |tb| tb.left());
            point(x, bounds.bottom() + px(4.))
        } else {
            fallback
        }
    }

    fn step_hunk_popover(&mut self, id: u64, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popover) = self.hunk_popover.filter(|p| p.buffer_id == id) else { return };
        let (editor, soft_wrap, next_idx, target_row, pos) = {
            let Some(buffer) = self.buffers.iter().find(|buffer| buffer.id == id) else { return };
            let Some(editor) = buffer.editor.clone() else { return };
            if buffer.hunks.is_empty() {
                self.hunk_popover = None;
                self.notify_buffer(id, cx);
                return;
            }
            let len = buffer.hunks.len();
            let cur = popover.hunk_index.min(len - 1);
            let next_idx = if next { (cur + 1) % len } else { (cur + len - 1) % len };
            let hunk = &buffer.hunks[next_idx];
            let pos = Self::hunk_popover_position(&editor, hunk, popover.position, cx);
            (editor, buffer.soft_wrap, next_idx, hunk.mark.rows.start, pos)
        };
        self.scroll_to_row(id, &editor, soft_wrap, target_row, cx);
        self.hunk_popover = Some(HunkPopover { buffer_id: id, hunk_index: next_idx, position: pos });
        // Reposition once the scrolled row is laid out.
        cx.defer_in(window, move |this, _, cx| {
            let Some(popover) = this.hunk_popover.filter(|p| p.buffer_id == id && p.hunk_index == next_idx) else {
                return;
            };
            if let Some(buffer) = this.buffers.iter().find(|b| b.id == id)
                && let (Some(editor), Some(hunk)) = (&buffer.editor, buffer.hunks.get(next_idx))
            {
                let pos = Self::hunk_popover_position(editor, hunk, popover.position, cx);
                this.hunk_popover = Some(HunkPopover { position: pos, ..popover });
                this.notify_buffer(id, cx);
            }
        });
        self.notify_buffer(id, cx);
    }

    fn render_hunk_popover(
        &self,
        buffer: &Buffer,
        popover: HunkPopover,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let base = buffer.base.as_deref()?;
        let editor = buffer.editor.as_ref()?;
        let hunk = buffer.hunks.get(popover.hunk_index)?;
        let id = buffer.id;
        let total = buffer.hunks.len();
        let kind_label = match hunk.mark.kind {
            MarkKind::Added => "추가됨",
            MarkKind::Modified => "수정됨",
            MarkKind::Deleted => "삭제됨",
        };
        let summary = format!("{kind_label} · {}/{total}", popover.hunk_index + 1);
        let revert_rows = hunk.mark.rows.clone();
        let pos = Self::hunk_popover_position(editor, hunk, popover.position, cx);

        let nav_button = |btn_id: &'static str, icon: IconName, label: &'static str, cx: &App| -> Trigger {
            icon_button(btn_id, icon, 13., 22., cx).rounded(px(5.)).named(label)
        };
        let head = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .px(px(10.))
            .py(px(5.))
            .border_b_1()
            .border_color(t.border)
            .text_size(text(11.5))
            .child(div().text_color(t.muted).child(summary))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        nav_button("hunk-prev", IconName::ArrowUp, "이전 변경", cx)
                            .on_click(cx.listener(move |this, _, window, cx| this.step_hunk_popover(id, false, window, cx))),
                    )
                    .child(
                        nav_button("hunk-next", IconName::ArrowDown, "다음 변경", cx)
                            .on_click(cx.listener(move |this, _, window, cx| this.step_hunk_popover(id, true, window, cx))),
                    )
                    .child(
                        Button::new("hunk-revert")
                            .debug_selector(|| "hunk-revert".into())
                            .xsmall()
                            .label("되돌리기")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.revert_in(id, Some(vec![revert_rows.clone()]), window, cx);
                            })),
                    ),
            );

        let body = if hunk.old_rows.is_empty() {
            div()
                .px(px(10.))
                .py(px(8.))
                .text_size(text(12.))
                .text_color(t.muted)
                .child("새로 추가된 줄이에요")
                .into_any_element()
        } else {
            let old_text = code_text::hunk_old_text(base, hunk);
            let lines: Vec<Div> = old_text
                .split('\n')
                .map(|line| div().whitespace_nowrap().child(if line.is_empty() { " ".to_owned() } else { line.to_owned() }))
                .collect();
            div()
                .id("hunk-popover-body")
                .max_h(px(216.))
                .overflow_scroll()
                .px(px(10.))
                .py(px(6.))
                .bg(t.surface_2)
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(text(12.))
                .line_height(px(18.))
                .text_color(t.text)
                .children(lines)
                .into_any_element()
        };

        let card = div()
            .id("hunk-popover")
            .debug_selector(|| "hunk-popover".into())
            .flex()
            .flex_col()
            .min_w(px(280.))
            .max_w(px(520.))
            .rounded(px(10.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .shadow(shadow(cx))
            .overflow_hidden()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                if let Some(popover) = this.hunk_popover.take() {
                    this.notify_buffer(popover.buffer_id, cx);
                }
            }))
            .child(head)
            .child(body);

        Some(
            deferred(
                anchored()
                    .position(pos)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(card),
            )
            .into_any_element(),
        )
    }

    // ---- drawing ----

    fn header(
        &self,
        doc: &Doc,
        file_info: Option<(u64, bool, servers::HeaderInfo)>,
        diff_at: Option<usize>,
        blame: Option<String>,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let (dir, name) = doc.path.rsplit_once('/').map_or(("", &*doc.path), |(dir, name)| (dir, name));
        let note = match &doc.kind {
            DocKind::File | DocKind::Extension | DocKind::ExtView { .. } => None,
            DocKind::Diff { staged: true } => Some("스테이지한 변경".to_owned()),
            DocKind::Diff { staged: false } => Some("변경".to_owned()),
            DocKind::Commit { hash, .. } => Some(hash.chars().take(7).collect()),
        };
        let path = div()
            .flex()
            .flex_1()
            .min_w_0()
            .when(!dir.is_empty(), |row| {
                row.child(div().min_w_0().truncate().text_color(t.muted).child(dir.to_owned()))
                    .child(div().flex_none().text_color(t.muted).child("/"))
            })
            .child(div().flex_none().child(name.to_owned()))
            .children(note.map(|note| div().flex_none().ml(px(8.)).text_color(t.muted).child(note)));

        let (file_info, status, run_btns) = match file_info {
            Some((id, marks, info)) => {
                let run_btns = if doc.is_file() { self.run_controls(id, t, cx) } else { Vec::new() };
                (Some((id, marks)), self.server_status(id, info, t, cx), run_btns)
            }
            None => (None, Vec::new(), Vec::new()),
        };
        let button = |id, icon: IconName, label: &'static str, cx: &App| -> Trigger {
            icon_button(id, icon, 14., 24., cx).rounded(px(6.)).named(label)
        };
        let open = |doc: Doc| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                this.code.update(cx, |code, cx| code.open(doc.clone(), None, cx));
            })
        };
        let buttons = if doc.is_file() {
            let wrap = WrapPrefs::read(cx).for_path(&doc.path);
            let mut list = Vec::new();
            if let Some((id, true)) = file_info {
                list.push(
                    button("code-previous", IconName::ArrowUp, "이전 변경", cx).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.jump_change_in(id, false, cx);
                        },
                    )),
                );
                list.push(
                    button("code-next", IconName::ArrowDown, "다음 변경", cx).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.jump_change_in(id, true, cx);
                        },
                    )),
                );
            }
            let wrap_path = doc.path.clone();
            list.extend([
                button("code-compare", IconName::FileDiff, "변경 비교", cx).on_click(open(Doc::diff(&*doc.path, false))),
                button("code-blame", IconName::User, "작성자 보기", cx)
                    .selected(self.blame)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_blame(window, cx))),
                button("code-wrap", IconName::TextWrap, "자동 줄바꿈", cx)
                    .selected(wrap)
                    .on_click(cx.listener(move |this, _, window, cx| this.toggle_wrap_for_path(&wrap_path, window, cx))),
            ]);
            list
        } else {
            let (icon, label) =
                if self.split { (IconName::Rows2, "한 줄로 보기") } else { (IconName::Columns2, "나란히 보기") };
            let prev = button("code-previous", IconName::ArrowUp, "이전 변경", cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(at) = diff_at {
                        this.step_change_in(at, false, cx);
                    }
                },
            ));
            let next = button("code-next", IconName::ArrowDown, "다음 변경", cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(at) = diff_at {
                        this.step_change_in(at, true, cx);
                    }
                },
            ));
            vec![
                prev,
                next,
                button("code-split", icon, label, cx).on_click(cx.listener(|this, _, _, cx| this.toggle_split(cx))),
                button("code-open", IconName::File, "파일 열기", cx).on_click(open(Doc::file(&*doc.path))),
            ]
        };
        let revealed = doc.path.clone();
        let reveal = button("code-reveal", IconName::FolderOpen, "익스플로러에서 보기", cx).on_click(cx.listener(
            move |this, _, _, cx| this.code.update(cx, |code, cx| code.reveal_in_tree(&revealed, cx)),
        ));
        let blame = blame.map(|blame| div().min_w_0().max_w(relative(0.5)).truncate().text_color(t.muted).child(blame));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .h(px(30.))
            .pl(px(12.))
            .pr(px(6.))
            .border_b_1()
            .border_color(t.border)
            .text_size(text(12.))
            .child(path)
            .children(blame.map(|blame| blame.mr(px(6.))))
            .children(status)
            .children(run_btns)
            .children(buttons)
            .child(reveal)
    }

    fn bar(&self, id: u64, bar: Bar, t: Tokens, cx: &mut Context<Self>) -> Div {
        let button = |name: &'static str, label| Button::new(name).debug_selector(move || name.into()).xsmall().label(label);
        let (message, buttons) = match bar {
            Bar::Conflict => (
                "디스크에서 바뀐 파일이에요",
                vec![
                    button("code-reload", "디스크 내용 불러오기")
                        .on_click(cx.listener(move |this, _, window, cx| this.read(id, true, window, cx))),
                    button("code-overwrite", "내 내용으로 덮어쓰기")
                        .on_click(cx.listener(move |this, _, window, cx| this.save(id, true, window, cx))),
                ],
            ),
            Bar::Deleted => (
                "삭제된 파일이에요",
                vec![
                    button("code-restore", "다시 저장하기")
                        .on_click(cx.listener(move |this, _, window, cx| this.save(id, true, window, cx))),
                ],
            ),
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .px(px(12.))
            .py(px(5.))
            .bg(t.surface_2)
            .border_b_1()
            .border_color(t.border)
            .text_size(text(12.))
            .child(Icon::new(IconName::TriangleAlert).size(px(13.)).text_color(t.warn))
            .child(div().flex_1().child(message))
            .children(buttons)
    }
    /// Draws the header, conflict bar, editor/diff body, and hunk popover for one document.
    fn render_doc_inner(
        &mut self,
        folder: &str,
        doc: &Doc,
        fallback_focus: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Drawing it takes the editor to where the last reload scrolled.
        if let Some(at) = self.buffer_at(folder, doc) {
            self.buffers[at].scroll = None;
        }
        let t = tokens(cx);
        let message = |text: String| {
            let text = div().max_w_full().px(px(24.)).text_size(crate::theme::text(13.)).text_color(t.muted).child(text);
            div().size_full().flex().items_center().justify_center().track_focus(fallback_focus).child(text).into_any_element()
        };
        let (mut blame, mut bar, mut file_info, mut diff_at, mut popover_el) = (None, None, None, None, None);
        let body = if let Some(buffer) = self.buffer_at(folder, doc).map(|at| &self.buffers[at]) {
            let id = buffer.id;
            let has_marks = !buffer.hunks.is_empty();
            file_info = Some((id, has_marks, self.header_info(buffer)));
            blame = self.blame_text(buffer);
            bar = buffer.bar.map(|bar| (id, bar));
            if let Some(popover) = self.hunk_popover.filter(|p| p.buffer_id == id) {
                popover_el = self.render_hunk_popover(buffer, popover, t, cx);
            }
            match &buffer.editor {
                Some(editor) => {
                    if buffer.reveal > 0 {
                        // Runs when this draw is done.
                        cx.defer_in(window, move |this, _, cx| this.reveal(id, cx));
                    }
                    let editor_for_menu = editor.clone();
                    let marks_for_menu = buffer.marks.clone();
                    let servers = buffer.lsp.as_ref().map(|lsp| lsp.shared().clone());
                    let editor_el = Editor::new(editor)
                        .h(relative(1.))
                        .bordered(false)
                        .appearance(false)
                        .context_menu(move |menu, _, cx| {
                            let state = editor_for_menu.read(cx);
                            let in_change = {
                                let marks = marks_for_menu.0.borrow();
                                if marks.is_empty() {
                                    false
                                } else {
                                    let text = state.text().to_string();
                                    let rows = code_edit::touched_rows(&text, &state.selections());
                                    rows.iter().any(|r| !marks_in(&marks, r.clone()).is_empty())
                                }
                            };
                            editor_context_menu(menu, state, in_change, servers.as_ref(), cx)
                        });
                    div()
                        .size_full()
                        .capture_any_mouse_down(cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.on_editor_mouse_down(id, event, window, cx);
                        }))
                        .child(editor_el)
                        .into_any_element()
                }
                None => message(buffer.error.clone().unwrap_or_default()),
            }
        } else {
            diff_at = self.diff_at(folder, doc);
            match diff_at.map(|at| &self.diffs[at].body) {
                Some(DiffBody::Ready { state, .. }) => Diff::new(state).header_visible(false).into_any_element(),
                Some(DiffBody::Message(text)) => message(text.clone()),
                Some(DiffBody::Loading) | None => message(String::new()),
            }
        };
        let header = self.header(doc, file_info, diff_at, blame, t, cx);
        let bar = bar.map(|(id, bar)| self.bar(id, bar, t, cx));
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(header)
            .children(bar)
            .child(div().flex_1().min_h_0().child(body))
            .children(popover_el)
            .into_any_element()
    }
}

/// What to do with a tab that has unsaved changes.
#[derive(Clone, Copy)]
enum Answer {
    Stay,
    Discard,
    Save,
}

impl Render for CodeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let t = tokens(cx);
        let root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.bg)
            .text_color(t.text)
            .key_context(KEY_CONTEXT)
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if let Some(popover) = this.hunk_popover.take() {
                    cx.stop_propagation();
                    this.notify_buffer(popover.buffer_id, cx);
                }
            }))
            .on_action(cx.listener(Self::save_shown))
            .on_action(cx.listener(Self::run_shown))
            .on_action(cx.listener(|this, _: &ToggleComment, window, cx| this.run_edit(EditCommand::ToggleComment, window, cx)))
            .on_action(
                cx.listener(|this, _: &SelectNextOccurrence, window, cx| {
                    this.run_edit(EditCommand::SelectNextOccurrence, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &MoveLinesUp, window, cx| this.run_edit(EditCommand::MoveLinesUp, window, cx)))
            .on_action(cx.listener(|this, _: &MoveLinesDown, window, cx| this.run_edit(EditCommand::MoveLinesDown, window, cx)))
            .on_action(cx.listener(|this, _: &CopyLinesUp, window, cx| this.run_edit(EditCommand::CopyLinesUp, window, cx)))
            .on_action(cx.listener(|this, _: &CopyLinesDown, window, cx| this.run_edit(EditCommand::CopyLinesDown, window, cx)))
            .on_action(cx.listener(Self::toggle_wrap_shown))
            .on_action(cx.listener(|this, _: &NextChange, _, cx| this.jump_change_shown(true, cx)))
            .on_action(cx.listener(|this, _: &PrevChange, _, cx| this.jump_change_shown(false, cx)))
            .on_action(cx.listener(Self::revert_shown))
            .on_action(cx.listener(Self::send_to_chat_shown));
        let Some((folder, doc)) = self.front(cx) else { return root };
        let focus = self.focus.clone();
        servers::with_actions(root, cx.entity(), folder.clone(), doc.clone()).child(self.render_doc_inner(&folder, &doc, &focus, window, cx))
    }
}

/// Light per-group view over the single [`CodeView`], drawing one document and redrawing only when
/// that document (or a shared display setting) changes.
pub struct DocPane {
    view: Entity<CodeView>,
    folder: String,
    doc: Doc,
    focus: FocusHandle,
    #[cfg(test)]
    pub renders: usize,
    _subscription: Subscription,
}

impl DocPane {
    pub fn new(view: Entity<CodeView>, folder: String, doc: Doc, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe_in(&view, window, |this, _, event: &CodeViewEvent, window, cx| match event {
            CodeViewEvent::DocChanged { folder, doc } if *folder == this.folder && *doc == this.doc => {
                if this.focus.is_focused(window) {
                    this.focus(window, cx);
                }
                cx.notify();
            }
            CodeViewEvent::AllChanged => cx.notify(),
            _ => {}
        });
        Self {
            view,
            folder,
            doc,
            focus: cx.focus_handle(),
            #[cfg(test)]
            renders: 0,
            _subscription: subscription,
        }
    }

    pub fn set_doc(&mut self, folder: String, doc: Doc, cx: &mut Context<Self>) {
        if self.folder != folder || self.doc != doc {
            self.folder = folder;
            self.doc = doc;
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.view.update(cx, |view, cx| view.focus_doc(&self.folder, &self.doc, Some(&self.focus), window, cx));
    }

    #[cfg(test)]
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window) || self.view.read(cx).doc_has_focus(&self.folder, &self.doc, window, cx)
    }
}

impl Render for DocPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let t = tokens(cx);
        let (folder, doc, focus) = (self.folder.clone(), self.doc.clone(), self.focus.clone());
        let inner = self.view.update(cx, |view, cx| view.render_doc_inner(&folder, &doc, &focus, window, cx));
        servers::with_actions(div(), self.view.clone(), folder, doc)
            .flex()
            .flex_col()
            .size_full()
            .bg(t.bg)
            .text_color(t.text)
            .key_context(KEY_CONTEXT)
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if this.view.update(cx, |view, cx| view.close_popover_for(&this.folder, &this.doc, cx)) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &Save, window, cx| {
                this.view.update(cx, |view, cx| view.save_doc(&this.folder, &this.doc, window, cx));
            }))
            .on_action(cx.listener(|this, _: &Run, window, cx| {
                this.view.update(cx, |view, cx| view.run_doc(&this.folder, &this.doc, window, cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleComment, window, cx| {
                this.view.update(cx, |view, cx| view.run_edit_doc(&this.folder, &this.doc, EditCommand::ToggleComment, window, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectNextOccurrence, window, cx| {
                this.view.update(cx, |view, cx| {
                    view.run_edit_doc(&this.folder, &this.doc, EditCommand::SelectNextOccurrence, window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &MoveLinesUp, window, cx| {
                this.view.update(cx, |view, cx| view.run_edit_doc(&this.folder, &this.doc, EditCommand::MoveLinesUp, window, cx));
            }))
            .on_action(cx.listener(|this, _: &MoveLinesDown, window, cx| {
                this.view.update(cx, |view, cx| view.run_edit_doc(&this.folder, &this.doc, EditCommand::MoveLinesDown, window, cx));
            }))
            .on_action(cx.listener(|this, _: &CopyLinesUp, window, cx| {
                this.view.update(cx, |view, cx| view.run_edit_doc(&this.folder, &this.doc, EditCommand::CopyLinesUp, window, cx));
            }))
            .on_action(cx.listener(|this, _: &CopyLinesDown, window, cx| {
                this.view.update(cx, |view, cx| view.run_edit_doc(&this.folder, &this.doc, EditCommand::CopyLinesDown, window, cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleWrap, window, cx| {
                this.view.update(cx, |view, cx| view.toggle_wrap_doc(&this.folder, &this.doc, window, cx));
            }))
            .on_action(cx.listener(|this, _: &NextChange, _, cx| {
                this.view.update(cx, |view, cx| view.jump_change_doc(&this.folder, &this.doc, true, cx));
            }))
            .on_action(cx.listener(|this, _: &PrevChange, _, cx| {
                this.view.update(cx, |view, cx| view.jump_change_doc(&this.folder, &this.doc, false, cx));
            }))
            .on_action(cx.listener(|this, _: &RevertChange, window, cx| {
                this.view.update(cx, |view, cx| view.revert_doc(&this.folder, &this.doc, window, cx));
            }))
            .on_action(cx.listener(|this, _: &SendToChat, _, cx| {
                this.view.update(cx, |view, cx| view.send_to_chat_doc(&this.folder, &this.doc, cx));
            }))
            .child(inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::tests::{TempFolder, code_on};
    use crate::code_text::place_of;
    use gpui_component::Root;
    use std::prelude::v1::test;

    pub(super) struct Window<'a> {
        pub(super) view: Entity<CodeView>,
        pub(super) code: Entity<Code>,
        pub(super) cx: &'a mut VisualTestContext,
    }

    pub(super) fn mount<'a>(folder: &TempFolder, cx: &'a mut TestAppContext) -> Window<'a> {
        cx.update(gpui_component::init);
        cx.update(bind_keys);
        let code = code_on(folder, cx);
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let shown = cx.new(|cx| CodeView::new(code.clone(), window, cx));
            view = Some(shown.clone());
            Root::new(shown, window, cx)
        });
        cx.run_until_parked();
        Window { view: view.unwrap(), code, cx }
    }

    impl Window<'_> {
        /// Opens the document and gives it the keyboard, as the window does.
        pub(super) fn open(&mut self, doc: Doc, place: Option<Place>) {
            self.code.update(self.cx, |code, cx| code.open(doc, place, cx));
            self.view.update_in(self.cx, |view, window, cx| view.focus(window, cx));
            self.cx.run_until_parked();
        }

        pub(super) fn editor(&mut self) -> Entity<EditorState> {
            self.view.read_with(self.cx, |view, cx| view.buffers[view.front_buffer(cx).unwrap()].editor.clone().unwrap())
        }

        pub(super) fn text(&mut self) -> String {
            let editor = self.editor();
            editor.read_with(self.cx, |editor, _| editor.text().to_string())
        }

        pub(super) fn place(&mut self) -> Place {
            let editor = self.editor();
            editor.read_with(self.cx, |editor, _| place_of(editor.text(), editor.cursor()))
        }

        pub(super) fn undo(&mut self) {
            self.cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-z" } else { "ctrl-z" });
            self.wait(COMPARE_DELAY * 2);
        }

        pub(super) fn redo(&mut self) {
            self.cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-shift-z" } else { "ctrl-y" });
            self.wait(COMPARE_DELAY * 2);
        }

        fn bar(&mut self) -> Option<Bar> {
            self.view.read_with(self.cx, |view, cx| view.buffers[view.front_buffer(cx).unwrap()].bar)
        }

        pub(super) fn dirty(&mut self) -> bool {
            self.code.read_with(self.cx, |code, _| code.docs().iter().any(|open| open.dirty))
        }

        pub(super) fn save(&mut self) {
            self.cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-s" } else { "ctrl-s" });
            self.cx.run_until_parked();
        }

        pub(super) fn disk_changed(&mut self, folder: &TempFolder) {
            self.code.update(self.cx, |code, cx| code.disk_changed(folder.path(), cx));
            self.cx.run_until_parked();
        }

        pub(super) fn wait(&mut self, time: Duration) {
            self.cx.executor().advance_clock(time);
            self.cx.run_until_parked();
        }

        pub(super) fn click(&mut self, name: &'static str) {
            let bounds = self.cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not drawn"));
            self.cx.simulate_click(bounds.center(), Modifiers::default());
            self.cx.run_until_parked();
        }

        fn marks(&mut self) -> Vec<Mark> {
            self.view.read_with(self.cx, |view, cx| view.buffers[view.front_buffer(cx).unwrap()].marks.0.borrow().clone())
        }

        fn bracket_ranges(&mut self) -> Vec<Range<usize>> {
            self.view.read_with(self.cx, |view, cx| {
                view.buffers[view.front_buffer(cx).unwrap()]
                    .bracket_marks
                    .as_ref()
                    .map_or_else(Vec::new, |marks| marks.get_ranges(cx))
            })
        }

        fn word_ranges(&mut self) -> Vec<Range<usize>> {
            self.view.read_with(self.cx, |view, cx| {
                view.buffers[view.front_buffer(cx).unwrap()]
                    .word_marks
                    .as_ref()
                    .map_or_else(Vec::new, |marks| marks.get_ranges(cx))
            })
        }

        fn soft_wrap(&mut self, path: &str) -> bool {
            self.view.read_with(self.cx, |view, _| {
                view.buffers.iter().find(|buffer| buffer.path == path).unwrap().soft_wrap
            })
        }
    }

    #[gpui::test]
    fn edits_are_saved_with_their_line_endings(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-save", &[("a.rs", "one\ntwo\n"), ("b.txt", "one\r\ntwo\r\n")]);
        let mut w = mount(&folder, cx);
        for (path, saved) in [("a.rs", "xone\ntwo\n"), ("b.txt", "x\r\none\r\ntwo\r\n")] {
            w.open(Doc::file(path), None);
            assert!(!w.dirty());
            w.cx.simulate_input("x");
            if path == "b.txt" {
                w.cx.simulate_keystrokes("enter");
            }
            w.cx.run_until_parked();
            assert!(w.dirty(), "{path}");
            w.save();
            assert_eq!(folder.read(path), saved);
            assert!(!w.dirty());
            assert_eq!(w.bar(), None);
        }
        // Its own save isn't read again, which would lose the history.
        w.cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-z" } else { "ctrl-z" });
        w.wait(COMPARE_DELAY * 2);
        assert!(w.dirty());
    }

    #[gpui::test]
    fn undoing_an_edit_makes_the_file_clean_again(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-undo", &[("a.txt", "one")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), None);
        w.cx.simulate_input("x");
        assert!(w.dirty());
        w.cx.simulate_keystrokes("backspace");
        assert!(w.dirty(), "not compared yet");
        w.wait(COMPARE_DELAY * 2);
        assert!(!w.dirty());
    }

    #[gpui::test]
    fn outside_changes_reload_a_clean_file_and_ask_about_an_edited_one(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-outside", &[("a.txt", "one\ntwo\nthree\n")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), Some(Place { line: 2, column: 3 }));
        folder.write("a.txt", "one\ntwo\nthree\nfour\n");
        w.disk_changed(&folder);
        assert_eq!(w.text(), "one\ntwo\nthree\nfour\n");
        assert_eq!((w.bar(), w.dirty()), (None, false));
        assert_eq!(w.place(), Place { line: 2, column: 3 });

        w.cx.simulate_input("X");
        folder.write("a.txt", "outside");
        w.disk_changed(&folder);
        assert_eq!(w.bar(), Some(Bar::Conflict));
        assert_eq!(w.text(), "one\ntwXo\nthree\nfour\n");
        w.click("code-reload");
        assert_eq!((w.text().as_str(), w.bar(), w.dirty()), ("outside", None, false));

        std::fs::remove_file(folder.0.join("a.txt")).unwrap();
        w.disk_changed(&folder);
        assert_eq!(w.bar(), Some(Bar::Deleted));
        w.view.update_in(w.cx, |view, window, cx| view.focus(window, cx));
        w.save();
        assert_eq!((folder.read("a.txt").as_str(), w.bar()), ("outside", None));
    }

    #[gpui::test]
    fn an_outside_change_is_one_undo_step_of_its_own(cx: &mut TestAppContext) {
        let folder = TempFolder::new("reload-undo", &[("a.txt", "one\ntwo\n")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), None);
        // Loading it is not a step.
        w.undo();
        assert_eq!((w.text().as_str(), w.dirty()), ("one\ntwo\n", false));

        w.cx.simulate_input("a");
        w.save();
        folder.write("a.txt", "aone\ntwo\nthree\n");
        w.disk_changed(&folder);
        assert_eq!((w.text().as_str(), w.bar(), w.dirty()), ("aone\ntwo\nthree\n", None, false));
        assert_eq!(w.place(), Place { line: 1, column: 2 });
        // Right where the cursor is, and still not part of the change or of what was typed before.
        w.cx.simulate_input("b");
        w.undo();
        assert_eq!((w.text().as_str(), w.dirty()), ("aone\ntwo\nthree\n", false));

        w.undo();
        assert_eq!((w.text().as_str(), w.dirty()), ("aone\ntwo\n", true));
        assert_eq!(w.place(), Place { line: 1, column: 2 });
        w.undo();
        assert_eq!(w.text(), "one\ntwo\n");
        w.redo();
        w.redo();
        assert_eq!((w.text().as_str(), w.dirty()), ("aone\ntwo\nthree\n", false));

        // What was undone is saved like any edit.
        w.undo();
        w.save();
        assert_eq!((folder.read("a.txt").as_str(), w.bar(), w.dirty()), ("aone\ntwo\n", None, false));
    }

    #[gpui::test]
    fn small_outside_changes_are_not_taken_for_typing(cx: &mut TestAppContext) {
        let folder = TempFolder::new("reload-small", &[("a.txt", ""), ("b.txt", "x\n")]);
        let mut w = mount(&folder, cx);
        for (path, typed, outside) in [("a.txt", "a", "ab"), ("b.txt", "a", "ax\nb")] {
            w.open(Doc::file(path), None);
            w.cx.simulate_input(typed);
            w.save();
            let saved = w.text();
            folder.write(path, outside);
            w.disk_changed(&folder);
            assert_eq!(w.text(), outside);
            w.undo();
            assert_eq!(w.text(), saved, "{path}");
        }
    }

    #[gpui::test]
    fn a_reload_keeps_the_selection_and_the_lines_on_screen(cx: &mut TestAppContext) {
        let long: String = (1..=500).map(|n| format!("{n}\n")).collect();
        let folder = TempFolder::new("reload-scroll", &[("a.txt", &long), ("b.txt", "")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), Some(Place { line: 300, column: 1 }));
        w.cx.simulate_keystrokes("shift-right shift-right");
        let editor = w.editor();
        let shown = |w: &mut Window| {
            editor.read_with(w.cx, |editor, _| {
                let first = editor.visible_row_range().unwrap().start;
                let line = editor.text().slice_line(first).to_string();
                (line, editor.selected_value().to_string(), editor.text().offset_to_point(editor.cursor()).row)
            })
        };
        let (first, selected, row) = shown(&mut w);
        assert_eq!((selected.as_str(), row), ("30", 299));

        folder.write("a.txt", &format!("new\nnew\n{long}"));
        w.disk_changed(&folder);
        assert_eq!(shown(&mut w), (first.clone(), selected.clone(), 301));

        // Twice while another file is in front.
        w.open(Doc::file("b.txt"), None);
        for added in [5, 9] {
            folder.write("a.txt", &format!("{}{long}", "new\n".repeat(added)));
            w.disk_changed(&folder);
        }
        w.open(Doc::file("a.txt"), None);
        assert_eq!(shown(&mut w), (first, selected, 308));
    }

    #[gpui::test]
    fn loading_the_disk_text_over_unsaved_text_can_be_undone(cx: &mut TestAppContext) {
        let folder = TempFolder::new("reload-button", &[("a.txt", "one\ntwo\n")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), None);
        w.cx.simulate_input("mine ");
        folder.write("a.txt", "theirs\n");
        w.disk_changed(&folder);
        w.click("code-reload");
        assert_eq!((w.text().as_str(), w.bar(), w.dirty()), ("theirs\n", None, false));
        w.view.update_in(w.cx, |view, window, cx| view.focus(window, cx));
        w.undo();
        assert_eq!((w.text().as_str(), w.bar(), w.dirty()), ("mine one\ntwo\n", None, true));
        w.save();
        assert_eq!((folder.read("a.txt").as_str(), w.bar()), ("mine one\ntwo\n", None));
    }

    #[gpui::test]
    fn a_reload_waits_for_text_that_is_being_composed(cx: &mut TestAppContext) {
        let folder = TempFolder::new("reload-compose", &[("a.txt", "하나\n")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), None);
        let editor = w.editor();
        editor.update_in(w.cx, |editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
        });
        folder.write("a.txt", "둘\n");
        w.disk_changed(&folder);
        assert_eq!((w.text().as_str(), w.bar()), ("ㅎ하나\n", Some(Bar::Conflict)));
        assert!(editor.read_with(w.cx, |editor, _| editor.is_composing()));

        w.click("code-reload");
        assert_eq!((w.text().as_str(), w.bar(), w.dirty()), ("둘\n", None, false));
        assert!(!editor.read_with(w.cx, |editor, _| editor.is_composing()));
        w.view.update_in(w.cx, |view, window, cx| view.focus(window, cx));
        w.undo();
        assert_eq!(w.text(), "ㅎ하나\n");
    }

    #[gpui::test]
    fn undoing_a_reload_keeps_the_line_ends_sane(cx: &mut TestAppContext) {
        let folder = TempFolder::new("reload-crlf", &[("a.txt", "하나\r\n둘\r\n")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), None);
        // The same line ends.
        folder.write("a.txt", "하나\r\n셋\r\n둘\r\n");
        w.disk_changed(&folder);
        assert_eq!((w.text().as_str(), w.dirty()), ("하나\n셋\n둘\n", false));
        w.undo();
        w.save();
        assert_eq!(folder.read("a.txt"), "하나\r\n둘\r\n");

        // Mixed by a change that added a line with `\n` alone.
        folder.write("a.txt", "하나\r\n둘\r\n셋\n");
        w.disk_changed(&folder);
        assert_eq!((w.text().as_str(), w.dirty()), ("하나\r\n둘\r\n셋\n", false));
        w.undo();
        assert!(w.dirty());
        w.save();
        assert_eq!((folder.read("a.txt").as_str(), w.dirty()), ("하나\r\n둘\r\n", false));
        w.disk_changed(&folder);
        assert_eq!(w.bar(), None);

        // Turned into `\n` as a whole: that stays, only the text comes back.
        folder.write("a.txt", "하나\n둘\n넷\n");
        w.disk_changed(&folder);
        w.undo();
        w.save();
        assert_eq!(folder.read("a.txt"), "하나\n둘\n");
    }

    #[gpui::test]
    fn saving_over_an_outside_change_asks_first(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-conflict", &[("a.txt", "one")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), None);
        w.cx.simulate_input("mine ");
        folder.write("a.txt", "theirs");
        w.save();
        assert_eq!((folder.read("a.txt").as_str(), w.bar(), w.dirty()), ("theirs", Some(Bar::Conflict), true));
        w.click("code-overwrite");
        assert_eq!((folder.read("a.txt").as_str(), w.bar(), w.dirty()), ("mine one", None, false));
    }

    #[gpui::test]
    fn saving_a_file_that_was_only_touched_does_not_ask(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-touched", &[("a.txt", "one")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), None);
        w.cx.simulate_input("mine ");
        let file = std::fs::File::options().write(true).open(folder.0.join("a.txt")).unwrap();
        file.set_modified(std::time::SystemTime::now() + Duration::from_secs(5)).unwrap();
        w.save();
        assert_eq!((folder.read("a.txt").as_str(), w.bar(), w.dirty()), ("mine one", None, false));
    }

    #[gpui::test]
    fn closing_an_edited_file_asks(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-close", &[("a.txt", "one"), ("b.txt", "two")]);
        let mut w = mount(&folder, cx);
        for path in ["a.txt", "b.txt"] {
            w.open(Doc::file(path), None);
            w.cx.simulate_input("x");
        }
        let close = |w: &mut Window, path: &str| {
            w.code.update(w.cx, |code, cx| code.close(&Doc::file(path), cx));
            w.cx.run_until_parked();
        };
        close(&mut w, "b.txt");
        w.click("close-cancel");
        assert_eq!(w.code.read_with(w.cx, |code, _| code.docs().len()), 2);
        close(&mut w, "b.txt");
        w.click("close-save");
        assert_eq!(folder.read("b.txt"), "xtwo");
        close(&mut w, "a.txt");
        w.click("close-discard");
        assert_eq!(folder.read("a.txt"), "one");
        assert_eq!(w.code.read_with(w.cx, |code, _| code.docs().len()), 0);
        assert!(w.view.read_with(w.cx, |view, _| view.buffers.is_empty()));
    }

    #[gpui::test]
    fn a_failed_save_keeps_the_tab(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-close-fail", &[("a.txt", "one")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), None);
        w.cx.simulate_input("x");
        folder.write("a.txt", "theirs");
        w.code.update(w.cx, |code, cx| code.close(&Doc::file("a.txt"), cx));
        w.cx.run_until_parked();
        w.click("close-save");
        assert_eq!((w.bar(), w.dirty(), w.text().as_str()), (Some(Bar::Conflict), true, "xone"));
    }

    #[gpui::test]
    fn a_renamed_file_keeps_its_unsaved_text(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-rename", &[("src/a.txt", "one")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("src/a.txt"), None);
        w.cx.simulate_input("x");
        std::fs::rename(folder.0.join("src"), folder.0.join("lib")).unwrap();
        w.code.update(w.cx, |code, cx| code.moved("src", "lib", cx));
        w.cx.run_until_parked();
        assert_eq!((w.text().as_str(), w.bar(), w.dirty()), ("xone", None, true));
        w.save();
        assert_eq!(folder.read("lib/a.txt"), "xone");
        assert!(!folder.0.join("src").exists());
    }

    #[gpui::test]
    fn goes_to_a_place_and_scrolls_there(cx: &mut TestAppContext) {
        let long: String = (1..=500).map(|n| format!("{n} 가나다\n")).collect();
        let folder = TempFolder::new("edit-goto", &[("a.txt", &long)]);
        let mut w = mount(&folder, cx);
        for line in [400, 20] {
            // The first time the file isn't loaded yet.
            w.open(Doc::file("a.txt"), Some(Place { line, column: 6 }));
            let editor = w.editor();
            editor.read_with(w.cx, |editor, _| {
                assert_eq!(place_of(editor.text(), editor.cursor()), Place { line, column: 6 });
                let rows = editor.visible_row_range().unwrap();
                assert!(rows.contains(&(line - 1)), "{line} is not in {rows:?}");
            });
        }
    }

    #[gpui::test]
    fn shows_git_changes(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-git", &[("a.txt", "one\ntwo\n"), ("b.bin", "a\0b")]);
        folder.git(&["init", "-q", "-b", "main"]);
        folder.git(&["add", "a.txt"]);
        folder.git(&["commit", "-qm", "First"]);
        folder.write("a.txt", "one\n2\n");
        let mut w = mount(&folder, cx);
        let shown = |w: &mut Window| {
            w.view.read_with(w.cx, |view, cx| match &view.diffs[view.front_diff(cx).unwrap()].body {
                DiffBody::Loading => "loading".to_owned(),
                DiffBody::Message(text) => text.clone(),
                DiffBody::Ready { state, .. } => {
                    let file = &state.read(cx).files()[0];
                    format!("+{} -{}", file.additions(), file.deletions())
                }
            })
        };
        w.open(Doc::diff("a.txt", true), None);
        assert_eq!(shown(&mut w), "바뀐 내용이 없어요");
        folder.git(&["add", "a.txt"]);
        w.disk_changed(&folder);
        assert_eq!(shown(&mut w), "+1 -1");
        w.click("code-split");
        w.click("code-next");
        w.open(Doc::diff("a.txt", false), None);
        assert_eq!(shown(&mut w), "바뀐 내용이 없어요");
        w.open(Doc::diff("b.bin", false), None);
        assert_eq!(shown(&mut w), "바이너리 파일은 비교할 수 없어요");
        w.open(Doc::commit("a.txt", folder.read(".git/refs/heads/main").trim(), None), None);
        assert_eq!(shown(&mut w), "+2 -0");

        w.click("code-open");
        assert_eq!(w.code.read_with(w.cx, |code, _| code.front().cloned()), Some(Doc::file("a.txt")));
        assert_eq!(w.marks(), []);
        w.view.update_in(w.cx, |view, window, cx| view.focus(window, cx));
        w.click("code-blame");
        let blame = |w: &mut Window| {
            w.view.read_with(w.cx, |view, cx| view.blame_text(&view.buffers[view.front_buffer(cx).unwrap()])).unwrap()
        };
        assert_eq!(blame(&mut w), "t · 방금 · First");
        w.cx.simulate_input("x");
        w.wait(MARKS_DELAY * 2);
        assert_eq!(w.marks(), [Mark { rows: 0..1, kind: MarkKind::Modified }]);
        assert_eq!(blame(&mut w), "아직 커밋하지 않은 줄이에요");
    }

    #[gpui::test]
    fn says_why_a_file_cannot_be_shown_until_it_can(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-missing", &[]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.txt"), None);
        assert!(w.view.read_with(w.cx, |view, _| view.buffers[0].error.is_some()));
        folder.write("a.txt", "one");
        w.disk_changed(&folder);
        assert_eq!(w.text(), "one");
        w.cx.simulate_input("x");
        assert_eq!(w.text(), "xone", "got the keyboard when the text came");
    }

    #[gpui::test]
    fn highlights_the_bracket_pair_around_the_cursor(cx: &mut TestAppContext) {
        let code = "fn f(a: [i32; 2]) { let s = \"(\"; a[0] }\n";
        let folder = TempFolder::new("edit-brackets", &[("a.rs", code)]);
        let mut w = mount(&folder, cx);
        let expect = |open: usize, close: usize| vec![open..open + 1, close..close + 1];

        // Cursor inside the outer `{ ... }` block (on `let`).
        let brace_open = code.find('{').unwrap();
        let brace_close = code.rfind('}').unwrap();
        let inner_open = code.find("[0]").unwrap();
        let inner_close = inner_open + 2;
        w.open(Doc::file("a.rs"), Some(Place { line: 1, column: 22 }));
        assert_eq!(w.bracket_ranges(), expect(brace_open, brace_close));
        assert!(!w.dirty());

        // Moving the cursor into `a[0]` switches to `[0]`, still clean and without touching undo.
        let editor = w.editor();
        editor.update(w.cx, |editor, cx| editor.set_selected_range(inner_open + 1..inner_open + 1, cx));
        w.cx.run_until_parked();
        assert_eq!(w.bracket_ranges(), expect(inner_open, inner_close));
        assert!(!w.dirty());

        // Non-empty selection clears bracket marks.
        editor.update(w.cx, |editor, cx| editor.set_selected_range(inner_open..inner_close, cx));
        w.cx.run_until_parked();
        assert_eq!(w.bracket_ranges(), Vec::<Range<usize>>::new());

        // Collapsing selection back inside `a[0]` restores marks; moving outside clears them.
        editor.update(w.cx, |editor, cx| editor.set_selected_range(inner_open + 1..inner_open + 1, cx));
        w.cx.run_until_parked();
        assert_eq!(w.bracket_ranges(), expect(inner_open, inner_close));
        editor.update(w.cx, |editor, cx| editor.set_selected_range(0..0, cx));
        w.cx.run_until_parked();
        assert_eq!(w.bracket_ranges(), Vec::<Range<usize>>::new());
        assert!(!w.dirty());

        // Editing updates bracket offsets after recomputation.
        editor.update(w.cx, |editor, cx| editor.set_selected_range(inner_open + 1..inner_open + 1, cx));
        w.cx.run_until_parked();
        w.cx.simulate_input("12");
        w.cx.run_until_parked();
        assert_eq!(w.bracket_ranges(), expect(inner_open, inner_close + 2));

        // Reloading from disk updates bracket pairs without dirtying the buffer.
        w.save();
        let reloaded = "fn g() { (1) }\n";
        folder.write("a.rs", reloaded);
        w.disk_changed(&folder);
        let p_open = reloaded.find("(1)").unwrap();
        editor.update(w.cx, |editor, cx| editor.set_selected_range(p_open + 1..p_open + 1, cx));
        w.cx.run_until_parked();
        assert_eq!(w.bracket_ranges(), expect(p_open, p_open + 2));
        assert!(!w.dirty());
    }

    #[gpui::test]
    fn skips_bracket_marks_for_files_over_two_megabytes(cx: &mut TestAppContext) {
        let mut huge = String::with_capacity(MAX_BRACKET_BYTES + 16);
        huge.push('(');
        huge.push_str(&"a".repeat(MAX_BRACKET_BYTES));
        huge.push(')');
        let folder = TempFolder::new("edit-brackets-huge", &[("big.rs", &huge)]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("big.rs"), Some(Place { line: 1, column: 2 }));
        assert_eq!(w.bracket_ranges(), Vec::<Range<usize>>::new());
        assert!(!w.dirty());
    }

    #[gpui::test]
    fn toggle_comment_shortcut_undoes_in_one_step_and_skips_ime(cx: &mut TestAppContext) {
        let key = if cfg!(target_os = "macos") { "cmd-/" } else { "ctrl-/" };
        let folder = TempFolder::new("edit-comment", &[("a.rs", "  one\n  two\n")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.rs"), Some(Place { line: 1, column: 3 }));
        w.cx.simulate_keystrokes("shift-down");
        w.cx.simulate_keystrokes(key);
        w.cx.run_until_parked();
        assert_eq!(w.text(), "  // one\n  // two\n");

        // Second press uncomments; one undo re-applies comments, another restores original.
        w.cx.simulate_keystrokes(key);
        w.cx.run_until_parked();
        assert_eq!(w.text(), "  one\n  two\n");
        w.undo();
        assert_eq!(w.text(), "  // one\n  // two\n");
        w.undo();
        assert_eq!((w.text().as_str(), w.dirty()), ("  one\n  two\n", false));

        // Typing right before toggle comment stays a separate undo step.
        w.open(Doc::file("a.rs"), Some(Place { line: 1, column: 6 }));
        w.cx.simulate_input("!");
        w.cx.simulate_keystrokes(key);
        w.cx.run_until_parked();
        assert_eq!(w.text(), "  // one!\n  two\n");
        w.undo();
        assert_eq!(w.text(), "  one!\n  two\n");
        w.undo();
        assert_eq!(w.text(), "  one\n  two\n");

        // IME composition blocks editing commands.
        let editor = w.editor();
        editor.update_in(w.cx, |editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
        });
        let during_ime = w.text();
        w.cx.simulate_keystrokes(key);
        w.cx.run_until_parked();
        assert_eq!(w.text(), during_ime);
    }

    #[gpui::test]
    fn select_next_occurrence_shortcut_respects_whole_word_and_scrolls(cx: &mut TestAppContext) {
        let key = if cfg!(target_os = "macos") { "cmd-d" } else { "ctrl-d" };
        let mut long = String::from("foo foobar\n");
        for n in 2..=300 {
            long.push_str(&format!("line {n}\n"));
        }
        long.push_str("foo\n");
        let folder = TempFolder::new("edit-select-next", &[("a.rs", &long)]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.rs"), Some(Place { line: 1, column: 2 }));

        // First press selects word under cursor (`foo`), setting whole-word mode.
        w.cx.simulate_keystrokes(key);
        w.cx.run_until_parked();
        let editor = w.editor();
        assert_eq!(editor.read_with(w.cx, |editor, _| editor.selections()), vec![(0..3, false)]);

        // Second press skips `foobar` and selects the `foo` on line 301, scrolling it into view.
        w.cx.simulate_keystrokes(key);
        w.cx.run_until_parked();
        let last_foo = long.rfind("foo").unwrap();
        let (sels, rows) = editor.read_with(w.cx, |editor, _| (editor.selections(), editor.visible_row_range().unwrap()));
        assert_eq!(sels, vec![(last_foo..last_foo + 3, false), (0..3, false)]);
        assert!(rows.contains(&300), "line 301 not visible in {rows:?}");

        // Moving the cursor resets whole-word mode so manual selection matches inside `foobar`.
        editor.update(w.cx, |editor, cx| editor.set_selected_range(0..3, cx));
        w.cx.run_until_parked();
        w.cx.simulate_keystrokes(key);
        w.cx.run_until_parked();
        assert_eq!(editor.read_with(w.cx, |editor, _| editor.selections()), vec![(4..7, false), (0..3, false)]);
    }

    #[gpui::test]
    fn move_and_copy_lines_shortcuts_win_over_library_and_undo_in_one_step(cx: &mut TestAppContext) {
        let folder = TempFolder::new("edit-lines", &[("a.rs", "one\ntwo\nthree")]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.rs"), Some(Place { line: 2, column: 2 }));

        // Move line down swaps with last line without creating a trailing newline.
        w.cx.simulate_keystrokes("alt-down");
        w.cx.run_until_parked();
        assert_eq!((w.text().as_str(), w.place()), ("one\nthree\ntwo", Place { line: 3, column: 2 }));
        w.undo();
        assert_eq!((w.text().as_str(), w.place(), w.dirty()), ("one\ntwo\nthree", Place { line: 2, column: 2 }, false));

        // Move line up.
        w.cx.simulate_keystrokes("alt-up");
        w.cx.run_until_parked();
        assert_eq!((w.text().as_str(), w.place()), ("two\none\nthree", Place { line: 1, column: 2 }));
        w.undo();
        assert_eq!(w.text(), "one\ntwo\nthree");

        // Shift+Alt+Down copies line rather than adding a cursor, placing selection on the lower copy.
        w.cx.simulate_keystrokes("shift-alt-down");
        w.cx.run_until_parked();
        let editor = w.editor();
        assert_eq!(w.text(), "one\ntwo\ntwo\nthree");
        assert_eq!(editor.read_with(w.cx, |editor, _| editor.selections().len()), 1);
        assert_eq!(w.place(), Place { line: 3, column: 2 });
        w.undo();
        assert_eq!((w.text().as_str(), w.place(), w.dirty()), ("one\ntwo\nthree", Place { line: 2, column: 2 }, false));

        // Shift+Alt+Up copies line and keeps selection on the upper copy.
        w.cx.simulate_keystrokes("shift-alt-up");
        w.cx.run_until_parked();
        assert_eq!(w.text(), "one\ntwo\ntwo\nthree");
        assert_eq!(w.place(), Place { line: 2, column: 2 });
        w.undo();
        assert_eq!((w.text().as_str(), w.dirty()), ("one\ntwo\nthree", false));

        // Palette event path works identically.
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::Edit(EditCommand::ToggleComment)));
        w.cx.run_until_parked();
        assert_eq!(w.text(), "one\n// two\nthree");
    }

    #[gpui::test]
    fn indents_per_file_and_updates_on_rename_and_empty_reload(cx: &mut TestAppContext) {
        let folder = TempFolder::new(
            "edit-indent",
            &[
                ("four.rs", "fn f() {\n    a();\n}\n"),
                ("two.rs", "fn f() {\n  a();\n}\n"),
                ("main.go", "package main\n"),
                ("empty.txt", ""),
                ("plain.js", "const x = 1;\n"),
            ],
        );
        let mut w = mount(&folder, cx);

        // 4-space Rust file -> Tab inserts 4 spaces.
        w.open(Doc::file("four.rs"), Some(Place { line: 1, column: 1 }));
        w.cx.simulate_keystrokes("tab");
        w.cx.run_until_parked();
        assert!(w.text().starts_with("    fn f()"));

        // 2-space Rust file -> Tab inserts 2 spaces.
        w.open(Doc::file("two.rs"), Some(Place { line: 1, column: 1 }));
        w.cx.simulate_keystrokes("tab");
        w.cx.run_until_parked();
        assert!(w.text().starts_with("  fn f()"));

        // Go file with no indentation -> Tab inserts a literal tab.
        w.open(Doc::file("main.go"), Some(Place { line: 1, column: 1 }));
        w.cx.simulate_keystrokes("tab");
        w.cx.run_until_parked();
        assert!(w.text().starts_with("\tpackage main"));

        // Empty `.txt` renamed to `.rs` picks up Rust's 4-space default.
        w.open(Doc::file("empty.txt"), None);
        std::fs::rename(folder.0.join("empty.txt"), folder.0.join("empty.rs")).unwrap();
        w.code.update(w.cx, |code, cx| code.moved("empty.txt", "empty.rs", cx));
        w.cx.run_until_parked();
        w.view.update_in(w.cx, |view, window, cx| view.focus(window, cx));
        w.cx.simulate_keystrokes("tab");
        w.cx.run_until_parked();
        assert_eq!(w.text(), "    ");

        // Unindented `.js` reloaded with 4-space code adopts 4-space indentation.
        w.open(Doc::file("plain.js"), Some(Place { line: 1, column: 1 }));
        folder.write("plain.js", "function f() {\n    return 1;\n}\n");
        w.disk_changed(&folder);
        w.cx.simulate_keystrokes("tab");
        w.cx.run_until_parked();
        assert!(w.text().starts_with("    function f()"));
    }

    #[gpui::test]
    fn soft_wrap_toggles_per_kind_and_never_marks_file_dirty(cx: &mut TestAppContext) {
        let folder = TempFolder::new(
            "edit-wrap",
            &[("README.md", "# Title\nhello world\n"), ("a.rs", "let alpha = 1;\n"), ("b.rs", "let beta = 2;\n")],
        );
        let mut w = mount(&folder, cx);
        w.open(Doc::file("README.md"), None);
        w.open(Doc::file("b.rs"), None);
        w.open(Doc::file("a.rs"), Some(Place { line: 1, column: 5 }));

        assert!(w.soft_wrap("README.md"));
        assert!(!w.soft_wrap("a.rs"));
        assert!(!w.soft_wrap("b.rs"));

        // Simulate macOS Option+Z carrying `key_char: Some("Ω")`: toggles wrap, does not insert Ω, keeps cursor & clean.
        w.cx.update(|window, cx| {
            window.dispatch_keystroke(
                Keystroke { modifiers: Modifiers::alt(), key: "z".into(), key_char: Some("Ω".into()) },
                cx,
            );
        });
        w.cx.run_until_parked();
        assert!(w.soft_wrap("a.rs"));
        assert!(w.soft_wrap("b.rs"));
        assert!(w.soft_wrap("README.md"));
        assert_eq!(w.text(), "let alpha = 1;\n");
        assert_eq!(w.place(), Place { line: 1, column: 5 });
        assert!(!w.dirty());

        // Plain `alt-z` toggles code files back off and saves Prefs.
        w.cx.simulate_keystrokes("alt-z");
        w.cx.run_until_parked();
        assert!(!w.soft_wrap("a.rs"));
        assert!(!w.soft_wrap("b.rs"));
        assert!(w.soft_wrap("README.md"));
        assert!(!w.dirty());
        assert_eq!(
            w.cx.read(|cx| Prefs::get(WRAP_PREF, cx)),
            serde_json::json!({ "markdown": true, "code": false })
        );

        // Header button and palette event toggle markdown independently of code.
        w.open(Doc::file("README.md"), Some(Place { line: 2, column: 3 }));
        w.click("code-wrap");
        assert!(!w.soft_wrap("README.md"));
        assert!(!w.soft_wrap("a.rs"));
        assert_eq!(w.place(), Place { line: 2, column: 3 });
        assert!(!w.dirty());
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::ToggleWrap));
        w.cx.run_until_parked();
        assert!(w.soft_wrap("README.md"));
        assert!(!w.dirty());
    }

    #[gpui::test]
    fn highlights_same_word_and_selection_occurrences(cx: &mut TestAppContext) {
        let initial = "foo bar foo 변수 (변수)\n";
        let folder = TempFolder::new("edit-words", &[("a.rs", initial)]);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.rs"), Some(Place { line: 1, column: 2 }));

        // Debounced: empty before WORDS_DELAY, populated after.
        assert_eq!(w.word_ranges(), Vec::<Range<usize>>::new());
        w.wait(WORDS_DELAY * 2);
        assert_eq!(w.word_ranges(), vec![0..3, 8..11]);
        assert!(!w.dirty());

        // Moving within the same word keeps marks immediately with no clear or redraw loop.
        let editor = w.editor();
        editor.update(w.cx, |editor, cx| editor.set_selected_range(2..2, cx));
        w.cx.run_until_parked();
        assert_eq!(w.word_ranges(), vec![0..3, 8..11]);

        // Moving to a unique word clears marks at once and stays empty.
        editor.update(w.cx, |editor, cx| editor.set_selected_range(5..5, cx));
        w.cx.run_until_parked();
        assert_eq!(w.word_ranges(), Vec::<Range<usize>>::new());
        w.wait(WORDS_DELAY * 2);
        assert_eq!(w.word_ranges(), Vec::<Range<usize>>::new());

        // Moving to a Korean word highlights all whole-word byte ranges.
        let kr1 = initial.find("변수").unwrap();
        let kr2 = initial.rfind("변수").unwrap();
        editor.update(w.cx, |editor, cx| editor.set_selected_range(kr1 + 3..kr1 + 3, cx));
        w.cx.run_until_parked();
        w.wait(WORDS_DELAY * 2);
        assert_eq!(w.word_ranges(), vec![kr1..kr1 + 6, kr2..kr2 + 6]);

        // Non-empty single-line selection marks only other exact occurrences.
        editor.update(w.cx, |editor, cx| editor.set_selected_range(0..2, cx));
        w.cx.run_until_parked();
        assert_eq!(w.word_ranges(), Vec::<Range<usize>>::new(), "cleared immediately when target changed");
        w.wait(WORDS_DELAY * 2);
        assert_eq!(w.word_ranges(), vec![8..10]);

        // Multiple cursors clear marks and skip highlighting.
        editor.update(w.cx, |editor, cx| editor.add_selection(8..10, cx));
        w.cx.run_until_parked();
        assert_eq!(w.word_ranges(), Vec::<Range<usize>>::new());
        w.wait(WORDS_DELAY * 2);
        assert_eq!(w.word_ranges(), Vec::<Range<usize>>::new());

        // Editing updates marks accurately (break `foo` -> empty, undo -> restored, prefix edit -> shifted).
        editor.update(w.cx, |editor, cx| editor.set_selected_range(3..3, cx));
        w.cx.run_until_parked();
        w.wait(WORDS_DELAY * 2);
        assert_eq!(w.word_ranges(), vec![0..3, 8..11]);

        w.cx.simulate_input("x");
        w.cx.run_until_parked();
        assert_eq!(w.word_ranges(), Vec::<Range<usize>>::new());
        w.wait(WORDS_DELAY * 2);
        assert_eq!(w.word_ranges(), Vec::<Range<usize>>::new());

        w.cx.simulate_keystrokes("backspace");
        w.cx.run_until_parked();
        w.wait(WORDS_DELAY * 2);
        assert_eq!(w.word_ranges(), vec![0..3, 8..11]);

        editor.update(w.cx, |editor, cx| editor.set_selected_range(0..0, cx));
        w.cx.run_until_parked();
        w.cx.simulate_input("ab ");
        w.cx.run_until_parked();
        w.wait(WORDS_DELAY * 2);
        assert_eq!(w.word_ranges(), vec![3..6, 11..14]);
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn cmd_shift_f_opens_workspace_search_and_cmd_alt_f_opens_replace(cx: &mut TestAppContext) {
        use gpui_component::input::{Textarea, TextareaState};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let folder = TempFolder::new("edit-search-keys", &[("a.rs", "hello world\n")]);
        let search_hits = Arc::new(AtomicUsize::new(0));
        let hits = search_hits.clone();
        cx.update(|cx| {
            cx.on_action(move |_: &ShowSearch, _| {
                hits.fetch_add(1, Ordering::SeqCst);
            });
            cx.bind_keys([KeyBinding::new("cmd-shift-f", ShowSearch, None)]);
        });
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.rs"), None);

        // Inside the focused code editor: ⇧⌘F dispatches ShowSearch and does not open in-file Replace.
        w.cx.simulate_keystrokes("cmd-shift-f");
        w.cx.run_until_parked();
        let editor = w.editor();
        assert_eq!(search_hits.load(Ordering::SeqCst), 1);
        assert!(!editor.read_with(w.cx, |e, _| e.search_session().open));

        // ⌥⌘F opens in-file Replace in the code editor.
        w.cx.simulate_keystrokes("cmd-alt-f");
        w.cx.run_until_parked();
        assert_eq!(search_hits.load(Ordering::SeqCst), 1);
        assert!(editor.read_with(w.cx, |e, _| e.search_session().open && e.search_session().replace_mode));

        // Other text inputs outside CodeView keep their library binding unchanged.
        let mut plain = None;
        let (_, other_cx) = cx.add_window_view(|window, cx| {
            let state = cx.new(|cx| TextareaState::new(window, cx).searchable(true).replaceable(true));
            plain = Some(state.clone());
            Root::new(cx.new(|_| PlainInput(state)), window, cx)
        });
        struct PlainInput(Entity<TextareaState>);
        impl Render for PlainInput {
            fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
                Textarea::new(&self.0)
            }
        }
        let plain = plain.unwrap();
        plain.update_in(other_cx, |state, window, cx| state.focus(window, cx));
        other_cx.run_until_parked();
        other_cx.simulate_keystrokes("cmd-shift-f");
        other_cx.run_until_parked();
        assert_eq!(search_hits.load(Ordering::SeqCst), 1);
        assert!(plain.read_with(other_cx, |s, _| s.search_session().open && s.search_session().replace_mode));
    }

    #[gpui::test]
    fn jump_between_changes_wraps_scrolls_and_works_in_diff_tabs(cx: &mut TestAppContext) {
        let base: String = (1..=200).map(|n| format!("line {n}\n")).collect();
        let folder = TempFolder::new("edit-jump-changes", &[("a.rs", &base)]);
        folder.git(&["init", "-q", "-b", "main"]);
        folder.git(&["add", "a.rs"]);
        folder.git(&["commit", "-qm", "Init"]);

        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.rs"), Some(Place { line: 1, column: 1 }));
        assert_eq!(w.marks(), []);
        // Header prev/next buttons are hidden when there are no marks.
        assert!(w.cx.debug_bounds("code-next").is_none());
        assert!(w.cx.debug_bounds("code-previous").is_none());

        // Create 3 changes: modify line 10, add lines after line 100, delete line 180.
        let mut edited = Vec::new();
        for n in 1..=200 {
            if n == 10 {
                edited.push("LINE TEN\n".to_owned());
            } else if n == 100 {
                edited.push(format!("line {n}\n"));
                edited.push("added 1\n".to_owned());
                edited.push("added 2\n".to_owned());
            } else if n == 180 {
                continue;
            } else {
                edited.push(format!("line {n}\n"));
            }
        }
        folder.write("a.rs", &edited.concat());
        w.disk_changed(&folder);
        assert_eq!(w.marks().len(), 3);
        let mark_starts: Vec<usize> = w.marks().iter().map(|m| m.rows.start + 1).collect();
        assert_eq!(mark_starts, [10, 101, 182]);
        assert!(w.cx.debug_bounds("code-next").is_some());
        assert!(w.cx.debug_bounds("code-previous").is_some());

        // Forward with alt-f5 visits every change, scrolls it into view, and wraps around.
        for &expected_line in &[10, 101, 182, 10] {
            w.cx.simulate_keystrokes("alt-f5");
            w.cx.run_until_parked();
            assert_eq!(w.place().line, expected_line);
            let editor = w.editor();
            let rows = editor.read_with(w.cx, |e, _| e.visible_row_range().unwrap());
            assert!(rows.contains(&(expected_line - 1)), "line {expected_line} not in {rows:?}");
        }

        // Backward with shift-alt-f5 wraps to last change and steps back.
        for &expected_line in &[182, 101, 10] {
            w.cx.simulate_keystrokes("shift-alt-f5");
            w.cx.run_until_parked();
            assert_eq!(w.place().line, expected_line);
        }

        // Header buttons and palette events work identically.
        w.click("code-next");
        assert_eq!(w.place().line, 101);
        w.click("code-previous");
        assert_eq!(w.place().line, 10);
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::NextChange));
        w.cx.run_until_parked();
        assert_eq!(w.place().line, 101);
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::PrevChange));
        w.cx.run_until_parked();
        assert_eq!(w.place().line, 10);

        // In a diff tab, alt-f5 / shift-alt-f5 step through diff changes cleanly.
        w.open(Doc::diff("a.rs", false), None);
        w.cx.simulate_keystrokes("alt-f5");
        w.cx.simulate_keystrokes("shift-alt-f5");
        w.cx.run_until_parked();
    }

    #[gpui::test]
    fn revert_change_reverts_each_kind_in_one_undo_step_without_saving(cx: &mut TestAppContext) {
        let base = "one\ntwo\nthree\nfour\nfive\nsix\n";
        let folder = TempFolder::new("edit-revert-changes", &[("a.rs", base), ("untracked.rs", "hello\n")]);
        folder.git(&["init", "-q", "-b", "main"]);
        folder.git(&["add", "a.rs"]);
        folder.git(&["commit", "-qm", "Init"]);

        // Modified line 2, added line after 4, deleted line 6 ("six\n").
        let edited = "one\nTWO\nthree\nfour\nADDED\nfive\n";
        folder.write("a.rs", edited);
        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.rs"), Some(Place { line: 2, column: 2 }));
        assert_eq!(w.marks().len(), 3);

        // 1. Revert modified line via palette event; does not save to disk; one undo restores it.
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::RevertChange));
        w.cx.run_until_parked();
        assert_eq!(w.text(), "one\ntwo\nthree\nfour\nADDED\nfive\n");
        assert_eq!(folder.read("a.rs"), edited, "revert must not auto-save");
        assert!(w.dirty());
        assert_eq!(w.marks().len(), 2);
        w.undo();
        assert_eq!(w.text(), edited);
        w.wait(MARKS_DELAY * 2);
        assert_eq!(w.marks().len(), 3);

        // 2. Revert added line (row 4 = line 5).
        let editor = w.editor();
        let added_off = offset_of(&Rope::from(edited), Place { line: 5, column: 1 });
        editor.update(w.cx, |e, cx| e.set_selected_range(added_off..added_off, cx));
        w.cx.run_until_parked();
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::RevertChange));
        w.cx.run_until_parked();
        assert_eq!(w.text(), "one\nTWO\nthree\nfour\nfive\n");
        assert_eq!(w.marks().len(), 2);
        w.undo();
        assert_eq!(w.text(), edited);
        w.wait(MARKS_DELAY * 2);

        // 3. Revert deleted block at EOF (mark sits on line 6 = "five\n").
        let del_off = offset_of(&Rope::from(edited), Place { line: 6, column: 1 });
        editor.update(w.cx, |e, cx| e.set_selected_range(del_off..del_off, cx));
        w.cx.run_until_parked();
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::RevertChange));
        w.cx.run_until_parked();
        assert_eq!(w.text(), "one\nTWO\nthree\nfour\nADDED\nfive\nsix\n");
        w.undo();
        assert_eq!(w.text(), edited);
        w.wait(MARKS_DELAY * 2);

        // 4. Selection spanning all changes reverts all of them in a single undo step.
        editor.update(w.cx, |e, cx| e.set_selected_range(0..edited.len(), cx));
        w.cx.run_until_parked();
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::RevertChange));
        w.cx.run_until_parked();
        assert_eq!(w.text(), base);
        assert_eq!(w.marks(), []);
        w.undo();
        assert_eq!(w.text(), edited);

        // 5. Untracked file (not in Git): RevertChange is a no-op.
        w.open(Doc::file("untracked.rs"), Some(Place { line: 1, column: 1 }));
        w.cx.simulate_input("X");
        w.cx.run_until_parked();
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::RevertChange));
        w.cx.run_until_parked();
        assert_eq!(w.text(), "Xhello\n");
    }

    #[gpui::test]
    fn gutter_mark_click_opens_popover_navigates_and_reverts(cx: &mut TestAppContext) {
        let base = "alpha\nbeta\ngamma\ndelta\n";
        let folder = TempFolder::new("edit-gutter-popover", &[("a.rs", base)]);
        folder.git(&["init", "-q", "-b", "main"]);
        folder.git(&["add", "a.rs"]);
        folder.git(&["commit", "-qm", "Init"]);
        folder.write("a.rs", "ALPHA\nbeta\nGAMMA\ndelta\n");

        let mut w = mount(&folder, cx);
        w.open(Doc::file("a.rs"), Some(Place { line: 2, column: 1 }));
        assert_eq!(w.marks().len(), 2);

        // Locate the GutterColumn::Icons x-coordinate for row 0 via hit_test.
        let editor = w.editor();
        let gutter_point = |w: &mut Window, row: usize| {
            w.cx.read(|cx| {
                let state = editor.read(cx);
                let bounds = state.row_bounds(row).expect("row bounds");
                let y = bounds.center().y;
                let left = f32::from(state.input_bounds().left()) as i32;
                let right = left + 120;
                let x = (left..right)
                    .map(|x| px(x as f32))
                    .find(|&x| {
                        matches!(
                            state.hit_test(point(x, y)),
                            Some(InputHit {
                                area: InputHitArea::Gutter { column: Some(GutterColumn::Icons), .. },
                                row: Some(r),
                                spacer: false,
                                ..
                            }) if r == row
                        )
                    })
                    .expect("gutter icon column");
                point(x, y)
            })
        };

        // Click gutter mark on row 0 -> opens hunk popover without moving caret.
        let pt0 = gutter_point(&mut w, 0);
        w.cx.simulate_click(pt0, Modifiers::default());
        w.cx.run_until_parked();
        assert!(w.cx.debug_bounds("hunk-popover").is_some());
        assert_eq!(w.place().line, 2, "gutter click did not move caret");

        // Navigate to next hunk via popover button.
        w.click("hunk-next");
        assert!(w.cx.debug_bounds("hunk-popover").is_some());
        assert_eq!(w.place().line, 3);

        // Navigate back to first hunk via popover button.
        w.click("hunk-prev");
        assert_eq!(w.place().line, 1);

        // Revert hunk 0 from popover: restores "alpha\n", closes popover, one undo restores "ALPHA\n".
        w.click("hunk-revert");
        assert!(w.cx.debug_bounds("hunk-popover").is_none());
        assert_eq!(w.text(), "alpha\nbeta\nGAMMA\ndelta\n");
        assert_eq!(w.marks().len(), 1);
        w.view.update_in(w.cx, |view, window, cx| view.focus(window, cx));
        w.undo();
        assert_eq!(w.text(), "ALPHA\nbeta\nGAMMA\ndelta\n");
        w.wait(MARKS_DELAY * 2);

        // Open popover again and close with Escape.
        let pt2 = gutter_point(&mut w, 2);
        w.cx.simulate_click(pt2, Modifiers::default());
        w.cx.run_until_parked();
        assert!(w.cx.debug_bounds("hunk-popover").is_some());
        w.cx.simulate_keystrokes("escape");
        w.cx.run_until_parked();
        assert!(w.cx.debug_bounds("hunk-popover").is_none());
    }

    #[gpui::test]
    fn send_to_chat_shortcut_emits_formatted_snippet(cx: &mut TestAppContext) {
        let key = if cfg!(target_os = "macos") { "cmd-l" } else { "ctrl-l" };
        let folder = TempFolder::new("edit-send-chat", &[("src/a.rs", "fn a() {}\nfn b() {}\nfn c() {}\n")]);
        let mut w = mount(&folder, cx);
        let received = Rc::new(RefCell::new(Vec::<String>::new()));
        let sink = received.clone();
        w.cx.update(|_, cx| {
            cx.subscribe(&w.code, move |_, event: &CodeEvent, _| {
                if let CodeEvent::SendToChat(text) = event {
                    sink.borrow_mut().push(text.clone());
                }
            })
            .detach();
        });

        // Empty selection takes current line.
        w.open(Doc::file("src/a.rs"), Some(Place { line: 2, column: 3 }));
        w.cx.simulate_keystrokes(key);
        w.cx.run_until_parked();
        assert_eq!(
            received.borrow().as_slice(),
            ["`src/a.rs` 2번째 줄\n```rust\nfn b() {}\n```"]
        );

        // Selection sends selected range with line numbers; palette event works too.
        let editor = w.editor();
        editor.update(w.cx, |e, cx| e.set_selected_range(0..20, cx));
        w.cx.run_until_parked();
        w.code.update(w.cx, |_, cx| cx.emit(CodeEvent::SendSelectionToChat));
        w.cx.run_until_parked();
        assert_eq!(
            received.borrow().last().unwrap(),
            "`src/a.rs` 1-2번째 줄\n```rust\nfn a() {}\nfn b() {}\n```"
        );
    }
}
