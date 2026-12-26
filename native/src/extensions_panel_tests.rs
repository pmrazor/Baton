//! The extensions view, the pages and the settings' tab against a pretend backend, in the whole window.

use std::{cell::RefCell, prelude::v1::test, rc::Rc};

use baton_core::{
    extensions::{InstalledExtension, Registry, RegistryEntry},
    lang_servers::{ServerSource, ServerSpec, ServerStatus},
};
use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use gpui_component::{Root, WindowExt as _};
use serde_json::json;

use super::*;
use crate::{
    code::tests::TempFolder,
    extensions_store::{DEFAULT_REGISTRY, ExtensionsApi, REGISTRY, ServersChanged},
    panes::Zone,
    prefs::Prefs,
    settings::OpenSettings,
    shell_demo::sample,
    shell_frame::SideView,
    shell_menu,
    shell_saved::Saved,
    store::{Store, tests::Later},
    store_api::Reply,
    themes::{self, tests::extension},
};

type Done = Later<Result<(), String>>;

#[derive(Default)]
pub struct FakeApi {
    pub calls: RefCell<Vec<String>>,
    registries: RefCell<Vec<Later<Result<Registry, String>>>>,
    /// Changes that wait for an answer, oldest first.
    changes: RefCell<Vec<Done>>,
    pub installed: RefCell<Vec<InstalledExtension>>,
    pub files: RefCell<std::collections::HashMap<(String, String), String>>,
    servers: RefCell<Vec<ServerStatus>>,
    /// What waits for an answer, oldest first: the folder or the id with its reply.
    pub loads: RefCell<Vec<Later<Result<String, String>>>>,
    pub syncs: RefCell<Vec<Later<Result<bool, String>>>>,
    pub creates: RefCell<Vec<Later<Result<String, String>>>>,
}

impl FakeApi {
    fn change(&self, call: String) -> Reply<Result<(), String>> {
        self.calls.borrow_mut().push(call);
        let reply = Done::new();
        self.changes.borrow_mut().push(reply.clone());
        Box::pin(reply)
    }

    fn ask<T: Clone>(&self, call: String, waiting: &RefCell<Vec<Later<T>>>) -> Later<T> {
        self.calls.borrow_mut().push(call);
        let reply = Later::new();
        waiting.borrow_mut().push(reply.clone());
        reply
    }

    pub fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.borrow_mut())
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
        assert_eq!(url, DEFAULT_REGISTRY);
        self.change(format!("install {id}"))
    }
    fn load_dev(&self, folder: String) -> Reply<Result<String, String>> {
        Box::pin(self.ask(format!("load {folder}"), &self.loads))
    }
    fn sync_dev(&self, id: String) -> Reply<Result<bool, String>> {
        Box::pin(self.ask(format!("sync {id}"), &self.syncs))
    }
    fn create(&self, parent: String, id: String, name: String) -> Reply<Result<String, String>> {
        Box::pin(self.ask(format!("create {parent} {id} {name}"), &self.creates))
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
    fn read_file(&self, id: String, path: String) -> Reply<Result<String, String>> {
        let found = self.files.borrow().get(&(id, path)).cloned();
        Box::pin(async move { found.ok_or_else(|| "파일을 찾을 수 없어요.".to_owned()) })
    }
    fn servers(&self) -> Reply<Result<Vec<ServerStatus>, String>> {
        let list = self.servers.borrow().clone();
        Box::pin(async move { Ok(list) })
    }
    fn install_server(&self, extension: String, server: String) -> Reply<Result<(), String>> {
        self.change(format!("install server {extension}/{server}"))
    }
    fn uninstall_server(&self, extension: String, server: String) -> Reply<Result<(), String>> {
        self.change(format!("uninstall server {extension}/{server}"))
    }
}

fn spec() -> serde_json::Value {
    json!({
        "id": "rust-analyzer",
        "name": "rust-analyzer",
        "languages": [{ "id": "rust", "extensions": [".rs"], "filenames": [] }],
        "command": { "program": "rust-analyzer" },
        "install": { "npm": { "packages": { "rust-analyzer-bin": "1.2.3" }, "bin": "rust-analyzer" } }
    })
}

