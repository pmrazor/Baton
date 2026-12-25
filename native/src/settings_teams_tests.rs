//! Tests of the teams settings, in a dialog like the settings' and with a faked backend.

use super::*;
use crate::shell_saved::Saved;
use baton_model::{Action, AgentInfo, AppState, Profile};
use gpui_component::Root;
use serde_json::json;
use std::{cell::RefCell, prelude::v1::test};

#[derive(Default)]
struct Fake {
    teams: RefCell<Vec<Team>>,
    /// What any team file contains.
    file: RefCell<Vec<Team>>,
    calls: RefCell<Vec<String>>,
    /// Saving fails with this.
    refuse: RefCell<Option<String>>,
}

fn ready<T: Send + 'static>(value: T) -> Reply<T> {
    Box::pin(std::future::ready(value))
}

impl TeamsApi for Fake {
    fn teams(&self) -> Reply<Result<Vec<Team>, String>> {
        ready(Ok(self.teams.borrow().clone()))
    }

    fn save(&self, team: &Team) -> Reply<Result<(), String>> {
        if let Some(why) = self.refuse.borrow().clone() {
            return ready(Err(why));
        }
        self.calls.borrow_mut().push(format!("save {}", team.name));
        let mut teams = self.teams.borrow_mut();
        match teams.iter_mut().find(|t| t.id == team.id) {
            Some(old) => *old = team.clone(),
            None => teams.push(team.clone()),
        }
        ready(Ok(()))
    }

    fn delete(&self, id: &str) -> Reply<Result<(), String>> {
        self.calls.borrow_mut().push(format!("delete {id}"));
        self.teams.borrow_mut().retain(|t| t.id != id);
        ready(Ok(()))
    }

    fn export(&self, ids: Vec<String>, path: String) -> Reply<Result<(), String>> {
        self.calls.borrow_mut().push(format!("export {} {path}", ids.join(",")));
        ready(Ok(()))
    }

    fn read_file(&self, path: String) -> Reply<Result<Vec<Team>, String>> {
        self.calls.borrow_mut().push(format!("read {path}"));
        ready(Ok(self.file.borrow().clone()))
    }

    fn options(&self) -> Reply<Result<Options, String>> {
        let choices = json!([{ "value": "opus", "name": "Opus" }, { "value": "haiku", "name": "Haiku" }]);
        let model = json!({ "id": "model", "category": "model", "type": "select", "currentValue": "opus", "options": choices });
        ready(Ok(Options::from([("claude".into(), vec![serde_json::from_value(model).unwrap()])])))
    }
}

fn team(id: &str, name: &str, builtin: bool) -> Team {
    let member = json!({ "id": "claude-default", "name": "Claude Code · 기본 모델", "agentId": "claude", "profileId": "default", "role": "검토" });
    serde_json::from_value(json!({
        "id": id, "name": name, "builtin": builtin, "members": [member], "maxParallel": 3, "isolation": "worktree",
    }))
    .unwrap()
}

struct Shown {
    api: Rc<Fake>,
    store: Entity<Store>,
    panel: Entity<TeamsPanel>,
}

fn show(cx: &mut TestAppContext) -> (Shown, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let api = Rc::new(Fake::default());
    *api.teams.borrow_mut() = vec![team("auto", "자동", true), team("mine", "빠르게", false)];
    let agent: AgentInfo =
        serde_json::from_value(json!({ "id": "claude", "name": "Claude Code", "installed": true, "multiAccount": true }))
            .unwrap();
    let mut state = AppState::new();
    state.apply(Action::Agents { agents: vec![agent] });
    state.apply(Action::Profiles {
        profiles: vec![Profile { id: "p1".into(), agent_id: "claude".into(), name: "회사".into(), home: None }]
    });
    state.apply(Action::Teams { teams: api.teams.borrow().clone() });
    let store = cx.new(|_| Store::offline(state));
    let frame = cx.new(|cx| Frame::new(store.clone(), Saved::default(), None, cx));
    let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
    let fake: Rc<dyn TeamsApi> = api.clone();
    let panel = cx.update(|window, cx| {
        let panel = cx.new(|cx| TeamsPanel::new(frame, Some(fake), window, cx));
        let shown = panel.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let closing = shown.clone();
            let dialog = dialog.w(px(680.)).title("설정").child(shown.clone());
            dialog.on_ok(|_, _, _| false).on_cancel(move |_, window, cx| closing.update(cx, |panel, cx| panel.may_close(window, cx)))
        });
        panel
    });
    settle(cx);
    (Shown { api, store, panel }, cx)
}

fn settle(cx: &mut VisualTestContext) {
    // Dialogs come and go with a transition: what is drawn moves until it is over.
    cx.run_until_parked();
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
    cx.simulate_click(place, Modifiers::default());
    settle(cx);
}

fn keys(keystrokes: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keystrokes);
    settle(cx);
}

fn type_into(selector: &'static str, text: &str, cx: &mut VisualTestContext) {
    click(selector, cx);
    cx.simulate_input(text);
    settle(cx);
}

fn is_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

