use std::{path::PathBuf, prelude::v1::test};

use baton_bridge::lsp::{
    FileEdits, ServerState,
    types::{CompletionList, Diagnostic, Documentation, TextEdit},
};
use gpui_component::Root;

use super::super::tests::{Window, mount};
use super::*;
use crate::{
    code::tests::{TempFolder, code_on},
    lsp::{
        CHANGE_DELAY,
        tests::{FakeLsp, install, problem, range, status, tell},
    },
};

struct Setup<'a> {
    w: Window<'a>,
    lsp: Entity<Lsp>,
    fake: Rc<FakeLsp>,
    said: Rc<RefCell<Vec<CodeEvent>>>,
    folder: String,
}

/// An editor on the folder with `path` open and the servers told about it.
fn setup<'a>(folder: &TempFolder, path: &str, cx: &'a mut TestAppContext) -> Setup<'a> {
    let (lsp, fake) = install(cx);
    let mut w = mount(folder, cx);
    let said = Rc::new(RefCell::new(Vec::new()));
    let (heard, code) = (said.clone(), w.code.clone());
    w.cx.update(|_, cx| cx.subscribe(&code, move |_, event: &CodeEvent, _| heard.borrow_mut().push(event.clone())).detach());
    w.open(Doc::file(path), None);
    Setup { w, lsp, fake, said, folder: folder.path().to_owned() }
}

