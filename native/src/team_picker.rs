//! Agent mode in the message area: the switch "채팅 | 에이전트" above the box and the team button under it.

use std::rc::Rc;

use baton_model::{AgentInfo, Changes, Team};
use gpui::{prelude::*, *};
use gpui_component::{WindowExt as _, notification::Notification};
use gpui_kit_assets::IconName;

use crate::{
    composer_menu::{Item, chip, icon, popover, section},
    shell_menu::tip,
    store::{Store, StoreEvent},
    theme::{text, tokens},
};

/// Teams worth offering: the user's own first, then built-in ones with an installed member.
pub(crate) fn usable_teams<'a>(teams: &'a [Team], agents: &[AgentInfo]) -> Vec<&'a Team> {
    let has_installed_member = |t: &Team| {
        t.members
            .iter()
            .any(|m| agents.iter().any(|a| a.id == m.agent_id && a.installed))
    };
    let custom = teams.iter().filter(|t| !t.builtin);
    let builtins = teams
        .iter()
        .filter(|t| t.builtin && has_installed_member(t));
    custom.chain(builtins).collect()
}

/// "채팅 | 에이전트", in the middle above the message box. A task's conversation has none.
pub fn mode_switch(store: &Entity<Store>, key: &str, cx: &App) -> Option<Div> {
    let session = store.read(cx).state.session(key).filter(|s| s.parent.is_none())?;
    let t = tokens(cx);
    let (is_lead, busy) = (session.lead.is_some(), session.busy);
    let locked = !session.draft && (busy || !session.attached);
    let button = |id: &'static str, lead: bool, label: &'static str| {
        let on = lead == is_lead;
        let (store, key) = (store.clone(), key.to_owned());
        div()
            .id(id)
            .debug_selector(move || id.into())
            .flex()
            .items_center()
            .h_full()
            .px(px(10.))
            .rounded(px(8.))
            .aria_label(label)
            .aria_selected(on)
            .text_color(t.muted)
            .when(on, |d| d.bg(t.surface_3).text_color(t.text))
            .when(on && lead, |d| d.text_color(t.brand).font_weight(FontWeight::SEMIBOLD))
            .when(busy, |d| d.tooltip(tip("응답이 끝난 뒤 바꿀 수 있어요")))
            .child(label)
            .when(!on && locked, |d| d.opacity(0.45))
            .when(!on && !locked, |d| {
                d.tab_index(0).focus_visible(|d| d.text_color(t.text)).on_click(move |_, _, cx| {
                    store.update(cx, |store, cx| store.change_mode(Some(&key), Some(lead), None, cx));
                })
            })
    };
    let switch = div()
        .flex()
        .h(px(28.))
        .rounded(px(8.))
        .overflow_hidden()
        .bg(t.hover)
        .text_size(text(12.5))
        .child(button("mode-chat", false, "채팅"))
        .child(button("mode-agent", true, "에이전트"));
    Some(div().flex().justify_center().mb(px(6.)).child(switch))
}

fn should_redraw(key: &str, changes: &Changes) -> bool {
    changes.sessions.get(key).is_some_and(|c| c.meta)
        || changes.teams_changed
        || changes.agents_changed
        || changes.session_list_changed
}

/// The team a lead hands its work to. Can change in the middle of a turn.
pub struct TeamPicker {
    store: Entity<Store>,
    key: String,
    _store_sub: Subscription,
}

impl TeamPicker {
    pub fn new(store: Entity<Store>, key: String, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let store_sub = cx.subscribe(&store, |this, _, event, cx| {
            let StoreEvent::Changed(changes) = event;
            if should_redraw(&this.key, changes) {
                cx.notify();
            }
        });
        Self { store, key, _store_sub: store_sub }
    }

    fn import_team_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("팀 파일 선택".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(paths)) => paths.and_then(|mut list| list.drain(..).next()),
                Ok(Err(error)) => {
                    let message = format!("파일 선택 창을 열 수 없어요: {error}");
                    let _ = cx.update(|window, cx| {
                        window.push_notification(Notification::error(message), cx);
                    });
                    return;
                }
                Err(_) => return,
            };
            let Some(path) = path else { return };
            let task = this.update(cx, |this, cx| {
                this.store
                    .update(cx, |store, cx| store.import_teams(path, cx))
            });
            let Ok(task) = task else { return };
            let result = task.await;
            let _ = cx.update(|window, cx| match result {
                Ok(msg) if !msg.is_empty() => {
                    window.push_notification(Notification::success(msg), cx);
                }
                Ok(_) => {}
                Err(err) => {
                    window.push_notification(Notification::error(err), cx);
                }
            });
        })
        .detach();
    }
}

