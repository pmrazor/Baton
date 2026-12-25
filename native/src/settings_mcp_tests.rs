//! The panel against a pretend backend, inside a dialog as in the settings.

use std::{cell::RefCell, prelude::v1::test};

use baton_core::mcp::McpTool;
use gpui::TestAppContext;
use gpui_component::{Root, input::InputState};

use super::*;
use crate::{store::tests::Later, theme};

type Answer<T> = Later<Result<T, String>>;

#[derive(Default)]
struct FakeApi {
    servers: Vec<McpServerConfig>,
    own: Vec<McpAgentOwnServer>,
    saves: RefCell<Vec<(Vec<McpServerConfig>, Answer<()>)>>,
    checks: RefCell<Vec<(McpServerConfig, Answer<McpCheckResult>)>>,
    broken: bool,
}

impl McpApi for FakeApi {
    fn list(&self) -> Reply<Result<Vec<McpServerConfig>, String>> {
        let list = if self.broken { Err("설정 파일 읽기 실패".into()) } else { Ok(self.servers.clone()) };
        Box::pin(async move { list })
    }
    fn save(&self, servers: Vec<McpServerConfig>) -> Reply<Result<(), String>> {
        let answer = Later::new();
        self.saves.borrow_mut().push((servers, answer.clone()));
        Box::pin(answer)
    }
    fn check(&self, server: McpServerConfig) -> Reply<Result<McpCheckResult, String>> {
        let answer = Later::new();
        self.checks.borrow_mut().push((server, answer.clone()));
        Box::pin(answer)
    }
    fn support(&self) -> Reply<Result<Vec<McpAgentSupport>, String>> {
        Box::pin(async { Ok(demo_support()) })
    }
    fn own_servers(&self) -> Reply<Result<Vec<McpAgentOwnServer>, String>> {
        let own = self.own.clone();
        Box::pin(async move { Ok(own) })
    }
}

impl FakeApi {
    /// Answers the last save, and says what was to be saved.
    fn finish_save(&self, result: Result<(), String>, cx: &mut VisualTestContext) -> Vec<McpServerConfig> {
        let (servers, answer) = self.saves.borrow_mut().pop().expect("nothing was saved");
        answer.give(result);
        cx.run_until_parked();
        servers
    }

    fn finish_check(&self, result: Result<McpCheckResult, String>, cx: &mut VisualTestContext) -> String {
        let (server, answer) = self.checks.borrow_mut().remove(0);
        answer.give(result);
        cx.run_until_parked();
        server.name
    }
}

fn server(name: &str) -> McpServerConfig {
    let transport = McpTransport::Stdio { command: "npx".into(), args: vec![name.into()], env: Vec::new() };
    McpServerConfig { name: name.into(), enabled: true, transport }
}

fn with(names: &[&str]) -> Rc<FakeApi> {
    Rc::new(FakeApi { servers: names.iter().map(|name| server(name)).collect(), ..FakeApi::default() })
}

fn connected() -> Result<McpCheckResult, String> {
    let tool = McpTool { name: "read_file".into(), description: Some("Reads a file".into()) };
    Ok(McpCheckResult { ok: true, tools: vec![tool], elapsed_ms: 5, ..McpCheckResult::default() })
}

fn open(api: Rc<FakeApi>, cx: &mut TestAppContext) -> (Entity<McpPanel>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        theme::apply(window, cx);
        Root::new(cx.new(|_| Empty), window, cx)
    });
    cx.simulate_resize(size(px(800.), px(2000.)));
    let panel = cx.update(|window, cx| {
        let panel = cx.new(|cx| McpPanel::with_api(Some(api), cx));
        let shown = panel.clone();
        window.open_dialog(cx, move |dialog, _, _| dialog.w(px(680.)).child(shown.clone()));
        panel
    });
    cx.run_until_parked();
    (panel, cx)
}

fn shown(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.run_until_parked();
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    cx.run_until_parked();
    let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} isn't there")).center();
    cx.simulate_click(place, Modifiers::default());
    cx.run_until_parked();
}

fn press(key: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(key);
    cx.run_until_parked();
}

fn dialog_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

/// Puts the text into one of the form's fields.
fn fill(panel: &Entity<McpPanel>, field: fn(&Form) -> &Entity<InputState>, text: &str, cx: &mut VisualTestContext) {
    let input = panel.read_with(cx, |panel, _| match &panel.view {
        View::Form(form) => field(form).clone(),
        _ => panic!("no form"),
    });
    let text = text.to_owned();
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        })
    });
    cx.simulate_input(&text);
    cx.run_until_parked();
}

