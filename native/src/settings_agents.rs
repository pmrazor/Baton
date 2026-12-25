//! Installing agents, whether they run, their adapters and config file: a tab of the settings.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use baton_bridge::{AdapterCheck, Admin, AgentCliInfo};
use baton_model::{AgentInfo, AgentStatus};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
};
use gpui_kit_assets::IconName;

use crate::{
    settings,
    shell_frame::Frame,
    shell_menu::tip,
    store::StoreEvent,
    store_api::Reply,
    theme::{MONO_FONT, Tokens, text, tokens},
};

const NODE_PROGRAMS: &[&str] = &["node", "npm", "npx"];
const NODE_DOWNLOAD_URL: &str = "https://nodejs.org/en/download";
const ADAPTER_UPDATED_TEXT: &str = "업데이트했어요. Baton을 다시 시작하면 적용돼요.";
const COPY_RESET_DELAY: Duration = Duration::from_millis(1200);

/// What the panel needs from the backend; faked in its tests.
pub trait AgentsApi {
    fn refresh_agents(&self) -> Reply<Result<(), String>>;
    fn install_agent(&self, agent_id: String) -> Reply<Result<(), String>>;
    fn stop_agent(&self, agent_id: String) -> Reply<Result<(), String>>;
    fn config_path(&self) -> String;
    fn agent_cli_info(&self, agent_id: String) -> Reply<Result<AgentCliInfo, String>>;
    fn set_agent_use_system_cli(&self, agent_id: String, enabled: bool) -> Reply<Result<(), String>>;
    fn adapter_info(&self, agent_id: String) -> Reply<Result<Option<(String, String)>, String>>;
    fn adapter_check(&self, agent_id: String) -> Reply<Result<AdapterCheck, String>>;
    fn adapter_update(&self, agent_id: String, version: String) -> Reply<Result<(), String>>;
}

impl AgentsApi for Admin {
    fn refresh_agents(&self) -> Reply<Result<(), String>> {
        let reply = Admin::refresh_agents(self);
        Box::pin(async move { reply.await.map(drop) })
    }

    fn install_agent(&self, agent_id: String) -> Reply<Result<(), String>> {
        Box::pin(Admin::install_agent(self, agent_id))
    }

    fn stop_agent(&self, agent_id: String) -> Reply<Result<(), String>> {
        Box::pin(Admin::stop_agent(self, agent_id))
    }

    fn config_path(&self) -> String {
        Admin::agents_config_path(self)
    }

    fn agent_cli_info(&self, agent_id: String) -> Reply<Result<AgentCliInfo, String>> {
        Box::pin(Admin::agent_cli_info(self, agent_id))
    }

    fn set_agent_use_system_cli(&self, agent_id: String, enabled: bool) -> Reply<Result<(), String>> {
        Box::pin(Admin::set_agent_use_system_cli(self, agent_id, enabled))
    }

    fn adapter_info(&self, agent_id: String) -> Reply<Result<Option<(String, String)>, String>> {
        Box::pin(Admin::adapter_info(self, agent_id))
    }

    fn adapter_check(&self, agent_id: String) -> Reply<Result<AdapterCheck, String>> {
        Box::pin(Admin::adapter_check(self, agent_id))
    }

    fn adapter_update(&self, agent_id: String, version: String) -> Reply<Result<(), String>> {
        Box::pin(Admin::adapter_update(self, agent_id, version))
    }
}

fn status_label(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Idle => "대기",
        AgentStatus::Starting => "시작 중",
        AgentStatus::Ready => "연결됨",
        AgentStatus::Exited => "종료됨",
        AgentStatus::Error => "오류",
    }
}

fn adapter_status_text(check: &AdapterCheck) -> String {
    match &check.latest {
        None => "확인하지 못했어요".to_owned(),
        Some(latest) if check.newer => format!("새 버전 {latest}이 있어요"),
        Some(_) => "최신 버전이에요".to_owned(),
    }
}

