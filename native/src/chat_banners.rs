//! Banners drawn above the composer: lead usage limit, unmerged work, and other work in folder.

use std::time::{SystemTime, UNIX_EPOCH};

use baton_model::{
    AccountLimit, AgentInfo, AppState, ApplyOutcome, Changes, DEFAULT_PROFILE, UnmergedPatch,
    account_key, account_limit, handoff, installed_agents,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    h_flex, v_flex,
};

use crate::{
    store::{Store, StoreEvent},
    theme::tokens,
};

const MAX_OTHER_WORK_CHIPS: usize = 3;

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChatBannerEvent {
    Handoff { key: String, to_agent: String },
    DismissLimit { key: String },
    OpenSession { key: String },
    ApplyUnmerged { folder: String, file: String },
    DeleteUnmerged { folder: String, file: String },
}

#[cfg(test)]
impl EventEmitter<ChatBannerEvent> for ChatBanners {}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Timezone-free reset countdown (`native/Cargo.toml` has no direct date/time crate).
pub(crate) fn fmt_reset_remaining(resets_at_ms: u64, now_ms: u64) -> String {
    let total_secs = resets_at_ms.saturating_sub(now_ms) / 1000;
    if total_secs < 60 {
        return "곧 초기화".to_owned();
    }
    let total_mins = total_secs / 60;
    let days = total_mins / (24 * 60);
    let hours = (total_mins / 60) % 24;
    let mins = total_mins % 60;
    if days > 0 && hours > 0 {
        format!("{days}일 {hours}시간 뒤 초기화")
    } else if days > 0 {
        format!("{days}일 뒤 초기화")
    } else if hours > 0 && mins > 0 {
        format!("{hours}시간 {mins}분 뒤 초기화")
    } else if hours > 0 {
        format!("{hours}시간 뒤 초기화")
    } else {
        format!("{mins}분 뒤 초기화")
    }
}

pub(crate) fn fmt_age(modified_ms: u64, now_ms: u64) -> String {
    let diff_secs = now_ms.saturating_sub(modified_ms) / 1000;
    if diff_secs < 60 {
        "방금 전".to_owned()
    } else if diff_secs < 3600 {
        format!("{}분 전", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{}시간 전", diff_secs / 3600)
    } else {
        format!("{}일 전", diff_secs / 86_400)
    }
}

pub(crate) fn format_apply_result(file: &str, result: Result<ApplyOutcome, String>) -> String {
    match result {
        Ok(r) if r.applied => format!("{file}: {}", r.message),
        Ok(r) if !r.conflicts.is_empty() => {
            format!(
                "{file}: {} 파일에 충돌 표시가 남아 있어요. 직접 해결해 주세요.",
                r.conflicts.join(", ")
            )
        }
        Ok(r) => format!("{file}: 적용하지 못했어요. {}", r.message),
        Err(e) => format!("{file}: {e}"),
    }
}

pub(crate) fn handoff_candidates<'a>(
    state: &'a AppState,
    session_agent_id: &str,
    now_ms: u64,
) -> Vec<&'a AgentInfo> {
    installed_agents(&state.agents)
        .into_iter()
        .filter(|a| {
            a.id != session_agent_id
                && account_limit(
                    state
                        .account_usage
                        .get(&account_key(&a.id, DEFAULT_PROFILE)),
                    now_ms,
                )
                .is_none()
        })
        .collect()
}

pub(crate) fn should_redraw(changes: &Changes) -> bool {
    changes.account_usage_changed
        || changes.agents_changed
        || changes.workspaces_changed
        || changes.session_list_changed
        || changes.active_changed
        || changes.sessions.values().any(|c| c.meta)
}

fn work_signature(items: &[(String, String)]) -> String {
    let mut keys: Vec<&str> = items.iter().map(|(k, _)| k.as_str()).collect();
    keys.sort_unstable();
    keys.join("|")
}

fn agent_name(state: &AppState, id: &str) -> String {
    state
        .agents
        .iter()
        .find(|a| a.id == id)
        .map_or_else(|| id.to_owned(), |a| a.name.clone())
}

pub struct ChatBanners {
    store: Entity<Store>,
    key: String,
    connecting: bool,
    folder: Option<String>,
    patches: Vec<UnmergedPatch>,
    unmerged_open: bool,
    unmerged_result: Option<String>,
    unmerged_seq: u64,
    busy_patch: Option<String>,
    dismissed_work: Option<String>,
    _subscriptions: [Subscription; 3],
}

