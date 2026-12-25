//! The accounts of each agent: a tab of the settings.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use baton_bridge::{Admin, LoginRequest};
use baton_model::{AgentInfo, AuthStatus, DEFAULT_PROFILE, Profile, account_key};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    input::{self, Input, InputEvent, InputState},
};
use gpui_kit_assets::IconName;

use crate::{
    settings,
    shell_frame::Frame,
    shell_menu::tip,
    store::StoreEvent,
    store_api::Reply,
    theme::{Tokens, text, tokens},
};

/// What the panel needs from the backend; faked in its tests.
pub trait AccountsApi {
    fn create_profile(&self, agent_id: String, name: String) -> Reply<Result<Profile, String>>;
    fn rename_profile(&self, id: String, name: String) -> Reply<Result<(), String>>;
    fn delete_profile(&self, agent_id: String, id: String) -> Reply<Result<(), String>>;
}

impl AccountsApi for Admin {
    fn create_profile(&self, agent_id: String, name: String) -> Reply<Result<Profile, String>> {
        let reply = Admin::create_profile(self, agent_id, name);
        Box::pin(async move {
            reply.await.map(|p| Profile {
                id: p.id,
                agent_id: p.agent_id,
                name: p.name,
                home: p.home.map(|h| h.display().to_string()),
            })
        })
    }

    fn rename_profile(&self, id: String, name: String) -> Reply<Result<(), String>> {
        Box::pin(Admin::rename_profile(self, id, name))
    }

    fn delete_profile(&self, agent_id: String, id: String) -> Reply<Result<(), String>> {
        Box::pin(Admin::delete_profile(self, agent_id, id))
    }
}

/// Subtitle for an account row, matching `AgentAccounts` in `SettingsModal.tsx`.
fn account_status_text(identity: Option<&AuthStatus>, is_default: bool) -> String {
    if let Some(email) = identity.and_then(|id| id.account.as_ref()?.email.as_deref()) {
        return match identity.and_then(|id| id.label.as_deref()) {
            Some(label) => format!("{email} · {label}"),
            None => email.to_owned(),
        };
    }
    if let Some(label) = identity.and_then(|id| id.label.as_deref()) {
        return format!("로그인됨 · {label}");
    }
    if identity.is_some_and(|id| id.kind == "none") {
        return "로그인 안 됨".to_owned();
    }
    if is_default {
        "기존 로그인 사용".to_owned()
    } else {
        "로그인 상태는 이 계정으로 대화하면 표시돼요".to_owned()
    }
}

/// Confirmation message before deleting a named account.
/// Shared accounts adopted from the shipping app keep their folder on disk.
fn delete_confirm_message(label: &str, shared: bool) -> String {
    if shared {
        format!("'{label}' 계정을 삭제할까요? 기존 Baton의 로그인은 그대로 남아요.")
    } else {
        format!("'{label}' 계정을 삭제할까요? 이 계정의 로그인 정보도 지워져요.")
    }
}

struct NameEdit {
    /// `None` while adding a new account; `Some(id)` while renaming an existing one.
    profile_id: Option<String>,
    input: Entity<InputState>,
    _subscription: Subscription,
}

pub struct AccountsPanel {
    frame: Entity<Frame>,
    /// `None` in the demo.
    api: Option<Rc<dyn AccountsApi>>,
    editing: HashMap<String, NameEdit>,
    busy: HashSet<String>,
    errors: HashMap<String, String>,
    _store_sub: Subscription,
}

impl AccountsPanel {
    pub fn new(frame: Entity<Frame>, api: Option<Rc<dyn AccountsApi>>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = frame.read(cx).store.clone();
        let _store_sub = cx.subscribe(&store, |_, _, event: &StoreEvent, cx| {
            let StoreEvent::Changed(changes) = event;
            if changes.agents_changed {
                cx.notify();
            }
        });
        Self {
            frame,
            api,
            editing: HashMap::new(),
            busy: HashSet::new(),
            errors: HashMap::new(),
            _store_sub,
        }
    }

