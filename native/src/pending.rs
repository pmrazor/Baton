//! Permission requests and questions of one conversation, shown above the composer.

use std::collections::{HashMap, HashSet};

use baton_model::{AppState, ElicitationRequest, PermissionRequest, session_key};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputContentType, InputEvent, InputState},
    radio::Radio,
    scroll::ScrollableElement as _,
    v_flex,
};
use serde_json::Value;

use crate::{
    question_form::{
        self, Answers, OTHER_LABEL, Question, QuestionKind, build_content, can_submit,
        initial_answers, late_questions, parse_questions, shown_message,
    },
    store::{Store, StoreEvent},
    theme::{Tokens, text, tokens},
};

#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PendingEvent {
    AnswerPermission {
        key: String,
        option_id: Option<String>,
    },
    AnswerQuestion {
        key: String,
        action: String,
        content: Option<Value>,
    },
    SendLate {
        key: String,
        text: String,
    },
}

#[cfg(test)]
impl EventEmitter<PendingEvent> for PendingCards {}

struct QuestionFormState {
    answers: Answers,
    inputs: HashMap<String, Entity<InputState>>,
    _subs: Vec<Subscription>,
}

pub struct PendingCards {
    store: Entity<Store>,
    key: String,
    forms: HashMap<String, QuestionFormState>,
    _store_sub: Subscription,
}

