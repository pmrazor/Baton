//! Banners above a conversation (unmerged work, a finished task, a failed reconnect, a lead's usage limit), and
//! [`OtherWork`], the warning right above the message box.

use std::time::{SystemTime, UNIX_EPOCH};

use baton_model::{
    AccountLimit, AgentInfo, AppState, ApplyOutcome, Changes, DEFAULT_PROFILE, UnmergedPatch,
    account_key, account_limit, handoff, installed_agents,
};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    h_flex, v_flex,
};

use crate::{
    shell_menu::{Trigger, tip},
    store::{Store, StoreEvent},
    theme::{text, tokens},
};

const MAX_OTHER_WORK_CHIPS: usize = 3;

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChatBannerEvent {
    Handoff { key: String, to_agent: String },
    DismissLimit { key: String },
    ApplyUnmerged { folder: String, file: String },
    DeleteUnmerged { folder: String, file: String },
}

#[cfg(test)]
impl EventEmitter<ChatBannerEvent> for ChatBanners {}

pub(crate) fn now_ms() -> u64 {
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

    fn render_limit(
        &self,
        limit: AccountLimit,
        agent_name: String,
        candidates: Vec<(String, String)>,
        connecting: bool,
        now: u64,
        cx: &mut Context<Self>,
    ) -> Div {
        let heading = match limit.resets_at {
            Some(at) => format!(
                "총괄({agent_name})이 사용량 한도에 걸렸어요 · {}",
                fmt_reset_remaining(at, now)
            ),
            None => format!("총괄({agent_name})이 사용량 한도에 걸렸어요"),
        };
        let candidates = candidates.into_iter().enumerate().map(|(i, (id, name))| {
            banner_button(("handoff", i))
                .primary()
                .disabled(connecting)
                .label(format!("{name}로 이어서 하기"))
                .on_click(cx.listener(move |this, _, _, cx| this.handoff(id.clone(), cx)))
        });
        let candidates: Vec<_> = candidates.collect();
        let close = banner_button("dismiss-limit")
            .label("닫기")
            .on_click(cx.listener(|this, _, _, cx| this.dismiss_limit(cx)));
        let text = "지금까지 대화를 정리해서 다른 에이전트에게 넘길 수 있어요. 정리한 내용만 넘어가서 세세한 맥락은 빠질 수 있어요.";
        let actions = h_flex().flex_wrap().gap(px(6.)).children(candidates).child(close);
        banner(cx).child(banner_text(heading, text, cx)).child(actions)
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

    /// A finished task: its worktree is gone, so its chat can only be read.
    fn render_archived(&self, cx: &App) -> Div {
        let text = "작업 폴더가 정리돼서 기록만 볼 수 있어요. 이어서 할 일은 총괄 대화에서 새로 맡겨 주세요.";
        banner(cx).border_color(tokens(cx).border).child(banner_text("끝난 작업이에요", text, cx))
    }

    fn render_failed(&self, error: String, cx: &mut Context<Self>) -> Div {
        let retry = banner_button("retry-attach").primary().label("다시 시도").on_click(cx.listener(|this, _, _, cx| {
            this.store.update(cx, |store, cx| store.retry_attach(&this.key, cx));
        }));
        banner(cx).child(banner_text("대화를 다시 연결하지 못했어요", error, cx)).child(retry)
    }
}

/// The frame of a banner (`.auth-banner`).
pub(crate) fn banner(cx: &App) -> Div {
    let frame = h_flex().w_full().flex_wrap().items_center().justify_between().gap(px(10.));
    frame.px(px(14.)).py(px(10.)).rounded(px(12.)).border_1().border_color(tokens(cx).warn).line_height(relative(1.6))
}

pub(crate) fn banner_text(title: impl Into<SharedString>, text: impl Into<SharedString>, cx: &App) -> Div {
    let small = div().text_size(crate::theme::text(12.)).text_color(tokens(cx).muted).child(text.into());
    v_flex().flex_1().min_w_0().child(div().font_weight(FontWeight::BOLD).child(title.into())).child(small)
}

/// Where a banner stands above the conversation.
pub(crate) fn banner_row(banner: Div) -> Div {
    h_flex().w_full().justify_center().mt(px(12.)).px(px(28.)).child(banner.max_w(px(820.)))
}

/// `.btn`
pub(crate) fn banner_button(id: impl Into<ElementId>) -> Button {
    Button::new(id).h(px(36.)).px(px(14.)).rounded(px(9.)).text_size(text(14.))
}

impl Render for ChatBanners {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let store = self.store.read(cx);
        let Some(session) = store.state.session(&self.key) else { return Empty.into_any_element() };
        let limit = handoff::lead_limit(&store.state, session, now).map(|limit| {
            let name = agent_name(&store.state, &session.agent_id);
            let candidates = handoff_candidates(&store.state, &session.agent_id, now);
            let candidates: Vec<_> = candidates.into_iter().map(|a| (a.id.clone(), a.name.clone())).collect();
            (limit, name, candidates, store.connecting.is_some())
        });
        let (archived, failed) = (Store::is_read_only(session), session.attach_error.clone());
        let unmerged = self.folder.is_some() && (!self.patches.is_empty() || self.unmerged_result.is_some());

        let mut stack: Vec<Div> = Vec::new();
        if unmerged {
            stack.push(self.render_unmerged(now, cx));
        }
        if archived {
            stack.push(self.render_archived(cx));
        }
        if let Some(error) = failed {
            stack.push(self.render_failed(error, cx));
        }
        if let Some((limit, name, candidates, connecting)) = limit {
            stack.push(self.render_limit(limit, name, candidates, connecting, now, cx));
        }
        v_flex().w_full().children(stack.into_iter().map(banner_row)).into_any_element()
    }
}

