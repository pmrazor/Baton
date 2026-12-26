//! The language servers in the editors: what [`CodeView`] tells them, and what it shows of theirs.
//! A child of `code_view.rs`, so that file only has to call in here.
//!
//! The library asks its providers while the editor is being updated, when it can't be read. What
//! they need is therefore kept beside it, in [`EditorLsp`].

use std::{
    cell::Cell,
    collections::{BTreeMap, VecDeque},
};

use baton_bridge::lsp::{
    Location, PrepareRename,
    types::{
        CompletionContext, CompletionItem, CompletionResponse, CompletionTriggerKind, DiagnosticSeverity, DiagnosticTag,
        Hover, LocationLink, Position, Range as LspRange, Uri,
    },
};
use gpui_component::{
    button::ButtonVariant,
    input::{
        CompletionProvider, DefinitionProvider, Enter, GoToDefinition, HoverProvider, IndentInline, Input, InputEdit,
        InputEditsEvent, InputState, MoveDown, MoveUp, OverviewRulerDecoration, OverviewRulerDecorationCollection,
        OverviewRulerLane, ShowCompletions, TextDecoration, TextDecorationCollection,
    },
    menu::{DropdownMenu as _, PopupMenuItem},
    spinner::Spinner,
};

use super::*;
use crate::{
    code_lsp::{self, Choice, Edits, FoundPlace, LanguageCommand, PlaceList, Problem},
    lsp::{Answer, DocState, Lsp, LspUpdate, NO_SERVER, Sent, severity},
    shell_menu::tip,
};

/// How long the popover waits for the server when there is a problem to show anyway.
const HOVER_WAIT: Duration = Duration::from_millis(600);
/// The first rows of the menu are looked up once it has been open for this long.
const RESOLVE_DELAY: Duration = Duration::from_millis(100);
const RESOLVED_ROWS: usize = 6;
/// Edits further apart than this are not joined to one undo step.
const MAX_SPAN: usize = 512 * 1024;
/// More files than this are not read for the lines around references.
const MAX_FILES: usize = 300;
const MAX_PLACES: usize = 2000;

actions!(baton_code_lsp, [NextProblem, PrevProblem, FindReferences, RenameSymbol, FormatDocument]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f8", NextProblem, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-f8", PrevProblem, Some(KEY_CONTEXT)),
        KeyBinding::new("f12", GoToDefinition, Some(EDITOR_CONTEXT)),
        KeyBinding::new("shift-f12", FindReferences, Some(EDITOR_CONTEXT)),
        KeyBinding::new("f2", RenameSymbol, Some(EDITOR_CONTEXT)),
        KeyBinding::new("shift-alt-f", FormatDocument, Some(EDITOR_CONTEXT)),
        KeyBinding::new("ctrl-space", ShowCompletions, Some(EDITOR_CONTEXT)),
    ]);
    #[cfg(target_os = "macos")]
    // macOS itself may take ⌃Space to switch the input source.
    cx.bind_keys([KeyBinding::new("alt-escape", ShowCompletions, Some(EDITOR_CONTEXT))]);
}

/// The word completions were asked for. They stay good while only this word is edited.
struct Word {
    start: usize,
    end: usize,
    /// How many characters it had then.
    asked: usize,
    /// The edit that asked is still to be reported.
    fresh: bool,
    /// The items, and whether the server has more for a longer word.
    items: Option<(Arc<Vec<CompletionItem>>, bool)>,
    done: Sent,
    _task: Task<()>,
}

/// The menu that is open, or about to be.
struct OpenMenu {
    id: u64,
    choices: Vec<Choice>,
    selected: usize,
}

/// What the providers of one editor know.
pub(super) struct EditorLsp {
    view: WeakEntity<CodeView>,
    id: u64,
    folder: String,
    path: RefCell<String>,
    /// The text is being changed by us, not typed.
    quiet: Cell<bool>,
    /// The servers were told about the edit that is still to be reported.
    told: Cell<bool>,
    /// The text after the last edit.
    text: RefCell<Rope>,
    problems: RefCell<Vec<Problem>>,
    /// Edits of ours that come as one replacement, with where that is.
    moves: RefCell<VecDeque<(Range<usize>, Edits)>>,
    word: RefCell<Option<Word>>,
    menu: RefCell<Option<OpenMenu>>,
    menus: Cell<u64>,
    /// Where the link under the pointer leads.
    targets: RefCell<Vec<Location>>,
}

/// The part of a [`Buffer`] this file owns.
pub(super) struct Attached {
    shared: Rc<EditorLsp>,
    marks: TextDecorationCollection,
    ruler: OverviewRulerDecorationCollection,
    color: Option<Rgba>,
    /// Errors and warnings, as the header shows them.
    counts: (usize, usize),
    state: Option<DocState>,
    /// The problem to tell about once the text has scrolled.
    message: Option<Problem>,
    /// The question whose answer is awaited; another one replaces it.
    asking: Task<()>,
    resolving: Task<()>,
    extra: Task<()>,
    _edits: Subscription,
}

impl Attached {
    pub(super) fn shared(&self) -> &Rc<EditorLsp> {
        &self.shared
    }
}

/// The problems of a document with the way to its servers, for the header.
#[derive(Default)]
pub(super) struct HeaderInfo {
    counts: (usize, usize),
    state: Option<DocState>,
}

impl EditorLsp {
    fn path(&self) -> String {
        self.path.borrow().clone()
    }

    fn ask<T: 'static>(
        &self,
        cx: &mut App,
        question: impl FnOnce(&dyn crate::lsp::LspApi, &str, &str) -> crate::store_api::Reply<Answer<T>> + 'static,
    ) -> Task<Answer<T>> {
        let Some(lsp) = Lsp::global(cx) else { return Task::ready(Ok(None)) };
        lsp.update(cx, |lsp, cx| lsp.ask(&self.folder, &self.path(), cx, question))
    }

    fn capabilities(&self, cx: &App) -> baton_bridge::lsp::Capabilities {
        Lsp::global(cx).map(|lsp| lsp.read(cx).capabilities(&self.folder, &self.path())).unwrap_or_default()
    }

    /// Starts a question for the word at the cursor, dropping the one before.
    fn ask_word(self: &Rc<Self>, text: &Rope, start: usize, cursor: usize, typed: Option<char>, fresh: bool, cx: &mut App) {
        let Some(lsp) = Lsp::global(cx) else { return };
        let at = text.offset_to_position(cursor);
        let answer = lsp.update(cx, |lsp, cx| {
            // The edit that asks is reported to the view only after this.
            lsp.change(&self.folder, &self.path(), text.clone(), cx);
            lsp.ask(&self.folder, &self.path(), cx, move |api, folder, path| api.completion(folder, path, at, typed))
        });
        self.told.set(fresh);
        let done = Sent::default();
        let (this, ended) = (Rc::downgrade(self), done.clone());
        let task = cx.spawn(async move |_| {
            // Without an answer there is no menu, which is nothing to bother anybody with.
            let list = answer.await.ok().flatten();
            if let Some(this) = this.upgrade()
                && let Some(word) = &mut *this.word.borrow_mut()
            {
                word.items = Some(list.map(|list| (Arc::new(list.items), list.is_incomplete)).unwrap_or_default());
            }
            ended.done();
        });
        let asked = text.slice(start..cursor).chars().count();
        *self.word.borrow_mut() = Some(Word { start, end: cursor, asked, fresh, items: None, done, _task: task });
    }

    /// Follows an edit; whatever isn't about the word any more is dropped.
    fn edited(&self, edit: &InputEdit) {
        let mut word = self.word.borrow_mut();
        let Some(at) = &mut *word else { return };
        if std::mem::take(&mut at.fresh) {
            return;
        }
        if edit.start_byte >= at.start && edit.old_end_byte <= at.end {
            at.end = at.end - edit.old_end_byte + edit.new_end_byte;
        } else {
            *word = None;
        }
    }
}

/// Implements the library's providers.
struct Provider(Rc<EditorLsp>);