impl PendingCards {
    pub fn new(store: Entity<Store>, key: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store_sub = cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| {
            let StoreEvent::Changed(changes) = event;
            if changes.permissions_changed
                || changes.elicitations_changed
                || changes.agents_changed
                || changes.session_list_changed
            {
                this.sync_forms(window, cx);
                cx.notify();
            }
        });
        let mut this = Self {
            store,
            key,
            forms: HashMap::new(),
            _store_sub: store_sub,
        };
        this.sync_forms(window, cx);
        this
    }

    fn matches_session(key: &str, agent_id: &str, session_id: &str) -> bool {
        session_key(agent_id, session_id) == key
    }

    fn matching_permissions<'a>(&self, state: &'a AppState) -> Vec<&'a PermissionRequest> {
        state
            .permissions
            .iter()
            .filter(|p| Self::matches_session(&self.key, &p.agent_id, &p.session_id))
            .collect()
    }

    fn matching_elicitations<'a>(&self, state: &'a AppState) -> Vec<&'a ElicitationRequest> {
        state
            .elicitations
            .iter()
            .filter(|e| Self::matches_session(&self.key, &e.agent_id, &e.session_id))
            .collect()
    }

    fn agent_name(state: &AppState, agent_id: &str) -> String {
        state
            .agents
            .iter()
            .find(|a| a.id == agent_id)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| agent_id.to_owned())
    }

    fn sync_forms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let matching: Vec<ElicitationRequest> = self
            .store
            .read(cx)
            .state
            .elicitations
            .iter()
            .filter(|e| Self::matches_session(&self.key, &e.agent_id, &e.session_id))
            .cloned()
            .collect();
        let active: HashSet<&str> = matching.iter().map(|e| e.key.as_str()).collect();
        self.forms.retain(|k, _| active.contains(k.as_str()));

        for req in matching {
            if self.forms.contains_key(&req.key) {
                continue;
            }
            let questions = parse_questions(&req);
            let answers = initial_answers(&questions);
            let mut inputs = HashMap::new();
            let mut subs = Vec::new();
            for q in questions {
                if !q.choices.is_empty() && q.custom.is_none() {
                    continue;
                }
                let default_text = answers
                    .get(&q.field)
                    .map(|a| a.text.clone())
                    .unwrap_or_default();
                let has_choices = !q.choices.is_empty();
                let input = cx.new(|cx| {
                    let mut state = InputState::new(window, cx).masked(q.secret);
                    if !default_text.is_empty() {
                        state = state.default_value(default_text);
                    }
                    if has_choices {
                        state = state.placeholder(OTHER_LABEL);
                    }
                    state
                });
                let req_key = req.key.clone();
                let field = q.field.clone();
                let q_for_sub = q.clone();
                let sub = cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change => {
                            let text = input.read(cx).value().to_string();
                            let Some(form) = this.forms.get_mut(&req_key) else { return };
                            let prev = form.answers.get(&field).cloned().unwrap_or_default();
                            if prev.text == text {
                                return;
                            }
                            let next = question_form::type_text(&q_for_sub, &prev, text);
                            form.answers.insert(field.clone(), next);
                            cx.notify();
                        }
                        InputEvent::PressEnter { shift: false, .. } => {
                            let composing = input.update(cx, |state, cx| state.marked_text_range(window, cx).is_some());
                            if !composing {
                                this.submit_question(&req_key, window, cx);
                            }
                        }
                        _ => {}
                    }
                });
                inputs.insert(q.field, input);
                subs.push(sub);
            }
            self.forms.insert(
                req.key,
                QuestionFormState {
                    answers,
                    inputs,
                    _subs: subs,
                },
            );
        }
    }

    fn on_choose(
        &mut self,
        req_key: &str,
        question: &Question,
        value: &str,
        checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.forms.get_mut(req_key) else { return };
        let prev = form.answers.get(&question.field).cloned().unwrap_or_default();
        let next = question_form::choose(question, &prev, value, checked);
        let text_changed = next.text != prev.text;
        let next_text = next.text.clone();
        let input = text_changed
            .then(|| form.inputs.get(&question.field).cloned())
            .flatten();
        form.answers.insert(question.field.clone(), next);
        if let Some(input) = input {
            input.update(cx, |state, cx| {
                if state.value().as_ref() != next_text.as_str() {
                    state.set_value(next_text, window, cx);
                }
            });
        }
        cx.notify();
    }

    fn answer_permission(&mut self, key: String, option_id: Option<String>, cx: &mut Context<Self>) {
        #[cfg(test)]
        cx.emit(PendingEvent::AnswerPermission {
            key: key.clone(),
            option_id: option_id.clone(),
        });
        self.store
            .update(cx, |store, cx| store.answer_permission(&key, option_id, cx));
    }

    fn submit_question(&mut self, req_key: &str, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(req) = self
            .store
            .read(cx)
            .state
            .elicitations
            .iter()
            .find(|e| e.key == req_key && Self::matches_session(&self.key, &e.agent_id, &e.session_id))
            .cloned()
        else {
            return;
        };
        let Some(form) = self.forms.get(req_key) else { return };
        let questions = if req.late {
            late_questions(&req)
        } else {
            parse_questions(&req)
        };
        if !can_submit(&req, &questions, &form.answers) {
            return;
        }
        if req.late {
            let text = question_form::format_late_answer(&req, &form.answers);
            if text.is_empty() {
                return;
            }
            #[cfg(test)]
            cx.emit(PendingEvent::SendLate {
                key: self.key.clone(),
                text: text.clone(),
            });
            self.store
                .update(cx, |store, cx| store.send(&self.key, text, Vec::new(), cx));
        } else {
            let content = Value::Object(build_content(&questions, &form.answers));
            #[cfg(test)]
            cx.emit(PendingEvent::AnswerQuestion {
                key: req.key.clone(),
                action: "accept".to_owned(),
                content: Some(content.clone()),
            });
            self.store.update(cx, |store, cx| {
                store.answer_question(&req.key, "accept", Some(content), cx)
            });
        }
    }

    fn decline_question(&mut self, req_key: String, cx: &mut Context<Self>) {
        #[cfg(test)]
        cx.emit(PendingEvent::AnswerQuestion {
            key: req_key.clone(),
            action: "decline".to_owned(),
            content: None,
        });
        self.store
            .update(cx, |store, cx| store.answer_question(&req_key, "decline", None, cx));
    }

    fn card_shell(cx: &App) -> Div {
        let t = tokens(cx);
        v_flex()
            .w_full()
            .min_w_0()
            .px(px(14.))
            .py(px(12.))
            .rounded(px(12.))
            .border_1()
            .border_color(t.accent)
            .bg(t.accent_soft)
            .text_color(t.text)
    }

    fn action_button(
        id: SharedString,
        label: impl Into<SharedString>,
        primary: bool,
        tab_index: isize,
        t: Tokens,
    ) -> Button {
        // The button sets its own size on `label`.
        let label: SharedString = label.into();
        let btn = Button::new(id)
            .tab_index(tab_index)
            .h(px(34.))
            .px(px(14.))
            .rounded(px(9.))
            .accessibility_label(label.clone())
            .child(div().text_size(text(14.)).child(label));
        if primary {
            btn.primary()
        } else {
            btn.bg(t.surface).border_color(t.border).text_color(t.text)
        }
    }

    fn render_permission(
        &self,
        req: &PermissionRequest,
        agent_name: String,
        tab_index: &mut isize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let t = tokens(cx);
        let title = req
            .tool_call
            .as_ref()
            .and_then(|t| t.title.as_deref())
            .unwrap_or("도구 실행")
            .to_owned();
        let req_key = req.key.clone();
        let scroll_id = SharedString::from(format!("perm-title-{}", req.key));

        let mut actions = h_flex().flex_wrap().gap(px(6.));
        for (i, opt) in req.options.iter().enumerate() {
            let key = req_key.clone();
            let option_id = opt.option_id.clone();
            let ti = *tab_index;
            *tab_index += 1;
            let btn = Self::action_button(
                SharedString::from(format!("perm-{}-{i}", req.key)),
                opt.name.clone(),
                opt.kind.starts_with("allow"),
                ti,
                t,
            )
            .debug_selector(move || format!("permission-option-{i}"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.answer_permission(key.clone(), Some(option_id.clone()), cx);
            }));
            actions = actions.child(btn);
        }

        Self::card_shell(cx)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(text(12.))
                    .text_color(t.text_2)
                    .child(Icon::new(gpui_kit_assets::IconName::Lock).size(px(13.)))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(div().font_weight(FontWeight::BOLD).child(agent_name))
                            .child("권한 요청"),
                    ),
            )
            .child(
                div()
                    .id(scroll_id)
                    .w_full()
                    .min_w_0()
                    .mt(px(6.))
                    .mb(px(10.))
                    .max_h(px(160.))
                    .overflow_y_scrollbar()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(text(13.))
                    .child(div().w_full().min_w_0().child(title)),
            )
            .child(actions)
            .into_any_element()
    }

    fn render_question(
        &self,
        req: &ElicitationRequest,
        agent_name: String,
        tab_index: &mut isize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let all = parse_questions(req);
        let questions = if req.late { late_questions(req) } else { all };
        let Some(form) = self.forms.get(&req.key) else {
            return Empty.into_any_element();
        };
        let valid = can_submit(req, &questions, &form.answers);
        let confirm_only = questions.is_empty();
        let message = shown_message(req);
        let req_key = req.key.clone();

        let mut card = Self::card_shell(cx).gap(px(10.)).child(
            h_flex()
                .items_center()
                .gap(px(6.))
                .text_size(text(12.))
                .text_color(t.text_2)
                .child(Icon::new(gpui_kit_assets::IconName::MessageCircleQuestionMark).size(px(13.)))
                .child(
                    h_flex()
                        .gap_1()
                        .child(div().font_weight(FontWeight::BOLD).child(agent_name))
                        .child("질문"),
                ),
        );

        if req.late {
            card = card.child(
                div()
                    .text_size(text(12.))
                    .text_color(t.muted)
                    .child("에이전트가 기다리지 않고 넘어갔어요. 답변은 메시지로 보내요."),
            );
        }
        if !message.is_empty() {
            card = card.child(div().w_full().min_w_0().text_size(text(14.)).child(message));
        }

        for q in &questions {
            card = card.child(self.render_field(req, q, form, tab_index, cx));
        }

        let submit_key = req_key.clone();
        let decline_key = req_key;
        let submit_ti = *tab_index;
        *tab_index += 1;
        let decline_ti = *tab_index;
        *tab_index += 1;

        let actions = h_flex()
            .flex_wrap()
            .gap(px(6.))
            .child(
                Self::action_button(
                    SharedString::from(format!("q-submit-{}", req.key)),
                    if confirm_only { "확인" } else { "답변 보내기" },
                    true,
                    submit_ti,
                    t,
                )
                .disabled(!valid)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.submit_question(&submit_key, window, cx);
                })),
            )
            .child(
                Self::action_button(
                    SharedString::from(format!("q-decline-{}", req.key)),
                    "건너뛰기",
                    false,
                    decline_ti,
                    t,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.decline_question(decline_key.clone(), cx);
                })),
            );

        card.child(actions).into_any_element()
    }

    fn render_field(
        &self,
        req: &ElicitationRequest,
        q: &Question,
        form: &QuestionFormState,
        tab_index: &mut isize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let t = tokens(cx);
        let answer = form.answers.get(&q.field).cloned().unwrap_or_default();
        let has_choices = !q.choices.is_empty();
        let mut field = v_flex().w_full().min_w_0();

        let mut legend = h_flex().flex_wrap().items_baseline().gap_x(px(8.)).gap_y(px(2.)).mb(px(6.));
        if !q.header.is_empty() {
            legend = legend.child(
                div()
                    .text_size(text(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(q.header.clone()),
            );
        }
        if !q.text.is_empty() {
            legend = legend.child(div().min_w_0().text_size(text(14.)).child(q.text.clone()));
        }
        if !q.required && q.custom.is_none() {
            legend = legend.child(
                div()
                    .text_size(text(12.))
                    .text_color(t.muted)
                    .child("선택 사항"),
            );
        }
        field = field.child(legend);

        for (i, choice) in q.choices.iter().enumerate() {
            let checked = answer.selected.iter().any(|v| v == &choice.value);
            let border = if checked { t.accent } else { t.border };
            let req_key = req.key.clone();
            let q_clone = q.clone();
            let value = choice.value.clone();
            let ti = *tab_index;
            *tab_index += 1;
            let control_id = SharedString::from(format!("q-{}-{}-{i}", req.key, q.field));

            let control: AnyElement = if q.kind == QuestionKind::Multi {
                let mut cb = Checkbox::new(control_id)
                    .w_full()
                    .text_size(text(14.))
                    .tab_index(ti)
                    .checked(checked)
                    .label(choice.label.clone())
                    .on_change(cx.listener(move |this, next_checked: &bool, window, cx| {
                        this.on_choose(&req_key, &q_clone, &value, *next_checked, window, cx);
                    }));
                if let Some(desc) = &choice.description {
                    cb = cb.child(
                        div()
                            .text_size(text(12.))
                            .text_color(t.muted)
                            .child(desc.clone()),
                    );
                }
                cb.into_any_element()
            } else {
                let mut radio = Radio::new(control_id)
                    .w_full()
                    .text_size(text(14.))
                    .tab_index(ti)
                    .checked(checked)
                    .label(choice.label.clone())
                    .on_change(cx.listener(move |this, _, window, cx| {
                        this.on_choose(&req_key, &q_clone, &value, true, window, cx);
                    }));
                if let Some(desc) = &choice.description {
                    radio = radio.child(
                        div()
                            .text_size(text(12.))
                            .text_color(t.muted)
                            .child(desc.clone()),
                    );
                }
                radio.into_any_element()
            };

            let mut box_el = v_flex()
                .w_full()
                .min_w_0()
                .mb(px(4.))
                .px(px(10.))
                .py(px(7.))
                .gap_2()
                .rounded(px(8.))
                .border_1()
                .border_color(border)
                .bg(t.surface)
                .child(control);

            if checked
                && let Some(preview) = &choice.preview
            {
                let preview_id =
                    SharedString::from(format!("q-preview-{}-{}-{i}", req.key, q.field));
                box_el = box_el.child(
                    div()
                        .id(preview_id)
                        .w_full()
                        .min_w_0()
                        .max_h(px(220.))
                        .overflow_y_scrollbar()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(6.))
                        .bg(t.code_bg)
                        .font_family(theme.mono_font_family.clone())
                        .text_size(text(12.))
                        .child(preview.clone()),
                );
            }
            field = field.child(box_el);
        }

        if (!has_choices || q.custom.is_some())
            && let Some(input_state) = form.inputs.get(&q.field)
        {
            let ti = *tab_index;
            *tab_index += 1;
            let base_label = if !q.text.is_empty() {
                q.text.as_str()
            } else {
                q.header.as_str()
            };
            let aria_label = if has_choices {
                format!("{base_label} {OTHER_LABEL}").trim().to_owned()
            } else if !base_label.is_empty() {
                base_label.to_owned()
            } else {
                q.field.clone()
            };
            let mut input = Input::new(input_state)
                .tab_index(ti)
                .aria_label(aria_label)
                .rounded(px(8.))
                .bg(t.surface);
            if q.secret {
                input = input
                    .content_type(InputContentType::Password)
                    .mask_toggle();
            } else if let Some(fmt) = q.format.as_deref() {
                input = match fmt {
                    "email" => input.content_type(InputContentType::EmailAddress),
                    "uri" => input.content_type(InputContentType::Url),
                    "date" => input.content_type(InputContentType::Birthdate),
                    _ => input,
                };
            }
            field = field.child(input);
        }

        field.into_any_element()
    }
}

