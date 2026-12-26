//! The dialog that opens a file or a conversation of the folder by name, or goes to a line. After `>`
//! it lists commands ([`crate::commands`]), after `#` messages of past conversations
//! ([`crate::chat_search`]), after `@` and `%` symbols (`quick_open_places.rs`). `quick_open_rows.rs` draws it.

use std::{collections::HashSet, rc::Rc, sync::Arc, time::Duration};

use gpui::{prelude::*, *};
use gpui_component::{
    WindowExt as _,
    dialog::DialogId,
    input::{InputEvent, InputState},
};

use crate::{
    chat_search::{self, Found, Index},
    code::{Code, Doc, Place},
    commands::{self, Command},
    file_icons::FileIcons,
    fuzzy,
    shell_frame::Frame,
    shell_tabs::home,
    store::StoreEvent,
};

#[path = "quick_open_places.rs"]
mod places;

pub use places::open_places;

const LIMIT: usize = 50;
/// Main-thread time one step of reading the conversations may take, and the pause after it.
/// All at once in tests, where the pause between two steps only ends when the clock is moved.
const READ_BUDGET: Duration = if cfg!(test) { Duration::MAX } else { Duration::from_millis(1) };
const READ_PAUSE: Duration = Duration::from_millis(1);

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Target {
    File(String),
    Chat(String),
    /// A line of the file in front.
    Line(String),
    /// The id of a command.
    Command(String),
    /// Look for the query in past conversations instead.
    SearchChats,
    /// The name of a conversation above its hits, by its place in `found`. Can't be chosen.
    Heading(usize),
    /// A hit in it; without a message its title.
    Message(usize, Option<usize>),
    /// Lists the rest of its hits.
    More(usize),
    /// A symbol of the file in front.
    Symbol(usize),
    /// A symbol found in the folder.
    FolderSymbol(usize),
    /// One of the places that were given.
    Place(usize),
}

#[derive(Clone)]
pub(crate) struct Hit {
    pub(crate) target: Target,
    /// The path or the title.
    pub(crate) label: String,
    /// The matched characters of `label`.
    pub(crate) matched: Vec<usize>,
}

impl Hit {
    fn new(target: Target, label: impl Into<String>, matched: Vec<usize>) -> Self {
        Self { target, label: label.into(), matched }
    }

    fn file(path: &str, matched: Vec<usize>) -> Self {
        Self::new(Target::File(path.to_owned()), path, matched)
    }

    fn chat((key, title): &(String, String), matched: Vec<usize>) -> Self {
        Self::new(Target::Chat(key.clone()), title, matched)
    }

    pub(crate) fn can_choose(&self) -> bool {
        !matches!(self.target, Target::Heading(_))
    }
}

/// What the first character of the query asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Mode {
    /// Files and conversations by name, or a line.
    Names,
    Commands,
    Chats,
    /// Symbols of the file in front, and of the folder.
    Symbols,
    FolderSymbols,
}

/// The mode and the query without the character for it.
pub(crate) fn mode_of(query: &str) -> (Mode, &str) {
    if let Some(rest) = query.strip_prefix('>') {
        (Mode::Commands, rest.trim())
    } else if let Some(rest) = query.strip_prefix('#') {
        (Mode::Chats, rest.trim())
    } else if let Some(rest) = query.strip_prefix('@') {
        (Mode::Symbols, rest.trim())
    } else if let Some(rest) = query.strip_prefix('%') {
        (Mode::FolderSymbols, rest.trim())
    } else {
        (Mode::Names, query)
    }
}

/// `name:12` is the name and line 12; `:12` has no name.
pub(crate) fn parse(query: &str) -> (&str, Option<usize>) {
    if let Some((name, line)) = query.rsplit_once(':')
        && line.trim().chars().all(|c| c.is_ascii_digit())
    {
        return (name.trim(), line.trim().parse().ok().filter(|&line| line > 0));
    }
    (query.trim(), None)
}

