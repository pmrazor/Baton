//! Mode ("채팅" / "에이전트") and team pickers drawn left of `ComposerPickers`.

use baton_model::{AgentInfo, Changes, Session, Team};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, IconName, Side, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    notification::Notification,
};

use crate::{
    pickers::make_choice_item,
    store::{Store, StoreEvent},
};

const MAX_BUTTON_WIDTH: Pixels = px(160.);

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TeamPickerEvent {
    ChangeMode {
        key: String,
        lead: Option<bool>,
        team: Option<String>,
    },
    ImportTeams(std::path::PathBuf),
}

#[cfg(test)]
impl EventEmitter<TeamPickerEvent> for TeamPicker {}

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

pub(crate) fn should_redraw(key: &str, changes: &Changes) -> bool {
    changes.sessions.get(key).is_some_and(|c| c.meta)
        || changes.teams_changed
        || changes.agents_changed
        || changes.session_list_changed
}

fn current_team_id<'a>(store: &'a Store, session: &'a Session) -> &'a str {
    session
        .lead
        .as_ref()
        .map_or_else(|| store.team_id(), |l| l.team_id.as_str())
}

fn team_label(teams: &[Team], team_id: &str) -> String {
    teams
        .iter()
        .find(|t| t.id == team_id)
        .map_or_else(|| "자동".to_owned(), |t| t.name.clone())
}

fn build_mode_menu(
    menu: PopupMenu,
    is_lead: bool,
    view: WeakEntity<TeamPicker>,
) -> PopupMenu {
    let chat_view = view.clone();
    let agent_view = view;
    menu.check_side(Side::Right)
        .scrollable(true)
        .min_w(px(200.))
        .max_w(px(320.))
        .max_h(px(320.))
        .label("모드")
        .item(make_choice_item(
            "채팅".to_owned(),
            Some("에이전트 한 명과 직접 대화해요".to_owned()),
            !is_lead,
            move |_, cx| {
                if is_lead {
                    let _ = chat_view.update(cx, |this, cx| this.select_mode(false, cx));
                }
            },
        ))
        .item(make_choice_item(
            "에이전트".to_owned(),
            Some("총괄이 팀원에게 작업을 나눠 맡겨요".to_owned()),
            is_lead,
            move |_, cx| {
                if !is_lead {
                    let _ = agent_view.update(cx, |this, cx| this.select_mode(true, cx));
                }
            },
        ))
}

fn build_team_menu(
    mut menu: PopupMenu,
    teams: &[Team],
    current_id: &str,
    view: WeakEntity<TeamPicker>,
) -> PopupMenu {
    menu = menu
        .check_side(Side::Right)
        .scrollable(true)
        .min_w(px(200.))
        .max_w(px(320.))
        .max_h(px(320.))
        .label("팀");

    for team in teams {
        let selected = team.id == current_id;
        let team_id = team.id.clone();
        let members = team
            .members
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let desc = (!members.is_empty()).then_some(members);
        let view = view.clone();
        menu = menu.item(make_choice_item(
            team.name.clone(),
            desc,
            selected,
            move |_, cx| {
                if !selected {
                    let _ = view.update(cx, |this, cx| this.select_team(team_id.clone(), cx));
                }
            },
        ));
    }

    if !teams.is_empty() {
        menu = menu.separator();
    }

    menu.item(
        PopupMenuItem::new("팀 파일 가져오기…")
            .icon(IconName::FolderOpen)
            .on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| this.import_team_file(window, cx));
            }),
    )
}

pub struct TeamPicker {
    store: Entity<Store>,
    key: String,
    _store_sub: Subscription,
}