impl Render for PendingCards {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_forms(window, cx);
        let state = &self.store.read(cx).state;
        let perms: Vec<(PermissionRequest, String)> = self
            .matching_permissions(state)
            .into_iter()
            .map(|p| (p.clone(), Self::agent_name(state, &p.agent_id)))
            .collect();
        let questions: Vec<(ElicitationRequest, String)> = self
            .matching_elicitations(state)
            .into_iter()
            .map(|e| (e.clone(), Self::agent_name(state, &e.agent_id)))
            .collect();

        if perms.is_empty() && questions.is_empty() {
            return Empty.into_any_element();
        }

        let mut tab_index = 0;
        let mut container = v_flex().w_full().min_w_0().gap(px(14.)).tab_group();
        for (perm, agent_name) in &perms {
            container = container.child(self.render_permission(perm, agent_name.clone(), &mut tab_index, cx));
        }
        for (req, agent_name) in &questions {
            container = container.child(self.render_question(req, agent_name.clone(), &mut tab_index, cx));
        }
        container.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baton_model::{
        Action, AgentInfo, ElicitationSchema, Launch, PermissionOption, PermissionToolCall,
    };
    use gpui_component::Root;
    use serde_json::{Map, json};
    use std::cell::RefCell;
    use std::rc::Rc;
    // `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
    use std::prelude::v1::test;