#[gpui::test]
fn the_list_shows_servers_agents_and_conflicts(cx: &mut TestAppContext) {
    let own = McpAgentOwnServer {
        agent_id: "claude".into(),
        source: "~/.claude.json".into(),
        name: "fs".into(),
        kind: "stdio".into(),
        summary: "npx fs".into(),
    };
    let api = Rc::new(FakeApi { servers: vec![server("fs"), server("git")], own: vec![own], ..FakeApi::default() });
    let (_, cx) = open(api, cx);
    assert!(shown("mcp-row-fs", cx) && shown("mcp-row-git", cx) && !shown("mcp-loading", cx) && !shown("mcp-empty", cx));
    assert!(shown("mcp-conflict-fs", cx) && !shown("mcp-conflict-git", cx));
    assert!(shown("mcp-support-claude", cx) && shown("mcp-support-codex", cx) && shown("mcp-own-0", cx));
}

#[gpui::test]
fn a_list_that_could_not_be_read_is_not_overwritten(cx: &mut TestAppContext) {
    let (_, cx) = open(Rc::new(FakeApi { broken: true, ..FakeApi::default() }), cx);
    assert!(shown("mcp-load-error", cx) && !shown("mcp-empty", cx));
    click("mcp-add", cx);
    assert!(!shown("mcp-form", cx));
}

#[gpui::test]
fn a_server_is_turned_off_and_deleted(cx: &mut TestAppContext) {
    let api = with(&["fs", "git"]);
    let (panel, cx) = open(api.clone(), cx);
    click("mcp-toggle-fs", cx);
    click("mcp-toggle-git", cx);
    assert_eq!(api.saves.borrow().len(), 1, "one at a time");
    assert!(panel.read_with(cx, |panel, _| panel.servers[0].enabled), "not before it is saved");
    api.finish_save(Err("디스크가 가득 찼어요".into()), cx);
    assert!(shown("mcp-action-error", cx) && panel.read_with(cx, |panel, _| panel.servers[0].enabled));
    click("mcp-toggle-fs", cx);
    let saved = api.finish_save(Ok(()), cx);
    assert!(!saved[0].enabled && saved[1].enabled && !shown("mcp-action-error", cx));
    assert!(panel.read_with(cx, |panel, _| !panel.servers[0].enabled));

    // Escape answers the question, and only then closes the settings.
    click("mcp-delete-fs", cx);
    assert!(shown("mcp-delete-yes", cx) && api.saves.borrow().is_empty());
    press("escape", cx);
    assert!(!shown("mcp-delete-yes", cx) && dialog_open(cx));
    click("mcp-delete-fs", cx);
    click("mcp-delete-yes", cx);
    assert!(api.finish_save(Ok(()), cx) == [server("git")]);
    assert!(!shown("mcp-row-fs", cx) && shown("mcp-row-git", cx));
    press("escape", cx);
    assert!(!dialog_open(cx));
}

#[gpui::test]
fn a_server_is_added_once_nothing_is_wrong(cx: &mut TestAppContext) {
    let api = with(&["fs"]);
    let (panel, cx) = open(api.clone(), cx);
    click("mcp-add", cx);
    click("mcp-save", cx);
    assert!(shown("mcp-error-name", cx) && shown("mcp-error-command", cx) && api.saves.borrow().is_empty());
    fill(&panel, |form| &form.name, "fs", cx);
    assert!(!shown("mcp-error-name", cx), "typing takes the error back");
    press("enter", cx);
    assert!(shown("mcp-error-name", cx) && dialog_open(cx), "the name is taken");
    fill(&panel, |form| &form.name, "remote", cx);

    click("mcp-type-http", cx);
    assert!(!shown("mcp-error-command", cx));
    fill(&panel, |form| &form.url, "http://example.com", cx);
    click("mcp-pair-add", cx);
    cx.simulate_input("Authorization");
    click("mcp-pair-add", cx);
    cx.simulate_input("authorization");
    click("mcp-save", cx);
    assert!(shown("mcp-error-url", cx) && shown("mcp-error-pairs", cx));
    click("mcp-pair-remove-1", cx);
    assert!(!shown("mcp-error-pairs", cx) && !shown("mcp-pair-remove-1", cx));
    fill(&panel, |form| &form.url, "https://example.com/mcp", cx);
    press("enter", cx);
    assert_eq!(api.saves.borrow().len(), 1);
    press("escape", cx);
    assert!(shown("mcp-form", cx) && dialog_open(cx), "the answer is awaited");
    api.finish_save(Err("저장 실패".into()), cx);
    assert!(shown("mcp-form", cx) && shown("mcp-action-error", cx));
    click("mcp-save", cx);
    let saved = api.finish_save(Ok(()), cx);
    let headers = vec![McpEnvVar { name: "Authorization".into(), value: String::new() }];
    assert!(saved[1].transport == McpTransport::Http { url: "https://example.com/mcp".into(), headers });
    assert!(!shown("mcp-form", cx) && shown("mcp-row-remote", cx));
}