/// The extension with a language server, as it is when installed.
fn rust() -> InstalledExtension {
    let manifest = json!({
        "id": "lang-rust", "name": "Rust", "version": "1.0.0", "publisher": "baton",
        "description": "Rust language server", "author": "rust-lang", "license": "MIT",
        "homepage": "https://rust-analyzer.github.io",
        "contributes": { "languageServers": [spec()] }
    });
    InstalledExtension { manifest: serde_json::from_value(manifest).unwrap(), enabled: true, installed_at: 1, source: String::new() }
}

fn server(source: ServerSource) -> ServerStatus {
    let spec: ServerSpec = serde_json::from_value(spec()).unwrap();
    let size = Some(3 * 1024 * 1024);
    ServerStatus { extension: "lang-rust".into(), spec, enabled: true, source, can_install: true, blocked: None, size }
}

fn own(version: &str, outdated: bool) -> ServerSource {
    ServerSource::Installed { version: version.into(), outdated }
}

/// The repository's own list, with one made-up language server instead of the real ones, so the list
/// fits in the window however many there are.
fn registry() -> Registry {
    let mut registry: Registry = serde_json::from_str(include_str!("../../extensions/index.json")).unwrap();
    let rust: RegistryEntry = serde_json::from_value(json!({
        "id": "lang-rust", "name": "Rust", "version": "1.0.0", "publisher": "baton",
        "description": "Rust language server", "kinds": ["languageServers"],
        "keywords": ["rust", ".rs", "Cargo.toml"], "files": []
    }))
    .unwrap();
    registry.extensions.retain(|entry| !entry.id.starts_with("lsp-"));
    registry.extensions.push(rust);
    registry
}

pub struct App<'a> {
    pub api: Rc<FakeApi>,
    pub frame: Entity<Frame>,
    /// What `ServersChanged` said, each time.
    changed: Rc<RefCell<Vec<usize>>>,
    pub folder: TempFolder,
    pub cx: &'a mut VisualTestContext,
}

/// The window with a folder (or without), the backend connected and nothing answered yet.
pub fn open<'a>(name: &str, folder_open: bool, installed: Vec<InstalledExtension>, cx: &'a mut TestAppContext) -> App<'a> {
    cx.update(gpui_component::init);
    let folder = TempFolder::new(name, &[("main.rs", "fn main() {}\n")]);
    let mut state = sample();
    let old = state.workspace.replace(folder.path().to_owned()).unwrap();
    state.workspaces.iter_mut().filter(|path| **path == old).for_each(|path| *path = folder.path().to_owned());
    state.sessions.iter_mut().filter(|s| s.cwd == old).for_each(|s| s.cwd = folder.path().to_owned());
    if !folder_open {
        state.workspace = None;
    }
    let store = cx.new(|_| Store::offline(state));
    let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
    let api = Rc::new(FakeApi::default());
    *api.installed.borrow_mut() = installed;
    let changed = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        shell_menu::install_with(&frame, false, cx);
        let extensions = frame.read(cx).extensions.clone();
        let changed = changed.clone();
        cx.subscribe(&extensions, move |_, ServersChanged(servers), _| changed.borrow_mut().push(servers.len())).detach();
        extensions.update(cx, |extensions, cx| extensions.connect(api.clone(), cx));
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let shell = crate::shell::test_view(frame.clone(), window, cx);
        Root::new(shell, window, cx)
    });
    cx.update(|window, _| window.activate_window());
    cx.simulate_resize(size(px(1400.), px(1600.)));
    cx.run_until_parked();
    App { api, frame, changed, folder, cx }
}