impl Shown {
    fn draft(&self, cx: &mut VisualTestContext) -> Option<Team> {
        self.panel.read_with(cx, |panel, _| match &panel.view {
            View::Edit(editor) => Some(editor.team.clone()),
            _ => None,
        })
    }

    fn in_list(&self, cx: &mut VisualTestContext) -> bool {
        self.panel.read_with(cx, |panel, _| matches!(panel.view, View::List))
    }

    fn stored(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.store.read_with(cx, |store, _| store.state.teams.iter().map(|t| t.name.clone()).collect())
    }

    fn last_call(&self) -> String {
        self.api.calls.borrow().last().cloned().unwrap_or_default()
    }
}

#[gpui::test]
fn a_new_team_is_checked_saved_and_given_to_the_store(cx: &mut TestAppContext) {
    let (app, cx) = show(cx);
    click("team-new", cx);
    click("team-save", cx);
    assert!(drawn("team-error", cx) && app.api.calls.borrow().is_empty(), "it has no name");
    type_into("team-name", "새 팀", cx);
    type_into("team-rules", "Gemini를 먼저 써 주세요", cx);
    click("team-save", cx);
    assert!(app.api.calls.borrow().is_empty(), "nor members");

    click("member-add", cx);
    click("member-add", cx);
    type_into("member-1-role", "테스트 작성", cx);
    click("member-0-remove", cx);
    assert_eq!(app.draft(cx).unwrap().members[0].role, "테스트 작성");
    click("team-save", cx);
    assert!(app.in_list(cx));
    assert_eq!(app.stored(cx), ["자동", "빠르게", "새 팀"], "the picker sees it");
    let saved = app.api.teams.borrow().last().unwrap().clone();
    assert_eq!((saved.members[0].id.as_str(), saved.members[0].name.as_str()), ("claude-default", "Claude Code · 기본 모델"));
    assert_eq!(saved.members[0].role, "테스트 작성");
    assert_eq!(saved.rules, "Gemini를 먼저 써 주세요");
}

#[gpui::test]
fn team_rules_are_shown_limited_and_count_as_a_change(cx: &mut TestAppContext) {
    let (app, cx) = show(cx);
    let mut teams = app.api.teams.borrow().clone();
    teams[1].rules = "가".repeat(team_edit::MAX_RULES - 1);
    cx.update(|_, cx| app.store.update(cx, |store, cx| store.set_teams(teams, cx)));
    click("team-edit-0", cx);
    let shown = |app: &Shown, cx: &mut VisualTestContext| {
        app.panel.read_with(cx, |panel, cx| match &panel.view {
            View::Edit(editor) => editor.rules.read(cx).value().to_string(),
            _ => panic!("not editing"),
        })
    };
    assert_eq!(shown(&app, cx), "가".repeat(team_edit::MAX_RULES - 1));
    keys("escape", cx);
    assert!(app.in_list(cx), "opening it changes nothing");

    click("team-edit-0", cx);
    type_into("team-rules", "나", cx);
    type_into("team-rules", "다", cx);
    let rules = app.draft(cx).unwrap().rules;
    assert_eq!(rules, shown(&app, cx));
    assert_eq!(rules.chars().count(), team_edit::MAX_RULES + 1, "a long text isn't dropped");
    click("team-save", cx);
    assert!(drawn("team-error", cx) && app.api.calls.borrow().is_empty(), "but it can't be saved");
    keys("escape", cx);
    assert!(app.draft(cx).is_some(), "it asks first");
    keys("enter", cx);
    assert!(app.in_list(cx) && app.api.calls.borrow().is_empty());
}

#[gpui::test]
fn a_team_is_edited_with_its_menus(cx: &mut TestAppContext) {
    let (app, cx) = show(cx);
    assert!(!drawn("team-edit-1", cx), "the built-in team comes last and isn't editable");
    click("team-edit-0", cx);
    // The empty choice comes first, then the agent's models.
    click("member-0-model", cx);
    keys("down down down enter", cx);
    assert_eq!(app.draft(cx).unwrap().members[0].config["model"], "haiku");
    click("team-parallel", cx);
    keys("down enter", cx);
    assert_eq!(app.draft(cx).unwrap().max_parallel, 1);
    click("member-0-account", cx);
    keys("down down enter", cx);
    assert_eq!(app.draft(cx).unwrap().members[0].profile_id, "p1");

    *app.api.refuse.borrow_mut() = Some("저장하지 못했어요".into());
    click("team-save", cx);
    assert!(drawn("team-error", cx) && app.draft(cx).is_some(), "the editor stays");
    app.api.refuse.borrow_mut().take();
    click("team-save", cx);
    let saved = app.api.teams.borrow()[1].clone();
    assert_eq!((saved.id.as_str(), saved.members[0].name.as_str()), ("mine", "Claude Code · Haiku (회사)"));
    assert_eq!(saved.members[0].id, "claude-haiku-p1");
}