    fn make_state() -> AppState {
        let mut state = AppState::new();
        state.apply(Action::Agents {
            agents: vec![AgentInfo {
                id: "claude".to_owned(),
                name: "Claude Code".to_owned(),
                description: String::new(),
                login_hint: String::new(),
                running: true,
                launch_options: Vec::new(),
                multi_account: false,
                login_note: String::new(),
                can_login: false,
                installed: true,
                install: None,
            }],
        });
        state.apply(Action::SessionCreated {
            lead: None,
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

    fn perm(key: &str, agent_id: &str, session_id: &str, title: &str) -> PermissionRequest {
        PermissionRequest {
            key: key.to_owned(),
            agent_id: agent_id.to_owned(),
            session_id: session_id.to_owned(),
            tool_call: Some(PermissionToolCall {
                title: Some(title.to_owned()),
                ..Default::default()
            }),
            options: vec![
                PermissionOption {
                    option_id: "allow".to_owned(),
                    name: "허용".to_owned(),
                    kind: "allow_once".to_owned(),
                },
                PermissionOption {
                    option_id: "deny".to_owned(),
                    name: "거부".to_owned(),
                    kind: "reject_once".to_owned(),
                },
            ],
        }
    }

    fn elicit(
        key: &str,
        agent_id: &str,
        session_id: &str,
        message: &str,
        properties: Value,
        required: Option<Vec<&str>>,
        late: bool,
    ) -> ElicitationRequest {
        ElicitationRequest {
            key: key.to_owned(),
            agent_id: agent_id.to_owned(),
            session_id: session_id.to_owned(),
            tool_call_id: None,
            message: message.to_owned(),
            requested_schema: ElicitationSchema {
                schema_type: Some("object".to_owned()),
                properties: properties.as_object().cloned().unwrap_or_default(),
                required: required.map(|r| r.into_iter().map(ToOwned::to_owned).collect()),
                extra: Map::new(),
            },
            meta: None,
            late,
        }
    }

    type Events = Rc<RefCell<Vec<PendingEvent>>>;

    fn open<'a>(
        state: AppState,
        key: &str,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Store>, Entity<PendingCards>, Events, &'a mut VisualTestContext) {
        cx.update(gpui_component::init);
        let events = Rc::new(RefCell::new(Vec::new()));
        let events_sub = events.clone();
        let mut store_out = None;
        let mut view_out = None;
        let key_owned = key.to_owned();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let store = cx.new(|_| Store::offline(state));
            let view = cx.new(|cx| PendingCards::new(store.clone(), key_owned, window, cx));
            cx.subscribe(&view, move |_, _, ev: &PendingEvent, _| {
                events_sub.borrow_mut().push(ev.clone());
            })
            .detach();
            store_out = Some(store);
            view_out = Some(view.clone());
            Root::new(view, window, cx)
        });
        (store_out.unwrap(), view_out.unwrap(), events, cx)
    }

