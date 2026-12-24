//! The dialog that opens a file or a conversation of the folder by name, or goes to a line.

use std::{ops::Range, sync::Arc};

use gpui::{prelude::*, *};
use gpui_component::{
    Icon, WindowExt as _,
    dialog::DialogId,
    input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp},
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, Doc, Place},
    fuzzy,
    shell_frame::Frame,
    shell_tabs::home,
    theme::{Tokens, tokens},
};

const LIMIT: usize = 50;
const ROW_HEIGHT: Pixels = px(26.);
const SHOWN_ROWS: usize = 12;

#[derive(Clone, Debug, PartialEq)]
enum Target {
    File(String),
    Chat(String),
    /// A line of the file in front.
    Line(String),
}

#[derive(Clone)]
struct Hit {
    target: Target,
    /// The path or the title.
    label: String,
    /// The matched characters of `label`.
    matched: Vec<usize>,
}

impl Hit {
    fn file(path: &str, matched: Vec<usize>) -> Self {
        Self { target: Target::File(path.to_owned()), label: path.to_owned(), matched }
    }

    fn chat((key, title): &(String, String), matched: Vec<usize>) -> Self {
        Self { target: Target::Chat(key.clone()), label: title.clone(), matched }
    }
}

/// `name:12` is the name and line 12; `:12` has no name.
fn parse(query: &str) -> (&str, Option<usize>) {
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

/// The dialog that is open, or was.
struct Current(AnyWindowHandle, WeakEntity<QuickOpen>);

impl Global for Current {}

struct QuickOpen {
    frame: Entity<Frame>,
    code: Entity<Code>,
    folder: String,
    input: Entity<InputState>,
    files: Arc<Vec<String>>,
    /// The files are still being listed.
    loading: bool,
    error: Option<String>,
    /// Key and title, the latest first.
    chats: Arc<Vec<(String, String)>>,
    open_files: Arc<Vec<String>>,
    hits: Vec<Hit>,
    selected: usize,
    line: Option<usize>,
    /// The ranking for what is typed now; replacing it drops an older one's result.
    ranking: Option<Task<()>>,
    /// Enter came before the ranking did.
    chosen_early: bool,
    /// `None` once it is closed.
    dialog: Option<DialogId>,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

/// Opens the dialog, or closes it if it is open.
pub fn toggle(frame: &Entity<Frame>, window: &mut Window, cx: &mut App) {
    let frame = frame.clone();
    // This may run while the window's root is being updated.
    window.defer(cx, move |window, cx| {
        let open = cx
            .try_global::<Current>()
            .and_then(|current| (current.0 == window.window_handle()).then(|| current.1.upgrade()).flatten());
        match open.filter(|view| view.read(cx).dialog.is_some()) {
            Some(view) => view.update(cx, |view, cx| view.close(window, cx)),
            None => show(frame, window, cx),
        }
    });
}

fn show(frame: Entity<Frame>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) || frame.read(cx).code.read(cx).folder().is_none() {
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
                move |_, _, cx| view.update(cx, |view, _| view.dialog = None)
            })
            .child(view)
    });
    view.update(cx, |view, cx| {
        view.dialog = Some(dialog);
        view.input.update(cx, |input, cx| input.focus(window, cx));
    });
}