fn cli_summary_text(info: &AgentCliInfo, changed: bool) -> String {
    if !changed && info.using_system && let Some(path) = &info.path {
        let ver = info.version.as_deref().unwrap_or("");
        return format!("설치된 Claude Code {ver} · {path}").replace("  ", " ");
    }
    "Baton에 포함된 버전을 써요".to_owned()
}

fn is_web_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

#[derive(Default)]
struct AdapterRowState {
    busy: bool,
    check: Option<AdapterCheck>,
    updated: bool,
    error: Option<String>,
    task: Option<Task<()>>,
}

pub struct AgentsPanel {
    frame: Entity<Frame>,
    /// `None` in the demo.
    api: Option<Rc<dyn AgentsApi>>,
    refreshing: bool,
    install_error: Option<String>,
    installing: HashSet<String>,
    stopping: HashSet<String>,
    cli_requested: bool,
    cli_info: Option<AgentCliInfo>,
    cli_enabled: bool,
    cli_changed: bool,
    cli_error: Option<String>,
    cli_load_task: Option<Task<()>>,
    cli_save_task: Option<Task<()>>,
    adapter_requested: HashSet<String>,
    adapter_info_tasks: HashMap<String, Task<()>>,
    adapter_pins: BTreeMap<String, (String, String)>,
    adapter_rows: HashMap<String, AdapterRowState>,
    config_path: String,
    copied: bool,
    copy_task: Option<Task<()>>,
    _store_sub: Subscription,
}