    #[gpui::test]
    fn shows_only_requests_of_its_own_session(cx: &mut TestAppContext) {
        let mut state = make_state();
        state.permissions.push(perm("p-own", "claude", "s1", "ls"));
        state.permissions.push(perm("p-other-agent", "codex", "s1", "pwd"));
        state.permissions.push(perm("p-other-session", "claude", "s2", "cat"));
        state.elicitations.push(elicit(
            "q-own",
            "claude",
            "s1",
            "질문",
            json!({ "name": { "type": "string" } }),
            None,
            false,
        ));
        state.elicitations.push(elicit(
            "q-other-agent",
            "codex",
            "s1",
            "다른 에이전트",
            json!({ "name": { "type": "string" } }),
            None,
            false,
        ));

        let (store, view, _, cx) = open(state, "claude:s1", cx);
        view.read_with(cx, |v, cx| {
            let s = &v.store.read(cx).state;
            let p_keys: Vec<_> = v.matching_permissions(s).into_iter().map(|p| p.key.as_str()).collect();
            let q_keys: Vec<_> = v.matching_elicitations(s).into_iter().map(|e| e.key.as_str()).collect();
            assert_eq!(p_keys, vec!["p-own"]);
            assert_eq!(q_keys, vec!["q-own"]);
            assert_eq!(v.forms.len(), 1);
            assert!(v.forms.contains_key("q-own"));
        });

        // Clear matching requests and verify empty state drops forms cleanly.
        store.update(cx, |store, cx| {
            store.state.permissions.retain(|p| p.key != "p-own");
            store.state.elicitations.retain(|e| e.key != "q-own");
            let changes = baton_model::Changes {
                permissions_changed: true,
                elicitations_changed: true,
                ..Default::default()
            };
            cx.emit(StoreEvent::Changed(changes));
        });
        cx.run_until_parked();
        view.read_with(cx, |v, cx| {
            let s = &v.store.read(cx).state;
            assert!(v.matching_permissions(s).is_empty());
            assert!(v.matching_elicitations(s).is_empty());
            assert!(v.forms.is_empty());
        });
    }