impl Setup<'_> {
    fn tell(&mut self, path: &str, items: Vec<Diagnostic>) {
        tell(&self.lsp, &self.folder, path, items, self.w.cx);
    }

    fn keys(&mut self, keys: &str) {
        self.w.cx.simulate_keystrokes(keys);
        self.w.cx.run_until_parked();
    }

    /// The labels of the open menu.
    fn menu(&mut self) -> Vec<String> {
        let editor = self.w.editor();
        editor.read_with(self.w.cx, |editor, _| {
            let menu = editor.completion_menu_state();
            menu.items.iter().filter(|_| menu.open).map(|item| item.label.clone()).collect()
        })
    }

    fn problems(&mut self) -> Vec<Range<usize>> {
        self.w.view.read_with(self.w.cx, |view, cx| {
            let lsp = view.buffers[view.front_buffer(cx).unwrap()].lsp.as_ref().unwrap();
            let kept = lsp.shared.problems.borrow().iter().map(|problem| problem.range.clone()).collect();
            // What is drawn is what is known.
            let drawn: Vec<_> = lsp.marks.get_ranges(cx);
            assert_eq!(drawn.len(), lsp.shared.problems.borrow().iter().filter(|p| !p.range.is_empty()).count());
            kept
        })
    }

    fn popover(&mut self) -> Option<String> {
        let editor = self.w.editor();
        editor.read_with(self.w.cx, |editor, _| match &editor.hover_popover()?.hover.contents {
            baton_bridge::lsp::types::HoverContents::Markup(text) => Some(text.value.clone()),
            _ => None,
        })
    }

    fn notes(&self) -> Vec<String> {
        let said = self.said.take();
        said.into_iter()
            .filter_map(|event| match event {
                CodeEvent::Note(text) | CodeEvent::Problem(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    fn run(&mut self, command: LanguageCommand) {
        self.w.code.update(self.w.cx, |_, cx| cx.emit(CodeEvent::Language(command)));
        self.w.cx.run_until_parked();
    }
}

fn error(from: (u32, u32), to: (u32, u32), message: &str) -> Diagnostic {
    problem(from, to, DiagnosticSeverity::ERROR, message)
}

fn edit(from: (u32, u32), to: (u32, u32), text: &str) -> TextEdit {
    TextEdit { range: range(from, to), new_text: text.into() }
}

fn item(label: &str) -> CompletionItem {
    CompletionItem { label: label.into(), ..CompletionItem::default() }
}

fn list(items: Vec<CompletionItem>) -> CompletionList {
    CompletionList { is_incomplete: false, items }
}

#[gpui::test]
fn servers_hear_about_a_file_as_long_as_it_is_open(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-life", &[("a.rs", "one\r\n"), ("b.rs", "b")]);
    let mut s = setup(&folder, "a.rs", cx);
    assert_eq!(s.fake.take(), ["open a.rs one\n"]);
    s.w.cx.simulate_input("x");
    s.w.cx.simulate_input("y");
    s.fake.take();
    s.w.wait(CHANGE_DELAY * 2);
    s.w.save();
    s.w.wait(CHANGE_DELAY * 2);
    let calls = s.fake.take();
    assert!(calls.iter().any(|call| call == "save a.rs") && calls.iter().any(|call| call == "files a.rs"), "{calls:?}");

    // Another file is in front, but this one is still open.
    s.w.open(Doc::file("b.rs"), None);
    s.w.open(Doc::diff("a.rs", false), None);
    assert_eq!(s.fake.take(), ["open b.rs b"], "a diff is none of their business");
    folder.write("a.rs", "outside\r\n");
    s.w.disk_changed(&folder);
    s.w.wait(CHANGE_DELAY * 2);
    let mut calls = s.fake.take();
    calls.sort();
    assert_eq!(calls, ["change a.rs outside\n", "files a.rs"]);

    std::fs::rename(folder.0.join("a.rs"), folder.0.join("c.rs")).unwrap();
    s.w.code.update(s.w.cx, |code, cx| code.moved("a.rs", "c.rs", cx));
    s.w.wait(CHANGE_DELAY * 2);
    assert_eq!(s.fake.take(), ["close a.rs", "open c.rs outside\n", "files a.rs c.rs"]);
    s.w.code.update(s.w.cx, |code, cx| code.close(&Doc::file("c.rs"), cx));
    s.w.cx.run_until_parked();
    assert_eq!(s.fake.take(), ["close c.rs"]);
}

#[gpui::test]
fn problems_are_drawn_counted_and_gone_to(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-problems", &[("a.rs", "one two\nthree\n"), ("b.rs", "")]);
    let mut s = setup(&folder, "a.rs", cx);
    assert!(s.w.cx.debug_bounds("code-problems").is_none());
    let warning = problem((1, 0), (1, 5), DiagnosticSeverity::WARNING, "unused");
    s.tell("a.rs", vec![warning.clone(), error((0, 4), (0, 7), "wrong"), error((40, 1), (90, 2), "far away")]);
    assert_eq!(s.problems(), [4..7, 8..13, 14..14]);
    s.w.click("code-problems");
    assert_eq!(s.w.place(), Place { line: 1, column: 5 });
    assert_eq!(s.popover().as_deref(), Some("**오류** wrong"));
    s.keys("f8");
    assert_eq!((s.w.place(), s.popover().as_deref()), (Place { line: 2, column: 1 }, Some("**경고** unused")));
    s.keys("shift-f8");
    assert_eq!(s.w.place(), Place { line: 1, column: 5 });

    // They move with the text until the servers have looked again, and never leave it.
    s.w.cx.simulate_input("ab");
    assert_eq!(s.problems(), [6..9, 10..15, 16..16]);
    s.keys(if cfg!(target_os = "macos") { "cmd-a backspace" } else { "ctrl-a backspace" });
    assert_eq!(s.w.text(), "");
    s.problems();
    s.tell("a.rs", vec![warning]);
    assert_eq!(s.problems(), vec![0..0]);
    s.w.undo();
    s.problems();
    s.tell("a.rs", Vec::new());
    assert!(s.problems().is_empty());
    assert!(s.w.cx.debug_bounds("code-problems").is_none());
    s.keys("f8");
    assert_eq!(s.notes(), ["이 파일에는 문제가 없어요"]);
}

/// Two panes side by side, cached as in the shell.
struct Panes(Vec<Entity<DocPane>>);

impl Render for Panes {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        let pane = |pane: &Entity<DocPane>| AnyView::from(pane.clone()).cached(StyleRefinement::default().size_full());
        div().size_full().flex().children(self.0.iter().map(pane))
    }
}

#[gpui::test]
fn problems_elsewhere_redraw_nothing(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-renders", &[("a.rs", "one"), ("b.rs", "two")]);
    let (lsp, _) = install(cx);
    cx.update(gpui_component::init);
    let code = code_on(&folder, cx);
    code.update(cx, |code, cx| {
        code.open(Doc::file("a.rs"), None, cx);
        code.open(Doc::file("b.rs"), None, cx);
    });
    let mut panes = Vec::new();
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| CodeView::new(code.clone(), window, cx));
        for path in ["a.rs", "b.rs"] {
            panes.push(cx.new(|cx| DocPane::new(view.clone(), folder.path().into(), Doc::file(path), window, cx)));
        }
        Root::new(cx.new(|_| Panes(panes.clone())), window, cx)
    });
    cx.run_until_parked();
    let renders = |cx: &mut VisualTestContext| panes.iter().map(|pane| pane.read_with(cx, |pane, _| pane.renders)).collect::<Vec<_>>();
    let before = renders(cx);
    tell(&lsp, folder.path(), "c.rs", vec![error((0, 0), (0, 1), "x")], cx);
    status(&lsp, "/elsewhere", ServerState::Starting, cx);
    assert_eq!(renders(cx), before);
    tell(&lsp, folder.path(), "b.rs", vec![error((0, 0), (0, 1), "x")], cx);
    let told = renders(cx);
    assert!(told[0] == before[0] && told[1] > before[1], "only its own pane: {before:?} {told:?}");
    status(&lsp, folder.path(), ServerState::Busy("1/9".into()), cx);
    let working = renders(cx);
    assert!(working[0] > before[0]);
    status(&lsp, folder.path(), ServerState::Busy("2/9".into()), cx);
    assert_eq!(renders(cx), working, "only the tooltip tells the progress");
}