impl CompletionProvider for Provider {
    fn completions(
        &self,
        text: &Rope,
        cursor: usize,
        context: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let nothing = || Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        let shared = self.0.clone();
        let Some(lsp) = Lsp::global(cx) else { return nothing() };
        let by_hand = context.trigger_kind == CompletionTriggerKind::INVOKED;
        if !shared.capabilities(cx).completion {
            if by_hand {
                let message = lsp.read(cx).missing(&shared.folder, &shared.path());
                let view = shared.view.clone();
                cx.defer(move |cx| {
                    let _ = view.update(cx, |view, cx| view.note(message, cx));
                });
            }
            return nothing();
        }
        let start = code_lsp::word_start(text, cursor);
        let typed = text.chars_at(cursor).reversed().next().filter(|c| !by_hand && !code_lsp::is_word_char(*c));
        let number = text.chars_at(start).next().filter(|_| start < cursor).is_some_and(|c| c.is_ascii_digit());
        if number || (start == cursor && typed.is_none() && !by_hand) {
            return nothing();
        }
        let length = text.slice(start..cursor).chars().count();
        let known = match &mut *shared.word.borrow_mut() {
            Some(word) if !by_hand && word.start == start && typed.is_none() => {
                // A list that has more for a longer word is asked for again.
                let good = word.items.as_ref().is_none_or(|(_, incomplete)| !incomplete || word.asked == length);
                if good {
                    (word.end, word.fresh) = (cursor, true);
                }
                good
            }
            _ => false,
        };
        if !known {
            shared.ask_word(text, start, cursor, typed, !by_hand, cx);
        }
        let text = text.clone();
        cx.spawn(async move |cx| {
            for again in [true, false] {
                let done = shared.word.borrow().as_ref().filter(|word| word.start == start).map(|word| word.done.clone());
                let Some(done) = done else { return Ok(CompletionResponse::Array(Vec::new())) };
                done.await;
                let stale = shared.word.borrow().as_ref().is_some_and(|word| {
                    word.asked != length && word.items.as_ref().is_some_and(|(_, incomplete)| *incomplete)
                });
                if !(stale && again) {
                    break;
                }
                cx.update(|cx| shared.ask_word(&text, start, cursor, None, false, cx));
            }
            let found = shared.word.borrow().as_ref().filter(|word| word.start == start).and_then(|word| {
                word.items.as_ref().map(|(items, _)| (items.clone(), word.asked))
            });
            let Some((items, asked)) = found else { return Ok(CompletionResponse::Array(Vec::new())) };
            let sorting = async move { code_lsp::menu(&items, &text, start, asked, cursor) };
            let menu = cx.background_spawn(sorting).await;
            let id = shared.menus.get() + 1;
            shared.menus.set(id);
            *shared.menu.borrow_mut() = Some(OpenMenu { id, choices: menu.choices, selected: 0 });
            let _ = cx.update(|cx| shared.view.update(cx, |view, cx| view.resolve_first(shared.id, id, cx)));
            Ok(CompletionResponse::Array(menu.shown))
        })
    }

    fn is_completion_trigger(&self, _: usize, typed: &str, cx: &mut App) -> bool {
        let shared = &self.0;
        if shared.quiet.get() || typed.is_empty() {
            return false;
        }
        let path = shared.path();
        if matches!(language(&path), "markdown" | "text") {
            return false;
        }
        let Some(lsp) = Lsp::global(cx) else { return false };
        let triggers = lsp.read(cx).trigger_characters(&shared.folder, &path).completion;
        code_lsp::asks(typed, &triggers)
    }
}

impl HoverProvider for Provider {
    fn hover(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<Result<Option<Hover>>> {
        let shared = &self.0;
        let here: Vec<Problem> = shared
            .problems
            .borrow()
            .iter()
            .filter(|problem| code_lsp::visible_range(text, &problem.range).contains(&offset))
            .cloned()
            .collect();
        let at = text.offset_to_position(offset);
        let answer = shared
            .capabilities(cx)
            .hover
            .then(|| shared.ask(cx, move |api, folder, path| api.hover(folder, path, at)));
        if answer.is_none() && here.is_empty() {
            return Task::ready(Ok(None));
        }
        let text = text.clone();
        cx.spawn(async move |cx| {
            let told = match answer {
                Some(answer) if here.is_empty() => answer.await.ok().flatten(),
                Some(answer) => {
                    let wait = answer.with_timeout(HOVER_WAIT, cx.background_executor());
                    wait.await.ok().and_then(|answer| answer.ok().flatten())
                }
                None => None,
            };
            let Some(value) = code_lsp::hover_text(&here, told.as_ref()) else { return Ok(None) };
            let range = told.and_then(|told| told.range).or_else(|| {
                let range = code_lsp::visible_range(&text, &here.first()?.range);
                Some(LspRange { start: text.offset_to_position(range.start), end: text.offset_to_position(range.end) })
            });
            Ok(Some(Hover { contents: code_lsp::markdown(value), range }))
        })
    }
}

impl DefinitionProvider for Provider {
    /// For the link under the pointer. Where it leads is kept here, because the library follows only
    /// the first target and knows no files.
    fn definitions(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<Result<Vec<LocationLink>>> {
        let shared = self.0.clone();
        let at = text.offset_to_position(offset);
        let answer = shared.ask(cx, move |api, folder, path| api.definition(folder, path, at));
        cx.spawn(async move |_| {
            let targets = answer.await.ok().flatten().unwrap_or_default();
            let link = |target: &Location| {
                Some(LocationLink {
                    origin_selection_range: None,
                    target_uri: "file:///".parse::<Uri>().ok()?,
                    target_range: target.range,
                    target_selection_range: target.range,
                })
            };
            let links = targets.first().and_then(link).into_iter().collect();
            *shared.targets.borrow_mut() = targets;
            Ok(links)
        })
    }
}

/// What an input method put together is reported as if the whole text had been replaced.
fn narrowed(edit: &InputEdit, old: &Rope, new: &Rope) -> (usize, usize, usize) {
    let whole = (edit.start_byte, edit.old_end_byte, edit.new_end_byte);
    if whole != (0, old.len(), new.len()) || old.len() == 0 {
        return whole;
    }
    let same = |a: &mut dyn Iterator<Item = char>, b: &mut dyn Iterator<Item = char>, most: usize| {
        let mut bytes = 0;
        for (a, b) in a.zip(b) {
            if a != b || bytes + a.len_utf8() > most {
                break;
            }
            bytes += a.len_utf8();
        }
        bytes
    };
    let shorter = old.len().min(new.len());
    let start = same(&mut old.chars(), &mut new.chars(), shorter);
    let end = same(&mut old.chars_at(old.len()).reversed(), &mut new.chars_at(new.len()).reversed(), shorter - start);
    (start, old.len() - end, new.len() - end)
}

impl CodeView {
    // ---- files ----

    /// Listens to the servers. Called once.
    pub(super) fn follow_servers(window: &mut Window, cx: &mut Context<Self>) -> Option<Subscription> {
        let lsp = Lsp::global(cx)?;
        Some(cx.subscribe_in(&lsp, window, |this, _, update: &LspUpdate, _, cx| match update {
            LspUpdate::Problems { folder, path } => {
                let id = this.buffers.iter().find(|b| b.folder == *folder && b.path == *path).map(|b| b.id);
                if let Some(id) = id {
                    this.read_problems(id, cx);
                }
            }
            LspUpdate::Servers => this.read_states(cx),
        }))
    }