    #[gpui::test]
    fn answering_permission_and_question_calls_store_seam(cx: &mut TestAppContext) {
        let mut state = make_state();
        state.permissions.push(perm("p1", "claude", "s1", "cargo test"));
        state.elicitations.push(elicit(
            "q1",
            "claude",
            "s1",
            "이름을 알려 주세요",
            json!({ "name": { "type": "string", "title": "이름" } }),
            Some(vec!["name"]),
            false,
        ));
        state.elicitations.push(elicit(
            "q-late",
            "claude",
            "s1",
            "",
            json!({ "choice": { "type": "string", "title": "선택하세요", "enum": ["A", "B"] } }),
            Some(vec!["choice"]),
            true,
        ));

        let (_, view, events, cx) = open(state, "claude:s1", cx);
        view.update_in(cx, |v, _, cx| {
            v.answer_permission("p1".to_owned(), Some("allow".to_owned()), cx);
        });
        view.read_with(cx, |v, _| v.forms["q1"].inputs["name"].clone())
            .update_in(cx, |s, window, cx| s.replace_text_in_range(None, "바통", window, cx));
        cx.run_until_parked();
        view.update_in(cx, |v, window, cx| {
            v.submit_question("q1", window, cx);
        });
        view.update_in(cx, |v, _, cx| {
            v.decline_question("q1".to_owned(), cx);
        });
        view.update_in(cx, |v, window, cx| {
            let q = parse_questions(&v.store.read(cx).state.elicitations[1])[0].clone();
            v.on_choose("q-late", &q, "A", true, window, cx);
            v.submit_question("q-late", window, cx);
        });

        assert_eq!(
            *events.borrow(),
            vec![
                PendingEvent::AnswerPermission {
                    key: "p1".to_owned(),
                    option_id: Some("allow".to_owned()),
                },
                PendingEvent::AnswerQuestion {
                    key: "q1".to_owned(),
                    action: "accept".to_owned(),
                    content: Some(json!({ "name": "바통" })),
                },
                PendingEvent::AnswerQuestion {
                    key: "q1".to_owned(),
                    action: "decline".to_owned(),
                    content: None,
                },
                PendingEvent::SendLate {
                    key: "claude:s1".to_owned(),
                    text: "> 선택하세요\n\nA".to_owned(),
                },
            ]
        );
    }