impl App<'_> {
    pub fn shown(&mut self, selector: &str) -> bool {
        self.cx.debug_bounds(selector.to_owned().leak()).is_some()
    }

    #[track_caller]
    pub fn click(&mut self, selector: &str) {
        let selector: &'static str = selector.to_owned().leak();
        let place = self.cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} isn't there")).center();
        self.cx.simulate_click(place, Modifiers::default());
        self.cx.run_until_parked();
    }

    pub fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    /// Presses the dialog's "설치", which comes after "취소" where the focus starts.
    fn agree(&mut self) {
        self.keys("tab");
        crate::dialog_keys::press_enter(self.cx);
    }

    pub fn show_view(&mut self) {
        self.frame.update(self.cx, |frame, cx| frame.go_to_side(SideView::Extensions, cx));
        self.cx.run_until_parked();
    }

    /// The view, with the list there.
    pub fn with_list(&mut self) {
        self.show_view();
        self.answer_list(Ok(registry()));
        self.api.take_calls();
    }

    pub fn answer_list(&mut self, list: Result<Registry, String>) {
        self.api.registries.borrow().last().unwrap().give(list);
        self.cx.run_until_parked();
    }

    /// Answers the change that waits longest.
    #[track_caller]
    pub fn finish(&mut self, result: Result<(), String>) {
        assert!(!self.api.changes.borrow().is_empty(), "nothing waits");
        self.api.changes.borrow_mut().remove(0).give(result);
        self.cx.run_until_parked();
    }

    pub fn dialog(&mut self) -> bool {
        self.cx.update(|window, cx| window.has_active_dialog(cx))
    }

    pub fn busy(&mut self, id: &str) -> Option<Busy> {
        self.frame.read_with(self.cx, |frame, cx| frame.extensions.read(cx).busy(id))
    }

    fn open_file(&mut self, path: &str) {
        let code = self.frame.read_with(self.cx, |frame, _| frame.code.clone());
        code.update(self.cx, |code, cx| code.open(Doc::file(path), None, cx));
        self.cx.run_until_parked();
    }

    pub fn front(&mut self) -> Option<Doc> {
        self.frame.read_with(self.cx, |frame, cx| frame.code.read(cx).front().cloned())
    }

    /// Installs `lang-rust` up to the point where its server is looked at.
    fn install_rust(&mut self, source: ServerSource, blocked: Option<&str>) {
        self.click("install-lang-rust");
        assert_eq!(self.api.take_calls(), ["install lang-rust"]);
        assert_eq!(self.busy("lang-rust"), Some(Busy::Install));
        *self.api.installed.borrow_mut() = vec![rust()];
        let mut status = server(source);
        status.blocked = blocked.map(str::to_owned);
        status.can_install = blocked.is_none();
        *self.api.servers.borrow_mut() = vec![status];
        self.finish(Ok(()));
    }
}

#[gpui::test]
fn the_list_is_fetched_when_first_shown_and_sorted_into_sections(cx: &mut TestAppContext) {
    let mut old = extension("theme-nord");
    old.manifest.version = "0.9.0".into();
    let mut app = open("ext-sections", true, vec![old, extension("lang-go")], cx);
    assert!(app.api.take_calls().is_empty(), "what is installed is read without the list");
    assert_eq!(*app.changed.borrow(), [0]);

    app.show_view();
    assert_eq!(app.api.take_calls(), [format!("registry {DEFAULT_REGISTRY}")]);
    assert!(app.shown("list-loading") && app.shown("installed-theme-nord") && !app.shown("installed-lang-go"));
    app.answer_list(Ok(registry()));
    assert!(!app.shown("list-loading") && app.shown("updates-count") && app.shown("update-theme-nord"));
    assert!(app.shown("browse-theme-dracula") && app.shown("browse-lang-rust") && !app.shown("browse-theme-nord"));
    assert!(!app.shown("browse-lang-go"), "grammars are of no use here");
    assert!(!app.shown("section-recommended"));

    app.open_file("main.rs");
    assert!(app.shown("section-recommended") && app.shown("recommended-lang-rust") && !app.shown("browse-lang-rust"));
    app.click("section-browse");
    assert!(!app.shown("browse-theme-dracula") && app.shown("recommended-lang-rust"));
    app.click("section-browse");

    // Hidden and shown again, nothing is fetched.
    app.frame.update(app.cx, |frame, cx| frame.toggle_side(cx));
    app.cx.run_until_parked();
    app.show_view();
    assert!(app.api.take_calls().is_empty());
}