impl Render for TeamPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let Some(session) = store.state.session(&self.key) else { return Empty.into_any_element() };
        let Some(lead) = &session.lead else { return Empty.into_any_element() };
        let current = lead.team_id.clone();
        let name = store.state.teams.iter().find(|t| t.id == current).map_or("자동", |t| &t.name).to_owned();
        let enabled = session.attached && !session.archived;
        let teams: Rc<[Team]> = usable_teams(&store.state.teams, &store.state.agents).into_iter().cloned().collect();
        let trigger = chip("composer-team", enabled, cx)
            .text_color(tokens(cx).brand)
            .named("총괄이 일을 맡길 팀 (대화 중에도 바꿀 수 있어요)")
            .child(icon(IconName::Users, 15.))
            .child(name)
            .child(icon(IconName::ChevronDown, 14.));
        if !enabled {
            return trigger.into_any_element();
        }
        let this = cx.entity();
        popover("composer-team-menu", false, trigger, move |_, cx| {
            let items = teams.iter().enumerate().map(|(i, team)| {
                let members: Vec<_> = team.members.iter().map(|m| m.name.as_str()).collect();
                let selected = team.id == current;
                let (this, id) = (this.clone(), team.id.clone());
                let item = Item::new(("team", i), &team.name, selected).description(Some(members.join(", ")));
                item.build(cx, move |_, cx| {
                    if !selected {
                        let (store, key) = (this.read(cx).store.clone(), this.read(cx).key.clone());
                        store.update(cx, |store, cx| store.change_mode(Some(&key), None, Some(id.clone()), cx));
                    }
                })
            });
            let items: Vec<_> = items.collect();
            // A shortcut; the settings' 팀 tab also shows what would change and exports.
            let this = this.clone();
            let import = Item::new("team-import", "팀 파일 가져오기…", false)
                .build(cx, move |window, cx| this.update(cx, |this, cx| this.import_team_file(window, cx)));
            let import = section(items.is_empty(), "", cx).child(import);
            let teams = (!items.is_empty()).then(|| section(true, "팀", cx).children(items).into_any_element());
            teams.into_iter().chain([import.into_any_element()]).collect()
        })
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{FakeApi, fake, new_chat, open, send};
    use gpui_component::Root;
    use serde_json::json;
    // `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
    use std::prelude::v1::test;

    fn teams() -> Vec<Team> {
        let team = |id: &str, builtin: bool, agents: &[&str]| {
            let members: Vec<_> = agents.iter().map(|agent| json!({ "id": agent, "name": agent, "agentId": agent })).collect();
            let team = json!({ "id": id, "name": id, "builtin": builtin, "members": members, "maxParallel": 3, "isolation": "worktree" });
            serde_json::from_value(team).unwrap()
        };
        vec![team("auto", true, &["claude"]), team("dsh-only", true, &["dsh"]), team("mine", false, &["claude"]), team("empty", false, &[])]
    }

    #[test]
    fn usable_teams_puts_custom_first_and_filters_builtins_by_installed_agents() {
        let state = crate::shell_demo::sample();
        let teams = teams();
        let ids: Vec<_> = usable_teams(&teams, &state.agents).iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["mine", "empty", "auto"]);
    }

    #[test]
    fn redraws_only_for_what_it_shows() {
        let changed = |key: &str, meta| {
            let change = baton_model::SessionChange { meta, items: baton_model::ItemChange::One(0) };
            Changes { sessions: [(key.to_owned(), change)].into(), ..Changes::default() }
        };
        assert!(!should_redraw("a", &changed("a", false)));
        assert!(!should_redraw("a", &changed("b", true)));
        assert!(should_redraw("a", &changed("a", true)));
        assert!(should_redraw("a", &Changes { teams_changed: true, ..Changes::default() }));
        assert!(should_redraw("a", &Changes { agents_changed: true, ..Changes::default() }));
    }

    struct Host(Entity<Store>, String, Entity<TeamPicker>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let column = div().flex().flex_col().justify_end().size_full();
            column.children(mode_switch(&self.0, &self.1, cx)).child(self.2.clone())
        }
    }

    fn show(cx: &mut TestAppContext) -> (Rc<FakeApi>, Entity<Store>, String, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let api = fake();
        *api.teams.borrow_mut() = teams();
        let store = open(&api, None, cx);
        let key = new_chat(&api, &store, "1", cx);
        let (host_store, host_key) = (store.clone(), key.clone());
        let (_, cx) = cx.add_window_view(|window, cx| {
            let team = cx.new(|cx| TeamPicker::new(host_store.clone(), host_key.clone(), window, cx));
            let host = cx.new(|cx| {
                cx.observe(&host_store, |_, _, cx| cx.notify()).detach();
                Host(host_store, host_key, team)
            });
            Root::new(host, window, cx)
        });
        cx.run_until_parked();
        (api, store, key, cx)
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
        cx.simulate_click(place, Modifiers::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_switch_opens_an_unused_chat_again_as_a_lead(cx: &mut TestAppContext) {
        let (api, _, _, cx) = show(cx);
        assert!(cx.debug_bounds("composer-team").is_none());
        click("mode-chat", cx);
        assert!(!api.calls.borrow().iter().any(|call| call.starts_with("new lead")));
        click("mode-agent", cx);
        assert_eq!(api.calls.borrow().last().unwrap(), "new lead claude {} auto");
    }

    #[gpui::test]
    fn a_working_lead_keeps_its_mode_but_can_change_its_team(cx: &mut TestAppContext) {
        let (api, store, key, cx) = show(cx);
        store.update(cx, |store, _| store.state.sessions[0].lead = Some(baton_model::Lead { team_id: "auto".into() }));
        send(&store, &key, "질문", cx);
        cx.run_until_parked();
        let before = api.calls.borrow().len();
        click("mode-chat", cx);
        assert_eq!(api.calls.borrow().len(), before);
        click("composer-team", cx);
        click("team-0", cx);
        assert_eq!(api.calls.borrow().last().unwrap(), "team 1 mine");
        assert!(cx.debug_bounds("team-0").is_none());
    }
}
