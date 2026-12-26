//! Source control sidebar: branch switcher, commit box, staged/unstaged changes and commit history.
//! Looks and works like `src/components/git/GitPanel.tsx`.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use baton_bridge::{Branch, Commit, GitStatus, Work};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _, Theme, WindowExt as _,
    button::ButtonVariant,
    input::{self, Input, InputEvent, InputState, Textarea, TextareaState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    spinner::Spinner,
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, CodeEvent, Doc, DocKind, is_within},
    composer::attach_to_chat,
    composer_menu::shadow,
    git_graph::{GraphLineKind, GraphRow, graph_width, lane_x, layout_commits},
    git_model::{
        ChangeListRow, CommitFilesState, CommitListRow, CommitMode, CommitPlan, CommitRefBadge, CommitRefKind,
        GIT_PANE_MIN_PX, GIT_SPLIT_DEFAULT, GitGroupId, GitGroups, GitLetter, GitRow, ahead_behind_label,
        ahead_behind_title, changed_rows, commit_file_letter, commit_plan, discard_message, drag_split_fraction,
        file_title, flatten_change_rows, flatten_commit_rows, group_status, history_count, join_native_path,
        local_name_for_remote, menu_branches, open_doc_for_row, parse_commit_refs, path_in_folder, relative_time,
        remote_prefixes_from_branches, split_path, stage_paths, unstage_paths,
    },
    shell_menu::{Trigger, icon_button, tip},
    theme::{MONO_FONT, Tokens, text, tokens},
};

const LOG_PAGE_SIZE: usize = 200;
const ROW_HEIGHT: Pixels = px(24.);
const COMMIT_FILE_HEIGHT: Pixels = px(22.);
const HEADER_HEIGHT: Pixels = px(26.);
/// How far from the end of the history, in rows, the next page is loaded.
const LOAD_AHEAD: usize = 4;
const NOTICE_TIME: Duration = Duration::from_secs(4);
const MAC: bool = cfg!(target_os = "macos");

fn commit_placeholder() -> &'static str {
    if MAC { "커밋 메시지 (⌘Enter로 커밋)" } else { "커밋 메시지 (Ctrl+Enter로 커밋)" }
}

fn letter_color(letter: GitLetter, t: Tokens) -> Rgba {
    match letter {
        GitLetter::Modified => t.warn,
        GitLetter::Added | GitLetter::Renamed | GitLetter::Copied | GitLetter::Untracked => t.ok,
        GitLetter::Deleted | GitLetter::Conflict => t.danger,
    }
}

fn lane_color(index: usize, t: Tokens) -> Hsla {
    match index % (t.git_lanes.len() + 1) {
        0 => t.accent.into(),
        lane => t.git_lanes[lane - 1].into(),
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn spinner(size: f32, color: Rgba) -> Spinner {
    Spinner::new().icon(IconName::LoaderCircle).ease(|delta| delta).with_size(px(size)).color(color.into())
}

/// A button of the head row. It turns while its command runs.
fn head_button(id: &'static str, icon: IconName, name: impl Into<SharedString>, enabled: bool, spinning: bool, cx: &App) -> Trigger {
    let t = tokens(cx);
    let mut button = if spinning {
        Trigger::new(id).size(px(22.)).justify_center().child(spinner(13., t.muted))
    } else {
        icon_button(id, icon, 13., 22., cx)
    };
    button = button.rounded(px(5.)).named(name);
    if enabled {
        button.cursor_pointer()
    } else {
        button.hovered = None;
        button.opacity(0.5)
    }
}

fn row_button(id: impl Into<ElementId>, icon: IconName, label: &'static str, enabled: bool, t: Tokens) -> Stateful<Div> {
    let id = id.into();
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(20.))
        .rounded(px(4.))
        .text_color(t.muted)
        .aria_label(label)
        .tooltip(tip(label))
        .map(|d| if enabled { d.cursor_pointer().hover(move |s| s.bg(t.hover).text_color(t.text)) } else { d.opacity(0.5) })
        // The row below must not take the click, also when the button can't.
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(Icon::new(icon).size(px(13.)))
}

/// The buttons of a row, which take room only under the pointer. `gap`: the row's.
fn row_actions(id: String, group: SharedString, gap: f32, buttons: Vec<AnyElement>) -> impl IntoElement {
    let count = buttons.len() as f32;
    div()
        .id(SharedString::from(id))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(1.))
        .w_0()
        .ml(px(-gap))
        .overflow_hidden()
        .group_hover(group, move |s| s.w(px(count * 20. + (count - 1.))).ml_0())
        .children(buttons)
}

fn count_pill(count: impl Into<SharedString>, t: Tokens) -> Div {
    div()
        .flex_none()
        .min_w(px(18.))
        .px(px(5.))
        .rounded(px(9.))
        .bg(t.hover)
        .text_center()
        .text_size(text(11.))
        .line_height(text(16.))
        .font_weight(FontWeight::NORMAL)
        .text_color(t.text_2)
        .child(count.into())
}

/// The chevron and name of a section or group.
fn section_title(label: &'static str, open: bool, t: Tokens) -> Div {
    let chevron = if open { IconName::ChevronDown } else { IconName::ChevronRight };
    div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(3.))
        .pl(px(4.))
        .text_size(text(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text_2)
        .child(
            div().flex().flex_none().justify_center().w(px(14.)).text_color(t.muted).child(Icon::new(chevron).size(px(13.))),
        )
        .child(div().min_w_0().truncate().child(label))
}

fn status_line(text: impl Into<SharedString>, color: Rgba) -> Div {
    div().flex_none().px(px(12.)).py(px(8.)).text_size(crate::theme::text(12.)).text_color(color).child(text.into())
}

/// A file's name, folder and letter, as in the changes and below a commit.
fn file_name(path: &str, letter: GitLetter, t: Tokens) -> [Div; 2] {
    let (name, dir) = split_path(path);
    [
        div()
            .flex_none()
            .max_w(relative(0.7))
            .truncate()
            .text_color(letter_color(letter, t))
            .when(letter == GitLetter::Deleted, |d| d.line_through())
            .child(name.to_owned()),
        div().flex_1().min_w_0().truncate().text_size(text(11.5)).text_color(t.muted).child(dir.to_owned()),
    ]
}

fn file_letter(letter: GitLetter, t: Tokens) -> Div {
    div()
        .flex_none()
        .w(px(12.))
        .text_center()
        .font_family(MONO_FONT)
        .text_size(text(11.5))
        .font_weight(FontWeight::BOLD)
        .text_color(letter_color(letter, t))
        .child(letter.as_str())
}