#[gpui::test]
fn a_server_is_edited_and_its_secrets_are_hidden(cx: &mut TestAppContext) {
    let secret = McpEnvVar { name: "TOKEN".into(), value: "secret".into() };
    let transport = McpTransport::Stdio { command: "npx".into(), args: vec!["-y".into(), "a b".into()], env: vec![secret] };
    let old = McpServerConfig { name: "fs".into(), enabled: false, transport };
    let api = Rc::new(FakeApi { servers: vec![old.clone(), server("git")], ..FakeApi::default() });
    let (panel, cx) = open(api.clone(), cx);
    let masked = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| match &panel.view {
            View::Form(form) => form.masked(cx),
            _ => panic!("no form"),
        })
    };
    click("mcp-edit-fs", cx);
    assert_eq!(masked(cx), [true]);
    click("mcp-pair-show-0", cx);
    assert_eq!(masked(cx), [false]);

    // Escape asks about the changes first; discarding them leaves the form, and the settings stay open.
    fill(&panel, |form| &form.name, "other", cx);
    press("escape", cx);
    assert!(panel.read_with(cx, |panel, _| matches!(panel.view, View::Form(_))) && dialog_open(cx));
    assert!(api.saves.borrow().is_empty());
    press("enter", cx);
    assert!(!shown("mcp-form", cx) && dialog_open(cx) && api.saves.borrow().is_empty());

    click("mcp-edit-fs", cx);
    assert_eq!(masked(cx), [true]);
    fill(&panel, |form| &form.name, "files", cx);
    click("mcp-save", cx);
    assert!(api.finish_save(Ok(()), cx) == [McpServerConfig { name: "files".into(), ..old }, server("git")]);
    assert!(shown("mcp-row-files", cx) && !shown("mcp-row-fs", cx));
}

#[gpui::test]
fn checks_show_tools_or_what_went_wrong(cx: &mut TestAppContext) {
    let api = with(&["a", "b", "c", "d", "e"]);
    let (panel, cx) = open(api.clone(), cx);
    click("mcp-check-a", cx);
    click("mcp-check-a", cx);
    assert_eq!(api.checks.borrow().len(), 1);
    api.finish_check(connected(), cx);
    assert!(shown("mcp-connected-a", cx) && !shown("mcp-tool-list-a", cx));
    click("mcp-tools-a", cx);
    assert!(shown("mcp-tool-list-a", cx));

    click("mcp-check-all", cx);
    assert_eq!(api.checks.borrow().len(), CHECKS_AT_ONCE);
    let failed = McpCheckResult { error: Some("명령을 찾을 수 없어요".into()), ..McpCheckResult::default() };
    assert_eq!(api.finish_check(Ok(failed), cx), "a");
    assert!(shown("mcp-failed-a", cx) && !shown("mcp-connected-a", cx));
    assert_eq!(api.checks.borrow().len(), CHECKS_AT_ONCE, "the next one started");
    assert_eq!(api.finish_check(Err("앱이 종료되고 있어요".into()), cx), "b");
    assert!(shown("mcp-failed-b", cx));

    // An answer for a server that was changed meanwhile says nothing about it.
    click("mcp-edit-c", cx);
    fill(&panel, |form| &form.command, "uvx", cx);
    click("mcp-save", cx);
    api.finish_save(Ok(()), cx);
    assert_eq!(api.finish_check(connected(), cx), "c");
    assert!(!shown("mcp-connected-c", cx));
    assert_eq!(api.finish_check(connected(), cx), "d");
    assert!(shown("mcp-connected-d", cx));

    // An answer that comes after the panel was closed is ignored.
    let gone = panel.downgrade();
    drop(panel);
    press("escape", cx);
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    api.finish_check(connected(), cx);
    assert!(!dialog_open(cx));
    assert!(gone.upgrade().is_none());
}

#[gpui::test]
fn a_draft_is_checked_before_it_is_saved(cx: &mut TestAppContext) {
    let api = with(&[]);
    let (panel, cx) = open(api.clone(), cx);
    assert!(shown("mcp-empty", cx) && !shown("mcp-check-all", cx));
    click("mcp-add", cx);
    click("mcp-check-draft", cx);
    assert!(shown("mcp-error-name", cx) && api.checks.borrow().is_empty());
    fill(&panel, |form| &form.name, "fs", cx);
    fill(&panel, |form| &form.command, "npx", cx);
    click("mcp-check-draft", cx);
    api.finish_check(connected(), cx);
    assert!(shown("mcp-connected-draft", cx));
    click("mcp-tools-draft", cx);
    assert!(shown("mcp-tool-list-draft", cx));
    // The other type is another server: neither the result nor a late answer is about it.
    click("mcp-check-draft", cx);
    click("mcp-type-http", cx);
    api.finish_check(connected(), cx);
    assert!(!shown("mcp-connected-draft", cx));
}

