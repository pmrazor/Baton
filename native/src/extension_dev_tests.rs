//! Making extensions and live reload against the pretend backend of the extensions view, in the whole window.

use std::{prelude::v1::test, time::Duration};

use baton_bridge::ExtEvent;
use baton_core::extensions::{InstalledExtension, Registry, RegistryEntry};
use baton_ext::protocol::Level;
use gpui::{TestAppContext, WindowVisibility};
use serde_json::json;

use super::*;
use crate::{
    code::{Doc, tests::TempFolder},
    commands, dialog_keys,
    extensions_panel::tests::{App, open},
    extensions_store::{Busy, ExtensionsStore},
};

/// An extension loaded from `folder`.
fn dev(id: &str, folder: &str) -> InstalledExtension {
    let manifest = json!({
        "id": id, "name": "만드는 중인 것", "version": "0.1.0",
        "contributes": {
            "code": { "api": 1, "main": "main.js" },
            "views": [{ "id": "list", "title": "목록", "place": "side" }]
        }
    });
    InstalledExtension {
        manifest: serde_json::from_value(manifest).unwrap(),
        enabled: true,
        installed_at: 1,
        source: format!("dev:{folder}"),
    }
}

fn store(app: &App) -> Entity<ExtensionsStore> {
    app.frame.read_with(app.cx, |frame, _| frame.extensions.clone())
}

fn second(app: &mut App) {
    app.cx.executor().advance_clock(Duration::from_secs(1));
    app.cx.run_until_parked();
}

fn error(app: &App, id: &str) -> Option<String> {
    store(app).read_with(app.cx, |store, _| store.dev_error(id).map(str::to_owned))
}

fn toasts(app: &mut App) -> usize {
    app.cx.update(|window, cx| window.notifications(cx).len())
}

fn docs(app: &App) -> Vec<Doc> {
    app.frame.read_with(app.cx, |frame, cx| frame.code.read(cx).docs().iter().map(|open| open.doc.clone()).collect())
}

fn workspace(app: &App) -> Option<String> {
    app.frame.read_with(app.cx, |frame, cx| frame.store.read(cx).state.workspace.clone())
}

fn reinstall(app: &mut App, list: Vec<InstalledExtension>) {
    *app.api.installed.borrow_mut() = list;
    store(app).update(app.cx, |store, cx| store.reload(cx)).detach();
    app.cx.run_until_parked();
}

fn type_text(app: &mut App, words: &str) {
    app.cx.simulate_input(words);
    app.cx.run_until_parked();
}

/// Opens the dialog as the command palette does.
fn open_dialog(app: &mut App) {
    app.show_view();
    let frame = app.frame.clone();
    app.cx.update(|window, cx| open_create(&frame, window, cx));
    app.cx.run_until_parked();
    assert!(app.dialog() && app.shown("create-extension"));
}

fn choose_folder(app: &mut App, path: &str) {
    app.show_view();
    app.click("extensions-load");
    app.cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files);
        Some(vec![path.into()])
    });
    app.cx.run_until_parked();
}

#[test]
fn an_id_is_made_from_the_letters_of_the_name() {
    for (name, id) in [
        ("Todo List", "todo-list"),
        ("  My  _ Ext!! ", "my-ext"),
        ("할 일 Board 2", "board-2"),
        ("내 확장", "my-extension"),
        ("내 확장 2", "my-extension"),
        ("", "my-extension"),
    ] {
        assert_eq!(id_from_name(name), id, "{name}");
    }
    let long = id_from_name(&format!("{} b", "a".repeat(63)));
    assert_eq!(long, "a".repeat(63), "cut without a hyphen at the end");
    assert!(id_problem(&long, false).is_none());
}

#[test]
fn ids_are_checked() {
    assert!(id_problem("my-ext-2", false).is_none());
    for id in ["", "My-ext", "my_ext", "내-확장", "a b", "../x"] {
        assert!(id_problem(id, false).is_some(), "{id}");
    }
    assert!(id_problem(&"a".repeat(64), false).is_none() && id_problem(&"a".repeat(65), false).is_some());
    assert!(id_problem("my-ext", true).unwrap().contains("이미 설치된"));
}

#[test]
fn paths_are_shortened_and_new_ones_go_beside_the_open_folder() {
    assert_eq!(shorten("/Users/a/work/x", Some("/Users/a")), "~/work/x");
    assert_eq!(shorten("/Users/a", Some("/Users/a/")), "~");
    assert_eq!(shorten("/Users/ab/x", Some("/Users/a")), "/Users/ab/x");
    assert_eq!(shorten("/x", None), "/x");
    if cfg!(unix) {
        assert_eq!(default_parent(Some("/work/app")), "/work");
        assert_eq!(default_parent(Some("/")), default_parent(None));
    }
}