/// `.git-branch-input`: a one-line field for the name of a branch.
fn name_field(input: &Entity<InputState>, height: f32, busy: bool, t: Tokens) -> Div {
    div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .h(px(height))
        .px(px(2.))
        .rounded(px(5.))
        .border_1()
        .border_color(t.accent)
        .bg(t.surface)
        .child(Input::new(input).xsmall().appearance(false).bordered(false).disabled(busy).text_size(text(12.5)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncOp {
    Fetch,
    Pull,
    Push,
}

impl SyncOp {
    fn done(self) -> &'static str {
        match self {
            Self::Fetch => "원격 저장소에서 가져왔어요.",
            Self::Pull => "끌어왔어요.",
            Self::Push => "올렸어요.",
        }
    }
}

/// The Git command that runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
    Work,
    Sync(SyncOp),
}

/// The open list of branches below the head row.
struct BranchMenu {
    /// Chosen with the arrow keys.
    selected: Option<usize>,
    /// The name of a new branch being typed.
    creating: Option<(Entity<InputState>, Subscription)>,
    loading: bool,
    error: Option<String>,
    focus: FocusHandle,
    /// Gets the keys back.
    previous: Option<FocusHandle>,
    scroll: ScrollHandle,
    _load: Task<()>,
}

#[derive(Clone)]
enum BranchItem {
    New,
    Local { name: String, current: bool },
    Remote(String),
}

/// The name of a branch being typed below a commit.
struct BranchAt {
    hash: String,
    short: String,
    input: Entity<InputState>,
    _submit: Subscription,
}

struct FolderData {
    status: Option<GitStatus>,
    groups: GitGroups,
    branches: Vec<Branch>,
    remote_prefixes: Vec<String>,
    /// Why the status can't be read, while there is none.
    error: Option<String>,
    /// Why the last command failed, until it is closed or another one starts.
    op_error: Option<String>,
    /// What the last command did, with the timer that takes it away.
    notice: Option<(String, Task<()>)>,
    commit_message: String,
    collapsed_groups: HashSet<GitGroupId>,
    changes_open: bool,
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
    commit_list: ListState,
    branch_at: Option<BranchAt>,
}

impl Default for FolderData {
    fn default() -> Self {
        Self {
            status: None,
            groups: GitGroups::default(),
            branches: Vec::new(),
            remote_prefixes: vec!["origin".to_owned()],
            error: None,
            op_error: None,
            notice: None,
            commit_message: String::new(),
            collapsed_groups: HashSet::new(),
            changes_open: true,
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
            commit_list: ListState::new(0, ListAlignment::Top, px(240.)),
            branch_at: None,
        }
    }
}

impl FolderData {
    fn rebuild_change_rows(&mut self) {
        self.change_rows = flatten_change_rows(&self.groups, &self.collapsed_groups);
    }

    fn rebuild_commit_rows(&mut self, loading_more: bool) {
        let rows = flatten_commit_rows(
            &self.commits,
            &self.expanded_commits,
            &self.commit_files,
            self.branch_at.as_ref().map(|at| at.hash.as_str()),
            self.commits_has_more,
            loading_more,
        );
        let (old, count) = changed_rows(&self.commit_rows, &rows);
        if !old.is_empty() || count > 0 {
            self.commit_list.splice(old, count);
        }
        self.commit_rows = rows;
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
            // An SVG stroke lies on both sides of the radius, a border inside the box.
            let circle_bounds = |r: f32| Bounds::new(point(center.x - px(r), center.y - px(r)), size(px(r * 2.), px(r * 2.)));
            if is_head {
                let halo = dot_color.opacity(0.35);
                window.paint_quad(PaintQuad {
                    bounds: circle_bounds(5.825),
                    corner_radii: Corners::all(px(5.825)),
                    background: Hsla::transparent_black().into(),
                    border_widths: Edges::all(px(1.25)),
                    border_color: halo,
                    border_style: BorderStyle::Solid,
                });
            }
            if is_merge {
                window.paint_quad(PaintQuad {
                    bounds: circle_bounds(4.275),
                    corner_radii: Corners::all(px(4.275)),
                    background: bg.into(),
                    border_widths: Edges::all(px(1.75)),
                    border_color: dot_color,
                    border_style: BorderStyle::Solid,
                });
            } else {
                window.paint_quad(PaintQuad {
                    bounds: circle_bounds(4.),
                    corner_radii: Corners::all(px(4.)),
                    background: dot_color.into(),
                    border_widths: Edges::all(px(1.35)),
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
    /// The changes' part of the height, while both sections are open.
    split: f32,
    /// While the splitter is dragged: where the pointer and the splitter were at first.
    split_drag: Option<(Pixels, f32)>,
    /// Where the two sections are.
    panes: Rc<Cell<Bounds<Pixels>>>,
    branch_menu: Option<BranchMenu>,
    branch_button: Rc<Cell<Bounds<Pixels>>>,
    reload_task: Option<Task<()>>,
    reload_pending: bool,
    /// The user asked for the reload, which then reads the history again as well.
    refreshing: bool,
    op: Option<(Busy, Task<()>)>,
    more_task: Option<Task<()>>,
    commit_file_tasks: HashMap<(String, String), Task<()>>,
    pending_self_disk_events: Vec<String>,
    font_sizes: (Pixels, Pixels),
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
                    this.commit(CommitMode::Commit, window, cx);
                }
                // The box shows the focus.
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            }
        });
        let observed = cx.observe_in(&code, window, |this, _, window, cx| this.on_code_changed(window, cx));
        let events = cx.subscribe_in(&code, window, |this, _, event: &CodeEvent, _, cx| {
            this.on_code_event(event, cx);
        });
        let fonts = cx.observe_global::<Theme>(|this, cx| {
            let now = (cx.theme().font_size, cx.theme().mono_font_size);
            if now != this.font_sizes {
                this.font_sizes = now;
                for data in this.folders.values() {
                    data.commit_list.remeasure();
                }
                cx.notify();
            }
        });
        let mut this = Self {
            code,
            folder: None,
            folders: HashMap::new(),
            message_input,
            syncing_message: false,
            changes_scroll: UniformListScrollHandle::new(),
            split: GIT_SPLIT_DEFAULT,
            split_drag: None,
            panes: Rc::default(),
            branch_menu: None,
            branch_button: Rc::default(),
            reload_task: None,
            reload_pending: false,
            refreshing: false,
            op: None,
            more_task: None,
            commit_file_tasks: HashMap::new(),
            pending_self_disk_events: Vec::new(),
            font_sizes: (cx.theme().font_size, cx.theme().mono_font_size),
            _subscriptions: vec![typed, observed, events, fonts],
        };
        this.on_code_changed(window, cx);
        this
    }

    /// Gives the keyboard to the commit message.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.message_input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn is_busy(&self) -> bool {
        self.op.is_some()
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
            self.refreshing = false;
            self.more_task = None;
            self.branch_menu = None;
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

    /// The button: also reads the history again when no branch moved.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refreshing = true;
        self.request_reload(cx);
        cx.notify();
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
        let refreshing = self.refreshing;
        let task = cx.spawn(async move |this, cx| {
            let status_res = work.git_status(&folder).await;
            let extra = match &status_res {
                Ok(status) if status.repo => {
                    let branches_fut = work.git_branches(&folder);
                    let stamp_fut = work.git_refs_stamp(&folder);
                    let branches_res = branches_fut.await;
                    let stamp_res = stamp_fut.await;
                    let stamp = stamp_res.ok();
                    let need_log = refreshing || !had_commits_loaded || stamp.as_deref() != prev_stamp.as_deref();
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
                let data = this.folders.entry(folder.clone()).or_default();
                match status_res {
                    Ok(status) => {
                        data.error = None;
                        if !status.repo {
                            data.groups = GitGroups::default();
                            data.branches.clear();
                            data.remote_prefixes = vec!["origin".to_owned()];
                            data.commits.clear();
                            data.graph.clear();
                            data.commits_loaded = false;
                            data.commits_has_more = false;
                            data.commits_error = None;
                            data.refs_stamp = None;
                            data.expanded_commits.clear();
                            data.commit_files.clear();
                            data.branch_at = None;
                        } else {
                            data.groups = group_status(&status.files);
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
                                            // It would continue the list read before.
                                            this.more_task = None;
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
                    Err(err) if data.status.is_some() => data.op_error = Some(err),
                    Err(err) => data.error = Some(err),
                }
                data.rebuild_change_rows();
                data.rebuild_commit_rows(this.more_task.is_some());
                this.reload_task = None;
                this.refreshing &= this.reload_pending;
                cx.notify();
                if std::mem::take(&mut this.reload_pending) {
                    this.start_reload(cx);
                }
            });
        });
        self.reload_task = Some(task);
    }

    /// Runs one Git command at a time, keeps its error, and reads the status again afterwards.
    /// `done` gets the result, or `None` after an error.
    fn run_git_op<T: 'static>(
        &mut self,
        busy: Busy,
        folder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: impl Future<Output = Result<T, String>> + 'static,
        done: impl FnOnce(&mut Self, &str, Option<T>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.is_busy() {
            return;
        }
        self.folders.entry(folder.clone()).or_default().op_error = None;
        cx.notify();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = op.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.op = None;
                let value = match result {
                    Ok(value) => {
                        this.pending_self_disk_events.push(folder.clone());
                        this.code.update(cx, |code, cx| code.disk_changed(&folder, cx));
                        Some(value)
                    }
                    Err(err) => {
                        this.set_error(&folder, err, cx);
                        None
                    }
                };
                done(this, &folder, value, window, cx);
                if this.folder.as_deref() == Some(folder.as_str()) {
                    this.request_reload(cx);
                }
                cx.notify();
            });
        });
        self.op = Some((busy, task));
    }

    /// Runs a command on the selected folder, and says `notice` when it is done.
    fn act<F>(
        &mut self,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: impl FnOnce(Work, String) -> F,
    ) where
        F: Future<Output = Result<(), String>> + 'static,
    {
        let Some(folder) = self.folder.clone() else { return };
        let op = op(self.code.read(cx).work.clone(), folder.clone());
        self.run_git_op(Busy::Work, folder, window, cx, op, move |this, folder, done, _, cx| {
            if let (Some(()), Some(notice)) = (done, notice) {
                this.set_notice(folder, notice, cx);
            }
        });
    }

    fn set_error(&mut self, folder: &str, text: impl Into<String>, cx: &mut Context<Self>) {
        self.folders.entry(folder.to_owned()).or_default().op_error = Some(text.into());
        cx.notify();
    }

    fn set_notice(&mut self, folder: &str, text: impl Into<String>, cx: &mut Context<Self>) {
        let key = folder.to_owned();
        let clear = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TIME).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(data) = this.folders.get_mut(&key) {
                    data.notice = None;
                    cx.notify();
                }
            });
        });
        self.folders.entry(folder.to_owned()).or_default().notice = Some((text.into(), clear));
        cx.notify();
    }

    fn init_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.act(Some("저장소를 만들었어요.".into()), window, cx, |work, folder| async move {
            work.git_init(&folder).await
        });
    }

    /// Runs the first of `ops`, then the others, whether or not it worked: a branch without an
    /// upstream has nothing to pull, but can be pushed.
    fn sync(&mut self, folder: String, ops: &'static [SyncOp], window: &mut Window, cx: &mut Context<Self>) {
        let [op, rest @ ..] = ops else { return };
        let work = self.code.read(cx).work.clone();
        let target = folder.clone();
        let running = async move {
            match op {
                SyncOp::Fetch => work.git_fetch(&target).await,
                SyncOp::Pull => work.git_pull(&target).await,
                SyncOp::Push => work.git_push(&target).await,
            }
        };
        self.run_git_op(Busy::Sync(*op), folder, window, cx, running, move |this, folder, done, window, cx| {
            if done.is_some() {
                this.set_notice(folder, op.done(), cx);
            }
            this.sync(folder.to_owned(), rest, window, cx);
        });
    }

    fn checkout_branch(&mut self, name: String, create: bool, window: &mut Window, cx: &mut Context<Self>) {
        let notice = if create { format!("'{name}' 브랜치를 만들었어요.") } else { format!("'{name}' 브랜치로 바꿨어요.") };
        self.act(Some(notice), window, cx, |work, folder| async move { work.git_checkout(&folder, &name, create).await });
    }

    fn stage_rows(&mut self, rows: Vec<GitRow>, window: &mut Window, cx: &mut Context<Self>) {
        let paths = stage_paths(&rows);
        if !paths.is_empty() {
            self.act(None, window, cx, |work, folder| async move { work.git_stage(&folder, &paths).await });
        }
    }

    fn unstage_rows(&mut self, rows: Vec<GitRow>, window: &mut Window, cx: &mut Context<Self>) {
        let paths = unstage_paths(&rows);
        if !paths.is_empty() {
            self.act(None, window, cx, |work, folder| async move { work.git_unstage(&folder, &paths).await });
        }
    }

    fn discard_now(&mut self, rows: &[GitRow], window: &mut Window, cx: &mut Context<Self>) {
        let paths = stage_paths(rows);
        let Some(folder) = self.folder.clone().filter(|_| !paths.is_empty()) else { return };
        let prefix = self.prefix().to_owned();
        let trashed: Vec<String> = rows
            .iter()
            .filter(|row| row.file.untracked)
            .filter_map(|row| path_in_folder(&row.file.path, &prefix))
            .map(|path| path.trim_end_matches('/').to_owned())
            .collect();
        let work = self.code.read(cx).work.clone();
        let target = folder.clone();
        let running = async move { work.git_discard(&target, &paths).await };
        self.run_git_op(Busy::Work, folder, window, cx, running, move |this, folder, done, _, cx| {
            if done.is_some() {
                this.close_trashed(folder, &trashed, cx);
            }
        });
    }

    /// Closes the tabs of files that are gone, except the ones with unsaved changes.
    fn close_trashed(&mut self, folder: &str, paths: &[String], cx: &mut Context<Self>) {
        self.code.update(cx, |code, cx| {
            let gone = |doc: &Doc| {
                matches!(doc.kind, DocKind::File | DocKind::Diff { .. }) && paths.iter().any(|path| is_within(&doc.path, path))
            };
            let tabs = code.all().filter(|(at, open)| *at == folder && !open.dirty && gone(&open.doc));
            let docs: Vec<Doc> = tabs.map(|(_, open)| open.doc.clone()).collect();
            for doc in docs {
                code.close_now(folder, &doc, cx);
            }
        });
    }

    fn confirm_discard(&mut self, rows: Vec<GitRow>, window: &mut Window, cx: &mut Context<Self>) {
        if rows.is_empty() || self.is_busy() {
            return;
        }
        let description = discard_message(&rows);
        let panel = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (panel, rows) = (panel.clone(), rows.clone());
                dialog
                    .centered()
                    .title("변경 되돌리기")
                    .description(description.clone())
                    .confirm()
                    .ok_text("되돌리기")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("취소")
                    .on_ok(move |_, window, cx| {
                        let _ = panel.update(cx, |this, cx| this.discard_now(&rows, window, cx));
                        true
                    })
            });
        });
    }

    /// The button commits what is staged; the menu next to it adds the variants: stage everything
    /// first, amend the last commit, or push or sync afterwards.
    fn commit(&mut self, mode: CommitMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let (Some(folder), Some(data)) = (self.folder.clone(), self.current_data()) else { return };
        if !data.status.as_ref().is_some_and(|s| s.repo) {
            return;
        }
        match commit_plan(&data.groups, &data.commit_message, mode) {
            Ok(CommitPlan::Commit) => self.commit_now(mode, false, window, cx),
            Ok(CommitPlan::StageAll) => self.commit_now(mode, true, window, cx),
            Ok(CommitPlan::AskStageAll) => self.confirm_stage_all_and_commit(mode, window, cx),
            Err(reason) => self.set_error(&folder, reason, cx),
        }
    }

    fn confirm_stage_all_and_commit(&mut self, mode: CommitMode, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let panel = panel.clone();
                dialog
                    .centered()
                    .title("커밋")
                    .description("스테이징된 변경이 없어요. 모두 스테이징하고 커밋할까요?")
                    .confirm()
                    .ok_text("모두 스테이징하고 커밋")
                    .cancel_text("취소")
                    .on_ok(move |_, window, cx| {
                        let _ = panel.update(cx, |this, cx| this.commit_now(mode, true, window, cx));
                        true
                    })
            });
        });
    }

    fn commit_now(&mut self, mode: CommitMode, stage_all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(folder), Some(data)) = (self.folder.clone(), self.current_data()) else { return };
        let message = data.commit_message.clone();
        let changed_paths = if stage_all { stage_paths(&data.groups.changed) } else { Vec::new() };
        let amend = mode == CommitMode::Amend;
        let work = self.code.read(cx).work.clone();
        let target = folder.clone();
        let running = async move {
            if !changed_paths.is_empty() {
                work.git_stage(&target, &changed_paths).await?;
            }
            work.git_commit(&target, &message, amend).await
        };
        self.run_git_op(Busy::Work, folder, window, cx, running, move |this, folder, hash, window, cx| {
            let Some(hash) = hash else { return };
            this.folders.entry(folder.to_owned()).or_default().commit_message.clear();
            if this.folder.as_deref() == Some(folder) {
                this.set_message_input("", window, cx);
            }
            let notice = if amend { format!("마지막 커밋을 수정했어요 ({hash})") } else { format!("커밋했어요 ({hash})") };
            this.set_notice(folder, notice, cx);
            let next: &'static [SyncOp] = match mode {
                CommitMode::Push => &[SyncOp::Push],
                CommitMode::Sync => &[SyncOp::Pull, SyncOp::Push],
                _ => &[],
            };
            this.sync(folder.to_owned(), next, window, cx);
        });
    }

    fn prefix(&self) -> &str {
        self.current_data().and_then(|d| d.status.as_ref()).map_or("", |s| s.prefix.as_str())
    }

    fn toggle_branch_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.branch_menu.is_some() {
            return self.close_branch_menu(window, cx);
        }
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        let load = cx.spawn(async move |this, cx| {
            let result = work.git_branches(&folder).await;
            let _ = this.update(cx, |this, cx| {
                let Some(menu) = &mut this.branch_menu else { return };
                menu.loading = false;
                match result {
                    Ok(branches) => {
                        let data = this.folders.entry(folder).or_default();
                        data.remote_prefixes = remote_prefixes_from_branches(&branches);
                        data.branches = branches;
                    }
                    Err(err) => menu.error = Some(err),
                }
                cx.notify();
            });
        });
        let menu = BranchMenu {
            selected: None,
            creating: None,
            loading: true,
            error: None,
            focus: cx.focus_handle(),
            previous: window.focused(cx),
            scroll: ScrollHandle::new(),
            _load: load,
        };
        menu.focus.focus(window, cx);
        self.branch_menu = Some(menu);
        cx.notify();
    }

    fn close_branch_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(previous) = self.branch_menu.take().and_then(|menu| menu.previous) {
            previous.focus(window, cx);
        }
        cx.notify();
    }

    fn branch_items(&self) -> Vec<BranchItem> {
        let (locals, remotes) = menu_branches(self.current_data().map_or(&[], |d| d.branches.as_slice()));
        let locals = locals.into_iter().map(|b| BranchItem::Local { name: b.name.clone(), current: b.current });
        let remotes = remotes.into_iter().map(|b| BranchItem::Remote(b.name.clone()));
        std::iter::once(BranchItem::New).chain(locals).chain(remotes).collect()
    }

    fn pick_branch(&mut self, item: &BranchItem, window: &mut Window, cx: &mut Context<Self>) {
        let name = match item {
            BranchItem::New => return self.name_new_branch(window, cx),
            BranchItem::Local { name, current: false } => name.clone(),
            BranchItem::Local { .. } => return self.close_branch_menu(window, cx),
            BranchItem::Remote(name) => local_name_for_remote(name).to_owned(),
        };
        self.close_branch_menu(window, cx);
        self.checkout_branch(name, false, window, cx);
    }

    fn name_new_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.branch_menu else { return };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("새 브랜치 이름 (Enter로 만들기)"));
        let submit = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| {
            if !matches!(event, InputEvent::PressEnter { .. }) || input.read(cx).is_composing() {
                return;
            }
            let name = input.read(cx).value().trim().to_owned();
            if !name.is_empty() {
                this.close_branch_menu(window, cx);
                this.checkout_branch(name, true, window, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        menu.creating = Some((input, submit));
        cx.notify();
    }

    fn branch_menu_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.branch_items().len();
        let Some(menu) = self.branch_menu.as_mut().filter(|menu| menu.creating.is_none()) else { return };
        match event.keystroke.key.as_str() {
            "escape" => self.close_branch_menu(window, cx),
            "down" => menu.selected = Some(menu.selected.map_or(0, |at| (at + 1) % count)),
            "up" => menu.selected = Some(menu.selected.map_or(count - 1, |at| (at + count - 1) % count)),
            "enter" => {
                if let Some(item) = menu.selected.and_then(|at| self.branch_items().get(at).cloned()) {
                    self.pick_branch(&item, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Asks for the name of a branch in a row below the commit.
    fn name_branch_at(&mut self, hash: String, short: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(format!("{short}에서 새 브랜치 이름 (Enter)")));
        let submit = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) && !input.read(cx).is_composing() {
                this.submit_branch_at(window, cx);
            }
        });
        let loading_more = self.more_task.is_some();
        let data = self.folders.entry(folder).or_default();
        data.branch_at = Some(BranchAt { hash, short, input: input.clone(), _submit: submit });
        data.rebuild_commit_rows(loading_more);
        cx.notify();
        // The menu that asked for it gives the focus back first.
        window.defer(cx, move |window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
    }

    fn cancel_branch_at(&mut self, folder: &str, cx: &mut Context<Self>) {
        let loading_more = self.more_task.is_some();
        if let Some(data) = self.folders.get_mut(folder) {
            data.branch_at = None;
            data.rebuild_commit_rows(loading_more);
            cx.notify();
        }
    }

    fn submit_branch_at(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(folder), Some(at)) = (self.folder.clone(), self.current_data().and_then(|d| d.branch_at.as_ref())) else {
            return;
        };
        let name = at.input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let notice = format!("'{name}' 브랜치를 만들었어요 ({}).", at.short);
        let hash = at.hash.clone();
        let work = self.code.read(cx).work.clone();
        let target = folder.clone();
        let running = async move { work.git_branch_at(&target, &name, &hash).await };
        self.run_git_op(Busy::Work, folder, window, cx, running, move |this, folder, done, _, cx| {
            if done.is_some() {
                this.set_notice(folder, notice, cx);
                this.cancel_branch_at(folder, cx);
            }
        });
    }

    fn drag_split(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((from, start)) = self.split_drag else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            self.split_drag = None;
            return cx.notify();
        }
        self.move_split(start, f32::from(event.position.y - from), cx);
    }

    fn move_split(&mut self, start: f32, by: f32, cx: &mut Context<Self>) {
        // All but the splitter itself.
        let height = f32::from(self.panes.get().size.height) - 1.;
        let split = drag_split_fraction(start, by, height, GIT_PANE_MIN_PX);
        if split != self.split {
            self.split = split;
            cx.notify();
        }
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

    fn toggle_changes_section(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let data = self.folders.entry(folder).or_default();
        data.changes_open = !data.changes_open;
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
                        data.commits_error = None;
                    }
                    Err(err) => data.commits_error = Some(err),
                }
                data.rebuild_commit_rows(false);
                cx.notify();
            });
        });
        self.more_task = Some(task);
    }

    /// `커밋 옵션`, below the arrow next to the button.
    fn commit_options(&self, menu: PopupMenu, panel: WeakEntity<Self>) -> PopupMenu {
        let Some(data) = self.current_data() else { return menu };
        let has_commits = data.status.as_ref().is_some_and(|s| s.has_commits);
        CommitMode::GROUPS.into_iter().enumerate().fold(menu.min_w(px(210.)), |menu, (at, group)| {
            let menu = if at > 0 { menu.separator() } else { menu };
            group.iter().fold(menu, |menu, &mode| {
                let panel = panel.clone();
                let item = match mode {
                    CommitMode::Commit => PopupMenuItem::element(move |_, cx| {
                        let shortcut = if MAC { "⌘Enter" } else { "Ctrl+Enter" };
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .justify_between()
                            .child(mode.label())
                            .child(div().text_size(text(11.5)).text_color(tokens(cx).muted).child(shortcut))
                    })
                    .accessibility_label(mode.label()),
                    _ => PopupMenuItem::new(mode.label()),
                };
                menu.item(item.disabled(!mode.is_enabled(&data.groups, has_commits)).on_click(move |_, window, cx| {
                    let _ = panel.update(cx, |this, cx| this.commit(mode, window, cx));
                }))
            })
        })
    }

    fn row_menu(&self, menu: PopupMenu, row: GitRow, panel: WeakEntity<Self>) -> PopupMenu {
        let Some(status) = self.current_data().and_then(|d| d.status.as_ref()) else {
            return menu;
        };
        let busy = self.is_busy();
        let rel = path_in_folder(&row.file.path, &status.prefix).map(str::to_owned);
        let in_folder = rel.is_some();
        let gone = row.letter == GitLetter::Deleted && row.group == GitGroupId::Changed;
        let abs_text = join_native_path(&status.repo_root, &row.file.path).display().to_string();
        let (group, rel_reveal) = (row.group, rel.clone());

        let act = |run: fn(&mut Self, GitRow, &mut Window, &mut Context<Self>)| {
            let (panel, row) = (panel.clone(), row.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = panel.update(cx, |this, cx| run(this, row.clone(), window, cx));
            }
        };
        let stage = match group {
            GitGroupId::Staged => PopupMenuItem::new("스테이징 취소")
                .on_click(act(|this, row, window, cx| this.unstage_rows(vec![row], window, cx))),
            _ => PopupMenuItem::new(stage_label(group))
                .on_click(act(|this, row, window, cx| this.stage_rows(vec![row], window, cx))),
        };
        let code = self.code.clone();
        let revealing = self.code.clone();
        let attached = abs_text.clone();
        menu.min_w(px(210.))
            .item(PopupMenuItem::new("변경 보기").disabled(!in_folder).on_click(act(|this, row, _, cx| this.open_row(&row, cx))))
            .item(stage.disabled(busy))
            .item(
                PopupMenuItem::new("변경 되돌리기")
                    .danger()
                    .disabled(busy || group != GitGroupId::Changed)
                    .on_click(act(|this, row, window, cx| this.confirm_discard(vec![row], window, cx))),
            )
            .separator()
            .item(PopupMenuItem::new("파일 열기").disabled(!in_folder || gone).on_click(move |_, _, cx| {
                if let Some(rel) = &rel {
                    code.update(cx, |code, cx| code.open(Doc::file(rel.clone()), None, cx));
                }
            }))
            .item(PopupMenuItem::new("경로 복사").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(abs_text.clone()));
            }))
            .item(
                PopupMenuItem::new("채팅에 첨부")
                    .disabled(gone)
                    .on_click(move |_, _, cx| attach_to_chat(vec![PathBuf::from(&attached)], cx)),
            )
            .item(PopupMenuItem::new("익스플로러에서 보기").disabled(!in_folder).on_click(move |_, _, cx| {
                if let Some(rel) = &rel_reveal {
                    revealing.update(cx, |code, cx| code.reveal_in_tree(rel, cx));
                }
            }))
    }

    fn commit_menu(&self, menu: PopupMenu, commit: Commit, panel: WeakEntity<Self>) -> PopupMenu {
        let copy = |text: String, notice: String| {
            let panel = panel.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                let _ = panel.update(cx, |this, cx| {
                    if let Some(folder) = this.folder.clone() {
                        this.set_notice(&folder, notice.clone(), cx);
                    }
                });
            }
        };
        let copy_hash = copy(commit.hash.clone(), format!("커밋 해시를 복사했어요 ({})", commit.short));
        let copy_message = copy(commit.subject, "커밋 메시지를 복사했어요.".to_owned());
        let (hash, short) = (commit.hash, commit.short);
        menu.min_w(px(210.))
            .item(PopupMenuItem::new("해시 복사").on_click(copy_hash))
            .item(PopupMenuItem::new("메시지 복사").on_click(copy_message))
            .separator()
            .item(PopupMenuItem::new("이 커밋에서 브랜치 만들기…").on_click(move |_, window, cx| {
                let _ = panel.update(cx, |this, cx| this.name_branch_at(hash.clone(), short.clone(), window, cx));
            }))
    }

    fn render_header(&self, status: &GitStatus, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let busy = self.is_busy();
        let running = self.op.as_ref().map(|(busy, _)| *busy);
        let (title, label) = if status.detached {
            (format!("분리된 HEAD ({})", status.branch), format!("{} (분리됨)", status.branch))
        } else {
            (format!("브랜치: {}", status.branch), status.branch.clone())
        };

        let area = self.branch_button.clone();
        let mut branch = Trigger::new("git-branch")
            .relative()
            .flex_initial()
            .min_w_0()
            .h(px(22.))
            .px(px(5.))
            .gap(px(4.))
            .rounded(px(5.))
            .text_size(text(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_2)
            .named(title)
            .child(Icon::new(IconName::GitBranch).size(px(13.)).flex_none().text_color(t.muted))
            .child(div().min_w_0().truncate().child(label))
            .child(Icon::new(IconName::ChevronDown).size(px(12.)).flex_none().text_color(t.muted))
            .child(canvas(move |bounds, _, _| area.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full());
        if busy {
            branch = branch.opacity(0.6);
        } else {
            branch.hovered = Some((t.hover.into(), t.text.into()));
            branch = branch
                .when(self.branch_menu.is_some(), |d| d.bg(t.hover).text_color(t.text))
                .cursor_pointer()
                .on_click(cx.listener(|this, _, window, cx| this.toggle_branch_menu(window, cx)));
        }

        let ab = ahead_behind_label(status.ahead, status.behind);
        let ab = (!ab.is_empty()).then(|| {
            div()
                .id("git-ahead-behind")
                .flex_none()
                .text_size(text(11.5))
                .text_color(t.muted)
                .tooltip(tip(ahead_behind_title(status.ahead, status.behind, status.upstream.as_deref())))
                .child(ab)
        });

        let refresh = head_button("git-refresh", IconName::RefreshCw, "새로고침", !self.refreshing, self.refreshing, cx)
            .when(!self.refreshing, |b| b.on_click(cx.listener(|this, _, _, cx| this.refresh(cx))));
        let push_name = if status.upstream.is_some() { "올리기 (push)" } else { "올리기 (push, 원격 브랜치를 만들어요)" };
        let sync = |id, icon, name: &'static str, op: SyncOp, ops: &'static [SyncOp]| {
            head_button(id, icon, name, !busy, running == Some(Busy::Sync(op)), cx).when(!busy, |b| {
                b.on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(folder) = this.folder.clone() {
                        this.sync(folder, ops, window, cx);
                    }
                }))
            })
        };
        let fetch = sync("git-fetch", IconName::CloudDownload, "가져오기 (fetch)", SyncOp::Fetch, &[SyncOp::Fetch]);
        let pull = sync("git-pull", IconName::ArrowDownToLine, "끌어오기 (pull)", SyncOp::Pull, &[SyncOp::Pull]);
        let push = sync("git-push", IconName::ArrowUpFromLine, push_name, SyncOp::Push, &[SyncOp::Push]);

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .h(px(30.))
            .px(px(6.))
            .border_b_1()
            .border_color(t.border)
            .child(branch)
            .children(ab)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .ml_auto()
                    .child(refresh)
                    .child(fetch)
                    .child(pull)
                    .child(push),
            )
    }

    /// The list of branches is part of the panel, not a floating menu, so it is as wide as the panel.
    fn render_branch_menu(&self, menu: &BranchMenu, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let item = |id: String, selected: bool| {
            let selector = id.clone();
            div()
                .id(SharedString::from(id))
                .debug_selector(move || selector.clone())
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                .h(px(24.))
                .px(px(6.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(selected, |d| d.bg(t.hover))
                .hover(move |s| s.bg(t.hover))
        };
        let title = |text: &'static str| {
            div().flex_none().px(px(6.)).pt(px(6.)).pb(px(2.)).text_size(crate::theme::text(11.)).text_color(t.muted).child(text)
        };
        let check = |shown: bool| {
            div().flex().flex_none().w(px(13.)).when(shown, |d| d.child(Icon::new(IconName::Check).size(px(13.))))
        };
        let name_of = |name: String| div().min_w_0().truncate().child(name);

        let mut rows: Vec<AnyElement> = Vec::new();
        let mut selected_child = None;
        let items = self.branch_items();
        let (mut locals, mut remotes) = (false, false);
        for (ix, branch) in items.into_iter().enumerate() {
            let selected = menu.selected == Some(ix);
            let row = match &branch {
                BranchItem::New => match &menu.creating {
                    Some((input, _)) => {
                        let escaped = input.clone();
                        rows.push(
                            div()
                                .flex()
                                .flex_none()
                                .capture_action(cx.listener(move |this, _: &input::Escape, window, cx| {
                                    // While composing, Escape is for the input method.
                                    if !escaped.read(cx).is_composing() {
                                        cx.stop_propagation();
                                        if let Some(menu) = &mut this.branch_menu {
                                            menu.creating = None;
                                            menu.focus.focus(window, cx);
                                        }
                                        cx.notify();
                                    }
                                }))
                                .child(name_field(input, 24., false, t))
                                .into_any_element(),
                        );
                        continue;
                    }
                    None => item("git-branch-new".into(), selected)
                        .text_color(t.text_2)
                        .child(Icon::new(IconName::Plus).size(px(13.)).flex_none())
                        .child(name_of("새 브랜치…".into())),
                },
                BranchItem::Local { name, current } => {
                    if !std::mem::replace(&mut locals, true) {
                        rows.push(title("브랜치").into_any_element());
                    }
                    item(format!("git-branch-{name}"), selected)
                        .when(*current, |d| d.text_color(t.accent).font_weight(FontWeight::MEDIUM))
                        .child(check(*current))
                        .child(name_of(name.clone()))
                }
                BranchItem::Remote(name) => {
                    if !std::mem::replace(&mut remotes, true) {
                        rows.push(title("원격 브랜치").into_any_element());
                    }
                    item(format!("git-remote-{name}"), selected)
                        .tooltip(tip(format!("{name}을(를) 따라가는 로컬 브랜치로 바꿔요")))
                        .child(check(false))
                        .child(name_of(name.clone()))
                }
            };
            if selected {
                selected_child = Some(rows.len());
            }
            let row = row.on_click(cx.listener(move |this, _, window, cx| this.pick_branch(&branch, window, cx)));
            rows.push(row.into_any_element());
        }
        let note = |text: String, color| div().flex_none().p(px(6.)).text_size(crate::theme::text(12.)).text_color(color).child(text);
        if let Some(error) = &menu.error {
            rows.push(note(error.clone(), t.danger).into_any_element());
        } else if menu.loading && !locals && !remotes {
            rows.push(note("불러오는 중...".into(), t.muted).into_any_element());
        }
        if let Some(ix) = selected_child {
            menu.scroll.scroll_to_item(ix);
        }

        let button = self.branch_button.clone();
        div()
            .id("git-branch-menu")
            .debug_selector(|| "git-branch-menu".into())
            .track_focus(&menu.focus)
            .track_scroll(&menu.scroll)
            .on_key_down(cx.listener(Self::branch_menu_key))
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                // A press on the button closes the menu by itself.
                if !button.get().contains(&event.position) {
                    this.branch_menu = None;
                    cx.notify();
                }
            }))
            .flex()
            .flex_col()
            .flex_none()
            .max_h(px(260.))
            .overflow_y_scroll()
            .mx(px(6.))
            .my(px(4.))
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .shadow(shadow(cx))
            .text_size(text(12.5))
            .children(rows)
    }

    fn render_error(&self, error: String, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        div()
            .flex()
            .flex_none()
            .items_start()
            .justify_between()
            .gap(px(6.))
            .pt(px(6.))
            .pr(px(8.))
            .pb(px(6.))
            .pl(px(10.))
            .border_b_1()
            .border_color(t.border)
            .bg(t.danger_soft)
            .text_color(t.danger)
            .text_size(text(11.5))
            .line_height(relative(1.4))
            .child(div().flex_1().min_w_0().child(error))
            .child(
                div()
                    .id("git-error-close")
                    .debug_selector(|| "git-error-close".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(18.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.hover))
                    .aria_label("오류 닫기")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(data) = this.folder.as_ref().and_then(|f| this.folders.get_mut(f)) {
                            data.op_error = None;
                            cx.notify();
                        }
                    }))
                    .child(Icon::new(IconName::Close).size(px(12.))),
            )
    }

    fn render_commit_box(&self, data: &FolderData, focused: bool, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let busy = self.is_busy();
        let working = self.op.as_ref().is_some_and(|(busy, _)| *busy == Busy::Work);
        let can_commit = !busy && !data.groups.is_empty();
        let half = |id: &'static str, enabled: bool| {
            let mut half = Trigger::new(id).h(px(22.)).justify_center().bg(t.accent).text_color(t.on_accent);
            if enabled {
                half.hovered = Some((t.accent_hover.into(), t.on_accent.into()));
                half.cursor_pointer()
            } else {
                half.opacity(0.5)
            }
        };
        let commit = half("git-commit", can_commit)
            .flex_1()
            .min_w_0()
            .rounded_l(px(6.))
            .gap(px(4.))
            .text_size(text(12.))
            .when(can_commit, |d| {
                d.on_click(cx.listener(|this, _, window, cx| this.commit(CommitMode::Commit, window, cx)))
            })
            .child(match working {
                true => spinner(13., t.on_accent).into_any_element(),
                false => Icon::new(IconName::Check).size(px(13.)).into_any_element(),
            })
            .child("커밋");
        let more = half("git-commit-more", !busy)
            .w(px(26.))
            .rounded_r(px(6.))
            .named("커밋 옵션")
            .child(Icon::new(IconName::ChevronDown).size(px(14.)));
        let panel = cx.weak_entity();
        let more = if busy {
            more.into_any_element()
        } else {
            more.dropdown_menu(move |menu, _, cx| match panel.upgrade() {
                Some(view) => view.read(cx).commit_options(menu, panel.clone()),
                None => menu,
            })
            .into_any_element()
        };

        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(8.))
            .p(px(8.))
            .border_b_1()
            .border_color(t.border)
            .child(
                // The field itself has 4 of the 7 px at the sides.
                div()
                    .debug_selector(|| "git-message".into())
                    .w_full()
                    .px(px(3.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if focused { t.accent } else { t.border })
                    .bg(t.surface)
                    .child(
                        Textarea::new(&self.message_input)
                            .xsmall()
                            .appearance(false)
                            .bordered(false)
                            .aria_label("커밋 메시지")
                            .text_size(text(12.5))
                            .line_height(relative(1.45)),
                    ),
            )
            .child(div().flex().gap(px(1.)).child(commit).child(more))
    }

    fn render_group_row(&self, data: &FolderData, group: GitGroupId, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let enabled = !self.is_busy();
        let rows = data.groups.rows(group);
        let key = group.key_prefix();
        let hover_group = SharedString::from(format!("git-group-{key}"));
        let act = |id: String, icon, label, run: fn(&mut Self, Vec<GitRow>, &mut Window, &mut Context<Self>), cx: &mut Context<Self>| {
            let rows = rows.to_vec();
            row_button(SharedString::from(id), icon, label, enabled, t)
                .when(enabled, |b| b.on_click(cx.listener(move |this, _, window, cx| run(this, rows.clone(), window, cx))))
                .into_any_element()
        };
        let mut buttons = Vec::new();
        if group == GitGroupId::Changed {
            buttons.push(act(format!("git-discard-all-{key}"), IconName::Undo2, "모두 되돌리기", Self::confirm_discard, cx));
        }
        buttons.push(match group {
            GitGroupId::Staged => {
                act(format!("git-unstage-all-{key}"), IconName::Minus, "모두 스테이징 취소", Self::unstage_rows, cx)
            }
            _ => act(format!("git-stage-all-{key}"), IconName::Plus, "모두 스테이징", Self::stage_rows, cx),
        });
        div()
            .id(SharedString::from(format!("git-hdr-{key}")))
            .group(hover_group.clone())
            .tab_index(0)
            .focus_visible(move |s| s.bg(t.hover))
            .flex()
            .items_center()
            .w_full()
            .h(ROW_HEIGHT)
            .pr(px(8.))
            .gap(px(2.))
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(group, cx)))
            .child(section_title(group.label(), !data.collapsed_groups.contains(&group), t))
            .child(row_actions(format!("git-hdr-actions-{key}"), hover_group, 2., buttons))
            .child(count_pill(rows.len().to_string(), t))
            .into_any_element()
    }

    fn render_change_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let enabled = !self.is_busy();
        let Some(data) = self.current_data() else { return Empty.into_any_element() };
        let row = match data.change_rows.get(ix) {
            Some(&ChangeListRow::GroupHeader(group)) => return self.render_group_row(data, group, cx),
            Some(&ChangeListRow::File { group, index }) => data.groups.rows(group).get(index).cloned(),
            None => None,
        };
        let Some(row) = row else { return Empty.into_any_element() };
        let in_folder = path_in_folder(&row.file.path, self.prefix()).is_some();
        let hover_group = SharedString::from(format!("git-file-{}", row.key));
        let act = |id: &str, icon, label, run: fn(&mut Self, Vec<GitRow>, &mut Window, &mut Context<Self>), cx: &mut Context<Self>| {
            let acted = row.clone();
            row_button(SharedString::from(format!("git-{id}-{}", row.key)), icon, label, enabled, t)
                .when(enabled, |b| {
                    b.on_click(cx.listener(move |this, _, window, cx| run(this, vec![acted.clone()], window, cx)))
                })
                .into_any_element()
        };
        let mut buttons = Vec::new();
        if row.group == GitGroupId::Changed {
            buttons.push(act("discard", IconName::Undo2, "변경 되돌리기", Self::confirm_discard, cx));
        }
        buttons.push(match row.group {
            GitGroupId::Staged => act("unstage", IconName::Minus, "스테이징 취소", Self::unstage_rows, cx),
            group => act("stage", IconName::Plus, stage_label(group), Self::stage_rows, cx),
        });
        let actions = row_actions(format!("git-actions-{}", row.key), hover_group.clone(), 5., buttons);
        let (opened, menu_row, panel) = (row.clone(), row.clone(), cx.weak_entity());
        let selector = format!("git-row-{}", row.key);

        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .group(hover_group)
            .tab_index(0)
            .focus_visible(move |s| s.bg(t.hover))
            .flex()
            .items_center()
            .w_full()
            .h(ROW_HEIGHT)
            .pl(px(24.))
            .pr(px(8.))
            .gap(px(5.))
            .text_size(text(12.5))
            .when(in_folder, |d| d.cursor_pointer())
            .hover(move |s| s.bg(t.hover))
            .tooltip(tip(file_title(&row.file.path, row.file.orig_path.as_deref(), row.letter)))
            .on_click(cx.listener(move |this, _, _, cx| this.open_row(&opened, cx)))
            .context_menu(move |menu, _, cx| match panel.upgrade() {
                Some(view) => view.read(cx).row_menu(menu, menu_row.clone(), panel.clone()),
                None => menu,
            })
            .children(file_name(&row.file.path, row.letter, t))
            .child(actions)
            .child(file_letter(row.letter, t))
            .into_any_element()
    }

    fn render_history_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(data) = self.current_data() else { return Empty.into_any_element() };
        let graph = |index: usize| {
            data.graph.get(index).cloned().unwrap_or(GraphRow {
                lane: 0,
                color: 0,
                lines: Vec::new(),
                width: 1,
                outgoing: Vec::new(),
            })
        };
        // What belongs to a commit is beside its lanes, which go on.
        let below = |index: usize| div().flex().w_full().pl(px(4.)).child(paint_graph_continuation(graph(index), t));
        match data.commit_rows.get(ix) {
            Some(CommitListRow::Commit { index }) => match data.commits.get(*index) {
                Some(commit) => self.render_commit_row(data, commit.clone(), graph(*index), cx),
                None => Empty.into_any_element(),
            },
            Some(CommitListRow::BranchAt { commit_index }) => {
                let Some(at) = &data.branch_at else { return Empty.into_any_element() };
                let folder = self.folder.clone().unwrap_or_default();
                let (escaped, cancelled) = (at.input.clone(), folder.clone());
                below(*commit_index)
                    .h(px(28.))
                    .pr(px(8.))
                    .gap(px(4.))
                    .bg(t.surface_2)
                    .capture_action(cx.listener(move |this, _: &input::Escape, window, cx| {
                        if !escaped.read(cx).is_composing() {
                            cx.stop_propagation();
                            this.cancel_branch_at(&cancelled, cx);
                            this.focus(window, cx);
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(4.))
                            .child(name_field(&at.input, 22., self.is_busy(), t))
                            .child(row_button("git-branch-at-cancel", IconName::Close, "취소", true, t).on_click(
                                cx.listener(move |this, _, _, cx| this.cancel_branch_at(&folder, cx)),
                            )),
                    )
                    .into_any_element()
            }
            Some(CommitListRow::CommitStatus { commit_index, text, is_error }) => below(*commit_index)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pt(px(4.))
                        .pr(px(8.))
                        .pb(px(6.))
                        .pl(px(6.))
                        .text_size(crate::theme::text(11.5))
                        .text_color(if *is_error { t.danger } else { t.muted })
                        .child(text.clone()),
                )
                .into_any_element(),
            Some(CommitListRow::CommitFile { commit_index, file_index }) => {
                let Some(commit) = data.commits.get(*commit_index) else { return Empty.into_any_element() };
                let Some(CommitFilesState::Loaded(files)) = data.commit_files.get(&commit.hash) else {
                    return Empty.into_any_element();
                };
                let Some(file) = files.get(*file_index).cloned() else { return Empty.into_any_element() };
                let letter = commit_file_letter(&file.status);
                let title = file_title(&file.path, file.orig_path.as_deref(), letter);
                let names = file_name(&file.path, letter, t);
                let id = SharedString::from(format!("git-cfile-{}-{file_index}", commit.hash));
                let doc = Doc::commit(file.path, commit.hash.clone(), file.orig_path);
                let row = div()
                    .id(id)
                    .tab_index(0)
                    .focus_visible(move |s| s.bg(t.hover))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .h(COMMIT_FILE_HEIGHT)
                    .pl(px(6.))
                    .pr(px(8.))
                    .gap(px(5.))
                    .text_size(text(12.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.hover))
                    .tooltip(tip(title))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let doc = doc.clone();
                        this.code.update(cx, |code, cx| code.open(doc, None, cx));
                    }))
                    .children(names)
                    .child(file_letter(letter, t));
                // Room above the first file and below the last, which the lanes cross.
                let (top, bottom) = (if *file_index == 0 { 1. } else { 0. }, if file_index + 1 == files.len() { 3. } else { 0. });
                below(*commit_index)
                    .h(COMMIT_FILE_HEIGHT + px(top + bottom))
                    .child(div().flex().flex_1().min_w_0().pt(px(top)).child(row))
                    .into_any_element()
            }
            Some(CommitListRow::LoadMore { loading }) => {
                let loading = *loading;
                let button = div()
                    .id("git-load-more")
                    .debug_selector(|| "git-load-more".into())
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(24.))
                    .px(px(12.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(t.border)
                    .text_size(text(11.5))
                    .text_color(t.text_2);
                let button = if loading {
                    button.opacity(0.6).child(spinner(12., t.text_2)).child("불러오는 중...")
                } else {
                    button
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.hover).text_color(t.text))
                        .on_click(cx.listener(|this, _, _, cx| this.load_more_commits(cx)))
                        .child("더 보기")
                };
                div().flex().justify_center().w_full().px(px(8.)).pt(px(6.)).pb(px(8.)).child(button).into_any_element()
            }
            None => Empty.into_any_element(),
        }
    }

    fn render_commit_row(&self, data: &FolderData, commit: Commit, graph: GraphRow, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let badges = parse_commit_refs(&commit.refs, &data.remote_prefixes);
        let is_head = badges.iter().any(|b| b.current);
        let is_merge = commit.parents.len() > 1;
        let expanded = data.expanded_commits.contains(&commit.hash);
        let rel = relative_time(commit.time, now_unix_secs());
        let title = format!("{}\n{} · {} · {rel}", commit.subject, commit.short, commit.author);
        let toggled = commit.hash.clone();
        let menu_commit = commit.clone();
        let panel = cx.weak_entity();
        let selector = format!("git-commit-{}", commit.short);

        div()
            .id(SharedString::from(format!("git-commit-{}", commit.hash)))
            .debug_selector(move || selector.clone())
            .tab_index(0)
            .focus_visible(move |s| s.bg(t.hover))
            .flex()
            .items_center()
            .w_full()
            .h(ROW_HEIGHT)
            .pl(px(4.))
            .pr(px(8.))
            .gap(px(5.))
            .text_size(text(12.))
            .cursor_pointer()
            .when(expanded, |d| d.bg(t.hover))
            .hover(move |s| s.bg(t.hover))
            .tooltip(tip(title))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_commit(toggled.clone(), cx)))
            .context_menu(move |menu, _, cx| match panel.upgrade() {
                Some(view) => view.read(cx).commit_menu(menu, menu_commit.clone(), panel.clone()),
                None => menu,
            })
            .child(paint_graph_cell(graph, is_merge, is_head, t))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .gap(px(4.))
                    .children(badges.into_iter().map(|badge| ref_badge(badge, t)))
                    .child(div().flex_1().min_w_0().truncate().child(commit.subject)),
            )
            .child(
                div()
                    .flex()
                    .flex_initial()
                    .min_w_0()
                    .items_center()
                    .gap(px(5.))
                    .text_size(text(11.))
                    .text_color(t.muted)
                    .child(div().flex_none().font_family(MONO_FONT).text_size(text(10.5)).child(commit.short))
                    .child(div().max_w(px(68.)).truncate().child(commit.author))
                    .child(div().flex_none().child(rel)),
            )
            .into_any_element()
    }

    /// The head of one of the two sections. `line`: whether something is below it.
    fn section_head(&self, id: &'static str, label: &'static str, open: bool, line: bool, cx: &App) -> Stateful<Div> {
        let t = tokens(cx);
        div()
            .id(id)
            .debug_selector(move || id.into())
            .tab_index(0)
            .focus_visible(move |s| s.bg(t.hover))
            .flex()
            .flex_none()
            .items_center()
            .h(HEADER_HEIGHT)
            .pr(px(8.))
            .gap(px(2.))
            .when(line, |d| d.border_b_1().border_color(t.border))
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover))
            .child(section_title(label, open, t))
    }

    fn render_changes_section(&self, data: &FolderData, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let (open, total) = (data.changes_open, data.groups.total());
        let head = self
            .section_head("git-changes-header", "변경 사항", open, open, cx)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_changes_section(cx)))
            .when(total > 0, |d| d.child(count_pill(total.to_string(), t)));
        let body = open.then(|| {
            let body = div().flex_1().min_h_0().w_full();
            if data.groups.is_empty() {
                return body.py(px(4.)).child(status_line("변경 사항이 없어요", t.muted));
            }
            body.child(
                uniform_list(
                    "git-changes",
                    data.change_rows.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|ix| this.render_change_row(ix, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.changes_scroll)
                .size_full()
                .py(px(4.)),
            )
        });
        div().flex().flex_col().min_w_0().overflow_hidden().child(head).children(body)
    }

    fn render_history_section(&self, data: &FolderData, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let open = data.commits_open;
        let count = data.commits.len();
        let head = self
            .section_head("git-commits-header", "커밋 기록", open, open || !data.changes_open, cx)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_commits_section(cx)))
            .when(!data.commits_loaded, |d| d.child(div().flex_none().mr(px(4.)).child(spinner(12., t.muted))))
            .when(count > 0, |d| d.child(count_pill(history_count(count, data.commits_has_more), t)));
        let body = open.then(|| {
            let panel = cx.weak_entity();
            data.commit_list.set_scroll_handler(move |event, window, cx| {
                if event.visible_range.end + LOAD_AHEAD >= event.count {
                    let panel = panel.clone();
                    // The list is in use until it is done with the event.
                    window.defer(cx, move |_, cx| {
                        let _ = panel.update(cx, |this, cx| this.load_more_commits(cx));
                    });
                }
            });
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .children(data.commits_error.clone().map(|error| status_line(error, t.danger)))
                .when(count == 0 && data.commits_loaded && data.commits_error.is_none(), |d| {
                    d.child(status_line("아직 커밋이 없어요", t.muted))
                })
                .when(count > 0, |d| {
                    let rows = cx.processor(|this, ix: usize, _, cx| this.render_history_row(ix, cx));
                    d.child(list(data.commit_list.clone(), rows).flex_1().min_h_0().w_full().pb(px(4.)))
                })
        });
        div().flex().flex_col().min_w_0().overflow_hidden().child(head).children(body)
    }

    /// The two sections, which share the height as the splitter says while both are open.
    fn render_panes(&self, data: &FolderData, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let (changes_open, history_open) = (data.changes_open, data.commits_open);
        let both = changes_open && history_open;
        let size = |pane: Div, open: bool, part: f32| match open {
            true if both => pane.flex_grow(part).flex_shrink(1.).flex_basis(px(0.)).min_h(px(GIT_PANE_MIN_PX)),
            true => pane.flex_1().min_h_0(),
            false => pane.flex_none(),
        };
        let changes = size(self.render_changes_section(data, cx), changes_open, self.split);
        let history = self.render_history_section(data, cx).when(!both, |d| d.border_t_1().border_color(t.border));
        // The splitter takes the pointer a little above and below its line, so it is drawn last.
        let history = size(div().relative().flex().flex_col().min_w_0(), history_open, 1. - self.split)
            .child(history.when(history_open, |d| d.flex_1().min_h_0()))
            .when(both, |d| d.child(self.render_splitter(cx)));

        let area = self.panes.clone();
        let (panel, dragging) = (cx.entity(), self.split_drag.is_some());
        let tracker = canvas(
            move |bounds, _, _| area.set(bounds),
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                window.set_window_cursor_style(CursorStyle::ResizeRow);
                let moved = panel.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        moved.update(cx, |this, cx| this.drag_split(event, cx));
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        panel.update(cx, |this, cx| {
                            this.split_drag = None;
                            cx.notify();
                        });
                    }
                });
            },
        );
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(changes)
            .when(both, |d| d.child(div().flex_none().h(px(1.)).bg(t.border)))
            .child(history)
            .child(tracker.absolute().top_0().left_0().size_full())
    }

    /// 9 px around the line above the history; the line lights up to 3 px.
    fn render_splitter(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let dragging = self.split_drag.is_some();
        let line = div().absolute().left_0().right_0();
        div()
            .id("git-splitter")
            .debug_selector(|| "git-splitter".into())
            .group("git-splitter")
            .absolute()
            .top(px(-5.))
            .left_0()
            .right_0()
            .h(px(9.))
            .occlude()
            .cursor_row_resize()
            .tab_index(0)
            .focus_visible(move |s| s.border_b_1().border_color(t.accent))
            .aria_label("변경 사항과 커밋 기록 높이 조절")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.split_drag = Some((event.position.y, this.split));
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let by = match event.keystroke.key.as_str() {
                    "up" => -16.,
                    "down" => 16.,
                    _ => return,
                };
                cx.stop_propagation();
                this.move_split(this.split, by, cx);
            }))
            .child(
                line.top(px(3.))
                    .h(px(3.))
                    .when(dragging, |d| d.bg(t.accent))
                    .group_hover("git-splitter", move |s| s.bg(t.accent)),
            )
    }
}