impl QuickOpen {
    fn new(frame: Entity<Frame>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let code = frame.read(cx).code.clone();
        let folder = code.read(cx).folder().unwrap_or_default().to_owned();
        let open_files = code.read(cx).docs().iter().filter(|open| open.doc.is_file());
        let open_files = open_files.map(|open| open.doc.path.clone()).collect();
        let state = &frame.read(cx).store.read(cx).state;
        let mut sessions: Vec<_> = state.sessions.iter().filter(|s| !s.draft && home(s, state) == folder).collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        let chats = sessions.iter().map(|s| (s.key.clone(), s.title.clone())).collect();

        let input = cx.new(|cx| InputState::new(window, cx).placeholder("파일이나 대화 이름, :줄 번호"));
        let subscription = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.chosen_early = false;
                this.selected = 0;
                this.refresh(window, cx);
            }
            InputEvent::PressEnter { .. } => {
                // Enter belongs to the input method while it is composing.
                if input.update(cx, |input, cx| input.marked_text_range(window, cx).is_none()) {
                    this.choose(this.selected, window, cx);
                }
            }
            _ => {}
        });

        let files = code.read(cx).work.list_files(&folder);
        cx.spawn_in(window, async move |this, cx| {
            let files = files.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.loading = false;
                match files {
                    Ok(files) => this.files = Arc::new(files),
                    Err(error) => this.error = Some(error.message),
                }
                this.refresh(window, cx);
            });
        })
        .detach();

        let mut this = Self {
            frame,
            code,
            folder,
            input,
            files: Arc::default(),
            loading: true,
            error: None,
            chats: Arc::new(chats),
            open_files: Arc::new(open_files),
            hits: Vec::new(),
            selected: 0,
            line: None,
            ranking: None,
            chosen_early: false,
            dialog: None,
            scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        };
        this.hits = find("", &[], &this.open_files, &this.chats);
        this
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ranking = None;
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value();
        let (name, line) = parse(&query);
        self.line = line;
        cx.notify();
        if name.is_empty() && line.is_some() {
            let front = self.code.read(cx).front().filter(|doc| doc.is_file());
            self.hits = front
                .map(|doc| Hit { target: Target::Line(doc.path.clone()), label: doc.path.clone(), matched: Vec::new() })
                .into_iter()
                .collect();
            self.selected = 0;
            self.ranking = None;
            return;
        }
        let name = name.to_owned();
        let (files, open, chats) = (self.files.clone(), self.open_files.clone(), self.chats.clone());
        self.ranking = Some(cx.spawn_in(window, async move |this, cx| {
            let hits = cx.background_spawn(async move { find(&name, &files, &open, &chats) }).await;
            let _ = this.update_in(cx, |this, window, cx| this.ranked(hits, window, cx));
        }));
    }

    fn ranked(&mut self, hits: Vec<Hit>, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.hits.get(self.selected).filter(|_| self.selected > 0).map(|hit| &hit.target);
        self.selected = selected.and_then(|target| hits.iter().position(|hit| hit.target == *target)).unwrap_or(0);
        self.hits = hits;
        self.ranking = None;
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
        if std::mem::take(&mut self.chosen_early) {
            self.choose(self.selected, window, cx);
        }
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(last) = self.hits.len().checked_sub(1) else { return };
        // Goes around at the ends.
        self.selected = match self.selected {
            at if down && at >= last => 0,
            at if down => at + 1,
            0 => last,
            at => at - 1,
        };
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn choose(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.ranking.is_some() {
            // The rows are still those of an older query.
            self.chosen_early = true;
            return;
        }
        let Some(hit) = self.hits.get(at).cloned() else { return };
        // Closing gives the focus back, which must not come after what is opened takes it.
        self.close(window, cx);
        if self.code.read(cx).folder() != Some(self.folder.as_str()) {
            return;
        }
        let place = self.line.map(|line| Place { line, column: 1 });
        match hit.target {
            Target::Chat(key) => self.frame.update(cx, |frame, cx| frame.open(&key, cx)),
            Target::File(path) | Target::Line(path) => {
                self.code.update(cx, |code, cx| code.open(Doc::file(path), place, cx));
            }
        }
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let t = tokens(cx);
        let hit = self.hits.get(at)?;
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
            .cursor_pointer()
            .when(self.selected == at, |d| d.bg(t.accent_soft))
            .when(self.selected != at, |d| d.hover(|d| d.bg(t.hover)))
            .on_click(cx.listener(move |this, _, window, cx| this.choose(at, window, cx)));
        let icon = |name| Icon::new(name).size(px(13.)).text_color(t.muted);
        Some(match &hit.target {
            Target::Chat(_) => row
                .child(icon(IconName::MessageSquare))
                .child(div().min_w_0().truncate().child(highlighted(&hit.label, &hit.matched, &t))),
            Target::File(_) | Target::Line(_) => {
                let (name, in_name, dir, in_dir) = fuzzy::split_path(&hit.label, &hit.matched);
                let name = match (&hit.target, self.line) {
                    (Target::Line(_), Some(line)) => div().flex_none().child(format!("{line}번째 줄로 이동 · {name}")),
                    _ => div().flex_none().child(highlighted(name, &in_name, &t)),
                };
                let folder = div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(t.muted);
                row.child(icon(IconName::File)).child(name).child(folder.child(highlighted(dir, &in_dir, &t)))
            }
        })
    }

    /// What is said instead of, or below, the rows.
    fn note(&self, cx: &App) -> Option<String> {
        if let Some(error) = &self.error {
            return Some(error.clone());
        }
        let query = self.input.read(cx).value();
        if parse(&query).0.is_empty() && self.line.is_some() {
            return self.hits.is_empty().then(|| "앞에 열어 둔 파일이 없어요.".into());
        }
        if self.loading {
            return Some("파일을 불러오는 중…".into());
        }
        (self.hits.is_empty() && self.ranking.is_none()).then(|| "찾는 항목이 없어요.".into())
    }
}