#[gpui::test]
fn search_goes_by_name_description_publisher_and_keywords(cx: &mut TestAppContext) {
    let mut app = open("ext-search", true, vec![extension("theme-nord")], cx);
    app.with_list();
    // The view was given the keys, which its search box has.
    app.cx.simulate_input("CARGO.toml");
    app.cx.run_until_parked();
    assert!(app.shown("browse-lang-rust") && !app.shown("installed-theme-nord") && !app.shown("section-installed"));
    app.keys("secondary-a");
    app.cx.simulate_input("theme");
    app.cx.run_until_parked();
    assert!(app.shown("installed-theme-nord") && app.shown("browse-theme-dracula") && !app.shown("browse-lang-rust"));
    assert!(app.cx.debug_bounds("installed-theme-nord").unwrap().top() < app.cx.debug_bounds("browse-theme-dracula").unwrap().top());
    app.keys("secondary-a");
    app.cx.simulate_input("zzz");
    app.cx.run_until_parked();
    assert!(app.shown("list-none"));
}

#[gpui::test]
fn offline_the_installed_ones_can_still_be_used(cx: &mut TestAppContext) {
    let mut app = open("ext-offline", true, vec![extension("theme-nord")], cx);
    app.show_view();
    app.answer_list(Err("연결할 수 없어요.".into()));
    assert!(app.shown("load-error") && app.shown("installed-theme-nord") && app.shown("manage-theme-nord"));
    assert!(!app.shown("list-loading") && !app.shown("list-empty"));

    app.click("list-retry");
    assert!(app.shown("list-loading") && !app.shown("load-error"));
    app.answer_list(Ok(registry()));
    assert!(app.shown("browse-theme-dracula") && !app.shown("load-error"));

    app.click("extensions-refresh");
    app.answer_list(Err("연결할 수 없어요.".into()));
    assert!(app.shown("load-error") && app.shown("browse-theme-dracula"), "the last list stays");
    app.click("extensions-settings");
    assert!(app.dialog());
}

#[gpui::test]
fn a_theme_is_installed_updated_turned_off_and_removed(cx: &mut TestAppContext) {
    let mut app = open("ext-theme", true, Vec::new(), cx);
    app.with_list();

    app.click("install-theme-nord");
    assert!(!app.shown("install-theme-nord"), "one at a time");
    assert_eq!(app.api.take_calls(), ["install theme-nord"]);
    app.finish(Err("파일 크기가 달라요".into()));
    assert!(app.shown("problem-theme-nord") && app.shown("install-theme-nord"));

    app.click("retry-theme-nord");
    let mut old = extension("theme-nord");
    old.manifest.version = "0.9.0".into();
    *app.api.installed.borrow_mut() = vec![old];
    app.finish(Ok(()));
    assert!(!app.shown("problem-theme-nord") && app.shown("installed-theme-nord") && !app.dialog());
    assert_eq!(app.cx.update(|_, cx| themes::entries(cx).len()), 1);

    app.click("update-theme-nord");
    *app.api.installed.borrow_mut() = vec![extension("theme-nord")];
    app.finish(Ok(()));
    assert!(!app.shown("update-theme-nord"));
    app.api.take_calls();

    // The menu of the gear: turn off or on, and delete.
    app.click("manage-theme-nord");
    app.keys("down enter");
    app.api.installed.borrow_mut()[0].enabled = false;
    app.finish(Ok(()));
    assert!(app.cx.update(|_, cx| themes::entries(cx).is_empty()));
    app.click("manage-theme-nord");
    app.keys("down enter");
    app.api.installed.borrow_mut()[0].enabled = true;
    app.finish(Ok(()));
    app.click("manage-theme-nord");
    app.keys("down down enter");
    app.api.installed.borrow_mut().clear();
    app.finish(Ok(()));
    assert_eq!(app.api.take_calls(), ["enable theme-nord false", "enable theme-nord true", "uninstall theme-nord"]);
    assert!(!app.shown("installed-theme-nord") && app.shown("install-theme-nord"));
    assert_eq!(app.changed.borrow().len(), 6, "once at the start and after each change");
}

