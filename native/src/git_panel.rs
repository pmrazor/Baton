//! Source control sidebar: branch switcher, commit box, staged/unstaged changes and commit history.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use baton_bridge::{Branch, Commit, GitStatus};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    spinner::Spinner,
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, CodeEvent, Doc},
    git_graph::{GraphLineKind, GraphRow, graph_width, lane_x, layout_commits},
    git_model::{
        ChangeListRow, CommitFilesState, CommitListRow, CommitPlan, CommitRefKind, GitGroupId, GitGroups, GitLetter,
        GitRow, ahead_behind_label, commit_file_letter, commit_plan, discard_message, flatten_change_rows,
        flatten_commit_rows, group_status, join_native_path, local_name_for_remote, open_doc_for_row,
        parse_commit_refs, path_in_folder, relative_time, remote_prefixes_from_branches, split_path, stage_paths,
        unstage_paths,
    },
    shell_menu::{Trigger, icon_button, tip},
    theme::{Tokens, tokens},
};

const LOG_PAGE_SIZE: usize = 100;
const CHANGE_ROW_HEIGHT: Pixels = px(24.);
const COMMIT_ROW_HEIGHT: Pixels = px(26.);
const MAC: bool = cfg!(target_os = "macos");

fn commit_placeholder() -> &'static str {
    if MAC { "커밋 메시지 (⌘Enter로 커밋)" } else { "커밋 메시지 (Ctrl+Enter로 커밋)" }
}

fn letter_color(letter: GitLetter, t: Tokens) -> Rgba {
    match letter {
        GitLetter::Modified | GitLetter::Renamed => t.warn,
        GitLetter::Added | GitLetter::Copied | GitLetter::Untracked => t.ok,
        GitLetter::Deleted | GitLetter::Conflict => t.danger,
    }
}

fn lane_color(index: usize, t: Tokens) -> Hsla {
    let palette = [t.accent, t.ok, t.brand, t.warn, t.danger, t.accent_hover, t.text_2, t.muted];
    palette[index % palette.len()].into()
}

fn now_unix_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn action_icon_button(
    id: &'static str,
    icon: IconName,
    name: &'static str,
    busy: bool,
    cx: &App,
) -> Trigger {
    let mut btn = icon_button(id, icon, 13., 22., cx).rounded(px(5.)).named(name);
    if busy {
        btn.hovered = None;
        btn.opacity(0.45)
    } else {
        btn.cursor_pointer()
    }
}

fn row_action_button(
    id: SharedString,
    icon: IconName,
    label: &'static str,
    busy: bool,
    t: Tokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(20.))
        .rounded(px(4.))
        .text_color(t.muted)
        .tooltip(tip(label))
        .when(busy, |d| d.opacity(0.45))
        .when(!busy, |d| d.cursor_pointer().hover(move |s| s.bg(t.surface_3).text_color(t.text)))
        .child(Icon::new(icon).size(px(12.5)))
}

struct FolderData {
    status: Option<GitStatus>,
    groups: GitGroups,
    branches: Vec<Branch>,
    remote_prefixes: Vec<String>,
    error: Option<String>,
    commit_message: String,
    amend: bool,
    collapsed_groups: HashSet<GitGroupId>,
    commits_open: bool,
    commits: Vec<Commit>,
    graph: Vec<GraphRow>,
    commits_loaded: bool,
    commits_has_more: bool,
    commits_error: Option<String>,
    refs_stamp: Option<String>,
    expanded_commits: HashSet<String>,
    commit_files: HashMap<String, CommitFilesState>,
    change_rows: Vec<ChangeListRow>,
    commit_rows: Vec<CommitListRow>,
}

impl Default for FolderData {
    fn default() -> Self {
        Self {
            status: None,
            groups: GitGroups::default(),
            branches: Vec::new(),
            remote_prefixes: vec!["origin".to_owned()],
            error: None,
            commit_message: String::new(),
            amend: false,
            collapsed_groups: HashSet::new(),
            commits_open: true,
            commits: Vec::new(),
            graph: Vec::new(),
            commits_loaded: false,
            commits_has_more: false,
            commits_error: None,
            refs_stamp: None,
            expanded_commits: HashSet::new(),
            commit_files: HashMap::new(),
            change_rows: Vec::new(),
            commit_rows: Vec::new(),
        }
    }
}

impl FolderData {
    fn rebuild_change_rows(&mut self) {
        self.change_rows = flatten_change_rows(&self.groups, &self.collapsed_groups);
    }

    fn rebuild_commit_rows(&mut self, loading_more: bool) {
        self.commit_rows = flatten_commit_rows(
            &self.commits,
            &self.expanded_commits,
            &self.commit_files,
            self.commits_has_more,
            loading_more,
        );
    }
}

fn paint_graph_cell(graph: GraphRow, is_merge: bool, is_head: bool, t: Tokens) -> impl IntoElement {
    let cols = graph.width.max(1);
    let width = px(graph_width(cols));
    let bg: Hsla = t.sidebar.into();
    let dot_color = lane_color(graph.color, t);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let ox = bounds.origin.x;
            let oy = bounds.origin.y;
            let h = f32::from(bounds.size.height);
            let mid = h * 0.5;
            for line in &graph.lines {
                let x1 = lane_x(line.from_lane);
                let x2 = lane_x(line.to_lane);
                let stroke = lane_color(line.color, t);
                let mut builder = PathBuilder::stroke(px(1.75));
                match line.kind {
                    GraphLineKind::Pass => {
                        builder.move_to(point(ox + px(x1), oy));
                        builder.line_to(point(ox + px(x2), oy + px(h)));
                    }
                    GraphLineKind::In => {
                        builder.move_to(point(ox + px(x1), oy));
                        builder.line_to(point(ox + px(x2), oy + px(mid)));
                    }
                    GraphLineKind::Out => {
                        builder.move_to(point(ox + px(x1), oy + px(mid)));
                        builder.line_to(point(ox + px(x2), oy + px(h)));
                    }
                    GraphLineKind::MergeIn => {
                        builder.move_to(point(ox + px(x1), oy));
                        builder.cubic_bezier_to(
                            point(ox + px(x2), oy + px(mid)),
                            point(ox + px(x1), oy + px(h * 0.35)),
                            point(ox + px(x2), oy + px(h * 0.15)),
                        );
                    }
                    GraphLineKind::BranchOut => {
                        builder.move_to(point(ox + px(x1), oy + px(mid)));
                        builder.cubic_bezier_to(
                            point(ox + px(x2), oy + px(h)),
                            point(ox + px(x1), oy + px(h * 0.85)),
                            point(ox + px(x2), oy + px(h * 0.65)),
                        );
                    }
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, stroke);
                }
            }

            let center = point(ox + px(lane_x(graph.lane)), oy + px(mid));
            let circle_bounds = |r: f32| Bounds::new(point(center.x - px(r), center.y - px(r)), size(px(r * 2.), px(r * 2.)));
            if is_head {
                let halo = dot_color.opacity(0.35);
                window.paint_quad(PaintQuad {
                    bounds: circle_bounds(5.2),
                    corner_radii: Corners::all(px(5.2)),
                    background: Hsla::transparent_black().into(),
                    border_widths: Edges::all(px(1.25)),
                    border_color: halo,
                    border_style: BorderStyle::Solid,
                });
            }
            if is_merge {
                window.paint_quad(PaintQuad {
                    bounds: circle_bounds(3.6),
                    corner_radii: Corners::all(px(3.6)),
                    background: bg.into(),
                    border_widths: Edges::all(px(1.75)),
                    border_color: dot_color,
                    border_style: BorderStyle::Solid,
                });
            } else {
                window.paint_quad(PaintQuad {
                    bounds: circle_bounds(3.4),
                    corner_radii: Corners::all(px(3.4)),
                    background: dot_color.into(),
                    border_widths: Edges::all(px(1.0)),
                    border_color: bg,
                    border_style: BorderStyle::Solid,
                });
            }
        },
    )
    .flex_none()
    .w(width)
    .h_full()
}