/// Other conversations working in the same folder: they may overwrite each other's files.
pub struct OtherWork {
    store: Entity<Store>,
    key: String,
    /// Closed for these conversations; another one brings the warning back.
    dismissed: Option<String>,
    _store_sub: Subscription,
}

impl OtherWork {
    pub fn new(store: Entity<Store>, key: String, cx: &mut Context<Self>) -> Self {
        let store_sub = cx.subscribe(&store, |_, _, event, cx| {
            let StoreEvent::Changed(changes) = event;
            if changes.session_list_changed || changes.sessions.values().any(|c| c.meta) {
                cx.notify();
            }
        });
        Self { store, key, dismissed: None, _store_sub: store_sub }
    }

    /// Key and title of each, and what tells this list from another.
    fn shown(&self, cx: &App) -> Option<(Vec<(String, String)>, String)> {
        let state = &self.store.read(cx).state;
        let session = state.session(&self.key).filter(|s| s.parent.is_none())?;
        let others = handoff::other_work_in_folder(state, session).into_iter();
        let others: Vec<_> = others.map(|s| (s.key.clone(), s.title.clone())).collect();
        let signature = work_signature(&others);
        (!others.is_empty() && self.dismissed.as_ref() != Some(&signature)).then_some((others, signature))
    }
}

impl Render for OtherWork {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((others, signature)) = self.shown(cx) else { return Empty.into_any_element() };
        let t = tokens(cx);
        let chips = others.iter().take(MAX_OTHER_WORK_CHIPS).enumerate().map(|(i, (key, title))| {
            let label = if title.is_empty() { "새 대화".to_owned() } else { title.clone() };
            let (store, key) = (self.store.clone(), key.clone());
            div()
                .id(("other-work", i))
                .debug_selector(move || format!("other-work-{i}"))
                .max_w(px(160.))
                .truncate()
                .px(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(t.border)
                .text_size(text(11.))
                .hover(|d| d.bg(t.surface))
                .tooltip(tip(label.clone()))
                .child(label)
                .on_click(move |_, _, cx| store.update(cx, |store, cx| store.activate(key.clone(), cx)))
        });
        let more = others.len().saturating_sub(MAX_OTHER_WORK_CHIPS);
        let list = h_flex()
            .flex_wrap()
            .gap(px(4.))
            .children(chips)
            .when(more > 0, |d| d.child(div().text_color(t.muted).child(format!("외 {more}개"))));
        let body = h_flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .gap_x(px(8.))
            .gap_y(px(2.))
            // The width lets it wrap in the narrow dock.
            .child(div().max_w_full().child("같은 폴더에서 다른 대화가 작업 중이에요 · 같은 파일을 고치면 서로 덮어쓸 수 있어요"))
            .child(list);
        let mut close = Trigger::new("dismiss-other-work").p(px(2.)).text_color(t.muted).named("닫기");
        close.hovered = Some((transparent_black(), t.text_2.into()));
        let close = close.child(Icon::new(IconName::Close).size(px(12.))).on_click(cx.listener(move |this, _, _, cx| {
            this.dismissed = Some(signature.clone());
            cx.notify();
        }));
        h_flex()
            .items_start()
            .gap(px(8.))
            .mb(px(8.))
            .pl(px(10.))
            .pr(px(8.))
            .py(px(7.))
            .rounded(px(14.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface_2)
            .text_size(text(12.))
            .line_height(relative(1.45))
            .text_color(t.text_2)
            .child(Icon::new(IconName::TriangleAlert).size(px(14.)).flex_none().mt(px(2.)).text_color(t.warn))
            .child(body)
            .child(close)
            .into_any_element()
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

        store.update(cx, |store, _| store.state.sessions[0].attach_error = Some("없는 세션".to_owned()));
        // Limit, failed reconnect and unmerged work at 640px.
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

    #[gpui::test]
    fn the_warning_about_other_work_comes_back_for_another_conversation(cx: &mut TestAppContext) {
        struct Host(Entity<OtherWork>);
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        cx.update(gpui_component::init);
        let busy = |id: u32| Session { key: format!("codex:{id}"), cwd: "/work".to_owned(), busy: true, ..Session::default() };
        let mut state = make_state();
        state.sessions.push(busy(2));
        let store = cx.new(|_| Store::offline(state));
        let host_store = store.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| OtherWork::new(host_store, "claude:s1".to_owned(), cx));
            let host = cx.new(|_| Host(view));
            Root::new(host, window, cx)
        });
        cx.run_until_parked();
        let close = cx.debug_bounds("dismiss-other-work").unwrap().center();
        cx.simulate_click(close, Modifiers::default());
        assert!(cx.debug_bounds("other-work-0").is_none());
        store.update(cx, |store, cx| {
            store.state.sessions.push(busy(3));
            cx.emit(StoreEvent::Changed(Changes { session_list_changed: true, ..Default::default() }));
        });
        cx.run_until_parked();
        let chip = cx.debug_bounds("other-work-1").unwrap().center();
        cx.simulate_click(chip, Modifiers::default());
        assert_eq!(store.read_with(cx, |s, _| s.state.active_key.clone()).as_deref(), Some("codex:3"));
    }
}