    /// The file was loaded into its editor.
    pub(super) fn attach_servers(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lsp) = Lsp::global(cx) else { return };
        let view = cx.weak_entity();
        let Some(buffer) = self.buffer(id) else { return };
        let Some(editor) = buffer.editor.clone() else { return };
        let text = editor.read(cx).text().clone();
        let shared = Rc::new(EditorLsp {
            view: view.clone(),
            id,
            folder: buffer.folder.clone(),
            path: RefCell::new(buffer.path.clone()),
            quiet: Cell::default(),
            told: Cell::default(),
            text: RefCell::new(text.clone()),
            problems: RefCell::default(),
            moves: RefCell::default(),
            word: RefCell::default(),
            menu: RefCell::default(),
            menus: Cell::default(),
            targets: RefCell::default(),
        });
        let (marks, ruler) = editor.update(cx, |editor, cx| {
            let provider = Rc::new(Provider(shared.clone()));
            let options = editor.lsp_mut();
            options.completion_provider = Some(provider.clone());
            options.hover_provider = Some(provider);
            options.completion_menu.max_width = px(480.);
            options.set_completion_highlighter(Rc::new(code_lsp::highlight));
            let following = shared.clone();
            options.show_document = Some(Rc::new(move |_, window, cx| {
                let (view, id, targets) = (following.view.clone(), following.id, following.targets.borrow().clone());
                window.defer(cx, move |window, cx| {
                    let _ = view.update(cx, |view, cx| view.go_to(id, "정의", targets, window, cx));
                });
                true
            }));
            (
                editor.create_decorations_collection(Vec::new(), cx),
                editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
            )
        });
        let edits = cx.subscribe_in(&editor, window, move |this, _, event: &InputEditsEvent, window, cx| {
            this.on_edits(id, event, window, cx);
        });
        let attached = Attached {
            shared,
            marks,
            ruler,
            color: None,
            counts: (0, 0),
            state: None,
            message: None,
            asking: Task::ready(()),
            resolving: Task::ready(()),
            extra: Task::ready(()),
            _edits: edits,
        };
        let Some(buffer) = self.buffer(id) else { return };
        buffer.lsp = Some(attached);
        let (folder, path) = (buffer.folder.clone(), buffer.path.clone());
        lsp.update(cx, |lsp, cx| lsp.open(&folder, &path, text, cx));
        self.read_problems(id, cx);
        self.read_states(cx);
    }

    /// Tells the servers about buffers that are about to go.
    pub(super) fn detach_servers(&self, open: &[(String, Doc)], cx: &mut Context<Self>) {
        let Some(lsp) = Lsp::global(cx) else { return };
        for buffer in self.buffers.iter().filter(|b| b.lsp.is_some() && !open.iter().any(|(folder, doc)| b.is(folder, doc))) {
            lsp.update(cx, |lsp, _| lsp.close(&buffer.folder, &buffer.path));
        }
    }

    /// The path of an open file changed from `old`.
    fn moved_file(&mut self, id: u64, old: &str, cx: &mut Context<Self>) {
        let Some(lsp) = Lsp::global(cx) else { return };
        let Some(buffer) = self.buffer(id) else { return };
        let (Some(attached), Some(editor)) = (&mut buffer.lsp, &buffer.editor) else { return };
        attached.shared.path.replace(buffer.path.clone());
        attached.shared.word.take();
        let (folder, path, text) = (buffer.folder.clone(), buffer.path.clone(), editor.read(cx).text().clone());
        lsp.update(cx, |lsp, cx| {
            lsp.close(&folder, old);
            lsp.open(&folder, &path, text, cx);
        });
        self.read_problems(id, cx);
    }

    /// Files were moved; the buffers have their new paths already.
    pub(super) fn servers_follow(&mut self, folder: &str, from: &str, to: &str, cx: &mut Context<Self>) {
        let Some(lsp) = Lsp::global(cx) else { return };
        let moved: Vec<(u64, String, String)> = self
            .buffers
            .iter()
            .filter(|b| b.folder == folder && is_within(&b.path, to))
            .map(|b| (b.id, format!("{from}{}", &b.path[to.len()..]), b.path.clone()))
            .collect();
        let mut paths = vec![from.to_owned(), to.to_owned()];
        for (id, old, new) in moved {
            self.moved_file(id, &old, cx);
            paths.extend([old, new]);
        }
        lsp.update(cx, |lsp, cx| lsp.files_changed(folder, paths, cx));
        self.read_states(cx);
    }

    pub(super) fn servers_saved(&self, folder: &str, path: &str, cx: &mut Context<Self>) {
        let Some(lsp) = Lsp::global(cx) else { return };
        lsp.update(cx, |lsp, cx| {
            lsp.saved(folder, path, cx);
            lsp.files_changed(folder, [path.to_owned()], cx);
        });
    }

    pub(super) fn servers_disk_changed(&self, folder: &str, path: Option<&str>, cx: &mut Context<Self>) {
        let Some(lsp) = Lsp::global(cx) else { return };
        lsp.update(cx, |lsp, cx| match path {
            Some(path) => lsp.files_changed(folder, [path.to_owned()], cx),
            None => lsp.disk_changed(folder, cx),
        });
    }

    /// Runs `edit` without it counting as typing.
    pub(super) fn quietly<R>(shared: Option<&Rc<EditorLsp>>, edit: impl FnOnce() -> R) -> R {
        shared.inspect(|shared| shared.quiet.set(true));
        let result = edit();
        shared.inspect(|shared| shared.quiet.set(false));
        result
    }

    /// The exact edits, which come before the change event that marks the buffer as edited.
    fn on_edits(&mut self, id: u64, event: &InputEditsEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shared) = self.shared(id) else { return };
        if let [(edit, text)] = event.edits()
            && self.chosen(id, &shared, edit, text, window, cx)
        {
            shared.text.replace(text.clone());
            return;
        }
        shared.menu.take();
        for (edit, text) in event.edits() {
            let before = shared.text.replace(text.clone());
            shared.edited(edit);
            if shared.problems.borrow().is_empty() {
                shared.moves.borrow_mut().pop_front();
                continue;
            }
            let ours = shared.moves.borrow_mut().pop_front();
            let mut problems = shared.problems.borrow_mut();
            match ours.filter(|(span, _)| *span == (edit.start_byte..edit.old_end_byte)) {
                Some((_, edits)) => problems.iter_mut().for_each(|problem| {
                    let start = edits.moved(problem.range.start);
                    problem.range = start..edits.moved(problem.range.end).max(start);
                }),
                None => {
                    let (start, old_end, new_end) = narrowed(edit, &before, text);
                    code_lsp::shift(&mut problems, start, old_end, new_end);
                }
            }
        }
        self.draw_problems(id, cx);
    }

    /// After every edit, whoever made it.
    pub(super) fn servers_edited(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(shared) = self.shared(id) else { return };
        if shared.told.take() {
            return;
        }
        let Some(lsp) = Lsp::global(cx) else { return };
        let Some(text) = self.editor_of(id).map(|editor| editor.read(cx).text().clone()) else { return };
        lsp.update(cx, |lsp, cx| lsp.change(&shared.folder, &shared.path(), text, cx));
    }

    fn shared(&self, id: u64) -> Option<Rc<EditorLsp>> {
        self.buffers.iter().find(|buffer| buffer.id == id)?.lsp.as_ref().map(|lsp| lsp.shared.clone())
    }

    fn attached(&mut self, id: u64) -> Option<&mut Attached> {
        self.buffer(id)?.lsp.as_mut()
    }

    fn editor_of(&self, id: u64) -> Option<Entity<EditorState>> {
        self.buffers.iter().find(|buffer| buffer.id == id)?.editor.clone()
    }

    fn note(&self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.code.update(cx, |code, cx| code.note(message, cx));
    }

    // ---- problems and states ----

    /// Takes the servers' problems of a file over.
    fn read_problems(&mut self, id: u64, cx: &mut Context<Self>) {
        let (Some(shared), Some(editor)) = (self.shared(id), self.editor_of(id)) else { return };
        let Some(lsp) = Lsp::global(cx) else { return };
        let found = lsp.read(cx).problems_of(&shared.folder, &shared.path());
        if found.is_empty() && shared.problems.borrow().is_empty() {
            return;
        }
        shared.problems.replace(code_lsp::problems(editor.read(cx).text(), &found));
        self.draw_problems(id, cx);
    }