/// The rows for a name. Without one: the open files, then the conversations.
fn find(name: &str, files: &[String], open: &[String], chats: &[(String, String)]) -> Vec<Hit> {
    if name.is_empty() {
        let open = open.iter().map(|path| Hit::file(path, Vec::new()));
        return open.chain(chats.iter().map(|chat| Hit::chat(chat, Vec::new()))).take(LIMIT).collect();
    }
    let texts = files.iter().map(String::as_str).chain(chats.iter().map(|(_, title)| title.as_str()));
    fuzzy::rank(name, texts, LIMIT)
        .into_iter()
        .map(|ranked| match files.get(ranked.index) {
            Some(path) => Hit::file(path, ranked.indices),
            None => Hit::chat(&chats[ranked.index - files.len()], ranked.indices),
        })
        .collect()
}

/// The rows of a search: each conversation with its hits below it. `open` holds those that list them all.
fn chat_rows(found: &Found, open: &HashSet<String>) -> Vec<Hit> {
    let groups = found.groups.iter().enumerate().flat_map(|(at, group)| {
        let all = open.contains(&group.chat.key);
        let hits = group.hits(all).into_iter().map(move |message| Hit::new(Target::Message(at, message), "", Vec::new()));
        let more = (!all && group.more() > 0).then(|| Hit::new(Target::More(at), format!("{}개 더", group.more()), Vec::new()));
        std::iter::once(Hit::new(Target::Heading(at), &*group.chat.title, Vec::new())).chain(hits).chain(more)
    });
    groups.collect()
}

/// The dialog that is open, or was.
struct Current(AnyWindowHandle, WeakEntity<QuickOpen>);

impl Global for Current {}

pub(crate) struct QuickOpen {
    frame: Entity<Frame>,
    code: Entity<Code>,
    folder: Option<String>,
    pub(crate) input: Entity<InputState>,
    files: Arc<Vec<String>>,
    /// The files are still being listed.
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    /// Key and title, the latest first.
    chats: Arc<Vec<(String, String)>>,
    open_files: Arc<Vec<String>>,
    pub(crate) hits: Vec<Hit>,
    pub(crate) selected: usize,
    pub(crate) line: Option<usize>,
    /// The commands among `hits`, in the same order.
    pub(crate) commands: Vec<Command>,
    /// What the messages among `hits` belong to.
    pub(crate) found: Found,
    /// The conversations that list all their hits.
    unfolded: HashSet<String>,
    index: Index,
    pub(crate) symbols: places::Symbols,
    /// Conversations are being read into `index`. Unlike a ranking it isn't dropped when more is typed.
    reading: Option<Task<()>>,
    /// The ranking for what is typed now; replacing it drops an older one's result.
    ranking: Option<Task<()>>,
    /// Enter came before the ranking did.
    chosen_early: bool,
    /// `None` once it is closed.
    dialog: Option<DialogId>,
    pub(crate) scroll: UniformListScrollHandle,
    _subscriptions: [Subscription; 3],
}

/// Opens the dialog, or closes it if it is open.
pub fn toggle(frame: &Entity<Frame>, window: &mut Window, cx: &mut App) {
    open(frame, "", window, cx);
}

/// Opens the dialog with `start` typed: `>`, `#`, `:`, `@`, `%` or nothing. If it is open it turns to that, or
/// closes if it shows that already.
pub fn open(frame: &Entity<Frame>, start: &'static str, window: &mut Window, cx: &mut App) {
    let frame = frame.clone();
    // This may run while the window's root is being updated.
    window.defer(cx, move |window, cx| {
        let open = cx
            .try_global::<Current>()
            .and_then(|current| (current.0 == window.window_handle()).then(|| current.1.upgrade()).flatten());
        match open.filter(|view| view.read(cx).dialog.is_some()) {
            Some(view) => view.update(cx, |view, cx| {
                let typed = view.input.read(cx).value();
                if mode_of(&typed).0 == mode_of(start).0 {
                    view.close(window, cx);
                } else {
                    view.set_query(start, window, cx);
                }
            }),
            None => show(frame, start, window, cx),
        }
    });
}