/// `스테이징` of one file.
fn stage_label(group: GitGroupId) -> &'static str {
    if group == GitGroupId::Conflicts { "스테이징 (해결됨으로 표시)" } else { "스테이징" }
}

/// `.git-ref-badge`.
fn ref_badge(badge: CommitRefBadge, t: Tokens) -> Div {
    let faded = |color: Rgba, alpha: f32| Rgba { a: color.a * alpha, ..color };
    let clear = Rgba { a: 0., ..t.surface_2 };
    let (background, text, border) = match badge.kind {
        CommitRefKind::Head => (t.accent_soft, t.accent, faded(t.accent, 0.45)),
        CommitRefKind::Branch => (t.surface_2, t.text_2, t.border),
        CommitRefKind::Remote => (clear, t.muted, t.border),
        CommitRefKind::Tag => (faded(t.warn, 0.12), t.warn, faded(t.warn, 0.4)),
    };
    div()
        .flex_none()
        .max_w(px(96.))
        .px(px(5.))
        .rounded(px(4.))
        .border_1()
        .border_color(border)
        .bg(background)
        .text_size(crate::theme::text(10.5))
        .line_height(crate::theme::text(15.))
        .font_weight(if badge.current { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .text_color(text)
        .truncate()
        .child(badge.label)
}

/// `.btn-primary` in the size of `.git-empty-btn`.
fn text_button(id: &'static str, label: &'static str, enabled: bool, t: Tokens) -> Trigger {
    let button = Trigger::new(id).px(px(12.)).py(px(4.)).rounded(px(6.)).text_size(text(12.)).bg(t.accent).text_color(t.on_accent);
    let mut button = button.child(label);
    if enabled {
        button.hovered = Some((t.accent_hover.into(), t.on_accent.into()));
        button.cursor_pointer()
    } else {
        button.opacity(0.5)
    }
}

impl Render for GitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let root = div()
            .id("git-panel")
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(t.sidebar)
            .text_color(t.text)
            .text_size(text(12.5));

        if self.folder.is_none() {
            return root;
        }
        let Some(data) = self.current_data() else {
            return root.child(status_line("불러오는 중...", t.muted));
        };
        let message = |text: &str, color| div().w_full().text_color(color).child(text.to_owned());
        let empty = || div().flex().flex_col().items_start().gap(px(10.)).px(px(12.)).py(px(14.));
        let Some(status) = &data.status else {
            return match &data.error {
                Some(error) => root.child(empty().child(message(error, t.danger)).child(
                    text_button("git-retry", "다시 시도", true, t).on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )),
                None => root.child(status_line("불러오는 중...", t.muted)),
            };
        };
        let error = data.op_error.clone().map(|error| self.render_error(error, cx));
        if !status.repo {
            let enabled = !self.is_busy();
            let make = text_button("git-init", "저장소 만들기", enabled, t)
                .when(enabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.init_repo(window, cx))));
            return root
                .children(error)
                .child(empty().child(message("이 폴더는 git 저장소가 아니에요", t.muted)).child(make));
        }

        let focused = self.message_input.focus_handle(cx).is_focused(window);
        let notice = data.notice.as_ref().filter(|_| error.is_none()).map(|(text, _)| {
            div()
                .flex_none()
                .px(px(10.))
                .py(px(5.))
                .border_b_1()
                .border_color(t.border)
                .text_size(crate::theme::text(11.5))
                .text_color(t.muted)
                .child(text.clone())
        });
        root.child(self.render_header(status, cx))
            .children(self.branch_menu.as_ref().map(|menu| self.render_branch_menu(menu, cx)))
            .children(error)
            .children(notice)
            .child(self.render_commit_box(data, focused, cx))
            .child(self.render_panes(data, cx))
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
        // Git for Windows would write files back with CRLF.
        folder.git(&["config", "core.autocrlf", "false"]);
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

        panel.update_in(cx, |p, window, cx| p.commit(CommitMode::Commit, window, cx));
        cx.run_until_parked();
        assert_eq!(input.read_with(cx, |i, _| i.value().to_string()), "");
        panel.read_with(cx, |p, _| {
            let d = p.current_data().unwrap();
            assert_eq!(d.commits.len(), 2);
            assert_eq!(d.graph.len(), 2);
            assert_eq!(d.commits[0].subject, "second commit");
            assert!(d.groups.is_empty());
        });

        // Amending rewords the last commit, and needs a message.
        panel.update_in(cx, |p, window, cx| p.commit(CommitMode::Amend, window, cx));
        cx.run_until_parked();
        let error = |p: &GitPanel| p.current_data().unwrap().op_error.clone();
        assert_eq!(panel.read_with(cx, |p, _| error(p)).as_deref(), Some("커밋 메시지를 입력해 주세요."));
        input.update_in(cx, |input, window, cx| input.replace_text_in_range(None, "reworded", window, cx));
        panel.update_in(cx, |p, window, cx| p.commit(CommitMode::Amend, window, cx));
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            let d = p.current_data().unwrap();
            assert_eq!(d.commits.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["reworded", "first commit"]);
            assert_eq!(error(p), None);
            assert_eq!(d.notice.as_ref().unwrap().0, format!("마지막 커밋을 수정했어요 ({})", d.commits[0].short));
        });
        cx.executor().advance_clock(NOTICE_TIME);
        cx.run_until_parked();
        assert!(panel.read_with(cx, |p, _| p.current_data().unwrap().notice.is_none()));
    }

    #[gpui::test]
    fn commit_and_sync_pushes_to_a_new_upstream(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-commit-sync", &[("a.txt", "v1\n")]);
        let remote = TempFolder::new("git-commit-sync-remote", &[]);
        remote.git(&["init", "-q", "--bare"]);
        init_repo(&folder);
        folder.git(&["add", "."]);
        folder.git(&["commit", "-q", "-m", "initial"]);
        // To git, `\\?\C:\…` is the address of another computer.
        folder.git(&["remote", "add", "origin", remote.path().trim_start_matches(r"\\?\")]);
        folder.write("a.txt", "v2\n");

        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code, cx);
        let input = panel.read_with(cx, |p, _| p.message_input.clone());
        input.update_in(cx, |i, window, cx| i.replace_text_in_range(None, "second", window, cx));
        // As the dialog does, after asking whether to stage everything.
        panel.update_in(cx, |p, window, cx| p.commit_now(CommitMode::Sync, true, window, cx));
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            let d = p.current_data().unwrap();
            assert!(!p.is_busy() && d.groups.is_empty());
            assert_eq!(d.op_error, None);
            assert_eq!(d.notice.as_ref().unwrap().0, "올렸어요.");
            assert_eq!(d.status.as_ref().unwrap().upstream.as_deref(), Some("origin/main"));
        });
    }

    #[gpui::test]
    fn branches_are_made_in_the_menu_and_below_a_commit(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-branches", &[("a.txt", "v1\n")]);
        init_repo(&folder);
        folder.git(&["add", "."]);
        folder.git(&["commit", "-q", "-m", "initial"]);
        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code, cx);
        let branch = |p: &GitPanel| p.current_data().unwrap().status.as_ref().unwrap().branch.clone();
        let click = |id: &'static str, cx: &mut VisualTestContext| {
            let at = cx.debug_bounds(id).unwrap_or_else(|| panic!("no {id}")).center();
            cx.simulate_click(at, Modifiers::none());
            cx.run_until_parked();
        };

        // The button closes what it opened, and so does Escape.
        click("git-branch", cx);
        assert!(cx.debug_bounds("git-branch-menu").is_some());
        click("git-branch", cx);
        assert!(panel.read_with(cx, |p, _| p.branch_menu.is_none()));
        click("git-branch", cx);
        cx.simulate_keystrokes("escape");
        assert!(panel.read_with(cx, |p, _| p.branch_menu.is_none()));

        click("git-branch", cx);
        click("git-branch-new", cx);
        cx.simulate_input("topic");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(panel.read_with(cx, |p, _| branch(p)), "topic");
        assert!(panel.read_with(cx, |p, _| p.branch_menu.is_none()));

        // With the keys: the first item makes a branch, the next one is `main`.
        click("git-branch", cx);
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(panel.read_with(cx, |p, _| branch(p)), "main");

        let (hash, short) = panel.read_with(cx, |p, _| {
            let commit = &p.current_data().unwrap().commits[0];
            (commit.hash.clone(), commit.short.clone())
        });
        panel.update_in(cx, |p, window, cx| p.name_branch_at(hash.clone(), short.clone(), window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert!(panel.read_with(cx, |p, _| p.current_data().unwrap().branch_at.is_none()));
        panel.update_in(cx, |p, window, cx| p.name_branch_at(hash, short, window, cx));
        cx.run_until_parked();
        cx.simulate_input("here");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        panel.read_with(cx, |p, _| {
            let d = p.current_data().unwrap();
            assert_eq!(d.branches.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["here", "main", "topic"]);
            assert!(d.branch_at.is_none() && branch(p) == "main");
        });
    }

    #[gpui::test]
    fn the_buttons_of_a_row_appear_under_the_pointer(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-hover", &[("a.txt", "v1\n")]);
        init_repo(&folder);
        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code.clone(), cx);
        let staged = |p: &GitPanel| p.current_data().unwrap().groups.staged.len();
        let button = cx.debug_bounds("git-stage-changed:a.txt").unwrap().center();
        let row = cx.debug_bounds("git-row-changed:a.txt").unwrap();
        // Without the pointer they take no room, and nothing sticks out.
        assert!(button.x > row.right() - px(30.));

        cx.simulate_mouse_move(row.center(), None, Modifiers::none());
        cx.run_until_parked();
        let shown = cx.debug_bounds("git-stage-changed:a.txt").unwrap();
        assert_eq!(shown.right(), row.right() - px(8. + 12. + 5.));
        cx.simulate_click(shown.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(panel.read_with(cx, |p, _| staged(p)), 1);
        // The row itself opens the diff; the button doesn't.
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), None);
        let row = cx.debug_bounds("git-row-staged:a.txt").unwrap();
        cx.simulate_click(point(row.left() + px(30.), row.center().y), Modifiers::none());
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::diff("a.txt", true)));
    }

    #[gpui::test]
    fn scrolling_to_the_end_loads_more_history(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-more", &[("a.txt", "v1\n")]);
        init_repo(&folder);
        folder.git(&["add", "."]);
        folder.git(&["commit", "-q", "-m", "initial"]);
        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code, cx);
        // As if a full page had been read; Git has nothing after it.
        panel.update(cx, |p, cx| {
            let data = p.folders.get_mut(folder.path()).unwrap();
            let commit = data.commits[0].clone();
            data.commits = (0..LOG_PAGE_SIZE).map(|n| Commit { hash: n.to_string(), ..commit.clone() }).collect();
            data.graph = layout_commits(&data.commits);
            data.commits_has_more = true;
            data.rebuild_commit_rows(false);
            cx.notify();
        });
        cx.run_until_parked();
        let rows = |p: &GitPanel| p.current_data().unwrap().commit_rows.len();
        assert_eq!(panel.read_with(cx, |p, _| rows(p)), LOG_PAGE_SIZE + 1);
        let position = cx.debug_bounds("git-commits-header").unwrap().center() + point(px(0.), px(60.));
        let scroll = |by: f32, cx: &mut VisualTestContext| {
            let delta = ScrollDelta::Pixels(point(px(0.), px(by)));
            cx.simulate_event(ScrollEvent { position, delta, ..Default::default() });
            cx.run_until_parked();
        };
        scroll(-240., cx);
        assert_eq!(panel.read_with(cx, |p, _| rows(p)), LOG_PAGE_SIZE + 1);
        for _ in 0..20 {
            scroll(-400., cx);
        }
        assert_eq!(panel.read_with(cx, |p, _| rows(p)), LOG_PAGE_SIZE);
    }

    #[gpui::test]
    fn the_splitter_divides_the_height(cx: &mut TestAppContext) {
        let folder = TempFolder::new("git-splitter", &[("a.txt", "v1\n")]);
        init_repo(&folder);
        let code = code_on(&folder, cx);
        let (panel, cx) = mount(code, cx);
        let top = |cx: &mut VisualTestContext| cx.debug_bounds("git-commits-header").unwrap().top();
        let area = panel.read_with(cx, |p, _| p.panes.get());
        assert!((f32::from(top(cx) - area.center().y)).abs() <= 1.);

        let drag = |by: f32, cx: &mut VisualTestContext| {
            let from = cx.debug_bounds("git-splitter").unwrap().center();
            let to = point(from.x, from.y + px(by));
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        };
        let before = top(cx);
        drag(40., cx);
        assert!((f32::from(top(cx) - before) - 40.).abs() <= 1.);
        drag(5000., cx);
        assert!((f32::from(area.bottom() - top(cx)) - GIT_PANE_MIN_PX).abs() <= 1.);
        // A closed section is only its head.
        let head = cx.debug_bounds("git-commits-header").unwrap().center();
        cx.simulate_click(head, Modifiers::none());
        assert!((f32::from(area.bottom() - top(cx)) - 26.).abs() <= 1.);
        assert!(cx.debug_bounds("git-splitter").is_none());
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
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::diff("untracked.txt", false)));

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
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::diff("new.txt", false)));

        panel.update(cx, |p, cx| p.open_row(&top, cx));
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::diff("new.txt", false)));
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
        panel.update_in(cx, |p, window, cx| p.confirm_discard(vec![row.clone()], window, cx));
        cx.run_until_parked();

        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(folder.read("keep.txt"), "modified\n");

        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        assert_eq!(folder.read("keep.txt"), "modified\n");

        panel.update_in(cx, |p, window, cx| p.discard_now(&[row], window, cx));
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

        panel.update_in(cx, |p, window, cx| p.commit(CommitMode::Commit, window, cx));
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(panel.read_with(cx, |p, _| p.current_data().unwrap().commits.len()), 1);

        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
    }

    #[test]
    fn every_git_panel_icon_is_bundled() {
        for icon in [
            IconName::ArrowDownToLine,
            IconName::ArrowUpFromLine,
            IconName::Check,
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::Close,
            IconName::CloudDownload,
            IconName::GitBranch,
            IconName::LoaderCircle,
            IconName::Minus,
            IconName::Plus,
            IconName::RefreshCw,
            IconName::Undo2,
        ] {
            assert!(ShellAssets.load(&icon.path()).unwrap().is_some(), "{icon:?} missing");
        }
    }
}
