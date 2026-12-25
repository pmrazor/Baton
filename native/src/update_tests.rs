//! The updates against a pretend updater, in the real window.

use std::{
    cell::{Cell, RefCell},
    prelude::v1::test,
};

use baton_model::AppState;
use gpui_component::Root;

use super::*;
use crate::{
    code::{Doc, tests::TempFolder},
    dialog_keys::press_enter,
    shell,
    shell_demo::sample,
    shell_menu,
    shell_saved::Saved,
    store::{
        Store,
        tests::{self as backend, FakeApi, Later},
    },
};

type Check = Later<Result<Option<Release>, String>>;

struct FakeUpdater {
    kind: InstallKind,
    exits: bool,
    checks: RefCell<Vec<Check>>,
    downloads: Cell<usize>,
    /// The next step of the running download.
    download: Later<Download>,
    installs: RefCell<Vec<Later<Result<(), String>>>>,
    store: Option<Rc<FakeApi>>,
}

impl UpdateApi for FakeUpdater {
    fn kind(&self) -> InstallKind {
        self.kind
    }
    fn exits_to_install(&self) -> bool {
        self.exits
    }
    fn restart_path(&self) -> Option<PathBuf> {
        Some("/Applications/Baton Preview.app".into())
    }
    fn check(&self) -> Reply<Result<Option<Release>, String>> {
        let reply = Later::new();
        self.checks.borrow_mut().push(reply.clone());
        Box::pin(reply)
    }
    fn download(&self) -> NextDownload {
        self.downloads.set(self.downloads.get() + 1);
        let step = self.download.clone();
        Box::new(move || Box::pin(step.clone()))
    }
    fn install(&self) -> Reply<Result<(), String>> {
        if let Some(store) = &self.store {
            store.calls.borrow_mut().push("install".into());
        }
        let reply = Later::new();
        self.installs.borrow_mut().push(reply.clone());
        Box::pin(reply)
    }
}

fn fake(kind: InstallKind) -> FakeUpdater {
    FakeUpdater {
        kind,
        exits: false,
        checks: RefCell::default(),
        downloads: Cell::default(),
        download: Later::new(),
        installs: RefCell::default(),
        store: None,
    }
}

fn release(version: &str) -> Release {
    Release { version: version.into(), notes: Some("고친 것들".into()) }
}

/// The sample's conversations without any work going on.
fn quiet() -> AppState {
    let mut state = sample();
    for session in &mut state.sessions {
        session.busy = false;
        session.tasks.clear();
    }
    state
}

struct Opened {
    api: Rc<FakeUpdater>,
    frame: Entity<Frame>,
    updates: Entity<Updates>,
}

fn open(api: FakeUpdater, state: AppState, cx: &mut TestAppContext) -> (Opened, &mut VisualTestContext) {
    let store = cx.new(|_| Store::offline(state));
    show(api, store, cx)
}

fn show(api: FakeUpdater, store: Entity<Store>, cx: &mut TestAppContext) -> (Opened, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let api = Rc::new(api);
    let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
    cx.update(|cx| shell_menu::install(&frame, cx));
    let updates = frame.read_with(cx, |frame, _| frame.updates.clone());
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = shell::test_view(frame.clone(), window, cx);
        Root::new(view, window, cx)
    });
    updates.update(cx, |updates, cx| updates.connect(api.clone(), cx));
    cx.run_until_parked();
    (Opened { api, frame, updates }, cx)
}

impl Opened {
    fn wait(&self, time: Duration, cx: &mut VisualTestContext) {
        cx.executor().advance_clock(time);
        cx.run_until_parked();
    }

    fn checks(&self) -> usize {
        self.api.checks.borrow().len()
    }

    fn answer(&self, result: Result<Option<Release>, String>, cx: &mut VisualTestContext) {
        self.api.checks.borrow().last().expect("a check runs").give(result);
        cx.run_until_parked();
    }

    fn find(&self, version: &str, cx: &mut VisualTestContext) {
        cx.dispatch_action(shell_menu::CheckUpdate);
        cx.run_until_parked();
        self.answer(Ok(Some(release(version))), cx);
    }

    fn give(&self, download: Download, cx: &mut VisualTestContext) {
        self.api.download.give(download);
        cx.run_until_parked();
    }

    fn step(&self, cx: &mut VisualTestContext) -> Option<Step> {
        self.updates.read_with(cx, |updates, _| updates.step().cloned())
    }

    fn shown(&self, cx: &mut VisualTestContext) -> bool {
        cx.debug_bounds("update-card").is_some()
    }

    fn click(&self, selector: &'static str, cx: &mut VisualTestContext) {
        let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
        cx.simulate_click(place, Modifiers::default());
        cx.run_until_parked();
    }