#[gpui::test]
fn a_server_is_downloaded_after_asking_once(cx: &mut TestAppContext) {
    let mut app = open("ext-server", true, Vec::new(), cx);
    app.with_list();
    app.install_rust(ServerSource::Missing, None);
    assert!(app.dialog() && app.api.take_calls().is_empty() && app.busy("lang-rust").is_none());
    app.agree();
    assert_eq!(app.api.take_calls(), ["install server lang-rust/rust-analyzer"]);
    assert_eq!(app.busy("lang-rust"), Some(Busy::Download));
    *app.api.servers.borrow_mut() = vec![server(own("1.2.3", false))];
    let before = app.changed.borrow().len();
    app.finish(Ok(()));
    assert!(app.busy("lang-rust").is_none() && !app.shown("problem-lang-rust"));
    assert_eq!(app.changed.borrow()[before..], [1]);

    // An update brings the new server without asking again.
    let mut listed = registry();
    listed.extensions.iter_mut().find(|entry| entry.id == "lang-rust").unwrap().version = "1.1.0".into();
    app.click("extensions-refresh");
    app.answer_list(Ok(listed));
    app.api.take_calls();
    app.click("update-lang-rust");
    *app.api.servers.borrow_mut() = vec![server(own("1.2.3", true))];
    app.finish(Ok(()));
    assert!(!app.dialog());
    assert_eq!(app.api.take_calls(), ["install lang-rust", "install server lang-rust/rust-analyzer"]);
    *app.api.servers.borrow_mut() = vec![server(own("1.3.0", false))];
    app.finish(Ok(()));

    // The gear removes the server, and then offers to install it.
    app.click("manage-lang-rust");
    app.keys("down down enter");
    assert_eq!(app.api.take_calls(), ["uninstall server lang-rust/rust-analyzer"]);
    *app.api.servers.borrow_mut() = vec![server(ServerSource::Missing)];
    app.finish(Ok(()));
    app.click("manage-lang-rust");
    app.keys("down down enter");
    assert!(!app.dialog());
    assert_eq!(app.api.take_calls(), ["install server lang-rust/rust-analyzer"]);
}

#[gpui::test]
fn without_consent_only_the_extension_is_installed(cx: &mut TestAppContext) {
    let mut app = open("ext-cancel", true, Vec::new(), cx);
    app.with_list();
    app.install_rust(ServerSource::Missing, None);
    app.keys("escape");
    assert!(!app.dialog() && app.shown("installed-lang-rust") && app.api.take_calls().is_empty());
    app.click("manage-lang-rust");
    app.keys("down down enter");
    assert!(app.dialog(), "asked again");
}

#[gpui::test]
fn a_server_on_the_path_is_used_as_it_is(cx: &mut TestAppContext) {
    let mut app = open("ext-path", true, Vec::new(), cx);
    app.with_list();
    app.install_rust(ServerSource::System { path: "/usr/local/bin/rust-analyzer".into() }, None);
    assert!(!app.dialog() && app.api.take_calls().is_empty() && app.busy("lang-rust").is_none());
    assert!(app.shown("installed-lang-rust") && !app.shown("problem-lang-rust"));
}

