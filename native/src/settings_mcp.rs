//! MCP servers shared by all agents: a tab of the settings (`McpPanel.tsx`). This file has the list and
//! what the panel does; the form and the import that replace the list are in `settings_mcp_form.rs`.

use std::{
    collections::{HashMap, VecDeque},
    rc::Rc,
};

use baton_bridge::Admin;
use baton_core::mcp::{McpAgentOwnServer, McpAgentSupport, McpCheckResult, McpEnvVar, McpServerConfig, McpTransport};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::{Cancel, Confirm},
    input,
};
use gpui_kit_assets::IconName;

use crate::{
    mcp_edit::{self, Draft},
    settings,
    settings_mcp_form::{Form, Importer},
    shell_frame::Frame,
    store_api::Reply,
    theme::{MONO_FONT, text, tokens},
};

/// Each check may start a program, so only a few run side by side.
const CHECKS_AT_ONCE: usize = 4;

/// What the panel needs from the backend; faked in its tests.
pub trait McpApi {
    fn list(&self) -> Reply<Result<Vec<McpServerConfig>, String>>;
    fn save(&self, servers: Vec<McpServerConfig>) -> Reply<Result<(), String>>;
    fn check(&self, server: McpServerConfig) -> Reply<Result<McpCheckResult, String>>;
    fn support(&self) -> Reply<Result<Vec<McpAgentSupport>, String>>;
    fn own_servers(&self) -> Reply<Result<Vec<McpAgentOwnServer>, String>>;
}

impl McpApi for Admin {
    fn list(&self) -> Reply<Result<Vec<McpServerConfig>, String>> {
        Box::pin(self.mcp_list())
    }
    fn save(&self, servers: Vec<McpServerConfig>) -> Reply<Result<(), String>> {
        Box::pin(self.mcp_save(servers))
    }
    fn check(&self, server: McpServerConfig) -> Reply<Result<McpCheckResult, String>> {
        Box::pin(self.mcp_check(server))
    }
    fn support(&self) -> Reply<Result<Vec<McpAgentSupport>, String>> {
        Box::pin(self.mcp_support())
    }
    fn own_servers(&self) -> Reply<Result<Vec<McpAgentOwnServer>, String>> {
        Box::pin(self.mcp_own_servers())
    }
}

pub(crate) enum View {
    List,
    Form(Box<Form>),
    Import(Importer),
}

/// How checking a server went. It says nothing about a server that was changed since.
struct Check {
    transport: McpTransport,
    running: bool,
    result: Option<McpCheckResult>,
    expanded: bool,
}

pub struct McpPanel {
    /// `None` in the demo.
    pub(crate) api: Option<Rc<dyn McpApi>>,
    pub(crate) servers: Vec<McpServerConfig>,
    support: Vec<McpAgentSupport>,
    own: Vec<McpAgentOwnServer>,
    loading: bool,
    load_error: Option<String>,
    pub(crate) action_error: Option<String>,
    pub(crate) saving: bool,
    /// The server whose deletion has to be confirmed.
    deleting: Option<String>,
    checks: HashMap<String, Check>,
    waiting: VecDeque<McpServerConfig>,
    running: usize,
    pub(crate) view: View,
    /// Has the focus when nothing in the panel has, so that Escape gets here first.
    pub(crate) focus: FocusHandle,
}

impl McpPanel {
    pub fn new(_: Entity<Frame>, api: Option<Rc<dyn McpApi>>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_api(api, cx)
    }