fn show(frame: Entity<Frame>, start: &str, window: &mut Window, cx: &mut App) {
    // Commands and past conversations need no folder.
    let nothing_to_find = mode_of(start).0 == Mode::Names && frame.read(cx).code.read(cx).folder().is_none();
    if window.has_active_dialog(cx) || nothing_to_find {
        return;
    }
    let view = cx.new(|cx| QuickOpen::new(frame, window, cx));
    cx.set_global(Current(window.window_handle(), view.downgrade()));
    let shown = view.clone();
    let dialog = window.open_dialog(cx, move |dialog, _, _| {
        let view = shown.clone();
        dialog
            .w(px(560.))
            .margin_top(px(56.))
            .p_0()
            .close_button(false)
            // Enter and Escape are the input's to hand on.
            .keyboard(false)
            .on_close({
                let view = view.clone();
                move |_, _, cx| view.update(cx, |view, cx| view.closed(cx))
            })
            .child(view)
    });
    view.update(cx, |view, cx| {
        view.dialog = Some(dialog);
        view.input.update(cx, |input, cx| input.focus(window, cx));
        if !start.is_empty() {
            view.set_query(start, window, cx);
        }
    });
}

impl QuickOpen {
    fn new(frame: Entity<Frame>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let code = frame.read(cx).code.clone();
        let folder = code.read(cx).folder().map(str::to_owned);
        let open_files = code.read(cx).docs().iter().filter(|open| open.doc.is_file());
        let open_files = open_files.map(|open| open.doc.path.clone()).collect();
        let store = frame.read(cx).store.clone();
        let state = &store.read(cx).state;
        let here = |s: &&baton_model::Session| !s.draft && Some(home(s, state)) == folder.as_deref();
        let mut sessions: Vec<_> = state.sessions.iter().filter(here).collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        let chats = sessions.iter().map(|s| (s.key.clone(), s.title.clone())).collect();

        let placeholder = "파일, 대화 검색 · > 명령 · :줄 번호 · @ 심볼 · # 대화 내용";
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscriptions = [
            cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.typed(window, cx),
                InputEvent::PressEnter { .. } => {
                    // Enter belongs to the input method while it is composing.
                    if input.update(cx, |input, cx| input.marked_text_range(window, cx).is_none()) {
                        this.choose(this.selected, window, cx);
                    }
                }
                _ => {}
            }),
            cx.subscribe(&store, |this, _, StoreEvent::Changed(changes), _| this.index.changed(changes)),
            cx.observe_global::<FileIcons>(|_, cx| cx.notify()),
        ];

        if let Some(folder) = &folder {
            let files = code.read(cx).work.list_files(folder);
            cx.spawn_in(window, async move |this, cx| {
                let files = files.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.loading = false;
                    match files {
                        Ok(files) => this.files = Arc::new(files),
                        Err(error) => this.error = Some(error.message),
                    }
                    if this.mode(cx) == Mode::Names && this.symbols.places.is_none() {
                        this.refresh(window, cx);
                    }
                });
            })
            .detach();
        }

        let mut this = Self {
            frame,
            code,
            loading: folder.is_some(),
            folder,
            input,
            files: Arc::default(),
            error: None,
            chats: Arc::new(chats),
            open_files: Arc::new(open_files),
            hits: Vec::new(),
            selected: 0,
            line: None,
            commands: Vec::new(),
            found: Found::default(),
            unfolded: HashSet::new(),
            index: Index::default(),
            symbols: places::Symbols::default(),
            reading: None,
            ranking: None,
            chosen_early: false,
            dialog: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.hits = find("", &[], &this.open_files, &this.chats);
        this
    }

    pub(crate) fn mode(&self, cx: &App) -> Mode {
        mode_of(&self.input.read(cx).value()).0
    }

    pub(crate) fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
        self.closed(cx);
    }

    fn closed(&mut self, cx: &mut Context<Self>) {
        (self.dialog, self.ranking, self.reading) = (None, None, None);
        // Copies of every conversation: freeing them takes a moment too.
        let read = (std::mem::take(&mut self.index), std::mem::take(&mut self.found));
        self.hits.retain(|hit| !matches!(hit.target, Target::Heading(_) | Target::Message(..) | Target::More(_)));
        cx.background_spawn(async move { drop(read) }).detach();
    }

    fn set_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.set_value(query.to_owned(), window, cx));
        self.typed(window, cx);
    }

    fn typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chosen_early = false;
        self.selected = 0;
        self.unfolded.clear();
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.refresh(window, cx);
    }

    /// Finds the rows for what is typed.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let typed = self.input.read(cx).value();
        let (mode, query) = mode_of(&typed);
        if mode != Mode::Names {
            self.line = None;
        }
        if let Some(places) = self.symbols.places.clone() {
            return self.find_places(&typed, &places);
        }
        match mode {
            Mode::Names => self.find_names(query, window, cx),
            Mode::Commands => {
                self.ranking = None;
                let found = commands::find(&self.frame, query, cx);
                let hit = |(command, matched): &(Command, Vec<usize>)| {
                    Hit::new(Target::Command(command.id.clone()), &*command.title, matched.clone())
                };
                self.set_hits(found.iter().map(hit).collect());
                self.commands = found.into_iter().map(|(command, _)| command).collect();
            }
            Mode::Chats => self.find_chats(query.to_owned(), window, cx),
            Mode::Symbols => self.find_file_symbols(query, window, cx),
            Mode::FolderSymbols => self.find_folder_symbols(query.to_owned(), window, cx),
        }
    }

    fn find_names(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (name, line) = parse(query);
        self.line = line;
        if name.is_empty() && line.is_some() {
            let front = self.code.read(cx).front().filter(|doc| doc.is_file());
            let hit = front.map(|doc| Hit::new(Target::Line(doc.path.clone()), &*doc.path, Vec::new()));
            self.selected = 0;
            self.ranking = None;
            return self.set_hits(hit.into_iter().collect());
        }
        let name = name.to_owned();
        let in_chats = (query.trim().chars().count() >= 2)
            .then(|| Hit::new(Target::SearchChats, format!("지난 대화에서 ‘{}’ 찾기 · #", query.trim()), Vec::new()));
        let (files, open, chats) = (self.files.clone(), self.open_files.clone(), self.chats.clone());
        self.ranking = Some(cx.spawn_in(window, async move |this, cx| {
            let mut hits = cx.background_spawn(async move { find(&name, &files, &open, &chats) }).await;
            hits.extend(in_chats);
            let _ = this.update_in(cx, |this, window, cx| this.ranked(hits, window, cx));
        }));
    }

    /// Searches the past conversations, after reading those that are new or changed. The rows of an
    /// older query stay until then.
    fn find_chats(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.ranking = None;
        if query.is_empty() {
            self.found = Found::default();
            self.set_hits(Vec::new());
        }
        let store = self.frame.read(cx).store.clone();
        if self.reading.is_some() {
            // It searches for what is typed by then.
            return;
        }
        if let Some(mut reading) = self.index.read(&store.read(cx).state) {
            self.reading = Some(cx.spawn_in(window, async move |this, cx| {
                loop {
                    let step = this.update(cx, |this, cx| reading.step(&store.read(cx).state, &mut this.index, READ_BUDGET));
                    match step {
                        Ok(true) => break,
                        Ok(false) => cx.background_executor().timer(READ_PAUSE).await,
                        Err(_) => return,
                    }
                }
                let read = cx.background_spawn(async move { chat_search::prepare(reading.finish()) }).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.index.add(read);
                    this.reading = None;
                    let typed = this.input.read(cx).value();
                    if let (Mode::Chats, query) = mode_of(&typed) {
                        // Without looking for changes again: a running conversation always has some.
                        this.search_chats(query.to_owned(), window, cx);
                    }
                });
            }));
            return;
        }
        self.search_chats(query, window, cx);
    }

    fn search_chats(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        if query.is_empty() {
            return;
        }
        let chats = self.index.list(&self.frame.read(cx).store.read(cx).state);
        // Dropped with the task, which ends a search that is already running.
        let waiting = Arc::new(());
        let wanted = Arc::downgrade(&waiting);
        self.ranking = Some(cx.spawn_in(window, async move |this, cx| {
            let search = async move {
                let wanted = || wanted.strong_count() > 0;
                chat_search::search(&chats, &query, chat_search::LIMIT, chat_search::PER_CHAT, wanted)
            };
            let found = cx.background_spawn(search).await;
            drop(waiting);
            let Some(found) = found else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                this.found = found;
                let rows = chat_rows(&this.found, &this.unfolded);
                this.ranked(rows, window, cx);
            });
        }));
    }

    fn ranked(&mut self, hits: Vec<Hit>, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.hits.get(self.selected).filter(|_| self.selected > 0).map(|hit| &hit.target);
        self.selected = selected.and_then(|target| hits.iter().position(|hit| hit.target == *target)).unwrap_or(0);
        self.ranking = None;
        self.set_hits(hits);
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
        if std::mem::take(&mut self.chosen_early) {
            self.choose(self.selected, window, cx);
        }
    }

    /// Shows these rows; the selection goes to the next one that can be chosen.
    fn set_hits(&mut self, hits: Vec<Hit>) {
        self.hits = hits;
        let can_choose = |&at: &usize| self.hits[at].can_choose();
        let next = (self.selected..self.hits.len()).chain(0..self.hits.len()).find(can_choose);
        self.selected = next.unwrap_or(0);
    }

    pub(crate) fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.hits.len();
        // Goes around at the ends.
        let next = (1..=count).map(|by| if down { self.selected + by } else { self.selected + count - by } % count);
        let Some(next) = next.into_iter().find(|&at| self.hits[at].can_choose()) else { return };
        self.selected = next;
        // The name of the conversation comes into view with its first hit.
        let named = next > 0 && !self.hits[next - 1].can_choose();
        self.scroll.scroll_to_item(if named && !down { next - 1 } else { next }, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Whether the rows are still those of an older query.
    pub(crate) fn is_searching(&self) -> bool {
        self.ranking.is_some() || self.reading.is_some()
    }

    pub(crate) fn choose(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let asking = self.mode(cx) == Mode::Symbols && self.is_asking();
        if asking || self.ranking.is_some() || (self.reading.is_some() && self.mode(cx) == Mode::Chats) {
            self.chosen_early = true;
            return;
        }
        let Some(hit) = self.hits.get(at).filter(|hit| hit.can_choose()).cloned() else { return };
        match hit.target {
            Target::SearchChats => {
                let query = format!("#{}", self.input.read(cx).value().trim());
                return self.set_query(&query, window, cx);
            }
            Target::More(group) => {
                self.unfolded.insert(self.found.groups[group].chat.key.clone());
                self.selected = at;
                self.set_hits(chat_rows(&self.found, &self.unfolded));
                return cx.notify();
            }
            _ => {}
        }
        let found = self.chosen_place(&hit.target, cx);
        let command = self.commands.iter().find(|command| hit.target == Target::Command(command.id.clone())).cloned();
        let message = match hit.target {
            Target::Message(group, message) => {
                let chat = &self.found.groups[group].chat;
                Some((chat.key.clone(), message.map(|at| chat.item_id(at).to_owned())))
            }
            _ => None,
        };
        // Closing gives the focus back, which must not come after what is opened takes it.
        self.close(window, cx);
        let frame = self.frame.clone();
        if let Some(command) = command {
            return window.defer(cx, move |window, cx| command.execute(&frame, window, cx));
        }
        if let Some((key, item)) = message {
            return frame.update(cx, |frame, cx| frame.open_at(&key, item, cx));
        }
        if self.code.read(cx).folder() != self.folder.as_deref() {
            return;
        }
        if let Some((path, place)) = found {
            return self.code.update(cx, |code, cx| code.open(Doc::file(path), place, cx));
        }
        let place = self.line.map(|line| Place { line, column: 1 });
        match hit.target {
            Target::Chat(key) => frame.update(cx, |frame, cx| frame.open(&key, cx)),
            Target::File(path) | Target::Line(path) => {
                self.code.update(cx, |code, cx| code.open(Doc::file(path), place, cx));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "quick_open_tests.rs"]
mod tests;