impl ChatBanners {
    pub fn new(
        store: Entity<Store>,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let folder = Self::folder_for(&store.read(cx).state, &key);
        let connecting = store.read(cx).connecting.is_some();
        let store_sub = cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, _, cx| {
            let StoreEvent::Changed(changes) = event;
            if should_redraw(changes) {
                this.sync_folder(cx);
                cx.notify();
            }
        });
        let connecting_sub = cx.observe(&store, |this, store, cx| {
            let next = store.read(cx).connecting.is_some();
            if next != this.connecting {
                this.connecting = next;
                cx.notify();
            }
        });
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.refresh_unmerged(cx);
            }
        });
        let mut this = Self {
            store,
            key,
            connecting,
            folder,
            patches: Vec::new(),
            unmerged_open: false,
            unmerged_result: None,
            unmerged_seq: 0,
            busy_patch: None,
            dismissed_work: None,
            _subscriptions: [store_sub, connecting_sub, activation_sub],
        };
        this.refresh_unmerged(cx);
        this
    }

    fn folder_for(state: &AppState, key: &str) -> Option<String> {
        state
            .session(key)
            .filter(|s| s.parent.is_none())
            .map(|s| s.cwd.clone())
    }

    fn sync_folder(&mut self, cx: &mut Context<Self>) {
        let next = Self::folder_for(&self.store.read(cx).state, &self.key);
        if next != self.folder {
            self.folder = next;
            self.patches.clear();
            self.unmerged_result = None;
            self.unmerged_open = false;
            self.busy_patch = None;
            self.refresh_unmerged(cx);
        }
    }

    fn refresh_unmerged(&mut self, cx: &mut Context<Self>) {
        self.unmerged_seq += 1;
        let seq = self.unmerged_seq;
        let Some(folder) = self.folder.clone() else {
            if !self.patches.is_empty() {
                self.patches.clear();
                self.unmerged_open = false;
                cx.notify();
            }
            return;
        };
        let Some(reply) = self.store.read(cx).list_unmerged(&folder) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                this.apply_unmerged_reply(&folder, seq, result, cx);
            });
        })
        .detach();
    }

    fn apply_unmerged_reply(
        &mut self,
        folder: &str,
        seq: u64,
        result: Result<Vec<UnmergedPatch>, String>,
        cx: &mut Context<Self>,
    ) {
        if self.folder.as_deref() != Some(folder) || self.unmerged_seq != seq {
            return;
        }
        let next = result.unwrap_or_default();
        if next != self.patches {
            if next.is_empty() {
                self.unmerged_open = false;
            }
            self.patches = next;
            cx.notify();
        }
    }

    fn apply_patch(&mut self, file: String, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else {
            return;
        };
        if self.busy_patch.is_some() {
            return;
        }
        #[cfg(test)]
        cx.emit(ChatBannerEvent::ApplyUnmerged {
            folder: folder.clone(),
            file: file.clone(),
        });
        let Some(reply) = self.store.read(cx).apply_unmerged(&folder, &file) else {
            return;
        };
        self.busy_patch = Some(file.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                if this.folder.as_deref() != Some(folder.as_str()) {
                    return;
                }
                this.busy_patch = None;
                this.unmerged_result = Some(format_apply_result(&file, result));
                this.refresh_unmerged(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_delete_patch(&self, file: String, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let view = view.clone();
                let file_for_ok = file.clone();
                dialog
                    .centered()
                    .title("병합하지 않은 작업 삭제")
                    .description(format!(
                        "'{file}'을(를) 삭제할까요? 이 작업 내용은 되돌릴 수 없어요."
                    ))
                    .confirm()
                    .ok_text("삭제")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("취소")
                    .on_ok(move |_, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.delete_patch(file_for_ok.clone(), cx);
                        });
                        true
                    })
            });
        });
    }

    fn delete_patch(&mut self, file: String, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else {
            return;
        };
        #[cfg(test)]
        cx.emit(ChatBannerEvent::DeleteUnmerged {
            folder: folder.clone(),
            file: file.clone(),
        });
        let Some(reply) = self.store.read(cx).delete_unmerged(&folder, &file) else {
            return;
        };
        self.busy_patch = Some(file.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                if this.folder.as_deref() != Some(folder.as_str()) {
                    return;
                }
                this.busy_patch = None;
                this.unmerged_result = match result {
                    Ok(()) => None,
                    Err(e) => Some(format!("{file}: {e}")),
                };
                this.refresh_unmerged(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn handoff(&mut self, to_agent: String, cx: &mut Context<Self>) {
        #[cfg(test)]
        cx.emit(ChatBannerEvent::Handoff {
            key: self.key.clone(),
            to_agent: to_agent.clone(),
        });
        self.store
            .update(cx, |store, cx| store.handoff(&self.key, &to_agent, cx));
    }

    fn dismiss_limit(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        cx.emit(ChatBannerEvent::DismissLimit {
            key: self.key.clone(),
        });
        self.store
            .update(cx, |store, cx| store.dismiss_limit(&self.key, cx));
    }

    fn open_session(&mut self, key: String, cx: &mut Context<Self>) {
        #[cfg(test)]
        cx.emit(ChatBannerEvent::OpenSession { key: key.clone() });
        self.store.update(cx, |store, cx| store.activate(key, cx));
    }

    fn render_limit(
        &self,
        limit: AccountLimit,
        agent_name: String,
        candidates: Vec<(String, String)>,
        connecting: bool,
        now: u64,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let heading = match limit.resets_at {
            Some(at) => format!(
                "총괄({agent_name})이 사용량 한도에 걸렸어요 · {}",
                fmt_reset_remaining(at, now)
            ),
            None => format!("총괄({agent_name})이 사용량 한도에 걸렸어요"),
        };
        let mut actions = h_flex().flex_wrap().gap_1p5();
        for (i, (id, name)) in candidates.into_iter().enumerate() {
            actions = actions.child(
                Button::new(("handoff", i))
                    .primary()
                    .small()
                    .disabled(connecting)
                    .label(format!("{name}로 이어서 하기"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.handoff(id.clone(), cx);
                    })),
            );
        }
        actions = actions.child(
            Button::new("dismiss-limit")
                .small()
                .label("닫기")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.dismiss_limit(cx);
                })),
        );

        h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2p5()
            .px(px(14.))
            .py(px(10.))
            .rounded(px(12.))
            .border_1()
            .border_color(t.warn)
            .bg(cx.theme().popover)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(heading))
                    .child(
                        div().text_xs().text_color(t.muted).child(
                            "지금까지 대화를 정리해서 다른 에이전트에게 넘길 수 있어요. 정리한 내용만 넘어가서 세세한 맥락은 빠질 수 있어요.",
                        ),
                    ),
            )
            .child(actions)
    }

    fn render_unmerged(&self, now: u64, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let count = self.patches.len();
        let has_patches = count > 0;
        let open = self.unmerged_open;

        let header = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_2p5()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("병합하지 않은 작업 {count}개가 남아 있어요")),
                    )
                    .children(self.unmerged_result.clone().map(|res| {
                        div().text_xs().text_color(t.muted).child(res)
                    })),
            )
            .child(if has_patches {
                Button::new("toggle-unmerged")
                    .small()
                    .label(if open { "접기" } else { "펼치기" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.unmerged_open = !this.unmerged_open;
                        cx.notify();
                    }))
            } else {
                Button::new("clear-unmerged-result")
                    .ghost()
                    .small()
                    .label("닫기")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.unmerged_result = None;
                        cx.notify();
                    }))
            });

        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .gap_2p5()
            .px(px(14.))
            .py(px(10.))
            .rounded(px(12.))
            .border_1()
            .border_color(t.warn)
            .bg(cx.theme().popover)
            .child(header);

        if open {
            for (i, patch) in self.patches.iter().enumerate() {
                let file = patch.file.clone();
                let file_for_apply = file.clone();
                let file_for_delete = file.clone();
                let busy = self.busy_patch.as_deref() == Some(file.as_str());
                let meta = if patch.modified > 0 {
                    format!("파일 {}개 · {}", patch.files.len(), fmt_age(patch.modified, now))
                } else {
                    format!("파일 {}개", patch.files.len())
                };
                let tip = patch.files.join("\n");
                let mut name_el = div()
                    .id(("unmerged-file", i))
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(file.clone());
                if !tip.is_empty() {
                    name_el = name_el.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    });
                }
                card = card.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2p5()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(name_el)
                                .child(div().text_xs().text_color(t.muted).child(meta)),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1p5()
                                .child(
                                    Button::new(("apply-unmerged", i))
                                        .primary()
                                        .small()
                                        .disabled(busy)
                                        .label("적용")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.apply_patch(file_for_apply.clone(), cx);
                                        })),
                                )
                                .child(
                                    Button::new(("delete-unmerged", i))
                                        .small()
                                        .disabled(busy)
                                        .label("삭제")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.confirm_delete_patch(
                                                file_for_delete.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                );
            }
        }
        card
    }

    fn render_other_work(
        &self,
        items: Vec<(String, String)>,
        sig: String,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let mut body = h_flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .child("같은 폴더에서 다른 대화가 작업 중이에요 · 같은 파일을 고치면 서로 덮어쓸 수 있어요");

        for (i, (key, title)) in items.iter().take(MAX_OTHER_WORK_CHIPS).enumerate() {
            let label = if title.is_empty() {
                "새 대화".to_owned()
            } else {
                title.clone()
            };
            let key = key.clone();
            body = body.child(
                Button::new(("other-work", i))
                    .xsmall()
                    .outline()
                    .max_w(px(160.))
                    .label(label.clone())
                    .tooltip(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_session(key.clone(), cx);
                    })),
            );
        }
        if items.len() > MAX_OTHER_WORK_CHIPS {
            body = body.child(
                div()
                    .text_color(t.muted)
                    .child(format!("외 {}개", items.len() - MAX_OTHER_WORK_CHIPS)),
            );
        }

        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_2p5()
            .py_1p5()
            .rounded(px(12.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface_2)
            .text_xs()
            .text_color(t.text_2)
            .child(
                Icon::new(IconName::TriangleAlert)
                    .size(px(14.))
                    .flex_none()
                    .text_color(t.warn),
            )
            .child(body)
            .child(
                Button::new("dismiss-other-work")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip("닫기")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dismissed_work = Some(sig.clone());
                        cx.notify();
                    })),
            )
    }
}