#[gpui::test]
fn escape_closes_the_innermost_thing(cx: &mut TestAppContext) {
    let (app, cx) = show(cx);
    click("team-edit-0", cx);
    keys("escape", cx);
    assert!(app.in_list(cx) && is_open(cx), "nothing was changed");

    click("team-edit-0", cx);
    type_into("team-name", "2", cx);
    // Enter in a field neither saves nor closes the dialog.
    keys("enter", cx);
    assert!(app.draft(cx).is_some() && drawn("team-name", cx));
    keys("escape", cx);
    assert!(app.draft(cx).is_some(), "it asks first");
    keys("escape", cx);
    assert!(app.draft(cx).is_some() && drawn("team-name", cx), "only the question is gone");
    keys("escape", cx);
    keys("enter", cx);
    assert!(app.in_list(cx) && app.api.calls.borrow().is_empty());
    keys("escape", cx);
    assert!(!is_open(cx), "the focus came back to the settings");
}

#[gpui::test]
fn closing_the_settings_asks_about_unsaved_changes(cx: &mut TestAppContext) {
    let (app, cx) = show(cx);
    let outside = |cx: &mut VisualTestContext| {
        cx.simulate_click(point(px(4.), px(300.)), Modifiers::default());
        settle(cx);
    };
    let open = |cx: &mut VisualTestContext| cx.update(|window, cx| window.has_active_dialog(cx));
    click("team-edit-0", cx);
    cx.update(|_, cx| {
        app.panel.update(cx, |panel, _| match &mut panel.view {
            View::Edit(editor) => editor.team.name.push('2'),
            _ => panic!("not editing"),
        });
    });
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(open(cx), "enter isn't an answer without a question");
    outside(cx);
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(open(cx));
    assert!(app.panel.read_with(cx, |panel, _| panel.unsaved()), "nothing is lost");
    outside(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(!open(cx));
}

#[gpui::test]
fn the_keyboard_reaches_fields_and_buttons(cx: &mut TestAppContext) {
    let (app, cx) = show(cx);
    click("team-new", cx);
    click("team-name", cx);
    keys("tab", cx);
    keys("tab", cx);
    keys("tab", cx);
    keys("tab", cx);
    // Past the two menus and the rules: "멤버 추가". A button is pressed when its key comes up.
    keys("enter", cx);
    cx.simulate_event(KeyUpEvent { keystroke: Keystroke::parse("enter").unwrap() });
    settle(cx);
    assert_eq!(app.draft(cx).unwrap().members.len(), 1);
    assert!(is_open(cx), "enter didn't close the dialog");
}

#[gpui::test]
fn built_in_and_own_teams_are_duplicated(cx: &mut TestAppContext) {
    let (app, cx) = show(cx);
    click("team-copy-1", cx);
    let draft = app.draft(cx).unwrap();
    assert_eq!((draft.name.as_str(), draft.builtin), ("내 팀", false));
    keys("escape", cx);
    click("team-copy-0", cx);
    click("team-save", cx);
    assert_eq!(app.stored(cx), ["자동", "빠르게", "빠르게 복사본"]);
    assert_ne!(app.api.teams.borrow()[2].id, "mine");
}

#[gpui::test]
fn a_team_is_deleted_after_a_question(cx: &mut TestAppContext) {
    let (app, cx) = show(cx);
    click("team-delete-0", cx);
    keys("escape", cx);
    assert!(app.api.calls.borrow().is_empty() && drawn("team-delete-0", cx));
    click("team-delete-0", cx);
    keys("enter", cx);
    assert_eq!(app.last_call(), "delete mine");
    assert_eq!(app.stored(cx), ["자동"]);
    assert!(!drawn("team-delete-0", cx));
    keys("escape", cx);
    assert!(!is_open(cx));
}

#[gpui::test]
fn teams_are_exported_and_imported(cx: &mut TestAppContext) {
    let (app, cx) = show(cx);
    click("team-export", cx);
    // The built-in team too; the user's own is picked already.
    click("export-check-0", cx);
    click("export-run", cx);
    cx.simulate_new_path_selection(|_| Some("/tmp/teams.json".into()));
    settle(cx);
    assert_eq!(app.last_call(), "export mine,auto /tmp/teams.json");
    assert!(app.in_list(cx) && drawn("team-notice", cx));

    let mut file = vec![team("", "빠르게", false), team("", "새 것", false)];
    file[1].members[0].profile_id = "gone".into();
    *app.api.file.borrow_mut() = file;
    click("team-import", cx);
    cx.simulate_path_prompt_response(|_| Some(vec!["/tmp/in.json".into()]));
    settle(cx);
    assert!(drawn("import-choice-0", cx) && !drawn("import-choice-1", cx));
    assert!(drawn("import-issue-1-0", cx), "the account is missing");
    click("import-choice-0", cx);
    keys("down down enter", cx);
    click("import-run", cx);
    assert!(app.in_list(cx));
    assert_eq!(app.stored(cx), ["자동", "빠르게", "새 것"], "overwritten and added");
    let teams = app.api.teams.borrow();
    assert_eq!(teams[1].id, "mine");
    assert_eq!(teams[2].members[0].profile_id, "default");
}