    fn draw_problems(&mut self, id: u64, cx: &mut Context<Self>) {
        let (Some(shared), Some(editor)) = (self.shared(id), self.editor_of(id)) else { return };
        let t = tokens(cx);
        let Some(attached) = self.attached(id) else { return };
        let (marks, ruler) = (attached.marks.clone(), attached.ruler.clone());
        attached.color = Some(t.danger);
        let problems = shared.problems.borrow();
        let counts = crate::lsp::counts(problems.iter().map(|problem| &*problem.diagnostic));
        let changed = std::mem::replace(&mut attached.counts, counts) != counts;
        let text = editor.read(cx).text();
        // The first decoration of a place wins, so errors come first.
        let mut order: Vec<&Problem> = problems.iter().collect();
        order.sort_by_key(|problem| code_lsp::severity_order(&problem.diagnostic));
        let decorations = order.iter().filter_map(|problem| {
            let has = |tag| problem.diagnostic.tags.as_ref().is_some_and(|tags| tags.contains(&tag));
            let color = severity_color(severity(&problem.diagnostic), &t);
            let hint = severity(&problem.diagnostic) == DiagnosticSeverity::HINT;
            let style = HighlightStyle {
                fade_out: has(DiagnosticTag::UNNECESSARY).then_some(0.4),
                strikethrough: has(DiagnosticTag::DEPRECATED)
                    .then(|| StrikethroughStyle { thickness: px(1.), color: Some(t.muted.into()) }),
                underline: (!hint).then(|| UnderlineStyle { thickness: px(1.), color: Some(color.into()), wavy: true }),
                ..HighlightStyle::default()
            };
            let shown = style != HighlightStyle::default();
            shown.then(|| TextDecoration::new(code_lsp::visible_range(text, &problem.range), style))
        });
        let decorations: Vec<TextDecoration> = decorations.collect();
        let serious = |problem: &&&Problem| code_lsp::severity_order(&problem.diagnostic) < 2;
        let on_ruler = order.iter().rev().filter(|problem| serious(problem)).map(|problem| {
            let color = severity_color(severity(&problem.diagnostic), &t);
            OverviewRulerDecoration::new(problem.range.clone()).with_lane(OverviewRulerLane::Right).with_color(color.into())
        });
        let on_ruler: Vec<OverviewRulerDecoration> = on_ruler.collect();
        drop(problems);
        marks.set(decorations, cx);
        ruler.set(on_ruler, cx);
        if changed {
            self.notify_buffer(id, cx);
        }
    }

    /// The theme changed.
    pub(super) fn recolor_problems(&mut self, id: u64, cx: &mut Context<Self>) {
        let now = tokens(cx).danger;
        if self.attached(id).is_some_and(|attached| attached.color.is_some_and(|color| color != now)) {
            self.draw_problems(id, cx);
        }
    }

    /// Follows what the servers are doing and can do.
    fn read_states(&mut self, cx: &mut Context<Self>) {
        let Some(lsp) = Lsp::global(cx) else { return };
        let mut changed = Vec::new();
        for buffer in &mut self.buffers {
            let (Some(attached), Some(editor)) = (&mut buffer.lsp, &buffer.editor) else { continue };
            let lsp = lsp.read(cx);
            let state = lsp.doc_state(&buffer.folder, &buffer.path);
            let definition = lsp.capabilities(&buffer.folder, &buffer.path).definition;
            // What a server is busy with changes often, and only the tooltip tells it.
            let same = match (&attached.state, &state) {
                (Some(DocState::Working(_)), Some(DocState::Working(_))) => true,
                (before, now) => before == now,
            };
            attached.state = state;
            if !same {
                changed.push(buffer.id);
            }
            if editor.read(cx).lsp().definition_provider.is_some() != definition {
                let provider = definition.then(|| Rc::new(Provider(attached.shared.clone())) as Rc<dyn DefinitionProvider>);
                editor.update(cx, |editor, _| editor.lsp_mut().definition_provider = provider);
            }
        }
        changed.into_iter().for_each(|id| self.notify_buffer(id, cx));
    }