impl AgentsPanel {
    pub fn new(frame: Entity<Frame>, api: Option<Rc<dyn AgentsApi>>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let config_path = api.as_ref().map(|api| api.config_path()).unwrap_or_default();
        let store = frame.read(cx).store.clone();
        let _store_sub = cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
            let StoreEvent::Changed(changes) = event;
            if changes.agents_changed {
                this.load_installed_details(cx);
                cx.notify();
            }
        });
        let mut this = Self {
            frame,
            api,
            refreshing: false,
            install_error: None,
            installing: HashSet::new(),
            stopping: HashSet::new(),
            cli_requested: false,
            cli_info: None,
            cli_enabled: true,
            cli_changed: false,
            cli_error: None,
            cli_load_task: None,
            cli_save_task: None,
            adapter_requested: HashSet::new(),
            adapter_info_tasks: HashMap::new(),
            adapter_pins: BTreeMap::new(),
            adapter_rows: HashMap::new(),
            config_path,
            copied: false,
            copy_task: None,
            _store_sub,
        };
        this.load_installed_details(cx);
        this
    }

    fn load_installed_details(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        let (has_claude, installed_ids): (bool, Vec<String>) = {
            let state = &self.frame.read(cx).store.read(cx).state;
            let has_claude = state.agents.iter().any(|a| a.id == "claude" && a.installed);
            let ids = state.agents.iter().filter(|a| a.installed).map(|a| a.id.clone()).collect();
            (has_claude, ids)
        };
        if has_claude && !self.cli_requested {
            self.cli_requested = true;
            let reply = api.agent_cli_info("claude".into());
            self.cli_load_task = Some(cx.spawn(async move |this, cx| {
                let result = reply.await;
                let _ = this.update(cx, |this, cx| {
                    this.cli_load_task = None;
                    if let Ok(info) = result {
                        this.cli_enabled = info.use_system_cli;
                        this.cli_info = Some(info);
                        cx.notify();
                    }
                });
            }));
        }
        for id in installed_ids {
            if self.adapter_requested.insert(id.clone()) {
                let reply = api.adapter_info(id.clone());
                let key = id.clone();
                let task = cx.spawn(async move |this, cx| {
                    let result = reply.await;
                    let _ = this.update(cx, |this, cx| {
                        this.adapter_info_tasks.remove(&id);
                        if let Ok(Some(pin)) = result {
                            this.adapter_pins.insert(id, pin);
                            cx.notify();
                        }
                    });
                });
                self.adapter_info_tasks.insert(key, task);
            }
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        self.install_error = None;
        cx.notify();
        let reply = api.refresh_agents();
        let store = self.frame.read(cx).store.downgrade();
        // The app reads its list again even if the settings were closed meanwhile.
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            store.update(cx, |store, cx| store.reload_agents(cx)).ok();
            this.update(cx, |this, cx| {
                this.refreshing = false;
                this.install_error = result.err();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn install(&mut self, agent_id: String, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        if !self.installing.insert(agent_id.clone()) {
            return;
        }
        self.install_error = None;
        cx.notify();
        let reply = api.install_agent(agent_id.clone());
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            this.update(cx, |this, cx| {
                this.installing.remove(&agent_id);
                if let Err(error) = result {
                    this.install_error = Some(error);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn stop(&mut self, agent_id: String, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        if !self.stopping.insert(agent_id.clone()) {
            return;
        }
        cx.notify();
        let reply = api.stop_agent(agent_id.clone());
        let store = self.frame.read(cx).store.downgrade();
        cx.spawn(async move |this, cx| {
            // Fails only while the app is quitting.
            let _ = reply.await;
            store.update(cx, |store, cx| store.reload_agents(cx)).ok();
            this.update(cx, |this, cx| {
                this.stopping.remove(&agent_id);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_system_cli(&mut self, next: bool, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        self.cli_enabled = next;
        self.cli_error = None;
        cx.notify();
        let reply = api.set_agent_use_system_cli("claude".into(), next);
        self.cli_save_task = Some(cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                this.cli_save_task = None;
                match result {
                    Ok(()) => this.cli_changed = true,
                    Err(error) => {
                        this.cli_enabled = !next;
                        this.cli_error = Some(error);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn check_adapter(&mut self, agent_id: String, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        let row = self.adapter_rows.entry(agent_id.clone()).or_default();
        if row.busy {
            return;
        }
        row.busy = true;
        row.error = None;
        row.updated = false;
        cx.notify();
        let key = agent_id.clone();
        let reply = api.adapter_check(agent_id.clone());
        let task = cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                let row = this.adapter_rows.entry(agent_id).or_default();
                row.busy = false;
                row.task = None;
                match result {
                    Ok(check) => row.check = Some(check),
                    Err(error) => row.error = Some(error),
                }
                cx.notify();
            });
        });
        self.adapter_rows.entry(key).or_default().task = Some(task);
    }

    fn update_adapter(&mut self, agent_id: String, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        let Some(version) = self
            .adapter_rows
            .get(&agent_id)
            .and_then(|row| row.check.as_ref()?.latest.clone())
        else {
            return;
        };
        let row = self.adapter_rows.entry(agent_id.clone()).or_default();
        if row.busy {
            return;
        }
        row.busy = true;
        row.error = None;
        cx.notify();
        let key = agent_id.clone();
        let next_version = version.clone();
        let reply = api.adapter_update(agent_id.clone(), version);
        let task = cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                let row = this.adapter_rows.entry(agent_id.clone()).or_default();
                row.busy = false;
                row.task = None;
                match result {
                    Ok(()) => {
                        row.updated = true;
                        row.check = None;
                        if let Some((pkg, _)) = this.adapter_pins.get(&agent_id).cloned() {
                            this.adapter_pins.insert(agent_id, (pkg, next_version));
                        }
                    }
                    Err(error) => row.error = Some(error),
                }
                cx.notify();
            });
        });
        self.adapter_rows.entry(key).or_default().task = Some(task);
    }

    fn copy_config_path(&mut self, cx: &mut Context<Self>) {
        if self.config_path.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(self.config_path.clone()));
        self.copied = true;
        cx.notify();
        self.copy_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPY_RESET_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = false;
                this.copy_task = None;
                cx.notify();
            });
        }));
    }

    fn status_dot(color: Rgba) -> Div {
        div().flex_none().size(px(8.)).rounded(px(4.)).bg(color)
    }

    fn install_section(&self, agents: &[AgentInfo], t: &Tokens, cx: &mut Context<Self>) -> Div {
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .mb(px(8.))
            .child(div().text_size(text(13.)).font_weight(FontWeight::MEDIUM).text_color(t.muted).child("에이전트"))
            .child(
                Button::new("agents-refresh")
                    .debug_selector(|| "agents-refresh".into())
                    .small()
                    .icon(IconName::RefreshCw)
                    .label(if self.refreshing { "확인 중…" } else { "다시 확인" })
                    .tooltip("설치한 뒤 눌러 주세요")
                    .loading(self.refreshing)
                    .disabled(self.api.is_none() || self.refreshing)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );
        let rows = agents.iter().map(|agent| {
            let missing = agent.install.as_ref().map_or(&[][..], |i| i.missing.as_slice());
            let needs_node = missing.iter().any(|m| NODE_PROGRAMS.contains(&m.as_str()));
            let subtitle = if agent.installed {
                "설치됨".to_owned()
            } else if needs_node {
                "Node.js가 먼저 필요해요".to_owned()
            } else if !missing.is_empty() {
                format!("먼저 필요한 프로그램: {}", missing.join(", "))
            } else {
                agent
                    .install
                    .as_ref()
                    .map(|i| i.note.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("설치되어 있지 않아요")
                    .to_owned()
            };
            let command = (!agent.installed && missing.is_empty())
                .then(|| agent.install.as_ref()?.command.clone())
                .flatten();
            let actions = (!agent.installed).then(|| agent.install.clone()).flatten().map(|install| {
                let primary = if needs_node {
                    Some(
                        Button::new(SharedString::from(format!("agents-node-{}", agent.id)))
                            .small()
                            .icon(IconName::ExternalLink)
                            .label("Node.js 받기")
                            .on_click(|_, _, cx| cx.open_url(NODE_DOWNLOAD_URL)),
                    )
                } else if install.command.is_some() && missing.is_empty() {
                    let aid = agent.id.clone();
                    let busy = self.installing.contains(&agent.id);
                    let sel = format!("agents-install-{}", agent.id);
                    Some(
                        Button::new(SharedString::from(format!("agents-install-{}", agent.id)))
                            .debug_selector(move || sel.clone())
                            .primary()
                            .small()
                            .icon(Icon::new(IconName::Download))
                            .label("설치")
                            .tooltip("터미널에서 이 명령을 실행해요")
                            .loading(busy)
                            .disabled(self.api.is_none() || busy)
                            .on_click(cx.listener(move |this, _, _, cx| this.install(aid.clone(), cx))),
                    )
                } else {
                    None
                };
                let guide = is_web_url(&install.url).then(|| {
                    let url = install.url.clone();
                    Button::new(SharedString::from(format!("agents-guide-{}", agent.id)))
                        .ghost()
                        .small()
                        .icon(IconName::ExternalLink)
                        .tooltip("설치 안내 페이지")
                        .on_click(move |_, _, cx| cx.open_url(&url))
                });
                div().flex().flex_none().items_center().gap(px(4.)).children(primary).children(guide)
            });
            settings::list_row(cx)
                .child(Self::status_dot(if agent.installed { t.ok } else { t.border }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_color(t.text).truncate().child(agent.name.clone()))
                        .child(div().text_size(text(12.5)).text_color(t.muted).child(subtitle))
                        .children(command.map(|cmd| {
                            div()
                                .mt(px(4.))
                                .px(px(6.))
                                .py(px(3.))
                                .rounded(px(6.))
                                .bg(t.surface_2)
                                .font_family(MONO_FONT)
                                .text_size(text(11.5))
                                .text_color(t.text_2)
                                .child(cmd)
                        })),
                )
                .children(actions)
        });
        div()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex().flex_col().children(rows))
            .child(settings::note("설치는 터미널에서 공식 설치 명령으로 진행돼요. 끝나면 다시 확인을 눌러 주세요.", cx).mt(px(8.)))
            .children(
                self.install_error
                    .clone()
                    .map(|msg| div().mt(px(4.)).text_size(text(12.5)).text_color(t.danger).child(msg)),
            )
    }

    fn running_section(
        &self,
        installed: &[AgentInfo],
        status_map: &BTreeMap<String, baton_model::AgentStatusEntry>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let rows = installed.iter().map(|agent| {
            let entry = status_map.get(&agent.id);
            let status = entry.map(|e| e.status).unwrap_or(if agent.running {
                AgentStatus::Ready
            } else {
                AgentStatus::Idle
            });
            let dot_color = match status {
                AgentStatus::Ready => t.ok,
                AgentStatus::Starting => t.warn,
                AgentStatus::Error => t.danger,
                AgentStatus::Idle | AgentStatus::Exited => t.border,
            };
            let mut detail = status_label(status).to_owned();
            if let Some(msg) = entry.and_then(|e| e.message.as_deref()).filter(|m| !m.is_empty()) {
                detail += &format!(" · {msg}");
            }
            let stop = (status == AgentStatus::Ready).then(|| {
                let aid = agent.id.clone();
                let busy = self.stopping.contains(&agent.id);
                let sel = format!("agents-stop-{}", agent.id);
                Button::new(SharedString::from(format!("agents-stop-{}", agent.id)))
                    .debug_selector(move || sel.clone())
                    .small()
                    .label("중지")
                    .loading(busy)
                    .disabled(self.api.is_none() || busy)
                    .on_click(cx.listener(move |this, _, _, cx| this.stop(aid.clone(), cx)))
            });
            settings::list_row(cx)
                .child(Self::status_dot(dot_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_color(t.text).truncate().child(agent.name.clone()))
                        .child(div().text_size(text(12.5)).text_color(t.muted).truncate().child(detail)),
                )
                .children(stop)
        });
        div()
            .flex()
            .flex_col()
            .child(settings::heading("실행 상태", cx))
            .child(div().flex().flex_col().children(rows))
    }

    fn claude_cli_section(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let info = self.cli_info.as_ref()?;
        let summary = cli_summary_text(info, self.cli_changed);
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(settings::heading("Claude Code 실행 파일", cx))
                .child(
                    Checkbox::new("agents-claude-cli")
                        .debug_selector(|| "agents-claude-cli".into())
                        .checked(self.cli_enabled)
                        .disabled(self.api.is_none() || self.cli_save_task.is_some())
                        .label("설치된 Claude Code 사용 (업데이트를 따라가요)")
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.toggle_system_cli(*checked, cx);
                        })),
                )
                .child(div().text_size(text(12.5)).text_color(t.muted).truncate().child(summary))
                .child(settings::note("바꾼 뒤에는 Baton을 다시 시작해야 적용돼요.", cx))
                .children(self.cli_error.clone().map(|msg| {
                    div()
                        .debug_selector(|| "agents-cli-error".into())
                        .text_size(text(12.5))
                        .text_color(t.danger)
                        .child(msg)
                })),
        )
    }

    fn adapter_section(&self, installed: &[AgentInfo], t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let pinned: Vec<(&AgentInfo, &(String, String))> = installed
            .iter()
            .filter_map(|a| Some((a, self.adapter_pins.get(&a.id)?)))
            .collect();
        if pinned.is_empty() {
            return None;
        }
        let rows = pinned.into_iter().map(|(agent, (pkg, version))| {
            let row = self.adapter_rows.get(&agent.id);
            let busy = row.is_some_and(|r| r.busy);
            let check = row.and_then(|r| r.check.as_ref());
            let updated = row.is_some_and(|r| r.updated);
            let error = row.and_then(|r| r.error.clone());
            let check_label = if busy && check.is_none() { "확인 중…" } else { "업데이트 확인" };
            let (check_aid, update_aid) = (agent.id.clone(), agent.id.clone());
            let (check_sel, update_sel) = (format!("adapter-check-{}", agent.id), format!("adapter-update-{}", agent.id));
            let update_btn = check.filter(|c| c.newer).map(|_| {
                Button::new(SharedString::from(format!("adapter-update-{}", agent.id)))
                    .debug_selector(move || update_sel.clone())
                    .primary()
                    .small()
                    .label("업데이트")
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| this.update_adapter(update_aid.clone(), cx)))
            });
            let updated_note = updated.then(|| {
                let sel = format!("adapter-updated-{}", agent.id);
                settings::note(ADAPTER_UPDATED_TEXT, cx).debug_selector(move || sel.clone())
            });
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .mb(px(8.))
                .child(div().text_size(text(12.5)).truncate().child(format!("{} · {pkg} {version}", agent.name)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            Button::new(SharedString::from(format!("adapter-check-{}", agent.id)))
                                .debug_selector(move || check_sel.clone())
                                .small()
                                .label(check_label)
                                .loading(busy && check.is_none())
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| this.check_adapter(check_aid.clone(), cx))),
                        )
                        .children(check.map(|c| div().text_size(text(12.5)).text_color(t.muted).child(adapter_status_text(c))))
                        .children(update_btn),
                )
                .children(updated_note)
                .children(error.map(|msg| div().text_size(text(12.5)).text_color(t.danger).child(msg)))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .child(settings::heading("연결 패키지", cx))
                .children(rows)
                .child(settings::note("새 버전은 처음 실행할 때 한 번 내려받아서 조금 걸릴 수 있어요.", cx)),
        )
    }

    fn config_section(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let path_text = self.config_path.clone();
        let copy_icon = if self.copied { IconName::Check } else { IconName::Copy };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(settings::heading("에이전트 설정 파일", cx))
            .child(settings::note("실행 명령, 인자, 환경 변수, 세션 기본값을 바꿀 수 있어요. 수정 후 앱을 다시 시작하세요.", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(10.))
                    .pr(px(6.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .bg(t.surface_2)
                    .child(
                        div()
                            .id("agents-config-path")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(MONO_FONT)
                            .text_size(text(12.))
                            .text_color(t.text)
                            .tooltip(tip(path_text.clone()))
                            .child(path_text),
                    )
                    .child(
                        Button::new("agents-copy-path")
                            .debug_selector(|| "agents-copy-path".into())
                            .ghost()
                            .small()
                            .icon(copy_icon)
                            .tooltip("경로 복사")
                            .disabled(self.config_path.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.copy_config_path(cx))),
                    ),
            )
    }
}

