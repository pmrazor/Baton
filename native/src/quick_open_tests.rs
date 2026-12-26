//! The dialog in a test window.

use super::*;
use crate::{
    code::{CodeEvent, tests::TempFolder},
    shell_demo::{chunk, session},
    shell_saved::Saved,
    store::Store,
};
use baton_bridge::Work;
use baton_model::{Action, AppState, ChatItem};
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

    fn view_if_open(&mut self) -> Option<Entity<QuickOpen>> {
        self.cx.update(|_, cx| cx.global::<Current>().1.upgrade())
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

impl Opened<'_> {
    /// Opens the box with this typed, and types more.
    fn ask(&mut self, start: &'static str, more: &str) {
        let frame = self.frame.clone();
        self.cx.update(|window, cx| super::open(&frame, start, window, cx));
        self.cx.run_until_parked();
        self.cx.simulate_input(more);
        self.cx.run_until_parked();
    }

    fn typed(&mut self) -> String {
        let view = self.view();
        view.read_with(self.cx, |view, cx| view.input.read(cx).value().to_string())
    }

    fn targets(&mut self) -> Vec<Target> {
        let view = self.view();
        view.read_with(self.cx, |view, _| view.hits.iter().map(|hit| hit.target.clone()).collect())
    }

    fn commands(&mut self) -> Vec<String> {
        let id = |target| match target {
            Target::Command(id) => id,
            other => panic!("{other:?} among the commands"),
        };
        self.targets().into_iter().map(id).collect()
    }

    fn press(&mut self, key: &str) {
        self.cx.simulate_keystrokes(key);
        self.cx.run_until_parked();
    }

    fn change(&mut self, change: impl FnOnce(&mut AppState)) {
        let store = self.frame.read_with(self.cx, |frame, _| frame.store.clone());
        store.update(self.cx, |store, cx| {
            change(&mut store.state);
            cx.notify();
        });
        self.cx.run_until_parked();
    }
}

fn said(id: &str, text: &str) -> ChatItem {
    ChatItem::Assistant { id: id.into(), text: text.into(), extra: Default::default() }
}

#[test]
fn the_first_character_chooses_the_mode() {
    assert_eq!(mode_of("> 새 대화 "), (Mode::Commands, "새 대화"));
    assert_eq!(mode_of("#"), (Mode::Chats, ""));
    assert_eq!(mode_of("a#b"), (Mode::Names, "a#b"));
    assert_eq!(mode_of(":3"), (Mode::Names, ":3"));
}

#[gpui::test]
fn commands_are_filtered_and_those_used_last_come_first(cx: &mut TestAppContext) {
    let folder = TempFolder::new("palette", &[("a.txt", "a")]);
    let mut window = open(&folder, cx);
    window.ask(">", "");
    let commands = window.commands();
    assert_eq!(&commands[..2], ["chat.new", "chat.search"], "nothing used yet: in their own order");
    for hidden in ["session.cancel", "editor.save", "editor.toggleBlame", "tab.code", "nav.back"] {
        assert!(!commands.iter().any(|id| id == hidden), "{hidden} can't run now");
    }
    // Found by its title, and by a word that isn't shown.
    window.cx.simulate_input("사이드바 토글");
    window.cx.run_until_parked();
    assert_eq!(window.commands()[0], "view.toggleSidebar");
    window.press("escape");
    window.ask(">", "grep");
    assert_eq!(window.commands()[0], "view.search");
    window.press("escape");
    window.ask(">", "없는 명령");
    assert!(window.commands().is_empty());
    window.press("enter");
    assert!(window.shown(), "there is nothing to run");
    window.press("escape");

    for (words, id) in [("사이드바 토글", "view.toggleSidebar"), ("하단 패널 토글", "view.togglePanel")] {
        window.ask(">", words);
        assert_eq!(window.commands()[0], id);
        window.press("enter");
        assert!(!window.shown());
    }
    assert!(window.frame.read_with(window.cx, |frame, _| frame.side.is_some() && frame.panel_open));
    window.ask(">", "");
    assert_eq!(&window.commands()[..3], ["view.togglePanel", "view.toggleSidebar", "chat.new"]);
}