fn highlighted(text: &str, matched: &[usize], t: &Tokens) -> StyledText {
    let style =
        HighlightStyle { color: Some(t.accent.into()), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    let ranges = fuzzy::byte_ranges(text, matched);
    StyledText::new(text.to_owned()).with_highlights(ranges.into_iter().map(|range| (range, style)))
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
            .text_size(px(13.))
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
            .child(Input::new(&self.input))
            .child(list)
            .when_some(self.note(cx), |d, note| {
                d.child(div().px(px(10.)).py(px(4.)).text_size(px(12.)).text_color(t.muted).child(note))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        code::{CodeEvent, tests::TempFolder},
        shell_demo::session,
        shell_saved::Saved,
        store::Store,
    };
    use baton_bridge::Work;
    use baton_model::{Action, AppState};
    use gpui_component::Root;
    use std::{cell::RefCell, prelude::v1::test, rc::Rc};

    #[test]
    fn a_query_may_end_in_a_line() {
        assert_eq!(parse("name:12"), ("name", Some(12)));
        assert_eq!(parse(" src/a.rs : 3 "), ("src/a.rs", Some(3)));
        assert_eq!(parse(":7"), ("", Some(7)));
        assert_eq!(parse("name:"), ("name", None));
        assert_eq!(parse("name:0"), ("name", None));
        assert_eq!(parse("a:b"), ("a:b", None));
    }

    #[test]
    fn files_and_conversations_are_ranked_together() {
        let files = ["docs/plan.md".to_owned(), "src/main.rs".to_owned()];
        let chats = [("claude:1".to_owned(), "main 고치기".to_owned())];
        let targets = |hits: Vec<Hit>| hits.into_iter().map(|hit| hit.target).collect::<Vec<_>>();
        let found = targets(find("main", &files, &[], &chats));
        assert_eq!(found.len(), 2);
        assert!(found.contains(&Target::Chat("claude:1".into())));
        let open = ["src/main.rs".to_owned()];
        let empty = targets(find("", &files, &open, &chats));
        assert_eq!(empty, [Target::File("src/main.rs".into()), Target::Chat("claude:1".into())]);
    }

    struct Opened<'a> {
        frame: Entity<Frame>,
        code: Entity<Code>,
        cx: &'a mut VisualTestContext,
    }

    fn open<'a>(folder: &TempFolder, cx: &'a mut TestAppContext) -> Opened<'a> {
        cx.update(gpui_component::init);
        let mut state = AppState::new();
        state.apply(Action::WorkspaceAdd { path: folder.path().into() });
        state.sessions.push(session("claude:1", folder.path(), 1));
        state.sessions.push(session("claude:2", "/elsewhere", 2));
        let store = cx.new(|_| Store::offline(state));
        let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
        let code = frame.read_with(cx, |frame, _| frame.code.clone());
        code.update(cx, |code, _| code.work = Work::inline());
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx.run_until_parked();
        Opened { frame, code, cx }
    }

    impl Opened<'_> {
        fn toggle(&mut self) {
            let frame = self.frame.clone();
            self.cx.update(|window, cx| toggle(&frame, window, cx));
            self.cx.run_until_parked();
        }

        fn view(&mut self) -> Entity<QuickOpen> {
            self.cx.update(|_, cx| cx.global::<Current>().1.upgrade().expect("the dialog is open"))
        }

        fn shown(&mut self) -> bool {
            self.cx.update(|window, cx| window.has_active_dialog(cx))
        }

        fn front(&mut self) -> Option<Doc> {
            self.code.read_with(self.cx, |code, _| code.front().cloned())
        }
    }

    #[gpui::test]
    fn opens_a_file_at_a_line_and_a_conversation(cx: &mut TestAppContext) {
        let folder = TempFolder::new("quick-open", &[("src/main.rs", "a\nb\nc"), ("notes.md", "n")]);
        let mut window = open(&folder, cx);
        let went = Rc::new(RefCell::new(Vec::new()));
        let seen = went.clone();
        window.cx.update(|_, cx| {
            cx.subscribe(&window.code, move |_, event: &CodeEvent, _| {
                if let CodeEvent::Goto { place, .. } = event {
                    seen.borrow_mut().push(*place);
                }
            })
            .detach();
        });

        window.toggle();
        let view = window.view();
        let targets = view.read_with(window.cx, |v, _| v.hits.iter().map(|h| h.target.clone()).collect::<Vec<_>>());
        assert_eq!(targets, [Target::Chat("claude:1".into())], "only this folder's conversations");
        window.cx.simulate_input("main:2");
        window.cx.run_until_parked();
        window.cx.simulate_keystrokes("enter");
        window.cx.run_until_parked();
        assert!(!window.shown());
        assert_eq!(window.front(), Some(Doc::file("src/main.rs")));
        assert_eq!(*went.borrow(), [Place { line: 2, column: 1 }]);

        // A line of the file in front.
        window.toggle();
        window.cx.simulate_input(":3");
        window.cx.run_until_parked();
        window.cx.simulate_keystrokes("enter");
        window.cx.run_until_parked();
        assert_eq!(went.borrow().last(), Some(&Place { line: 3, column: 1 }));

        window.toggle();
        window.cx.simulate_input("대화");
        window.cx.run_until_parked();
        let row = window.cx.debug_bounds("quick-open-row-0").expect("the conversation is drawn").center();
        window.cx.simulate_click(row, Modifiers::default());
        window.cx.run_until_parked();
        assert!(!window.shown());
        let active = window.frame.read_with(window.cx, |f, cx| f.store.read(cx).state.active_key.clone());
        assert_eq!(active.as_deref(), Some("claude:1"));
    }

    #[gpui::test]
    fn toggling_again_or_escape_closes_it(cx: &mut TestAppContext) {
        let folder = TempFolder::new("quick-toggle", &[("a.txt", "")]);
        let mut window = open(&folder, cx);
        window.toggle();
        assert!(window.shown());
        window.toggle();
        assert!(!window.shown());
        window.toggle();
        window.cx.simulate_keystrokes("escape");
        window.cx.run_until_parked();
        assert!(!window.shown());
        window.toggle();
        assert!(window.shown(), "it opens again");
    }
}