fn paint_graph_continuation(graph: GraphRow, t: Tokens) -> impl IntoElement {
    let max_lane = graph.outgoing.iter().map(|o| o.lane).max().unwrap_or(0);
    let cols = if graph.outgoing.is_empty() { 1 } else { max_lane + 1 };
    let width = px(graph_width(cols));
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let ox = bounds.origin.x;
            let oy = bounds.origin.y;
            let h = bounds.size.height;
            for out in &graph.outgoing {
                let x = ox + px(lane_x(out.lane));
                let mut builder = PathBuilder::stroke(px(1.75));
                builder.move_to(point(x, oy));
                builder.line_to(point(x, oy + h));
                if let Ok(path) = builder.build() {
                    window.paint_path(path, lane_color(out.color, t).opacity(0.55));
                }
            }
        },
    )
    .flex_none()
    .w(width)
    .h_full()
}

pub struct GitPanel {
    code: Entity<Code>,
    folder: Option<String>,
    folders: HashMap<String, FolderData>,
    message_input: Entity<TextareaState>,
    syncing_message: bool,
    changes_scroll: UniformListScrollHandle,
    commits_scroll: UniformListScrollHandle,
    reload_task: Option<Task<()>>,
    reload_pending: bool,
    op_task: Option<Task<()>>,
    more_task: Option<Task<()>>,
    commit_file_tasks: HashMap<(String, String), Task<()>>,
    pending_self_disk_events: Vec<String>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for GitPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.message_input.focus_handle(cx)
    }
}

