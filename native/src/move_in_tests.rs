use std::{collections::BTreeMap, fs, prelude::v1::test, rc::Rc};

use baton_bridge::FolderPreview;
use serde_json::json;

use super::*;
use crate::{
    code::tests::TempFolder,
    prefs::Prefs,
    shell::test_view,
    shell_menu,
    shell_saved::Saved,
    store::tests::{FakeApi, counted, fake, open as open_store, put, start},
    store_ui::UiFile,
};
use gpui_component::Root;

// ---- settings ----

/// The Tauri app's folders and this app's, below a folder of their own.
fn folders(root: &TempFolder) -> (Source, Dirs) {
    let old = root.0.join("old");
    let source =
        Source { config: old.join("config"), data: old.join("data"), sessions_dir: "sessions", agent_home: Some(old.join("home")) };
    (source, Dirs { config: root.0.join("new/config"), data: root.0.join("new/data") })
}

fn write(path: PathBuf, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, value.to_string()).unwrap();
}

fn read(path: PathBuf) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn old_app(source: &Source) {
    write(source.config.join("agents.json"), &json!([{ "id": "mine" }]));
    write(source.config.join("mcp.json"), &json!([{ "name": "server" }]));
    let values = json!({
        "baton.workspaces": r#"["/a","/b"]"#, "baton.workspace": r#""/b""#, "baton.activeSession": r#""claude:1""#,
        "baton.theme": r#"{"light":null,"dark":"theme-nord:nord"}"#,
    });
    write(source.config.join("ui-settings.json"), &json!({ "version": 1, "savedAt": 1, "values": values }));
}

#[gpui::test]
fn settings_move_once(cx: &mut TestAppContext) {
    let root = TempFolder::new("move-once", &[]);
    let (source, dirs) = folders(&root);
    old_app(&source);
    move_config(Some(&source), &dirs).unwrap();

    assert_eq!(read(dirs.config.join("agents.json")), json!([{ "id": "mine" }]));
    let ui = UiFile::new(&dirs.config).read();
    assert_eq!((ui.folders, ui.folder, ui.active), (vec!["/a".into(), "/b".into()], Some("/b".into()), Some("claude:1".into())));
    cx.update(|cx| {
        Prefs::load(dirs.config.join("prefs.json"), cx);
        assert_eq!(Prefs::get("theme", cx)["dark"], "theme-nord:nord");
    });
    let marker = Marker::read(&dirs.config);
    assert!(marker.config_done() && !marker.chats_done());
    assert_eq!(marker.opened, Opened { folder: Some("/b".into()), active: Some("claude:1".into()) });

    // What the user removed since doesn't come back.
    fs::remove_file(dirs.config.join("mcp.json")).unwrap();
    write(dirs.config.join("ui.json"), &json!({ "folders": ["/a"] }));
    move_config(Some(&source), &dirs).unwrap();
    assert!(!dirs.config.join("mcp.json").exists());
    assert_eq!(read(dirs.config.join("ui.json")), json!({ "folders": ["/a"] }));
}

#[test]
fn without_the_other_app_the_step_is_done() {
    let root = TempFolder::new("move-none", &[]);
    let (source, dirs) = folders(&root);
    move_config(None, &dirs).unwrap();
    assert!(Marker::read(&dirs.config).config_done());
    old_app(&source);
    move_config(Some(&source), &dirs).unwrap();
    assert!(!dirs.config.join("agents.json").exists(), "it was installed later");
}

#[test]
fn an_older_app_has_no_ui_settings_and_broken_files_do_not_matter() {
    let root = TempFolder::new("move-broken", &[]);
    let (source, dirs) = folders(&root);
    old_app(&source);
    fs::write(source.config.join("ui-settings.json"), "{").unwrap();
    fs::write(source.config.join("agents.json"), "[").unwrap();
    move_config(Some(&source), &dirs).unwrap();
    assert!(dirs.config.join("mcp.json").exists() && !dirs.config.join("agents.json").exists());
    assert!(!dirs.config.join("ui.json").exists() && !dirs.config.join("prefs.json").exists());
    assert!(Marker::read(&dirs.config).config_done());
}

