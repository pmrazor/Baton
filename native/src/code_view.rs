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
    Icon, Selectable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffFile, DiffMode, DiffState},
    input::{Editor, EditorState, InputEvent, LineDecoration, LineDecorationProvider, Rope, RopeExt as _},
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, CodeEvent, Doc, DocKind, Place, is_within},
    code_diff,
    code_text::{self, Mark, MarkKind, blame_line, from_disk, language, marks_in, offset_of, to_disk},
    shell_menu::{Trigger, icon_button},
    theme::{Tokens, text, tokens},
};

const KEY_CONTEXT: &str = "CodeView";
const COMPARE_DELAY: Duration = Duration::from_millis(150);
const MARKS_DELAY: Duration = Duration::from_millis(300);
/// How long a reload may look for where the cursor's text went.
const FOLLOW_TIME: Duration = Duration::from_millis(100);

actions!(baton_code_view, [Save]);

/// Registers the editor's shortcuts. Must come after the app's own bindings.
pub fn bind_keys(cx: &mut App) {
    let save = if cfg!(target_os = "macos") { "cmd-s" } else { "ctrl-s" };
    cx.bind_keys([KeyBinding::new(save, Save, Some(KEY_CONTEXT))]);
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
    /// Where to go when the file is loaded.
    goto: Option<Place>,
    /// How many more draws have to scroll to the cursor: the first finds the row, the second the column.
    reveal: u8,
    /// The cursor's line, from 0.
    line: usize,
    /// The text in Git's index, which the marks compare with.
    base: Option<Arc<str>>,
    marks: Marks,
    /// The answer of `git blame`, or why there is none.
    blame: Option<Result<Vec<BlameHunk>, String>>,
    /// `base` and `blame` have to be read again when the file is shown.
    git_stale: bool,
    // Replacing a task stops the one before it.
    read_task: Task<()>,
    compare_task: Task<()>,
    marks_task: Task<()>,
    base_task: Task<()>,
    blame_task: Task<()>,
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
            goto: None,
            reveal: 0,
            line: 0,
            base: None,
            marks: Marks::default(),
            blame: None,
            git_stale: true,
            read_task: Task::ready(()),
            compare_task: Task::ready(()),
            marks_task: Task::ready(()),
            base_task: Task::ready(()),
            blame_task: Task::ready(()),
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

pub struct CodeView {
    code: Entity<Code>,
    /// Has the keyboard while there is no text that could.
    focus: FocusHandle,
    buffers: Vec<Buffer>,
    diffs: Vec<DiffTab>,
    next_id: u64,
    split: bool,
    blame: bool,
    /// The question about unsaved changes is open.
    asking: bool,
    /// Looks at the modification times, per folder.
    checks: HashMap<String, Task<()>>,
    #[cfg(test)]
    pub renders: usize,
    _subscriptions: Vec<Subscription>,
}

impl CodeView {
    pub fn new(code: Entity<Code>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe_in(&code, window, |this, _, window, cx| this.sync(window, cx)),
            cx.subscribe_in(&code, window, |this, _, event, window, cx| this.on_code(event, window, cx)),
        ];
        let mut this = Self {
            code,
            focus: cx.focus_handle(),
            buffers: Vec::new(),
            diffs: Vec::new(),
            next_id: 0,
            split: false,
            blame: false,
            asking: false,
            checks: HashMap::new(),
            #[cfg(test)]
            renders: 0,
            _subscriptions: subscriptions,
        };
        this.sync(window, cx);
        this
    }

    /// Gives the keyboard to the text.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.front_buffer(cx).and_then(|at| self.buffers[at].editor.clone()) {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        } else if let Some(DiffBody::Ready { state, .. }) = self.front_diff(cx).map(|at| &self.diffs[at].body) {
            state.focus_handle(cx).focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    #[cfg(test)]
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        let editor = self.front_buffer(cx).and_then(|at| self.buffers[at].editor.as_ref());
        self.focus.is_focused(window) || editor.is_some_and(|editor| editor.focus_handle(cx).is_focused(window))
    }

    fn front(&self, cx: &App) -> Option<(String, Doc)> {
        let code = self.code.read(cx);
        Some((code.folder()?.to_owned(), code.front()?.clone()))
    }

    fn front_buffer(&self, cx: &App) -> Option<usize> {
        let (folder, doc) = self.front(cx)?;
        self.buffers.iter().position(|buffer| buffer.is(&folder, &doc))
    }

    fn front_diff(&self, cx: &App) -> Option<usize> {
        let (folder, doc) = self.front(cx)?;
        self.diffs.iter().position(|diff| diff.folder == folder && diff.doc == doc)
    }

    fn buffer(&mut self, id: u64) -> Option<&mut Buffer> {
        self.buffers.iter_mut().find(|buffer| buffer.id == id)
    }

    /// Follows the open tabs.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open: Vec<_> = self.code.read(cx).all().map(|(folder, open)| (folder.to_owned(), open.doc.clone())).collect();
        self.buffers.retain(|buffer| open.iter().any(|(folder, doc)| buffer.is(folder, doc)));
        self.diffs.retain(|diff| open.iter().any(|(folder, doc)| diff.folder == *folder && diff.doc == *doc));
        for (folder, doc) in open {
            if doc.is_file() && !self.buffers.iter().any(|buffer| buffer.is(&folder, &doc)) {
                self.next_id += 1;
                self.buffers.push(Buffer::new(self.next_id, folder, doc.path));
                self.read(self.next_id, false, window, cx);
            }
        }
        self.refresh_front(window, cx);
        cx.notify();
    }

    /// Reads what the shown document needs and doesn't have yet.
    fn refresh_front(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            let buffer = &mut self.buffers[at];
            if buffer.editor.is_none() {
                return;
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
        } else if let Some((folder, doc)) = self.front(cx) {
            let at = self.front_diff(cx).unwrap_or_else(|| {
                self.diffs.push(DiffTab { folder, doc, body: DiffBody::Loading, stale: true, task: Task::ready(()) });
                self.diffs.len() - 1
            });
            if std::mem::take(&mut self.diffs[at].stale) {
                self.read_diff(at, window, cx);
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
                    self.focus(window, cx);
                }
            }
            CodeEvent::AskClose { folder, doc } => self.ask_close(folder, doc, window, cx),
            CodeEvent::DiskChanged { folder } => self.check(folder, window, cx),
            CodeEvent::Moved { folder, from, to } => self.follow(folder, from, to, window, cx),
            CodeEvent::Save => self.save_shown(&Save, window, cx),
            CodeEvent::ToggleBlame => self.toggle_blame(window, cx),
            CodeEvent::RevealInTree { .. } | CodeEvent::Problem(_) => {}
        }
    }

    fn follow(&mut self, folder: &str, from: &str, to: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut unread = Vec::new();
        for buffer in self.buffers.iter_mut().filter(|b| b.folder == folder && is_within(&b.path, from)) {
            let path = format!("{to}{}", &buffer.path[from.len()..]);
            let old = std::mem::replace(&mut buffer.path, path);
            buffer.git_stale = true;
            match &buffer.editor {
                Some(editor) if language(&old) != language(&buffer.path) => {
                    editor.update(cx, |editor, cx| editor.set_highlighter(language(&buffer.path), cx));
                }
                Some(_) => {}
                None => unread.push(buffer.id),
            }
        }
        unread.into_iter().for_each(|id| self.read(id, false, window, cx));
        cx.notify();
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
                return cx.notify();
            }
        };
        let (text, crlf) = from_disk(content.text);
        let retry = retry && text == buffer.saved && crlf == buffer.crlf;
        if let Some(editor) = buffer.editor.clone() {
            let known = text == buffer.saved && crlf == buffer.crlf;
            if unsaved && !replace && !known && !same(editor.read(cx).text(), &text) {
                buffer.bar = Some(Bar::Conflict);
                return cx.notify();
            }
            if (!unsaved || replace) && !same(editor.read(cx).text(), &text) {
                let scroll = buffer.scroll;
                buffer.scroll = Some(editor.update(cx, |editor, cx| reload(editor, &text, scroll, window, cx)));
                // The change event marks the buffer as edited. This runs right after it.
                cx.defer_in(window, move |this, _, cx| {
                    this.compare(id, cx);
                });
            }
        } else {
            let language = language(&buffer.path);
            let editor = cx.new(|cx| {
                EditorState::new(window, cx).language(language).soft_wrap(false).default_value(text.clone())
            });
            let marks = Rc::new(buffer.marks.clone());
            editor.update(cx, |editor, cx| editor.create_line_decorations_collection(marks, cx));
            buffer._subscriptions = vec![
                cx.subscribe_in(&editor, window, move |this, _, event: &InputEvent, _, cx| {
                    if let InputEvent::Change = event {
                        this.on_edit(id, cx);
                    }
                }),
                cx.observe(&editor, move |this, editor, cx| {
                    let line = editor.read(cx).cursor_position().line as usize;
                    let blame = this.blame;
                    if let Some(buffer) = this.buffer(id).filter(|buffer| buffer.line != line) {
                        buffer.line = line;
                        if blame {
                            cx.notify();
                        }
                    }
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
        self.compare(id, cx);
        self.go(id, cx);
        self.refresh_front(window, cx);
        if retry {
            self.save(id, false, window, cx);
        }
        // The keyboard waited for the text.
        if self.focus.is_focused(window) {
            self.focus(window, cx);
        }
        cx.notify();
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
        cx.notify();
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
        cx.notify();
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
        failed.into_iter().for_each(|id| self.read(id, false, window, cx));
        self.refresh_front(window, cx);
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
            Some(_) => return self.read(id, false, window, cx),
        };
        if buffer.bar != bar {
            buffer.bar = bar;
            cx.notify();
        }
    }

    // ---- editing and saving ----

    fn on_edit(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffer(id) else { return };
        buffer.edits += 1;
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
        self.set_dirty(id, true, cx);
        self.compute_marks(id, MARKS_DELAY, cx);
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
        cx.notify();
    }

    fn save_shown(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            self.save(self.buffers[at].id, false, window, cx);
        }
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
                        if let Some(buffer) = this.buffer(id) {
                            buffer.saved = text;
                            buffer.crlf = crlf;
                            buffer.was_crlf &= !crlf;
                            buffer.mtime = mtime;
                            buffer.bar = None;
                            buffer.saving = false;
                        }
                        this.compare(id, cx);
                        this.finish_save(id, window, cx);
                    }
                    Err(err) => this.save_failed(id, err, cx),
                }
                // Also after a failure: the file may be gone, or unchanged except for its time.
                this.code.update(cx, |code, cx| code.disk_changed(&folder, cx));
                cx.notify();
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
        }
    }

    fn save_failed(&mut self, id: u64, err: FsError, cx: &mut Context<Self>) {
        let conflict = err.kind == "conflict";
        if let Some(buffer) = self.buffer(id) {
            buffer.saving = false;
            buffer.save_again = false;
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
                base.map_or(Vec::new(), |base| code_text::marks(&base, &text.to_string(), deadline))
            });
            let marks = compared.await;
            let _ = this.update(cx, |this, cx| {
                let Some(buffer) = this.buffer(id) else { return };
                buffer.marks.0.replace(marks);
                if let Some(editor) = &buffer.editor {
                    editor.update(cx, |_, cx| cx.notify());
                }
            });
        });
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
                    cx.notify();
                }
            });
        });
    }

    fn toggle_blame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blame = !self.blame;
        self.refresh_front(window, cx);
        cx.notify();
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
                cx.observe(&state, |_, _, cx| cx.notify()).detach();
                *body = DiffBody::Ready { patch, state };
            }
            (Err(message), _) => *body = DiffBody::Message(message),
        }
        if self.focus.is_focused(window) {
            self.focus(window, cx);
        }
        cx.notify();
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
        cx.notify();
    }

    fn step_change(&mut self, next: bool, cx: &mut Context<Self>) {
        if let Some(DiffBody::Ready { state, .. }) = self.front_diff(cx).map(|at| &self.diffs[at].body) {
            state.update(cx, |state, cx| if next { state.next_change(cx) } else { state.previous_change(cx) });
        }
    }

    // ---- drawing ----

    fn header(&self, doc: &Doc, blame: Option<String>, t: Tokens, cx: &mut Context<Self>) -> Div {
        let (dir, name) = doc.path.rsplit_once('/').map_or(("", &*doc.path), |(dir, name)| (dir, name));
        let note = match &doc.kind {
            DocKind::File => None,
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

        let button = |id, icon: IconName, label: &'static str, cx: &App| -> Trigger {
            icon_button(id, icon, 14., 24., cx).rounded(px(6.)).named(label)
        };
        let open = |doc: Doc| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                this.code.update(cx, |code, cx| code.open(doc.clone(), None, cx));
            })
        };
        let buttons = if doc.is_file() {
            vec![
                button("code-compare", IconName::FileDiff, "변경 비교", cx).on_click(open(Doc::diff(&*doc.path, false))),
                button("code-blame", IconName::User, "작성자 보기", cx)
                    .selected(self.blame)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_blame(window, cx))),
            ]
        } else {
            let (icon, label) =
                if self.split { (IconName::Rows2, "한 줄로 보기") } else { (IconName::Columns2, "나란히 보기") };
            vec![
                button("code-previous", IconName::ArrowUp, "이전 변경", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.step_change(false, cx))),
                button("code-next", IconName::ArrowDown, "다음 변경", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.step_change(true, cx))),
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
        // Drawing it takes the editor to where the last reload scrolled.
        if let Some(at) = self.front_buffer(cx) {
            self.buffers[at].scroll = None;
        }
        let t = tokens(cx);
        let root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.bg)
            .text_color(t.text)
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::save_shown));
        let Some((_, doc)) = self.front(cx) else { return root };
        let message = |text: String| {
            let text = div().max_w_full().px(px(24.)).text_size(crate::theme::text(13.)).text_color(t.muted).child(text);
            div().size_full().flex().items_center().justify_center().track_focus(&self.focus).child(text).into_any_element()
        };
        let (mut blame, mut bar) = (None, None);
        let body = if let Some(buffer) = self.front_buffer(cx).map(|at| &self.buffers[at]) {
            blame = self.blame_text(buffer);
            bar = buffer.bar.map(|bar| (buffer.id, bar));
            match &buffer.editor {
                Some(editor) => {
                    if buffer.reveal > 0 {
                        // Runs when this draw is done.
                        let id = buffer.id;
                        cx.defer_in(window, move |this, _, cx| this.reveal(id, cx));
                    }
                    Editor::new(editor).h(relative(1.)).bordered(false).appearance(false).into_any_element()
                }
                None => message(buffer.error.clone().unwrap_or_default()),
            }
        } else {
            match self.front_diff(cx).map(|at| &self.diffs[at].body) {
                Some(DiffBody::Ready { state, .. }) => Diff::new(state).header_visible(false).into_any_element(),
                Some(DiffBody::Message(text)) => message(text.clone()),
                Some(DiffBody::Loading) | None => message(String::new()),
            }
        };
        let header = self.header(&doc, blame, t, cx);
        let bar = bar.map(|(id, bar)| self.bar(id, bar, t, cx));
        root.child(header).children(bar).child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::tests::{TempFolder, code_on};
    use crate::code_text::place_of;
    use gpui_component::Root;
    use std::prelude::v1::test;

    struct Window<'a> {
        view: Entity<CodeView>,
        code: Entity<Code>,
        cx: &'a mut VisualTestContext,
    }

    fn mount<'a>(folder: &TempFolder, cx: &'a mut TestAppContext) -> Window<'a> {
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
        fn open(&mut self, doc: Doc, place: Option<Place>) {
            self.code.update(self.cx, |code, cx| code.open(doc, place, cx));
            self.view.update_in(self.cx, |view, window, cx| view.focus(window, cx));
            self.cx.run_until_parked();
        }

        fn editor(&mut self) -> Entity<EditorState> {
            self.view.read_with(self.cx, |view, cx| view.buffers[view.front_buffer(cx).unwrap()].editor.clone().unwrap())
        }

        fn text(&mut self) -> String {
            let editor = self.editor();
            editor.read_with(self.cx, |editor, _| editor.text().to_string())
        }

        fn place(&mut self) -> Place {
            let editor = self.editor();
            editor.read_with(self.cx, |editor, _| place_of(editor.text(), editor.cursor()))
        }

        fn undo(&mut self) {
            self.cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-z" } else { "ctrl-z" });
            self.wait(COMPARE_DELAY * 2);
        }

        fn redo(&mut self) {
            self.cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-shift-z" } else { "ctrl-y" });
            self.wait(COMPARE_DELAY * 2);
        }

        fn bar(&mut self) -> Option<Bar> {
            self.view.read_with(self.cx, |view, cx| view.buffers[view.front_buffer(cx).unwrap()].bar)
        }

        fn dirty(&mut self) -> bool {
            self.code.read_with(self.cx, |code, _| code.docs().iter().any(|open| open.dirty))
        }

        fn save(&mut self) {
            self.cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-s" } else { "ctrl-s" });
            self.cx.run_until_parked();
        }

        fn disk_changed(&mut self, folder: &TempFolder) {
            self.code.update(self.cx, |code, cx| code.disk_changed(folder.path(), cx));
            self.cx.run_until_parked();
        }

        fn wait(&mut self, time: Duration) {
            self.cx.executor().advance_clock(time);
            self.cx.run_until_parked();
        }

        fn click(&mut self, name: &'static str) {
            let bounds = self.cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not drawn"));
            self.cx.simulate_click(bounds.center(), Modifiers::default());
            self.cx.run_until_parked();
        }

        fn marks(&mut self) -> Vec<Mark> {
            self.view.read_with(self.cx, |view, cx| view.buffers[view.front_buffer(cx).unwrap()].marks.0.borrow().clone())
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
}