impl TeamPicker {
    pub fn new(
        store: Entity<Store>,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, _, cx| {
            let StoreEvent::Changed(changes) = event;
            if should_redraw(&this.key, changes) {
                cx.notify();
            }
        });
        Self {
            store,
            key,
            _store_sub: store_sub,
        }
    }

    fn select_mode(&mut self, lead: bool, cx: &mut Context<Self>) {
        #[cfg(test)]
        cx.emit(TeamPickerEvent::ChangeMode {
            key: self.key.clone(),
            lead: Some(lead),
            team: None,
        });
        self.store
            .update(cx, |store, cx| store.change_mode(Some(&self.key), Some(lead), None, cx));
    }

    fn select_team(&mut self, team_id: String, cx: &mut Context<Self>) {
        #[cfg(test)]
        cx.emit(TeamPickerEvent::ChangeMode {
            key: self.key.clone(),
            lead: None,
            team: Some(team_id.clone()),
        });
        self.store
            .update(cx, |store, cx| store.change_mode(Some(&self.key), None, Some(team_id), cx));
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
                #[cfg(test)]
                cx.emit(TeamPickerEvent::ImportTeams(path.clone()));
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

    fn render_mode_button(
        &self,
        is_lead: bool,
        busy: bool,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icon = if is_lead {
            gpui_kit_assets::IconName::Workflow
        } else {
            gpui_kit_assets::IconName::MessageSquare
        };
        let label = if is_lead { "에이전트" } else { "채팅" };
        let tooltip = if busy {
            "응답이 끝난 뒤 바꿀 수 있어요"
        } else {
            "모드"
        };
        let btn = Button::new("picker-agent-mode")
            .ghost()
            .small()
            .disabled(disabled)
            .max_w(MAX_BUTTON_WIDTH)
            .icon(Icon::new(icon))
            .label(label)
            .dropdown_caret(!disabled)
            .tooltip(tooltip);

        if disabled {
            // Skip `dropdown_menu_with_anchor` while disabled: `gpui_base::Popover` attaches
            // mouse-down handling to the wrapper even when its inner button is disabled.
            btn.into_any_element()
        } else {
            let view = cx.entity().downgrade();
            btn.dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                build_mode_menu(menu, is_lead, view.clone())
            })
            .into_any_element()
        }
    }

    fn render_team_button(
        &self,
        teams: Vec<Team>,
        current_id: String,
        current_name: String,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let btn = Button::new("picker-team")
            .ghost()
            .small()
            .disabled(disabled)
            .max_w(MAX_BUTTON_WIDTH)
            .icon(Icon::new(IconName::User))
            .label(current_name)
            .dropdown_caret(!disabled)
            .tooltip("총괄이 일을 맡길 팀 (대화 중에도 바꿀 수 있어요)");

        if disabled {
            btn.into_any_element()
        } else {
            let view = cx.entity().downgrade();
            btn.dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                build_team_menu(menu, &teams, &current_id, view.clone())
            })
            .into_any_element()
        }
    }
}

