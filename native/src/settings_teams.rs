//! The teams a lead delegates to, and their editor: a tab of the settings. Follows `TeamsPanel.tsx`.

use std::{path::PathBuf, rc::Rc};

use baton_bridge::Admin;
use baton_model::{ConfigOption, DEFAULT_PROFILE, Team};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::Cancel,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit_assets::IconName;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    settings,
    shell_frame::Frame,
    store::{Store, StoreEvent},
    store_api::Reply,
    team_edit::{self, Choice, ImportChoice, ImportItem, Known, Options},
    team_picker::usable_teams,
    theme::{text, tokens},
};

/// Key context of the panel.
const CONTEXT: &str = "TeamsPanel";

/// What the panel needs from the backend; faked in its tests.
pub trait TeamsApi {
    /// Built-in teams first, then the user's.
    fn teams(&self) -> Reply<Result<Vec<Team>, String>>;
    fn save(&self, team: &Team) -> Reply<Result<(), String>>;
    fn delete(&self, id: &str) -> Reply<Result<(), String>>;
    fn export(&self, ids: Vec<String>, path: String) -> Reply<Result<(), String>>;
    fn read_file(&self, path: String) -> Reply<Result<Vec<Team>, String>>;
    fn options(&self) -> Reply<Result<Options, String>>;
}

/// The model's teams are the backend's, field for field.
fn convert<T: DeserializeOwned>(value: impl Serialize) -> Result<T, String> {
    let value = serde_json::to_value(value).and_then(serde_json::from_value);
    value.map_err(|error| format!("백엔드의 응답을 읽지 못했어요: {error}"))
}

impl TeamsApi for Admin {
    fn teams(&self) -> Reply<Result<Vec<Team>, String>> {
        let reply = self.list_teams();
        Box::pin(async move { convert(reply.await?) })
    }

    fn save(&self, team: &Team) -> Reply<Result<(), String>> {
        match convert(team) {
            Ok(team) => Box::pin(self.save_team(team)),
            Err(error) => Box::pin(std::future::ready(Err(error))),
        }
    }

    fn delete(&self, id: &str) -> Reply<Result<(), String>> {
        Box::pin(self.delete_team(id.to_owned()))
    }

    fn export(&self, ids: Vec<String>, path: String) -> Reply<Result<(), String>> {
        Box::pin(self.export_teams(ids, path))
    }

    fn read_file(&self, path: String) -> Reply<Result<Vec<Team>, String>> {
        let reply = self.read_team_file(path);
        Box::pin(async move { convert(reply.await?) })
    }

    fn options(&self) -> Reply<Result<Options, String>> {
        let reply = self.agent_options();
        Box::pin(async move {
            let parse = |list: Value| match list {
                // One option this version can't read leaves the others.
                Value::Array(list) => list.into_iter().filter_map(|o| serde_json::from_value::<ConfigOption>(o).ok()).collect(),
                _ => Vec::new(),
            };
            Ok(reply.await?.into_iter().map(|(agent, list)| (agent, parse(list))).collect())
        })
    }
}

enum View {
    List,
    Edit(Box<Editor>),
    /// The ids picked.
    Export(Vec<String>),
    Import {
        file: String,
        items: Vec<ImportItem>,
        choices: Vec<ImportChoice>,
    },
}

struct Editor {
    team: Team,
    /// As it was opened.
    original: Team,
    name: Entity<InputState>,
    /// The team's 팀 사용 수칙.
    rules: Entity<InputState>,
    /// The role input of each member, in their order.
    roles: Vec<(Entity<InputState>, Subscription)>,
    _name: Subscription,
    _rules: Subscription,
}

/// One `<select>` of the editor.
struct Select {
    id: String,
    choices: Vec<Choice>,
    value: String,
}

fn choice(value: impl Into<String>, name: impl Into<String>) -> Choice {
    Choice { value: value.into(), name: name.into(), group: None }
}