impl GitPanel {
    pub fn new(code: Entity<Code>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder(commit_placeholder())
        });
        let typed = cx.subscribe_in(&message_input, window, |this, input, event: &InputEvent, window, cx| {
            match event {
                InputEvent::Change => {
                    if !this.syncing_message {
                        let text = input.read(cx).value().to_string();
                        if let Some(folder) = this.folder.clone() {
                            this.folders.entry(folder).or_default().commit_message = text;
                        }
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { secondary: true, .. } if !input.read(cx).is_composing() => {
                    this.submit_commit(window, cx);
                }
                _ => {}
            }
        });
        let observed = cx.observe_in(&code, window, |this, _, window, cx| this.on_code_changed(window, cx));
        let events = cx.subscribe_in(&code, window, |this, _, event: &CodeEvent, _, cx| {
            this.on_code_event(event, cx);
        });
        let mut this = Self {
            code,
            folder: None,
            folders: HashMap::new(),
            message_input,
            syncing_message: false,
            changes_scroll: UniformListScrollHandle::new(),
            commits_scroll: UniformListScrollHandle::new(),
            reload_task: None,
            reload_pending: false,
            op_task: None,
            more_task: None,
            commit_file_tasks: HashMap::new(),
            pending_self_disk_events: Vec::new(),
            _subscriptions: vec![typed, observed, events],
        };
        this.on_code_changed(window, cx);
        this
    }

    /// Gives the keyboard to the commit message.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.message_input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn is_busy(&self) -> bool {
        self.op_task.is_some()
    }

    fn current_data(&self) -> Option<&FolderData> {
        self.folders.get(self.folder.as_ref()?)
    }

    fn set_message_input(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.syncing_message = true;
        self.message_input.update(cx, |input, cx| input.set_value(text, window, cx));
        self.syncing_message = false;
    }

    fn on_code_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.code.read(cx).folder().map(str::to_owned);
        if next != self.folder {
            self.reload_task = None;
            self.reload_pending = false;
            self.more_task = None;
            self.folder = next.clone();
            let saved = next
                .as_ref()
                .and_then(|f| self.folders.get(f))
                .map(|d| d.commit_message.clone())
                .unwrap_or_default();
            self.set_message_input(&saved, window, cx);
            if self.folder.is_some() {
                self.request_reload(cx);
            }
            cx.notify();
        }
    }

    fn on_code_event(&mut self, event: &CodeEvent, cx: &mut Context<Self>) {
        if let CodeEvent::DiskChanged { folder } = event {
            // Remove self-emitted entry even if the active folder changed in the meantime.
            if let Some(pos) = self.pending_self_disk_events.iter().position(|f| f == folder) {
                self.pending_self_disk_events.remove(pos);
                return;
            }
            if self.folder.as_deref() == Some(folder.as_str()) {
                self.request_reload(cx);
            }
        }
    }

    /// Coalesces reload bursts: at most one reload runs and one waits behind it.
    fn request_reload(&mut self, cx: &mut Context<Self>) {
        if self.folder.is_none() {
            return;
        }
        if self.reload_task.is_some() {
            self.reload_pending = true;
            return;
        }
        self.start_reload(cx);
    }

    fn start_reload(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        let (prev_stamp, had_commits_loaded) = self
            .folders
            .get(&folder)
            .map_or((None, false), |d| (d.refs_stamp.clone(), d.commits_loaded));
        let task = cx.spawn(async move |this, cx| {
            let status_res = work.git_status(&folder).await;
            let extra = match &status_res {
                Ok(status) if status.repo => {
                    let branches_fut = work.git_branches(&folder);
                    let stamp_fut = work.git_refs_stamp(&folder);
                    let branches_res = branches_fut.await;
                    let stamp_res = stamp_fut.await;
                    let stamp = stamp_res.ok();
                    let need_log = !had_commits_loaded || stamp.as_deref() != prev_stamp.as_deref();
                    let log_res = if !status.has_commits {
                        Some(Ok(Vec::new()))
                    } else if need_log {
                        Some(work.git_log(&folder, 0, LOG_PAGE_SIZE as u32).await)
                    } else {
                        None
                    };
                    Some((branches_res, stamp, log_res))
                }
                _ => None,
            };

            let _ = this.update(cx, |this, cx| {
                if this.folder.as_deref() != Some(folder.as_str()) {
                    return;
                }
                let loading_more = this.more_task.is_some();
                let data = this.folders.entry(folder.clone()).or_default();
                match status_res {
                    Ok(status) => {
                        data.error = None;
                        if !status.repo {
                            data.groups = GitGroups::default();
                            data.branches.clear();
                            data.remote_prefixes = vec!["origin".to_owned()];
                            data.amend = false;
                            data.commits.clear();
                            data.graph.clear();
                            data.commits_loaded = false;
                            data.commits_has_more = false;
                            data.commits_error = None;
                            data.refs_stamp = None;
                            data.expanded_commits.clear();
                            data.commit_files.clear();
                        } else {
                            data.groups = group_status(&status.files);
                            if !status.has_commits {
                                data.amend = false;
                            }
                            if let Some((branches_res, stamp, log_res)) = extra {
                                if let Ok(branches) = branches_res {
                                    data.remote_prefixes = remote_prefixes_from_branches(&branches);
                                    data.branches = branches;
                                }
                                if stamp.is_some() {
                                    data.refs_stamp = stamp;
                                }
                                if let Some(log_res) = log_res {
                                    match log_res {
                                        Ok(commits) => {
                                            data.commits_has_more = commits.len() >= LOG_PAGE_SIZE;
                                            data.graph = layout_commits(&commits);
                                            data.commits = commits;
                                            data.commits_loaded = true;
                                            data.commits_error = None;
                                        }
                                        Err(err) => {
                                            data.commits_error = Some(err);
                                            data.commits_loaded = true;
                                        }
                                    }
                                }
                            }
                        }
                        data.status = Some(status);
                    }
                    Err(err) => {
                        data.error = Some(err);
                    }
                }
                data.rebuild_change_rows();
                data.rebuild_commit_rows(loading_more);
                this.reload_task = None;
                cx.notify();
                if std::mem::take(&mut this.reload_pending) {
                    this.start_reload(cx);
                }
            });
        });
        self.reload_task = Some(task);
    }

    fn run_git_op<T: 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: impl Future<Output = Result<T, String>> + 'static,
        on_ok: impl FnOnce(&mut Self, &str, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.op_task.is_some() {
            return;
        }
        let Some(folder) = self.folder.clone() else { return };
        cx.notify();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = op.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.op_task = None;
                match result {
                    Ok(value) => {
                        on_ok(this, &folder, value, window, cx);
                        this.pending_self_disk_events.push(folder.clone());
                        this.code.update(cx, |code, cx| code.disk_changed(&folder, cx));
                        if this.folder.as_deref() == Some(folder.as_str()) {
                            this.request_reload(cx);
                        }
                    }
                    Err(err) => {
                        this.code.update(cx, |code, cx| code.problem(err, cx));
                        if this.folder.as_deref() == Some(folder.as_str()) {
                            this.request_reload(cx);
                        }
                    }
                }
                cx.notify();
            });
        });
        self.op_task = Some(task);
    }

    fn init_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        self.run_git_op(window, cx, async move { work.git_init(&folder).await }, |_, _, (), _, _| {});
    }

    fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        self.run_git_op(window, cx, async move { work.git_fetch(&folder).await }, |_, _, (), _, _| {});
    }

    fn pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        self.run_git_op(window, cx, async move { work.git_pull(&folder).await }, |_, _, (), _, _| {});
    }

    fn push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        self.run_git_op(window, cx, async move { work.git_push(&folder).await }, |_, _, (), _, _| {});
    }

    fn checkout_branch(&mut self, name: String, create: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        self.run_git_op(
            window,
            cx,
            async move { work.git_checkout(&folder, &name, create).await },
            |_, _, (), _, _| {},
        );
    }

    fn branch_at(&mut self, name: String, hash: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        self.run_git_op(
            window,
            cx,
            async move { work.git_branch_at(&folder, &name, &hash).await },
            |_, _, (), _, _| {},
        );
    }

    fn stage_rows(&mut self, rows: Vec<GitRow>, window: &mut Window, cx: &mut Context<Self>) {
        let paths = stage_paths(&rows);
        if paths.is_empty() {
            return;
        }
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        self.run_git_op(
            window,
            cx,
            async move { work.git_stage(&folder, &paths).await },
            |_, _, (), _, _| {},
        );
    }

    fn unstage_rows(&mut self, rows: Vec<GitRow>, window: &mut Window, cx: &mut Context<Self>) {
        let paths = unstage_paths(&rows);
        if paths.is_empty() {
            return;
        }
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        self.run_git_op(
            window,
            cx,
            async move { work.git_unstage(&folder, &paths).await },
            |_, _, (), _, _| {},
        );
    }

    fn discard_now(&mut self, paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        self.run_git_op(
            window,
            cx,
            async move { work.git_discard(&folder, &paths).await },
            |_, _, (), _, _| {},
        );
    }

    fn confirm_discard(&mut self, rows: Vec<GitRow>, window: &mut Window, cx: &mut Context<Self>) {
        if rows.is_empty() || self.is_busy() {
            return;
        }
        let description = discard_message(&rows);
        let paths = stage_paths(&rows);
        let panel = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (panel, paths) = (panel.clone(), paths.clone());
                dialog
                    .centered()
                    .title("변경 되돌리기")
                    .description(description.clone())
                    .confirm()
                    .ok_text("되돌리기")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("취소")
                    .on_ok(move |_, window, cx| {
                        let _ = panel.update(cx, |this, cx| this.discard_now(paths.clone(), window, cx));
                        true
                    })
            });
        });
    }

    fn submit_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(data) = self.current_data() else { return };
        if !data.status.as_ref().is_some_and(|s| s.repo) {
            return;
        }
        let message = data.commit_message.trim().to_owned();
        if message.is_empty() {
            return;
        }
        let amend = data.amend;
        match commit_plan(&data.groups, amend) {
            CommitPlan::Commit => self.commit_now(message, amend, false, window, cx),
            CommitPlan::AskStageAll => self.confirm_stage_all_and_commit(message, window, cx),
            CommitPlan::Nothing => {
                self.code.update(cx, |code, cx| code.problem("커밋할 변경 사항이 없어요.", cx));
            }
        }
    }

    fn confirm_stage_all_and_commit(&mut self, message: String, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (panel, message) = (panel.clone(), message.clone());
                dialog
                    .centered()
                    .title("모두 스테이지하고 커밋")
                    .description("스테이지된 변경이 없어요. 모두 스테이지하고 커밋할까요?")
                    .confirm()
                    .ok_text("스테이지 후 커밋")
                    .cancel_text("취소")
                    .on_ok(move |_, window, cx| {
                        let _ = panel.update(cx, |this, cx| {
                            this.commit_now(message.clone(), false, true, window, cx);
                        });
                        true
                    })
            });
        });
    }

    fn commit_now(&mut self, message: String, amend: bool, stage_all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let changed_paths = if stage_all {
            self.folders
                .get(&folder)
                .map(|d| stage_paths(&d.groups.changed))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let work = self.code.read(cx).work.clone();
        let target_folder = folder.clone();
        self.run_git_op(
            window,
            cx,
            async move {
                if stage_all && !changed_paths.is_empty() {
                    work.git_stage(&target_folder, &changed_paths).await?;
                }
                work.git_commit(&target_folder, &message, amend).await
            },
            |this, folder, _hash, window, cx| {
                let data = this.folders.entry(folder.to_owned()).or_default();
                data.commit_message.clear();
                data.amend = false;
                if this.folder.as_deref() == Some(folder) {
                    this.set_message_input("", window, cx);
                }
            },
        );
    }

    fn set_amend(&mut self, checked: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let fill = {
            let data = self.folders.entry(folder).or_default();
            if checked && !data.status.as_ref().is_some_and(|s| s.has_commits) {
                return;
            }
            data.amend = checked;
            if checked && data.commit_message.trim().is_empty() {
                data.commits.first().map(|c| c.subject.clone()).inspect(|subject| {
                    data.commit_message = subject.clone();
                })
            } else {
                None
            }
        };
        if let Some(subject) = fill {
            self.set_message_input(&subject, window, cx);
        }
        cx.notify();
    }

    fn open_branch_dialog(&mut self, at_commit: Option<(String, String)>, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let panel = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("브랜치 이름"));
            let (title, description) = match &at_commit {
                Some((_, short)) => (
                    format!("{short}에서 새 브랜치 만들기"),
                    "선택한 커밋에서 새 브랜치를 만들어요.".to_owned(),
                ),
                None => (
                    "새 브랜치 만들기".to_owned(),
                    "현재 위치에서 새 브랜치를 만들고 전환해요.".to_owned(),
                ),
            };
            let submit_enter = {
                let panel = panel.clone();
                let at_commit = at_commit.clone();
                window.subscribe(&input, cx, move |input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) && !input.read(cx).is_composing() {
                        let name = input.read(cx).value().trim().to_owned();
                        if name.is_empty() {
                            return;
                        }
                        window.close_dialog(cx);
                        let _ = panel.update(cx, |this, cx| match &at_commit {
                            Some((hash, _)) => this.branch_at(name.clone(), hash.clone(), window, cx),
                            None => this.checkout_branch(name.clone(), true, window, cx),
                        });
                    }
                })
            };
            let input_for_ok = input.clone();
            let input_for_focus = input.clone();
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let _keep = &submit_enter;
                let (panel, input_ok, at_commit) = (panel.clone(), input_for_ok.clone(), at_commit.clone());
                dialog
                    .centered()
                    .title(title.clone())
                    .description(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(description.clone())
                            .child(Input::new(&input).small()),
                    )
                    .confirm()
                    .ok_text("만들기")
                    .cancel_text("취소")
                    .on_ok(move |_, window, cx| {
                        let name = input_ok.read(cx).value().trim().to_owned();
                        if name.is_empty() {
                            return false;
                        }
                        let _ = panel.update(cx, |this, cx| match &at_commit {
                            Some((hash, _)) => this.branch_at(name.clone(), hash.clone(), window, cx),
                            None => this.checkout_branch(name.clone(), true, window, cx),
                        });
                        true
                    })
            });
            window.defer(cx, move |window, cx| {
                input_for_focus.update(cx, |input, cx| input.focus(window, cx));
            });
        });
    }

    fn toggle_group(&mut self, group: GitGroupId, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let data = self.folders.entry(folder).or_default();
        if !data.collapsed_groups.remove(&group) {
            data.collapsed_groups.insert(group);
        }
        data.rebuild_change_rows();
        cx.notify();
    }

    fn toggle_commits_section(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let data = self.folders.entry(folder).or_default();
        data.commits_open = !data.commits_open;
        cx.notify();
    }

    fn open_row(&mut self, row: &GitRow, cx: &mut Context<Self>) {
        let prefix = self
            .current_data()
            .and_then(|d| d.status.as_ref())
            .map_or("", |s| s.prefix.as_str());
        let Some(doc) = open_doc_for_row(row, prefix) else { return };
        self.code.update(cx, |code, cx| code.open(doc, None, cx));
    }

    fn toggle_commit(&mut self, hash: String, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let should_fetch = {
            let loading_more = self.more_task.is_some();
            let data = self.folders.entry(folder.clone()).or_default();
            let opening = data.expanded_commits.insert(hash.clone());
            if !opening {
                data.expanded_commits.remove(&hash);
                data.rebuild_commit_rows(loading_more);
                cx.notify();
                return;
            }
            let needs_load = !matches!(
                data.commit_files.get(&hash),
                Some(CommitFilesState::Loading | CommitFilesState::Loaded(_))
            );
            if needs_load {
                data.commit_files.insert(hash.clone(), CommitFilesState::Loading);
            }
            data.rebuild_commit_rows(loading_more);
            needs_load
        };
        cx.notify();
        if !should_fetch {
            return;
        }
        let key = (folder.clone(), hash.clone());
        if self.commit_file_tasks.contains_key(&key) {
            return;
        }
        let work = self.code.read(cx).work.clone();
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = work.git_commit_files(&folder, &hash).await;
            let _ = this.update(cx, |this, cx| {
                this.commit_file_tasks.remove(&task_key);
                let loading_more = this.more_task.is_some();
                if let Some(data) = this.folders.get_mut(&folder) {
                    let state = match result {
                        Ok(files) => CommitFilesState::Loaded(files),
                        Err(err) => CommitFilesState::Error(err),
                    };
                    data.commit_files.insert(hash, state);
                    data.rebuild_commit_rows(loading_more);
                }
                if this.folder.as_deref() == Some(folder.as_str()) {
                    cx.notify();
                }
            });
        });
        self.commit_file_tasks.insert(key, task);
    }

    fn load_more_commits(&mut self, cx: &mut Context<Self>) {
        if self.more_task.is_some() {
            return;
        }
        let Some(folder) = self.folder.clone() else { return };
        let skip = {
            let Some(data) = self.folders.get_mut(&folder) else { return };
            if !data.commits_has_more {
                return;
            }
            data.rebuild_commit_rows(true);
            data.commits.len() as u32
        };
        cx.notify();
        let work = self.code.read(cx).work.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = work.git_log(&folder, skip, LOG_PAGE_SIZE as u32).await;
            let _ = this.update(cx, |this, cx| {
                this.more_task = None;
                if this.folder.as_deref() != Some(folder.as_str()) {
                    return;
                }
                let data = this.folders.entry(folder.clone()).or_default();
                match result {
                    Ok(mut next) => {
                        data.commits_has_more = next.len() >= LOG_PAGE_SIZE;
                        let mut seen: HashSet<String> = data.commits.iter().map(|c| c.hash.clone()).collect();
                        for commit in next.drain(..) {
                            if seen.insert(commit.hash.clone()) {
                                data.commits.push(commit);
                            }
                        }
                        data.graph = layout_commits(&data.commits);
                    }
                    Err(err) => {
                        this.code.update(cx, |code, cx| code.problem(err, cx));
                    }
                }
                data.rebuild_commit_rows(false);
                cx.notify();
            });
        });
        self.more_task = Some(task);
    }

    fn branch_menu(&self, menu: PopupMenu, panel: WeakEntity<Self>) -> PopupMenu {
        let branches = self.current_data().map(|d| d.branches.as_slice()).unwrap_or(&[]);
        let local: Vec<&Branch> = branches.iter().filter(|b| !b.remote).collect();
        let remote: Vec<&Branch> = branches.iter().filter(|b| b.remote).collect();
        let p_new = panel.clone();
        let mut menu = menu
            .max_w(px(300.))
            .scrollable(branches.len() > 14)
            .item(PopupMenuItem::new("새 브랜치 만들기…").icon(IconName::GitBranchPlus).on_click(
                move |_, window, cx| {
                    let _ = p_new.update(cx, |this, cx| this.open_branch_dialog(None, window, cx));
                },
            ))
            .separator()
            .label("로컬 브랜치");
        if local.is_empty() {
            menu = menu.label("브랜치가 없어요");
        } else {
            for branch in local {
                let p = panel.clone();
                let name = branch.name.clone();
                menu = menu.item(PopupMenuItem::new(branch.name.clone()).checked(branch.current).on_click(
                    move |_, window, cx| {
                        let _ = p.update(cx, |this, cx| this.checkout_branch(name.clone(), false, window, cx));
                    },
                ));
            }
        }
        if !remote.is_empty() {
            menu = menu.separator().label("원격 브랜치");
            for branch in remote {
                let p = panel.clone();
                let target = local_name_for_remote(&branch.name).to_owned();
                menu = menu.item(PopupMenuItem::new(branch.name.clone()).on_click(move |_, window, cx| {
                    let _ = p.update(cx, |this, cx| this.checkout_branch(target.clone(), false, window, cx));
                }));
            }
        }
        menu
    }

    fn row_menu(&self, menu: PopupMenu, row: GitRow, panel: WeakEntity<Self>) -> PopupMenu {
        let Some(status) = self.current_data().and_then(|d| d.status.as_ref()) else {
            return menu;
        };
        let busy = self.is_busy();
        let rel = path_in_folder(&row.file.path, &status.prefix).map(str::to_owned);
        let in_folder = rel.is_some();
        let deleted = row.letter == GitLetter::Deleted;
        let can_open = in_folder && !(deleted && row.group == GitGroupId::Changed);
        let can_diff = in_folder && !row.file.untracked && !row.file.conflicted;
        let abs_text = join_native_path(&status.repo_root, &row.file.path).display().to_string();
        let is_staged = row.group == GitGroupId::Staged;
        let is_changed = row.group == GitGroupId::Changed;

        let (rel_open, rel_diff, rel_reveal) = (rel.clone(), rel.clone(), rel);
        let (p_open, p_diff, p_act, p_discard, p_reveal) =
            (panel.clone(), panel.clone(), panel.clone(), panel.clone(), panel);
        let (r_act, r_discard) = (row.clone(), row);

        let stage_item = if is_staged {
            PopupMenuItem::new("스테이지 취소").disabled(busy).on_click(move |_, window, cx| {
                let _ = p_act.update(cx, |this, cx| this.unstage_rows(vec![r_act.clone()], window, cx));
            })
        } else {
            PopupMenuItem::new("스테이지").disabled(busy).on_click(move |_, window, cx| {
                let _ = p_act.update(cx, |this, cx| this.stage_rows(vec![r_act.clone()], window, cx));
            })
        };

        menu.item(PopupMenuItem::new("파일 열기").disabled(!can_open).on_click(move |_, _, cx| {
            if let Some(rel) = &rel_open {
                let rel = rel.clone();
                let _ = p_open.update(cx, |this, cx| {
                    this.code.update(cx, |code, cx| code.open(Doc::file(rel), None, cx));
                });
            }
        }))
        .item(PopupMenuItem::new("변경 비교").disabled(!can_diff).on_click(move |_, _, cx| {
            if let Some(rel) = &rel_diff {
                let rel = rel.clone();
                let _ = p_diff.update(cx, |this, cx| {
                    this.code.update(cx, |code, cx| code.open(Doc::diff(rel, is_staged), None, cx));
                });
            }
        }))
        .separator()
        .item(stage_item)
        .item(
            PopupMenuItem::new("되돌리기")
                .danger()
                .disabled(busy || !is_changed)
                .on_click(move |_, window, cx| {
                    let _ = p_discard.update(cx, |this, cx| this.confirm_discard(vec![r_discard.clone()], window, cx));
                }),
        )
        .separator()
        .item(PopupMenuItem::new("경로 복사").on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(abs_text.clone()));
        }))
        .item(
            PopupMenuItem::new("익스플로러에서 보기")
                .disabled(!in_folder)
                .on_click(move |_, _, cx| {
                    if let Some(rel) = &rel_reveal {
                        let rel = rel.clone();
                        let _ = p_reveal.update(cx, |this, cx| {
                            this.code.update(cx, |code, cx| code.reveal_in_tree(&rel, cx));
                        });
                    }
                }),
        )
    }

    fn commit_menu(&self, menu: PopupMenu, commit: Commit, panel: WeakEntity<Self>) -> PopupMenu {
        let busy = self.is_busy();
        let hash_copy = commit.hash.clone();
        let msg_copy = commit.subject.clone();
        let at_commit = (commit.hash, commit.short);
        menu.item(PopupMenuItem::new("해시 복사").on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(hash_copy.clone()));
        }))
        .item(PopupMenuItem::new("메시지 복사").on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(msg_copy.clone()));
        }))
        .separator()
        .item(
            PopupMenuItem::new("여기서 새 브랜치 만들기…")
                .icon(IconName::GitBranchPlus)
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    let _ = panel.update(cx, |this, cx| this.open_branch_dialog(Some(at_commit.clone()), window, cx));
                }),
        )
    }

    fn render_header(&self, status: &GitStatus, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let busy = self.is_busy();
        let branch_label = if status.branch.is_empty() { "브랜치 없음" } else { status.branch.as_str() };
        let ab = ahead_behind_label(status.ahead, status.behind);
        let panel = cx.weak_entity();

        let mut branch_btn = Trigger::new("git-branch")
            .flex_1()
            .min_w_0()
            .h(px(22.))
            .px(px(6.))
            .gap(px(5.))
            .rounded(px(5.))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_2)
            .named(branch_label.to_owned())
            .child(Icon::new(IconName::GitBranch).size(px(13.)).flex_none().text_color(t.muted))
            .child(div().min_w_0().truncate().child(branch_label.to_owned()))
            .when(!ab.is_empty(), |d| {
                d.child(div().flex_none().text_size(px(11.)).font_weight(FontWeight::NORMAL).text_color(t.muted).child(ab))
            })
            .child(Icon::new(IconName::ChevronDown).size(px(12.)).flex_none().text_color(t.muted));

        let branch_el: AnyElement = if busy {
            branch_btn.hovered = None;
            branch_btn.opacity(0.5).into_any_element()
        } else {
            branch_btn.hovered = Some((t.hover.into(), t.text.into()));
            branch_btn
                .cursor_pointer()
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, cx| match panel.upgrade() {
                    Some(view) => view.read(cx).branch_menu(menu, panel.clone()),
                    None => menu,
                })
                .into_any_element()
        };

        let refresh = action_icon_button("git-refresh", IconName::RefreshCw, "새로고침", busy, cx)
            .when(!busy, |b| b.on_click(cx.listener(|this, _, _, cx| this.request_reload(cx))));
        let fetch = action_icon_button("git-fetch", IconName::CloudDownload, "가져오기", busy, cx)
            .when(!busy, |b| b.on_click(cx.listener(|this, _, window, cx| this.fetch(window, cx))));
        let pull = action_icon_button("git-pull", IconName::ArrowDown, "당겨오기", busy, cx)
            .when(!busy, |b| b.on_click(cx.listener(|this, _, window, cx| this.pull(window, cx))));
        let push = action_icon_button("git-push", IconName::ArrowUp, "올리기", busy, cx)
            .when(!busy, |b| b.on_click(cx.listener(|this, _, window, cx| this.push(window, cx))));

        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .h(px(30.))
            .px(px(6.))
            .border_b_1()
            .border_color(t.border)
            .child(div().flex().flex_1().min_w_0().items_center().child(branch_el))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .when(busy, |d| d.child(div().px(px(2.)).child(Spinner::new().xsmall())))
                    .child(refresh)
                    .child(fetch)
                    .child(pull)
                    .child(push),
            )
    }

    fn render_commit_box(&self, status: &GitStatus, data: &FolderData, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let busy = self.is_busy();
        let msg_empty = data.commit_message.trim().is_empty();
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .w_full()
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.surface)
                    .child(
                        Textarea::new(&self.message_input)
                            .appearance(false)
                            .bordered(false)
                            .disabled(busy)
                            .text_size(px(12.5)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        Checkbox::new("git-amend")
                            .label("마지막 커밋 수정")
                            .checked(data.amend)
                            .disabled(busy || !status.has_commits)
                            .on_change(cx.listener(|this, checked: &bool, window, cx| {
                                this.set_amend(*checked, window, cx);
                            })),
                    )
                    .child(
                        Button::new("git-commit")
                            .primary()
                            .xsmall()
                            .label("커밋")
                            .disabled(busy || msg_empty)
                            .on_click(cx.listener(|this, _, window, cx| this.submit_commit(window, cx))),
                    ),
            )
    }

    fn render_change_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let busy = self.is_busy();
        let Some(data) = self.current_data() else {
            return div().into_any_element();
        };
        let Some(&item) = data.change_rows.get(ix) else {
            return div().into_any_element();
        };
        match item {
            ChangeListRow::GroupHeader(group) => {
                let rows = data.groups.rows(group);
                let count = rows.len();
                let collapsed = data.collapsed_groups.contains(&group);
                let chevron = if collapsed { IconName::ChevronRight } else { IconName::ChevronDown };
                let hover_group = SharedString::from(format!("git-group-{}", group.key_prefix()));
                let rows_for_stage = rows.to_vec();
                let rows_for_discard = rows.to_vec();
                let actions: AnyElement = match group {
                    GitGroupId::Conflicts => row_action_button(
                        SharedString::from(format!("git-group-stage-{}", group.key_prefix())),
                        IconName::Plus,
                        "모두 스테이지",
                        busy,
                        t,
                    )
                    .when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.stage_rows(rows_for_stage.clone(), window, cx);
                        }))
                    })
                    .into_any_element(),
                    GitGroupId::Staged => row_action_button(
                        SharedString::from("git-group-unstage"),
                        IconName::Minus,
                        "모두 스테이지 취소",
                        busy,
                        t,
                    )
                    .when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.unstage_rows(rows_for_stage.clone(), window, cx);
                        }))
                    })
                    .into_any_element(),
                    GitGroupId::Changed => div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            row_action_button(
                                SharedString::from("git-group-discard"),
                                IconName::Undo2,
                                "모두 되돌리기",
                                busy,
                                t,
                            )
                            .when(!busy, |b| {
                                b.on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.confirm_discard(rows_for_discard.clone(), window, cx);
                                }))
                            }),
                        )
                        .child(
                            row_action_button(
                                SharedString::from("git-group-stage-changed"),
                                IconName::Plus,
                                "모두 스테이지",
                                busy,
                                t,
                            )
                            .when(!busy, |b| {
                                b.on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.stage_rows(rows_for_stage.clone(), window, cx);
                                }))
                            }),
                        )
                        .into_any_element(),
                };
                div()
                    .id(SharedString::from(format!("git-hdr-{}", group.key_prefix())))
                    .group(hover_group.clone())
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .h(CHANGE_ROW_HEIGHT)
                    .px(px(6.))
                    .gap(px(4.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(group, cx)))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(4.))
                            .child(Icon::new(chevron).size(px(13.)).flex_none().text_color(t.muted))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_2)
                                    .truncate()
                                    .child(group.label()),
                            )
                            .child(div().flex_none().text_size(px(11.)).text_color(t.muted).child(count.to_string())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .invisible()
                            .group_hover(hover_group, |s| s.visible())
                            .child(actions),
                    )
                    .into_any_element()
            }
            ChangeListRow::File { group, index } => {
                let Some(row) = data.groups.rows(group).get(index).cloned() else {
                    return div().into_any_element();
                };
                let (name, dir) = split_path(&row.file.path);
                let (name, dir) = (name.to_owned(), dir.to_owned());
                let hover_group = SharedString::from(format!("git-file-{}", row.key));
                let row_click = row.clone();
                let row_menu_data = row.clone();
                let row_act = row.clone();
                let row_discard = row.clone();
                let panel = cx.weak_entity();
                let letter = row.letter;

                let actions: AnyElement = match group {
                    GitGroupId::Conflicts => row_action_button(
                        SharedString::from(format!("git-stage-{}", row.key)),
                        IconName::Plus,
                        "스테이지",
                        busy,
                        t,
                    )
                    .when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.stage_rows(vec![row_act.clone()], window, cx);
                        }))
                    })
                    .into_any_element(),
                    GitGroupId::Staged => row_action_button(
                        SharedString::from(format!("git-unstage-{}", row.key)),
                        IconName::Minus,
                        "스테이지 취소",
                        busy,
                        t,
                    )
                    .when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.unstage_rows(vec![row_act.clone()], window, cx);
                        }))
                    })
                    .into_any_element(),
                    GitGroupId::Changed => div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            row_action_button(
                                SharedString::from(format!("git-discard-{}", row.key)),
                                IconName::Undo2,
                                "되돌리기",
                                busy,
                                t,
                            )
                            .when(!busy, |b| {
                                b.on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.confirm_discard(vec![row_discard.clone()], window, cx);
                                }))
                            }),
                        )
                        .child(
                            row_action_button(
                                SharedString::from(format!("git-stage-{}", row.key)),
                                IconName::Plus,
                                "스테이지",
                                busy,
                                t,
                            )
                            .when(!busy, |b| {
                                b.on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.stage_rows(vec![row_act.clone()], window, cx);
                                }))
                            }),
                        )
                        .into_any_element(),
                };

                div()
                    .id(SharedString::from(format!("git-row-{}", row.key)))
                    .group(hover_group.clone())
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .h(CHANGE_ROW_HEIGHT)
                    .pl(px(18.))
                    .pr(px(8.))
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_row(&row_click, cx)))
                    .context_menu(move |menu, _, cx| match panel.upgrade() {
                        Some(view) => view.read(cx).row_menu(menu, row_menu_data.clone(), panel.clone()),
                        None => menu,
                    })
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(12.5))
                                    .text_color(t.text)
                                    .when(letter == GitLetter::Deleted, |d| d.line_through())
                                    .child(name),
                            )
                            .when(!dir.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .text_color(t.muted)
                                        .child(dir),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .invisible()
                                    .group_hover(hover_group, |s| s.visible())
                                    .child(actions),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("git-letter-{}", row.key)))
                                    .w(px(12.))
                                    .text_right()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(letter_color(letter, t))
                                    .tooltip(tip(letter.title()))
                                    .child(letter.as_str()),
                            ),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_commit_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(data) = self.current_data() else {
            return div().into_any_element();
        };
        let Some(row) = data.commit_rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        match row {
            CommitListRow::Commit { index } => {
                let Some(commit) = data.commits.get(index).cloned() else {
                    return div().into_any_element();
                };
                let graph = data.graph.get(index).cloned().unwrap_or(GraphRow {
                    lane: 0,
                    color: 0,
                    lines: Vec::new(),
                    width: 1,
                    outgoing: Vec::new(),
                });
                let badges = parse_commit_refs(&commit.refs, &data.remote_prefixes);
                let is_head = badges.iter().any(|b| b.current);
                let is_merge = commit.parents.len() > 1;
                let expanded = data.expanded_commits.contains(&commit.hash);
                let rel = relative_time(commit.time, now_unix_secs());
                let hash_toggle = commit.hash.clone();
                let commit_menu_data = commit.clone();
                let panel = cx.weak_entity();
                let row_id = SharedString::from(format!("git-commit-{}", commit.hash));

                let badge_els = badges.into_iter().map(|b| {
                    let (bg, fg, border) = match b.kind {
                        CommitRefKind::Head => (t.accent_soft, t.accent, t.accent),
                        CommitRefKind::Branch => (t.surface_2, t.text_2, t.border),
                        CommitRefKind::Remote => (t.surface_2, t.muted, t.border),
                        CommitRefKind::Tag => (t.surface_2, t.warn, t.border),
                    };
                    div()
                        .flex_none()
                        .px(px(4.))
                        .h(px(15.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(border)
                        .bg(bg)
                        .text_size(px(10.))
                        .line_height(px(13.))
                        .text_color(fg)
                        .child(b.label)
                });

                div()
                    .id(row_id)
                    .flex()
                    .items_center()
                    .w_full()
                    .h(COMMIT_ROW_HEIGHT)
                    .pr(px(8.))
                    .gap(px(5.))
                    .cursor_pointer()
                    .when(expanded, |d| d.bg(t.surface_2))
                    .hover(move |s| s.bg(t.hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_commit(hash_toggle.clone(), cx)))
                    .context_menu(move |menu, _, cx| match panel.upgrade() {
                        Some(view) => view.read(cx).commit_menu(menu, commit_menu_data.clone(), panel.clone()),
                        None => menu,
                    })
                    .child(paint_graph_cell(graph, is_merge, is_head, t))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(4.))
                            .children(badge_els)
                            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text).child(commit.subject)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(5.))
                            .text_size(px(11.))
                            .text_color(t.muted)
                            .child(div().max_w(px(72.)).truncate().child(commit.author))
                            .child(div().flex_none().child(rel)),
                    )
                    .into_any_element()
            }
            CommitListRow::CommitStatus { commit_index, text, is_error } => {
                let graph = data.graph.get(commit_index).cloned().unwrap_or(GraphRow {
                    lane: 0,
                    color: 0,
                    lines: Vec::new(),
                    width: 1,
                    outgoing: Vec::new(),
                });
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .h(COMMIT_ROW_HEIGHT)
                    .pr(px(8.))
                    .gap(px(6.))
                    .child(paint_graph_continuation(graph, t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(if is_error { t.danger } else { t.muted })
                            .child(text),
                    )
                    .into_any_element()
            }
            CommitListRow::CommitFile { commit_index, file_index } => {
                let Some(commit) = data.commits.get(commit_index) else {
                    return div().into_any_element();
                };
                let Some(CommitFilesState::Loaded(files)) = data.commit_files.get(&commit.hash) else {
                    return div().into_any_element();
                };
                let Some(file) = files.get(file_index).cloned() else {
                    return div().into_any_element();
                };
                let graph = data.graph.get(commit_index).cloned().unwrap_or(GraphRow {
                    lane: 0,
                    color: 0,
                    lines: Vec::new(),
                    width: 1,
                    outgoing: Vec::new(),
                });
                let letter = commit_file_letter(&file.status);
                let (name, dir) = split_path(&file.path);
                let (name, dir) = (name.to_owned(), dir.to_owned());
                let hash = commit.hash.clone();
                let row_id = SharedString::from(format!("git-cfile-{hash}-{file_index}"));
                let doc = Doc::commit(file.path, hash, file.orig_path);

                div()
                    .id(row_id)
                    .flex()
                    .items_center()
                    .w_full()
                    .h(COMMIT_ROW_HEIGHT)
                    .pr(px(8.))
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let doc = doc.clone();
                        this.code.update(cx, |code, cx| code.open(doc, None, cx));
                    }))
                    .child(paint_graph_continuation(graph, t))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_none().text_size(px(12.)).text_color(t.text).child(name))
                            .when(!dir.is_empty(), |d| {
                                d.child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(t.muted).child(dir))
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("git-cletter-{commit_index}-{file_index}")))
                            .flex_none()
                            .w(px(12.))
                            .text_right()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(letter_color(letter, t))
                            .tooltip(tip(letter.title()))
                            .child(letter.as_str()),
                    )
                    .into_any_element()
            }
            CommitListRow::LoadMore { loading } => {
                if loading {
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w_full()
                        .h(COMMIT_ROW_HEIGHT)
                        .gap(px(6.))
                        .text_size(px(11.5))
                        .text_color(t.muted)
                        .child(Spinner::new().xsmall())
                        .child("불러오는 중…")
                        .into_any_element()
                } else {
                    div()
                        .id("git-load-more")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w_full()
                        .h(COMMIT_ROW_HEIGHT)
                        .text_size(px(11.5))
                        .text_color(t.accent)
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.hover))
                        .on_click(cx.listener(|this, _, _, cx| this.load_more_commits(cx)))
                        .child("더 불러오기")
                        .into_any_element()
                }
            }
        }
    }

    fn render_commits_section(
        &self,
        commits_open: bool,
        commits_loaded: bool,
        commits_len: usize,
        commits_error: Option<String>,
        commit_rows_len: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let chevron = if commits_open { IconName::ChevronDown } else { IconName::ChevronRight };
        let header = div()
            .id("git-commits-header")
            .flex()
            .flex_none()
            .items_center()
            .h(px(26.))
            .px(px(6.))
            .gap(px(4.))
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_commits_section(cx)))
            .child(Icon::new(chevron).size(px(13.)).flex_none().text_color(t.muted))
            .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_2).child("커밋"))
            .child(div().text_size(px(11.)).text_color(t.muted).child(commits_len.to_string()));

        let mut section = div()
            .flex()
            .flex_col()
            .min_h_0()
            .w_full()
            .border_t_1()
            .border_color(t.border)
            .when(commits_open, |d| d.flex_1())
            .when(!commits_open, |d| d.flex_none())
            .child(header);

        if commits_open {
            let body: AnyElement = if !commits_loaded {
                div().px(px(12.)).py(px(8.)).text_size(px(12.)).text_color(t.muted).child("불러오는 중…").into_any_element()
            } else if let Some(err) = commits_error {
                div().px(px(12.)).py(px(8.)).text_size(px(12.)).text_color(t.danger).child(err).into_any_element()
            } else if commit_rows_len == 0 {
                div().px(px(12.)).py(px(8.)).text_size(px(12.)).text_color(t.muted).child("커밋이 없어요.").into_any_element()
            } else {
                uniform_list(
                    "git-commits",
                    commit_rows_len,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|ix| this.render_commit_row(ix, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.commits_scroll)
                .size_full()
                .into_any_element()
            };
            section = section.child(div().flex_1().min_h_0().w_full().child(body));
        }
        section
    }
}

