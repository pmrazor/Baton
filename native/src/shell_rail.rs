//! The left bar: side views, the folder's conversations as icons, and the app's menu. Follows `ProActivityBar`.

use std::collections::{BTreeMap, HashSet};

use baton_model::{
    AppState, Session,
    task_labels::{TaskTone, member_names, task_label, task_tone},
};
use gpui::{prelude::*, *};
use gpui_component::{
    Icon,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
};
use gpui_kit_assets::IconName;

use crate::{
    ext_view::icon_by_name,
    settings::OpenSettings,
    shell_frame::{Frame, SideView},
    shell_menu::{agent_menu, confirm_delete, folder_menu, folder_waits, icon_button, side_label},
    shell_tabs::{parent_key, waiting_keys},
    theme::{Tokens, tokens},
};

pub const WIDTH: Pixels = px(48.);
/// How many finished tasks a lead lists before "이전 작업 N개 더 보기".
const RECENT_DONE: usize = 10;

#[derive(Clone)]
struct DragSide {
    view: SideView,
    icon: IconName,
    /// Position of the dragged icon in the bar, to pick top vs bottom drop line.
    index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SideEntry {
    view: SideView,
    icon: IconName,
    label: SharedString,
}

struct DragSideGhost {
    icon: IconName,
}

impl Render for DragSideGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(34.))
            .rounded(px(9.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .shadow_md()
            .text_color(t.text)
            .child(Icon::new(self.icon).size(px(18.)))
    }
}

