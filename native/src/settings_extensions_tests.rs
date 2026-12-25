//! The panel, and the one with the themes, against a pretend backend.

use std::{cell::RefCell, prelude::v1::test};

use gpui::TestAppContext;
use gpui_component::Root;

use super::*;
use crate::{settings_look::LookPanel, store::tests::Later, theme, themes::tests::extension};

#[derive(Default)]
struct FakeApi {
    calls: RefCell<Vec<String>>,
    registries: RefCell<Vec<Later<Result<Registry, String>>>>,
    changes: RefCell<Vec<Later<Result<(), String>>>>,
    installed: RefCell<Vec<InstalledExtension>>,
}

impl FakeApi {
    fn change(&self, call: String) -> Reply<Result<(), String>> {
        self.calls.borrow_mut().push(call);
        let reply = Later::new();
        self.changes.borrow_mut().push(reply.clone());
        Box::pin(reply)
    }
}

impl ExtensionsApi for FakeApi {
    fn registry(&self, url: String) -> Reply<Result<Registry, String>> {
        self.calls.borrow_mut().push(format!("registry {url}"));
        let reply = Later::new();
        self.registries.borrow_mut().push(reply.clone());
        Box::pin(reply)
    }
    fn install(&self, url: String, id: String) -> Reply<Result<(), String>> {
        self.change(format!("install {id} from {url}"))
    }
    fn uninstall(&self, id: String) -> Reply<Result<(), String>> {
        self.change(format!("uninstall {id}"))
    }
    fn enable(&self, id: String, enabled: bool) -> Reply<Result<(), String>> {
        self.change(format!("enable {id} {enabled}"))
    }
    fn installed(&self) -> Reply<Result<Vec<InstalledExtension>, String>> {
        let list = self.installed.borrow().clone();
        Box::pin(async move { Ok(list) })
    }
}

/// The repository's own list.
fn registry() -> Registry {
    serde_json::from_str(include_str!("../../extensions/index.json")).unwrap()
}

fn open(api: Rc<FakeApi>, cx: &mut TestAppContext) -> (Entity<ExtensionsPanel>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let mut panel = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        theme::apply(window, cx);
        let view = cx.new(|cx| ExtensionsPanel::new(Some(api), window, cx));
        panel = Some(view.clone());
        Root::new(view, window, cx)
    });
    cx.simulate_resize(size(px(700.), px(2000.)));
    cx.run_until_parked();
    (panel.unwrap(), cx)
}

fn shown(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} isn't there")).center();
    cx.simulate_click(place, Modifiers::default());
    cx.run_until_parked();
}

#[test]
fn versions_compare_by_number() {
    assert!(is_newer("1.10.0", "1.9.9") && is_newer("v2.0.0", "1.0.0-beta"));
    assert!(!is_newer("1.0.0", "1.0.0") && !is_newer("1.0", "0.1.0") && !is_newer("2.0.0", "next") && !is_newer("1.0.0.1", "0.1.0"));
}

#[gpui::test]
fn the_list_loads_and_can_be_searched(cx: &mut TestAppContext) {
    let api = Rc::new(FakeApi::default());
    let (panel, cx) = open(api.clone(), cx);
    assert!(shown("list-loading", cx));
    assert_eq!(*api.calls.borrow(), [format!("registry {DEFAULT_REGISTRY}")]);
    api.registries.borrow()[0].give(Ok(registry()));
    cx.run_until_parked();
    assert!(!shown("list-loading", cx) && shown("listed-theme-nord", cx) && shown("listed-theme-dracula", cx));
    assert!(!shown("listed-lang-go", cx), "grammars are of no use here");

    let search = panel.read_with(cx, |panel, _| panel.search.clone());
    cx.update(|window, cx| search.update(cx, |search, cx| search.focus(window, cx)));
    cx.simulate_input("NORD");
    cx.run_until_parked();
    assert!(shown("listed-theme-nord", cx) && !shown("listed-theme-dracula", cx));
    cx.simulate_input("zzz");
    cx.run_until_parked();
    assert!(shown("list-empty", cx));

    // Opened again, it is there at once.
    let calls = api.calls.borrow().len();
    cx.update(|window, cx| cx.new(|cx| ExtensionsPanel::new(Some(api.clone()), window, cx)));
    assert_eq!(api.calls.borrow().len(), calls);
}

#[gpui::test]
fn offline_the_last_list_stays(cx: &mut TestAppContext) {
    let api = Rc::new(FakeApi::default());
    let (_, cx) = open(api.clone(), cx);
    api.registries.borrow()[0].give(Err("연결할 수 없어요.".into()));
    cx.run_until_parked();
    assert!(shown("load-error", cx) && !shown("list-loading", cx) && !shown("list-empty", cx));

    click("extensions-refresh", cx);
    assert!(shown("list-loading", cx) && !shown("load-error", cx));
    api.registries.borrow()[1].give(Ok(registry()));
    cx.run_until_parked();
    assert!(shown("listed-theme-nord", cx) && !shown("load-error", cx));

    click("extensions-refresh", cx);
    api.registries.borrow()[2].give(Err("연결할 수 없어요.".into()));
    cx.run_until_parked();
    assert!(shown("load-error", cx) && shown("listed-theme-nord", cx));
}

