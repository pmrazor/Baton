//! The row under the composer text: mode, model and other options of one conversation.

use baton_model::{
    Changes, ConfigOption, ConfigOptionChoice, ConfigValue, SelectOption, Session, SessionModes,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Side, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use serde_json::Value;

use crate::store::{Store, StoreEvent};

const MAX_BUTTON_WIDTH: Pixels = px(180.);
const CONTEXT_WARN: f64 = 0.8;

#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PickerEvent {
    SetConfig {
        key: String,
        config_id: String,
        value: Value,
    },
    SetMode {
        key: String,
        mode_id: String,
    },
}

#[cfg(test)]
impl EventEmitter<PickerEvent> for ComposerPickers {}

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

fn is_mode_config(opt: &ConfigOption) -> bool {
    opt.category.as_deref() == Some("mode") || opt.id == "mode"
}

/// Session modes are shown only when no config option already covers mode and there are 2+ choices.
pub(crate) fn visible_session_modes(session: &Session) -> Option<&SessionModes> {
    if session.config_options.iter().any(is_mode_config) {
        return None;
    }
    session
        .modes
        .as_ref()
        .filter(|m| m.available_modes.len() > 1)
}

/// Mirrors `fmtTokens` in `src/components/UsagePanel.tsx`.
pub(crate) fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        if n.is_multiple_of(1_000_000) {
            format!("{}M", n / 1_000_000)
        } else {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        }
    } else if n >= 1000 {
        format!("{:.1}K", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

pub(crate) fn should_redraw(key: &str, changes: &Changes) -> bool {
    changes.sessions.get(key).is_some_and(|c| c.meta)
        || changes.session_list_changed
        || changes.permissions_changed
        || changes.elicitations_changed
}

fn option_tooltip(opt: &ConfigOption, current_name: &str) -> String {
    let label = opt.description.as_deref().unwrap_or(&opt.name);
    if label.is_empty() {
        current_name.to_owned()
    } else if current_name.is_empty() {
        label.to_owned()
    } else {
        format!("{label}: {current_name}")
    }
}

fn bool_tooltip(opt: &ConfigOption) -> String {
    opt.description
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&opt.name)
        .to_owned()
}

pub(crate) fn make_choice_item(
    name: String,
    description: Option<String>,
    selected: bool,
    on_pick: impl Fn(&mut Window, &mut App) + 'static,
) -> PopupMenuItem {
    let desc = description.filter(|d| !d.is_empty());
    if let Some(desc) = desc {
        let label_for_render = name.clone();
        PopupMenuItem::element(move |_, cx| {
            let theme = cx.theme();
            v_flex()
                .flex_1()
                .min_w_0()
                .py_1()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.foreground)
                        .truncate()
                        .child(label_for_render.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .whitespace_normal()
                        .child(desc.clone()),
                )
        })
        .accessibility_label(name)
        .checked(selected)
        .on_click(move |_, window, cx| on_pick(window, cx))
    } else {
        PopupMenuItem::new(name)
            .checked(selected)
            .on_click(move |_, window, cx| on_pick(window, cx))
    }
}

fn build_option_menu(
    mut menu: PopupMenu,
    opt: &ConfigOption,
    view: WeakEntity<ComposerPickers>,
) -> PopupMenu {
    let current = config_value_str(&opt.current_value);
    let groups = option_groups(opt);
    menu = menu
        .check_side(Side::Right)
        .scrollable(true)
        .min_w(px(200.))
        .max_w(px(320.))
        .max_h(px(320.));

    for (gi, group) in groups.iter().enumerate() {
        if gi > 0 {
            menu = menu.separator();
        }
        let heading = if !group.name.is_empty() {
            group.name.as_str()
        } else if gi == 0 {
            opt.name.as_str()
        } else {
            ""
        };
        if !heading.is_empty() {
            menu = menu.label(heading.to_owned());
        }
        for item in &group.options {
            let selected = item.value == current;
            let config_id = opt.id.clone();
            let value = Value::String(item.value.clone());
            let view = view.clone();
            menu = menu.item(make_choice_item(
                item.name.clone(),
                item.description.clone(),
                selected,
                move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.set_config(config_id.clone(), value.clone(), cx);
                    });
                },
            ));
        }
    }
    menu
}