#[gpui::test]
fn what_blocks_a_server_is_said_and_can_be_checked_again(cx: &mut TestAppContext) {
    let mut app = open("ext-blocked", true, Vec::new(), cx);
    app.with_list();
    app.install_rust(ServerSource::Missing, Some("Node.js가 필요해요."));
    assert!(!app.dialog() && app.api.take_calls().is_empty());
    assert!(app.shown("problem-lang-rust") && app.shown("recheck-lang-rust"));
    *app.api.servers.borrow_mut() = vec![server(ServerSource::Missing)];
    app.click("recheck-lang-rust");
    assert!(!app.shown("problem-lang-rust"));
}

#[gpui::test]
fn a_failed_download_keeps_the_extension_and_can_be_retried(cx: &mut TestAppContext) {
    let mut app = open("ext-failed", true, Vec::new(), cx);
    app.with_list();
    app.install_rust(ServerSource::Missing, None);
    app.agree();
    app.api.take_calls();
    app.finish(Err("내려받기가 끊겼어요".into()));
    assert!(app.shown("installed-lang-rust") && app.shown("problem-lang-rust"));
    app.click("retry-lang-rust");
    assert!(!app.dialog() && !app.shown("problem-lang-rust"));
    assert_eq!(app.api.take_calls(), ["install server lang-rust/rust-analyzer"]);
}

#[gpui::test]
fn deleting_an_extension_removes_the_server_baton_installed_first(cx: &mut TestAppContext) {
    let mut app = open("ext-uninstall", true, vec![rust()], cx);
    *app.api.servers.borrow_mut() = vec![server(own("1.2.3", false))];
    app.with_list();
    app.click("extensions-refresh");
    app.answer_list(Ok(registry()));
    app.api.take_calls();
    app.click("manage-lang-rust");
    // Turn off, delete the server, delete.
    app.keys("down down down enter");
    assert_eq!(app.api.take_calls(), ["uninstall server lang-rust/rust-analyzer"]);
    app.finish(Ok(()));
    assert_eq!(app.api.take_calls(), ["uninstall lang-rust"]);
    app.api.installed.borrow_mut().clear();
    app.api.servers.borrow_mut().clear();
    app.finish(Ok(()));
    assert!(!app.shown("installed-lang-rust"));
}

#[gpui::test]
fn a_row_opens_a_page_that_is_a_tab_of_its_own_and_is_not_saved(cx: &mut TestAppContext) {
    let mut app = open("ext-page", true, vec![extension("theme-nord")], cx);
    app.with_list();
    app.click("installed-theme-nord");
    assert_eq!(app.front(), Some(Doc::extension("theme-nord")));
    assert!(app.shown("extension-theme-nord") && app.shown("page-theme-nord"));
    assert!(app.shown("page-choose-theme") && app.shown("page-homepage") && app.shown("page-delete-theme-nord"));

    // Another page takes the same pane.
    app.click("browse-lang-rust");
    assert!(app.shown("page-lang-rust") && app.shown("page-install-lang-rust"));
    app.click("page-install-lang-rust");
    *app.api.installed.borrow_mut() = vec![extension("theme-nord"), rust()];
    *app.api.servers.borrow_mut() = vec![server(ServerSource::Missing)];
    app.finish(Ok(()));
    app.keys("escape");
    assert!(app.shown("server-rust-analyzer") && app.shown("server-install-rust-analyzer"));
    app.click("server-install-rust-analyzer");
    assert!(app.dialog());
    app.agree();
    app.finish(Err("x".into()));
    assert!(app.shown("page-problem-lang-rust") && app.shown("page-retry-lang-rust"));

    // Beside the conversation.
    assert!(app.frame.update(app.cx, |frame, cx| frame.split_active(Zone::Right, cx)));
    app.cx.run_until_parked();
    let page = app.cx.debug_bounds("page-lang-rust").expect("drawn in the new pane");
    assert!(app.frame.read_with(app.cx, |frame, _| frame.layout().is_some_and(|layout| !layout.is_single())));
    assert!(page.left() > px(500.));
    // Files changing doesn't make a diff of it.
    app.frame.update(app.cx, |frame, cx| frame.disk_changed(cx));
    app.cx.run_until_parked();
    assert!(app.shown("page-lang-rust"));

    let saved = app.frame.read_with(app.cx, |frame, _| frame.saved().to_string());
    assert!(!saved.contains("theme-nord") && !saved.contains("lang-rust"), "{saved}");
    app.keys("secondary-w");
    assert!(!app.shown("page-lang-rust"));
}