fn builtin_icon(view: &SideView) -> IconName {
    match view {
        SideView::Files => IconName::Folder,
        SideView::Search => IconName::Search,
        SideView::Git => IconName::GitBranch,
        SideView::History => IconName::Clock,
        SideView::Extensions | SideView::Extension(_) => IconName::Blocks,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fold {
    /// All finished tasks of a lead.
    Done,
    /// The finished tasks beyond the most recent ones.
    Older,
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Chat { key: String, tip: String, lead: bool, active: bool, badge: Option<TaskTone> },
    Task { key: String, tip: String, tone: TaskTone, active: bool, finished: bool },
    /// `back_to_lead`: folding hides the conversation on screen, so its lead is shown instead.
    Toggle { lead: String, fold: Fold, tip: String, open: bool, back_to_lead: bool },
}

/// Which folds the user opened, by lead.
type Unfolded = HashSet<(String, Fold)>;

impl std::hash::Hash for Fold {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (*self as u8).hash(state);
    }
}

struct TaskView {
    tip: String,
    tone: TaskTone,
    in_play: bool,
}

/// Follows `taskTone`, `taskLabel` and `splitTasks` of the React app.
fn task_view(state: &AppState, lead: &Session, child: &Session, waiting: bool) -> TaskView {
    let task = child.parent.as_ref().and_then(|parent| lead.tasks.iter().find(|task| task.id == parent.task_id));
    let team = lead.lead.as_ref().map(|lead| lead.team_id.as_str());
    // Names are only needed for a task that moved.
    let names = match task {
        Some(task) if !task.reassigned.is_empty() => member_names(&state.teams, &lead.tasks, team),
        _ => BTreeMap::new(),
    };
    TaskView {
        tip: task_label(&child.title, task, waiting, &names),
        tone: task_tone(task, child.busy, waiting),
        in_play: waiting || child.busy || task.is_some_and(|task| task.status.is_active() || task.can_review()),
    }
}

/// The selected folder's conversations, newest first, each lead followed by its tasks.
fn rows(state: &AppState, shown: Option<&str>, unfolded: &Unfolded) -> Vec<Row> {
    let Some(folder) = state.workspace.as_deref() else { return Vec::new() };
    let waiting = waiting_keys(state);
    let lead_of = |s: &Session| parent_key(s).and_then(|key| state.session(key)).is_some();
    let mut chats: Vec<_> = state.sessions.iter().filter(|s| s.cwd == folder && !s.draft && !lead_of(s)).collect();
    chats.sort_by_key(|s| std::cmp::Reverse(s.updated_at));

    let mut rows = Vec::new();
    for chat in chats {
        let lead = chat.lead.is_some();
        rows.push(Row::Chat {
            key: chat.key.clone(),
            tip: if lead { format!("{} · 총괄", chat.title) } else { chat.title.clone() },
            lead,
            active: shown == Some(&chat.key),
            badge: if waiting.contains(&chat.key) { Some(TaskTone::Wait) } else { chat.busy.then_some(TaskTone::Run) },
        });

        let mut tasks: Vec<_> = state.sessions.iter().filter(|s| parent_key(s) == Some(&chat.key)).collect();
        tasks.sort_by_key(|s| s.created_at);
        let tasks = tasks.into_iter().map(|s| (s, task_view(state, chat, s, waiting.contains(&s.key))));
        let (active, finished): (Vec<_>, Vec<_>) = tasks.partition(|(_, view)| view.in_play);
        let row = |(s, view): &(&Session, TaskView), finished| Row::Task {
            key: s.key.clone(),
            tip: view.tip.clone(),
            tone: view.tone,
            active: shown == Some(&s.key),
            finished,
        };
        rows.extend(active.iter().map(|task| row(task, false)));
        if finished.is_empty() {
            continue;
        }

        let holds_shown = |tasks: &[(&Session, TaskView)]| tasks.iter().any(|(s, _)| shown == Some(&s.key));
        let is_unfolded = |fold| unfolded.contains(&(chat.key.clone(), fold));
        let back_to_lead = holds_shown(&finished);
        let open = is_unfolded(Fold::Done) || back_to_lead;
        let verb = if open { "접기" } else { "펼치기" };
        let tip = format!("완료된 작업 {}개 {verb}", finished.len());
        rows.push(Row::Toggle { lead: chat.key.clone(), fold: Fold::Done, tip, open, back_to_lead });
        if !open {
            continue;
        }
        let older = finished.len().saturating_sub(RECENT_DONE);
        let back_to_lead = holds_shown(&finished[..older]);
        let open = is_unfolded(Fold::Older) || back_to_lead;
        rows.extend(finished[if open { 0 } else { older }..].iter().map(|task| row(task, true)));
        if older > 0 {
            let tip = if open { "이전 작업 접기".to_owned() } else { format!("이전 작업 {older}개 더 보기") };
            rows.push(Row::Toggle { lead: chat.key.clone(), fold: Fold::Older, tip, open, back_to_lead });
        }
    }
    rows
}

pub struct Rail {
    frame: Entity<Frame>,
    rows: Vec<Row>,
    has_folder: bool,
    /// A conversation in another folder waits for an answer.
    others_wait: bool,
    side: Option<SideView>,
    side_entries: Vec<SideEntry>,
    unfolded: Unfolded,
    /// The row under the pointer, whose name is shown beside it.
    hovered: Option<usize>,
    #[cfg(test)]
    pub renders: usize,
    _subscription: Subscription,
}

impl Rail {
    pub fn new(frame: Entity<Frame>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&frame, |this, _, cx| this.refresh(cx));
        let mut this = Self {
            frame,
            rows: Vec::new(),
            has_folder: false,
            others_wait: false,
            side: None,
            side_entries: Vec::new(),
            unfolded: Unfolded::new(),
            hovered: None,
            #[cfg(test)]
            renders: 0,
            _subscription: subscription,
        };
        this.refresh(cx);
        this
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame.read(cx);
        let state = &frame.store.read(cx).state;
        let rows = rows(state, frame.tabs.shown(state), &self.unfolded);
        let has_folder = state.workspace.is_some();
        let others = state.workspaces.iter().filter(|path| state.workspace.as_ref() != Some(path));
        let others_wait = others.into_iter().any(|path| folder_waits(path, state));
        let side = frame.side.clone();
        let host = frame.ext_host.read(cx);
        let side_entries: Vec<SideEntry> = frame
            .visible_side_views(cx)
            .into_iter()
            .map(|view| match &view {
                SideView::Extension(id) => {
                    let spec = host.view_spec(&id.ext, &id.view);
                    let icon = icon_by_name(spec.and_then(|s| s.icon.as_deref()));
                    let label = spec.map_or_else(|| id.view.to_string(), |s| s.title.clone());
                    SideEntry { view, icon, label: label.into() }
                }
                _ => SideEntry {
                    icon: builtin_icon(&view),
                    label: side_label(&view).into(),
                    view,
                },
            })
            .collect();
        if (&rows, has_folder, others_wait, &side, &side_entries)
            != (&self.rows, self.has_folder, self.others_wait, &self.side, &self.side_entries)
        {
            if rows.len() != self.rows.len() {
                self.hovered = None;
            }
            (self.rows, self.has_folder, self.others_wait, self.side, self.side_entries) =
                (rows, has_folder, others_wait, side, side_entries);
            cx.notify();
        }
    }

    fn toggle(&mut self, lead: &str, fold: Fold, open: bool, back_to_lead: bool, cx: &mut Context<Self>) {
        let entry = (lead.to_owned(), fold);
        if open {
            self.unfolded.remove(&entry);
            if back_to_lead {
                self.frame.update(cx, |frame, cx| frame.open(lead, cx));
            }
        } else {
            self.unfolded.insert(entry);
        }
        self.refresh(cx);
    }

    fn side_button(&self, index: usize, entry: &SideEntry, cx: &App) -> impl IntoElement + use<> {
        let view = entry.view.clone();
        let icon = entry.icon;
        let (t, frame, drop_frame, shown) = (tokens(cx), self.frame.clone(), self.frame.clone(), self.side.as_ref() == Some(&view));
        let id: SharedString = match &view {
            SideView::Files => "side-files".into(),
            SideView::Search => "side-search".into(),
            SideView::Git => "side-git".into(),
            SideView::History => "side-history".into(),
            SideView::Extensions => "side-extensions".into(),
            SideView::Extension(id) => format!("side-ext-{}-{}", id.ext, id.view).into(),
        };
        let click_view = view.clone();
        let drag_view = view.clone();
        let can_drop_view = view.clone();
        let drop_view = view.clone();
        let over_view = view.clone();
        let is_files = view == SideView::Files;
        icon_button(id, icon, 18., 34., cx)
            .relative()
            .rounded(px(9.))
            .cursor_pointer()
            .named(entry.label.clone())
            .aria_selected(shown)
            .when(shown, |d| d.bg(t.surface_3).text_color(t.text).border_1().border_color(t.border))
            .when(is_files && self.others_wait, |d| d.child(others_wait_mark(t)))
            .on_click(move |_, _, cx| frame.update(cx, |frame, cx| frame.show_side(click_view.clone(), cx)))
            .on_drag(DragSide { view: drag_view, icon, index }, |drag, _, _, cx| {
                cx.new(|_| DragSideGhost { icon: drag.icon })
            })
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(-2.))
                    .bottom(px(-2.))
                    .can_drop(move |value, _, _| value.downcast_ref::<DragSide>().is_some_and(|drag| drag.view != can_drop_view))
                    .on_drop(move |drag: &DragSide, _, cx| {
                        if drag.view != drop_view {
                            cx.stop_propagation();
                            drop_frame.update(cx, |frame, cx| frame.move_side(drag.view.clone(), drop_view.clone(), cx));
                        }
                    })
                    .drag_over::<DragSide>(move |style, drag, _, _| {
                        if drag.view != over_view {
                            if drag.index < index {
                                style.border_b_2().border_color(t.accent)
                            } else {
                                style.border_t_2().border_color(t.accent)
                            }
                        } else {
                            style
                        }
                    }),
            )
    }

    fn row(&self, at: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let base = |height: f32, tip: &str, hover_text: Option<Rgba>| {
            div()
                .id(("row", at))
                .aria_label(tip.to_owned())
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(30.))
                .h(px(height))
                .cursor_pointer()
                .hover(move |style| {
                    let style = style.bg(t.hover);
                    match hover_text {
                        Some(color) => style.text_color(color),
                        None => style,
                    }
                })
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    if *over || this.hovered == Some(at) {
                        this.hovered = over.then_some(at);
                        cx.notify();
                    }
                }))
                // A menu or another conversation follows; the name would only be in the way.
                .on_any_mouse_down(cx.listener(move |this, _, _, cx| {
                    this.hovered = None;
                    cx.notify();
                }))
                .when(self.hovered == Some(at), |d| d.child(row_name(tip, t)))
        };
        let open = |key: &str| {
            let (frame, key) = (self.frame.clone(), key.to_owned());
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| frame.update(cx, |frame, cx| frame.open(&key, cx))
        };
        match row {
            Row::Chat { key, tip, lead, active, badge } => {
                let (frame, delete_key) = (self.frame.clone(), key.clone());
                let selector = format!("chat-{key}");
                let icon = if *lead { IconName::Workflow } else { IconName::MessageSquare };
                let hover_text = (!*lead && !*active).then_some(t.text);
                base(28., tip, hover_text)
                    .debug_selector(move || selector)
                    .rounded(px(8.))
                    .when(*active, |d| d.bg(t.surface_3))
                    .when(*lead, |d| d.text_color(t.brand))
                    .when(!*lead && *active, |d| d.text_color(t.text))
                    .when(!*lead && !*active, |d| d.text_color(t.muted))
                    .on_click(open(key))
                    .child(Icon::new(icon).size(px(15.)))
                    .children(badge.map(|tone| mark(tone, t).top(px(1.)).right(px(1.))))
                    .context_menu(move |menu, _, _| {
                        let (frame, key) = (frame.clone(), delete_key.clone());
                        menu.item(PopupMenuItem::new("대화 삭제…").danger().on_click(move |_, window, cx| {
                            confirm_delete(&frame, key.clone(), window, cx);
                        }))
                    })
                    .occlude(true)
                    .into_any_element()
            }
            Row::Task { key, tip, tone, active, finished } => base(18., tip, None)
                .rounded(px(6.))
                .when(*active, |d| d.bg(t.hover))
                .on_click(open(key))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(13.))
                        .rounded_full()
                        .when(*finished, |d| d.opacity(0.45))
                        .when(*tone == TaskTone::Run, |d| d.bg(t.accent_soft))
                        .child(div().size(px(7.)).rounded_full().bg(tone_color(*tone, t))),
                )
                .into_any_element(),
            Row::Toggle { lead, fold, tip, open, back_to_lead } => {
                let icon = match (fold, open) {
                    (Fold::Older, _) => IconName::Ellipsis,
                    (Fold::Done, true) => IconName::ChevronUp,
                    (Fold::Done, false) => IconName::ChevronDown,
                };
                let (lead, fold, open, back_to_lead) = (lead.clone(), *fold, *open, *back_to_lead);
                base(16., tip, None)
                    .rounded(px(6.))
                    .text_color(t.muted)
                    .aria_expanded(open)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(&lead, fold, open, back_to_lead, cx)))
                    .child(Icon::new(icon).size(px(13.)))
                    .into_any_element()
            }
        }
    }
}