fn build_mode_menu(
    mut menu: PopupMenu,
    modes: &SessionModes,
    view: WeakEntity<ComposerPickers>,
) -> PopupMenu {
    menu = menu
        .check_side(Side::Right)
        .scrollable(true)
        .min_w(px(200.))
        .max_w(px(320.))
        .max_h(px(320.))
        .label("모드");

    for mode in &modes.available_modes {
        let selected = mode.id == modes.current_mode_id;
        let mode_id = mode.id.clone();
        let view = view.clone();
        menu = menu.item(make_choice_item(
            mode.name.clone(),
            mode.description.clone(),
            selected,
            move |_, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.set_mode(mode_id.clone(), cx);
                });
            },
        ));
    }
    menu
}

pub struct ComposerPickers {
    store: Entity<Store>,
    key: String,
    _store_sub: Subscription,
}

impl ComposerPickers {
    pub fn new(store: Entity<Store>, key: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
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

    fn set_config(&mut self, config_id: String, value: Value, cx: &mut Context<Self>) {
        #[cfg(test)]
        cx.emit(PickerEvent::SetConfig {
            key: self.key.clone(),
            config_id: config_id.clone(),
            value: value.clone(),
        });
        self.store.update(cx, |store, cx| {
            store.set_config(&self.key, config_id, value, cx)
        });
    }

    fn set_mode(&mut self, mode_id: String, cx: &mut Context<Self>) {
        #[cfg(test)]
        cx.emit(PickerEvent::SetMode {
            key: self.key.clone(),
            mode_id: mode_id.clone(),
        });
        self.store
            .update(cx, |store, cx| store.set_mode(&self.key, mode_id, cx));
    }

    fn render_config_option(
        &self,
        opt: &ConfigOption,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let btn_id = SharedString::from(format!("picker-cfg-{}", opt.id));
        if opt.option_type == "boolean" {
            let is_on = config_value_bool(&opt.current_value);
            let config_id = opt.id.clone();
            let mut btn = Button::new(btn_id)
                .ghost()
                .small()
                .selected(is_on)
                .toggled(is_on)
                .disabled(disabled)
                .max_w(MAX_BUTTON_WIDTH)
                .label(if opt.name.is_empty() {
                    opt.id.clone()
                } else {
                    opt.name.clone()
                })
                .tooltip(bool_tooltip(opt))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_config(config_id.clone(), Value::Bool(!is_on), cx);
                }));
            if is_on {
                btn = btn.icon(Icon::new(IconName::Check));
            }
            return btn.into_any_element();
        }

        let current_name = current_option_name(opt);
        let mut btn = Button::new(btn_id)
            .ghost()
            .small()
            .disabled(disabled)
            .max_w(MAX_BUTTON_WIDTH)
            .label(current_name.clone())
            .dropdown_caret(!disabled)
            .tooltip(option_tooltip(opt, &current_name));
        if is_mode_config(opt) {
            btn = btn.icon(Icon::new(gpui_kit_assets::IconName::ShieldCheck));
        }

        if disabled {
            // Skip `dropdown_menu_with_anchor` while disabled: `gpui_base::Popover` attaches
            // mouse-down handling to the wrapper even when its inner button is disabled.
            btn.into_any_element()
        } else {
            let opt_clone = opt.clone();
            let view = cx.entity().downgrade();
            btn.dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                build_option_menu(menu, &opt_clone, view.clone())
            })
            .into_any_element()
        }
    }

    fn render_modes(
        &self,
        modes: &SessionModes,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current_name = modes
            .available_modes
            .iter()
            .find(|m| m.id == modes.current_mode_id)
            .map_or_else(|| modes.current_mode_id.clone(), |m| m.name.clone());
        let btn = Button::new("picker-session-modes")
            .ghost()
            .small()
            .disabled(disabled)
            .max_w(MAX_BUTTON_WIDTH)
            .icon(Icon::new(gpui_kit_assets::IconName::ShieldCheck))
            .label(current_name)
            .dropdown_caret(!disabled)
            .tooltip("모드");

        if disabled {
            btn.into_any_element()
        } else {
            let modes_clone = modes.clone();
            let view = cx.entity().downgrade();
            btn.dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                build_mode_menu(menu, &modes_clone, view.clone())
            })
            .into_any_element()
        }
    }
}