impl Render for ChatBanners {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let (limit_info, other_work) = {
            let store = self.store.read(cx);
            let Some(session) = store.state.session(&self.key) else {
                return Empty.into_any_element();
            };
            let limit = handoff::lead_limit(&store.state, session, now);
            let limit_info = limit.map(|l| {
                let name = agent_name(&store.state, &session.agent_id);
                let candidates = handoff_candidates(&store.state, &session.agent_id, now)
                    .into_iter()
                    .map(|a| (a.id.clone(), a.name.clone()))
                    .collect::<Vec<_>>();
                (l, name, candidates, store.connecting.is_some())
            });

            let other = if session.parent.is_none() {
                let list: Vec<(String, String)> = handoff::other_work_in_folder(&store.state, session)
                    .into_iter()
                    .map(|s| (s.key.clone(), s.title.clone()))
                    .collect();
                list
            } else {
                Vec::new()
            };
            (limit_info, other)
        };

        let show_unmerged =
            self.folder.is_some() && (!self.patches.is_empty() || self.unmerged_result.is_some());
        let work_sig = (!other_work.is_empty()).then(|| work_signature(&other_work));
        let show_other_work = work_sig
            .as_deref()
            .is_some_and(|sig| self.dismissed_work.as_deref() != Some(sig));