const LONG: &str = "// Some text that is long enough to tell the items of a menu from each other.\n\nfn main() {\n    \n}\n";

#[gpui::test]
fn choosing_an_item_adds_its_import_in_one_step(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-complete", &[("a.rs", LONG)]);
    let mut s = setup(&folder, "a.rs", cx);
    let import = |name: &str| CompletionItem {
        additional_text_edits: Some(vec![edit((1, 0), (1, 0), &format!("use {name}::HashMap;\n"))]),
        detail: Some(name.into()),
        ..item("HashMap")
    };
    s.fake.completion.set(list(vec![import("std"), import("hashbrown"), item("Other")]));
    s.w.open(Doc::file("a.rs"), Some(Place { line: 4, column: 5 }));
    s.fake.take();
    s.w.cx.simulate_input("ha");
    s.w.cx.run_until_parked();
    assert_eq!(s.menu(), ["HashMap", "HashMap"]);
    let calls = s.fake.take();
    let asked: Vec<_> = calls.iter().filter(|call| call.starts_with("completion")).collect();
    assert_eq!(asked, ["completion 3:5"], "the second letter only filters: {calls:?}");
    assert!(calls[0].starts_with("change"), "the servers have the text first");

    s.keys("down enter");
    let done = LONG.replace("\n\nfn", "\nuse hashbrown::HashMap;\n\nfn").replace("    \n", "    HashMap\n");
    assert_eq!(s.w.text(), done);
    assert_eq!(s.w.place(), Place { line: 5, column: 12 });
    assert!(s.menu().is_empty());
    s.w.undo();
    assert_eq!(s.w.text(), LONG.replace("    \n", "    ha\n"), "one step");
    s.w.redo();
    assert_eq!(s.w.text(), done);
    // Typing goes on behind it.
    s.w.cx.simulate_input(";");
    assert_eq!(s.w.text(), done.replace("    HashMap\n", "    HashMap;\n"));
}