fn tone_color(tone: TaskTone, t: Tokens) -> Rgba {
    match tone {
        TaskTone::Run => t.accent,
        TaskTone::Wait => t.warn,
        TaskTone::Done => t.ok,
        TaskTone::Fail => t.danger,
        TaskTone::Warn => t.warn,
        TaskTone::Lock | TaskTone::Idle => t.muted,
    }
}

/// The dot in a button's corner, set off by a ring in the bar's colour.
fn mark(tone: TaskTone, t: Tokens) -> Div {
    div().absolute().size(px(8.)).rounded_full().border_2().border_color(t.bg).bg(tone_color(tone, t))
}

/// On the folder icon: a conversation in another folder waits for an answer.
fn others_wait_mark(t: Tokens) -> Div {
    mark(TaskTone::Wait, t).top(px(4.)).right(px(4.))
}

/// The name of a row, right of it and above everything else: the bar scrolls and would clip it.
fn row_name(text: &str, t: Tokens) -> impl IntoElement {
    let name = div()
        .max_w(px(320.))
        .px(px(9.))
        .py(px(5.))
        .border_1()
        .border_color(t.border)
        .rounded(px(8.))
        .bg(t.surface)
        .shadow_md()
        .text_size(crate::theme::text(12.5))
        .line_height(relative(1.4))
        .text_color(t.text)
        .whitespace_nowrap()
        .truncate()
        .child(text.to_owned());
    div().absolute().left(px(38.)).top_0().h_full().flex().items_center().child(deferred(name))
}