        if limit_info.is_none() && !show_unmerged && !show_other_work {
            return Empty.into_any_element();
        }

        let mut stack = v_flex().w_full().min_w_0().gap_2();
        if let Some((limit, name, candidates, connecting)) = limit_info {
            stack = stack.child(self.render_limit(limit, name, candidates, connecting, now, cx));
        }
        if show_unmerged {
            stack = stack.child(self.render_unmerged(now, cx));
        }
        if show_other_work && let Some(sig) = work_sig {
            stack = stack.child(self.render_other_work(other_work, sig, cx));
        }
        stack.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baton_model::{
        AccountUsage, Action, ItemChange, Launch, Lead, QuotaEntry, QuotaStatus, Session, SessionChange,
        SessionLimit,
    };
    use gpui_component::Root;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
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

    fn make_state() -> AppState {
        let mut state = AppState::new();
        state.agents = vec![
            agent("claude", "Claude Code", true),
            agent("codex", "Codex", true),
            agent("gemini", "Gemini", true),
            agent("missing", "Missing", false),
        ];
        state.apply(Action::SessionCreated {
            lead: Some(Lead {
                team_id: "auto".to_owned(),
            }),
            agent_id: "claude".to_owned(),
            session_id: "s1".to_owned(),
            cwd: "/work".to_owned(),
            title: "총괄".to_owned(),
            launch: Launch::new(),
            config_options: Vec::new(),
            modes: None,
        });
        state
    }