#[gpui::test]
fn a_command_appears_once_it_can_run(cx: &mut TestAppContext) {
    let folder = TempFolder::new("palette-enabled", &[("a.txt", "a"), ("b.txt", "b")]);
    let mut window = open(&folder, cx);
    for path in ["a.txt", "b.txt"] {
        window.code.update(window.cx, |code, cx| code.open(Doc::file(path), None, cx));
    }
    window.code.update(window.cx, |code, cx| code.open(Doc::file("a.txt"), None, cx));
    window.change(|state| {
        state.apply(Action::WorkspaceAdd { path: "/다른 곳/website".into() });
        state.apply(Action::WorkspaceSelect { path: folder.path().into() });
        state.apply(Action::Busy { key: "claude:1".into(), busy: true });
        state.apply(Action::Activate { key: Some("claude:1".into()) });
    });
    window.ask(">", "");
    let commands = window.commands();
    for shown in ["session.cancel", "editor.save", "editor.toggleBlame", "tab.code", "workspace.open:/다른 곳/website"] {
        assert!(commands.iter().any(|id| id == shown), "{shown} is missing: {commands:?}");
    }
    assert!(!commands.contains(&format!("workspace.open:{}", folder.path())), "it is selected already");
    assert!(!commands.iter().any(|id| id == "mode.agent"), "not while the agent works");

    // It ends before the command is chosen: nothing is run or remembered.
    window.cx.simulate_input("현재 응답 중단");
    window.cx.run_until_parked();
    assert_eq!(window.commands()[0], "session.cancel");
    window.change(|state| drop(state.apply(Action::Busy { key: "claude:1".into(), busy: false })));
    window.press("enter");
    window.ask(">", "");
    assert_ne!(window.commands()[0], "session.cancel");
    assert!(window.commands().iter().any(|id| id == "mode.agent"));
    window.press("escape");

    // Back to the document that was in front, not to the last tab.
    for (words, front) in [("대화 탭으로", None), ("코드 탭으로", Some(Doc::file("a.txt")))] {
        window.ask(">", words);
        window.press("enter");
        assert_eq!(window.front(), front);
    }
    window.ask(">", "website");
    window.press("enter");
    let selected = window.frame.read_with(window.cx, |frame, cx| frame.store.read(cx).state.workspace.clone());
    assert_eq!(selected.as_deref(), Some("/다른 곳/website"));
}

#[gpui::test]
fn a_command_may_open_a_dialog_or_the_box_again(cx: &mut TestAppContext) {
    let folder = TempFolder::new("palette-dialogs", &[("a.txt", "a")]);
    let mut window = open(&folder, cx);
    window.ask(">", "지난 대화 검색");
    window.press("enter");
    assert!(window.shown());
    assert_eq!(window.typed(), "#");
    window.press("escape");
    window.ask(">", "알림 설정");
    window.press("enter");
    assert!(window.shown());
    let view = window.view_if_open();
    assert!(view.is_none_or(|view| view.read_with(window.cx, |view, _| view.dialog.is_none())), "the settings are open");
}

#[gpui::test]
fn each_shortcut_turns_the_open_box_to_its_mode(cx: &mut TestAppContext) {
    let folder = TempFolder::new("palette-modes", &[("a.txt", "a")]);
    let mut window = open(&folder, cx);
    for start in [">", "#", ""] {
        window.ask(start, "");
        assert_eq!(window.typed(), start);
    }
    window.ask("", "");
    assert!(!window.shown());
}

#[gpui::test]
fn commands_need_no_folder(cx: &mut TestAppContext) {
    let folder = TempFolder::new("palette-no-folder", &[]);
    let mut window = open(&folder, cx);
    window.change(|state| state.workspace = None);
    window.frame.update(window.cx, |frame, cx| frame.code.update(cx, |code, cx| code.set_folder(None, cx)));
    window.ask("", "");
    assert!(!window.shown());
    window.ask(">", "폴더 열기");
    assert_eq!(window.commands()[0], "workspace.add");
    assert!(!window.commands().iter().any(|id| id == "view.files"));
}

#[gpui::test]
fn past_messages_are_listed_below_their_conversation(cx: &mut TestAppContext) {
    let folder = TempFolder::new("chat-search", &[("needle.txt", "")]);
    let mut window = open(&folder, cx);
    window.change(|state| {
        state.sessions[0].items = (0..7).map(|i| said(&format!("m{i}"), &format!("needle {i}"))).collect();
        state.sessions[1].title = "Needle 이야기".into();
    });
    // From a name to the messages.
    window.ask("", "needle");
    assert_eq!(window.targets(), [Target::File("needle.txt".into()), Target::SearchChats]);
    window.press("down enter");
    assert_eq!(window.typed(), "#needle");
    let message = |at| Target::Message(1, Some(at));
    let mut rows = vec![Target::Heading(0), Target::Message(0, None), Target::Heading(1)];
    rows.extend((0..5).map(message));
    let folded = [&rows[..], &[Target::More(1)]].concat();
    assert_eq!(window.targets(), folded);

    // The names of the conversations are passed over, and the last row lists the rest.
    let view = window.view();
    let selected = |window: &mut Opened| view.read_with(window.cx, |view, _| view.selected);
    assert_eq!(selected(&mut window), 1);
    window.press("down");
    assert_eq!(selected(&mut window), 3);
    window.press("up up");
    assert_eq!(selected(&mut window), 8);
    window.press("enter");
    rows.extend((5..7).map(message));
    assert_eq!(window.targets(), rows);
    assert_eq!(selected(&mut window), 8);
    assert!(window.shown());

    // The conversation of another folder.
    window.press("down down");
    assert_eq!(selected(&mut window), 1);
    window.press("enter");
    assert!(!window.shown());
    let active = window.frame.read_with(window.cx, |f, cx| f.store.read(cx).state.active_key.clone());
    assert_eq!(active.as_deref(), Some("claude:2"));
}