    fn jump_problem(&mut self, id: u64, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(shared), Some(editor)) = (self.shared(id), self.editor_of(id)) else { return };
        let cursor = editor.read(cx).cursor();
        let problem = code_lsp::next_problem(&shared.problems.borrow(), cursor, next).cloned();
        let Some(problem) = problem else { return self.note("이 파일에는 문제가 없어요", cx) };
        let row = editor.read(cx).text().offset_to_point(problem.range.start.min(editor.read(cx).text().len())).row;
        let Some(buffer) = self.buffer(id) else { return };
        let soft_wrap = buffer.soft_wrap;
        self.scroll_to_row(id, &editor, soft_wrap, row, cx);
        editor.update(cx, |editor, cx| {
            let scroll = editor.scroll_offset();
            let at = problem.range.start.min(editor.text().len());
            editor.set_selected_range(at..at, cx);
            if !soft_wrap {
                editor.set_scroll_offset(point(editor.scroll_offset().x, scroll.y), cx);
            }
            editor.focus(window, cx);
        });
        if let Some(attached) = self.attached(id) {
            attached.message = Some(problem);
        }
        // Moving the cursor closes the popover, so it waits for the last move.
        if self.buffer(id).is_some_and(|buffer| buffer.reveal == 0) {
            self.tell_problem(id, cx);
        }
    }

    /// Shows the message of the problem that was jumped to.
    pub(super) fn tell_problem(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(problem) = self.attached(id).and_then(|attached| attached.message.take()) else { return };
        let Some(editor) = self.editor_of(id) else { return };
        let Some(value) = code_lsp::hover_text(std::slice::from_ref(&problem), None) else { return };
        editor.update(cx, |editor, cx| {
            let range = code_lsp::visible_range(editor.text(), &problem.range);
            editor.present_hover(range, Hover { contents: code_lsp::markdown(value), range: None }, cx);
        });
    }

    // ---- completion ----

    /// Whether this edit is the menu's for a chosen item, which is then carried out.
    fn chosen(
        &mut self,
        id: u64,
        shared: &Rc<EditorLsp>,
        edit: &InputEdit,
        text: &Rope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let old = edit.start_byte..edit.old_end_byte;
        let new = edit.start_byte..edit.new_end_byte;
        let (at, by_ticket) = {
            let menu = shared.menu.borrow();
            let Some(menu) = &*menu else { return false };
            let before = shared.text.borrow();
            let same = old == new && *text == *before;
            let ticket = same.then(|| menu.choices.iter().position(|choice| choice.ticket.as_ref() == Some(&old))).flatten();
            let direct = || {
                menu.choices.iter().position(|choice| {
                    choice.ticket.is_none() && choice.range == old && text.slice(new.clone()) == choice.text.as_str()
                })
            };
            match ticket.map(|at| (at, true)).or_else(|| direct().map(|at| (at, false))) {
                Some(found) => found,
                None => return false,
            }
        };
        let Some(mut menu) = shared.menu.take() else { return false };
        shared.word.take();
        let choice = menu.choices.swap_remove(at);
        self.accept(id, shared, choice, by_ticket, window, cx);
        // Without a ticket the menu made the real edit, which the caller still has to follow.
        by_ticket
    }

    fn accept(
        &mut self,
        id: u64,
        shared: &Rc<EditorLsp>,
        choice: Choice,
        by_ticket: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor_of(id) else { return };
        let text = editor.read(cx).text().clone();
        let start = choice.range.start;
        let extra = choice.item.additional_text_edits.as_deref().and_then(|edits| Edits::from_server(&text, edits));
        let extra = extra.filter(|edits| !edits.is_empty());
        let unresolved = !choice.resolved && extra.is_none() && shared.capabilities(cx).completion_resolve;
        if by_ticket {
            let main = Edits::new(vec![(choice.range.clone(), choice.text.clone())]).unwrap_or_default();
            let all = extra.as_ref().and_then(|extra| extra.with(choice.range.clone(), choice.text.clone()));
            let all = all.filter(|all| all.joined(&text).is_some_and(|(span, _)| span.len() <= MAX_SPAN));
            let caret = |edits: &Edits| edits.moved(start) + choice.text.len();
            match all {
                Some(all) => self.apply(id, &all, Some(caret(&all)), window, cx),
                None => {
                    self.apply(id, &main, Some(caret(&main)), window, cx);
                    if let Some(extra) = extra {
                        self.apply_before(id, &extra, start, window, cx);
                    }
                }
            }
        } else if let Some(extra) = extra {
            self.apply_before(id, &extra, start, window, cx);
        }
        if !unresolved {
            return;
        }
        // The import comes when the server has told it, unless the text before the word changed meanwhile.
        let before = Rope::from(text.slice(..start).to_string());
        let item = choice.item;
        let answer = shared.ask(cx, move |api, folder, path| api.resolve_completion(folder, path, item));
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(item)) = answer.await else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(editor) = this.editor_of(id) else { return };
                let text = editor.read(cx).text().clone();
                if text.len() < start || text.slice(..start) != before.slice(..) || editor.read(cx).is_composing() {
                    return;
                }
                let edits = item.additional_text_edits.as_deref().and_then(|edits| Edits::from_server(&text, edits));
                if let Some(edits) = edits.filter(|edits| !edits.is_empty()) {
                    this.apply_before(id, &edits, start, window, cx);
                }
            });
        });
        if let Some(attached) = self.attached(id) {
            attached.extra = task;
        }
    }

    /// Makes the edits as a step of their own, if all of them are before `end`.
    fn apply_before(&mut self, id: u64, edits: &Edits, end: usize, window: &mut Window, cx: &mut Context<Self>) {
        if edits.end() <= end {
            self.apply(id, edits, None, window, cx);
        }
    }

    /// Makes the edits as one step of the undo history. The selection stays on its text, or goes to `caret`.
    fn apply(&mut self, id: u64, edits: &Edits, caret: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(shared), Some(editor)) = (self.shared(id), self.editor_of(id)) else { return };
        Self::quietly(Some(&shared), || {
            editor.update(cx, |editor, cx| {
                let Some((span, new)) = edits.joined(editor.text()) else { return };
                let selections = editor.selections();
                // Ends what was typed before as a step of its own.
                editor.set_selections(selections.clone(), cx);
                shared.moves.borrow_mut().push_back((span.clone(), edits.clone()));
                let rope = editor.text();
                let range = rope.offset_to_offset_utf16(span.start)..rope.offset_to_offset_utf16(span.end);
                editor.replace_text_in_range(Some(range), &new, window, cx);
                let after = match caret {
                    Some(caret) => vec![(caret..caret, false)],
                    None => {
                        let moved = |range: Range<usize>| edits.moved(range.start)..edits.moved(range.end);
                        selections.into_iter().map(|(range, reversed)| (moved(range), reversed)).collect()
                    }
                };
                editor.set_selections(after, cx);
            });
        });
    }

    /// Looks the first items of a menu up: for their documentation, and so that choosing one brings its
    /// import along at once.
    fn resolve_first(&mut self, id: u64, menu: u64, cx: &mut Context<Self>) {
        let Some(shared) = self.shared(id).filter(|shared| shared.capabilities(cx).completion_resolve) else { return };
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RESOLVE_DELAY).await;
            let asked: Vec<_> = cx.update(|cx| {
                let items: Vec<CompletionItem> = match &*shared.menu.borrow() {
                    Some(open) if open.id == menu => {
                        open.choices.iter().take(RESOLVED_ROWS).map(|choice| choice.item.clone()).collect()
                    }
                    _ => Vec::new(),
                };
                let ask = |item| shared.ask(cx, move |api, folder, path| api.resolve_completion(folder, path, item));
                items.into_iter().map(ask).collect()
            });
            let mut told = false;
            for (at, answer) in asked.into_iter().enumerate() {
                if let Ok(Some(item)) = answer.await {
                    told |= shared.resolved(menu, at, item);
                }
            }
            if told {
                let _ = this.update(cx, |this, cx| this.show_resolved(id, menu, cx));
            }
        });
        if let Some(attached) = self.attached(id) {
            attached.resolving = task;
        }
    }

    /// Gives the open menu the documentation. That selects its first row, so it is left alone once the
    /// user has gone to another.
    fn show_resolved(&mut self, id: u64, menu: u64, cx: &mut Context<Self>) {
        let (Some(shared), Some(editor)) = (self.shared(id), self.editor_of(id)) else { return };
        let open = shared.menu.borrow();
        let Some(open) = open.as_ref().filter(|open| open.id == menu && open.selected == 0) else { return };
        editor.update(cx, |editor, cx| {
            let state = editor.completion_menu_state();
            let Some(start) = state.trigger_start_offset.filter(|_| state.open && state.items.len() == open.choices.len())
            else {
                return;
            };
            let (query, mut items) = (state.query.clone(), state.items.clone());
            for (item, choice) in items.iter_mut().zip(&open.choices).filter(|(_, choice)| choice.resolved) {
                *item = code_lsp::shown(choice, editor.text());
            }
            editor.present_completion_items(start, query, items, cx);
        });
    }

    /// An arrow key moves the menu's selection, which the library doesn't tell.
    fn menu_step(&mut self, id: u64, down: bool, cx: &mut Context<Self>) {
        let (Some(shared), Some(editor)) = (self.shared(id), self.editor_of(id)) else { return };
        if !editor.read(cx).completion_menu_state().open {
            return;
        }
        let (menu, at, item) = {
            let mut open = shared.menu.borrow_mut();
            let Some(open) = &mut *open else { return };
            let count = open.choices.len();
            open.selected = (open.selected + if down { 1 } else { count - 1 }) % count;
            let choice = &open.choices[open.selected];
            if choice.resolved || !shared.capabilities(cx).completion_resolve {
                return;
            }
            (open.id, open.selected, choice.item.clone())
        };
        let task = cx.spawn(async move |_, cx| {
            cx.background_executor().timer(RESOLVE_DELAY).await;
            let answer = cx.update(|cx| shared.ask(cx, move |api, folder, path| api.resolve_completion(folder, path, item)));
            if let Ok(Some(item)) = answer.await {
                shared.resolved(menu, at, item);
            }
        });
        if let Some(attached) = self.attached(id) {
            attached.resolving = task;
        }
    }

    /// Takes the selected item, for Enter and Tab. The library's menu handles Enter itself but lets the key
    /// go on, and it would arrive as a line break before the item does.
    fn menu_accept(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(editor) = self.editor_of(id).filter(|editor| editor.read(cx).completion_menu_state().open) else {
            return false;
        };
        let enter = Box::new(Enter { secondary: false, shift: false });
        editor.update(cx, |editor, cx| editor.route_overlay_action(enter, window, cx))
    }

    // ---- definitions and references ----

    /// Asks about the cursor's place, unless no server can answer. Another question replaces this one.
    fn ask_at_cursor<T: 'static>(
        &mut self,
        id: u64,
        can: fn(&baton_bridge::lsp::Capabilities) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        question: impl FnOnce(&dyn crate::lsp::LspApi, &str, &str, Position) -> crate::store_api::Reply<Answer<T>> + 'static,
        then: impl FnOnce(&mut Self, Option<T>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some((shared, editor)) = self.ready(id, can, cx) else { return };
        let editor = editor.read(cx);
        let at = editor.text().offset_to_position(editor.cursor());
        let answer = shared.ask(cx, move |api, folder, path| question(api, folder, path, at));
        let task = cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| match answer {
                Ok(answer) => then(this, answer, window, cx),
                Err(err) => this.code.update(cx, |code, cx| code.problem(err, cx)),
            });
        });
        if let Some(attached) = self.attached(id) {
            attached.asking = task;
        }
    }

    /// The editor, if a server can do this for it; otherwise says why not.
    fn ready(
        &mut self,
        id: u64,
        can: fn(&baton_bridge::lsp::Capabilities) -> bool,
        cx: &mut Context<Self>,
    ) -> Option<(Rc<EditorLsp>, Entity<EditorState>)> {
        let editor = self.editor_of(id)?;
        if editor.read(cx).is_composing() {
            return None;
        }
        let Some((shared, lsp)) = self.shared(id).zip(Lsp::global(cx)) else {
            self.note(NO_SERVER, cx);
            return None;
        };
        if !can(&shared.capabilities(cx)) {
            let message = lsp.read(cx).missing(&shared.folder, &shared.path());
            self.note(message, cx);
            return None;
        }
        Some((shared, editor))
    }

    fn go_to_definition(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let ask = |api: &dyn crate::lsp::LspApi, folder: &str, path: &str, at| api.definition(folder, path, at);
        self.ask_at_cursor(id, |can| can.definition, window, cx, ask, move |this, found, window, cx| {
            this.go_to(id, "정의", found.unwrap_or_default(), window, cx);
        });
    }

    fn find_references(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let ask = |api: &dyn crate::lsp::LspApi, folder: &str, path: &str, at| api.references(folder, path, at);
        self.ask_at_cursor(id, |can| can.references, window, cx, ask, move |this, found, window, cx| {
            this.list(id, "참조", found.unwrap_or_default(), window, cx);
        });
    }

    /// Opens the only target, or lets the user choose.
    fn go_to(&mut self, id: u64, what: &'static str, mut found: Vec<Location>, window: &mut Window, cx: &mut Context<Self>) {
        let mut seen = Vec::new();
        found.retain(|found| {
            let key = (found.path.clone(), found.range.start);
            !seen.contains(&key) && {
                seen.push(key);
                true
            }
        });
        let inside = found.iter().filter(|found| found.relative_path.is_some()).count();
        match (&found[..], inside) {
            ([], _) => self.note("정의를 찾지 못했어요", cx),
            // Files elsewhere can't be read: the folder is all the editor may see.
            ([first, ..], 0) => self.note(format!("프로젝트 밖의 파일이에요: {}", first.path.display()), cx),
            (_, 1) => {
                let found = found.into_iter().find_map(|found| Some((found.relative_path?, found.range)));
                let Some((path, range)) = found else { return };
                self.code.update(cx, |code, cx| code.open(Doc::file(path), Some(code_lsp::place(range.start)), cx));
            }
            _ => self.list(id, what, found, window, cx),
        }
    }

    /// Lists places in the folder in the quick-open box, with their lines.
    fn list(&mut self, id: u64, what: &'static str, found: Vec<Location>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shared) = self.shared(id) else { return };
        let mut files: BTreeMap<String, Vec<Place>> = BTreeMap::new();
        let outside = found.iter().filter(|found| found.relative_path.is_none()).count();
        for found in found.into_iter().take(MAX_PLACES) {
            if let Some(path) = found.relative_path {
                files.entry(path).or_default().push(code_lsp::place(found.range.start));
            }
        }
        if files.is_empty() {
            let message = if outside > 0 { "프로젝트 밖에만 있어요" } else { "찾은 곳이 없어요" };
            return self.note(message, cx);
        }
        let folder = shared.folder.clone();
        let open: HashMap<String, Rope> = self
            .buffers
            .iter()
            .filter(|buffer| buffer.folder == folder)
            .filter_map(|buffer| Some((buffer.path.clone(), buffer.editor.as_ref()?.read(cx).text().clone())))
            .collect();
        let work = self.code.read(cx).work.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut places = Vec::new();
            for (at, (path, mut wanted)) in files.into_iter().enumerate() {
                let text = match open.get(&path) {
                    Some(text) => Some(text.clone()),
                    None if at < MAX_FILES => {
                        let read = work.read_file(&folder, &path).await.ok();
                        cx.background_spawn(async move { read.map(|read| Rope::from(read.text)) }).await
                    }
                    None => None,
                };
                wanted.sort_by_key(|place| (place.line, place.column));
                wanted.dedup();
                places.extend(wanted.into_iter().map(|place| {
                    let line = text.as_ref().filter(|text| place.line <= text.lines_len());
                    let line = line.map(|text| text.slice_line(place.line - 1).chars().take(400).collect::<String>());
                    FoundPlace { path: path.clone(), place, text: line.unwrap_or_default().trim().to_owned() }
                }));
            }
            let title = format!("{what} {}곳", places.len());
            let _ = this.update(cx, |this, cx| {
                // The user may be somewhere else by now.
                if this.code.read(cx).folder() == Some(&folder) {
                    this.code.update(cx, |_, cx| cx.emit(CodeEvent::Places(Rc::new(PlaceList { title, places }))));
                }
            });
        });
        if let Some(attached) = self.attached(id) {
            attached.asking = task;
        }
    }

    // ---- renaming ----

    fn rename(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((shared, editor)) = self.ready(id, |can| can.rename, cx) else { return };
        let (text, cursor) = (editor.read(cx).text().clone(), editor.read(cx).cursor());
        let start = code_lsp::word_start(&text, cursor);
        let rest = text.chars_at(cursor).take_while(|c| code_lsp::is_word_char(*c)).map(char::len_utf8);
        let word = text.slice(start..cursor + rest.sum::<usize>()).to_string();
        let at = text.offset_to_position(cursor);
        if !shared.capabilities(cx).prepare_rename {
            if word.is_empty() {
                return self.note("여기에는 이름을 바꿀 것이 없어요", cx);
            }
            return self.ask_name(id, at, word, window, cx);
        }
        let ask = |api: &dyn crate::lsp::LspApi, folder: &str, path: &str, at| api.prepare_rename(folder, path, at);
        self.ask_at_cursor(id, |can| can.rename, window, cx, ask, move |this, answer, window, cx| {
            let name = match answer {
                Some(PrepareRename::Range { placeholder: Some(name), .. }) => name,
                Some(PrepareRename::Range { range, .. }) => text.slice(code_lsp::bytes(&text, &range)).to_string(),
                Some(PrepareRename::DefaultBehavior) => word,
                None => String::new(),
            };
            if name.is_empty() {
                return this.note("여기에는 이름을 바꿀 것이 없어요", cx);
            }
            this.ask_name(id, at, name, window, cx);
        });
    }

    fn ask_name(&mut self, id: u64, at: Position, old: String, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.asking, true) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value(old.clone()));
        let view = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let shown = input.clone();
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (input, old) = (shown.clone(), old.clone());
                let (renaming, closed) = (view.clone(), view.clone());
                dialog
                    .centered()
                    .title("이름 바꾸기")
                    .confirm()
                    .ok_text("바꾸기")
                    .cancel_text("취소")
                    .child(div().debug_selector(|| "rename-name".into()).w_full().child(Input::new(&shown)))
                    .on_ok(move |_, window, cx| {
                        // Enter that only finishes a syllable isn't meant for the dialog.
                        if input.read(cx).is_composing() {
                            return false;
                        }
                        let name = input.read(cx).value().trim().to_owned();
                        if name.is_empty() {
                            return false;
                        }
                        if name != old {
                            let _ = renaming.update(cx, |this, cx| this.rename_to(id, at, name, window, cx));
                        }
                        true
                    })
                    .on_close(move |_, _, cx| {
                        let _ = closed.update(cx, |this, _| this.asking = false);
                    })
            });
            input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        });
    }

    fn rename_to(&mut self, id: u64, at: Position, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((shared, _)) = self.ready(id, |can| can.rename, cx) else { return };
        // What the answer is about. An edit in between would put it in the wrong places.
        let versions: HashMap<u64, u64> = self.buffers.iter().map(|buffer| (buffer.id, buffer.edits)).collect();
        let new = name.clone();
        let answer = shared.ask(cx, move |api, folder, path| api.rename(folder, path, at, &new));
        let task = cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let files = match answer {
                    Ok(Some(files)) => files,
                    Ok(None) => Vec::new(),
                    Err(err) => return this.code.update(cx, |code, cx| code.problem(err, cx)),
                };
                let mut plan = Renaming { folder: shared.folder.clone(), name, ..Renaming::default() };
                for file in files.into_iter().filter(|file| !file.edits.is_empty()) {
                    plan.count += file.edits.len();
                    let Some(path) = file.relative_path else {
                        plan.outside.push(file.path.display().to_string());
                        continue;
                    };
                    let open = this.buffers.iter().find(|b| b.folder == plan.folder && b.path == path && b.editor.is_some());
                    match open {
                        Some(buffer) => {
                            let version = versions.get(&buffer.id).copied().unwrap_or_default();
                            plan.open.push((buffer.id, version, file.edits));
                        }
                        None => plan.closed.push((path, file.edits)),
                    }
                }
                this.confirm_rename(id, plan, window, cx);
            });
        });
        if let Some(attached) = self.attached(id) {
            attached.asking = task;
        }
    }

    /// Asks before other files are changed; the shown one can simply be undone.
    fn confirm_rename(&mut self, id: u64, plan: Renaming, window: &mut Window, cx: &mut Context<Self>) {
        if !plan.outside.is_empty() {
            let message = format!("프로젝트 밖의 파일도 고쳐야 해서 이름을 바꾸지 않았어요: {}", plan.outside[0]);
            return self.code.update(cx, |code, cx| code.problem(message, cx));
        }
        let files = plan.open.len() + plan.closed.len();
        if files == 0 {
            return self.note("바꿀 곳이 없어요", cx);
        }
        if plan.closed.is_empty() && plan.open.iter().all(|(open, ..)| *open == id) {
            return self.carry_out(plan, window, cx);
        }
        let saved = match plan.closed.len() {
            0 => "모두 열려 있어서 저장하기 전에는 디스크에 쓰지 않아요.".to_owned(),
            closed => format!("열려 있지 않은 {closed}개는 바로 저장해요."),
        };
        let message = format!("파일 {files}개에서 {}곳을 ‘{}’(으)로 바꿔요. {saved}", plan.count, plan.name);
        let (view, plan) = (cx.weak_entity(), Rc::new(plan));
        window.defer(cx, move |window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (view, plan) = (view.clone(), plan.clone());
                dialog
                    .centered()
                    .title("여러 파일의 이름을 바꿀까요?")
                    .description(message.clone())
                    .confirm()
                    .ok_text("바꾸기")
                    .ok_variant(ButtonVariant::Primary)
                    .cancel_text("취소")
                    .on_ok(move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| this.carry_out((*plan).clone(), window, cx));
                        true
                    })
            });
        });
    }

    fn carry_out(&mut self, plan: Renaming, window: &mut Window, cx: &mut Context<Self>) {
        let current = |(id, version, _): &(u64, u64, _)| {
            self.buffers.iter().any(|b| b.id == *id && b.edits == *version && b.editor.as_ref().is_some_and(|e| !e.read(cx).is_composing()))
        };
        if !plan.open.iter().all(current) {
            let message = "그사이에 파일이 바뀌어서 이름을 바꾸지 않았어요. 다시 해 주세요.";
            return self.code.update(cx, |code, cx| code.problem(message, cx));
        }
        let (mut files, mut places, mut failed) = (0, 0, Vec::new());
        for (id, _, edits) in &plan.open {
            let Some(editor) = self.editor_of(*id) else { continue };
            let found = Edits::from_server(editor.read(cx).text(), edits).filter(|edits| !edits.is_empty());
            match found {
                Some(edits) => {
                    self.apply(*id, &edits, None, window, cx);
                    files += 1;
                    places += edits.len();
                }
                None => failed.extend(self.buffer(*id).map(|buffer| buffer.path.clone())),
            }
        }
        let (code, work) = (self.code.clone(), self.code.read(cx).work.clone());
        cx.spawn(async move |_, cx| {
            let (folder, mut written) = (plan.folder, Vec::new());
            for (path, edits) in plan.closed {
                let count = edits.len();
                let Ok(read) = work.read_file(&folder, &path).await else {
                    failed.push(path);
                    continue;
                };
                let mtime = read.mtime;
                let changed = cx.background_spawn(async move {
                    let (old, crlf) = from_disk(read.text);
                    let new = Edits::from_server(&Rope::from(old.as_str()), &edits)?.applied(&Rope::from(old.as_str()));
                    let (added, removed) = code_diff::line_counts(&old, &new);
                    Some((to_disk(&new, crlf), added, removed))
                });
                let Some((new, added, removed)) = changed.await else {
                    failed.push(path);
                    continue;
                };
                // Refused if somebody wrote the file since it was read.
                match work.write_file(&folder, &path, &new, Some(mtime)).await {
                    Ok(_) => {
                        files += 1;
                        places += count;
                        written.push((path, added, removed));
                    }
                    Err(_) => failed.push(path),
                }
            }
            code.update(cx, |code, cx| {
                for (path, added, removed) in &written {
                    code.saved(&folder, path, *added, *removed, cx);
                }
                if !written.is_empty() {
                    code.disk_changed(&folder, cx);
                }
                if files > 0 {
                    code.note(format!("파일 {files}개에서 {places}곳을 ‘{}’(으)로 바꿨어요", plan.name), cx);
                }
                if let Some(first) = failed.first() {
                    let more = if failed.len() > 1 { format!(" 외 {}개", failed.len() - 1) } else { String::new() };
                    code.problem(format!("이름을 바꾸지 못한 파일이 있어요: {first}{more}"), cx);
                }
            });
        })
        .detach();
    }

    // ---- formatting ----

    fn format(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((shared, editor)) = self.ready(id, |can| can.formatting, cx) else { return };
        let Some(edits) = self.buffer(id).map(|buffer| buffer.edits) else { return };
        let (text, path) = (editor.read(cx).text().clone(), shared.path());
        let task = cx.spawn_in(window, async move |this, cx| {
            let sample = text.clone();
            let indent = cx.background_spawn(async move { code_indent::detect(&sample.to_string(), &path) }).await;
            let answer = cx.update(|_, cx| {
                shared.ask(cx, move |api, folder, path| api.formatting(folder, path, indent.size as u32, !indent.hard_tabs))
            });
            let Ok(answer) = answer else { return };
            let new = match answer.await {
                Ok(found) => {
                    let found = found.unwrap_or_default();
                    let whole = text.clone();
                    cx.background_spawn(async move { Edits::from_server(&whole, &found).map(|edits| edits.applied(&whole)) }).await
                }
                Err(err) => {
                    let _ = this.update(cx, |this, cx| this.code.update(cx, |code, cx| code.problem(err, cx)));
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let shared = this.shared(id);
                let Some(buffer) = this.buffer(id).filter(|buffer| buffer.edits == edits) else {
                    return this.note("그사이에 고친 내용이 있어서 서식을 맞추지 않았어요", cx);
                };
                let Some(new) = new else {
                    return this.note("언어 서버의 답을 쓸 수 없어서 서식을 맞추지 않았어요", cx);
                };
                let Some(editor) = buffer.editor.clone().filter(|editor| !editor.read(cx).is_composing()) else { return };
                if same(editor.read(cx).text(), &new) {
                    return this.note("이미 서식이 맞아요", cx);
                }
                let scroll = buffer.scroll;
                // Only the lines that differ are replaced, and the cursor and the first line stay on their text.
                let scroll = Self::quietly(shared.as_ref(), || {
                    editor.update(cx, |editor, cx| reload(editor, &new, scroll, window, cx))
                });
                if let Some(buffer) = this.buffer(id) {
                    buffer.scroll = Some(scroll);
                }
            });
        });
        if let Some(attached) = self.attached(id) {
            attached.asking = task;
        }
    }

    // ---- commands ----

    pub(super) fn language_command(&mut self, command: LanguageCommand, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((folder, doc)) = self.front(cx) {
            self.language_command_doc(&folder, &doc, command, window, cx);
        }
    }

    fn language_command_doc(
        &mut self,
        folder: &str,
        doc: &Doc,
        command: LanguageCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if command == LanguageCommand::Restart {
            return self.restart_servers(folder, cx);
        }
        let Some(id) = self.buffer_at(folder, doc).map(|at| self.buffers[at].id) else { return };
        match command {
            LanguageCommand::NextProblem => self.jump_problem(id, true, window, cx),
            LanguageCommand::PrevProblem => self.jump_problem(id, false, window, cx),
            LanguageCommand::Definition => self.go_to_definition(id, window, cx),
            LanguageCommand::References => self.find_references(id, window, cx),
            LanguageCommand::Rename => self.rename(id, window, cx),
            LanguageCommand::Format => self.format(id, window, cx),
            LanguageCommand::Complete => {
                if let Some(editor) = self.editor_of(id) {
                    editor.update(cx, |editor, cx| editor.show_completions(window, cx));
                }
            }
            LanguageCommand::Restart => {}
        }
    }

    fn restart_servers(&mut self, folder: &str, cx: &mut Context<Self>) {
        let Some(lsp) = Lsp::global(cx).filter(|lsp| lsp.read(cx).has_servers()) else {
            return self.note("다시 시작할 언어 서버가 없어요", cx);
        };
        lsp.update(cx, |lsp, _| lsp.restart(folder));
        self.note("언어 서버를 다시 시작했어요", cx);
    }

    // ---- drawing ----

    pub(super) fn header_info(&self, buffer: &Buffer) -> HeaderInfo {
        buffer.lsp.as_ref().map(|lsp| HeaderInfo { counts: lsp.counts, state: lsp.state.clone() }).unwrap_or_default()
    }

    /// How the servers are doing and how many problems there are.
    pub(super) fn server_status(&self, id: u64, info: HeaderInfo, t: Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut parts = Vec::new();
        let Some(buffer) = self.buffers.iter().find(|buffer| buffer.id == id) else { return parts };
        let (folder, path) = (buffer.folder.clone(), buffer.path.clone());
        match info.state {
            Some(DocState::Working(_)) => {
                let told = move |window: &mut Window, cx: &mut App| {
                    let state = Lsp::global(cx).and_then(|lsp| lsp.read(cx).doc_state(&folder, &path));
                    let text = match state {
                        Some(DocState::Working(text)) => text,
                        _ => "준비됐어요".to_owned(),
                    };
                    tip(text)(window, cx)
                };
                parts.push(
                    div()
                        .id("code-servers-busy")
                        .debug_selector(|| "code-servers-busy".into())
                        .flex_none()
                        .px(px(5.))
                        .child(Spinner::new().xsmall().color(t.muted.into()))
                        .tooltip(told)
                        .into_any_element(),
                );
            }
            Some(DocState::Failed { name, message }) => {
                let view = cx.weak_entity();
                let label = format!("{name}: {message}");
                parts.push(
                    icon_button("code-servers-failed", IconName::TriangleAlert, 13., 24., cx)
                        .rounded(px(6.))
                        .text_color(t.warn)
                        .named(label)
                        .dropdown_menu(move |menu, _, _| {
                            let (view, folder) = (view.clone(), folder.clone());
                            menu.max_w(px(360.)).label(name.clone()).label(message.clone()).separator().item(
                                PopupMenuItem::new("언어 서버 다시 시작").on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |this, cx| this.restart_servers(&folder, cx));
                                }),
                            )
                        })
                        .into_any_element(),
                );
            }
            None => {}
        }
        let (errors, warnings) = info.counts;
        if errors + warnings > 0 {
            let count = |icon: IconName, color: Rgba, count: usize| {
                (count > 0).then(|| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .child(Icon::new(icon).size(px(12.)).text_color(color))
                        .child(count.to_string())
                })
            };
            let next = if cfg!(target_os = "macos") { "다음 문제 (F8), 이전 문제 (⇧F8)" } else { "다음 문제 (F8), 이전 문제 (Shift+F8)" };
            parts.push(
                div()
                    .id("code-problems")
                    .debug_selector(|| "code-problems".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(7.))
                    .h(px(24.))
                    .px(px(6.))
                    .rounded(px(6.))
                    .text_color(t.muted)
                    .cursor_pointer()
                    .hover(|d| d.bg(t.hover).text_color(t.text))
                    .children(count(IconName::CircleX, t.danger, errors))
                    .children(count(IconName::TriangleAlert, t.warn, warnings))
                    .tooltip(tip(next))
                    .on_click(cx.listener(move |this, _, window, cx| this.jump_problem(id, true, window, cx)))
                    .into_any_element(),
            );
        }
        parts
    }
}