#[test]
fn a_step_that_failed_is_tried_again() {
    let root = TempFolder::new("move-again", &[]);
    let (source, dirs) = folders(&root);
    old_app(&source);
    // A folder where a file belongs can't be read.
    fs::create_dir_all(dirs.config.join("ui.json/x")).unwrap();
    assert!(move_config(Some(&source), &dirs).unwrap_err().starts_with("ui.json: "));
    assert!(!Marker::read(&dirs.config).config_done());
    assert!(dirs.config.join("prefs.json").exists(), "the rest is done");
    fs::remove_dir_all(dirs.config.join("ui.json")).unwrap();
    move_config(Some(&source), &dirs).unwrap();
    assert!(dirs.config.join("ui.json").is_file() && Marker::read(&dirs.config).config_done());
}

#[test]
fn only_the_shipping_build_moves_settings() {
    let root = TempFolder::new("move-gate", &[]);
    let (source, dirs) = folders(&root);
    old_app(&source);
    before_backend(Some(source), &dirs);
    assert_eq!(dirs.config.exists(), edition::SHIPPING);
}

// ---- chats ----

struct App {
    api: Rc<FakeApi>,
    store: Entity<Store>,
    frame: Entity<Frame>,
}

impl App {
    fn new(api: Rc<FakeApi>, store: Entity<Store>, cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let saved = Saved { tabs: BTreeMap::new(), ..Saved::default() };
        let frame = cx.new(|cx| Frame::new(store.clone(), saved, None, cx));
        cx.update(|cx| shell_menu::install(&frame, cx));
        let shown = frame.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = test_view(shown, window, cx);
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        (Self { api, store, frame }, cx)
    }

    fn move_in(&self, cx: &mut VisualTestContext) {
        cx.update(|window, cx| move_chats(&self.frame, window, cx));
        cx.run_until_parked();
    }

    fn find(&self, found: Result<Preview, String>, cx: &mut VisualTestContext) {
        self.api.previews.borrow().last().unwrap().1.give(found);
        cx.run_until_parked();
    }

    fn finish(&self, done: Result<Imported, String>, cx: &mut VisualTestContext) {
        self.api.imports.borrow().last().unwrap().2.give(done);
        settle(cx);
    }

    fn marker(&self) -> Marker {
        Marker::read(Path::new(&self.api.folder()))
    }

    fn active(&self, cx: &mut VisualTestContext) -> Option<String> {
        self.store.read_with(cx, |store, _| store.state.active_key.clone())
    }
}

fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
}

fn is_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

fn notes(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, cx| window.notifications(cx).len())
}

/// The other app is there; `opened` was open in it.
fn api_with(opened: Opened) -> Rc<FakeApi> {
    let api = fake();
    api.source.set(true);
    Marker::finish_config(Path::new(&api.folder()), opened).unwrap();
    api
}

fn found(folders: Vec<FolderPreview>) -> Result<Preview, String> {
    Ok(Preview { folders, accounts: 0, teams: 0 })
}

#[gpui::test]
fn everything_is_imported_once_and_the_last_chat_opens(cx: &mut TestAppContext) {
    let api = api_with(Opened { folder: None, active: Some("claude:old".into()) });
    let store = open_store(&api, None, cx);
    let (app, cx) = App::new(api, store, cx);
    let folder = app.api.folder();
    cx.update(|_, cx| recent_folders::write(&[folder.clone(), "/closed".into()], cx));
    app.move_in(cx);
    assert!(!is_open(cx), "it may find nothing");
    assert_eq!(app.api.previews.borrow()[0].0, [folder.clone(), "/closed".into()]);
    app.find(found(vec![counted(&folder, 2, 0, 0), counted("/closed", 1, 0, 1)]), cx);
    assert!(is_open(cx) && cx.debug_bounds("move-in").is_some());
    assert_eq!(app.api.imports.borrow()[0].0, [folder.clone(), "/closed".into()]);

    // It can't be sent away.
    cx.simulate_keystrokes("escape enter");
    cx.simulate_click(point(px(5.), px(300.)), Modifiers::default());
    settle(cx);
    assert!(is_open(cx));
    assert!(!app.marker().chats_done(), "a crash now would repeat it");

    put(&app.api, "new", json!({ "importedAt": 1, "updatedAt": 9 }));
    put(&app.api, "old", json!({ "importedAt": 1 }));
    let changed_keys = vec!["claude:new".into(), "claude:old".into()];
    let failed = vec!["/closed: 작업 폴더를 찾을 수 없어요.".into()];
    app.finish(Ok(Imported { folders: vec![counted(&folder, 2, 0, 0)], changed_keys, failed, ..Imported::default() }), cx);
    assert!(!is_open(cx));
    assert_eq!(notes(cx), 1);
    assert_eq!(app.active(cx).as_deref(), Some("claude:old"), "not the newest one");
    assert_eq!(*app.api.calls.borrow(), ["resume old"], "no other agent was started");
    assert!(app.marker().chats_done());

    app.move_in(cx);
    assert_eq!(app.api.previews.borrow().len(), 1, "never again");
}