    pub(crate) fn with_api(api: Option<Rc<dyn McpApi>>, cx: &mut Context<Self>) -> Self {
        let demo = api.is_none();
        let mut this = Self {
            servers: if demo { demo_servers() } else { Vec::new() },
            support: if demo { demo_support() } else { Vec::new() },
            api,
            own: Vec::new(),
            loading: false,
            load_error: None,
            action_error: None,
            saving: false,
            deleting: None,
            checks: HashMap::new(),
            waiting: VecDeque::new(),
            running: 0,
            view: View::List,
            focus: cx.focus_handle(),
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        let (list, support, own) = (api.list(), api.support(), api.own_servers());
        self.loading = true;
        cx.spawn(async move |this, cx| {
            let (list, support, own) = (list.await, support.await, own.await);
            let _ = this.update(cx, |this, cx| {
                let errors = [list.as_ref().err(), support.as_ref().err(), own.as_ref().err()];
                let error = errors.into_iter().flatten().next();
                this.load_error = error.map(|error| format!("MCP 설정을 불러오지 못했어요: {error}"));
                this.servers = list.unwrap_or_default();
                this.support = support.unwrap_or_default();
                this.own = own.unwrap_or_default();
                this.loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the list may be changed. Not before it was read: saving replaces all of it.
    fn locked(&self) -> bool {
        self.saving || self.loading || self.load_error.is_some()
    }

    /// Saves the list; once that worked it is the one shown. `failed` begins the error message.
    pub(crate) fn save(&mut self, next: Vec<McpServerConfig>, failed: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.action_error = None;
        let Some(api) = &self.api else { return self.saved(next, window, cx) };
        let work = api.save(next.clone());
        self.saving = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match done {
                    Ok(()) => this.saved(next, window, cx),
                    Err(error) => this.action_error = Some(format!("{failed}: {error}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn saved(&mut self, servers: Vec<McpServerConfig>, window: &mut Window, cx: &mut Context<Self>) {
        self.checks.retain(|name, _| servers.iter().any(|server| server.name == *name));
        self.servers = servers;
        self.deleting = None;
        if !matches!(self.view, View::List) {
            self.show_list(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn show_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.action_error = None;
        self.view = View::List;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn show_form(&mut self, name: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let server = name.and_then(|name| self.servers.iter().find(|server| server.name == name));
        let draft = server.map_or_else(Draft::new, Draft::of);
        self.action_error = None;
        self.deleting = None;
        self.view = View::Form(Box::new(Form::new(server.map(|server| server.name.clone()), draft, window, cx)));
        cx.notify();
    }

    fn show_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.action_error = None;
        self.deleting = None;
        self.view = View::Import(Importer::new(window, cx));
        cx.notify();
    }

    fn toggle(&mut self, name: &str, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut next = self.servers.clone();
        next.iter_mut().filter(|server| server.name == name).for_each(|server| server.enabled = enabled);
        self.save(next, "MCP 설정을 저장하지 못했어요", window, cx);
    }

    fn delete(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.servers.iter().filter(|server| server.name != name).cloned().collect();
        self.focus.focus(window, cx);
        self.save(next, "MCP 서버를 삭제하지 못했어요", window, cx);
    }

    fn ask_delete(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.deleting = name;
        // The button that was pressed is gone.
        self.focus.focus(window, cx);
        cx.notify();
    }

    // ---- checks ----

    fn check_of(&self, server: &McpServerConfig) -> Option<&Check> {
        self.checks.get(&server.name).filter(|check| check.transport == server.transport)
    }

    fn is_checking(&self, server: &McpServerConfig) -> bool {
        self.check_of(server).is_some_and(|check| check.running)
    }

    fn check(&mut self, server: McpServerConfig, cx: &mut Context<Self>) {
        if self.api.is_none() || self.is_checking(&server) {
            return;
        }
        let last = self.checks.remove(&server.name).filter(|check| check.transport == server.transport);
        let fresh = Check { transport: server.transport.clone(), running: true, result: None, expanded: false };
        self.checks.insert(server.name.clone(), Check { running: true, ..last.unwrap_or(fresh) });
        self.waiting.push_back(server);
        self.start_checks(cx);
        cx.notify();
    }

    fn check_all(&mut self, cx: &mut Context<Self>) {
        let servers: Vec<_> = self.servers.iter().filter(|server| server.enabled).cloned().collect();
        servers.into_iter().for_each(|server| self.check(server, cx));
    }

    fn start_checks(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        while self.running < CHECKS_AT_ONCE {
            let Some(server) = self.waiting.pop_front() else { return };
            // Deleted or changed while it waited.
            if !self.is_checking(&server) {
                continue;
            }
            self.running += 1;
            let work = api.check(server.clone());
            cx.spawn(async move |this, cx| {
                let result = work.await.unwrap_or_else(failed_check);
                let _ = this.update(cx, |this, cx| {
                    this.running -= 1;
                    let check = this.checks.get_mut(&server.name).filter(|check| check.transport == server.transport);
                    if let Some(check) = check {
                        check.running = false;
                        check.result = Some(result);
                    }
                    this.start_checks(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    // ---- closing ----

    /// Whether something typed in the form or the import is not saved yet.
    fn unsaved(&self, cx: &App) -> bool {
        match &self.view {
            View::List => false,
            View::Form(form) => form.unsaved(cx),
            View::Import(import) => import.unsaved(cx),
        }
    }

    /// A question over the settings dialog, like the teams tab's: `then` runs after a yes.
    fn ask(
        &mut self,
        message: String,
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
                .title("변경 사항 버리기")
                .description(message.clone())
                .confirm()
                .ok_text("버리기")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("취소")
                .on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| then(this, window, cx));
                    true
                })
        });
    }

    /// Whether the settings may close now. If not, asks about the unsaved changes, and closes them after a yes.
    pub fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.unsaved(cx) {
            return true;
        }
        let discard = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.show_list(window, cx);
            // The question itself closes first.
            window.defer(cx, |window, cx| window.close_dialog(cx));
        };
        self.ask("저장하지 않은 변경 사항이 있어요. 버리고 설정을 닫을까요?".to_owned(), discard, window, cx);
        false
    }

    /// Back to the list; what was typed is asked about first.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unsaved(cx) {
            let message = "저장하지 않은 변경 사항이 있어요. 버리고 목록으로 돌아갈까요?".to_owned();
            self.ask(message, |this, window, cx| this.show_list(window, cx), window, cx);
        } else {
            self.show_list(window, cx);
        }
    }

    // ---- keys ----

    /// Closes the innermost thing that is open in the panel. Whether there was one.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.view, View::List) {
            // The answer to a save still needs the form, to show an error.
            if !self.saving {
                self.back(window, cx);
            }
            true
        } else if self.deleting.is_some() {
            self.ask_delete(None, window, cx);
            true
        } else {
            false
        }
    }

    // ---- drawing ----

    fn server_row(&self, server: &McpServerConfig, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let name = &server.name;
        let warning = mcp_edit::conflict_warning(name, &self.own, &self.support).map(|warning| {
            div()
                .debug_selector({
                    let selector = format!("mcp-conflict-{name}");
                    move || selector.clone()
                })
                .flex()
                .items_center()
                .gap(px(4.))
                .mt(px(4.))
                .px(px(8.))
                .py(px(2.))
                .rounded(px(6.))
                .bg(t.warn.opacity(0.14))
                .text_color(t.warn)
                .text_size(text(12.5))
                .child(Icon::new(IconName::TriangleAlert).size(px(12.)).flex_none())
                .child(div().min_w_0().child(warning))
        });
        let text = title(name, mcp_edit::type_name(server), &mcp_edit::summary(server), cx)
            .when(!server.enabled, |text| text.opacity(0.6))
            // Only as wide as its text.
            .children(warning.map(|warning| div().flex().child(warning)));
        let main = div().flex().items_center().gap(px(10.)).child(text).children(if self.deleting.as_ref() == Some(name) {
            self.delete_question(name, cx)
        } else {
            self.actions(server, cx)
        });
        let check = self.check_of(server).and_then(|check| Some((check.result.as_ref()?, check.expanded)));
        let selector = format!("mcp-row-{name}");
        settings::list_row(cx).debug_selector(move || selector.clone()).flex_col().items_stretch().gap(px(6.)).child(main).children(
            check.map(|(result, expanded)| {
                let name = name.clone();
                check_banner(&name.clone(), result, expanded, cx.listener(move |this, _, _, cx| {
                    if let Some(check) = this.checks.get_mut(&name) {
                        check.expanded = !check.expanded;
                    }
                    cx.notify();
                }), cx)
            }),
        )
    }

    fn actions(&self, server: &McpServerConfig, cx: &Context<Self>) -> Vec<AnyElement> {
        let name = &server.name;
        let checking = self.is_checking(server);
        let toggle = format!("mcp-toggle-{name}");
        let (toggled, checked, edited, deleted) = (name.clone(), server.clone(), name.clone(), name.clone());
        let selector = toggle.clone();
        vec![
            div()
                .flex_none()
                .debug_selector(move || selector.clone())
                .child(
                    Checkbox::new(SharedString::from(toggle))
                        .text_size(text(12.5))
                        .checked(server.enabled)
                        .disabled(self.locked())
                        .label(if server.enabled { "사용" } else { "사용 안 함" })
                        .accessibility_label(format!("{name} 사용"))
                        .on_change(cx.listener(move |this, on: &bool, window, cx| this.toggle(&toggled, *on, window, cx))),
                )
                .into_any_element(),
            button(format!("mcp-check-{name}"))
                .icon(Icon::new(IconName::Plug))
                .loading(checking)
                .label(if checking { "확인 중…" } else { "연결 확인" })
                .disabled(checking || self.api.is_none())
                .on_click(cx.listener(move |this, _, _, cx| this.check(checked.clone(), cx)))
                .into_any_element(),
            button(format!("mcp-edit-{name}"))
                .ghost()
                .icon(Icon::new(IconName::Pencil))
                .tooltip("편집")
                .accessibility_label(format!("{name} 편집"))
                .disabled(self.locked())
                .on_click(cx.listener(move |this, _, window, cx| this.show_form(Some(&edited), window, cx)))
                .into_any_element(),
            button(format!("mcp-delete-{name}"))
                .ghost()
                .icon(Icon::new(IconName::Trash))
                .tooltip("삭제")
                .accessibility_label(format!("{name} 삭제"))
                .disabled(self.locked())
                .on_click(cx.listener(move |this, _, window, cx| this.ask_delete(Some(deleted.clone()), window, cx)))
                .into_any_element(),
        ]
    }

    /// Takes the place of the row's buttons.
    fn delete_question(&self, name: &str, cx: &Context<Self>) -> Vec<AnyElement> {
        let name = name.to_owned();
        vec![
            div().flex_none().text_size(text(12.5)).child("이 서버를 삭제할까요?").into_any_element(),
            button("mcp-delete-no".into())
                .label("취소")
                .disabled(self.saving)
                .on_click(cx.listener(|this, _, window, cx| this.ask_delete(None, window, cx)))
                .into_any_element(),
            button("mcp-delete-yes".into())
                .danger()
                .label(if self.saving { "삭제 중…" } else { "삭제" })
                .disabled(self.saving)
                .on_click(cx.listener(move |this, _, window, cx| this.delete(&name, window, cx)))
                .into_any_element(),
        ]
    }

    fn render_list(&self, cx: &Context<Self>) -> Div {
        let mut enabled = self.servers.iter().filter(|server| server.enabled).peekable();
        let any = enabled.peek().is_some();
        let checking = any && enabled.all(|server| self.is_checking(server));
        let check_all = button("mcp-check-all".into())
            .icon(Icon::new(IconName::Plug))
            .loading(checking)
            .label(if checking { "확인 중…" } else { "모두 확인" })
            .tooltip("사용 중인 서버의 연결을 모두 확인해요")
            .disabled(checking || self.api.is_none())
            .on_click(cx.listener(|this, _, _, cx| this.check_all(cx)));
        let import = button("mcp-import".into())
            .icon(Icon::new(IconName::FileBraces))
            .label("JSON·TOML로 가져오기")
            .disabled(self.locked())
            .on_click(cx.listener(|this, _, window, cx| this.show_import(window, cx)));
        let add = button("mcp-add".into())
            .primary()
            .icon(Icon::new(IconName::Plus))
            .label("추가")
            .disabled(self.locked())
            .on_click(cx.listener(|this, _, window, cx| this.show_form(None, window, cx)));
        let buttons = div().flex().gap(px(6.)).children(any.then_some(check_all)).child(import).child(add);
        let intro = "여기 등록한 서버는 Baton이 시작하는 모든 에이전트 대화에 붙어요. 새로 시작하거나 다시 연결한 대화부터 적용돼요.";
        let small = |text: &'static str| settings::note(text, cx);
        let servers = if self.loading {
            vec![small("MCP 설정을 불러오는 중이에요…").debug_selector(|| "mcp-loading".into())]
        } else if self.servers.is_empty() && self.load_error.is_none() {
            vec![small("등록된 공통 MCP 서버가 없어요.").debug_selector(|| "mcp-empty".into())]
        } else {
            self.servers.iter().map(|server| self.server_row(server, cx)).collect()
        };
        div()
            .child(
                div().flex().items_center().justify_between().child(settings::heading("공통 MCP 서버", cx).mt_0().mb_0()).child(buttons),
            )
            .child(small(intro).mt(px(4.)).mb(px(10.)))
            .children(self.load_error.as_ref().map(|error| failure(error, cx).debug_selector(|| "mcp-load-error".into())))
            .children(self.action_error.as_ref().map(|error| failure(error, cx).debug_selector(|| "mcp-action-error".into())))
            .children(servers)
            .child(settings::heading("에이전트 지원", cx).mb(px(4.)))
            .child(small("stdio 서버는 모든 에이전트가 지원해요. http 서버는 지원하지 않는 에이전트에서는 빠져요.").mb(px(6.)))
            .when(self.support.is_empty() && !self.loading, |list| list.child(small("설치된 에이전트 정보가 없어요.")))
            .children(self.support.iter().map(|agent| support_row(agent, cx)))
            .child(settings::heading("에이전트 자체 설정", cx).mb(px(4.)))
            .child(small("각 에이전트가 자체 설정 파일에 두고 있는 서버예요. 원래대로 그 에이전트에서만 작동해요.").mb(px(8.)))
            .when(self.own.is_empty() && !self.loading, |list| list.child(small("감지된 에이전트 자체 MCP 설정이 없어요.")))
            .child(self.own_servers(cx))
    }

    fn own_servers(&self, cx: &App) -> Div {
        let t = tokens(cx);
        let groups = mcp_edit::own_groups(&self.own, &self.support).into_iter().enumerate().map(|(at, group)| {
            let sources = group.sources.into_iter().map(|source| {
                let source = div().px(px(6.)).rounded(px(5.)).bg(t.surface).child(source.to_owned());
                source.font_family(MONO_FONT).text_size(text(11.5)).text_color(t.muted)
            });
            let last = group.servers.len() - 1;
            let servers = group.servers.into_iter().enumerate().map(|(at, server)| {
                let row = settings::list_row(cx).child(title(&server.name, &server.kind, &server.summary, cx));
                row.when(at == last, |row| row.border_b_0().pb_0())
            });
            div()
                .debug_selector(move || format!("mcp-own-{at}"))
                .px(px(12.))
                .py(px(10.))
                .border_1()
                .border_color(t.border)
                .rounded(px(10.))
                .bg(t.surface_2)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(div().font_weight(FontWeight::BOLD).child(group.agent))
                        .child(div().flex().flex_wrap().gap(px(6.)).children(sources)),
                )
                .children(servers)
        });
        div().flex().flex_col().gap(px(12.)).children(groups)
    }
}

impl Render for McpPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = match &self.view {
            View::List => self.render_list(cx),
            View::Form(form) => self.render_form(form, window, cx),
            View::Import(import) => self.render_import(import, cx),
        };
        div()
            .track_focus(&self.focus)
            // Room for the focus rings, which the scrolling body would cut off.
            .p(px(3.))
            .capture_action(cx.listener(|this, _: &input::Escape, window, cx| {
                // While composing, Escape is for the input method.
                let composing = window.focused_input(cx).is_some_and(|input| {
                    input.as_input().is_some_and(|input| input.read(cx).is_composing())
                        || input.as_textarea().is_some_and(|input| input.read(cx).is_composing())
                });
                if !composing && this.escape(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                if !this.escape(window, cx) {
                    cx.propagate();
                }
            }))
            // Enter would close the settings, and with them what was typed.
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                if matches!(this.view, View::List) && this.deleting.is_none() {
                    cx.propagate();
                }
            }))
            .child(shown)
    }
}

// ---- parts the views share ----

/// A small button whose id is also its name in tests.
pub(crate) fn button(id: String) -> Button {
    let selector = id.clone();
    Button::new(SharedString::from(id)).debug_selector(move || selector.clone()).small()
}

pub(crate) fn failure(text: &str, cx: &App) -> Div {
    div().py(px(4.)).text_size(crate::theme::text(12.5)).text_color(tokens(cx).danger).child(text.to_owned())
}

/// A server's name, type, and command line or address.
pub(crate) fn title(name: &str, kind: &str, summary: &str, cx: &App) -> Div {
    let t = tokens(cx);
    let kind = div().px(px(6.)).rounded_full().bg(t.surface_3).text_color(t.text_2).child(kind.to_owned());
    div()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .child(div().font_weight(FontWeight::MEDIUM).child(name.to_owned()))
                .child(kind.font_family(MONO_FONT).text_size(text(11.))),
        )
        .when(!summary.is_empty(), |text| {
            text.child(settings::note(summary.to_owned(), cx).font_family(MONO_FONT).truncate())
        })
}

pub(crate) fn failed_check(error: String) -> McpCheckResult {
    McpCheckResult { error: Some(error), ..McpCheckResult::default() }
}

/// How a check went, with the server's tools to unfold.
pub(crate) fn check_banner(
    name: &str,
    result: &McpCheckResult,
    expanded: bool,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let selector = format!("mcp-{}-{name}", if result.ok { "connected" } else { "failed" });
    let banner = div()
        .debug_selector(move || selector.clone())
        .px(px(10.))
        .py(px(6.))
        .border_1()
        .border_color(t.border)
        .rounded(px(8.))
        .bg(t.surface_2)
        .text_size(text(12.5));
    if !result.ok {
        let error = result.error.as_deref().filter(|error| !error.is_empty()).unwrap_or("연결을 확인하지 못했어요.");
        return banner.text_color(t.danger).child(error.to_owned());
    }
    let more = (!result.tools.is_empty()).then(|| {
        button(format!("mcp-tools-{name}"))
            .ghost()
            .icon(Icon::new(if expanded { IconName::ChevronDown } else { IconName::ChevronRight }))
            .label(if expanded { "도구 목록 접기" } else { "도구 목록 보기" })
            .aria_expanded(expanded)
            .on_click(toggle)
    });
    let tools = result.tools.iter().map(|tool| {
        div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap(px(6.))
            .child(div().font_family(MONO_FONT).text_size(text(12.)).child(tool.name.clone()))
            .children(tool.description.clone().map(|text| settings::note(text, cx).min_w_0()))
    });
    let selector = format!("mcp-tool-list-{name}");
    banner
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_color(t.text_2)
                .child(Icon::new(IconName::Check).size(px(13.)).text_color(t.ok))
                .child(div().flex_1().child(mcp_edit::check_summary(result)))
                .children(more),
        )
        .when(expanded && !result.tools.is_empty(), |banner| {
            let list = div().debug_selector(move || selector.clone()).flex().flex_col().gap(px(4.));
            banner.child(list.mt(px(6.)).pt(px(6.)).border_t_1().border_color(t.border).children(tools))
        })
}