impl Render for AgentsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (agents, status_map) = {
            let state = &self.frame.read(cx).store.read(cx).state;
            (state.agents.clone(), state.status.clone())
        };
        let installed: Vec<AgentInfo> = agents.iter().filter(|a| a.installed).cloned().collect();
        div()
            .flex()
            .flex_col()
            .pb(px(4.))
            .child(self.install_section(&agents, &t, cx))
            .child(self.running_section(&installed, &status_map, &t, cx))
            .children(self.claude_cli_section(&t, cx))
            .children(self.adapter_section(&installed, &t, cx))
            .child(self.config_section(&t, cx))
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, prelude::v1::test};

    use baton_model::Action;
    use gpui_component::{Root, WindowExt as _};
    use serde_json::json;

    use super::*;
    use crate::{
        shell_saved::Saved,
        store::tests::{FakeApi, Later, fake, open as open_store},
    };

    /// Calls with their arguments, and the answers still to be given.
    type Calls<A, T> = RefCell<Vec<(A, Later<Result<T, String>>)>>;

    struct FakeAgentsApi {
        config: String,
        refreshes: RefCell<Vec<Later<Result<(), String>>>>,
        installs: Calls<String, ()>,
        stops: Calls<String, ()>,
        cli_infos: RefCell<Vec<Later<Result<AgentCliInfo, String>>>>,
        cli_sets: Calls<(String, bool), ()>,
        adapter_infos: Calls<String, Option<(String, String)>>,
        adapter_checks: Calls<String, AdapterCheck>,
        adapter_updates: Calls<(String, String), ()>,
    }

    impl FakeAgentsApi {
        fn new() -> Self {
            Self {
                config: "/tmp/test/agents.json".into(),
                refreshes: Default::default(),
                installs: Default::default(),
                stops: Default::default(),
                cli_infos: Default::default(),
                cli_sets: Default::default(),
                adapter_infos: Default::default(),
                adapter_checks: Default::default(),
                adapter_updates: Default::default(),
            }
        }
    }

    impl AgentsApi for FakeAgentsApi {
        fn refresh_agents(&self) -> Reply<Result<(), String>> {
            let r = Later::new();
            self.refreshes.borrow_mut().push(r.clone());
            Box::pin(r)
        }
        fn install_agent(&self, agent_id: String) -> Reply<Result<(), String>> {
            let r = Later::new();
            self.installs.borrow_mut().push((agent_id, r.clone()));
            Box::pin(r)
        }
        fn stop_agent(&self, agent_id: String) -> Reply<Result<(), String>> {
            let r = Later::new();
            self.stops.borrow_mut().push((agent_id, r.clone()));
            Box::pin(r)
        }
        fn config_path(&self) -> String {
            self.config.clone()
        }
        fn agent_cli_info(&self, _: String) -> Reply<Result<AgentCliInfo, String>> {
            let r = Later::new();
            self.cli_infos.borrow_mut().push(r.clone());
            Box::pin(r)
        }
        fn set_agent_use_system_cli(&self, agent_id: String, enabled: bool) -> Reply<Result<(), String>> {
            let r = Later::new();
            self.cli_sets.borrow_mut().push(((agent_id, enabled), r.clone()));
            Box::pin(r)
        }
        fn adapter_info(&self, agent_id: String) -> Reply<Result<Option<(String, String)>, String>> {
            let r = Later::new();
            self.adapter_infos.borrow_mut().push((agent_id, r.clone()));
            Box::pin(r)
        }
        fn adapter_check(&self, agent_id: String) -> Reply<Result<AdapterCheck, String>> {
            let r = Later::new();
            self.adapter_checks.borrow_mut().push((agent_id, r.clone()));
            Box::pin(r)
        }
        fn adapter_update(&self, agent_id: String, version: String) -> Reply<Result<(), String>> {
            let r = Later::new();
            self.adapter_updates.borrow_mut().push(((agent_id, version), r.clone()));
            Box::pin(r)
        }
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
        cx.simulate_click(place, Modifiers::default());
        cx.run_until_parked();
    }

    fn setup(
        cx: &mut TestAppContext,
    ) -> (Rc<FakeApi>, Rc<FakeAgentsApi>, Entity<Frame>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store_api = fake();
        *store_api.agents.borrow_mut() = vec![
            serde_json::from_value(json!({ "id": "claude", "name": "Claude Code", "installed": true, "running": true }))
                .unwrap(),
            serde_json::from_value(json!({
                "id": "dsh",
                "name": "DeepSeek",
                "installed": false,
                "install": { "command": "npm i -g dsh", "url": "https://example.com/dsh", "note": "", "missing": [] }
            }))
            .unwrap(),
        ];
        let store = open_store(&store_api, None, cx);
        store.update(cx, |s, cx| {
            s.apply(Action::AgentStatus { agent_id: "claude".into(), status: AgentStatus::Ready, message: None }, cx);
        });
        let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
        let api = Rc::new(FakeAgentsApi::new());
        let (panel_frame, panel_api) = (frame.clone(), api.clone());
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx.update(|window, cx| {
            let panel = cx.new(|cx| AgentsPanel::new(panel_frame, Some(panel_api), window, cx));
            window.open_dialog(cx, move |dialog, _, _| dialog.w(px(640.)).title("설정").child(panel.clone()));
        });
        cx.run_until_parked();
        (store_api, api, frame, cx)
    }

    #[test]
    fn pure_helpers_match_react() {
        assert_eq!(status_label(AgentStatus::Ready), "연결됨");
        assert_eq!(status_label(AgentStatus::Starting), "시작 중");
        assert_eq!(status_label(AgentStatus::Error), "오류");
        let check = |latest: Option<&str>, newer| AdapterCheck {
            package: "pkg".into(),
            current: "1.0.0".into(),
            latest: latest.map(Into::into),
            newer,
        };
        assert_eq!(adapter_status_text(&check(None, false)), "확인하지 못했어요");
        assert_eq!(adapter_status_text(&check(Some("1.2.0"), true)), "새 버전 1.2.0이 있어요");
        assert_eq!(adapter_status_text(&check(Some("1.0.0"), false)), "최신 버전이에요");

        let info = AgentCliInfo {
            path: Some("/usr/bin/claude".into()),
            version: Some("2.0.0".into()),
            using_system: true,
            use_system_cli: true,
        };
        assert_eq!(cli_summary_text(&info, false), "설치된 Claude Code 2.0.0 · /usr/bin/claude");
        assert_eq!(cli_summary_text(&info, true), "Baton에 포함된 버전을 써요");
    }

    #[gpui::test]
    fn refresh_install_stop_cli_adapter_and_copy(cx: &mut TestAppContext) {
        let (store_api, api, frame, cx) = setup(cx);

        // Initial adapter and CLI info resolve.
        api.cli_infos.borrow()[0].give(Ok(AgentCliInfo {
            path: Some("/usr/local/bin/claude".into()),
            version: Some("2.1.0".into()),
            using_system: true,
            use_system_cli: true,
        }));
        api.adapter_infos.borrow()[0].1.give(Ok(Some(("@zed-industries/claude-code-acp".into(), "1.0.0".into()))));
        cx.run_until_parked();

        assert!(cx.debug_bounds("agents-claude-cli").is_some());
        assert!(cx.debug_bounds("adapter-check-claude").is_some());
        assert!(cx.debug_bounds("agents-install-dsh").is_some());
        assert!(cx.debug_bounds("agents-stop-claude").is_some());

        // Install missing agent.
        click("agents-install-dsh", cx);
        click("agents-install-dsh", cx);
        assert_eq!(api.installs.borrow().len(), 1, "one terminal, however often it is clicked");
        assert_eq!(api.installs.borrow()[0].0, "dsh");
        api.installs.borrow()[0].1.give(Ok(()));
        cx.run_until_parked();

        // Refresh reloads agents into store.
        click("agents-refresh", cx);
        assert_eq!(api.refreshes.borrow().len(), 1);
        store_api.agents.borrow_mut()[1].installed = true;
        api.refreshes.borrow()[0].give(Ok(()));
        cx.run_until_parked();
        let store = frame.read_with(cx, |f, _| f.store.clone());
        assert!(store.read_with(cx, |s, _| s.state.agents[1].installed));
        assert!(cx.debug_bounds("agents-install-dsh").is_none());

        // Stop running agent.
        click("agents-stop-claude", cx);
        assert_eq!(api.stops.borrow()[0].0, "claude");
        api.stops.borrow()[0].1.give(Ok(()));
        cx.run_until_parked();

        // Toggle Claude CLI setting; error reverts and displays error message.
        click("agents-claude-cli", cx);
        assert_eq!(api.cli_sets.borrow().len(), 1);
        assert!(!api.cli_sets.borrow()[0].0.1);
        api.cli_sets.borrow()[0].1.give(Err("저장할 수 없어요".into()));
        cx.run_until_parked();
        assert!(cx.debug_bounds("agents-cli-error").is_some());

        // Adapter check -> newer -> update -> restart hint shown.
        click("adapter-check-claude", cx);
        api.adapter_checks.borrow()[0].1.give(Ok(AdapterCheck {
            package: "@zed-industries/claude-code-acp".into(),
            current: "1.0.0".into(),
            latest: Some("1.2.0".into()),
            newer: true,
        }));
        cx.run_until_parked();
        assert!(cx.debug_bounds("adapter-update-claude").is_some());

        click("adapter-update-claude", cx);
        assert_eq!(api.adapter_updates.borrow()[0].0.1, "1.2.0");
        api.adapter_updates.borrow()[0].1.give(Ok(()));
        cx.run_until_parked();
        assert!(cx.debug_bounds("adapter-updated-claude").is_some());
        assert!(cx.debug_bounds("adapter-update-claude").is_none());

        // Copy config path.
        click("agents-copy-path", cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("/tmp/test/agents.json"));

        // The app's list is read again also when the settings were closed meanwhile.
        click("agents-refresh", cx);
        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        store_api.agents.borrow_mut()[1].name = "새 이름".into();
        api.refreshes.borrow()[1].give(Ok(()));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.state.agents[1].name.clone()), "새 이름");
    }
}