#[gpui::test]
fn a_newer_query_drops_the_older_one(cx: &mut TestAppContext) {
    let folder = TempFolder::new("chat-search-stale", &[]);
    let mut window = open(&folder, cx);
    window.change(|state| state.sessions[0].items = vec![said("a", "alpha"), said("b", "beta"), said("ab", "alpha beta")]);
    window.ask("#", "");
    let view = window.view();
    let set = |window: &mut Opened, query: &str| {
        view.update_in(window.cx, |view, window, cx| view.set_query(query, window, cx));
    };
    // Both while the conversations are still being read, and afterwards.
    for _ in 0..2 {
        set(&mut window, "#alpha");
        set(&mut window, "#beta");
        window.cx.run_until_parked();
        view.read_with(window.cx, |view, _| {
            assert_eq!(view.found.terms, ["beta"]);
            assert_eq!(view.found.groups[0].messages, [1, 2]);
            assert!(!view.is_searching());
        });
    }
    // Enter right after typing waits for the rows of what is typed.
    set(&mut window, "#alpha beta");
    view.update_in(window.cx, |view, window, cx| view.choose(view.selected, window, cx));
    assert!(window.shown());
    window.cx.run_until_parked();
    assert!(!window.shown());
    assert!(window.view_if_open().is_none_or(|view| view.read_with(window.cx, |view, _| view.found.groups.is_empty())));
}

#[gpui::test]
fn a_message_that_arrives_while_the_box_is_open_is_found(cx: &mut TestAppContext) {
    let folder = TempFolder::new("chat-search-live", &[]);
    let mut window = open(&folder, cx);
    window.ask("#", "needle");
    assert!(window.targets().is_empty());
    let store = window.frame.read_with(window.cx, |frame, _| frame.store.clone());
    store.update(window.cx, |store, cx| {
        let action = chunk(&store.state.sessions[0].clone(), "a needle");
        store.apply(action, cx);
    });
    window.cx.run_until_parked();
    window.press("backspace");
    assert_eq!(window.targets(), [Target::Heading(0), Target::Message(0, Some(0))]);
}

mod language_servers {
    use baton_bridge::lsp::{DocumentSymbol, WorkspaceSymbol, types::SymbolKind};
    use gpui_component::input::Rope;

    use super::{test, *};
    use crate::{
        code_lsp::{FoundPlace, PlaceList},
        lsp::{
            NO_SERVER,
            tests::{install, range},
        },
    };

    fn symbol(name: &str, line: u32, children: Vec<DocumentSymbol>) -> DocumentSymbol {
        DocumentSymbol {
            name: name.into(),
            detail: None,
            kind: SymbolKind::STRUCT,
            deprecated: false,
            range: range((line, 0), (line, 9)),
            selection_range: range((line, 3), (line, 5)),
            children,
        }
    }

    fn shown_as(window: &mut Opened, start: &'static str) -> Entity<QuickOpen> {
        let frame = window.frame.clone();
        window.cx.update(|w, cx| super::super::open(&frame, start, w, cx));
        window.cx.run_until_parked();
        window.view()
    }

    fn labels(view: &Entity<QuickOpen>, cx: &mut VisualTestContext) -> (Vec<String>, usize) {
        view.read_with(cx, |view, _| (view.hits.iter().map(|hit| hit.label.clone()).collect(), view.selected))
    }

    fn message(view: &Entity<QuickOpen>, cx: &mut VisualTestContext) -> Option<String> {
        view.read_with(cx, |view, _| view.symbols.message.clone())
    }

    /// Where the editor was sent.
    fn places(window: &mut Opened) -> Rc<RefCell<Vec<(String, Place)>>> {
        let went = Rc::new(RefCell::new(Vec::new()));
        let seen = went.clone();
        window.cx.update(|_, cx| {
            cx.subscribe(&window.code, move |_, event: &CodeEvent, _| {
                if let CodeEvent::Goto { doc, place, .. } = event {
                    seen.borrow_mut().push((doc.path.clone(), *place));
                }
            })
            .detach();
        });
        went
    }