#[gpui::test]
fn a_failure_leaves_the_app_usable(cx: &mut TestAppContext) {
    let api = api_with(Opened::default());
    let key = put(&api, "1", json!({}));
    let store = open_store(&api, None, cx);
    let (app, cx) = App::new(api, store, cx);
    app.move_in(cx);
    app.find(Err("읽지 못했어요.".into()), cx);
    assert_eq!((is_open(cx), notes(cx)), (false, 1));

    // The next start.
    app.move_in(cx);
    app.find(found(vec![counted("/a", 1, 0, 0)]), cx);
    assert!(is_open(cx));
    app.finish(Err("쓰지 못했어요.".into()), cx);
    assert_eq!((is_open(cx), notes(cx)), (false, 2));
    assert!(!app.marker().chats_done());
    app.frame.update(cx, |frame, cx| frame.open(&key, cx));
    cx.run_until_parked();
    assert_eq!(app.api.calls.borrow().last().unwrap(), "resume 1", "chats connect again");
    app.move_in(cx);
    assert_eq!(app.api.previews.borrow().len(), 3, "and it is tried again");
}

#[gpui::test]
fn nothing_to_bring_shows_nothing(cx: &mut TestAppContext) {
    let api = api_with(Opened { folder: Some("/gone".into()), active: Some("claude:1".into()) });
    let store = open_store(&api, None, cx);
    let (app, cx) = App::new(api, store, cx);
    app.move_in(cx);
    app.find(found(vec![counted("/a", 0, 0, 0)]), cx);
    assert_eq!((is_open(cx), notes(cx)), (false, 0));
    assert!(app.api.imports.borrow().is_empty() && app.marker().chats_done());
}

#[gpui::test]
fn chats_that_went_on_in_both_apps_are_told_about(cx: &mut TestAppContext) {
    let api = api_with(Opened::default());
    let store = open_store(&api, None, cx);
    let (app, cx) = App::new(api, store, cx);
    app.move_in(cx);
    app.find(found(vec![counted("/a", 0, 0, 2)]), cx);
    assert_eq!((is_open(cx), notes(cx)), (false, 1));
    assert!(app.marker().chats_done());
}

#[gpui::test]
fn without_the_other_app_there_is_nothing_to_do(cx: &mut TestAppContext) {
    let api = fake();
    // Nothing is open or saved, so the store has nothing to announce when it is ready.
    let store = start(&api, cx);
    let (app, cx) = App::new(api, store, cx);
    app.move_in(cx);
    app.find(Ok(Preview::default()), cx);
    assert_eq!((is_open(cx), notes(cx)), (false, 0));
    assert!(app.marker().chats_done());
}

#[gpui::test]
fn the_folder_opens_when_its_chat_is_gone_unless_the_user_went_on(cx: &mut TestAppContext) {
    for goes_on in [false, true] {
        let other = std::env::temp_dir().to_string_lossy().trim_end_matches(['/', '\\']).to_owned();
        let api = api_with(Opened { folder: Some(other.clone()), active: Some("claude:gone".into()) });
        put(&api, "1", json!({}));
        let store = open_store(&api, None, cx);
        store.update(cx, |store, cx| {
            let folder = store.state.workspace.clone().unwrap();
            store.open_workspace(other.clone(), cx);
            store.select_workspace(folder, cx);
        });
        cx.run_until_parked();
        let (app, cx) = App::new(api, store, cx);
        // Without a tab, so that opening it is a choice.
        app.store.update(cx, |store, cx| store.apply(baton_model::Action::Activate { key: None }, cx));
        let mine = app.api.folder();
        app.move_in(cx);
        if goes_on {
            app.store.update(cx, |store, cx| store.new_chat(None, cx));
        }
        app.find(found(vec![counted("/a", 0, 0, 0)]), cx);
        let folder = app.store.read_with(cx, |store, _| store.state.workspace.clone());
        assert_eq!(folder, Some(if goes_on { mine } else { other }), "goes on: {goes_on}");
    }
}