    fn begin_edit(
        &mut self,
        agent_id: String,
        profile_id: Option<String>,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let select_all = profile_id.is_some();
        let input = cx.new(|cx| {
            let state = InputState::new(window, cx);
            if select_all {
                state.default_value(initial)
            } else {
                state.placeholder("계정 이름 (예: 회사)")
            }
        });
        let submit_agent = agent_id.clone();
        let subscription = cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } if !input.read(cx).is_composing() => {
                this.submit_edit(&submit_agent, window, cx);
            }
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        let focused = input.clone();
        window.defer(cx, move |window, cx| {
            focused.update(cx, |input, cx| {
                input.focus(window, cx);
                if select_all {
                    input.select_all(window, cx);
                }
            });
        });
        self.errors.remove(&agent_id);
        self.editing.insert(agent_id, NameEdit { profile_id, input, _subscription: subscription });
        cx.notify();
    }

    fn cancel_edit(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        if self.busy.contains(agent_id) {
            return;
        }
        if self.editing.remove(agent_id).is_some() {
            cx.notify();
        }
    }

    fn submit_edit(&mut self, agent_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.contains(agent_id) {
            return;
        }
        let Some(api) = self.api.clone() else { return };
        let Some(edit) = self.editing.get(agent_id) else { return };
        let name = edit.input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let id = agent_id.to_owned();
        if let Some(profile_id) = edit.profile_id.clone() {
            let reply = api.rename_profile(profile_id, name);
            return self.change(id, reply, |this, id, (), _, _| drop(this.editing.remove(&id)), window, cx);
        }
        let reply = api.create_profile(id.clone(), name);
        let created = |this: &mut Self, id: String, created: Profile, window: &mut Window, cx: &mut Context<Self>| {
            this.editing.remove(&id);
            // A new account is useless until logged in, so start that right away.
            let agents = &this.frame.read(cx).store.read(cx).state.agents;
            if let Some(agent_name) = agents.iter().find(|a| a.id == id && a.can_login).map(|a| a.name.clone()) {
                this.open_login(&id, &agent_name, &created.id, Some(&created.name), true, window, cx);
            }
        };
        self.change(id, reply, created, window, cx);
    }

    /// Waits for a change to the agent's accounts. The app's list is read again even if the settings
    /// were closed meanwhile; `done` runs only while they are open.
    fn change<T: 'static>(
        &mut self,
        agent_id: String,
        reply: Reply<Result<T, String>>,
        done: impl FnOnce(&mut Self, String, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.errors.remove(&agent_id);
        self.busy.insert(agent_id.clone());
        cx.notify();
        let store = self.frame.read(cx).store.downgrade();
        cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            store.update(cx, |store, cx| store.reload_profiles(cx)).ok();
            this.update_in(cx, |this, window, cx| {
                this.busy.remove(&agent_id);
                match result {
                    Ok(value) => done(this, agent_id, value, window, cx),
                    Err(error) => drop(this.errors.insert(agent_id, error)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn open_login(
        &mut self,
        agent_id: &str,
        agent_name: &str,
        profile_id: &str,
        profile_name: Option<&str>,
        after_create: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_workspace = self.frame.read(cx).store.read(cx).state.workspace.is_some();
        if !has_workspace {
            let message = if after_create {
                "계정을 만들었어요. 로그인 터미널을 열려면 먼저 폴더를 열어 주세요."
            } else {
                "로그인 터미널을 열려면 먼저 폴더를 열어 주세요."
            };
            self.errors.insert(agent_id.to_owned(), message.to_owned());
            cx.notify();
            return;
        }
        let title = match profile_name {
            Some(name) => format!("{agent_name} ({name}) 로그인"),
            None => format!("{agent_name} 로그인"),
        };
        let login = LoginRequest {
            agent_id: agent_id.to_owned(),
            profile_id: profile_id.to_owned(),
            args: None,
        };
        // Also a confirmation that may be open above the settings.
        window.close_all_dialogs(cx);
        self.frame.update(cx, |frame, cx| frame.login(login, title, cx));
    }

    fn confirm_delete(
        &self,
        agent_id: String,
        profile: Profile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.api.is_none() || self.busy.contains(&agent_id) {
            return;
        }
        let shared = profile.home.is_some();
        let message = delete_confirm_message(&profile.name, shared);
        let selector = if shared { "acct-delete-shared" } else { "acct-delete-own" };
        let panel = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let panel = panel.clone();
            let (agent_id, profile_id) = (agent_id.clone(), profile.id.clone());
            dialog
                .centered()
                .title("계정 삭제")
                .description(div().debug_selector(move || selector.into()).child(message.clone()))
                .confirm()
                .ok_text("삭제")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("취소")
                .on_ok(move |_, window, cx| {
                    let _ = panel.update(cx, |this, cx| this.delete_profile(agent_id.clone(), profile_id.clone(), window, cx));
                    true
                })
        });
    }

    fn delete_profile(&mut self, agent_id: String, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        if self.busy.contains(&agent_id) {
            return;
        }
        let reply = api.delete_profile(agent_id.clone(), id);
        self.change(agent_id, reply, |_, _, (), _, _| {}, window, cx);
    }

    fn name_form(&self, agent_id: &str, edit: &NameEdit, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let input = edit.input.clone();
        let can_save = !busy && !input.read(cx).value().trim().is_empty();
        let (esc_agent, save_agent, cancel_agent) = (agent_id.to_owned(), agent_id.to_owned(), agent_id.to_owned());
        let (save_sel, cancel_sel) = (format!("acct-save-{agent_id}"), format!("acct-cancel-{agent_id}"));
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .capture_action(cx.listener(move |this, _: &input::Escape, _, cx| {
                if !input.read(cx).is_composing() {
                    cx.stop_propagation();
                    this.cancel_edit(&esc_agent, cx);
                }
            }))
            .child(div().flex_1().min_w_0().child(Input::new(&edit.input).small().disabled(busy)))
            .child(
                Button::new(SharedString::from(format!("acct-save-{agent_id}")))
                    .debug_selector(move || save_sel.clone())
                    .primary()
                    .small()
                    .label("저장")
                    .loading(busy)
                    .disabled(!can_save)
                    .on_click(cx.listener(move |this, _, window, cx| this.submit_edit(&save_agent, window, cx))),
            )
            .child(
                Button::new(SharedString::from(format!("acct-cancel-{agent_id}")))
                    .debug_selector(move || cancel_sel.clone())
                    .small()
                    .label("취소")
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| this.cancel_edit(&cancel_agent, cx))),
            )
            .into_any_element()
    }

    fn agent_section(
        &self,
        agent: &AgentInfo,
        profiles: Vec<Profile>,
        identities: &HashMap<String, AuthStatus>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let agent_id = agent.id.clone();
        let busy = self.busy.contains(&agent_id);
        let edit = self.editing.get(&agent_id);
        let adding = edit.is_some_and(|e| e.profile_id.is_none());
        let header_right = if !agent.multi_account {
            div()
                .id(SharedString::from(format!("acct-single-{agent_id}")))
                .text_size(text(12.5))
                .text_color(t.muted)
                .tooltip(tip("이 에이전트는 로그인 정보를 한곳에만 저장해서 계정을 나눌 수 없어요"))
                .child("계정 하나만 쓸 수 있어요")
                .into_any_element()
        } else if edit.is_none() {
            let add_agent = agent_id.clone();
            let add_sel = format!("acct-add-{agent_id}");
            Button::new(SharedString::from(format!("acct-add-{agent_id}")))
                .debug_selector(move || add_sel.clone())
                .small()
                .icon(IconName::Plus)
                .label("계정 추가")
                .disabled(self.api.is_none() || busy)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.begin_edit(add_agent.clone(), None, String::new(), window, cx);
                }))
                .into_any_element()
        } else {
            div().into_any_element()
        };

        let mut rows: Vec<AnyElement> = Vec::with_capacity(profiles.len() + 2);

        // Default account row.
        let default_identity = identities.get(&account_key(&agent_id, DEFAULT_PROFILE));
        let default_login = agent.can_login.then(|| {
            let (id, name) = (agent_id.clone(), agent.name.clone());
            let sel = format!("acct-login-{agent_id}-{DEFAULT_PROFILE}");
            Button::new(SharedString::from(format!("acct-login-{agent_id}-{DEFAULT_PROFILE}")))
                .debug_selector(move || sel.clone())
                .ghost()
                .small()
                .icon(Icon::new(IconName::LogIn))
                .tooltip("로그인")
                .disabled(busy)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_login(&id, &name, DEFAULT_PROFILE, None, false, window, cx);
                }))
        });
        rows.push(
            settings::list_row(cx)
                .min_h(px(46.))
                .gap(px(4.))
                .py(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_color(t.text).child("기본"))
                        .child(
                            div()
                                .text_size(text(12.5))
                                .text_color(t.muted)
                                .truncate()
                                .child(account_status_text(default_identity, true)),
                        ),
                )
                .children(default_login)
                .into_any_element(),
        );

        for profile in profiles {
            let row = if let Some(edit) = edit.filter(|e| e.profile_id.as_deref() == Some(profile.id.as_str())) {
                settings::list_row(cx)
                    .min_h(px(46.))
                    .py(px(6.))
                    .child(self.name_form(&agent_id, edit, busy, cx))
                    .into_any_element()
            } else {
                let identity = identities.get(&account_key(&agent_id, &profile.id));
                let login = agent.can_login.then(|| {
                    let (aid, aname, pid, pname) =
                        (agent_id.clone(), agent.name.clone(), profile.id.clone(), profile.name.clone());
                    let sel = format!("acct-login-{agent_id}-{}", profile.id);
                    Button::new(SharedString::from(format!("acct-login-{agent_id}-{}", profile.id)))
                        .debug_selector(move || sel.clone())
                        .ghost()
                        .small()
                        .icon(Icon::new(IconName::LogIn))
                        .tooltip("로그인")
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_login(&aid, &aname, &pid, Some(&pname), false, window, cx);
                        }))
                });
                let (edit_aid, edit_pid, edit_name) = (agent_id.clone(), profile.id.clone(), profile.name.clone());
                let (del_aid, del_profile) = (agent_id.clone(), profile.clone());
                let rename_sel = format!("acct-rename-{agent_id}-{}", profile.id);
                let delete_sel = format!("acct-delete-{agent_id}-{}", profile.id);
                settings::list_row(cx)
                    .min_h(px(46.))
                    .gap(px(4.))
                    .py(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_color(t.text).truncate().child(profile.name.clone()))
                            .child(
                                div()
                                    .text_size(text(12.5))
                                    .text_color(t.muted)
                                    .truncate()
                                    .child(account_status_text(identity, false)),
                            ),
                    )
                    .children(login)
                    .child(
                        Button::new(SharedString::from(format!("acct-rename-{agent_id}-{}", profile.id)))
                            .debug_selector(move || rename_sel.clone())
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Pencil))
                            .tooltip("이름 변경")
                            .disabled(self.api.is_none() || busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.begin_edit(edit_aid.clone(), Some(edit_pid.clone()), edit_name.clone(), window, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("acct-delete-{agent_id}-{}", profile.id)))
                            .debug_selector(move || delete_sel.clone())
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Trash))
                            .tooltip("삭제")
                            .disabled(self.api.is_none() || busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_delete(del_aid.clone(), del_profile.clone(), window, cx);
                            })),
                    )
                    .into_any_element()
            };
            rows.push(row);
        }

        if adding && let Some(edit) = edit {
            rows.push(
                settings::list_row(cx)
                    .min_h(px(46.))
                    .py(px(6.))
                    .child(self.name_form(&agent_id, edit, busy, cx))
                    .into_any_element(),
            );
        }

        let login_note = (!agent.login_note.is_empty()).then(|| settings::note(format!("로그인: {}", agent.login_note), cx));
        let error = self.errors.get(&agent_id).cloned().map(|msg| {
            let sel = format!("acct-error-{agent_id}");
            div().debug_selector(move || sel.clone()).text_size(text(12.5)).text_color(t.danger).child(msg)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .mb(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(agent.name.clone()))
                    .child(header_right),
            )
            .child(div().flex().flex_col().children(rows))
            .children(login_note)
            .children(error)
    }
}

