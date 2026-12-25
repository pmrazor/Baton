//! The row under the message box: agent, team, mode and other options of one conversation, its model and
//! its usage. Follows `.composer-meta` of `Composer.tsx`.

use baton_model::{
    AgentInfo, AppState, Changes, ConfigOption, ConfigOptionChoice, ConfigValue, DEFAULT_PROFILE, Launch, LaunchOption,
    SelectOption, Session, SessionModes, installed_agents, profile_of,
};
use gpui::{prelude::*, *};
use gpui_kit_assets::IconName;
use serde_json::Value;

use crate::{
    composer_menu::{Card, Item, chip, icon, popover, section},
    shell_menu::Trigger,
    store::{Store, StoreEvent},
    team_picker::TeamPicker,
    theme::{text, tokens},
    usage_ring::usage_ring,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OptionGroup {
    pub group: Option<String>,
    pub name: String,
    pub options: Vec<SelectOption>,
}

fn config_value_str(value: &ConfigValue) -> String {
    match value {
        ConfigValue::Bool(b) => b.to_string(),
        ConfigValue::String(s) => s.clone(),
        ConfigValue::Other(Value::String(s)) => s.clone(),
        ConfigValue::Other(other) => other.to_string(),
    }
}

fn config_value_bool(value: &ConfigValue) -> bool {
    match value {
        ConfigValue::Bool(b) => *b,
        ConfigValue::String(s) => !s.is_empty() && s != "false",
        ConfigValue::Other(Value::Bool(b)) => *b,
        ConfigValue::Other(Value::Null) => false,
        ConfigValue::Other(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        ConfigValue::Other(Value::String(s)) => !s.is_empty() && s != "false",
        ConfigValue::Other(_) => true,
    }
}

/// Preserves named option groups and coalesces consecutive flat options (mirrors `groups` in `Composer.tsx`).
pub(crate) fn option_groups(opt: &ConfigOption) -> Vec<OptionGroup> {
    let mut out: Vec<OptionGroup> = Vec::new();
    for choice in opt.options.as_deref().unwrap_or(&[]) {
        match choice {
            ConfigOptionChoice::Group(g) => out.push(OptionGroup {
                group: Some(g.group.clone()),
                name: g.name.clone(),
                options: g.options.clone(),
            }),
            ConfigOptionChoice::Option(o) => {
                if let Some(last) = out.last_mut()
                    && last.group.is_none()
                {
                    last.options.push(o.clone());
                } else {
                    out.push(OptionGroup {
                        group: None,
                        name: String::new(),
                        options: vec![o.clone()],
                    });
                }
            }
        }
    }
    out
}

pub(crate) fn current_option_name(opt: &ConfigOption) -> String {
    let current = config_value_str(&opt.current_value);
    option_groups(opt)
        .into_iter()
        .flat_map(|g| g.options)
        .find(|o| o.value == current)
        .map_or(current, |o| o.name)
}

/// Combined label for the model and effort button, e.g. `"Opus 5.6 · High"`.
pub(crate) fn model_button_label(model: Option<&ConfigOption>, effort: Option<&ConfigOption>) -> Option<String> {
    match (model.map(current_option_name), effort.map(current_option_name)) {
        (Some(m), Some(e)) => Some(format!("{m} · {e}")),
        (Some(m), None) => Some(m),
        (None, Some(e)) => Some(e),
        (None, None) => None,
    }
}

/// An agent's options by the place they are shown in (`classify` in `Composer.tsx`).
#[derive(Default)]
struct Slots {
    mode: Option<ConfigOption>,
    model: Option<ConfigOption>,
    effort: Option<ConfigOption>,
    rest: Vec<ConfigOption>,
}

fn classify(options: &[ConfigOption]) -> Slots {
    let is = |option: &ConfigOption, category: &str| option.category.as_deref() == Some(category);
    let effort = |o: &ConfigOption| {
        let id = o.id.to_lowercase();
        is(o, "thought_level") || ["effort", "reasoning", "thought"].iter().any(|word| id.contains(word))
    };
    let mode = options.iter().position(|o| is(o, "mode") || o.id == "mode");
    let model = options.iter().position(|o| is(o, "model") || o.id == "model");
    let effort = options.iter().position(effort);
    let taken = [mode, model, effort];
    let pick = |ix: Option<usize>| ix.map(|ix| options[ix].clone());
    let rest = options.iter().enumerate().filter(|(ix, _)| !taken.contains(&Some(*ix)));
    Slots { mode: pick(mode), model: pick(model), effort: pick(effort), rest: rest.map(|(_, o)| o.clone()).collect() }
}

/// Session modes are shown only when no config option already covers mode and there are 2+ choices.
fn visible_session_modes(session: &Session) -> Option<&SessionModes> {
    if classify(&session.config_options).mode.is_some() {
        return None;
    }
    session.modes.as_ref().filter(|m| m.available_modes.len() > 1)
}

/// "Claude Code" or, for another account, "Claude Code · 회사".
pub(crate) fn account_label(state: &AppState, session: &Session) -> String {
    let agent = state.agents.iter().find(|a| a.id == session.agent_id).map_or(&session.agent_id, |a| &a.name);
    let profile = profile_of(&session.launch);
    match state.profiles.iter().find(|p| p.id == profile && profile != DEFAULT_PROFILE) {
        Some(profile) => format!("{agent} · {}", profile.name),
        None => agent.clone(),
    }
}

fn should_redraw(key: &str, changes: &Changes) -> bool {
    changes.sessions.get(key).is_some_and(|c| c.meta)
        || changes.session_list_changed
        || changes.agents_changed
        || changes.account_usage_changed
}

/// An agent, or one of its accounts, in the agent menu.
#[derive(Debug, PartialEq)]
struct Account {
    agent: String,
    profile: String,
    label: String,
    description: Option<String>,
    selected: bool,
}

/// The agent menu: one part per agent, titled when it lists several accounts.
fn agent_menu(state: &AppState, session: &Session) -> Vec<(String, Vec<Account>)> {
    let current = (session.agent_id.as_str(), profile_of(&session.launch));
    let of_agent = |agent: &AgentInfo| {
        let account = |profile: &str, label: &str, description: Option<String>| Account {
            agent: agent.id.clone(),
            profile: profile.into(),
            label: label.into(),
            description,
            selected: current == (&agent.id, profile),
        };
        let own: Vec<_> = state.profiles.iter().filter(|p| agent.multi_account && p.agent_id == agent.id).collect();
        if own.is_empty() {
            let only = Account { selected: current.0 == agent.id, ..account(DEFAULT_PROFILE, &agent.name, Some(agent.description.clone())) };
            return (String::new(), vec![only]);
        }
        let named = own.iter().map(|p| (p.id.as_str(), p.name.as_str()));
        let rows = std::iter::once((DEFAULT_PROFILE, "기본")).chain(named).map(|(id, name)| {
            let status = state.identities.get(&baton_model::account_key(&agent.id, id));
            account(id, name, status.and_then(|s| s.account.as_ref()?.email.clone()))
        });
        (agent.name.clone(), rows.collect())
    };
    installed_agents(&state.agents).into_iter().map(of_agent).collect()
}

/// Opens the unused conversation again with another agent, account or launch option.
fn reopen(store: &Entity<Store>, agent: &str, launch: &Launch, cx: &mut App) {
    store.update(cx, |store, cx| store.new_chat_with(Some(agent.to_owned()), launch.clone(), cx));
}

type Pick = std::rc::Rc<dyn Fn(Value, &mut App)>;

/// The choices of one option, under their group names.
fn option_sections(opt: &ConfigOption, first: bool, stay: bool, pick: &Pick, cx: &mut Card) -> Vec<AnyElement> {
    let current = config_value_str(&opt.current_value);
    let groups = option_groups(opt).into_iter().enumerate().map(|(g, group)| {
        let title = if group.name.is_empty() && g == 0 { &opt.name } else { &group.name };
        let items = group.options.iter().enumerate().map(|(i, choice)| {
            let id = SharedString::from(format!("{}-{g}-{i}", opt.id));
            let item = Item::new(id, &choice.name, choice.value == current).description(choice.description.clone());
            let (pick, value) = (pick.clone(), Value::String(choice.value.clone()));
            let item = if stay { item.stay() } else { item };
            item.build(cx, move |_, cx| pick(value.clone(), cx))
        });
        let items: Vec<_> = items.collect();
        section(first && g == 0, title, cx).children(items).into_any_element()
    });
    groups.collect()
}

/// A row of short choices next to each other (`.segmented`).
fn segmented(opt: &ConfigOption, pick: &Pick, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let current = config_value_str(&opt.current_value);
    let choices = option_groups(opt).into_iter().flat_map(|group| group.options).enumerate();
    let choices = choices.map(|(i, choice)| {
        let active = choice.value == current;
        let (pick, value) = (pick.clone(), Value::String(choice.value.clone()));
        let shadow = BoxShadow {
            color: black().opacity(0.15),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
            inset: false,
        };
        div()
            .id(("segment", i))
            .debug_selector(move || format!("segment-{i}"))
            .tab_index(0)
            .aria_label(choice.name.clone())
            .aria_selected(active)
            .flex_1()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(7.))
            .text_center()
            .whitespace_nowrap()
            .text_size(text(12.5))
            .text_color(if active { t.text } else { t.muted })
            .when(active, |d| d.bg(t.surface).shadow(vec![shadow]))
            .focus_visible(|d| d.text_color(t.text))
            .child(choice.name)
            .on_click(move |_, _, cx| pick(value.clone(), cx))
    });
    let row = div().flex().gap(px(2.)).mx(px(6.)).mt(px(2.)).mb(px(6.)).p(px(2.)).rounded(px(9.)).bg(t.surface_2);
    section(true, &opt.name, cx).child(row.children(choices)).into_any_element()
}

pub struct ComposerPickers {
    store: Entity<Store>,
    key: String,
    team: Entity<TeamPicker>,
    _store_sub: Subscription,
}

impl ComposerPickers {
    pub fn new(store: Entity<Store>, key: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store_sub = cx.subscribe(&store, |this, _, event, cx| {
            let StoreEvent::Changed(changes) = event;
            if should_redraw(&this.key, changes) {
                cx.notify();
            }
        });
        let team = cx.new(|cx| TeamPicker::new(store.clone(), key.clone(), window, cx));
        Self { store, key, team, _store_sub: store_sub }
    }

    /// What picking a value of `config_id` does.
    fn pick(&self, config_id: &str) -> Pick {
        let (store, key, id) = (self.store.clone(), self.key.clone(), config_id.to_owned());
        std::rc::Rc::new(move |value, cx| store.update(cx, |store, cx| store.set_config(&key, id.clone(), value, cx)))
    }

    fn agent_chip(&self, session: &Session, cx: &App) -> AnyElement {
        let state = &self.store.read(cx).state;
        let name = account_label(state, session);
        let name = if session.lead.is_some() && session.parent.is_none() { format!("총괄 · {name}") } else { name };
        let tip = if session.draft { "에이전트 선택" } else { "대화 중에는 에이전트를 바꿀 수 없어요" };
        let trigger = chip("composer-agent", session.draft, cx).named(tip).child(icon(IconName::Bot, 15.)).child(name);
        if !session.draft {
            return trigger.into_any_element();
        }
        let (store, launch) = (self.store.clone(), session.launch.clone());
        let (parts, current) = (std::rc::Rc::new(agent_menu(state, session)), session.agent_id.clone());
        popover("composer-agent-menu", false, trigger.child(icon(IconName::ChevronDown, 14.)), move |_, cx| {
            let parts = parts.iter().enumerate().map(|(p, (title, accounts))| {
                let items: Vec<_> = accounts
                    .iter()
                    .enumerate()
                    .map(|(i, account)| {
                        let id = SharedString::from(format!("agent-{p}-{i}"));
                        let item = Item::new(id, &account.label, account.selected).description(account.description.clone());
                        // The other options of an agent stay when only its account changes.
                        let mut launch = if account.agent == current { launch.clone() } else { Launch::new() };
                        launch.insert("profile".into(), account.profile.clone());
                        let (store, agent, selected) = (store.clone(), account.agent.clone(), account.selected);
                        item.build(cx, move |_, cx| {
                            if !selected {
                                reopen(&store, &agent, &launch, cx);
                            }
                        })
                    })
                    .collect();
                section(p == 0, title, cx).children(items).into_any_element()
            });
            parts.collect()
        })
        .into_any_element()
    }

    /// An option the agent's process is started with: it can only change while the conversation is unused.
    fn launch_chip(&self, opt: &LaunchOption, agent: &AgentInfo, session: &Session, cx: &App) -> AnyElement {
        let value = session.launch.get(&opt.id).unwrap_or(&opt.default).clone();
        let name = opt.choices.iter().find(|c| c.value == value).map_or(&value, |c| &c.name).clone();
        let tip = if session.draft {
            opt.name.clone()
        } else {
            format!("{}는 대화를 시작한 뒤에는 {}을 바꿀 수 없어요. 새 대화에서 골라 주세요.", agent.name, opt.name)
        };
        let image = if opt.category.as_deref() == Some("mode") { IconName::ShieldCheck } else { IconName::SlidersHorizontal };
        let trigger_id = SharedString::from(format!("composer-launch-{}", opt.id));
        let trigger = chip(trigger_id, session.draft, cx).named(tip).child(icon(image, 15.)).child(name);
        if !session.draft {
            return div().id(SharedString::from(format!("launch-{}", opt.id))).child(trigger).into_any_element();
        }
        let (store, opt, agent, launch) = (self.store.clone(), opt.clone(), agent.id.clone(), session.launch.clone());
        let id = SharedString::from(format!("launch-{}", opt.id));
        popover(id, false, trigger.child(icon(IconName::ChevronDown, 14.)), move |_, cx| {
            let items: Vec<_> = opt
                .choices
                .iter()
                .enumerate()
                .map(|(i, choice)| {
                    let selected = choice.value == value;
                    let mut launch = launch.clone();
                    launch.insert(opt.id.clone(), choice.value.clone());
                    let (store, agent) = (store.clone(), agent.clone());
                    let item = Item::new(("launch", i), &choice.name, selected).description(choice.description.clone());
                    item.build(cx, move |_, cx| {
                        if !selected {
                            reopen(&store, &agent, &launch, cx);
                        }
                    })
                })
                .collect();
            vec![section(true, &opt.name, cx).children(items).into_any_element()]
        })
        .into_any_element()
    }

    fn mode_chip(&self, name: String, tip: String, enabled: bool, cx: &App) -> Trigger {
        let chip = chip("composer-mode", enabled, cx).named(tip).child(icon(IconName::ShieldCheck, 15.));
        chip.child(name).child(icon(IconName::ChevronDown, 14.))
    }

    fn option_chip(&self, opt: ConfigOption, enabled: bool, cx: &App) -> AnyElement {
        let tip = opt.description.clone().unwrap_or_else(|| opt.name.clone());
        let trigger = self.mode_chip(current_option_name(&opt), tip, enabled, cx);
        if !enabled {
            return trigger.into_any_element();
        }
        let pick = self.pick(&opt.id);
        let content = move |_: &mut Window, cx: &mut Card| option_sections(&opt, true, false, &pick, cx);
        popover("composer-mode-menu", false, trigger, content).into_any_element()
    }

    fn session_modes(&self, modes: SessionModes, enabled: bool, cx: &App) -> AnyElement {
        let current = modes.available_modes.iter().find(|m| m.id == modes.current_mode_id);
        let name = current.map_or(&modes.current_mode_id, |m| &m.name).clone();
        let trigger = self.mode_chip(name, "모드".into(), enabled, cx);
        if !enabled {
            return trigger.into_any_element();
        }
        let (store, key) = (self.store.clone(), self.key.clone());
        popover("composer-mode-menu", false, trigger, move |_, cx| {
            let modes = modes.available_modes.iter().enumerate().map(|(i, mode)| {
                let selected = mode.id == modes.current_mode_id;
                let (store, key, id) = (store.clone(), key.clone(), mode.id.clone());
                let item = Item::new(("mode", i), &mode.name, selected).description(mode.description.clone());
                item.build(cx, move |_, cx| store.update(cx, |store, cx| store.set_mode(&key, id.clone(), cx)))
            });
            let modes: Vec<_> = modes.collect();
            vec![section(true, "모드", cx).children(modes).into_any_element()]
        })
        .into_any_element()
    }

    /// The options without a place of their own.
    fn rest_chip(&self, options: Vec<ConfigOption>, enabled: bool, cx: &App) -> AnyElement {
        let trigger = chip("composer-options", enabled, cx).w(px(28.)).px(px(0.)).justify_center().named("세부 설정");
        let trigger = trigger.child(icon(IconName::SlidersHorizontal, 15.));
        if !enabled {
            return trigger.into_any_element();
        }
        let options: Vec<_> = options.into_iter().map(|opt| (self.pick(&opt.id), opt)).collect();
        popover("composer-options-menu", false, trigger, move |_, cx| {
            let parts = options.iter().enumerate().flat_map(|(n, (pick, opt))| {
                if opt.option_type != "boolean" {
                    return option_sections(opt, n == 0, true, pick, cx);
                }
                let on = config_value_bool(&opt.current_value);
                let id = SharedString::from(format!("{}-switch", opt.id));
                let item = Item::new(id, &opt.name, on).description(opt.description.clone()).stay();
                let pick = pick.clone();
                let item = item.build(cx, move |_, cx| pick(Value::Bool(!on), cx));
                vec![section(n == 0, "", cx).child(item).into_any_element()]
            });
            parts.collect()
        })
        .into_any_element()
    }

    /// One button for model and effort: "Opus 5.6 · High".
    fn model_chip(&self, model: Option<ConfigOption>, effort: Option<ConfigOption>, enabled: bool, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let quiet = |text: String| div().text_color(t.muted).child(text);
        let label = model_button_label(model.as_ref(), effort.as_ref());
        let trigger = chip("composer-model", enabled, cx)
            .gap(px(5.))
            .text_color(t.text_2)
            .when_some(label, |d, label| d.aria_label(label))
            .children(model.as_ref().map(current_option_name))
            .when(model.is_some() && effort.is_some(), |d| d.child(quiet("·".into())))
            .children(effort.as_ref().map(|effort| quiet(current_option_name(effort))))
            .child(icon(IconName::ChevronDown, 14.));
        if !enabled {
            return trigger.into_any_element();
        }
        let with_pick = |opt: Option<ConfigOption>| opt.map(|opt| (self.pick(&opt.id), opt));
        let (model, effort) = (with_pick(model), with_pick(effort));
        popover("composer-model-menu", true, trigger, move |_, cx| {
            let mut parts: Vec<_> = effort.iter().map(|(pick, opt)| segmented(opt, pick, cx)).collect();
            if let Some((pick, opt)) = &model {
                parts.extend(option_sections(opt, effort.is_none(), false, pick, cx));
            }
            parts
        })
        .into_any_element()
    }
}

impl Render for ComposerPickers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let Some(session) = store.state.session(&self.key) else { return Empty.into_any_element() };
        let enabled = session.attached && !session.archived;
        let Slots { mode, model, effort, rest } = classify(&session.config_options);
        let agent = store.state.agents.iter().find(|a| a.id == session.agent_id);
        let launch = agent.into_iter().flat_map(|agent| agent.launch_options.iter().map(move |opt| (opt, agent)));
        let left = div()
            .flex()
            .flex_1()
            .flex_wrap()
            .min_w_0()
            .items_center()
            .gap(px(2.))
            .child(self.agent_chip(session, cx))
            .when(session.lead.is_some() && session.parent.is_none(), |d| d.child(self.team.clone()))
            .children(launch.map(|(opt, agent)| self.launch_chip(opt, agent, session, cx)))
            .children(mode.map(|mode| self.option_chip(mode, enabled, cx)))
            .children(visible_session_modes(session).map(|modes| self.session_modes(modes.clone(), enabled, cx)))
            .when(!rest.is_empty(), |d| d.child(self.rest_chip(rest, enabled, cx)));
        let right = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .when(model.is_some() || effort.is_some(), |d| d.child(self.model_chip(model, effort, enabled, cx)))
            .child(usage_ring(store, session, cx));
        div().flex().gap(px(2.)).min_h(px(34.)).pt(px(4.)).px(px(2.)).child(left).child(right).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{FakeApi, fake, new_chat, open, send};
    use gpui_component::Root;
    use serde_json::json;
    use std::rc::Rc;
    // `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
    use std::prelude::v1::test;

    fn option(value: Value) -> ConfigOption {
        serde_json::from_value(value).unwrap()
    }

    fn model() -> ConfigOption {
        option(json!({
            "id": "model", "name": "모델", "type": "select", "currentValue": "opus",
            "options": [
                { "value": "auto", "name": "자동" },
                { "group": "anthropic", "name": "Anthropic", "options": [
                    { "value": "sonnet", "name": "Sonnet 5.6" }, { "value": "opus", "name": "Opus 5.6", "description": "가장 뛰어난 모델" },
                ] },
                { "value": "local-1", "name": "로컬 A" }, { "value": "local-2", "name": "로컬 B" },
            ],
        }))
    }

    fn options() -> Vec<ConfigOption> {
        let choices = |names: [&str; 2]| names.map(|name| json!({ "value": name.to_lowercase(), "name": name }));
        vec![
            option(json!({ "id": "thinking", "name": "깊게", "type": "boolean", "currentValue": true })),
            option(json!({ "id": "reasoning_effort", "name": "Effort", "type": "select", "currentValue": "high", "options": choices(["Low", "High"]) })),
            model(),
            option(json!({ "id": "m", "category": "mode", "name": "Mode", "type": "select", "currentValue": "plan", "options": choices(["Default", "Plan"]) })),
        ]
    }

    #[test]
    fn options_are_grouped_and_sorted_into_their_places() {
        let groups = option_groups(&model());
        let shape: Vec<_> = groups.iter().map(|g| (g.group.as_deref(), g.options.len())).collect();
        assert_eq!(shape, [(None, 1), (Some("anthropic"), 2), (None, 2)]);

        let slots = classify(&options());
        let name = |option: Option<ConfigOption>| current_option_name(&option.unwrap());
        // The button shows "Opus 5.6 · High".
        assert_eq!(model_button_label(slots.model.as_ref(), slots.effort.as_ref()).as_deref(), Some("Opus 5.6 · High"));
        assert_eq!(model_button_label(slots.model.as_ref(), None).as_deref(), Some("Opus 5.6"));
        assert_eq!(model_button_label(None, slots.effort.as_ref()).as_deref(), Some("High"));
        assert_eq!(model_button_label(None, None), None);
        assert_eq!([name(slots.model), name(slots.effort), name(slots.mode)], ["Opus 5.6", "High", "Plan"]);
        assert_eq!(slots.rest.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), ["thinking"]);
    }

    #[test]
    fn session_modes_give_way_to_a_mode_option() {
        let modes = |n: usize| {
            let all: Vec<_> = ["a", "b"][..n].iter().map(|id| json!({ "id": id, "name": id })).collect();
            serde_json::from_value(json!({ "currentModeId": "a", "availableModes": all })).ok()
        };
        let mut session = Session { modes: modes(2), config_options: vec![model()], ..Session::default() };
        assert!(visible_session_modes(&session).is_some());
        session.config_options = options();
        assert!(visible_session_modes(&session).is_none());
        session = Session { modes: modes(1), ..Session::default() };
        assert!(visible_session_modes(&session).is_none());
    }

    #[test]
    fn the_agent_menu_lists_installed_agents_and_their_accounts() {
        let mut state = crate::shell_demo::sample();
        let mut session = crate::shell_demo::session("claude:9", "/x", 0);
        let menu = agent_menu(&state, &session);
        let names: Vec<_> = menu.iter().map(|(title, rows)| (title.as_str(), rows[0].label.as_str(), rows[0].selected)).collect();
        assert_eq!(names, [("", "Claude Code", true), ("", "Codex", false), ("", "Antigravity", false)]);

        state.agents[0].multi_account = true;
        state.profiles = serde_json::from_value(json!([{ "id": "work", "agentId": "claude", "name": "회사" }])).unwrap();
        session.launch.insert("profile".into(), "work".into());
        let (title, rows) = &agent_menu(&state, &session)[0];
        let rows: Vec<_> = rows.iter().map(|row| (row.label.as_str(), row.selected)).collect();
        assert_eq!((title.as_str(), rows), ("Claude Code", vec![("기본", false), ("회사", true)]));
        assert_eq!(account_label(&state, &session), "Claude Code · 회사");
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
        assert!(should_redraw("a", &Changes { account_usage_changed: true, ..Changes::default() }));
    }

    struct Host(Entity<ComposerPickers>, Pixels);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().flex().flex_col().justify_end().h(px(600.)).w(self.1).child(self.0.clone())
        }
    }

    /// The row of a new conversation with all kinds of options.
    fn row(width: f32, cx: &mut TestAppContext) -> (Rc<FakeApi>, Entity<Store>, String, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let api = fake();
        let store = open(&api, None, cx);
        let key = new_chat(&api, &store, "1", cx);
        store.update(cx, |store, cx| {
            store.state.sessions[0].config_options = options();
            cx.notify();
        });
        let (view_store, view_key) = (store.clone(), key.clone());
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| ComposerPickers::new(view_store, view_key, window, cx));
            let host = cx.new(|_| Host(view, px(width)));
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
    fn one_card_sets_model_and_effort(cx: &mut TestAppContext) {
        let (api, store, key, cx) = row(700., cx);
        click("composer-model", cx);
        click("segment-0", cx);
        assert_eq!(api.calls.borrow().last().unwrap(), "config reasoning_effort=\"low\"");
        // FakeApi replies with only the changed option; put the full list back as a real agent does.
        store.update(cx, |store, cx| {
            let mut opts = options();
            opts[1].current_value = ConfigValue::String("low".into());
            store.apply(baton_model::Action::ConfigOptions { key: key.clone(), config_options: opts }, cx);
        });
        cx.run_until_parked();
        // It stays open for the model.
        click("model-1-0", cx);
        assert_eq!(api.calls.borrow().last().unwrap(), "config model=\"sonnet\"");
        assert!(cx.debug_bounds("model-1-0").is_none());
    }

    #[gpui::test]
    fn the_agent_can_change_until_the_first_message(cx: &mut TestAppContext) {
        let (api, _, _, cx) = row(700., cx);
        click("composer-agent", cx);
        click("agent-1-0", cx);
        assert_eq!(api.calls.borrow().last().unwrap(), "new codex {\"profile\": \"default\"}");
    }

    #[gpui::test]
    fn a_running_conversation_only_names_its_agent(cx: &mut TestAppContext) {
        let (_, store, key, cx) = row(700., cx);
        send(&store, &key, "질문", cx);
        cx.run_until_parked();
        click("composer-agent", cx);
        assert!(cx.debug_bounds("agent-1-0").is_none());
    }

    #[gpui::test]
    fn a_narrow_row_keeps_everything_inside(cx: &mut TestAppContext) {
        let (.., cx) = row(300., cx);
        for selector in ["composer-agent", "composer-mode", "composer-options", "composer-model", "composer-usage"] {
            let place = cx.debug_bounds(selector).unwrap();
            assert!(place.left() >= px(0.) && place.right() <= px(300.), "{selector}: {place:?}");
        }
    }
}