#[gpui::test]
fn folders_that_moved_in_are_never_offered_and_others_are(cx: &mut TestAppContext) {
    for (moved, failed) in [(true, false), (false, false), (true, true)] {
        let api = api_with(Opened::default());
        api.not_imported.set(Some(1));
        let store = open_store(&api, None, cx);
        let (app, cx) = App::new(api, store, cx);
        let offered = |cx: &mut VisualTestContext| cx.debug_bounds("import-offer").is_some();
        let folder = if moved { app.api.folder() } else { "/other".into() };
        app.move_in(cx);
        app.find(found(vec![counted(&folder, 1, 0, 0)]), cx);
        assert!(!offered(cx));
        let folders = if failed { vec![] } else { vec![counted(&folder, 1, 0, 0)] };
        app.finish(Ok(Imported { folders, ..Imported::default() }), cx);
        assert_eq!(offered(cx), !moved || failed, "moved: {moved}, failed: {failed}");
    }
}

#[gpui::test]
fn folders_that_had_nothing_new_are_never_offered(cx: &mut TestAppContext) {
    let api = api_with(Opened::default());
    api.not_imported.set(Some(1));
    put(&api, "before", json!({ "importedAt": 1 }));
    let store = open_store(&api, None, cx);
    let (app, cx) = App::new(api, store, cx);
    app.move_in(cx);
    app.find(found(vec![counted("/a", 0, 0, 0)]), cx);
    assert!(app.marker().chats_done() && app.api.folder_calls.borrow().iter().all(|call| !call.starts_with("count")));
    assert_eq!(cx.update(|_, cx| Prefs::get("importedFolders", cx)), json!([app.api.folder(), "/a"]));
}

#[gpui::test]
fn the_offer_waits_for_the_move_in_and_is_there_at_the_next_start(cx: &mut TestAppContext) {
    let api = api_with(Opened::default());
    api.not_imported.set(Some(1));
    let store = open_store(&api, None, cx);
    let (app, cx) = App::new(api, store, cx);
    app.move_in(cx);
    app.find(Err("읽지 못했어요.".into()), cx);
    assert!(cx.debug_bounds("import-offer").is_none(), "the next start moves everything");
    Marker::finish_chats(Path::new(&app.api.folder())).unwrap();
    app.move_in(cx);
    assert!(cx.debug_bounds("import-offer").is_some());
}

#[gpui::test]
fn only_the_shipping_build_moves_chats(cx: &mut TestAppContext) {
    let api = api_with(Opened::default());
    let store = open_store(&api, None, cx);
    let (app, cx) = App::new(api, store, cx);
    cx.update(|window, cx| with_window(&app.frame, window, cx));
    settle(cx);
    assert_eq!(app.api.previews.borrow().len(), usize::from(edition::SHIPPING));
}

#[test]
fn results_are_told_in_words() {
    let done = Imported { folders: vec![counted("/a", 2, 1, 0)], accounts: 1, teams: 2, ..Imported::default() };
    let (title, more) = summary(&done).unwrap();
    assert_eq!((title.as_str(), more), ("대화 3개를 가져왔어요.", vec!["계정 1개, 팀 2개도 함께 가져왔어요.".to_owned()]));

    let done = Imported { folders: vec![counted("/a", 1, 0, 2)], failed: vec!["/b: 이유".into()], ..Imported::default() };
    let (_, more) = summary(&done).unwrap();
    assert!(more[0].starts_with("대화 2개는"));
    assert_eq!(more[1..], ["가져오지 못한 항목이 1개 있어요.", HINT]);
    assert_eq!(summary(&Imported::default()), None);
}