#[gpui::test]
fn tab_chooses_and_a_short_file_works_too(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-tab", &[("a.rs", "")]);
    let mut s = setup(&folder, "a.rs", cx);
    s.fake.completion.set(list(vec![item("print"), item("println"), item("pr")]));
    s.w.cx.simulate_input("p");
    s.w.cx.run_until_parked();
    assert_eq!(s.menu(), ["pr", "print", "println"]);
    s.keys("down tab");
    assert_eq!(s.w.text(), "print");
    s.w.undo();
    assert_eq!(s.w.text(), "p");
}

#[gpui::test]
fn what_an_item_brings_may_come_later(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-resolve", &[("a.rs", LONG)]);
    let mut s = setup(&folder, "a.rs", cx);
    s.fake.can.borrow_mut().completion_resolve = true;
    s.fake.completion.set(list(vec![item("HashMap")]));
    let full = CompletionItem {
        additional_text_edits: Some(vec![edit((1, 0), (1, 0), "use std::HashMap;\n")]),
        documentation: Some(Documentation::String("A map.".into())),
        ..item("HashMap")
    };
    s.fake.resolve.hold.set(true);
    s.w.open(Doc::file("a.rs"), Some(Place { line: 4, column: 5 }));
    s.w.cx.simulate_input("H");
    s.w.cx.run_until_parked();
    s.keys("enter");
    let without = LONG.replace("    \n", "    HashMap\n");
    assert_eq!(s.w.text(), without, "nobody waits for the import");
    s.w.cx.simulate_input("x");
    s.fake.resolve.held.borrow().last().unwrap().give(Ok(Some(full.clone())));
    s.w.cx.run_until_parked();
    let with = without.replace("\n\nfn", "\nuse std::HashMap;\n\nfn").replace("HashMap\n}", "HashMapx\n}");
    assert_eq!(s.w.text(), with);
    assert_eq!(s.w.place(), Place { line: 5, column: 13 });

    // A menu that stays open gets the documentation.
    s.fake.resolve.hold.set(false);
    s.fake.resolve.set(full);
    s.w.cx.simulate_input(" ");
    s.w.cx.simulate_input("H");
    s.w.wait(RESOLVE_DELAY * 2);
    let editor = s.w.editor();
    let docs = editor.read_with(s.w.cx, |editor, _| editor.completion_menu_state().items[0].documentation.clone());
    assert!(docs.is_some());
}

#[gpui::test]
fn an_old_answer_is_dropped(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-stale", &[("a.rs", LONG)]);
    let mut s = setup(&folder, "a.rs", cx);
    s.fake.completion.hold.set(true);
    s.w.cx.simulate_input("a");
    s.w.cx.simulate_input(".");
    s.w.cx.run_until_parked();
    assert!(s.w.text().starts_with("a."), "typing never waits");
    let held = s.fake.completion.held.borrow().clone();
    held[0].give(Ok(Some(list(vec![item("old")]))));
    s.w.cx.run_until_parked();
    assert!(s.menu().is_empty());
    held.last().unwrap().give(Ok(Some(list(vec![item("new")]))));
    s.w.cx.run_until_parked();
    assert_eq!(s.menu(), ["new"]);
    // Going elsewhere closes it, and a late answer doesn't open it again.
    s.w.cx.simulate_input(" ");
    s.w.cx.simulate_input("b");
    s.w.cx.run_until_parked();
    s.keys("down");
    s.fake.completion.held.borrow().last().unwrap().give(Ok(Some(list(vec![item("b1")]))));
    s.w.cx.run_until_parked();
    assert!(s.menu().is_empty());
}