#[gpui::test]
fn a_new_extension_is_written_loaded_and_opened(cx: &mut TestAppContext) {
    let made = TempFolder::new("dev-made", &[("main.js", "// 시작\n"), ("extension.json", "{}")]);
    let mut app = open("dev-create", true, Vec::new(), cx);
    open_dialog(&mut app);
    app.api.take_calls();

    app.click("create-submit");
    assert!(app.shown("create-error-name") && app.api.take_calls().is_empty(), "a name is needed");
    app.keys("escape");
    assert!(!app.dialog());

    open_dialog(&mut app);
    type_text(&mut app, "Todo 모아보기");
    app.keys("enter");
    let parent = Path::new(app.folder.path()).parent().unwrap().to_str().unwrap().to_owned();
    assert_eq!(app.api.take_calls(), [format!("create {parent} todo Todo 모아보기")]);
    // Pressed twice, it is still made once.
    app.keys("enter");
    assert!(app.api.take_calls().is_empty());

    app.api.creates.borrow()[0].give(Ok(made.path().to_owned()));
    app.cx.run_until_parked();
    assert_eq!(app.api.take_calls(), [format!("load {}", made.path())]);
    *app.api.installed.borrow_mut() = vec![dev("todo", made.path())];
    app.api.loads.borrow()[0].give(Ok("todo".into()));
    app.cx.run_until_parked();
    assert!(!app.dialog(), "no notice either: the user just made it");
    assert_eq!(workspace(&app).as_deref(), Some(made.path()));
    assert_eq!(docs(&app), [Doc::file(MAIN), Doc::extension("todo")]);
    assert_eq!(app.front(), Some(Doc::extension("todo")));
    assert!(app.shown("page-dev") && app.shown("page-dev-path"));
    assert_eq!(toasts(&mut app), 1);
}

#[gpui::test]
fn the_id_follows_the_name_until_it_is_edited_and_errors_stay_in_the_dialog(cx: &mut TestAppContext) {
    let mut app = open("dev-errors", true, vec![dev("taken", "/made/taken")], cx);
    open_dialog(&mut app);
    app.api.take_calls();
    type_text(&mut app, "Taken");
    assert!(app.shown("create-error-id"));
    app.keys("enter");
    assert!(app.api.take_calls().is_empty(), "an installed id isn't used again");

    // Which has the keys now, to be corrected.
    app.keys("secondary-a");
    type_text(&mut app, "Wrong Id");
    assert!(app.shown("create-error-id"));
    app.keys("secondary-a");
    type_text(&mut app, "own-id");
    assert!(!app.shown("create-error-id"));
    app.keys("shift-tab secondary-a");
    type_text(&mut app, "Other");
    app.click("create-parent");
    app.cx.simulate_path_prompt_response(|_| Some(vec!["/elsewhere".into()]));
    app.cx.run_until_parked();
    app.click("create-submit");
    assert_eq!(app.api.take_calls(), ["create /elsewhere own-id Other"]);
    app.api.creates.borrow()[0].give(Err("같은 이름의 폴더가 있어요.".into()));
    app.cx.run_until_parked();
    assert!(app.dialog() && app.shown("create-error"));
    app.click("create-submit");
    assert_eq!(app.api.take_calls(), ["create /elsewhere own-id Other"], "it can be tried again");
}

#[gpui::test]
fn a_new_extension_that_cannot_be_loaded_is_opened_anyway(cx: &mut TestAppContext) {
    let made = TempFolder::new("dev-broken", &[("main.js", "")]);
    // Also from the palette and without a folder.
    let mut app = open("dev-create-broken", false, Vec::new(), cx);
    let frame = app.frame.clone();
    let ids: Vec<_> = app.cx.update(|_, cx| commands::find(&frame, "확장", cx).into_iter().map(|(one, _)| one.id).collect());
    assert!(["extensions.create", "extensions.loadFolder"].iter().all(|id| ids.iter().any(|one| one == id)), "{ids:?}");
    app.cx.update(|window, cx| open_create(&frame, window, cx));
    app.cx.run_until_parked();
    type_text(&mut app, "a");
    app.keys("enter");
    app.api.creates.borrow()[0].give(Ok(made.path().to_owned()));
    app.cx.run_until_parked();
    app.api.loads.borrow()[0].give(Err("이유".into()));
    app.cx.run_until_parked();
    assert!(!app.dialog());
    assert_eq!(workspace(&app).as_deref(), Some(made.path()));
    assert_eq!(docs(&app), [Doc::file(MAIN)]);
    assert_eq!(toasts(&mut app), 1);
}

