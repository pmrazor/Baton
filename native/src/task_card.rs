//! The tasks a lead handed out in one turn, inside its chat. Port of `src/components/TaskCard.tsx`.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use baton_model::{
    AppState, MergeState, TaskChanges, TaskInfo, TaskStatus,
    task_labels::{
        TaskTone, member_names, progress_warning_line, reassigned_line, stalled_line, task_badge, task_sub_line,
        task_usage_line,
    },
    session_key,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    spinner::Spinner,
    v_flex,
};

use crate::{
    code::Doc,
    pending::PendingCards,
    shell_menu::tip,
    store::{Store, StoreEvent},
    theme::{Tokens, text, tokens},
};

/// Left edge of what hangs under a task row, in line with its title.
const INDENT: f32 = 56.;

pub enum CardEvent {
    /// The card may have another height now.
    Resized,
    /// Show what a task changed in a file.
    OpenDiff(Doc),
}

/// The file list of one task with unmerged changes.
#[derive(Default)]
struct Review {
    open: bool,
    list: Option<TaskChanges>,
    loading: bool,
    error: Option<String>,
    /// Paths the user unchecked; everything else is selected.
    unchecked: HashSet<String>,
    /// What was left when the list was asked for.
    stamp: String,
    /// The request under way; replacing or dropping it ignores its reply.
    request: Option<Task<()>>,
}

pub struct TaskCard {
    store: Entity<Store>,
    lead_key: String,
    ids: Vec<String>,
    reviews: HashMap<String, Review>,
    /// "더 기다리기" hides a task's stall warning until its `stalled_since` changes.
    waited: HashMap<String, u64>,
    /// The permission requests and questions of the tasks' chats, by chat key.
    requests: HashMap<String, (Entity<PendingCards>, Subscription)>,
    /// Redraws the elapsed times while a task is active.
    clock: Option<Task<()>>,
    _store_sub: Subscription,
}

impl EventEmitter<CardEvent> for TaskCard {}