#[gpui::test]
fn an_incomplete_list_is_asked_for_again(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-incomplete", &[("a.rs", LONG)]);
    let mut s = setup(&folder, "a.rs", cx);
    s.fake.completion.set(CompletionList { is_incomplete: true, items: vec![item("abc")] });
    s.fake.take();
    s.w.cx.simulate_input("a");
    s.w.cx.run_until_parked();
    s.w.cx.simulate_input("b");
    s.w.cx.run_until_parked();
    let calls = s.fake.take();
    let asked: Vec<_> = calls.iter().filter(|call| call.starts_with("completion")).collect();
    assert_eq!(asked, ["completion 0:1", "completion 0:2"]);
    assert_eq!(s.menu(), ["abc"]);
}

#[gpui::test]
fn completions_come_only_where_they_are_wanted(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-quiet", &[("a.rs", LONG), ("b.md", ""), ("c.rs", "x\n")]);
    let mut s = setup(&folder, "a.rs", cx);
    s.fake.completion.set(list(vec![item("abc")]));
    let asked = |s: &Setup| s.fake.take().iter().filter(|call| call.starts_with("completion")).count();
    let editor = s.w.editor();
    for text in ["ㅎ", "하", "한"] {
        editor.update_in(s.w.cx, |editor, window, cx| editor.replace_and_mark_text_in_range(None, text, None, window, cx));
    }
    s.w.cx.run_until_parked();
    assert_eq!(asked(&s), 0, "while composing");
    editor.update_in(s.w.cx, |editor, window, cx| editor.replace_text_in_range(None, "한", window, cx));
    s.w.cx.run_until_parked();
    assert!(s.w.text().starts_with("한//"));
    for typed in ["1", "2", " "] {
        s.w.cx.simulate_input(typed);
    }
    s.w.cx.run_until_parked();
    assert_eq!(asked(&s), 0, "Hangul, numbers and spaces");

    s.w.open(Doc::file("b.md"), None);
    s.w.cx.simulate_input("a");
    s.w.cx.run_until_parked();
    assert_eq!(asked(&s), 0, "Markdown");
    s.keys("ctrl-space");
    assert_eq!((asked(&s), s.menu()), (1, vec!["abc".to_owned()]), "by hand");

    // A file that is read again isn't typed.
    s.w.open(Doc::file("c.rs"), None);
    folder.write("c.rs", "a");
    s.w.disk_changed(&folder);
    assert_eq!((s.w.text().as_str(), asked(&s)), ("a", 0));
}

#[gpui::test]
fn the_popover_tells_problems_and_docs(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-hover", &[("a.rs", "one two")]);
    let mut s = setup(&folder, "a.rs", cx);
    s.fake.hover.set(Hover { contents: code_lsp::markdown("docs".into()), range: None });
    s.tell("a.rs", vec![error((0, 0), (0, 3), "wrong")]);
    let editor = s.w.editor();
    let show = |s: &mut Setup| {
        editor.update_in(s.w.cx, |editor, window, cx| {
            editor.dismiss_lsp_overlays(cx);
            editor.show_hover(window, cx);
        });
        s.w.cx.run_until_parked();
    };
    show(&mut s);
    assert_eq!(s.popover().as_deref(), Some("**오류** wrong\n\n---\n\ndocs"));
    // The problem doesn't wait for a slow server.
    s.fake.hover.hold.set(true);
    show(&mut s);
    assert_eq!(s.popover(), None);
    s.w.wait(HOVER_WAIT * 2);
    assert_eq!(s.popover().as_deref(), Some("**오류** wrong"));
}

fn location(folder: &str, path: &str, line: u32) -> Location {
    let inside = !path.starts_with('/');
    let whole = if inside { PathBuf::from(folder).join(path) } else { path.into() };
    Location { path: whole, relative_path: inside.then(|| path.to_owned()), range: range((line, 1), (line, 2)) }
}