    struct SizedHost {
        size: Size<Pixels>,
        child: Entity<ChatBanners>,
    }

    impl Render for SizedHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(self.size.width)
                .h(self.size.height)
                .child(self.child.clone())
        }
    }

    type Events = Rc<RefCell<Vec<ChatBannerEvent>>>;

    fn open<'a>(
        state: AppState,
        key: &str,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Store>, Entity<ChatBanners>, Events, &'a mut VisualTestContext) {
        cx.update(gpui_component::init);
        let events = Rc::new(RefCell::new(Vec::new()));
        let events_sub = events.clone();
        let mut store_out = None;
        let mut view_out = None;
        let key_owned = key.to_owned();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let store = cx.new(|_| Store::offline(state));
            let view = cx.new(|cx| ChatBanners::new(store.clone(), key_owned, window, cx));
            cx.subscribe(&view, move |_, _, ev: &ChatBannerEvent, _| {
                events_sub.borrow_mut().push(ev.clone());
            })
            .detach();
            store_out = Some(store);
            view_out = Some(view.clone());
            let host = cx.new(|_| SizedHost {
                size: size(px(640.), px(400.)),
                child: view,
            });
            Root::new(host, window, cx)
        });
        (store_out.unwrap(), view_out.unwrap(), events, cx)
    }

    #[test]
    fn formats_remaining_reset_time_and_age() {
        let now = 1_000_000_000;
        assert_eq!(fmt_reset_remaining(now, now), "곧 초기화");
        assert_eq!(fmt_reset_remaining(now + 45_000, now), "곧 초기화");
        assert_eq!(fmt_reset_remaining(now + 15 * 60_000, now), "15분 뒤 초기화");
        assert_eq!(fmt_reset_remaining(now + 2 * 3_600_000, now), "2시간 뒤 초기화");
        assert_eq!(
            fmt_reset_remaining(now + (2 * 60 + 10) * 60_000, now),
            "2시간 10분 뒤 초기화"
        );
        assert_eq!(
            fmt_reset_remaining(now + 24 * 3_600_000, now),
            "1일 뒤 초기화"
        );
        assert_eq!(
            fmt_reset_remaining(now + (2 * 24 + 5) * 3_600_000, now),
            "2일 5시간 뒤 초기화"
        );

        assert_eq!(fmt_age(now - 30_000, now), "방금 전");
        assert_eq!(fmt_age(now - 10 * 60_000, now), "10분 전");
        assert_eq!(fmt_age(now - 3 * 3_600_000, now), "3시간 전");
        assert_eq!(fmt_age(now - 2 * 86_400_000, now), "2일 전");
    }

    #[test]
    fn formats_apply_unmerged_outcomes() {
        assert_eq!(
            format_apply_result(
                "a.patch",
                Ok(ApplyOutcome {
                    applied: true,
                    conflicts: vec![],
                    message: "적용했어요".to_owned(),
                })
            ),
            "a.patch: 적용했어요"
        );
        assert_eq!(
            format_apply_result(
                "b.patch",
                Ok(ApplyOutcome {
                    applied: false,
                    conflicts: vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()],
                    message: String::new(),
                })
            ),
            "b.patch: src/a.rs, src/b.rs 파일에 충돌 표시가 남아 있어요. 직접 해결해 주세요."
        );
        assert_eq!(
            format_apply_result(
                "c.patch",
                Ok(ApplyOutcome {
                    applied: false,
                    conflicts: vec![],
                    message: "git 오류".to_owned(),
                })
            ),
            "c.patch: 적용하지 못했어요. git 오류"
        );
        assert_eq!(
            format_apply_result("d.patch", Err("실패".to_owned())),
            "d.patch: 실패"
        );
    }

    #[test]
    fn filters_handoff_candidates_by_installed_and_limit() {
        let mut state = make_state();
        let now = 10_000;
        let mut entries = BTreeMap::new();
        entries.insert(
            "w".to_owned(),
            QuotaEntry {
                id: "w".to_owned(),
                label: "5h".to_owned(),
                status: QuotaStatus::Limited,
                utilization: Some(100.0),
                resets_at: Some(now + 60_000),
                detail: None,
            },
        );
        state.account_usage.insert(
            account_key("codex", DEFAULT_PROFILE),
            AccountUsage {
                entries,
                updated_at: now,
            },
        );

        let ids: Vec<&str> = handoff_candidates(&state, "claude", now)
            .into_iter()
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(ids, vec!["gemini"]);
    }

    #[test]
    fn redraws_only_for_relevant_changes_and_never_streamed_chunks() {
        let mut chunk = Changes::default();
        chunk.sessions.insert(
            "claude:s1".to_owned(),
            SessionChange {
                meta: false,
                items: ItemChange::One(0),
            },
        );
        assert!(!should_redraw(&chunk));

        let mut other_meta = Changes::default();
        other_meta.sessions.insert(
            "codex:s2".to_owned(),
            SessionChange {
                meta: true,
                items: ItemChange::None,
            },
        );
        assert!(should_redraw(&other_meta));
        assert!(should_redraw(&Changes {
            account_usage_changed: true,
            ..Default::default()
        }));
        assert!(should_redraw(&Changes {
            workspaces_changed: true,
            ..Default::default()
        }));
    }

    #[gpui::test]
    fn renders_banners_handles_actions_and_ignores_stale_folder_replies(cx: &mut TestAppContext) {
        let mut state = make_state();
        state.sessions[0].draft = false;
        state.sessions[0].limited = Some(SessionLimit { resets_at: Some(now_ms() + 2 * 3_600_000), dismissed: false });
        for id in 2..6 {
            state.sessions.push(Session {
                key: format!("codex:{id}"),
                cwd: "/work".to_owned(),
                busy: true,
                ..Session::default()
            });
        }
        let (store, view, events, cx) = open(state, "claude:s1", cx);

        let patch = |name: &str| UnmergedPatch {
            file: name.to_owned(),
            modified: now_ms().saturating_sub(120_000),
            files: vec!["src/main.rs".to_owned()],
        };

        // Populate all three banners and render them cleanly at 640px.
        view.update(cx, |v, cx| {
            let seq = v.unmerged_seq;
            v.apply_unmerged_reply("/work", seq, Ok(vec![patch("one.patch")]), cx);
            v.unmerged_open = true;
            cx.notify();
        });
        cx.run_until_parked();

        // Stale folder and stale seq replies must be ignored.
        view.update(cx, |v, cx| {
            let seq = v.unmerged_seq;
            v.apply_unmerged_reply("/other", seq, Ok(vec![patch("wrong-folder.patch")]), cx);
            v.apply_unmerged_reply("/work", seq.saturating_sub(1), Ok(vec![]), cx);
            assert_eq!(v.patches.len(), 1);
            assert_eq!(v.patches[0].file, "one.patch");
        });

        // Toggle connecting state through the store observer.
        store.update(cx, |store, cx| {
            store.connecting = Some("codex".to_owned());
            cx.notify();
        });
        cx.run_until_parked();
        view.read_with(cx, |v, _| assert!(v.connecting));

        // Exercise action seams.
        view.update(cx, |v, cx| {
            v.handoff("codex".to_owned(), cx);
            v.dismiss_limit(cx);
            v.open_session("codex:2".to_owned(), cx);
            v.apply_patch("one.patch".to_owned(), cx);
            v.delete_patch("one.patch".to_owned(), cx);
        });
        assert_eq!(
            *events.borrow(),
            vec![
                ChatBannerEvent::Handoff {
                    key: "claude:s1".to_owned(),
                    to_agent: "codex".to_owned(),
                },
                ChatBannerEvent::DismissLimit {
                    key: "claude:s1".to_owned(),
                },
                ChatBannerEvent::OpenSession {
                    key: "codex:2".to_owned(),
                },
                ChatBannerEvent::ApplyUnmerged {
                    folder: "/work".to_owned(),
                    file: "one.patch".to_owned(),
                },
                ChatBannerEvent::DeleteUnmerged {
                    folder: "/work".to_owned(),
                    file: "one.patch".to_owned(),
                },
            ]
        );
    }
}