impl TaskCard {
    pub fn new(store: Entity<Store>, lead_key: String, ids: Vec<String>, cx: &mut Context<Self>) -> Self {
        let store_sub = cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
            let StoreEvent::Changed(changes) = event;
            if changes.sessions.get(&this.lead_key).is_some_and(|change| change.meta) {
                this.sync(cx);
            }
        });
        let mut this = Self {
            store,
            lead_key,
            ids,
            reviews: HashMap::new(),
            waited: HashMap::new(),
            requests: HashMap::new(),
            clock: None,
            _store_sub: store_sub,
        };
        this.sync(cx);
        this
    }

    pub fn set_tasks(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        if ids != self.ids {
            self.ids = ids;
            self.sync(cx);
        }
    }

    fn tasks<'a>(&'a self, state: &'a AppState) -> impl Iterator<Item = &'a TaskInfo> {
        let tasks = state.session(&self.lead_key).map(|lead| lead.tasks.as_slice()).unwrap_or_default();
        tasks.iter().filter(|task| self.ids.contains(&task.id))
    }

    /// Follows the tasks: the clock, and file lists that are out of date.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let state = &self.store.read(cx).state;
        let live = self.tasks(state).any(|task| task.status.is_active());
        let left: HashMap<String, String> = self
            .tasks(state)
            .filter(|task| task.can_review())
            .map(|task| (task.id.clone(), review_stamp(task)))
            .collect();
        self.reviews.retain(|id, _| left.contains_key(id));
        let stale: Vec<String> = self
            .reviews
            .iter()
            .filter(|(id, review)| review.open && left.get(*id) != Some(&review.stamp))
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            self.load(&id, cx);
        }
        if !live {
            self.clock = None;
        } else if self.clock.is_none() {
            self.clock = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }));
        }
        cx.notify();
    }

    fn resized(&mut self, cx: &mut Context<Self>) {
        cx.emit(CardEvent::Resized);
        cx.notify();
    }

    // ---- review ----

    fn load(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let Some(stamp) = store.state.task(&self.lead_key, task_id).map(review_stamp) else { return };
        let reply = store.task_changes(task_id);
        let Some(review) = self.reviews.get_mut(task_id) else { return };
        review.stamp = stamp;
        let Some(reply) = reply else { return };
        review.loading = true;
        review.error = None;
        let id = task_id.to_owned();
        review.request = Some(cx.spawn(async move |this, cx| {
            let result = reply.await;
            this.update(cx, |this, cx| {
                let Some(review) = this.reviews.get_mut(&id) else { return };
                review.loading = false;
                match result {
                    Ok(list) => review.list = Some(list),
                    Err(error) => review.error = Some(error.message),
                }
                this.resized(cx);
            })
            .ok();
        }));
    }

    fn toggle_review(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let review = self.reviews.entry(task_id.to_owned()).or_default();
        review.open = !review.open;
        if review.open {
            self.load(task_id, cx);
        } else {
            review.request = None;
            review.loading = false;
        }
        self.resized(cx);
    }

    fn toggle_file(&mut self, task_id: &str, path: &str, cx: &mut Context<Self>) {
        let Some(review) = self.reviews.get_mut(task_id) else { return };
        if !review.unchecked.remove(path) {
            review.unchecked.insert(path.to_owned());
        }
        self.resized(cx);
    }

    fn merge(&mut self, task_id: &str, files: Option<Vec<String>>, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.merge_task(&self.lead_key, task_id, files, cx));
    }

    /// Discarding throws the work away for good, so it asks first.
    fn confirm_discard(&mut self, task_id: String, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (store, lead) = (self.store.clone(), self.lead_key.clone());
        let message = format!("‘{title}’ 작업의 남은 변경을 버릴까요? 버리면 되돌릴 수 없어요.");
        window.defer(cx, move |window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (store, lead, id) = (store.clone(), lead.clone(), task_id.clone());
                dialog
                    .centered()
                    .title("변경 버리기")
                    .description(message.clone())
                    .confirm()
                    .ok_text("버리기")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("취소")
                    .on_ok(move |_, _, cx| {
                        store.update(cx, |store, cx| {
                            // The lead may have gone back to work while the dialog was open.
                            let busy = store.state.session(&lead).is_some_and(|s| s.busy);
                            if !busy && !store.is_task_working(&id) {
                                store.discard_task(&lead, &id, cx);
                            }
                        });
                        true
                    })
            });
        });
    }

    // ---- requests of the tasks' chats ----

    fn sync_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = &self.store.read(cx).state;
        let waiting: Vec<String> = self
            .tasks(state)
            .filter_map(TaskInfo::chat_key)
            .filter(|key| Requests::of(state, key).any())
            .collect();
        self.requests.retain(|key, _| waiting.contains(key));
        for key in waiting {
            if !self.requests.contains_key(&key) {
                let store = self.store.clone();
                let cards = cx.new(|cx| PendingCards::new(store, key.clone(), window, cx));
                // A question's form grows and shrinks with what is picked.
                let sub = cx.observe(&cards, |this, _, cx| this.resized(cx));
                self.requests.insert(key, (cards, sub));
            }
        }
    }

    // ---- drawing ----

    fn render_task(
        &self,
        task: &TaskInfo,
        state: &AppState,
        lead_busy: bool,
        names: &std::collections::BTreeMap<String, String>,
        cx: &Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let id = &task.id;
        let key = task.chat_key();
        let requests = key.as_deref().map(|key| Requests::of(state, key)).unwrap_or_default();
        let blocked = requests.permission || requests.question;
        let (label, tone) = if requests.question && !requests.permission {
            ("질문 있음", TaskTone::Wait)
        } else {
            task_badge(task, requests.permission)
        };
        let now = now_ms();
        let time = elapsed(task, now).filter(|_| !blocked).map(|time| format!(" · {time}"));
        let agent = state.agents.iter().find(|a| a.id == task.agent_id).map_or(task.agent_id.as_str(), |a| &a.name);
        let letter: String = agent.chars().take(1).collect();

        let sub = |text: String| div().truncate().text_size(crate::theme::text(12.5)).text_color(t.muted).child(text);
        // A sub line that is cut off, so it tells the whole text on hover.
        let hinted = |name: &str, text: String, hint: String| {
            sub(text).id(SharedString::from(format!("{name}-{id}"))).tooltip(tip(hint))
        };
        let member = format!("{} · {}", task.member_name, task_sub_line(task, lead_busy));
        let reassigned = reassigned_line(&task.reassigned, names);
        let usage = task.usage.as_ref().map(task_usage_line);
        let main = v_flex()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .truncate()
                    .text_size(text(14.))
                    .line_height(relative(1.6))
                    .font_weight(FontWeight::MEDIUM)
                    .child(task.title.clone()),
            )
            .child(match &task.error {
                Some(error) => hinted("sub", member, error.clone()).into_any_element(),
                None => sub(member).into_any_element(),
            })
            .children(task.continued_from.is_some().then(|| sub("이전 작업에 이어서 진행".into())))
            .children(reassigned.map(|line| hinted("moved", line.clone(), line).text_color(t.warn)))
            .children(usage.map(|(line, exact)| hinted("usage", line, exact).text_size(text(11.5))));

        let (back, front) = tone_colours(tone, &t);
        let badge = h_flex()
            .flex_none()
            .gap(px(6.))
            .px(px(9.))
            .py(px(2.))
            .rounded(px(999.))
            .bg(back)
            .text_color(front)
            .text_size(text(12.))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .when(task.status == TaskStatus::Running && !blocked, |d| d.child(Spinner::new().xsmall().color(front)))
            .child(format!("{label}{}", time.unwrap_or_default()));

        let (avatar_bg, avatar_fg) = match task.agent_id.as_str() {
            "claude" => (t.agent_claude, t.on_accent),
            "dsh" => (t.agent_dsh, t.on_accent),
            _ => (t.surface_3, t.text_2),
        };
        let avatar = div()
            .flex_none()
            .size(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(9.))
            .bg(avatar_bg)
            .text_color(avatar_fg)
            .text_size(text(13.))
            .font_weight(FontWeight::BOLD)
            .child(letter);
        let row = h_flex()
            .id(SharedString::from(format!("task-{id}")))
            .w_full()
            .gap_3()
            .px(px(14.))
            .py(px(11.))
            .child(avatar)
            .child(main)
            .child(badge);
        let row = match key {
            Some(key) => row
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .child(
                    div()
                        .flex_none()
                        .w(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(IconName::ChevronRight).size(px(15.)).text_color(t.muted)),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.store.update(cx, |store, cx| store.activate(key.clone(), cx));
                })),
            // Keep the chevron column so badges line up across rows with and without a chat link.
            None => row.child(div().flex_none().w(px(16.))),
        };

        let conflict = (task.merge_state == Some(MergeState::Conflict)).then(|| {
            let line = div()
                .id(SharedString::from(format!("conflict-{id}")))
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .text_color(t.danger)
                .tooltip(tip(task.conflicts.join("\n")))
                .child(format!("충돌: {}", task.conflicts.join(", ")));
            merge_box(&t).border_color(t.danger).bg(t.danger_soft).child(line)
        });
        let stalled = (!blocked && self.waited.get(id) != Some(&task.stalled_since.unwrap_or(0)))
            .then(|| stalled_line(task, now))
            .flatten()
            .map(|line| self.render_stalled(task, line, cx));
        let progress = progress_warning_line(task).map(|line| warn_box(&t).child(div().flex_1().child(line)));
        let cards = task.chat_key().and_then(|key| self.requests.get(&key));

        v_flex()
            .child(row)
            .children(conflict)
            .when(task.can_review(), |d| d.children(self.render_review(task, lead_busy, cx)))
            .children(stalled)
            .children(progress)
            .children(cards.map(|(cards, _)| div().pl(px(INDENT)).pr(px(14.)).pb(px(11.)).child(cards.clone())))
    }

    fn render_stalled(&self, task: &TaskInfo, line: String, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let id = task.id.clone();
        let working = self.store.read(cx).is_task_working(&id);
        let since = task.stalled_since.unwrap_or(0);
        let (moved, kept) = (id.clone(), id.clone());
        warn_box(&t)
            .child(div().flex_1().min_w(px(160.)).child(line))
            .child(
                Button::new(SharedString::from(format!("reassign-{id}")))
                    .primary()
                    .xsmall()
                    .label("다른 팀원에게 넘기기")
                    .disabled(working)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store.update(cx, |store, cx| store.reassign_task(&this.lead_key, &moved, cx));
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("wait-{id}"))).xsmall().label("더 기다리기").on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.waited.insert(kept.clone(), since);
                        this.resized(cx);
                    }),
                ),
            )
    }

    /// Merge all of a worktree task's unmerged files, merge the checked ones, or discard the rest.
    fn render_review(&self, task: &TaskInfo, lead_busy: bool, cx: &Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let id = &task.id;
        let review = self.reviews.get(id);
        let open = review.is_some_and(|r| r.open);
        let list = review.and_then(|r| r.list.as_ref()).filter(|_| open);
        let locked = lead_busy || self.store.read(cx).is_task_working(id);
        let action = |name: &str, label: String| {
            Button::new(SharedString::from(format!("{name}-{id}")))
                .xsmall()
                .label(label)
                .disabled(locked)
                .when(lead_busy, |b| b.tooltip("총괄이 작업 중이라 끝난 뒤에 고를 수 있어요"))
        };

        let toggled = id.clone();
        let toggle = h_flex()
            .id(SharedString::from(format!("review-{id}")))
            .flex_none()
            .gap(px(3.))
            .px_1()
            .py(px(2.))
            .rounded(px(6.))
            .cursor_pointer()
            .font_weight(FontWeight::SEMIBOLD)
            .hover(|s| s.bg(t.surface_3))
            .tooltip(tip(if open { "변경 목록 닫기" } else { "바뀐 파일을 하나씩 보고 골라서 병합해요" }))
            .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(13.)))
            .child("변경 보기")
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_review(&toggled, cx)));

        let more = task.changes.len().checked_sub(3).filter(|&n| n > 0);
        let shown = task.changes.iter().take(3).map(String::as_str).collect::<Vec<_>>().join(", ");
        let summary = div()
            .id(SharedString::from(format!("changes-{id}")))
            .flex_1()
            .min_w(px(140.))
            .truncate()
            .font_family(cx.theme().mono_font_family.clone())
            .text_color(t.text_2)
            .tooltip(tip(task.changes.join("\n")))
            .child(format!("{shown}{}", more.map(|n| format!(" 외 {n}개")).unwrap_or_default()));

        let some = review.zip(list).map(|(review, list)| selected_files(list, &review.unchecked)).map(|files| {
            let task_id = id.clone();
            action("merge-some", format!("선택한 파일 병합 ({})", files.len()))
                .disabled(locked || files.is_empty())
                .on_click(cx.listener(move |this, _, _, cx| this.merge(&task_id, Some(files.clone()), cx)))
        });
        let (all, gone) = (id.clone(), id.clone());
        let title = task.title.clone();
        let actions = merge_box(&t)
            .child(toggle)
            .child(summary)
            .children(some)
            .child(
                action("merge", "병합".into())
                    .primary()
                    .on_click(cx.listener(move |this, _, _, cx| this.merge(&all, None, cx))),
            )
            .child(action("discard", "버리기".into()).on_click(cx.listener(move |this, _, window, cx| {
                this.confirm_discard(gone.clone(), &title, window, cx);
            })));

        let mut parts = vec![actions.into_any_element()];
        if let Some(review) = review.filter(|r| r.open) {
            parts.push(self.render_files(id, review, locked, cx).into_any_element());
        }
        parts
    }

    fn render_files(&self, task_id: &str, review: &Review, locked: bool, cx: &Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let note = || h_flex().gap(px(6.)).px_1().py(px(3.)).text_color(t.text_2);
        let spinning = |text: &'static str| note().child(Spinner::new().xsmall()).child(text);
        let list = review.list.as_ref();
        let file = |status: &str, path: &str| {
            let letter = file_letter(status);
            let (id, toggled) = (task_id.to_owned(), path.to_owned());
            let name = SharedString::from(format!("file-{task_id}-{path}"));
            let check = Checkbox::new(name.clone())
                .checked(!review.unchecked.contains(path))
                .disabled(locked)
                .accessibility_label(format!("{path} 병합에 포함"))
                .on_change(cx.listener(move |this, _, _, cx| this.toggle_file(&id, &toggled, cx)));
            let (meaning, colour) = match letter {
                'A' => ("추가됨", t.ok),
                'C' => ("복사됨", t.ok),
                'R' => ("이름 바뀜", t.ok),
                '?' => ("추적하지 않음", t.ok),
                'D' => ("삭제됨", t.danger),
                'U' => ("충돌", t.danger),
                _ => ("수정됨", t.warn),
            };
            let letter_box = div()
                .id(SharedString::from(format!("{name}-letter")))
                .flex_none()
                .w(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colour)
                .tooltip(tip(meaning))
                .child(letter.to_string());
            let diff = list.map(|list| Doc::commit(path, &*list.result, None));
            let path_text = div()
                .id(SharedString::from(format!("{name}-path")))
                .debug_selector(|| format!("{name}-path"))
                .flex_1()
                .min_w_0()
                .truncate()
                .when(letter == 'D', |d| d.line_through())
                .tooltip(tip(format!("{path} · 눌러서 변경 보기")))
                .when_some(diff, |d, diff| {
                    d.cursor_pointer()
                        .hover(|s| s.underline())
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(CardEvent::OpenDiff(diff.clone()))))
                })
                .child(path.to_owned());
            h_flex()
                .gap(px(7.))
                .px_1()
                .py(px(2.))
                .rounded(px(6.))
                .font_family(cx.theme().mono_font_family.clone())
                .hover(|s| s.bg(t.surface_2))
                .child(check)
                .child(letter_box)
                .child(path_text)
        };

        v_flex()
            .id(SharedString::from(format!("files-{task_id}")))
            .gap(px(1.))
            .mt(px(-6.))
            .ml(px(INDENT))
            .mr(px(14.))
            .mb(px(11.))
            .px(px(6.))
            .py(px(5.))
            .max_h(px(260.))
            .overflow_y_scroll()
            .rounded(px(10.))
            .border_1()
            .border_color(t.border)
            .text_size(text(12.))
            .when(review.loading && list.is_none(), |d| d.child(spinning("변경 목록을 불러오는 중…")))
            .children(review.error.clone().map(|error| note().text_color(t.danger).child(error)))
            .when(list.is_some_and(|l| l.files.is_empty()) && !review.loading, |d| {
                d.child(note().child("남은 변경이 없어요"))
            })
            .children(list.into_iter().flat_map(|l| &l.files).map(|f| file(&f.status, &f.path)))
            .when(review.loading && list.is_some(), |d| d.child(spinning("새로 고치는 중…")))
    }
}