#[gpui::test]
fn a_folder_is_loaded_after_saying_once_that_its_code_runs(cx: &mut TestAppContext) {
    let made = TempFolder::new("dev-load", &[("extension.json", r#"{ "id": "todo" }"#)]);
    let elsewhere = TempFolder::new("dev-load-2", &[("extension.json", r#"{ "id": "todo" }"#)]);
    let mut app = open("dev-load-open", true, Vec::new(), cx);
    app.show_view();
    app.api.take_calls();
    choose_folder(&mut app, made.path());
    assert!(app.dialog() && app.api.take_calls().is_empty());
    app.keys("escape");
    assert!(app.api.take_calls().is_empty());

    choose_folder(&mut app, made.path());
    assert!(app.dialog(), "refusing isn't having agreed");
    app.keys("tab");
    dialog_keys::press_enter(app.cx);
    assert_eq!(app.api.take_calls(), [format!("load {}", made.path())]);
    *app.api.installed.borrow_mut() = vec![dev("todo", made.path())];
    app.api.loads.borrow()[0].give(Ok("todo".into()));
    app.cx.run_until_parked();
    assert_eq!(app.front(), Some(Doc::extension("todo")));

    // The same folder again needs no question, another one with the same id does.
    choose_folder(&mut app, made.path());
    assert!(!app.dialog());
    assert_eq!(app.api.take_calls(), [format!("load {}", made.path())]);
    app.api.loads.borrow()[1].give(Err("매니페스트가 잘못됐어요.".into()));
    app.cx.run_until_parked();
    assert_eq!(toasts(&mut app), 1);
    choose_folder(&mut app, elsewhere.path());
    assert!(app.dialog() && app.api.take_calls().is_empty());
}

#[gpui::test]
fn without_a_folder_an_extension_is_loaded_too(cx: &mut TestAppContext) {
    let mut app = open("dev-nofolder", false, Vec::new(), cx);
    app.cx.update(|_, cx| Prefs::set(TOLD, json!(true), cx));
    app.show_view();
    app.api.take_calls();
    choose_folder(&mut app, "/made/todo");
    assert_eq!(app.api.take_calls(), ["load /made/todo"]);
    *app.api.installed.borrow_mut() = vec![dev("todo", "/made/todo")];
    app.api.loads.borrow()[0].give(Ok("todo".into()));
    app.cx.run_until_parked();
    assert!(app.shown("installed-todo") && app.shown("dev-todo") && app.front().is_none());
    assert_eq!(toasts(&mut app), 1);
}

#[gpui::test]
fn only_extensions_being_made_are_looked_after_and_one_at_a_time(cx: &mut TestAppContext) {
    let mut other = dev("other", "/x");
    other.source = String::new();
    let mut app = open("dev-poll", true, vec![other.clone()], cx);
    let polling = |app: &App| store(app).read_with(app.cx, |store, _| store.is_polling_dev());
    (0..3).for_each(|_| second(&mut app));
    assert!(app.api.take_calls().is_empty() && !polling(&app));

    reinstall(&mut app, vec![other.clone(), dev("todo", "/made/todo")]);
    assert!(polling(&app) && app.api.take_calls().is_empty());
    second(&mut app);
    assert_eq!(app.api.take_calls(), ["sync todo"]);
    (0..3).for_each(|_| second(&mut app));
    assert!(app.api.take_calls().is_empty(), "the last answer is still missing");
    app.api.syncs.borrow()[0].give(Ok(false));
    app.cx.run_until_parked();
    second(&mut app);
    assert_eq!(app.api.take_calls(), ["sync todo"]);
    app.api.syncs.borrow()[1].give(Ok(false));
    app.cx.run_until_parked();

    // Not while nobody sees the window; then at once.
    app.cx.simulate_visibility_change(WindowVisibility::Hidden);
    app.cx.run_until_parked();
    (0..3).for_each(|_| second(&mut app));
    assert!(app.api.take_calls().is_empty() && !polling(&app));
    app.cx.simulate_visibility_change(WindowVisibility::Visible);
    app.cx.run_until_parked();
    assert_eq!(app.api.take_calls(), ["sync todo"]);
    app.api.syncs.borrow()[2].give(Ok(false));
    app.cx.run_until_parked();

    // Neither when it is turned off or gone.
    let mut off = dev("todo", "/made/todo");
    off.enabled = false;
    reinstall(&mut app, vec![other, off]);
    (0..3).for_each(|_| second(&mut app));
    assert!(app.api.take_calls().is_empty() && !polling(&app));
}

#[gpui::test]
fn a_saved_change_is_read_and_an_error_shown_until_the_next_success(cx: &mut TestAppContext) {
    let mut app = open("dev-sync", true, vec![dev("todo", "/made/todo")], cx);
    app.show_view();
    app.click("installed-todo");
    assert!(app.shown("page-todo") && !app.shown("page-dev-error") && !app.shown("dev-problem-todo"));

    second(&mut app);
    app.api.syncs.borrow()[0].give(Err("extension.json을 읽을 수 없어요.".into()));
    app.cx.run_until_parked();
    assert_eq!(error(&app, "todo").as_deref(), Some("extension.json을 읽을 수 없어요."));
    assert!(app.shown("page-dev-error") && app.shown("dev-problem-todo"));

    let mut saved = dev("todo", "/made/todo");
    saved.manifest.version = "0.2.0".into();
    saved.installed_at = 2;
    *app.api.installed.borrow_mut() = vec![saved];
    second(&mut app);
    app.api.syncs.borrow()[1].give(Ok(true));
    app.cx.run_until_parked();
    assert!(error(&app, "todo").is_none() && !app.shown("page-dev-error") && !app.shown("dev-problem-todo"));
    let one = store(&app).read_with(app.cx, |store, cx| store.extension("todo", cx)).unwrap();
    assert_eq!(one.version, "0.2.0");
    assert_eq!(app.front(), Some(Doc::extension("todo")));

    // A manifest that can be read but makes no sense is marked in the list too.
    let mut wrong = dev("todo", "/made/todo");
    wrong.installed_at = 3;
    wrong.manifest.contributes.insert("views".into(), json!("x"));
    reinstall(&mut app, vec![wrong]);
    assert!(app.shown("dev-problem-todo") && app.shown("page-manifest-error"));
}

#[gpui::test]
fn one_being_made_is_marked_gets_no_updates_and_is_taken_out_of_the_list(cx: &mut TestAppContext) {
    let mut app = open("dev-marks", true, vec![dev("todo", "/made/todo"), dev("gone", "/made/gone")], cx);
    let listed: RegistryEntry = serde_json::from_value(json!({
        "id": "todo", "name": "Todo", "version": "9.0.0", "baton": "99.0.0", "kinds": ["code"], "files": []
    }))
    .unwrap();
    app.show_view();
    app.answer_list(Ok(Registry { version: 1, extensions: vec![listed] }));
    assert!(app.shown("installed-todo") && app.shown("dev-todo"));
    assert!(!app.shown("update-todo") && !app.shown("updates-count") && !app.shown("version-notice-todo"));
    app.click("installed-todo");
    assert!(app.shown("page-dev") && !app.shown("page-update-todo") && !app.shown("page-version-notice"));
    app.api.take_calls();

    app.click("page-reload-todo");
    assert_eq!(app.api.take_calls(), ["load /made/todo"]);
    assert_eq!(app.busy("todo"), Some(Busy::Reload));
    app.api.loads.borrow()[0].give(Err("이유".into()));
    app.cx.run_until_parked();
    assert!(app.busy("todo").is_none() && app.shown("page-dev-error"));

    app.click("page-delete-todo");
    assert_eq!(app.api.take_calls(), ["uninstall todo"]);
    assert_eq!(app.busy("todo"), Some(Busy::Unlist));
    *app.api.installed.borrow_mut() = vec![dev("gone", "/made/gone")];
    app.finish(Ok(()));
    assert!(!app.shown("installed-todo") && error(&app, "todo").is_none());
}

#[gpui::test]
fn the_page_shows_the_logs_which_can_be_copied_and_cleared(cx: &mut TestAppContext) {
    let mut app = open("dev-logs", true, vec![dev("todo", "/made/todo")], cx);
    app.show_view();
    app.click("installed-todo");
    assert!(!app.shown("page-ext-logs"));
    let host = app.frame.read_with(app.cx, |frame, _| frame.ext_host.clone());
    host.update(app.cx, |host, cx| {
        let text = "Error: x\n    at main.js:1".to_owned();
        host.on_event(ExtEvent::Log { ext: "todo".into(), level: Level::Error, text }, cx);
    });
    app.cx.run_until_parked();
    app.click("page-logs-copy");
    let copied = app.cx.read_from_clipboard().and_then(|item| item.text()).unwrap();
    assert!(copied.ends_with(" ERROR Error: x\n    at main.js:1\n"), "{copied}");
    app.click("page-logs-clear");
    assert!(!app.shown("page-ext-logs") && host.read_with(app.cx, |host, _| host.logs("todo").is_empty()));
}