#[gpui::test]
fn without_a_folder_the_view_is_there_but_no_page(cx: &mut TestAppContext) {
    let mut app = open("ext-nofolder", false, Vec::new(), cx);
    assert!(app.shown("side-extensions") && !app.shown("side-files"));
    app.click("side-extensions");
    app.answer_list(Ok(registry()));
    assert!(app.shown("side-bar") && app.shown("browse-theme-nord"));
    app.click("browse-theme-nord");
    assert_eq!(app.front(), None);
    app.click("side-extensions");
    assert!(!app.shown("side-bar"));
    app.keys("secondary-shift-x");
    assert!(app.shown("side-bar"));
}

#[gpui::test]
fn the_settings_tab_keeps_the_address_and_leads_to_the_view(cx: &mut TestAppContext) {
    let mut app = open("ext-settings", true, vec![extension("theme-nord")], cx);
    app.cx.dispatch_action(OpenSettings);
    app.cx.run_until_parked();
    app.click("settings-tab-extensions");
    assert_eq!(app.api.take_calls(), [format!("registry {DEFAULT_REGISTRY}")]);
    assert!(app.shown("list-loading") && !app.shown("installed-theme-nord"));
    app.answer_list(Ok(registry()));
    assert!(app.shown("list-loaded") && !app.shown("browse-theme-dracula"));

    app.click("extensions-apply");
    app.answer_list(Err("연결할 수 없어요.".into()));
    assert!(app.shown("load-error"));
    app.click("extensions-open");
    assert!(!app.dialog());
    assert_eq!(app.frame.read_with(app.cx, |frame, _| frame.side.clone()), Some(SideView::Extensions));
    assert!(app.shown("installed-theme-nord"));
}

#[gpui::test]
fn another_registry_is_remembered_and_used(cx: &mut TestAppContext) {
    let mut app = open("ext-registry", true, Vec::new(), cx);
    app.show_view();
    let store = app.frame.read_with(app.cx, |frame, _| frame.extensions.clone());
    store.update(app.cx, |store, cx| store.set_registry(" /tmp/index.json ", cx));
    app.cx.run_until_parked();
    assert_eq!(app.api.take_calls().last().unwrap(), "registry /tmp/index.json");
    // The answer for the first address comes too late.
    app.api.registries.borrow()[0].give(Ok(registry()));
    app.cx.run_until_parked();
    assert!(app.shown("list-loading"));
    app.answer_list(Ok(Registry { version: 1, extensions: Vec::new() }));
    assert!(app.shown("list-empty"));
    app.cx.update(|_, cx| assert_eq!(Prefs::get(REGISTRY, cx), json!("/tmp/index.json")));
    store.update(app.cx, |store, cx| store.set_registry(DEFAULT_REGISTRY, cx));
    app.cx.update(|_, cx| assert_eq!(Prefs::get(REGISTRY, cx), json!(null)));
}

#[gpui::test]
fn two_extensions_installed_at_once_both_get_on(cx: &mut TestAppContext) {
    let mut app = open("ext-two", true, Vec::new(), cx);
    app.with_list();
    app.click("install-lang-rust");
    app.click("install-theme-nord");
    *app.api.installed.borrow_mut() = vec![rust(), extension("theme-nord")];
    *app.api.servers.borrow_mut() = vec![server(ServerSource::Missing)];
    // Both answers come before either read is over, so the first read is overtaken.
    for reply in app.api.changes.borrow_mut().drain(..) {
        reply.give(Ok(()));
    }
    app.cx.run_until_parked();
    assert!(app.busy("lang-rust").is_none() && app.busy("theme-nord").is_none());
    assert!(app.dialog(), "the server of the first one is still offered");
}