impl Render for TaskCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_requests(window, cx);
        let store = self.store.clone();
        let state = &store.read(cx).state;
        let t = tokens(cx);
        let tasks: Vec<TaskInfo> = self.tasks(state).cloned().collect();
        let lead_busy = state.session(&self.lead_key).is_some_and(|s| s.busy);
        let names = member_names(&state.teams, &tasks, None);
        let done = tasks.iter().filter(|task| task.status == TaskStatus::Done).count();

        let head = h_flex()
            .flex_wrap()
            .gap_2()
            .px(px(14.))
            .py(px(10.))
            .border_b_1()
            .border_color(t.border)
            .text_size(text(13.))
            .text_color(t.text_2)
            .child(div().font_weight(FontWeight::BOLD).text_color(t.text).child("작업 분배"))
            .child(format!("총괄이 {}개 작업을 맡겼어요", tasks.len()))
            .child(div().ml_auto().text_color(t.muted).child(format!("{done} / {} 완료", tasks.len())));
        let blocks = tasks.iter().enumerate().map(|(ix, task)| {
            let block = self.render_task(task, state, lead_busy, &names, cx);
            block.when(ix > 0, |d| d.border_t_1().border_color(t.border))
        });
        v_flex()
            .w_full()
            .overflow_hidden()
            .rounded(px(14.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .child(head)
            .children(blocks)
    }
}