    fn installs(&self) -> usize {
        self.api.installs.borrow().len()
    }

    fn asking(&self, cx: &mut VisualTestContext) -> bool {
        let open = cx.update(|window, cx| window.has_active_dialog(cx));
        assert_eq!(self.frame.read_with(cx, |frame, _| frame.asking), open);
        open
    }

    fn notifications(&self, cx: &mut VisualTestContext) -> usize {
        cx.update(|window, cx| window.notifications(cx).len())
    }
}

#[gpui::test]
fn it_looks_by_itself_soon_and_then_every_few_hours(cx: &mut TestAppContext) {
    let (app, cx) = open(fake(InstallKind::Installed), quiet(), cx);
    assert_eq!(app.checks(), 0);
    app.wait(FIRST_CHECK, cx);
    assert_eq!(app.checks(), 1);
    app.answer(Err("인터넷이 없어요.".into()), cx);
    assert_eq!((app.shown(cx), app.notifications(cx)), (false, 0), "failing quietly");
    app.wait(NEXT_CHECK, cx);
    assert_eq!(app.checks(), 2);
    app.answer(Ok(None), cx);
    assert_eq!((app.shown(cx), app.notifications(cx)), (false, 0));
    app.wait(NEXT_CHECK, cx);
    app.answer(Ok(Some(release("0.2.0"))), cx);
    assert!(app.shown(cx));
}

#[gpui::test]
fn a_development_build_looks_only_when_asked_and_never_installs(cx: &mut TestAppContext) {
    let (app, cx) = open(fake(InstallKind::Dev), quiet(), cx);
    app.wait(NEXT_CHECK * 2, cx);
    assert_eq!(app.checks(), 0);
    app.find("0.2.0", cx);
    app.click("update-go", cx);
    assert_eq!(app.api.downloads.get(), 0);
    assert_eq!(cx.opened_url().as_deref(), Some(RELEASES_URL));
}

#[gpui::test]
fn a_package_only_points_at_the_release_page(cx: &mut TestAppContext) {
    let (app, cx) = open(fake(InstallKind::Package), quiet(), cx);
    app.wait(FIRST_CHECK, cx);
    app.answer(Ok(Some(release("0.2.0"))), cx);
    app.click("update-go", cx);
    app.updates.update(cx, |updates, cx| updates.download(cx));
    assert_eq!((app.api.downloads.get(), app.step(cx)), (0, Some(Step::Available)));
    assert_eq!(cx.opened_url().as_deref(), Some(RELEASES_URL));
}

#[gpui::test]
fn a_check_from_the_menu_answers_in_any_case(cx: &mut TestAppContext) {
    let (app, cx) = open(fake(InstallKind::Installed), quiet(), cx);
    // Joins the automatic one that already runs.
    app.wait(FIRST_CHECK, cx);
    cx.dispatch_action(shell_menu::CheckUpdate);
    cx.run_until_parked();
    assert_eq!(app.checks(), 1);
    assert!(app.shown(cx), "says that it is looking");
    app.answer(Ok(None), cx);
    assert_eq!((app.shown(cx), app.notifications(cx)), (false, 1));
    cx.dispatch_action(shell_menu::CheckUpdate);
    cx.run_until_parked();
    app.answer(Err("업데이트 서버에 연결하지 못했어요.".into()), cx);
    assert_eq!((app.shown(cx), app.notifications(cx)), (false, 2));
}

#[gpui::test]
fn later_hides_this_version_until_the_next_start(cx: &mut TestAppContext) {
    let (app, cx) = open(fake(InstallKind::Installed), quiet(), cx);
    app.wait(FIRST_CHECK, cx);
    app.answer(Ok(Some(release("0.2.0"))), cx);
    app.click("update-later", cx);
    assert!(!app.shown(cx));
    app.wait(NEXT_CHECK, cx);
    app.answer(Ok(Some(release("0.2.0"))), cx);
    assert!(!app.shown(cx));
    app.wait(NEXT_CHECK, cx);
    app.answer(Ok(Some(release("0.3.0"))), cx);
    assert!(app.shown(cx), "another version is news");
    app.click("update-later", cx);
    app.find("0.3.0", cx);
    assert!(app.shown(cx), "the user looked for it");
}