fn support_row(agent: &McpAgentSupport, cx: &App) -> Div {
    let t = tokens(cx);
    let cell = |kind: &'static str, supported: Option<bool>| {
        let answer = match supported {
            Some(true) => div().text_color(t.ok).font_weight(FontWeight::SEMIBOLD).child("✓"),
            Some(false) => div().text_color(t.danger).child("✗"),
            None => div().text_color(t.muted).child("아직 모름 (한 번 실행되면 알 수 있어요)"),
        };
        div().flex().items_center().gap(px(5.)).child(div().text_color(t.muted).child(kind)).child(answer)
    };
    let selector = format!("mcp-support-{}", agent.agent_id);
    settings::list_row(cx).debug_selector(move || selector.clone()).child(div().flex_1().child(agent.agent_name.clone())).child(
        div().flex().gap(px(12.)).text_size(text(12.5)).child(cell("stdio", Some(true))).child(cell("http", agent.http)),
    )
}

/// Choices next to each other, of which one is in use (`.segmented`).
pub(crate) fn segments<T: Copy + PartialEq + 'static>(
    id: &'static str,
    choices: &[(T, &'static str)],
    current: T,
    pick: fn(&mut McpPanel, T, &mut Window, &mut Context<McpPanel>),
    cx: &Context<McpPanel>,
) -> Div {
    let t = tokens(cx);
    let choices = choices.iter().map(|&(value, label)| {
        let active = value == current;
        let name = format!("{id}-{label}");
        let selector = name.clone();
        div()
            .id(SharedString::from(name))
            .debug_selector(move || selector.clone())
            .tab_index(0)
            .aria_label(label)
            .aria_selected(active)
            .px(px(12.))
            .py(px(4.))
            .rounded(px(7.))
            .text_size(text(12.5))
            .text_color(if active { t.text } else { t.muted })
            .when(active, |choice| choice.bg(t.surface).shadow_xs())
            .focus_visible(|choice| choice.text_color(t.accent))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| pick(this, value, window, cx)))
            .child(label)
    });
    div().flex().gap(px(2.)).p(px(2.)).rounded(px(9.)).bg(t.surface_2).children(choices)
}

// ---- demo ----

fn demo_servers() -> Vec<McpServerConfig> {
    let args = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect();
    let server = |name: &str, enabled, transport| McpServerConfig { name: name.into(), enabled, transport };
    let command = |args, env| McpTransport::Stdio { command: "npx".into(), args, env };
    let token = McpEnvVar { name: "API_TOKEN".into(), value: "demo".into() };
    vec![
        server("filesystem", true, command(args(&["-y", "@modelcontextprotocol/server-filesystem", "/예시"]), Vec::new())),
        server("docs", true, McpTransport::Http { url: "https://docs.example.com/mcp".into(), headers: Vec::new() }),
        server("tickets", false, command(args(&["-y", "tickets-mcp"]), vec![token])),
    ]
}

fn demo_support() -> Vec<McpAgentSupport> {
    let agent = |id: &str, name: &str, http| McpAgentSupport { agent_id: id.into(), agent_name: name.into(), http };
    vec![agent("claude", "Claude", Some(true)), agent("codex", "Codex", None)]
}

#[cfg(test)]
#[path = "settings_mcp_tests.rs"]
mod tests;