impl Render for AccountsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (agents, profiles, identities) = {
            let state = &self.frame.read(cx).store.read(cx).state;
            let agents: Vec<AgentInfo> = state
                .agents
                .iter()
                .filter(|a| a.installed && (a.multi_account || a.can_login))
                .cloned()
                .collect();
            let profiles = state.profiles.clone();
            let identities: HashMap<String, AuthStatus> =
                state.identities.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            (agents, profiles, identities)
        };
        if agents.is_empty() {
            return div().child(settings::note("계정을 설정할 수 있는 설치된 에이전트가 없어요.", cx));
        }
        let sections = agents.into_iter().map(|agent| {
            let own: Vec<Profile> = profiles.iter().filter(|p| p.agent_id == agent.id).cloned().collect();
            self.agent_section(&agent, own, &identities, &t, cx)
        });
        div().flex().flex_col().children(sections)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::BTreeMap,
        prelude::v1::test,
    };

    use baton_model::{Action, AuthAccount};
    use gpui_component::Root;
    use serde_json::json;

    use super::*;
    use crate::{
        dialog_keys::press_enter,
        shell_menu,
        shell_saved::Saved,
        store::tests::{FakeApi, Later, fake, open as open_store},
    };

    /// Calls with their arguments, and the answers still to be given.
    type Calls<A, T> = RefCell<Vec<(A, Later<Result<T, String>>)>>;

    #[derive(Default)]
    struct FakeAccountsApi {
        creates: Calls<(String, String), Profile>,
        renames: Calls<(String, String), ()>,
        deletes: Calls<(String, String), ()>,
    }

    impl AccountsApi for FakeAccountsApi {
        fn create_profile(&self, agent_id: String, name: String) -> Reply<Result<Profile, String>> {
            let reply = Later::new();
            self.creates.borrow_mut().push(((agent_id, name), reply.clone()));
            Box::pin(reply)
        }

        fn rename_profile(&self, id: String, name: String) -> Reply<Result<(), String>> {
            let reply = Later::new();
            self.renames.borrow_mut().push(((id, name), reply.clone()));
            Box::pin(reply)
        }

        fn delete_profile(&self, agent_id: String, id: String) -> Reply<Result<(), String>> {
            let reply = Later::new();
            self.deletes.borrow_mut().push(((agent_id, id), reply.clone()));
            Box::pin(reply)
        }
    }

    fn agent(id: &str, name: &str, multi: bool, can_login: bool, installed: bool) -> AgentInfo {
        serde_json::from_value(json!({
            "id": id,
            "name": name,
            "installed": installed,
            "multiAccount": multi,
            "canLogin": can_login,
            "loginNote": if can_login { "브라우저에서 로그인해요" } else { "" },
        }))
        .unwrap()
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
        cx.simulate_click(place, Modifiers::default());
        cx.run_until_parked();
    }

    fn login_tabs(frame: &Entity<Frame>, cx: &VisualTestContext) -> usize {
        frame.read_with(cx, |f, cx| {
            let folder = f.store.read(cx).state.workspace.clone().unwrap();
            f.terminals.read(cx).tabs(&folder).len()
        })
    }

    fn setup(
        profiles: Vec<Profile>,
        cx: &mut TestAppContext,
    ) -> (Rc<FakeApi>, Rc<FakeAccountsApi>, Entity<Frame>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store_api = fake();
        *store_api.agents.borrow_mut() = vec![
            agent("claude", "Claude Code", true, true, true),
            agent("codex", "Codex", false, true, true),
            agent("dsh", "DeepSeek", true, true, false),
        ];
        *store_api.profiles.borrow_mut() = profiles;
        let fake_api = Rc::new(FakeAccountsApi::default());
        let store = open_store(&store_api, None, cx);
        let saved = Saved { tabs: BTreeMap::new(), ..Saved::default() };
        let frame = cx.new(|cx| Frame::new(store, saved, None, cx));
        let panel_api = fake_api.clone();
        let panel_frame = frame.clone();
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx.update(|window, cx| {
            shell_menu::install(&frame, cx);
            let view = cx.new(|cx| AccountsPanel::new(panel_frame, Some(panel_api), window, cx));
            window.open_dialog(cx, move |dialog, _, _| dialog.w(px(640.)).title("설정").child(view.clone()));
        });
        cx.run_until_parked();
        (store_api, fake_api, frame, cx)
    }

    #[test]
    fn status_and_delete_messages_match_react() {
        let email = AuthStatus {
            kind: "oauth".into(),
            label: Some("Max".into()),
            account: Some(AuthAccount { email: Some("a@b.com".into()), plan: None, organization: None }),
        };
        assert_eq!(account_status_text(Some(&email), false), "a@b.com · Max");
        let email_only = AuthStatus { label: None, ..email.clone() };
        assert_eq!(account_status_text(Some(&email_only), true), "a@b.com");
        let label_only = AuthStatus { account: None, ..email };
        assert_eq!(account_status_text(Some(&label_only), false), "로그인됨 · Max");
        let none = AuthStatus { kind: "none".into(), label: None, account: None };
        assert_eq!(account_status_text(Some(&none), true), "로그인 안 됨");
        assert_eq!(account_status_text(None, true), "기존 로그인 사용");
        assert_eq!(account_status_text(None, false), "로그인 상태는 이 계정으로 대화하면 표시돼요");

        assert_eq!(
            delete_confirm_message("회사", false),
            "'회사' 계정을 삭제할까요? 이 계정의 로그인 정보도 지워져요."
        );
        assert_eq!(
            delete_confirm_message("회사", true),
            "'회사' 계정을 삭제할까요? 기존 Baton의 로그인은 그대로 남아요."
        );
    }

    #[gpui::test]
    fn add_profile_reloads_and_starts_login_terminal(cx: &mut TestAppContext) {
        let (store_api, api, frame, cx) = setup(vec![], cx);
        assert!(cx.debug_bounds("acct-add-claude").is_some());
        assert!(cx.debug_bounds("acct-add-codex").is_none(), "single account agent has no add button");
        assert!(cx.debug_bounds("acct-add-dsh").is_none(), "uninstalled agent is hidden");

        click("acct-add-claude", cx);
        cx.simulate_input("회사");
        cx.run_until_parked();
        click("acct-save-claude", cx);
        assert_eq!(api.creates.borrow().len(), 1);
        assert_eq!(api.creates.borrow()[0].0.1, "회사");

        let created = Profile { id: "p1".into(), agent_id: "claude".into(), name: "회사".into(), home: None };
        store_api.profiles.borrow_mut().push(created.clone());
        api.creates.borrow()[0].1.give(Ok(created));
        cx.run_until_parked();

        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "settings closes before login");
        let store = frame.read_with(cx, |f, _| f.store.clone());
        assert_eq!(store.read_with(cx, |s, _| s.state.profiles.len()), 1);
        assert_eq!(login_tabs(&frame, cx), 1, "login terminal tab opened");
    }

    #[gpui::test]
    fn rename_and_delete_own_and_shared_accounts(cx: &mut TestAppContext) {
        let own = Profile { id: "p1".into(), agent_id: "claude".into(), name: "개인".into(), home: None };
        let shared = Profile {
            id: "p2".into(),
            agent_id: "claude".into(),
            name: "공유".into(),
            home: Some("/old/home".into()),
        };
        let (store_api, api, frame, cx) = setup(vec![own, shared], cx);

        // Rename p1.
        click("acct-rename-claude-p1", cx);
        cx.simulate_input("업무");
        cx.run_until_parked();
        click("acct-save-claude", cx);
        assert_eq!(api.renames.borrow()[0].0.0, "p1");
        assert_eq!(api.renames.borrow()[0].0.1, "업무");
        store_api.profiles.borrow_mut()[0].name = "업무".into();
        api.renames.borrow()[0].1.give(Ok(()));
        cx.run_until_parked();
        let store = frame.read_with(cx, |f, _| f.store.clone());
        assert_eq!(store.read_with(cx, |s, _| s.state.profiles[0].name.clone()), "업무");

        // Delete own account: shows own confirmation message.
        click("acct-delete-claude-p1", cx);
        assert!(cx.debug_bounds("acct-delete-own").is_some());
        // The focus starts on "취소".
        press_enter(cx);
        assert!(api.deletes.borrow().is_empty());
        click("acct-delete-claude-p1", cx);
        cx.simulate_keystrokes("tab");
        press_enter(cx);
        assert_eq!(api.deletes.borrow().len(), 1);
        assert_eq!(api.deletes.borrow()[0].0.1, "p1");
        store_api.profiles.borrow_mut().retain(|p| p.id != "p1");
        api.deletes.borrow()[0].1.give(Ok(()));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.state.profiles.len()), 1);

        // A failure is shown and the account stays.
        click("acct-delete-claude-p2", cx);
        cx.simulate_keystrokes("tab");
        press_enter(cx);
        api.deletes.borrow()[1].1.give(Err("없는 계정이에요".into()));
        cx.run_until_parked();
        assert!(cx.debug_bounds("acct-error-claude").is_some());

        // Delete shared account: shows shared confirmation message.
        click("acct-delete-claude-p2", cx);
        assert!(cx.debug_bounds("acct-delete-shared").is_some());
        cx.simulate_keystrokes("tab");
        press_enter(cx);
        assert_eq!(api.deletes.borrow().len(), 3);
        assert_eq!(api.deletes.borrow()[2].0.1, "p2");
        assert!(cx.debug_bounds("acct-error-claude").is_none());
        store_api.profiles.borrow_mut().retain(|p| p.id != "p2");
        api.deletes.borrow()[2].1.give(Ok(()));
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.state.profiles.is_empty()));
    }

    #[gpui::test]
    fn direct_login_and_a_reply_after_closing(cx: &mut TestAppContext) {
        let (store_api, api, frame, cx) = setup(vec![], cx);
        let store = frame.read_with(cx, |f, _| f.store.clone());
        store.update(cx, |s, cx| {
            s.apply(
                Action::Auth {
                    agent_id: "claude".into(),
                    profile_id: DEFAULT_PROFILE.into(),
                    status: Some(AuthStatus { kind: "none".into(), label: None, account: None }),
                },
                cx,
            );
        });
        cx.run_until_parked();

        // Start a create request, then close settings before it finishes.
        click("acct-add-claude", cx);
        cx.simulate_input("늦은");
        cx.run_until_parked();
        click("acct-save-claude", cx);
        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        let late = Profile { id: "p9".into(), agent_id: "claude".into(), name: "늦은".into(), home: None };
        store_api.profiles.borrow_mut().push(late.clone());
        api.creates.borrow()[0].1.give(Ok(late));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.state.profiles.len()), 1, "the app knows the account");
        assert_eq!(login_tabs(&frame, cx), 0, "no login once the settings are closed");

        // Reopen and click direct login.
        let panel_frame = frame.clone();
        let panel_api = api.clone();
        cx.update(|window, cx| {
            let view = cx.new(|cx| AccountsPanel::new(panel_frame, Some(panel_api), window, cx));
            window.open_dialog(cx, move |dialog, _, _| dialog.w(px(640.)).title("설정").child(view.clone()));
        });
        cx.run_until_parked();
        click("acct-login-claude-default", cx);
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(login_tabs(&frame, cx), 1);
    }
}