#[gpui::test]
fn a_theme_is_installed_updated_turned_off_and_removed(cx: &mut TestAppContext) {
    let api = Rc::new(FakeApi::default());
    let (_, cx) = open(api.clone(), cx);
    api.registries.borrow()[0].give(Ok(registry()));
    cx.run_until_parked();
    api.calls.borrow_mut().clear();
    let finish = |result: Result<(), String>, cx: &mut VisualTestContext| {
        api.changes.borrow_mut().remove(0).give(result);
        cx.run_until_parked();
    };

    click("listed-install-theme-nord", cx);
    click("listed-install-theme-nord", cx);
    assert_eq!(*api.calls.borrow(), [format!("install theme-nord from {DEFAULT_REGISTRY}")], "one at a time");
    finish(Err("파일 크기가 달라요".into()), cx);
    assert!(shown("action-error", cx) && !shown("theme-installed", cx));

    click("listed-install-theme-nord", cx);
    let mut old = extension("theme-nord");
    old.manifest.version = "0.9.0".into();
    *api.installed.borrow_mut() = vec![old, extension("lang-go")];
    finish(Ok(()), cx);
    assert!(!shown("action-error", cx) && shown("theme-installed", cx));
    assert!(shown("installed-theme-nord", cx) && !shown("installed-lang-go", cx));
    assert!(shown("listed-update-theme-nord", cx) && !shown("listed-install-theme-nord", cx));

    click("installed-update-theme-nord", cx);
    *api.installed.borrow_mut() = vec![extension("theme-nord")];
    finish(Ok(()), cx);
    assert!(!shown("installed-update-theme-nord", cx) && !shown("listed-update-theme-nord", cx));

    api.calls.borrow_mut().clear();
    click("installed-toggle-theme-nord", cx);
    api.installed.borrow_mut()[0].enabled = false;
    finish(Ok(()), cx);
    assert!(cx.update(|_, cx| themes::entries(cx).is_empty()));
    click("installed-toggle-theme-nord", cx);
    api.installed.borrow_mut()[0].enabled = true;
    finish(Ok(()), cx);
    click("installed-delete-theme-nord", cx);
    api.installed.borrow_mut().clear();
    finish(Ok(()), cx);
    assert_eq!(*api.calls.borrow(), ["enable theme-nord false", "enable theme-nord true", "uninstall theme-nord"]);
    assert!(!shown("installed-theme-nord", cx) && shown("listed-install-theme-nord", cx));
}

#[gpui::test]
fn another_registry_is_remembered(cx: &mut TestAppContext) {
    let api = Rc::new(FakeApi::default());
    let (panel, cx) = open(api.clone(), cx);
    let address = panel.read_with(cx, |panel, _| panel.address.clone());
    cx.update(|window, cx| {
        address.update(cx, |address, cx| {
            address.set_value(" /tmp/index.json ", window, cx);
            address.focus(window, cx);
        })
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(api.calls.borrow().last().unwrap(), "registry /tmp/index.json");
    // The answer for the first address comes too late.
    api.registries.borrow()[0].give(Ok(registry()));
    cx.run_until_parked();
    assert!(shown("list-loading", cx));
    api.registries.borrow()[1].give(Ok(Registry { version: 1, extensions: Vec::new() }));
    cx.run_until_parked();
    assert!(shown("list-empty", cx));
    cx.update(|_, cx| assert_eq!(Prefs::get(REGISTRY, cx), json!("/tmp/index.json")));
}

#[gpui::test]
fn the_look_tab_offers_the_installed_themes(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        theme::apply(window, cx);
        Root::new(cx.new(|cx| LookPanel::new(window, cx)), window, cx)
    });
    cx.run_until_parked();
    assert!(shown("theme-hint", cx) && shown("theme-light-default", cx) && shown("theme-dark-default", cx));

    let api = Rc::new(FakeApi::default());
    *api.installed.borrow_mut() = vec![extension("theme-nord")];
    cx.update(|_, cx| themes::reload(&(api as _), cx).detach());
    cx.run_until_parked();
    assert!(!shown("theme-hint", cx) && !shown("theme-light-credit", cx));
    click("theme-light-theme-nord:nord", cx);
    assert!(shown("theme-light-credit", cx) && !shown("theme-dark-credit", cx));
    assert!(cx.update(|_, cx| tokens(cx).bg == rgb(0x2e3440)));
    click("theme-light-default", cx);
    assert!(cx.update(|_, cx| tokens(cx).bg == rgb(0xffffff)));
}