pub struct TeamsPanel {
    store: Entity<Store>,
    /// `None` in the demo.
    api: Option<Rc<dyn TeamsApi>>,
    options: Options,
    view: View,
    error: Option<SharedString>,
    notice: Option<SharedString>,
    /// Something is being saved or read.
    busy: bool,
    /// Gets the keys when the view changes, so that Escape goes back one step.
    focus: FocusHandle,
    /// For the ids of new members.
    added: usize,
    _store: Subscription,
}

/// Enter in this panel presses the focused button, instead of closing the dialog around it.
struct KeysBound;

impl Global for KeysBound {}

fn now() -> u128 {
    std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_millis()
}

fn new_team_id() -> String {
    format!("team-{}", now())
}

impl TeamsPanel {
    pub fn new(frame: Entity<Frame>, api: Option<Rc<dyn TeamsApi>>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        if !cx.has_global::<KeysBound>() {
            cx.set_global(KeysBound);
            cx.bind_keys([KeyBinding::new("enter", NoAction, Some(CONTEXT))]);
        }
        let store = frame.read(cx).store.clone();
        let subscription = cx.subscribe(&store, |_, _, event, cx| {
            let StoreEvent::Changed(changes) = event;
            if changes.teams_changed || changes.agents_changed {
                cx.notify();
            }
        });
        if let Some(reply) = api.as_ref().map(|api| api.options()) {
            cx.spawn(async move |this, cx| {
                let result = reply.await;
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(options) => this.options = options,
                        Err(error) => this.error = Some(error.into()),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        Self {
            store,
            api,
            options: Options::new(),
            view: View::List,
            error: None,
            notice: None,
            busy: false,
            focus: cx.focus_handle(),
            added: 0,
            _store: subscription,
        }
    }

    /// The backend for one more action: none while another one is under way.
    fn api(&mut self, cx: &mut Context<Self>) -> Option<Rc<dyn TeamsApi>> {
        if self.busy {
            return None;
        }
        if self.api.is_none() {
            self.error = Some("여기서는 팀을 바꿀 수 없어요.".into());
            cx.notify();
        }
        self.api.clone()
    }

    fn show(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        self.view = view;
        self.error = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Runs one action of the backend. After one that `changes` teams they are read again for the
    /// whole app, also if the dialog is closed by then.
    fn run<T: 'static>(
        &mut self,
        work: impl Future<Output = Result<T, String>> + 'static,
        changes: bool,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let (api, store) = (self.api.clone().filter(|_| changes), self.store.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // Some may have been saved even if the last one failed.
            if let Some(api) = api
                && let Ok(teams) = api.teams().await
            {
                let _ = cx.update(|_, cx| store.update(cx, |store, cx| store.set_teams(teams, cx)));
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(value) => done(this, value, window, cx),
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A question over the settings dialog.
    fn ask(
        &mut self,
        title: &'static str,
        message: String,
        ok: &'static str,
        then: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The focus returns to where it is now, and the button that asked may be gone by then.
        self.focus.focus(window, cx);
        let (this, then) = (cx.entity(), Rc::new(then));
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (this, then) = (this.clone(), then.clone());
            dialog
                .centered()
                .title(title)
                .description(message.clone())
                .confirm()
                .ok_text(ok)
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("취소")
                .on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| then(this, window, cx));
                    true
                })
        });
    }

    fn unsaved(&self) -> bool {
        matches!(&self.view, View::Edit(editor) if editor.team != editor.original)
    }

    /// Whether the settings may close now. If not, asks about the unsaved changes, and closes them after a yes.
    pub fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.unsaved() {
            return true;
        }
        let message = "저장하지 않은 변경 사항이 있어요. 버리고 설정을 닫을까요?".to_owned();
        let discard = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.show(View::List, window, cx);
            // The question itself closes first.
            window.defer(cx, |window, cx| window.close_dialog(cx));
        };
        self.ask("변경 사항 버리기", message, "버리기", discard, window, cx);
        false
    }

    /// Back to the list; unsaved changes are asked about.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.unsaved() {
            let message = "저장하지 않은 변경 사항이 있어요. 버리고 팀 목록으로 돌아갈까요?".to_owned();
            let discard = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| this.show(View::List, window, cx);
            self.ask("변경 사항 버리기", message, "버리기", discard, window, cx);
        } else {
            self.show(View::List, window, cx);
        }
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.view, View::List) {
            cx.propagate();
        } else {
            self.back(window, cx);
        }
    }

    // ---- the list ----

    fn delete(&mut self, team: &Team, window: &mut Window, cx: &mut Context<Self>) {
        let (id, message) = (team.id.clone(), format!("'{}' 팀을 삭제할까요?", team.name));
        let delete = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            let Some(api) = this.api(cx) else { return };
            this.notice = None;
            this.run(api.delete(&id), true, |_, _, _, _| {}, window, cx);
        };
        self.ask("팀 삭제", message, "삭제", delete, window, cx);
    }

    // ---- the editor ----

    fn input(text: &str, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let text = text.to_owned();
        cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(text))
    }

    fn role(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> (Entity<InputState>, Subscription) {
        let input = Self::input(text, "역할: 이 멤버에게 맡길 일 (예: 테스트 작성, 반복 작업)", window, cx);
        let typed = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            let View::Edit(editor) = &mut this.view else { return };
            let at = editor.roles.iter().position(|(role, _)| *role == input);
            if let (InputEvent::Change, Some(at)) = (event, at) {
                editor.team.members[at].role = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        (input, typed)
    }

    /// Text past the limit stays as typed; saving says so (`team_edit::invalid`).
    fn rules_input(text: &str, window: &mut Window, cx: &mut Context<Self>) -> (Entity<InputState>, Subscription) {
        let text = text.to_owned();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("예: Gemini를 먼저 쓰고, Opus는 어려운 작업에만 써 주세요")
                .default_value(text)
        });
        let typed = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if let (InputEvent::Change, View::Edit(editor)) = (event, &mut this.view) {
                editor.team.rules = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        (input, typed)
    }

    fn edit(&mut self, team: Team, window: &mut Window, cx: &mut Context<Self>) {
        // Shipped teams are only copied.
        if team.builtin {
            return;
        }
        let name = Self::input(&team.name, "예: 빠르게", window, cx);
        let typed = cx.subscribe(&name, |this, input, event: &InputEvent, cx| {
            if let (InputEvent::Change, View::Edit(editor)) = (event, &mut this.view) {
                editor.team.name = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        let (rules, rules_typed) = Self::rules_input(&team.rules, window, cx);
        let roles = team.members.iter().map(|m| self.role(&m.role, window, cx)).collect();
        self.notice = None;
        let editor = Editor { original: team.clone(), team, name, rules, roles, _name: typed, _rules: rules_typed };
        self.show(View::Edit(Box::new(editor)), window, cx);
    }

    fn change(&mut self, change: impl FnOnce(&mut Team), cx: &mut Context<Self>) {
        if let View::Edit(editor) = &mut self.view {
            change(&mut editor.team);
            cx.notify();
        }
    }

    fn add_member(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.added += 1;
        // A placeholder until saving names it, so other members can pick it as a fallback.
        let member = team_edit::new_member(format!("new-{}-{}", now(), self.added), &self.store.read(cx).state.agents);
        let role = self.role("", window, cx);
        if let View::Edit(editor) = &mut self.view {
            editor.team.members.push(member);
            editor.roles.push(role);
            cx.notify();
        }
    }

    fn remove_member(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let View::Edit(editor) = &mut self.view
            && at < editor.team.members.len()
        {
            editor.team.members.remove(at);
            drop(editor.roles.remove(at));
            // Its button had the focus.
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let View::Edit(editor) = &self.view else { return };
        if let Some(why) = team_edit::invalid(&editor.team) {
            self.error = Some(why.into());
            return cx.notify();
        }
        let state = &self.store.read(cx).state;
        let known = Known { agents: &state.agents, profiles: &state.profiles, options: &self.options };
        let team = team_edit::with_names(&editor.team, &known);
        let Some(api) = self.api(cx) else { return };
        let done = |this: &mut Self, (), window: &mut Window, cx: &mut Context<Self>| this.show(View::List, window, cx);
        self.run(api.save(&team), true, done, window, cx);
    }

    // ---- team files ----

    fn start_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notice = None;
        let picks = team_edit::default_export_ids(&self.store.read(cx).state.teams);
        self.show(View::Export(picks), window, cx);
    }

    fn pick_export(&mut self, id: &str, on: bool, cx: &mut Context<Self>) {
        if let View::Export(picks) = &mut self.view {
            picks.retain(|pick| pick != id);
            if on {
                picks.push(id.to_owned());
            }
            cx.notify();
        }
    }

    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let View::Export(ids) = &self.view else { return };
        let (ids, count) = (ids.clone(), ids.len());
        let Some(api) = self.api(cx) else { return };
        let folder = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let picked = cx.prompt_for_new_path(&folder, Some(team_edit::TEAM_FILE_NAME));
        let work = async move {
            let path = match picked.await {
                Ok(Ok(Some(path))) => path,
                Ok(Err(error)) => return Err(format!("파일 선택 창을 열 수 없어요: {error}")),
                _ => return Ok(false),
            };
            api.export(ids, path.to_string_lossy().into_owned()).await.map(|()| true)
        };
        let done = move |this: &mut Self, saved, window: &mut Window, cx: &mut Context<Self>| {
            if saved {
                this.notice = Some(format!("{count}개 팀을 내보냈어요.").into());
                this.show(View::List, window, cx);
            }
        };
        self.run(work, false, done, window, cx);
    }

    fn start_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notice = None;
        let Some(api) = self.api(cx) else { return };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("팀 파일 선택".into()),
        });
        let work = async move {
            let path = match picked.await {
                Ok(Ok(paths)) => paths.and_then(|paths| paths.into_iter().next()),
                Ok(Err(error)) => return Err(format!("파일 선택 창을 열 수 없어요: {error}")),
                Err(_) => None,
            };
            let Some(path) = path else { return Ok(None) };
            let teams = api.read_file(path.to_string_lossy().into_owned()).await?;
            let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            Ok(Some((file, teams)))
        };
        let done = |this: &mut Self, read: Option<(String, Vec<Team>)>, window: &mut Window, cx: &mut Context<Self>| {
            let Some((file, teams)) = read else { return };
            // Another view was opened while the file was read.
            if !matches!(this.view, View::List) {
                return;
            }
            let state = &this.store.read(cx).state;
            let items = team_edit::import_items(teams, &state.teams, &state.agents, &state.profiles);
            let choices = vec![ImportChoice::default(); items.len()];
            this.show(View::Import { file, items, choices }, window, cx);
        };
        self.run(work, false, done, window, cx);
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let View::Import { items, choices, .. } = &self.view else { return };
        let (stamp, count) = (now(), items.len());
        let teams = team_edit::plan_import(items, choices, |i| format!("team-{stamp}-{i}"));
        let Some(api) = self.api(cx) else { return };
        let work = async move {
            for team in &teams {
                api.save(team).await?;
            }
            Ok(())
        };
        let done = move |this: &mut Self, (), window: &mut Window, cx: &mut Context<Self>| {
            this.notice = Some(format!("{count}개 팀을 가져왔어요.").into());
            this.show(View::List, window, cx);
        };
        self.run(work, true, done, window, cx);
    }

    // ---- drawing ----

    fn button(
        &self,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        let id: SharedString = id.into();
        let selector = id.to_string();
        Button::new(id)
            .debug_selector(move || selector.clone())
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
    }

    fn error_line(&self, cx: &App) -> Option<Div> {
        let t = tokens(cx);
        let line = div().debug_selector(|| "team-error".into()).text_size(text(12.5)).text_color(t.danger);
        self.error.clone().map(|error| line.child(error))
    }

    fn name_line(name: &str, builtin: bool, extra: String, cx: &App) -> Div {
        let t = tokens(cx);
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(name.to_owned()))
            .when(builtin, |line| line.child(div().flex_none().text_size(text(12.)).text_color(t.muted).child("기본 제공")))
            .child(div().flex_none().text_size(text(12.5)).text_color(t.muted).child(extra))
    }

    fn list(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let state = &self.store.read(cx).state;
        let teams: Vec<Team> = usable_teams(&state.teams, &state.agents).into_iter().cloned().collect();
        let head = div()
            .flex()
            .items_start()
            .justify_between()
            .gap(px(12.))
            .child(div().flex_1().min_w_0().child(settings::note(
                "총괄이 일을 맡길 수 있는 멤버 명단이에요. 에이전트 모드의 입력창에서 팀을 고를 수 있어요.",
                cx,
            )))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(6.))
                    .child(self.button("team-export", cx, Self::start_export).small().icon(IconName::Upload).label("내보내기"))
                    .child(self.button("team-import", cx, Self::start_import).small().icon(IconName::Download).label("가져오기"))
                    .child(
                        self.button("team-new", cx, |this, window, cx| this.edit(team_edit::new_team(new_team_id()), window, cx))
                            .small()
                            .icon(IconName::Plus)
                            .label("새 팀"),
                    ),
            );
        let rows = teams.into_iter().enumerate().map(|(i, team)| {
            let copy = {
                let team = team.clone();
                move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.edit(team_edit::copy_of(&team, new_team_id()), window, cx)
                }
            };
            let text = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(Self::name_line(&team.name, team.builtin, team_edit::summary(&team), cx))
                .child(div().truncate().text_size(text(12.5)).text_color(t.muted).child(team_edit::member_names(&team)));
            let row = settings::list_row(cx).py(px(10.)).gap(px(6.)).child(text);
            if team.builtin {
                let copy = self.button(format!("team-copy-{i}"), cx, copy);
                return row.child(copy.small().icon(IconName::Copy).label("복제해서 새 팀으로")).into_any_element();
            }
            let (edited, deleted) = (team.clone(), team);
            let edit = self.button(format!("team-edit-{i}"), cx, move |this, window, cx| this.edit(edited.clone(), window, cx));
            let delete = self.button(format!("team-delete-{i}"), cx, move |this, window, cx| this.delete(&deleted, window, cx));
            row.child(edit.ghost().small().icon(IconName::Pencil).tooltip("편집"))
                .child(self.button(format!("team-copy-{i}"), cx, copy).ghost().small().icon(IconName::Copy).tooltip("복제"))
                .child(delete.ghost().small().icon(IconName::Trash).tooltip("삭제"))
                .into_any_element()
        });
        let rows: Vec<_> = rows.collect();
        let notice = self.notice.clone().map(|notice| settings::note(notice, cx).debug_selector(|| "team-notice".into()));
        let mut parts = vec![head.into_any_element()];
        parts.extend(notice.map(IntoElement::into_any_element));
        parts.push(div().flex().flex_col().children(rows).into_any_element());
        parts.extend(self.error_line(cx).map(IntoElement::into_any_element));
        parts
    }

    /// "← 팀 목록"
    fn back_link(&self, cx: &mut Context<Self>) -> AnyElement {
        let back = self.button("team-back", cx, Self::back).ghost().small().icon(IconName::ArrowLeft).label("팀 목록");
        div().flex().child(back).into_any_element()
    }

    /// Cancel and the main action, at the right.
    fn actions(&self, main: Button, cx: &mut Context<Self>) -> AnyElement {
        let cancel = self.button("team-cancel", cx, Self::back).label("취소");
        div().flex().justify_end().gap(px(8.)).mt(px(8.)).child(cancel).child(main.primary()).into_any_element()
    }

    fn select(&self, select: Select, pick: impl Fn(&mut Team, &str) + 'static, cx: &mut Context<Self>) -> AnyElement {
        let Select { id, choices, value } = select;
        let shown = choices.iter().find(|c| c.value == value).map_or_else(|| value.clone(), |c| c.name.clone());
        let (this, pick) = (cx.entity().downgrade(), Rc::new(pick));
        let selector = id.clone();
        Button::new(SharedString::from(id))
            .debug_selector(move || selector.clone())
            .outline()
            .small()
            .max_w(px(280.))
            .label(shown)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                let mut group = None;
                for choice in &choices {
                    if choice.group != group {
                        group = choice.group.clone();
                        if let Some(name) = &group {
                            menu = menu.label(name.clone());
                        }
                    }
                    let (this, pick, picked) = (this.clone(), pick.clone(), choice.value.clone());
                    let item = PopupMenuItem::new(choice.name.clone()).checked(choice.value == value);
                    menu = menu.item(item.on_click(move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.change(|team| pick(team, &picked), cx));
                    }));
                }
                menu.scrollable(true).max_h(px(320.))
            })
            .into_any_element()
    }

    fn member(&self, at: usize, editor: &Editor, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let state = &self.store.read(cx).state;
        let (known_agents, profiles) = (state.agents.clone(), state.profiles.clone());
        let member = &editor.team.members[at];
        let agent = known_agents.iter().find(|a| a.id == member.agent_id);
        let options = self.options.get(&member.agent_id);
        let known = Known { agents: &known_agents, profiles: &profiles, options: &self.options };
        let id = |field: &str| format!("member-{at}-{field}");

        let listed = known_agents.iter().filter(|a| a.installed || a.id == member.agent_id);
        let agents = listed.map(|a| {
            let name = if a.installed { a.name.clone() } else { format!("{} (설치 안 됨)", a.name) };
            choice(a.id.clone(), name)
        });
        let agents = Select { id: id("agent"), choices: agents.collect(), value: member.agent_id.clone() };

        let own = profiles.iter().filter(|p| p.agent_id == member.agent_id);
        let own: Vec<_> = own.map(|p| choice(p.id.clone(), p.name.clone())).collect();
        let accounts = (agent.is_some_and(|a| a.multi_account) && !own.is_empty()).then(|| {
            let choices = std::iter::once(choice(DEFAULT_PROFILE, "기본 계정")).chain(own).collect();
            Select { id: id("account"), choices, value: member.profile_id.clone() }
        });

        // A select over one of the agent's options; the empty choice keeps the agent's default.
        let option = |field: &str, label: &str, option: Option<&ConfigOption>| {
            option.map(|option| {
                let default = choice("", format!("{label}: 기본값"));
                let choices = std::iter::once(default).chain(team_edit::choices(Some(option))).collect();
                let value = member.config.get(&option.id).and_then(Value::as_str).unwrap_or_default();
                (option.id.clone(), Select { id: id(field), choices, value: value.to_owned() })
            })
        };
        // Permission is a launch option for some agents (dsh) and a config option for others (Claude).
        let launch = agent.and_then(|a| a.launch_options.iter().find(|o| o.category.as_deref() == Some("mode")));
        let mode = if launch.is_none() { team_edit::mode_option(options) } else { None };
        let configs = [
            option("model", "모델", team_edit::model_option(options)),
            option("effort", "추론 강도", team_edit::effort_option(options)),
        ];
        let mode = option("permission", "권한", mode);

        let mut selects = vec![self.select(agents, move |team, v| team_edit::set_agent(&mut team.members[at], v), cx)];
        if let Some(accounts) = accounts {
            let pick = move |team: &mut Team, v: &str| team.members[at].profile_id = v.into();
            selects.push(self.select(accounts, pick, cx));
        }
        for (key, select) in configs.into_iter().chain([mode]).flatten() {
            let pick = move |team: &mut Team, v: &str| team_edit::set_config(&mut team.members[at], &key, v);
            selects.push(self.select(select, pick, cx));
        }
        if let Some(launch) = launch {
            let choices = launch.choices.iter().map(|c| choice(c.value.clone(), c.name.clone())).collect();
            let value = member.launch.get(&launch.id).unwrap_or(&launch.default).clone();
            let key = launch.id.clone();
            let pick = move |team: &mut Team, v: &str| {
                team.members[at].launch.insert(key.clone(), v.into());
            };
            selects.push(self.select(Select { id: id("permission"), choices, value }, pick, cx));
        }
        let others = editor.team.members.iter().enumerate().filter(|(n, _)| *n != at);
        let others: Vec<_> =
            others.map(|(_, o)| choice(o.id.clone(), format!("대체 멤버: {}", team_edit::describe(o, &known).0))).collect();
        if !others.is_empty() {
            let value = member.fallback.clone().filter(|to| others.iter().any(|o| &o.value == to)).unwrap_or_default();
            let choices = std::iter::once(choice("", "대체 멤버: 자동")).chain(others).collect();
            let pick = move |team: &mut Team, v: &str| team.members[at].fallback = (!v.is_empty()).then(|| v.into());
            let fallback = self.select(Select { id: id("fallback"), choices, value }, pick, cx);
            let tip = "이 멤버가 사용 한도에 걸리면 작업을 넘겨받을 멤버예요";
            selects
                .push(div().id(("member-fallback", at)).tooltip(crate::shell_menu::tip(tip)).child(fallback).into_any_element());
        }

        let remove = self.button(id("remove"), cx, move |this, window, cx| this.remove_member(at, window, cx));
        let hint = options.is_none().then(|| {
            let name = agent.map_or(&member.agent_id, |a| &a.name);
            settings::note(format!("{name}로 대화를 한 번 시작하면 모델과 권한 목록이 보여요."), cx)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .border_1()
            .border_color(t.border)
            .rounded(px(10.))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .child(div().flex().flex_1().min_w_0().flex_wrap().gap(px(6.)).children(selects))
                    .child(remove.ghost().small().icon(IconName::Trash).tooltip("멤버 삭제")),
            )
            .children(hint)
            .child(div().debug_selector(move || format!("member-{at}-role")).child(Input::new(&editor.roles[at].0).small()))
            .into_any_element()
    }

    fn editor(&self, editor: &Editor, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let team = &editor.team;
        let field = |label: &'static str| {
            div().flex().flex_col().gap(px(4.)).child(div().text_size(text(12.5)).text_color(t.muted).child(label))
        };
        let isolation = Select {
            id: "team-isolation".into(),
            choices: vec![
                choice("worktree", "작업별 분리 후 병합 (git worktree)"),
                choice("shared", "같은 폴더에서 한 번에 하나"),
            ],
            value: if team.isolation == "shared" { "shared" } else { "worktree" }.into(),
        };
        let parallel = Select {
            id: "team-parallel".into(),
            choices: (1..=5).map(|n| choice(n.to_string(), format!("{n}개"))).collect(),
            value: team.max_parallel.to_string(),
        };
        let fields = div()
            .flex()
            .items_end()
            .gap(px(12.))
            .child(
                field("팀 이름")
                    .flex_1()
                    .min_w_0()
                    .child(div().debug_selector(|| "team-name".into()).child(Input::new(&editor.name).small())),
            )
            .child(field("파일 수정 작업").child(self.select(isolation, |team, v| team.isolation = v.into(), cx)))
            .child(field("동시 작업").child(self.select(
                parallel,
                |team, v| team.max_parallel = v.parse().unwrap_or(team.max_parallel),
                cx,
            )));
        let rules = field("팀 사용 수칙 (선택)")
            .child(div().debug_selector(|| "team-rules".into()).child(Input::new(&editor.rules).small()))
            .child(settings::note("총괄이 일을 맡길 멤버를 고를 때 따라요. 다음 메시지부터 적용돼요.", cx));
        let members: Vec<_> = (0..team.members.len()).map(|at| self.member(at, editor, cx)).collect();
        let add = self.button("member-add", cx, Self::add_member).small().icon(IconName::Plus).label("멤버 추가");
        let save = self.button("team-save", cx, Self::save).label("저장").disabled(self.busy);
        let mut parts = vec![
            self.back_link(cx),
            fields.into_any_element(),
            rules.into_any_element(),
            settings::note("멤버", cx).mt(px(4.)).into_any_element(),
            div().flex().flex_col().gap(px(8.)).children(members).into_any_element(),
            div().flex().child(add).into_any_element(),
        ];
        parts.extend(self.error_line(cx).map(IntoElement::into_any_element));
        parts.push(self.actions(save, cx));
        parts
    }

    fn export_view(&self, picks: &[String], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let teams = self.store.read(cx).state.teams.clone();
        let rows: Vec<_> = teams
            .into_iter()
            .enumerate()
            .map(|(i, team)| {
                let id = team.id.clone();
                let check = Checkbox::new(("export-team", i))
                    .debug_selector(move || format!("export-check-{i}"))
                    .checked(picks.contains(&team.id))
                    .accessibility_label(team.name.clone())
                    .on_change(cx.listener(move |this, on: &bool, _, cx| this.pick_export(&id, *on, cx)));
                let members = format!("멤버 {}명", team.members.len());
                settings::list_row(cx).child(check).child(Self::name_line(&team.name, team.builtin, members, cx))
            })
            .collect();
        let export = self.button("export-run", cx, Self::export).label("내보내기").disabled(self.busy || picks.is_empty());
        let mut parts = vec![
            self.back_link(cx),
            settings::note("내보낼 팀", cx).into_any_element(),
            settings::note("고른 팀을 팀 파일 하나로 저장해요. 기본 제공 팀도 함께 저장할 수 있어요.", cx).into_any_element(),
            div().flex().flex_col().children(rows).into_any_element(),
        ];
        parts.extend(self.error_line(cx).map(IntoElement::into_any_element));
        parts.push(self.actions(export, cx));
        parts
    }

    fn import_view(&self, file: &str, items: &[ImportItem], choices: &[ImportChoice], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let small = |text: String| div().text_size(crate::theme::text(12.5)).text_color(t.muted).child(text);
        let rows: Vec<_> = items
            .iter()
            .zip(choices)
            .enumerate()
            .map(|(i, (item, &chosen))| {
                let members = format!("멤버 {}명", item.team.members.len());
                let conflict = item.conflict.as_ref().map(|(_, name)| small(format!("같은 이름의 팀 '{name}'이 있어요.")));
                let issues = item
                    .issues
                    .iter()
                    .enumerate()
                    .map(|(n, issue)| small(issue.clone()).debug_selector(move || format!("import-issue-{i}-{n}")));
                let text = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(Self::name_line(&item.team.name, false, members, cx))
                    .child(small(team_edit::member_names(&item.team)).truncate())
                    .children(conflict)
                    .children(issues);
                let select = item.conflict.is_some().then(|| self.import_choice(i, chosen, cx));
                settings::list_row(cx).child(text).children(select)
            })
            .collect();
        let count = items.len();
        let import = self.button("import-run", cx, Self::import).label(format!("{count}개 가져오기")).disabled(self.busy);
        let found = format!("{file} 파일에서 팀 {count}개를 찾았어요. 가져오기 전에 확인해 주세요.");
        let mut parts = vec![
            self.back_link(cx),
            settings::note("가져올 팀", cx).into_any_element(),
            settings::note(found, cx).into_any_element(),
            div().flex().flex_col().children(rows).into_any_element(),
        ];
        parts.extend(self.error_line(cx).map(IntoElement::into_any_element));
        parts.push(self.actions(import, cx));
        parts
    }

    /// What to do about a team of the same name.
    fn import_choice(&self, at: usize, chosen: ImportChoice, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        Button::new(("import-choice", at))
            .debug_selector(move || format!("import-choice-{at}"))
            .outline()
            .small()
            .label(chosen.label())
            .accessibility_label(format!("같은 이름의 팀 처리: {}", chosen.label()))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for choice in [ImportChoice::Copy, ImportChoice::Overwrite] {
                    let this = this.clone();
                    let item = PopupMenuItem::new(choice.label()).checked(choice == chosen);
                    menu = menu.item(item.on_click(move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            if let View::Import { choices, .. } = &mut this.view {
                                choices[at] = choice;
                                cx.notify();
                            }
                        });
                    }));
                }
                menu
            })
            .into_any_element()
    }
}

impl Render for TeamsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let parts = match &self.view {
            View::List => self.list(cx),
            View::Edit(editor) => self.editor(editor, cx),
            View::Export(picks) => self.export_view(picks, cx),
            View::Import { file, items, choices } => self.import_view(file, items, choices, cx),
        };
        div()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::cancel))
            .flex()
            .flex_col()
            .gap(px(10.))
            .text_size(text(13.5))
            .children(parts)
    }
}

#[cfg(test)]
#[path = "settings_teams_tests.rs"]
mod tests;