#[gpui::test]
fn pasted_servers_are_previewed_and_added(cx: &mut TestAppContext) {
    let api = with(&["fs"]);
    let (panel, cx) = open(api.clone(), cx);
    let paste = |text: &str, cx: &mut VisualTestContext| {
        let input = panel.read_with(cx, |panel, _| match &panel.view {
            View::Import(import) => import.input.clone(),
            _ => panic!("no import"),
        });
        cx.update(|window, cx| input.update(cx, |input, cx| input.set_value("", window, cx)));
        cx.simulate_input(text);
        cx.run_until_parked();
    };
    click("mcp-import", cx);
    paste("{ nonsense", cx);
    assert!(shown("mcp-import-error", cx));
    paste("{}", cx);
    assert!(shown("mcp-import-none", cx) && !shown("mcp-import-error", cx));
    click("mcp-import-add", cx);
    assert!(api.saves.borrow().is_empty());

    paste("[mcp_servers.fs]\ncommand = \"other\"\n[mcp_servers.git]\ncommand = \"npx\"\nargs = [\"git\"]", cx);
    assert!(shown("mcp-found-git", cx) && shown("mcp-skipped-fs", cx) && !shown("mcp-found-fs", cx));
    click("mcp-format-JSON", cx);
    assert!(shown("mcp-import-error", cx) && !shown("mcp-found-git", cx));
    click("mcp-format-자동", cx);
    click("mcp-import-add", cx);
    assert!(api.finish_save(Ok(()), cx) == [server("fs"), server("git")], "what is there stays as it is");
    assert!(shown("mcp-row-git", cx) && !shown("mcp-import-page", cx));

    click("mcp-import", cx);
    press("escape", cx);
    assert!(!shown("mcp-import-page", cx) && dialog_open(cx));

    // Pasted text that is not imported is asked about.
    click("mcp-import", cx);
    paste("{}", cx);
    press("escape", cx);
    assert!(shown("mcp-import-page", cx) && dialog_open(cx), "the pasted text is asked about");
    press("enter", cx);
    assert!(!shown("mcp-import-page", cx) && dialog_open(cx));
}

/// The panel in a dialog that closes as the settings do: outside clicks and Escape ask about its changes.
fn open_as_settings(api: Rc<FakeApi>, cx: &mut TestAppContext) -> (Entity<McpPanel>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        theme::apply(window, cx);
        Root::new(cx.new(|_| Empty), window, cx)
    });
    cx.simulate_resize(size(px(800.), px(2000.)));
    let panel = cx.update(|window, cx| {
        let panel = cx.new(|cx| McpPanel::with_api(Some(api), cx));
        let shown = panel.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let closing = shown.clone();
            dialog
                .w(px(680.))
                .title("설정")
                .child(shown.clone())
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| closing.update(cx, |panel, cx| panel.may_close(window, cx)))
        });
        panel
    });
    settle(cx);
    (panel, cx)
}

fn settle(cx: &mut VisualTestContext) {
    // Dialogs come and go with a transition: what is drawn moves until it is over.
    cx.run_until_parked();
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn outside(cx: &mut VisualTestContext) {
    cx.simulate_click(point(px(4.), px(300.)), Modifiers::default());
    settle(cx);
}

#[gpui::test]
fn an_untouched_form_closes_the_settings_at_once(cx: &mut TestAppContext) {
    let (_panel, cx) = open_as_settings(with(&["fs"]), cx);
    click("mcp-add", cx);
    outside(cx);
    assert!(!dialog_open(cx), "there is nothing to ask about");
}

#[gpui::test]
fn closing_the_settings_asks_about_unsaved_changes(cx: &mut TestAppContext) {
    let api = with(&["fs"]);
    let (panel, cx) = open_as_settings(api.clone(), cx);
    click("mcp-add", cx);
    fill(&panel, |form| &form.name, "remote", cx);
    outside(cx);
    // Escape answers the question with "취소": the form stays and the settings too.
    press("escape", cx);
    assert!(dialog_open(cx), "the question kept the settings open");
    assert!(panel.read_with(cx, |panel, cx| panel.unsaved(cx)), "nothing is lost");
    assert!(shown("mcp-form", cx) && api.saves.borrow().is_empty());
    // A yes closes the settings.
    outside(cx);
    press("enter", cx);
    settle(cx);
    assert!(!dialog_open(cx));
    assert!(panel.read_with(cx, |panel, _| matches!(panel.view, View::List)));
}