/// What a task's chat waits for the user to answer.
#[derive(Clone, Copy, Default)]
struct Requests {
    permission: bool,
    /// A question the task is blocked on.
    question: bool,
    /// A question the agent went on without.
    late: bool,
}

impl Requests {
    fn of(state: &AppState, chat: &str) -> Self {
        let here = |agent: &str, session: &str| session_key(agent, session) == chat;
        let asked = |late: bool| state.elicitations.iter().any(|q| q.late == late && here(&q.agent_id, &q.session_id));
        Self {
            permission: state.permissions.iter().any(|p| here(&p.agent_id, &p.session_id)),
            question: asked(false),
            late: asked(true),
        }
    }

    fn any(self) -> bool {
        self.permission || self.question || self.late
    }
}

fn merge_box(t: &Tokens) -> Div {
    h_flex()
        .flex_wrap()
        .gap_2()
        .ml(px(INDENT))
        .mr(px(14.))
        .mb(px(11.))
        .px(px(10.))
        .py(px(7.))
        .rounded(px(10.))
        .border_1()
        .border_color(t.border)
        .bg(t.surface_2)
        .text_size(text(12.))
}

fn warn_box(t: &Tokens) -> Div {
    merge_box(t).py_2().border_color(t.warn).bg(Hsla::from(t.warn).opacity(0.12)).text_size(text(12.5))
}