impl Render for TeamPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (is_lead, mode_disabled, team_disabled, busy, team_info) = {
            let store = self.store.read(cx);
            let Some(session) = store.state.session(&self.key) else {
                return Empty.into_any_element();
            };
            if session.parent.is_some() {
                return Empty.into_any_element();
            }
            let is_lead = session.lead.is_some();
            let mode_disabled =
                session.archived || session.busy || (!session.draft && !session.attached);
            let team_disabled = session.archived;
            let busy = session.busy;
            let team_info = is_lead.then(|| {
                let team_id = current_team_id(store, session).to_owned();
                let team_name = team_label(&store.state.teams, &team_id);
                let teams: Vec<Team> = usable_teams(&store.state.teams, &store.state.agents)
                    .into_iter()
                    .cloned()
                    .collect();
                (teams, team_id, team_name)
            });
            (is_lead, mode_disabled, team_disabled, busy, team_info)
        };

        let mut row = h_flex().flex_none().items_center().gap_1();
        row = row.child(self.render_mode_button(is_lead, busy, mode_disabled, cx));

        if let Some((teams, team_id, team_name)) = team_info {
            row = row.child(self.render_team_button(teams, team_id, team_name, team_disabled, cx));
        }

        row.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baton_model::{
        Action, AppState, ItemChange, Launch, Lead, SessionChange, TaskParent, TeamMember,
    };
    use gpui_component::Root;
    use std::cell::RefCell;
    use std::rc::Rc;
    // `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
    use std::prelude::v1::test;

    fn agent(id: &str, name: &str, installed: bool) -> AgentInfo {
        AgentInfo {
            id: id.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            login_hint: String::new(),
            running: false,
            launch_options: Vec::new(),
            multi_account: false,
            login_note: String::new(),
            can_login: false,
            installed,
            install: None,
        }
    }

    fn member(id: &str, name: &str, agent_id: &str) -> TeamMember {
        TeamMember {
            id: id.to_owned(),
            name: name.to_owned(),
            agent_id: agent_id.to_owned(),
            ..Default::default()
        }
    }

    fn team(id: &str, name: &str, builtin: bool, members: Vec<TeamMember>) -> Team {
        Team {
            id: id.to_owned(),
            name: name.to_owned(),
            members,
            max_parallel: 3,
            isolation: "worktree".to_owned(),
            builtin,
        }
    }

    fn make_state(lead: Option<Lead>) -> AppState {
        let mut state = AppState::new();
        state.agents = vec![
            agent("claude", "Claude Code", true),
            agent("codex", "Codex", false),
        ];
        state.teams = vec![
            team("auto", "자동", true, vec![member("m1", "Claude", "claude")]),
            team("codex-only", "Codex 전용", true, vec![member("m2", "Codex", "codex")]),
            team("custom-1", "내 팀", false, vec![member("m3", "리뷰어", "claude")]),
            team("custom-empty", "빈 내 팀", false, vec![]),
        ];
        state.apply(Action::SessionCreated {
            lead,
            agent_id: "claude".to_owned(),
            session_id: "s1".to_owned(),
            cwd: "/work".to_owned(),
            title: "테스트".to_owned(),
            launch: Launch::new(),
            config_options: Vec::new(),
            modes: None,
        });
        state
    }

    struct SizedHost {
        size: Size<Pixels>,
        child: Entity<TeamPicker>,
    }

    impl Render for SizedHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(self.size.width)
                .h(self.size.height)
                .child(self.child.clone())
        }
    }

    type Events = Rc<RefCell<Vec<TeamPickerEvent>>>;

    fn open<'a>(
        state: AppState,
        key: &str,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Store>, Entity<TeamPicker>, Events, &'a mut VisualTestContext) {
        cx.update(gpui_component::init);
        let events = Rc::new(RefCell::new(Vec::new()));
        let events_sub = events.clone();
        let mut store_out = None;
        let mut view_out = None;
        let key_owned = key.to_owned();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let store = cx.new(|_| Store::offline(state));
            let view = cx.new(|cx| TeamPicker::new(store.clone(), key_owned, window, cx));
            cx.subscribe(&view, move |_, _, ev: &TeamPickerEvent, _| {
                events_sub.borrow_mut().push(ev.clone());
            })
            .detach();
            store_out = Some(store);
            view_out = Some(view.clone());
            let host = cx.new(|_| SizedHost {
                size: size(px(480.), px(200.)),
                child: view,
            });
            Root::new(host, window, cx)
        });
        (store_out.unwrap(), view_out.unwrap(), events, cx)
    }

    #[test]
    fn usable_teams_puts_custom_first_and_filters_builtins_by_installed_agents() {
        let state = make_state(None);
        let ids: Vec<&str> = usable_teams(&state.teams, &state.agents)
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(ids, vec!["custom-1", "custom-empty", "auto"]);
    }

    #[test]
    fn redraws_only_for_meta_team_agent_or_list_changes() {
        let mut chunk = Changes::default();
        chunk.sessions.insert(
            "claude:s1".to_owned(),
            SessionChange {
                meta: false,
                items: ItemChange::One(0),
            },
        );
        assert!(!should_redraw("claude:s1", &chunk));

        let mut other_meta = Changes::default();
        other_meta.sessions.insert(
            "claude:s2".to_owned(),
            SessionChange {
                meta: true,
                items: ItemChange::None,
            },
        );
        assert!(!should_redraw("claude:s1", &other_meta));

        let mut own_meta = Changes::default();
        own_meta.sessions.insert(
            "claude:s1".to_owned(),
            SessionChange {
                meta: true,
                items: ItemChange::None,
            },
        );
        assert!(should_redraw("claude:s1", &own_meta));
        assert!(should_redraw(
            "claude:s1",
            &Changes {
                teams_changed: true,
                ..Default::default()
            }
        ));
        assert!(should_redraw(
            "claude:s1",
            &Changes {
                agents_changed: true,
                ..Default::default()
            }
        ));
        assert!(should_redraw(
            "claude:s1",
            &Changes {
                session_list_changed: true,
                ..Default::default()
            }
        ));
    }

    #[gpui::test]
    fn mode_and_team_menus_render_and_allow_team_switch_while_busy(cx: &mut TestAppContext) {
        let state = make_state(Some(Lead {
            team_id: "auto".to_owned(),
        }));
        let teams: Vec<Team> = usable_teams(&state.teams, &state.agents)
            .into_iter()
            .cloned()
            .collect();
        let (store, view, events, cx) = open(state, "claude:s1", cx);

        let weak = view.downgrade();
        let mode_menu = cx.update(|window, cx| {
            PopupMenu::build(window, cx, move |menu, _, _| {
                build_mode_menu(menu, true, weak.clone())
            })
        });
        assert!(!mode_menu.read_with(cx, |m, _| m.is_empty()));

        let weak = view.downgrade();
        let team_menu = cx.update(|window, cx| {
            PopupMenu::build(window, cx, move |menu, _, _| {
                build_team_menu(menu, &teams, "auto", weak.clone())
            })
        });
        assert!(!team_menu.read_with(cx, |m, _| m.is_empty()));

        view.update(cx, |v, cx| {
            v.select_mode(false, cx);
            v.select_team("custom-1".to_owned(), cx);
        });
        assert_eq!(
            *events.borrow(),
            vec![
                TeamPickerEvent::ChangeMode {
                    key: "claude:s1".to_owned(),
                    lead: Some(false),
                    team: None,
                },
                TeamPickerEvent::ChangeMode {
                    key: "claude:s1".to_owned(),
                    lead: None,
                    team: Some("custom-1".to_owned()),
                },
            ]
        );

        // Busy lead keeps rendering cleanly (mode disabled, team switch still active).
        store.update(cx, |store, cx| {
            store.state.sessions[0].busy = true;
            store.state.sessions[0].draft = false;
            let mut changes = Changes::default();
            changes.sessions.insert(
                "claude:s1".to_owned(),
                SessionChange {
                    meta: true,
                    items: ItemChange::None,
                },
            );
            cx.emit(StoreEvent::Changed(changes));
        });
        cx.run_until_parked();

        // Task chats hide the picker without panicking.
        store.update(cx, |store, cx| {
            store.state.sessions[0].parent = Some(TaskParent {
                key: "claude:lead".to_owned(),
                task_id: "t1".to_owned(),
            });
            cx.emit(StoreEvent::Changed(Changes {
                session_list_changed: true,
                ..Default::default()
            }));
        });
        cx.run_until_parked();
    }
}