impl Render for ComposerPickers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(session) = self.store.read(cx).state.session(&self.key).cloned() else {
            return Empty.into_any_element();
        };
        let modes = visible_session_modes(&session).cloned();
        let usage = session.usage.as_ref().filter(|u| u.size > 0).cloned();
        if session.config_options.is_empty() && modes.is_none() && usage.is_none() {
            return Empty.into_any_element();
        }

        let disabled = !session.attached || session.archived;
        let mut row = h_flex().w_full().min_w_0().flex_wrap().items_center().gap_1();

        for opt in &session.config_options {
            row = row.child(self.render_config_option(opt, disabled, cx));
        }
        if let Some(modes) = &modes {
            row = row.child(self.render_modes(modes, disabled, cx));
        }
        if let Some(u) = usage {
            let ratio = (u.used as f64 / u.size as f64).clamp(0.0, 1.0);
            let percent = (ratio * 100.0).round() as u64;
            let theme = cx.theme();
            let color = if ratio >= CONTEXT_WARN {
                theme.warning
            } else {
                theme.muted_foreground
            };
            let tip = SharedString::from(format!(
                "컨텍스트 {} / {} ({percent}%)",
                fmt_tokens(u.used),
                fmt_tokens(u.size)
            ));
            row = row.child(
                div()
                    .id("picker-context-usage")
                    .ml_auto()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded(theme.radius)
                    .text_xs()
                    .text_color(color)
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(format!("{percent}%")),
            );
        }

        row.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baton_model::{
        Action, AppState, ItemChange, Launch, SelectOptionGroup, SessionChange, SessionMode,
        SessionUsage,
    };
    use gpui_component::Root;
    use serde_json::{Map, json};
    use std::cell::RefCell;
    use std::rc::Rc;
    // `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
    use std::prelude::v1::test;

    fn grouped_model_option() -> ConfigOption {
        ConfigOption {
            id: "model".to_owned(),
            name: "모델".to_owned(),
            description: Some("사용할 모델".to_owned()),
            category: Some("model".to_owned()),
            option_type: "select".to_owned(),
            current_value: ConfigValue::String("sonnet".to_owned()),
            options: Some(vec![
                ConfigOptionChoice::Option(SelectOption {
                    value: "auto".to_owned(),
                    name: "자동".to_owned(),
                    description: None,
                }),
                ConfigOptionChoice::Group(SelectOptionGroup {
                    group: "anthropic".to_owned(),
                    name: "Anthropic".to_owned(),
                    options: vec![
                        SelectOption {
                            value: "sonnet".to_owned(),
                            name: "Claude Sonnet".to_owned(),
                            description: Some("균형 잡힌 속도".to_owned()),
                        },
                        SelectOption {
                            value: "opus".to_owned(),
                            name: "Claude Opus".to_owned(),
                            description: Some("깊은 추론".to_owned()),
                        },
                    ],
                }),
                ConfigOptionChoice::Option(SelectOption {
                    value: "local-1".to_owned(),
                    name: "로컬 A".to_owned(),
                    description: None,
                }),
                ConfigOptionChoice::Option(SelectOption {
                    value: "local-2".to_owned(),
                    name: "로컬 B".to_owned(),
                    description: None,
                }),
            ]),
            extra: Map::new(),
        }
    }

    fn bool_option() -> ConfigOption {
        ConfigOption {
            id: "thinking".to_owned(),
            name: "깊게 생각하기".to_owned(),
            description: Some("추론 과정 표시".to_owned()),
            category: None,
            option_type: "boolean".to_owned(),
            current_value: ConfigValue::Bool(true),
            options: None,
            extra: Map::new(),
        }
    }

    fn sample_modes() -> SessionModes {
        SessionModes {
            current_mode_id: "code".to_owned(),
            available_modes: vec![
                SessionMode {
                    id: "code".to_owned(),
                    name: "코드".to_owned(),
                    description: Some("파일 수정 허용".to_owned()),
                },
                SessionMode {
                    id: "plan".to_owned(),
                    name: "계획".to_owned(),
                    description: Some("읽기 전용 계획".to_owned()),
                },
            ],
        }
    }

    fn make_state(config_options: Vec<ConfigOption>, modes: Option<SessionModes>) -> AppState {
        let mut state = AppState::new();
        state.apply(Action::SessionCreated {
            lead: None,
            agent_id: "claude".to_owned(),
            session_id: "s1".to_owned(),
            cwd: "/work".to_owned(),
            title: "테스트".to_owned(),
            launch: Launch::new(),
            config_options,
            modes,
        });
        state
    }

    struct SizedHost {
        size: Size<Pixels>,
        child: Entity<ComposerPickers>,
    }

    impl Render for SizedHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(self.size.width)
                .h(self.size.height)
                .child(self.child.clone())
        }
    }

    type Events = Rc<RefCell<Vec<PickerEvent>>>;

    fn open<'a>(
        state: AppState,
        key: &str,
        window_size: Size<Pixels>,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Store>, Entity<ComposerPickers>, Events, &'a mut VisualTestContext) {
        cx.update(gpui_component::init);
        let events = Rc::new(RefCell::new(Vec::new()));
        let events_sub = events.clone();
        let mut store_out = None;
        let mut view_out = None;
        let key_owned = key.to_owned();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let store = cx.new(|_| Store::offline(state));
            let view = cx.new(|cx| ComposerPickers::new(store.clone(), key_owned, window, cx));
            cx.subscribe(&view, move |_, _, ev: &PickerEvent, _| {
                events_sub.borrow_mut().push(ev.clone());
            })
            .detach();
            store_out = Some(store);
            view_out = Some(view.clone());
            let host = cx.new(|_| SizedHost {
                size: window_size,
                child: view,
            });
            Root::new(host, window, cx)
        });
        (store_out.unwrap(), view_out.unwrap(), events, cx)
    }

    #[test]
    fn groups_current_name_modes_and_tokens() {
        let opt = grouped_model_option();
        let gs = option_groups(&opt);
        assert_eq!(gs.len(), 3);
        assert_eq!(gs[0].group, None);
        assert_eq!(gs[0].options.len(), 1);
        assert_eq!(gs[1].group.as_deref(), Some("anthropic"));
        assert_eq!(gs[1].name, "Anthropic");
        assert_eq!(gs[1].options.len(), 2);
        assert_eq!(gs[2].group, None);
        assert_eq!(gs[2].options.len(), 2);
        assert_eq!(current_option_name(&opt), "Claude Sonnet");

        assert_eq!(fmt_tokens(420), "420");
        assert_eq!(fmt_tokens(1500), "1.5K");
        assert_eq!(fmt_tokens(2_000_000), "2M");
        assert_eq!(fmt_tokens(1_250_000), "1.2M");

        let state_with_modes = make_state(vec![opt.clone()], Some(sample_modes()));
        assert!(visible_session_modes(state_with_modes.session("claude:s1").unwrap()).is_some());

        let mode_cfg = ConfigOption {
            id: "mode".to_owned(),
            name: "모드".to_owned(),
            description: None,
            category: Some("mode".to_owned()),
            option_type: "select".to_owned(),
            current_value: ConfigValue::String("code".to_owned()),
            options: None,
            extra: Map::new(),
        };
        let state_covered = make_state(vec![mode_cfg], Some(sample_modes()));
        assert!(visible_session_modes(state_covered.session("claude:s1").unwrap()).is_none());

        let single_mode = SessionModes {
            current_mode_id: "code".to_owned(),
            available_modes: vec![sample_modes().available_modes[0].clone()],
        };
        let state_single = make_state(vec![], Some(single_mode));
        assert!(visible_session_modes(state_single.session("claude:s1").unwrap()).is_none());
    }

    #[test]
    fn redraws_only_for_meta_or_list_changes() {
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

        let perms = Changes {
            permissions_changed: true,
            ..Default::default()
        };
        assert!(should_redraw("claude:s1", &perms));

        let elicit = Changes {
            elicitations_changed: true,
            ..Default::default()
        };
        assert!(should_redraw("claude:s1", &elicit));

        let list = Changes {
            session_list_changed: true,
            ..Default::default()
        };
        assert!(should_redraw("claude:s1", &list));
    }

    #[gpui::test]
    fn picker_lists_grouped_options_and_calls_store_seam(cx: &mut TestAppContext) {
        let opt = grouped_model_option();
        let state = make_state(vec![opt.clone(), bool_option()], Some(sample_modes()));
        let (store, view, events, cx) = open(state, "claude:s1", size(px(640.), px(400.)), cx);

        let weak = view.downgrade();
        let menu = cx.update(|window, cx| {
            PopupMenu::build(window, cx, move |menu, _, _| {
                build_option_menu(menu, &opt, weak.clone())
            })
        });
        assert!(!menu.read_with(cx, |m, _| m.is_empty()));

        view.update(cx, |v, cx| {
            v.set_config("model".to_owned(), json!("opus"), cx);
            v.set_mode("plan".to_owned(), cx);
        });
        assert_eq!(
            *events.borrow(),
            vec![
                PickerEvent::SetConfig {
                    key: "claude:s1".to_owned(),
                    config_id: "model".to_owned(),
                    value: json!("opus"),
                },
                PickerEvent::SetMode {
                    key: "claude:s1".to_owned(),
                    mode_id: "plan".to_owned(),
                },
            ]
        );

        // Detach session -> disabled path renders without panicking.
        store.update(cx, |store, cx| {
            store.state.sessions[0].attached = false;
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
    }

    #[gpui::test]
    fn renders_many_options_and_usage_at_420px_without_overflow(cx: &mut TestAppContext) {
        let long_opt = |id: &str, name: &str, val: &str| ConfigOption {
            id: id.to_owned(),
            name: name.to_owned(),
            description: Some(format!("{name} 설명")),
            category: None,
            option_type: "select".to_owned(),
            current_value: ConfigValue::String(val.to_owned()),
            options: Some(vec![ConfigOptionChoice::Option(SelectOption {
                value: val.to_owned(),
                name: format!("아주 긴 옵션 이름 {name} 선택됨"),
                description: None,
            })]),
            extra: Map::new(),
        };
        let mut state = make_state(
            vec![
                grouped_model_option(),
                bool_option(),
                long_opt("effort", "추론 강도", "high"),
                long_opt("sandbox", "샌드박스", "workspace"),
                long_opt("style", "응답 스타일", "concise"),
                long_opt("lang", "응답 언어", "ko"),
            ],
            Some(sample_modes()),
        );
        state.sessions[0].usage = Some(SessionUsage {
            used: 85_000,
            size: 100_000,
            cost: None,
        });
        let (_store, _view, _events, cx) = open(state, "claude:s1", size(px(420.), px(300.)), cx);
        cx.run_until_parked();
    }
}