impl Edits {
    /// These and one more; `None` if they overlap.
    fn with(&self, range: Range<usize>, text: String) -> Option<Self> {
        Self::new(self.iter().cloned().chain([(range, text)]).collect())
    }
}

impl EditorLsp {
    /// Keeps what the server knows more about an item. Whether there is something new to show.
    fn resolved(&self, menu: u64, at: usize, item: CompletionItem) -> bool {
        let mut open = self.menu.borrow_mut();
        let Some(choice) = open.as_mut().filter(|open| open.id == menu).and_then(|open| open.choices.get_mut(at)) else {
            return false;
        };
        choice.resolved = true;
        let known = &mut choice.item;
        let news = item.documentation.is_some() && known.documentation != item.documentation;
        known.documentation = item.documentation.or(known.documentation.take());
        known.detail = item.detail.or(known.detail.take());
        known.additional_text_edits = item.additional_text_edits.or(known.additional_text_edits.take());
        news
    }
}

/// A rename that is worked out and waits to be done.
#[derive(Clone, Default)]
struct Renaming {
    folder: String,
    name: String,
    count: usize,
    /// Buffer, its version, and what changes in it.
    open: Vec<(u64, u64, Vec<baton_bridge::lsp::types::TextEdit>)>,
    closed: Vec<(String, Vec<baton_bridge::lsp::types::TextEdit>)>,
    outside: Vec<String>,
}