impl Render for GitPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let root = div()
            .id("git-panel")
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(t.sidebar)
            .text_color(t.text);

        if self.folder.is_none() {
            return root;
        }
        let Some(data) = self.folders.get(self.folder.as_ref().unwrap()) else {
            return root.child(
                div().px(px(12.)).py(px(10.)).text_size(px(12.)).text_color(t.muted).child("불러오는 중…"),
            );
        };
        if let Some(error) = &data.error {
            return root.child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(12.))
                    .child(div().text_size(px(12.)).text_color(t.danger).child(error.clone()))
                    .child(
                        Button::new("git-retry")
                            .xsmall()
                            .label("다시 시도")
                            .on_click(cx.listener(|this, _, _, cx| this.request_reload(cx))),
                    ),
            );
        }
        let Some(status) = data.status.clone() else {
            return root.child(
                div().px(px(12.)).py(px(10.)).text_size(px(12.)).text_color(t.muted).child("불러오는 중…"),
            );
        };
        if !status.repo {
            let busy = self.is_busy();
            return root.child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(12.))
                    .child(div().text_size(px(12.5)).text_color(t.muted).child("Git 저장소가 아니에요"))
                    .child(
                        Button::new("git-init")
                            .primary()
                            .xsmall()
                            .label("저장소 만들기")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| this.init_repo(window, cx))),
                    ),
            );
        }

        let changes_empty = data.groups.is_empty();
        let change_count = data.change_rows.len();
        let commits_open = data.commits_open;
        let commits_loaded = data.commits_loaded;
        let commits_len = data.commits.len();
        let commits_error = data.commits_error.clone();
        let commit_rows_len = data.commit_rows.len();
        let header = self.render_header(&status, cx);
        let commit_box = self.render_commit_box(&status, data, cx);
        let commits_section = self.render_commits_section(
            commits_open,
            commits_loaded,
            commits_len,
            commits_error,
            commit_rows_len,
            cx,
        );

        let changes_section: Div = if changes_empty {
            div()
                .flex_none()
                .px(px(12.))
                .py(px(8.))
                .text_size(px(12.))
                .text_color(t.muted)
                .child("변경 사항이 없어요.")
        } else {
            div().flex_1().min_h_0().w_full().child(
                uniform_list(
                    "git-changes",
                    change_count,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|ix| this.render_change_row(ix, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.changes_scroll)
                .size_full()
                .py(px(2.)),
            )
        };

        root.child(header).child(commit_box).child(changes_section).child(commits_section)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        code::tests::{TempFolder, code_on},
        shell_menu::ShellAssets,
    };
    use baton_bridge::Work;
    use gpui_component::Root;
    use std::cell::Cell;
    use std::prelude::v1::test;
    use std::rc::Rc;

    fn init_repo(folder: &TempFolder) {
        folder.git(&["init", "-q", "-b", "main"]);
        folder.git(&["config", "user.name", "Test"]);
        folder.git(&["config", "user.email", "test@example.com"]);
        folder.git(&["config", "commit.gpgsign", "false"]);
    }

    fn mount(code: Entity<Code>, cx: &mut TestAppContext) -> (Entity<GitPanel>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let mut panel = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| GitPanel::new(code.clone(), window, cx));
            panel = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        (panel.unwrap(), cx)
    }

    #[gpui::test]
    fn groups_stage_unstage_and_disk_changed_without_loop(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-groups", &[("a.txt", "v1\n"), ("b.txt", "v1\n")]);
        init_repo(&folder);
        folder.git(&["add", "."]);
        folder.git(&["commit", "-q", "-m", "initial"]);
        folder.write("a.txt", "v2\n");
        folder.write("b.txt", "v2\n");
        folder.write("new.txt", "hello\n");
        folder.git(&["add", "b.txt"]);

        let code = code_on(&folder, cx);
        let disk_events = Rc::new(Cell::new(0usize));
        let disk_events_sub = disk_events.clone();
        let _sub = cx.update(|cx| {
            cx.subscribe(&code, move |_, event: &CodeEvent, _| {
                if matches!(event, CodeEvent::DiskChanged { .. }) {
                    disk_events_sub.set(disk_events_sub.get() + 1);
                }
            })
        });
        let (panel, cx) = mount(code, cx);

        let (staged, changed) = panel.read_with(cx, |p, _| {
            let d = p.current_data().unwrap();
            (
                d.groups.staged.iter().map(|r| r.file.path.clone()).collect::<Vec<_>>(),
                d.groups.changed.iter().map(|r| r.file.path.clone()).collect::<Vec<_>>(),
            )
        });
        assert_eq!(staged, ["b.txt"]);
        assert_eq!(changed, ["a.txt", "new.txt"]);

        let a_row = panel.read_with(cx, |p, _| p.current_data().unwrap().groups.changed[0].clone());
        panel.update_in(cx, |p, window, cx| p.stage_rows(vec![a_row], window, cx));
        cx.run_until_parked();
        assert_eq!(disk_events.get(), 1);
        assert!(panel.read_with(cx, |p, _| p.pending_self_disk_events.is_empty()));

        let staged_after: Vec<String> = panel.read_with(cx, |p, _| {
            p.current_data().unwrap().groups.staged.iter().map(|r| r.file.path.clone()).collect()
        });
        assert_eq!(staged_after, ["a.txt", "b.txt"]);

        let a_staged = panel.read_with(cx, |p, _| p.current_data().unwrap().groups.staged[0].clone());
        panel.update_in(cx, |p, window, cx| p.unstage_rows(vec![a_staged], window, cx));
        cx.run_until_parked();
        assert_eq!(disk_events.get(), 2);
        let changed_after: Vec<String> = panel.read_with(cx, |p, _| {
            p.current_data().unwrap().groups.changed.iter().map(|r| r.file.path.clone()).collect()
        });
        assert_eq!(changed_after, ["a.txt", "new.txt"]);
    }

    #[gpui::test]
    fn commit_empties_box_appears_in_log_amend_and_per_folder_messages(cx: &mut TestAppContext) {
        let a = TempFolder::new("git-commit-a", &[("a.txt", "v1\n")]);
        init_repo(&a);
        a.git(&["add", "."]);
        a.git(&["commit", "-q", "-m", "first commit"]);
        a.write("a.txt", "v2\n");
        a.git(&["add", "a.txt"]);

        let b = TempFolder::new("git-commit-b", &[("b.txt", "b\n")]);
        init_repo(&b);

        let code = code_on(&a, cx);
        let (panel, cx) = mount(code.clone(), cx);

        // Type draft message in folder A, switch to B, verify isolation, and switch back.
        let input = panel.read_with(cx, |p, _| p.message_input.clone());
        input.update_in(cx, |input, window, cx| input.replace_text_in_range(None, "second commit", window, cx));
        cx.run_until_parked();

        code.update(cx, |code, cx| code.set_folder(Some(b.path().to_owned()), cx));
        cx.run_until_parked();
        assert_eq!(input.read_with(cx, |i, _| i.value().to_string()), "");
        input.update_in(cx, |input, window, cx| input.replace_text_in_range(None, "draft b", window, cx));
        cx.run_until_parked();

        code.update(cx, |code, cx| code.set_folder(Some(a.path().to_owned()), cx));
        cx.run_until_parked();
        assert_eq!(input.read_with(cx, |i, _| i.value().to_string()), "second commit");

        panel.update_in(cx, |p, window, cx| p.submit_commit(window, cx));
        cx.run_until_parked();
        assert_eq!(input.read_with(cx, |i, _| i.value().to_string()), "");
        panel.read_with(cx, |p, _| {
            let d = p.current_data().unwrap();
            assert_eq!(d.commits.len(), 2);
            assert_eq!(d.graph.len(), 2);
            assert_eq!(d.commits[0].subject, "second commit");
            assert!(d.groups.is_empty());
        });

        // Toggling amend fills the last commit subject into an empty box.
        panel.update_in(cx, |p, window, cx| p.set_amend(true, window, cx));
        cx.run_until_parked();
        assert_eq!(input.read_with(cx, |i, _| i.value().to_string()), "second commit");
    }

    #[gpui::test]
    fn staged_diff_and_commit_file_set_code_front(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-open-docs", &[("a.txt", "one\n"), ("b.txt", "one\n")]);
        init_repo(&folder);
        folder.git(&["add", "."]);
        folder.git(&["commit", "-q", "-m", "initial"]);
        folder.write("a.txt", "two\n");
        folder.git(&["add", "a.txt"]);
        folder.write("b.txt", "two\n");
        folder.write("untracked.txt", "new\n");

        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code.clone(), cx);

        let (staged_row, mod_row, untracked_row, hash) = panel.read_with(cx, |p, _| {
            let d = p.current_data().unwrap();
            (
                d.groups.staged[0].clone(),
                d.groups.changed.iter().find(|r| r.file.path == "b.txt").unwrap().clone(),
                d.groups.changed.iter().find(|r| r.file.path == "untracked.txt").unwrap().clone(),
                d.commits[0].hash.clone(),
            )
        });

        panel.update(cx, |p, cx| p.open_row(&staged_row, cx));
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::diff("a.txt", true)));

        panel.update(cx, |p, cx| p.open_row(&mod_row, cx));
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::diff("b.txt", false)));

        panel.update(cx, |p, cx| p.open_row(&untracked_row, cx));
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::file("untracked.txt")));

        panel.update(cx, |p, cx| p.toggle_commit(hash.clone(), cx));
        cx.run_until_parked();
        let file = panel.read_with(cx, |p, _| match p.current_data().unwrap().commit_files.get(&hash) {
            Some(CommitFilesState::Loaded(files)) => files[0].clone(),
            other => panic!("expected loaded commit files, got {other:?}"),
        });
        let doc = Doc::commit(file.path.clone(), hash.clone(), file.orig_path.clone());
        code.update(cx, |code, cx| code.open(doc.clone(), None, cx));
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(doc));
    }

    #[gpui::test]
    fn subfolder_of_repo_gives_folder_relative_docs(cx: &mut TestAppContext) {
        let root = TempFolder::new(
            "git-subfolder",
            &[("sub/a.txt", "one\n"), ("top.txt", "top\n")],
        );
        init_repo(&root);
        root.git(&["add", "."]);
        root.git(&["commit", "-q", "-m", "initial"]);
        root.write("sub/a.txt", "two\n");
        root.write("sub/new.txt", "brand new\n");
        root.write("top.txt", "top two\n");

        let sub_path = root.0.join("sub").canonicalize().unwrap().to_str().unwrap().to_owned();
        let code = cx.new(|cx| {
            let mut code = Code::new(Work::inline());
            code.set_folder(Some(sub_path), cx);
            code
        });
        let (panel, cx) = mount(code.clone(), cx);

        let prefix = panel.read_with(cx, |p, _| p.current_data().unwrap().status.as_ref().unwrap().prefix.clone());
        assert_eq!(prefix, "sub/");

        let (sub_a, sub_new, top) = panel.read_with(cx, |p, _| {
            let ch = &p.current_data().unwrap().groups.changed;
            (
                ch.iter().find(|r| r.file.path == "sub/a.txt").unwrap().clone(),
                ch.iter().find(|r| r.file.path == "sub/new.txt").unwrap().clone(),
                ch.iter().find(|r| r.file.path == "top.txt").unwrap().clone(),
            )
        });

        panel.update_in(cx, |p, window, cx| p.stage_rows(vec![sub_a], window, cx));
        cx.run_until_parked();
        let staged_a = panel.read_with(cx, |p, _| p.current_data().unwrap().groups.staged[0].clone());
        assert_eq!(staged_a.file.path, "sub/a.txt");

        panel.update(cx, |p, cx| p.open_row(&staged_a, cx));
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::diff("a.txt", true)));

        panel.update(cx, |p, cx| p.open_row(&sub_new, cx));
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::file("new.txt")));

        panel.update(cx, |p, cx| p.open_row(&top, cx));
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::file("new.txt")));
    }

    #[gpui::test]
    fn discard_only_after_confirmation(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-discard", &[("keep.txt", "original\n")]);
        init_repo(&folder);
        folder.git(&["add", "."]);
        folder.git(&["commit", "-q", "-m", "initial"]);
        folder.write("keep.txt", "modified\n");

        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code, cx);

        let row = panel.read_with(cx, |p, _| p.current_data().unwrap().groups.changed[0].clone());
        panel.update_in(cx, |p, window, cx| p.confirm_discard(vec![row], window, cx));
        cx.run_until_parked();

        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(folder.read("keep.txt"), "modified\n");

        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        assert_eq!(folder.read("keep.txt"), "modified\n");

        panel.update_in(cx, |p, window, cx| p.discard_now(vec!["keep.txt".to_owned()], window, cx));
        cx.run_until_parked();
        assert_eq!(folder.read("keep.txt"), "original\n");
    }

    #[gpui::test]
    fn init_creates_repo_from_plain_folder(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-init", &[("hello.txt", "hi\n")]);
        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code, cx);

        assert!(!panel.read_with(cx, |p, _| p.current_data().unwrap().status.as_ref().unwrap().repo));
        panel.update_in(cx, |p, window, cx| p.init_repo(window, cx));
        cx.run_until_parked();
        assert!(panel.read_with(cx, |p, _| p.current_data().unwrap().status.as_ref().unwrap().repo));
    }

    #[gpui::test]
    fn stage_all_confirmation_when_nothing_staged(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-ask-stage-all", &[("a.txt", "v1\n")]);
        init_repo(&folder);
        folder.git(&["add", "."]);
        folder.git(&["commit", "-q", "-m", "initial"]);
        folder.write("a.txt", "v2\n");

        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code, cx);
        let input = panel.read_with(cx, |p, _| p.message_input.clone());
        input.update_in(cx, |i, window, cx| i.replace_text_in_range(None, "commit all", window, cx));
        cx.run_until_parked();

        panel.update_in(cx, |p, window, cx| p.submit_commit(window, cx));
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(panel.read_with(cx, |p, _| p.current_data().unwrap().commits.len()), 1);

        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
    }

    #[test]
    fn every_git_panel_icon_is_bundled() {
        for icon in [
            IconName::ArrowDown,
            IconName::ArrowUp,
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::CloudDownload,
            IconName::GitBranch,
            IconName::GitBranchPlus,
            IconName::Minus,
            IconName::Plus,
            IconName::RefreshCw,
            IconName::Undo2,
        ] {
            assert!(ShellAssets.load(&icon.path()).unwrap().is_some(), "{icon:?} missing");
        }
    }
}