#[gpui::test]
fn a_failed_download_can_be_tried_again(cx: &mut TestAppContext) {
    let (app, cx) = open(fake(InstallKind::Installed), quiet(), cx);
    let restarted = cx.update(|_, cx| {
        let restarted = Rc::new(Cell::new(0));
        let count = restarted.clone();
        cx.on_app_restart(move |_| count.set(count.get() + 1)).detach();
        restarted
    });
    app.find("0.2.0", cx);
    app.click("update-go", cx);
    assert_eq!(app.step(cx), Some(Step::Downloading(None)));
    app.give(Download::Progress(Some(42)), cx);
    assert_eq!(app.step(cx), Some(Step::Downloading(Some(42))));
    app.wait(NEXT_CHECK, cx);
    assert_eq!(app.checks(), 1, "no check in between");
    app.give(Download::Done(Err("연결이 끊겼어요.".into())), cx);
    assert_eq!(app.step(cx), Some(Step::Failed("연결이 끊겼어요.".into())));
    app.wait(NEXT_CHECK, cx);
    assert_eq!(app.checks(), 1, "the error stays to be read");

    app.click("update-go", cx);
    assert_eq!(app.api.downloads.get(), 2);
    app.give(Download::Done(Ok(())), cx);
    // Nothing is at stake, so there is no question.
    assert_eq!((app.asking(cx), app.installs(), app.step(cx)), (false, 1, Some(Step::Installing)));
    app.api.installs.borrow()[0].give(Err("설치하지 못했어요.".into()));
    cx.run_until_parked();
    assert_eq!((app.step(cx), restarted.get()), (Some(Step::Failed("설치하지 못했어요.".into())), 0));

    app.click("update-go", cx);
    app.give(Download::Done(Ok(())), cx);
    app.api.installs.borrow()[1].give(Ok(()));
    cx.run_until_parked();
    assert_eq!(restarted.get(), 1);
}

#[gpui::test]
fn working_agents_are_asked_about_before_installing(cx: &mut TestAppContext) {
    let (app, cx) = open(fake(InstallKind::Installed), sample(), cx);
    app.find("0.2.0", cx);
    app.click("update-go", cx);
    app.give(Download::Done(Ok(())), cx);
    assert_eq!((app.asking(cx), app.installs()), (true, 0));
    let note = cx.update(|_, cx| at_stake(&app.frame, cx)).unwrap();
    assert!(note.contains("에이전트가 일하고 있어요"), "{note}");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!((app.asking(cx), app.installs(), app.step(cx)), (false, 0, Some(Step::Ready)));

    app.click("update-go", cx);
    assert!(app.asking(cx));
    // The focus starts on "취소".
    press_enter(cx);
    assert_eq!((app.asking(cx), app.installs()), (false, 0));

    app.click("update-go", cx);
    cx.simulate_keystrokes("tab");
    press_enter(cx);
    assert_eq!((app.asking(cx), app.installs()), (false, 1));
}

#[gpui::test]
fn unsaved_files_are_asked_about_before_installing(cx: &mut TestAppContext) {
    let folder = TempFolder::new("update-unsaved", &[("a.rs", "")]);
    let mut state = quiet();
    state.workspace = Some(folder.path().to_owned());
    state.workspaces.push(folder.path().to_owned());
    let (app, cx) = open(fake(InstallKind::Installed), state, cx);
    let code = app.frame.read_with(cx, |frame, _| frame.code.clone());
    code.update(cx, |code, cx| code.open(Doc::file("a.rs"), None, cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| at_stake(&app.frame, cx)), None);
    code.update(cx, |code, cx| code.set_dirty(folder.path(), &Doc::file("a.rs"), true, cx));
    app.find("0.2.0", cx);
    app.click("update-go", cx);
    app.give(Download::Done(Ok(())), cx);
    assert_eq!((app.asking(cx), app.installs()), (true, 0));
    let note = cx.update(|_, cx| at_stake(&app.frame, cx)).unwrap();
    assert_eq!(note, "a.rs 파일에서 고친 내용이 사라져요.");
}

#[gpui::test]
fn an_installer_that_ends_the_app_starts_after_everything_has_stopped(cx: &mut TestAppContext) {
    let store_api = backend::fake();
    let store = backend::open(&store_api, None, cx);
    let api = FakeUpdater { exits: true, store: Some(store_api.clone()), ..fake(InstallKind::Installed) };
    let (app, cx) = show(api, store, cx);
    app.find("0.2.0", cx);
    app.click("update-go", cx);
    assert!(store_api.calls.borrow().is_empty(), "the download interrupts nothing");
    app.give(Download::Done(Ok(())), cx);
    assert_eq!(*store_api.calls.borrow(), ["shutdown", "install"]);
}

#[test]
fn versions_read_like_in_the_other_app() {
    for (version, text) in [
        ("0.1.3", "0.1.3"),
        ("0.1.0-alpha.2", "0.1.0 Alpha 2"),
        ("0.1.0-beta", "0.1.0 Beta"),
        ("1.0.0-rc1", "1.0.0 Rc 1"),
        ("1.0.0-12", "1.0.0-12"),
    ] {
        assert_eq!(format_version(version), text);
    }
}