#[gpui::test]
fn definitions_open_or_are_offered(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-definition", &[("a.rs", "one\n"), ("src/b.rs", "x\n  two\n")]);
    let mut s = setup(&folder, "a.rs", cx);
    let path = s.folder.clone();
    s.fake.definition.set(vec![location(&path, "/lib/std.rs", 3)]);
    s.keys("f12");
    assert_eq!(s.notes(), ["프로젝트 밖의 파일이에요: /lib/std.rs"]);
    s.fake.definition.set(Vec::new());
    s.keys("f12");
    assert_eq!(s.notes(), ["정의를 찾지 못했어요"]);

    let twice = vec![location(&path, "src/b.rs", 1), location(&path, "src/b.rs", 1)];
    s.fake.definition.set(twice);
    s.keys("f12");
    assert_eq!(s.w.code.read_with(s.w.cx, |code, _| code.front().cloned()), Some(Doc::file("src/b.rs")));
    assert_eq!(s.w.place(), Place { line: 2, column: 2 });
    s.said.take();

    s.fake.definition.set(vec![location(&path, "src/b.rs", 1), location(&path, "a.rs", 0)]);
    s.run(LanguageCommand::Definition);
    let offered = |s: &Setup| {
        s.said.take().into_iter().find_map(|event| match event {
            CodeEvent::Places(places) => Some((*places).clone()),
            _ => None,
        })
    };
    let places = offered(&s).unwrap();
    assert_eq!(places.title, "정의 2곳");
    let rows: Vec<_> = places.places.iter().map(|p| (p.path.as_str(), p.place.line, p.text.as_str())).collect();
    assert_eq!(rows, [("a.rs", 1, "one"), ("src/b.rs", 2, "two")]);

    s.fake.references.set(vec![location(&path, "src/b.rs", 1)]);
    s.keys("shift-f12");
    assert_eq!(offered(&s).unwrap().title, "참조 1곳");
    s.fake.can.borrow_mut().references = false;
    s.keys("shift-f12");
    assert_eq!(s.notes(), ["언어 서버가 이 기능을 지원하지 않아요"]);
}

#[gpui::test]
fn a_rename_changes_open_and_closed_files(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-rename", &[("a.rs", "fn old() {}\nold();\n"), ("b.rs", "use old;\r\nold();\r\n")]);
    let mut s = setup(&folder, "a.rs", cx);
    let path = PathBuf::from(&s.folder);
    let file = |name: &str, edits: Vec<TextEdit>| FileEdits { path: path.join(name), relative_path: Some(name.into()), edits };
    let mine = file("a.rs", vec![edit((0, 3), (0, 6), "newer"), edit((1, 0), (1, 3), "newer")]);
    s.fake.prepare.set(PrepareRename::Range { range: range((0, 3), (0, 6)), placeholder: None });
    s.w.open(Doc::file("a.rs"), Some(Place { line: 1, column: 5 }));
    s.said.take();

    // Only this file: nothing to ask, and one step to undo.
    s.fake.rename.set(vec![mine.clone()]);
    s.keys("f2");
    assert!(s.w.cx.debug_bounds("rename-name").is_some());
    s.w.cx.simulate_input("newer");
    s.keys("enter");
    assert!(s.fake.take().iter().any(|call| call == "rename 0:4 newer"));
    assert_eq!(s.w.text(), "fn newer() {}\nnewer();\n");
    assert_eq!(s.w.place(), Place { line: 1, column: 5 });
    assert_eq!(s.notes(), ["파일 1개에서 2곳을 ‘newer’(으)로 바꿨어요"]);
    s.w.view.update_in(s.w.cx, |view, window, cx| view.focus(window, cx));
    s.w.undo();
    assert_eq!(s.w.text(), "fn old() {}\nold();\n");

    let theirs = file("b.rs", vec![edit((0, 4), (0, 7), "newer"), edit((1, 0), (1, 3), "newer")]);
    let gone = file("gone.rs", vec![edit((0, 0), (0, 1), "newer")]);
    s.fake.rename.set(vec![mine, theirs, gone]);
    s.keys("f2");
    s.w.cx.simulate_input("newer");
    s.keys("enter");
    assert_eq!(folder.read("b.rs"), "use old;\r\nold();\r\n", "asked first");
    s.keys("enter");
    s.w.wait(Duration::from_millis(500));
    assert_eq!(folder.read("b.rs"), "use newer;\r\nnewer();\r\n");
    assert_eq!(s.w.text(), "fn newer() {}\nnewer();\n");
    assert_eq!(folder.read("a.rs"), "fn old() {}\nold();\n", "open files are left to be saved");
    let notes = s.notes();
    assert_eq!(notes, ["파일 2개에서 4곳을 ‘newer’(으)로 바꿨어요", "이름을 바꾸지 못한 파일이 있어요: gone.rs"]);

    s.fake.rename.set(vec![FileEdits { path: "/lib/x.rs".into(), relative_path: None, edits: vec![edit((0, 0), (0, 1), "n")] }]);
    s.keys("f2");
    s.w.cx.simulate_input("n");
    s.keys("enter");
    assert_eq!(s.notes().len(), 1);
}