/// Background and text of a status badge.
fn tone_colours(tone: TaskTone, t: &Tokens) -> (Hsla, Hsla) {
    let soft = |colour: Rgba, alpha: f32| (Hsla::from(colour).opacity(alpha), Hsla::from(colour));
    match tone {
        TaskTone::Run => (t.accent_soft.into(), t.accent.into()),
        TaskTone::Done => (t.add_bg.into(), t.ok.into()),
        TaskTone::Wait | TaskTone::Warn => soft(t.warn, 0.14),
        TaskTone::Fail => (t.danger_soft.into(), t.danger.into()),
        TaskTone::Lock | TaskTone::Idle => (t.surface_2.into(), t.muted.into()),
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// "3:07": how long a task has been running, or ran.
fn elapsed(task: &TaskInfo, now: u64) -> Option<String> {
    let started = task.started_at?;
    if task.status != TaskStatus::Running && task.ended_at.is_none() {
        return None;
    }
    let seconds = task.ended_at.unwrap_or(now).saturating_sub(started) / 1000;
    Some(format!("{}:{:02}", seconds / 60, seconds % 60))
}

/// Changes when a merge or another turn changed what is left to review.
fn review_stamp(task: &TaskInfo) -> String {
    let ended = task.ended_at.map(|at| at.to_string()).unwrap_or_default();
    format!("{ended}|{}|{}", task.merged.len(), task.changes.join("\n"))
}

fn selected_files(list: &TaskChanges, unchecked: &HashSet<String>) -> Vec<String> {
    list.files.iter().filter(|f| !unchecked.contains(&f.path)).map(|f| f.path.clone()).collect()
}

/// git's status of a file as one letter; a type change reads as a modification.
fn file_letter(status: &str) -> char {
    status.chars().next().filter(|&letter| "ADRCU?".contains(letter)).unwrap_or('M')
}

#[cfg(test)]
mod tests {
    use baton_model::ChangedFile;
    // `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
    use std::prelude::v1::test;

    use super::*;

    #[test]
    fn elapsed_time_counts_while_running_and_stops_at_the_end() {
        let mut task = TaskInfo { status: TaskStatus::Running, started_at: Some(1_000), ..TaskInfo::default() };
        assert_eq!(elapsed(&task, 68_500).as_deref(), Some("1:07"));
        assert_eq!(elapsed(&task, 0).as_deref(), Some("0:00"));
        task.status = TaskStatus::Done;
        assert_eq!(elapsed(&task, 68_500), None);
        task.ended_at = Some(601_000);
        assert_eq!(elapsed(&task, 9_999_999).as_deref(), Some("10:00"));
        task.started_at = None;
        assert_eq!(elapsed(&task, 0), None);
    }

    #[test]
    fn every_file_but_the_unchecked_ones_is_selected() {
        let file = |path: &str| ChangedFile { status: "M".into(), path: path.into() };
        let list = TaskChanges { result: "abc".into(), files: vec![file("a"), file("b"), file("c")] };
        assert_eq!(selected_files(&list, &HashSet::new()), ["a", "b", "c"]);
        // A path that is no longer listed doesn't matter.
        assert_eq!(selected_files(&list, &["b".into(), "gone".into()].into()), ["a", "c"]);
    }

    #[test]
    fn the_review_stamp_follows_what_is_left() {
        let mut task = TaskInfo { changes: vec!["M a".into(), "M b".into()], ..TaskInfo::default() };
        let before = review_stamp(&task);
        task.usage = Some(Default::default());
        assert_eq!(review_stamp(&task), before);
        task.ended_at = Some(1);
        let ended = review_stamp(&task);
        assert_ne!(ended, before);
        task.merged = vec!["a".into()];
        task.changes.remove(0);
        assert_ne!(review_stamp(&task), ended);
    }

    #[test]
    fn a_file_status_is_one_letter() {
        assert_eq!(["M", "A", "D", "R100", "T", ""].map(file_letter), ['M', 'A', 'D', 'R', 'M', 'M']);
    }
}