fn severity_color(severity: DiagnosticSeverity, t: &Tokens) -> Rgba {
    match severity {
        DiagnosticSeverity::ERROR => t.danger,
        DiagnosticSeverity::WARNING => t.warn,
        DiagnosticSeverity::INFORMATION => t.accent,
        _ => t.muted,
    }
}

/// Adds the servers' commands to a view of `doc`, and what Tab and the arrows do in the open menu.
pub(super) fn with_actions(element: Div, view: Entity<CodeView>, folder: String, doc: Doc) -> Div {
    let doc = Rc::new((folder, doc));
    let run = |command: LanguageCommand| {
        let (view, doc) = (view.clone(), doc.clone());
        move |window: &mut Window, cx: &mut App| {
            view.update(cx, |view, cx| view.language_command_doc(&doc.0, &doc.1, command, window, cx));
        }
    };
    let on_menu = |step: Option<bool>| {
        let (view, doc) = (view.clone(), doc.clone());
        move |window: &mut Window, cx: &mut App| {
            view.update(cx, |view, cx| {
                let Some(id) = view.buffer_at(&doc.0, &doc.1).map(|at| view.buffers[at].id) else { return false };
                match step {
                    Some(down) => {
                        view.menu_step(id, down, cx);
                        false
                    }
                    None => view.menu_accept(id, window, cx),
                }
            })
        }
    };
    let (next, previous) = (run(LanguageCommand::NextProblem), run(LanguageCommand::PrevProblem));
    let (definition, references) = (run(LanguageCommand::Definition), run(LanguageCommand::References));
    let (rename, format) = (run(LanguageCommand::Rename), run(LanguageCommand::Format));
    let (up, down, tab) = (on_menu(Some(false)), on_menu(Some(true)), on_menu(None));
    let enter = tab.clone();
    element
        .on_action(move |_: &NextProblem, window, cx| next(window, cx))
        .on_action(move |_: &PrevProblem, window, cx| previous(window, cx))
        .on_action(move |_: &FindReferences, window, cx| references(window, cx))
        .on_action(move |_: &RenameSymbol, window, cx| rename(window, cx))
        .on_action(move |_: &FormatDocument, window, cx| format(window, cx))
        // Before the library, which follows only the first of several targets and says nothing without one.
        .capture_action(move |_: &GoToDefinition, window, cx| {
            cx.stop_propagation();
            definition(window, cx);
        })
        .capture_action(move |_: &MoveUp, window, cx| {
            up(window, cx);
        })
        .capture_action(move |_: &MoveDown, window, cx| {
            down(window, cx);
        })
        .capture_action(move |action: &Enter, window, cx| {
            if !action.secondary && enter(window, cx) {
                cx.stop_propagation();
            }
        })
        .capture_action(move |_: &IndentInline, window, cx| {
            if tab(window, cx) {
                cx.stop_propagation();
            }
        })
}

/// The entries of the editor's context menu for what the servers can do.
pub(super) fn context_menu(menu: NativeMenu, shared: Option<&Rc<EditorLsp>>, cx: &App) -> NativeMenu {
    let Some(can) = shared.map(|shared| shared.capabilities(cx)) else { return menu };
    let mut menu = menu;
    if can.references {
        menu = menu.menu("참조 찾기", Box::new(FindReferences));
    }
    if can.rename {
        menu = menu.menu("이름 바꾸기…", Box::new(RenameSymbol));
    }
    if can.formatting {
        menu = menu.menu("문서 서식 맞추기", Box::new(FormatDocument));
    }
    if can.references || can.rename || can.formatting { menu.separator() } else { menu }
}

#[cfg(test)]
#[path = "code_view_lsp_tests.rs"]
mod tests;