#[gpui::test]
fn formatting_keeps_the_cursor_on_its_text(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-format", &[("a.rs", "fn a(){\n  one();\n  two();\n}\n")]);
    let mut s = setup(&folder, "a.rs", cx);
    s.w.open(Doc::file("a.rs"), Some(Place { line: 3, column: 4 }));
    s.fake.format.set(vec![edit((0, 6), (0, 6), " "), edit((1, 0), (1, 2), "    "), edit((2, 0), (2, 2), "    ")]);
    s.said.take();
    s.keys("shift-alt-f");
    assert!(s.fake.take().iter().any(|call| call == "format 2 true"));
    assert_eq!(s.w.text(), "fn a() {\n    one();\n    two();\n}\n");
    assert_eq!(s.w.place(), Place { line: 3, column: 6 });
    s.w.undo();
    assert_eq!(s.w.text(), "fn a(){\n  one();\n  two();\n}\n");

    // Something typed meanwhile wins.
    s.fake.format.hold.set(true);
    s.keys("shift-alt-f");
    s.w.cx.simulate_input("X");
    let answer = s.fake.format.held.borrow().last().unwrap().clone();
    answer.give(Ok(Some(vec![edit((0, 6), (0, 6), " ")])));
    s.w.cx.run_until_parked();
    assert_eq!(s.w.text(), "fn a(){\n  one();\n  tXwo();\n}\n");
    assert_eq!(s.notes().len(), 1);
}

#[gpui::test]
fn the_header_shows_how_the_servers_are(cx: &mut TestAppContext) {
    let folder = TempFolder::new("lsp-states", &[("a.rs", "one")]);
    let mut s = setup(&folder, "a.rs", cx);
    let folder = s.folder.clone();
    let shown = |s: &mut Setup| {
        ["code-servers-busy", "code-servers-failed"].map(|name| s.w.cx.debug_bounds(name).is_some())
    };
    assert_eq!(shown(&mut s), [false, false]);
    status(&s.lsp, &folder, ServerState::Starting, s.w.cx);
    assert_eq!(shown(&mut s), [true, false]);
    status(&s.lsp, &folder, ServerState::Failed("없어요".into()), s.w.cx);
    assert_eq!(shown(&mut s), [false, true]);
    status(&s.lsp, &folder, ServerState::Ready, s.w.cx);
    assert_eq!(shown(&mut s), [false, false]);
    s.fake.take();
    s.run(LanguageCommand::Restart);
    assert_eq!(s.fake.take(), ["restart"]);
    s.lsp.update(s.w.cx, |lsp, cx| lsp.set_servers(Vec::new(), cx));
    s.fake.can.borrow_mut().rename = false;
    s.said.take();
    s.keys("f2");
    assert_eq!(s.notes(), [NO_SERVER]);
}