    #[gpui::test]
    fn typed_text_survives_unrelated_changes_and_other_cards(cx: &mut TestAppContext) {
        let mut state = make_state();
        state.elicitations.push(elicit(
            "q1",
            "claude",
            "s1",
            "설명",
            json!({ "note": { "type": "string", "title": "메모" } }),
            None,
            false,
        ));
        let (store, view, _, cx) = open(state, "claude:s1", cx);
        let input = view.read_with(cx, |v, _| v.forms["q1"].inputs["note"].clone());
        input.update_in(cx, |s, window, cx| s.replace_text_in_range(None, "유지될 글", window, cx));
        cx.run_until_parked();

        // Simulate unrelated state changes, another card appearing and closing, and q1 becoming late.
        store.update(cx, |store, cx| {
            let mut changes = store.state.apply(Action::PermissionAdd {
                request: perm("p-extra", "claude", "s1", "echo hi"),
            });
            changes.merge(store.state.apply(Action::ElicitationAdd {
                request: elicit("q2", "claude", "s1", "추가 질문", json!({}), None, false),
            }));
            cx.emit(StoreEvent::Changed(changes));
        });
        cx.run_until_parked();

        store.update(cx, |store, cx| {
            let mut changes = store.state.apply(Action::PermissionRemove {
                key: "p-extra".to_owned(),
            });
            changes.merge(store.state.apply(Action::ElicitationRemove {
                key: "q2".to_owned(),
            }));
            store.state.elicitations[0].late = true;
            changes.elicitations_changed = true;
            cx.emit(StoreEvent::Changed(changes));
        });
        cx.run_until_parked();

        view.read_with(cx, |v, cx| {
            assert_eq!(v.forms["q1"].answers["note"].text, "유지될 글");
            assert_eq!(v.forms["q1"].inputs["note"].read(cx).value(), "유지될 글");
            assert_eq!(v.forms["q1"].inputs["note"].entity_id(), input.entity_id());
            assert!(!v.forms.contains_key("q2"));
        });
    }

    #[gpui::test]
    fn enter_in_text_input_submits_only_when_not_composing(cx: &mut TestAppContext) {
        let mut state = make_state();
        state.elicitations.push(elicit(
            "q1",
            "claude",
            "s1",
            "이름?",
            json!({ "name": { "type": "string", "title": "이름", "minLength": 2 } }),
            Some(vec!["name"]),
            false,
        ));
        let (_, view, events, cx) = open(state, "claude:s1", cx);
        let input = view.read_with(cx, |v, _| v.forms["q1"].inputs["name"].clone());
        input.update_in(cx, |s, window, cx| s.focus(window, cx));

        // Invalid (empty) -> Enter does not submit.
        cx.simulate_keystrokes("enter");
        assert!(events.borrow().is_empty());

        // IME composing -> Enter does not submit even when text would be valid.
        input.update_in(cx, |s, window, cx| {
            s.replace_and_mark_text_in_range(None, "한글", None, window, cx);
        });
        cx.simulate_keystrokes("enter");
        assert!(events.borrow().is_empty());

        // Commit text -> Enter submits.
        input.update_in(cx, |s, window, cx| {
            s.replace_text_in_range(None, "한글", window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(
            *events.borrow(),
            vec![PendingEvent::AnswerQuestion {
                key: "q1".to_owned(),
                action: "accept".to_owned(),
                content: Some(json!({ "name": "한글" })),
            }]
        );
    }
}
