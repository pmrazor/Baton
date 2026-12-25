//! The offer in the whole window, against a pretend backend: no real folder is looked at.

use std::{collections::BTreeMap, prelude::v1::test, rc::Rc, time::Duration};

use baton_model::Action;
use gpui_component::{Root, WindowExt as _};
use serde_json::json;

use super::*;
use crate::{
    code::tests::TempFolder,
    shell::test_view,
    shell_menu,
    shell_saved::Saved,
    store::tests::{FakeApi, counted, fake, open as open_store, put},
};

struct App {
    api: Rc<FakeApi>,
    store: Entity<Store>,
    frame: Entity<Frame>,
}

/// The open folder has this many chats that were never imported.
fn api_with(count: usize) -> Rc<FakeApi> {
    let api = fake();
    api.not_imported.set(Some(count));
    api
}

impl App {
    /// A start of the app, before the move-in is over.
    fn open<'a>(api: &Rc<FakeApi>, cx: &'a mut TestAppContext) -> (Self, &'a mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store = open_store(api, None, cx);
        let saved = Saved { tabs: BTreeMap::new(), ..Saved::default() };
        let frame = cx.new(|cx| Frame::new(store.clone(), saved, None, cx));
        cx.update(|cx| shell_menu::install(&frame, cx));
        let shown = frame.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = test_view(shown, window, cx);
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        (Self { api: api.clone(), store, frame }, cx)
    }

    fn start<'a>(api: &Rc<FakeApi>, cx: &'a mut TestAppContext) -> (Self, &'a mut VisualTestContext) {
        let (app, cx) = Self::open(api, cx);
        cx.update(|_, cx| start(&app.frame, cx));
        cx.run_until_parked();
        (app, cx)
    }

    fn lookups(&self) -> usize {
        self.api.folder_calls.borrow().iter().filter(|call| call.starts_with("count ")).count()
    }

    fn finish(&self, done: Result<Imported, String>, cx: &mut VisualTestContext) {
        self.api.imports.borrow().last().unwrap().2.give(done);
        cx.run_until_parked();
    }

    fn select(&self, folder: &str, cx: &mut VisualTestContext) {
        self.store.update(cx, |store, cx| {
            store.apply(Action::WorkspaceAdd { path: folder.into() }, cx);
            store.apply(Action::WorkspaceSelect { path: folder.into() }, cx);
        });
        cx.run_until_parked();
    }
}

fn shown(cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds("import-offer").is_some()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
    cx.simulate_click(place, Modifiers::default());
    cx.run_until_parked();
}

fn notes(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, cx| window.notifications(cx).len())
}

fn done(path: &str, new: usize) -> Imported {
    Imported { folders: vec![counted(path, new, 0, 0)], ..Imported::default() }
}

#[gpui::test]
fn chats_left_behind_are_offered_with_and_without_an_open_chat(cx: &mut TestAppContext) {
    let api = api_with(3);
    let key = put(&api, "1", json!({}));
    let (app, cx) = App::open(&api, cx);
    assert!(!shown(cx) && app.lookups() == 0, "the move-in isn't over");
    cx.update(|_, cx| start(&app.frame, cx));
    cx.run_until_parked();
    app.frame.update(cx, |frame, cx| frame.close(&key, cx));
    cx.run_until_parked();
    assert!(shown(cx) && cx.debug_bounds("first-chat").is_some());

    app.frame.update(cx, |frame, cx| frame.open(&key, cx));
    cx.run_until_parked();
    assert!(shown(cx) && cx.debug_bounds("first-chat").is_none());
    app.select("/other", cx);
    app.select(&api.folder(), cx);
    assert!(shown(cx));
    assert_eq!(app.lookups(), 2, "once per folder");
}

#[gpui::test]
fn nothing_is_offered_without_chats_or_an_answer(cx: &mut TestAppContext) {
    for count in [Some(0), None] {
        let api = fake();
        api.not_imported.set(count);
        let (app, cx) = App::start(&api, cx);
        assert!(!shown(cx));
        assert_eq!(app.lookups(), 1);
    }
}

#[gpui::test]
fn importing_brings_this_folder_only_and_ends_the_offer(cx: &mut TestAppContext) {
    let api = api_with(1);
    let folder = api.folder();
    {
        let (app, cx) = App::start(&api, cx);
        click("import-offer-go", cx);
        assert_eq!(api.imports.borrow()[0].0, std::slice::from_ref(&folder));
        assert!(shown(cx), "while it runs");
        click("import-offer-go", cx);
        click("import-offer-close", cx);
        assert_eq!(api.imports.borrow().len(), 1);

        put(&api, "old", json!({ "importedAt": 1 }));
        app.finish(Ok(Imported { changed_keys: vec!["claude:old".into()], ..done(&folder, 1) }), cx);
        assert!(!shown(cx));
        assert_eq!(notes(cx), 1);
        assert!(app.store.read_with(cx, |store, _| store.state.session("claude:old").is_some()));
        // Now it would count as never imported again.
        app.store.update(cx, |store, cx| store.delete_chat("claude:old".into(), cx));
        cx.run_until_parked();
    }
    let (app, cx) = App::start(&api, cx);
    assert!(!shown(cx));
    assert_eq!(app.lookups(), 1, "not even looked at");
}

#[gpui::test]
fn an_import_that_failed_can_be_tried_again(cx: &mut TestAppContext) {
    let api = api_with(2);
    let folder = api.folder();
    let (app, cx) = App::start(&api, cx);
    let incomplete = Imported { failed: vec!["x: 이유".into()], incomplete: vec![folder.clone()], ..done(&folder, 1) };
    let gone = Imported { failed: vec!["x: 이유".into()], ..Imported::default() };
    for (at, result) in [Err("쓰지 못했어요.".into()), Ok(incomplete), Ok(gone)].into_iter().enumerate() {
        click("import-offer-go", cx);
        app.finish(result, cx);
        assert!(shown(cx));
        assert_eq!((api.imports.borrow().len(), notes(cx)), (at + 1, at + 1));
    }
}

#[gpui::test]
fn a_closed_offer_stays_closed_after_a_restart(cx: &mut TestAppContext) {
    let root = TempFolder::new("import-offer", &[]);
    let prefs = root.0.join("prefs.json");
    cx.update(|cx| Prefs::load(prefs.clone(), cx));
    let api = api_with(2);
    {
        let (_, cx) = App::start(&api, cx);
        click("import-offer-close", cx);
        assert!(!shown(cx));
    }
    cx.update(|cx| {
        Prefs::load(prefs, cx);
        assert!(is_handled(&format!("{}/", api.folder()), cx), "however it is written");
    });
    let (app, cx) = App::start(&api, cx);
    assert!(!shown(cx) && api.imports.borrow().is_empty());
    app.select("/other", cx);
    assert!(shown(cx), "another folder");
}

#[gpui::test]
fn an_import_from_elsewhere_hides_the_offer_and_settles_its_folders(cx: &mut TestAppContext) {
    let api = api_with(2);
    let folder = api.folder();
    let (app, cx) = App::start(&api, cx);
    let mut import = |folders: Vec<String>, result: Imported| {
        let work = app.store.update(cx, |store, cx| store.import_chats(folders, Default::default(), cx));
        cx.run_until_parked();
        assert!(!shown(cx));
        app.finish(Ok(result), cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        drop(work);
        shown(cx)
    };
    assert!(import(vec!["/elsewhere".into()], done("/elsewhere", 1)), "this folder is still to do");
    assert!(!import(vec![folder.clone()], done(&folder, 2)));
}