    #[gpui::test]
    fn at_lists_the_symbols_of_the_file(cx: &mut TestAppContext) {
        let folder = TempFolder::new("quick-symbols", &[("a.rs", "a\nb\nc"), ("notes.md", "n")]);
        let (lsp, fake) = install(cx);
        fake.symbols.set(vec![symbol("Store", 0, vec![symbol("open", 1, vec![]), symbol("close", 2, vec![])]), symbol("other", 3, vec![])]);
        let mut window = open(&folder, cx);
        let went = places(&mut window);

        window.code.update(window.cx, |code, cx| code.open(Doc::file("notes.md"), None, cx));
        let view = shown_as(&mut window, "@");
        assert_eq!(message(&view, window.cx).as_deref(), Some(NO_SERVER));
        window.cx.simulate_keystrokes("escape");

        window.code.update(window.cx, |code, cx| code.open(Doc::file("a.rs"), None, cx));
        lsp.update(window.cx, |lsp, cx| lsp.open(folder.path(), "a.rs", Rope::from("a"), cx));
        let view = shown_as(&mut window, "@");
        assert_eq!(labels(&view, window.cx), (["Store", "open", "close", "other"].map(String::from).to_vec(), 0));
        window.cx.simulate_input("clo");
        window.cx.run_until_parked();
        assert_eq!(labels(&view, window.cx), (["Store", "close"].map(String::from).to_vec(), 1));
        let asked = fake.take().iter().filter(|call| call.starts_with("symbols")).count();
        assert_eq!(asked, 1, "typing only filters");
        window.cx.simulate_keystrokes("enter");
        window.cx.run_until_parked();
        assert!(!window.shown());
        assert_eq!(*went.borrow(), [("a.rs".to_owned(), Place { line: 3, column: 4 })]);
    }

    #[gpui::test]
    fn percent_searches_the_folder_after_a_pause(cx: &mut TestAppContext) {
        let folder = TempFolder::new("quick-folder-symbols", &[("src/a.rs", "a\nb\nc")]);
        let (_, fake) = install(cx);
        let found = |name: &str, inside: bool| WorkspaceSymbol {
            name: name.into(),
            container_name: Some("crate".into()),
            kind: SymbolKind::FUNCTION,
            deprecated: false,
            path: "/x".into(),
            relative_path: inside.then(|| "src/a.rs".to_owned()),
            range: Some(range((1, 0), (1, 1))),
        };
        fake.folder_symbols.set(vec![found("reopen", true), found("open", true), found("open_std", false)]);
        let mut window = open(&folder, cx);
        let went = places(&mut window);
        let view = shown_as(&mut window, "%");
        assert!(message(&view, window.cx).is_some());
        window.cx.simulate_input("op");
        window.cx.simulate_input("en");
        window.cx.run_until_parked();
        assert!(!fake.take().iter().any(|call| call.starts_with("find")), "still typing");
        window.cx.executor().advance_clock(Duration::from_millis(300));
        window.cx.run_until_parked();
        assert_eq!(fake.take(), ["find open"]);
        assert_eq!(labels(&view, window.cx).0, ["open", "reopen"]);
        window.cx.simulate_keystrokes("enter");
        window.cx.run_until_parked();
        assert_eq!(*went.borrow(), [("src/a.rs".to_owned(), Place { line: 2, column: 1 })]);
    }

    #[gpui::test]
    fn given_places_are_filtered_and_opened(cx: &mut TestAppContext) {
        let folder = TempFolder::new("quick-places", &[("a.rs", "a\nb\nc")]);
        let mut window = open(&folder, cx);
        let went = places(&mut window);
        let place = |line, text: &str| FoundPlace { path: "a.rs".into(), place: Place { line, column: 1 }, text: text.into() };
        let list = PlaceList { title: "참조 2곳".into(), places: vec![place(1, "let a"), place(3, "call(c)")] };
        let frame = window.frame.clone();
        window.cx.update(|w, cx| open_places(&frame, Rc::new(list), w, cx));
        window.cx.run_until_parked();
        let view = window.view();
        assert_eq!(view.read_with(window.cx, |view, _| view.hits.len()), 2);
        assert!(window.cx.debug_bounds("quick-open-row-1").is_some());
        window.cx.simulate_input("call");
        window.cx.run_until_parked();
        assert_eq!(view.read_with(window.cx, |view, _| view.hits.len()), 1);
        window.cx.simulate_keystrokes("enter");
        window.cx.run_until_parked();
        assert_eq!(*went.borrow(), [("a.rs".to_owned(), Place { line: 3, column: 1 })]);
    }
}