impl Render for Rail {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let t = tokens(cx);
        let (folders, new_chat, agents) = (self.frame.clone(), self.frame.clone(), self.frame.clone());
        // Without a folder only the extensions can be shown; other folders may still be on the list.
        let pick_folder = (!self.has_folder).then(|| {
            icon_button("folders", IconName::Folder, 18., 34., cx)
                .relative()
                .rounded(px(9.))
                .cursor_pointer()
                .named("폴더")
                .when(self.others_wait, |d| d.child(others_wait_mark(t)))
                .dropdown_menu(move |menu, window, cx| folder_menu(&folders, menu.min_w(px(220.)), window, cx))
        });
        let sides: Vec<_> = self
            .side_entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| self.has_folder || entry.view == SideView::Extensions)
            .map(|(index, entry)| self.side_button(index, entry, cx))
            .collect();
        let rows: Vec<_> = self.rows.iter().enumerate().map(|(at, row)| self.row(at, row, cx)).collect();
        let add_chat = self.has_folder.then(|| {
            div().flex_none().child(
                icon_button("new-chat", IconName::Plus, 15., 28., cx)
                    .w(px(30.))
                    .cursor_pointer()
                    .named("새 대화 (오른쪽 클릭: 에이전트 고르기)")
                    .on_click(move |_, _, cx| new_chat.update(cx, |frame, cx| frame.new_chat(None, cx)))
                    .context_menu(move |menu, _, cx| agent_menu(&agents, menu, cx))
                    .occlude(true),
            )
        });
        let app_button = icon_button("app-menu", IconName::Settings, 18., 34., cx)
            .rounded(px(9.))
            .cursor_pointer()
            .named("설정")
            .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSettings), cx));
        let column = || div().flex().flex_col().items_center();
        column()
            .size_full()
            .pt(px(2.))
            .pb(px(6.))
            .child(
                column()
                    .id("rail-sides")
                    .flex_initial()
                    .min_h_0()
                    .w_full()
                    .gap(px(4.))
                    .overflow_y_scroll()
                    .children(pick_folder)
                    .children(sides),
            )
            .when(self.has_folder, |d| d.child(div().flex_none().w(px(24.)).h(px(1.)).my(px(6.)).bg(t.border)))
            .child(
                column()
                    .flex_1()
                    .min_h(px(40.))
                    .w_full()
                    .pt(px(4.))
                    .pb(px(2.))
                    .gap(px(2.))
                    .when(self.has_folder, |d| {
                        d.when(!rows.is_empty(), |d| {
                            d.child(column().id("chats").flex_initial().min_h_0().w_full().gap(px(2.)).overflow_y_scroll().children(rows))
                        })
                        .children(add_chat)
                    }),
            )
            .child(column().flex_none().pt(px(4.)).child(app_button))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell_demo::{sample, session};
    use baton_model::TaskParent;
    use std::prelude::v1::test;

    fn names(rows: &[Row]) -> Vec<String> {
        let name = |row: &Row| match row {
            Row::Chat { key, .. } => key.clone(),
            Row::Task { key, .. } => format!("  {key}"),
            Row::Toggle { open, .. } => format!("  {}", if *open { "-" } else { "+" }),
        };
        rows.iter().map(name).collect()
    }

    #[test]
    fn newest_first_with_tasks_below_their_lead() {
        let state = sample();
        let shown = rows(&state, Some("codex:2"), &Unfolded::new());
        assert_eq!(
            names(&shown)[..7],
            ["claude:1", "  antigravity:t2", "  codex:t1", "  +", "codex:2", "antigravity:3", "claude:4"]
        );
        let badges = shown.iter().filter_map(|row| match row {
            Row::Chat { badge: Some(tone), active, .. } => Some((*tone, *active)),
            _ => None,
        });
        assert_eq!(badges.collect::<Vec<_>>(), [(TaskTone::Run, false), (TaskTone::Run, true), (TaskTone::Wait, false)]);
        let chats: Vec<_> = shown
            .iter()
            .filter_map(|row| match row {
                Row::Chat { key, tip, lead, .. } => Some((key.as_str(), tip.as_str(), *lead)),
                _ => None,
            })
            .take(3)
            .collect();
        assert_eq!(
            chats,
            [
                ("claude:1", "GPUI 화면으로 옮기기 · 총괄", true),
                ("codex:2", "검색이 느린 이유 찾기", false),
                ("antigravity:3", "릴리스 노트 초안을 짧고 읽기 쉽게 다듬기", false),
            ]
        );
        assert!(matches!(&shown[1], Row::Task { tip, tone: TaskTone::Done, .. } if tip == "색 토큰 옮기기 · 병합 대기"));
        assert!(matches!(&shown[2], Row::Task { tip, tone: TaskTone::Run, .. } if tip == "제목 표시줄 만들기 · 실행 중"));
    }

    #[test]
    fn drafts_and_other_folders_are_left_out_and_lone_tasks_stand_alone() {
        let mut state = AppState::new();
        state.workspace = Some("/a".into());
        let mut lone = session("c:task", "/a", 5);
        lone.parent = Some(TaskParent { key: "c:gone".into(), task_id: "t".into() });
        let draft = Session { draft: true, ..session("c:draft", "/a", 9) };
        state.sessions = vec![session("c:1", "/a", 1), lone, draft, session("c:2", "/b", 8)];
        assert_eq!(names(&rows(&state, None, &Unfolded::new())), ["c:task", "c:1"]);
        state.workspace = None;
        assert!(rows(&state, None, &Unfolded::new()).is_empty());
    }

    #[test]
    fn finished_tasks_fold_and_the_shown_one_stays_visible() {
        let mut state = AppState::new();
        state.workspace = Some("/a".into());
        state.sessions = vec![session("c:lead", "/a", 100)];
        for i in 0..12 {
            let mut task = session(&format!("c:{i}"), "/tmp", i);
            task.parent = Some(TaskParent { key: "c:lead".into(), task_id: "t".into() });
            state.sessions.push(task);
        }
        let count = |shown: Option<&str>, unfolded: &[Fold]| {
            let unfolded = unfolded.iter().map(|fold| ("c:lead".to_owned(), *fold)).collect();
            let rows = rows(&state, shown, &unfolded);
            let tasks = rows.iter().filter(|row| matches!(row, Row::Task { .. })).count();
            (tasks, rows.len() - tasks - 1)
        };
        assert_eq!(count(None, &[]), (0, 1));
        assert_eq!(count(None, &[Fold::Done]), (10, 2));
        assert_eq!(count(None, &[Fold::Done, Fold::Older]), (12, 2));
        assert_eq!(count(Some("c:11"), &[]), (10, 2));
        assert_eq!(count(Some("c:0"), &[]), (12, 2));
    }
}
