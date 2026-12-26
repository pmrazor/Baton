//! The folder's files as a lazily loaded, virtualised tree in the side bar.

use std::{collections::HashMap, path::PathBuf};

use baton_core::files::{FsEntry, FsError};
use gpui::{prelude::*, *};
use gpui_component::{
    Icon, Sizable as _, WindowExt as _,
    button::ButtonVariant,
    input::{self, Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, CodeEvent, Doc},
    composer::attach_to_chat,
    file_icons::{self, FileIcons},
    file_tree_rows::{
        CreateKind, FileIconKind, GitMark, GitMarks, KeyMove, MoveOutcome, SelectedEntry, TreeData, TreeRow,
        ancestor_dirs, base_name, can_drop, file_icon_kind, flatten_rows, is_within, join_native_path, join_rel,
        navigate, normalize_rel, parent_dir, prune_after_delete, rename_selection_end, rewrite_after_move,
        rewrite_prefix, row_indent, status_indent, target_folder_for_selection, validate_new_entry_name,
        validate_rename_name,
    },
    shell_frame::Frame,
    shell_menu::{Trigger, folder_menu, icon_button},
    theme::{Tokens, text, tokens},
};

const MAC: bool = cfg!(target_os = "macos");
const KEY_CONTEXT: &str = "FileTree";
const ROW_HEIGHT: Pixels = px(24.);

actions!(
    baton_file_tree,
    [
        MoveUp,
        MoveDown,
        CollapseOrParent,
        ExpandOrChild,
        OpenSelected,
        RenameSelected,
        TrashSelected,
        CopyEntry,
        CutEntry,
        PasteEntry,
        CancelCut,
    ]
);

/// Registers the file tree's shortcuts. Must come after the app's own bindings.
pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    // `KeyBinding::new` doesn't accept `secondary-`, so choose cmd/ctrl per platform.
    let [copy, cut, paste] = if MAC { ["cmd-c", "cmd-x", "cmd-v"] } else { ["ctrl-c", "ctrl-x", "ctrl-v"] };
    cx.bind_keys([
        KeyBinding::new("up", MoveUp, context),
        KeyBinding::new("down", MoveDown, context),
        KeyBinding::new("left", CollapseOrParent, context),
        KeyBinding::new("right", ExpandOrChild, context),
        // Enter always opens or toggles, including on macOS.
        KeyBinding::new("enter", OpenSelected, context),
        KeyBinding::new("f2", RenameSelected, context),
        KeyBinding::new("delete", TrashSelected, context),
        KeyBinding::new(copy, CopyEntry, context),
        KeyBinding::new(cut, CutEntry, context),
        KeyBinding::new(paste, PasteEntry, context),
        KeyBinding::new("escape", CancelCut, context),
    ]);
    if MAC {
        cx.bind_keys([KeyBinding::new("cmd-backspace", TrashSelected, context)]);
    }
}

/// Shows an entry in its folder.
fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Finder에서 보기"
    } else if cfg!(target_os = "windows") {
        "탐색기에서 보기"
    } else {
        "파일 관리자에서 보기"
    }
}

/// The same for the folder that is open.
fn open_folder_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Finder에서 열기"
    } else if cfg!(target_os = "windows") {
        "탐색기에서 열기"
    } else {
        "파일 관리자에서 열기"
    }
}

/// A row of the side views' context menus (`.context-menu-item`): its label, the shortcut at the
/// right, red for what destroys.
pub(crate) fn menu_item(label: &'static str, shortcut: &'static str, danger: bool, disabled: bool) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        let t = tokens(cx);
        div()
            .flex()
            .flex_1()
            .items_center()
            .justify_between()
            .h(px(28.))
            .px(px(5.))
            .text_size(text(13.))
            .text_color(if danger { t.danger } else { t.text })
            .when(disabled, |d| d.opacity(0.45))
            .child(div().whitespace_nowrap().child(label))
            .child(div().pl(px(18.)).text_size(text(11.5)).text_color(t.muted).child(shortcut))
    })
    .accessibility_label(label)
    .disabled(disabled)
}

/// A menu row that does something to the tree it was opened on.
fn on_tree(
    row: PopupMenuItem,
    tree: &WeakEntity<FileTree>,
    run: impl Fn(&mut FileTree, &mut Window, &mut Context<FileTree>) + 'static,
) -> PopupMenuItem {
    let tree = tree.clone();
    row.on_click(move |_, window, cx| {
        let _ = tree.update(cx, |tree, cx| run(tree, window, cx));
    })
}

pub(crate) fn file_icon(path: &str) -> IconName {
    match file_icon_kind(path) {
        FileIconKind::Json => IconName::FileBraces,
        FileIconKind::Text => IconName::FileText,
        FileIconKind::Code => IconName::FileCodeCorner,
        FileIconKind::File => IconName::File,
    }
}

fn git_color(mark: GitMark, t: Tokens) -> Rgba {
    match mark {
        GitMark::Modified => t.warn,
        GitMark::Added | GitMark::Untracked => t.ok,
        GitMark::Deleted | GitMark::Conflict => t.danger,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipMode {
    Copy,
    Cut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeClipboard {
    mode: ClipMode,
    root: String,
    path: String,
    dir: bool,
}

enum InlineKind {
    Create { kind: CreateKind, target_dir: String },
    Rename { path: String, dir: bool },
}

struct InlineEdit {
    kind: InlineKind,
    input: Entity<InputState>,
    /// Shown under the input until the name changes.
    error: Option<String>,
    _subscription: Subscription,
}

#[derive(Clone)]
pub(crate) struct DragEntry {
    pub(crate) folder: String,
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) dir: bool,
}

struct DragGhost {
    name: String,
    dir: bool,
}

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let icon = if self.dir { IconName::Folder } else { file_icon(&self.name) };
        let color = if self.dir { t.accent } else { t.muted };
        let icon_el = file_icons::element(
            &self.name,
            self.dir,
            false,
            px(14.),
            1.0,
            move || Icon::new(icon).flex_none().size(px(14.)).text_color(color).into_any_element(),
            cx,
        );
        div()
            .flex()
            .items_center()
            .gap(px(5.))
            .px(px(8.))
            .h(ROW_HEIGHT)
            .rounded(px(6.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .shadow_md()
            .text_size(text(12.5))
            .text_color(t.text)
            .child(icon_el)
            .child(self.name.clone())
    }
}

pub struct FileTree {
    code: Entity<Code>,
    frame: Option<Entity<Frame>>,
    folder: Option<String>,
    front_file: Option<String>,
    folders: HashMap<String, TreeData>,
    rows: Vec<TreeRow>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    inline: Option<InlineEdit>,
    clipboard: Option<TreeClipboard>,
    reload_task: Option<Task<()>>,
    reload_pending: bool,
    reveal_task: Option<Task<()>>,
    dir_tasks: HashMap<(String, String), Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl FileTree {
    /// `frame`: whose folders the header's menu lists.
    pub fn new(code: Entity<Code>, frame: Option<Entity<Frame>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let observed = cx.observe(&code, |this, _, cx| this.on_code_changed(cx));
        let events = cx.subscribe_in(&code, window, |this, _, event: &CodeEvent, _, cx| {
            this.on_code_event(event, cx);
        });
        let icons = cx.observe_global::<FileIcons>(|_, cx| cx.notify());
        let mut this = Self {
            code,
            frame,
            folder: None,
            front_file: None,
            folders: HashMap::new(),
            rows: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            inline: None,
            clipboard: None,
            reload_task: None,
            reload_pending: false,
            reveal_task: None,
            dir_tasks: HashMap::new(),
            _subscriptions: vec![observed, events, icons],
        };
        this.on_code_changed(cx);
        this
    }

    /// Gives the keyboard to the tree.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn current_data(&self) -> Option<&TreeData> {
        self.folders.get(self.folder.as_ref()?)
    }

    fn selected_entry(&self) -> Option<SelectedEntry> {
        self.current_data()?.selected.clone()
    }

    fn has_clipboard_for_folder(&self) -> bool {
        self.clipboard.as_ref().is_some_and(|clip| Some(clip.root.as_str()) == self.folder.as_deref())
    }

    fn is_cut(&self, path: &str) -> bool {
        self.clipboard.as_ref().is_some_and(|clip| {
            clip.mode == ClipMode::Cut
                && Some(clip.root.as_str()) == self.folder.as_deref()
                && clip.path == path
        })
    }

    fn creating_spec(&self) -> Option<(CreateKind, &str)> {
        match &self.inline {
            Some(InlineEdit { kind: InlineKind::Create { kind, target_dir }, .. }) => Some((*kind, target_dir.as_str())),
            _ => None,
        }
    }

    fn rebuild_rows(&mut self) {
        let creating = self.creating_spec();
        self.rows = self.folder.as_ref().and_then(|f| self.folders.get(f)).map_or_else(Vec::new, |data| {
            flatten_rows(data, creating)
        });
        self.add_error_row();
    }

    fn add_error_row(&mut self) {
        let Some(InlineEdit { kind, error: Some(message), .. }) = &self.inline else { return };
        let found = self.rows.iter().enumerate().find_map(|(ix, row)| match (kind, row) {
            (InlineKind::Create { .. }, TreeRow::Create { depth, .. }) => Some((ix, *depth)),
            (InlineKind::Rename { path, .. }, TreeRow::Entry { path: p, depth, .. }) if p == path => Some((ix, *depth)),
            _ => None,
        });
        if let Some((ix, depth)) = found {
            let message = message.clone();
            self.rows.insert(ix + 1, TreeRow::InputError { depth, message });
        }
    }

    fn scroll_to_path(&self, path: &str, strategy: ScrollStrategy) {
        if let Some(ix) = self.rows.iter().position(|row| matches!(row, TreeRow::Entry { path: p, .. } if p == path)) {
            self.scroll.scroll_to_item(ix, strategy);
        }
    }

    fn scroll_to_create(&self) {
        if let Some(ix) = self.rows.iter().position(|row| matches!(row, TreeRow::Create { .. })) {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    fn report_problem(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        self.code.update(cx, |code, cx| code.problem(message, cx));
    }

    fn on_code_changed(&mut self, cx: &mut Context<Self>) {
        let (next_folder, next_front) = {
            let code = self.code.read(cx);
            (
                code.folder().map(str::to_owned),
                code.front().filter(|doc| doc.is_file()).map(|doc| doc.path.clone()),
            )
        };
        if next_folder != self.folder {
            self.inline = None;
            self.reload_task = None;
            self.reload_pending = false;
            self.reveal_task = None;
            self.dir_tasks.clear();
            self.folder = next_folder;
            self.front_file = next_front.clone();
            if let Some(folder) = self.folder.clone() {
                let loaded = self.folders.get(&folder).is_some_and(|data| data.children.contains_key(""));
                let data = self.folders.entry(folder).or_default();
                if data.selected.is_none()
                    && let Some(path) = next_front
                {
                    data.selected = Some(SelectedEntry { path, dir: false });
                }
                self.rebuild_rows();
                if !loaded {
                    self.request_reload(cx);
                }
            } else {
                self.rows.clear();
            }
            cx.notify();
            return;
        }
        if next_front != self.front_file {
            self.front_file = next_front.clone();
            if let (Some(folder), Some(path)) = (&self.folder, next_front) {
                self.folders.entry(folder.clone()).or_default().selected = Some(SelectedEntry { path, dir: false });
            }
            self.rebuild_rows();
            cx.notify();
        }
    }

    fn on_code_event(&mut self, event: &CodeEvent, cx: &mut Context<Self>) {
        match event {
            CodeEvent::DiskChanged { folder } => {
                if self.folder.as_deref() == Some(folder.as_str()) {
                    self.request_reload(cx);
                }
            }
            CodeEvent::RevealInTree { folder, path } => {
                if self.folder.as_deref() == Some(folder.as_str()) {
                    self.reveal_path(path, cx);
                }
            }
            CodeEvent::Moved { folder, from, to } => {
                if let Some(data) = self.folders.get_mut(folder) {
                    rewrite_after_move(data, from, to);
                }
                if let Some(clip) = &mut self.clipboard
                    && clip.root == *folder
                    && is_within(&clip.path, from)
                {
                    clip.path = rewrite_prefix(&clip.path, from, to);
                }
                if self.folder.as_deref() == Some(folder.as_str()) {
                    if let Some(front) = &mut self.front_file
                        && is_within(front, from)
                    {
                        *front = rewrite_prefix(front, from, to);
                    }
                    self.rebuild_rows();
                    cx.notify();
                }
            }
            CodeEvent::Goto { .. }
            | CodeEvent::AskClose { .. }
            | CodeEvent::Saved { .. }
            | CodeEvent::Save
            | CodeEvent::ToggleBlame
            | CodeEvent::Edit(_)
            | CodeEvent::ToggleWrap
            | CodeEvent::NextChange
            | CodeEvent::PrevChange
            | CodeEvent::RevertChange
            | CodeEvent::SendSelectionToChat
            | CodeEvent::SendToChat(_)
            | CodeEvent::Note(_)
            | CodeEvent::Language(_)
            | CodeEvent::Places(_)
            | CodeEvent::Problem(_) => {}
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
        let mut dirs = vec![String::new()];
        if let Some(data) = self.folders.get(&folder) {
            let mut expanded: Vec<String> = data.expanded.iter().cloned().collect();
            expanded.sort();
            dirs.extend(expanded);
        }
        // Start every command before awaiting so they run concurrently off the main thread.
        let dir_futs: Vec<_> = dirs
            .into_iter()
            .map(|dir| {
                let fut = work.list_dir(&folder, &dir);
                (dir, fut)
            })
            .collect();
        let git_fut = work.git_status(&folder);
        let task = cx.spawn(async move |this, cx| {
            let mut results: Vec<(String, Result<Vec<FsEntry>, FsError>)> = Vec::with_capacity(dir_futs.len());
            for (dir, fut) in dir_futs {
                results.push((dir, fut.await));
            }
            let git_result = git_fut.await;
            let _ = this.update(cx, |this, cx| {
                if this.folder.as_deref() != Some(folder.as_str()) {
                    return;
                }
                let data = this.folders.entry(folder.clone()).or_default();
                for (dir, result) in results {
                    match result {
                        Ok(entries) => {
                            if dir.is_empty() {
                                data.root_error = None;
                            } else {
                                data.loading.remove(&dir);
                            }
                            data.children.insert(dir, entries);
                        }
                        Err(err) => {
                            if dir.is_empty() {
                                data.root_error = Some(err.message);
                            } else {
                                data.loading.remove(&dir);
                                if matches!(err.kind, "not_found" | "invalid_path") {
                                    prune_after_delete(data, &dir);
                                }
                            }
                        }
                    }
                }
                let expanded = data.expanded.clone();
                data.children.retain(|dir, _| dir.is_empty() || expanded.contains(dir));
                if let Ok(status) = git_result {
                    data.git = GitMarks::from_status(&status);
                }
                this.rebuild_rows();
                this.reload_task = None;
                cx.notify();
                if std::mem::take(&mut this.reload_pending) {
                    this.start_reload(cx);
                }
            });
        });
        self.reload_task = Some(task);
    }

    fn load_dir(&mut self, dir: String, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let key = (folder.clone(), dir.clone());
        if self.dir_tasks.contains_key(&key) {
            return;
        }
        let work = self.code.read(cx).work.clone();
        self.folders.entry(folder.clone()).or_default().loading.insert(dir.clone());
        self.rebuild_rows();
        cx.notify();

        let fut = work.list_dir(&folder, &dir);
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                this.dir_tasks.remove(&task_key);
                if this.folder.as_deref() != Some(folder.as_str()) {
                    return;
                }
                let data = this.folders.entry(folder).or_default();
                data.loading.remove(&dir);
                match result {
                    Ok(entries) => {
                        data.children.insert(dir, entries);
                    }
                    Err(err) => {
                        this.report_problem(err.message, cx);
                    }
                }
                this.rebuild_rows();
                cx.notify();
            });
        });
        self.dir_tasks.insert(key, task);
    }

    fn reveal_path(&mut self, raw_path: &str, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let path = normalize_rel(raw_path);
        if path.is_empty() {
            return;
        }
        let parent = parent_dir(&path).to_owned();
        let ancestors = ancestor_dirs(&parent);
        let mut dirs_to_load = Vec::new();
        {
            let data = self.folders.entry(folder.clone()).or_default();
            if !data.children.contains_key("") {
                dirs_to_load.push(String::new());
            }
            for dir in &ancestors {
                data.expanded.insert(dir.clone());
                if !data.children.contains_key(dir) {
                    data.loading.insert(dir.clone());
                    dirs_to_load.push(dir.clone());
                }
            }
            if data.find_entry(&path).is_none() && !dirs_to_load.contains(&parent) {
                dirs_to_load.push(parent.clone());
            }
            let dir = data.find_entry(&path).is_some_and(|entry| entry.dir);
            data.selected = Some(SelectedEntry { path: path.clone(), dir });
        }
        self.rebuild_rows();
        cx.notify();

        if dirs_to_load.is_empty() {
            self.scroll_to_path(&path, ScrollStrategy::Center);
            return;
        }

        let work = self.code.read(cx).work.clone();
        let futs: Vec<_> = dirs_to_load
            .into_iter()
            .map(|dir| {
                let fut = work.list_dir(&folder, &dir);
                (dir, fut)
            })
            .collect();
        self.reveal_task = Some(cx.spawn(async move |this, cx| {
            let mut results = Vec::with_capacity(futs.len());
            for (dir, fut) in futs {
                results.push((dir, fut.await));
            }
            let _ = this.update(cx, |this, cx| {
                this.reveal_task = None;
                if this.folder.as_deref() != Some(folder.as_str()) {
                    return;
                }
                let data = this.folders.entry(folder).or_default();
                for (dir, result) in results {
                    data.loading.remove(&dir);
                    if let Ok(entries) = result {
                        data.children.insert(dir, entries);
                    }
                }
                if let Some(entry) = data.find_entry(&path) {
                    data.selected = Some(SelectedEntry { path: path.clone(), dir: entry.dir });
                }
                this.rebuild_rows();
                this.scroll_to_path(&path, ScrollStrategy::Center);
                cx.notify();
            });
        }));
    }

    fn toggle_dir(&mut self, dir: String, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let needs_load = {
            let data = self.folders.entry(folder).or_default();
            data.selected = Some(SelectedEntry { path: dir.clone(), dir: true });
            if data.expanded.remove(&dir) {
                false
            } else {
                data.expanded.insert(dir.clone());
                !data.children.contains_key(&dir)
            }
        };
        self.rebuild_rows();
        cx.notify();
        if needs_load {
            self.load_dir(dir, cx);
        }
    }

    fn open_file(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        self.folders.entry(folder).or_default().selected = Some(SelectedEntry { path: path.clone(), dir: false });
        self.front_file = Some(path.clone());
        self.rebuild_rows();
        cx.notify();
        self.code.update(cx, |code, cx| code.open(Doc::file(path), None, cx));
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        if let Some(data) = self.folders.get_mut(&folder) {
            data.expanded.clear();
            if data.selected.as_ref().is_some_and(|sel| !parent_dir(&sel.path).is_empty()) {
                data.selected = None;
            }
        }
        self.rebuild_rows();
        cx.notify();
    }

    /// A click or right click beside the rows: what follows goes to the folder itself.
    fn deselect(&mut self, cx: &mut Context<Self>) {
        let Some(data) = self.folder.as_ref().and_then(|folder| self.folders.get_mut(folder)) else { return };
        if data.selected.take().is_some() {
            cx.notify();
        }
    }

    fn select_row(&mut self, path: String, dir: bool, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        self.folders.entry(folder).or_default().selected = Some(SelectedEntry { path, dir });
        cx.notify();
    }

    fn start_create(&mut self, kind: CreateKind, explicit_dir: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let (target_dir, to_load) = {
            let data = self.folders.entry(folder).or_default();
            let target_dir = explicit_dir.unwrap_or_else(|| target_folder_for_selection(data.selected.as_ref()));
            let mut to_load = Vec::new();
            for dir in ancestor_dirs(&target_dir) {
                data.expanded.insert(dir.clone());
                if !data.children.contains_key(&dir) {
                    to_load.push(dir);
                }
            }
            (target_dir, to_load)
        };
        let placeholder = match kind {
            CreateKind::File => "파일 이름",
            CreateKind::Folder => "폴더 이름",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = self.subscribe_inline(&input, window, cx);
        let to_focus = input.clone();
        // Defer focus so a closing context menu does not immediately blur the new field.
        window.defer(cx, move |window, cx| {
            to_focus.update(cx, |input, cx| input.focus(window, cx));
        });
        self.inline = Some(InlineEdit {
            kind: InlineKind::Create { kind, target_dir },
            input,
            error: None,
            _subscription: subscription,
        });
        self.rebuild_rows();
        self.scroll_to_create();
        cx.notify();
        for dir in to_load {
            self.load_dir(dir, cx);
        }
    }

    fn start_rename(&mut self, entry: SelectedEntry, window: &mut Window, cx: &mut Context<Self>) {
        let name = base_name(&entry.path).to_owned();
        let sel_end = rename_selection_end(&name, entry.dir);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let subscription = self.subscribe_inline(&input, window, cx);
        let to_focus = input.clone();
        window.defer(cx, move |window, cx| {
            to_focus.update(cx, |input, cx| {
                input.focus(window, cx);
                input.set_selected_range(0..sel_end, cx);
            });
        });
        let path = entry.path.clone();
        self.inline = Some(InlineEdit {
            kind: InlineKind::Rename { path: entry.path, dir: entry.dir },
            input,
            error: None,
            _subscription: subscription,
        });
        self.rebuild_rows();
        self.scroll_to_path(&path, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn subscribe_inline(&self, input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe_in(input, window, |this, input, event: &InputEvent, window, cx| match event {
            // Enter that finishes an IME syllable must not commit the entry name.
            InputEvent::PressEnter { .. } if !input.read(cx).is_composing() => {
                this.commit_inline(true, window, cx);
            }
            // Scrolled out of the list, the input loses its element but keeps the window's focus.
            InputEvent::Blur if !input.focus_handle(cx).is_focused(window) => this.blur_inline(input, window, cx),
            InputEvent::Change => {
                if this.inline.as_mut().and_then(|inline| inline.error.take()).is_some() {
                    this.rebuild_rows();
                }
                cx.notify();
            }
            _ => {}
        })
    }

    /// Leaving the input takes the name, as Enter does; nothing new typed gives the edit up.
    fn blur_inline(&mut self, input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inline) = self.inline.as_ref().filter(|inline| &inline.input == input) else { return };
        let value = input.read(cx).value();
        let name = value.trim();
        let unchanged = matches!(&inline.kind, InlineKind::Rename { path, .. } if name == base_name(path));
        if name.is_empty() || unchanged {
            self.cancel_inline(false, window, cx);
        } else if inline.error.is_none() {
            self.commit_inline(false, window, cx);
        }
    }

    fn cancel_inline(&mut self, refocus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline.take().is_none() {
            return;
        }
        self.rebuild_rows();
        cx.notify();
        if refocus {
            let focus = self.focus.clone();
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
    }

    fn show_inline_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        if let Some(inline) = &mut self.inline {
            inline.error = Some(message.into());
        }
        self.rebuild_rows();
        cx.notify();
    }

    /// The disk refused the name: the input comes back with the reason, unless something else is
    /// being edited by now.
    fn reopen_inline(&mut self, folder: &str, mut edit: InlineEdit, message: String, refocus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline.is_some() || self.folder.as_deref() != Some(folder) {
            self.report_problem(message, cx);
            return;
        }
        edit.error = Some(message);
        if refocus {
            edit.input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.inline = Some(edit);
        self.rebuild_rows();
        cx.notify();
    }

    /// `refocus`: the keyboard goes back to the tree; not when it has already gone elsewhere.
    fn commit_inline(&mut self, refocus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else {
            self.cancel_inline(false, window, cx);
            return;
        };
        let Some(inline) = self.inline.as_ref() else { return };
        let raw = inline.input.read(cx).value().to_string();
        let work = self.code.read(cx).work.clone();
        let focus = self.focus.clone();
        let refocus_tree = move |window: &mut Window, cx: &mut Context<Self>| {
            if refocus {
                window.defer(cx, move |window, cx| focus.focus(window, cx));
            }
        };

        match &inline.kind {
            InlineKind::Create { kind, target_dir } => {
                if raw.trim().is_empty() {
                    self.cancel_inline(refocus, window, cx);
                    return;
                }
                let name = match validate_new_entry_name(&raw) {
                    Ok(name) => name,
                    Err(message) => {
                        self.show_inline_error(message, cx);
                        return;
                    }
                };
                let kind = *kind;
                let full_path = join_rel(target_dir, &name);
                let Some(edit) = self.inline.take() else { return };
                self.rebuild_rows();
                cx.notify();
                refocus_tree(window, cx);

                cx.spawn_in(window, async move |this, cx| {
                    let result = match kind {
                        CreateKind::File => work.create_file(&folder, &full_path).await,
                        CreateKind::Folder => work.create_dir(&folder, &full_path).await,
                    };
                    let _ = this.update_in(cx, |this, window, cx| match result {
                        Ok(()) => {
                            if this.folder.as_deref() == Some(folder.as_str()) {
                                let data = this.folders.entry(folder.clone()).or_default();
                                for dir in ancestor_dirs(parent_dir(&full_path)) {
                                    data.expanded.insert(dir);
                                }
                                data.selected = Some(SelectedEntry { path: full_path.clone(), dir: kind == CreateKind::Folder });
                                this.rebuild_rows();
                                cx.notify();
                            }
                            this.code.update(cx, |code, cx| {
                                code.disk_changed(&folder, cx);
                                if kind == CreateKind::File && code.folder() == Some(folder.as_str()) {
                                    code.open(Doc::file(full_path), None, cx);
                                }
                            });
                        }
                        Err(err) => this.reopen_inline(&folder, edit, err.message, refocus, window, cx),
                    });
                })
                .detach();
            }
            InlineKind::Rename { path, dir } => {
                let path = path.clone();
                let dir = *dir;
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed == base_name(&path) {
                    self.cancel_inline(refocus, window, cx);
                    return;
                }
                let name = match validate_rename_name(&raw) {
                    Ok(name) => name,
                    Err(message) => {
                        self.show_inline_error(message, cx);
                        return;
                    }
                };
                let next_path = join_rel(parent_dir(&path), &name);
                let Some(edit) = self.inline.take() else { return };
                self.rebuild_rows();
                cx.notify();
                refocus_tree(window, cx);

                cx.spawn_in(window, async move |this, cx| {
                    let result = work.rename(&folder, &path, &next_path).await;
                    let _ = this.update_in(cx, |this, window, cx| match result {
                        Ok(()) => {
                            this.code.update(cx, |code, cx| {
                                if code.folder() == Some(folder.as_str()) {
                                    code.moved(&path, &next_path, cx);
                                } else {
                                    code.disk_changed(&folder, cx);
                                }
                            });
                            if this.folder.as_deref() == Some(folder.as_str()) {
                                this.folders.entry(folder).or_default().selected =
                                    Some(SelectedEntry { path: next_path, dir });
                                this.rebuild_rows();
                                cx.notify();
                            }
                        }
                        Err(err) => this.reopen_inline(&folder, edit, err.message, refocus, window, cx),
                    });
                })
                .detach();
            }
        }
    }

    fn move_entry(&mut self, src_path: String, target_dir: String, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let src_dir = self
            .folders
            .get(&folder)
            .and_then(|data| data.find_entry(&src_path))
            .is_some_and(|entry| entry.dir);
        let src_path = normalize_rel(&src_path);
        let target_dir = normalize_rel(&target_dir);
        if parent_dir(&src_path) == target_dir {
            return;
        }
        if !can_drop(&src_path, src_dir, &target_dir) {
            self.report_problem("폴더를 자기 자신이나 하위 폴더로 옮길 수 없어요.", cx);
            return;
        }
        let dest = join_rel(&target_dir, base_name(&src_path));
        let work = self.code.read(cx).work.clone();
        cx.spawn(async move |this, cx| {
            let result = work.rename(&folder, &src_path, &dest).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => {
                    if this.clipboard.as_ref().is_some_and(|clip| {
                        clip.mode == ClipMode::Cut && clip.root == folder && clip.path == src_path
                    }) {
                        this.clipboard = None;
                    }
                    if this.folder.as_deref() == Some(folder.as_str()) {
                        let data = this.folders.entry(folder.clone()).or_default();
                        for dir in ancestor_dirs(&target_dir) {
                            data.expanded.insert(dir);
                        }
                    }
                    this.code.update(cx, |code, cx| {
                        if code.folder() == Some(folder.as_str()) {
                            code.moved(&src_path, &dest, cx);
                        } else {
                            code.disk_changed(&folder, cx);
                        }
                    });
                    if this.folder.as_deref() == Some(folder.as_str()) {
                        this.folders.entry(folder).or_default().selected =
                            Some(SelectedEntry { path: dest, dir: src_dir });
                        this.rebuild_rows();
                        cx.notify();
                    }
                }
                Err(err) => this.report_problem(err.message, cx),
            });
        })
        .detach();
    }

    fn set_clipboard(&mut self, mode: ClipMode, entry: SelectedEntry, cx: &mut Context<Self>) {
        let Some(root) = self.folder.clone() else { return };
        self.clipboard = Some(TreeClipboard { mode, root, path: entry.path, dir: entry.dir });
        cx.notify();
    }

    fn paste(&mut self, target_dir: String, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let Some(clip) = self.clipboard.clone().filter(|clip| clip.root == folder) else { return };
        if clip.mode == ClipMode::Cut {
            if parent_dir(&clip.path) == normalize_rel(&target_dir) {
                self.clipboard = None;
                cx.notify();
                return;
            }
            self.move_entry(clip.path, target_dir, cx);
            return;
        }
        let work = self.code.read(cx).work.clone();
        cx.spawn(async move |this, cx| {
            let result = work.copy(&folder, &clip.path, &target_dir).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(created) => {
                    if this.folder.as_deref() == Some(folder.as_str()) {
                        let data = this.folders.entry(folder.clone()).or_default();
                        for dir in ancestor_dirs(&target_dir) {
                            data.expanded.insert(dir);
                        }
                        data.selected = Some(SelectedEntry { path: created, dir: clip.dir });
                        this.rebuild_rows();
                        cx.notify();
                    }
                    this.code.update(cx, |code, cx| code.disk_changed(&folder, cx));
                }
                Err(err) => this.report_problem(err.message, cx),
            });
        })
        .detach();
    }

    /// A copy beside the entry, under a free name.
    fn duplicate(&mut self, entry: SelectedEntry, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        cx.spawn(async move |this, cx| {
            let result = work.copy(&folder, &entry.path, parent_dir(&entry.path)).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(created) => {
                    if this.folder.as_deref() == Some(folder.as_str()) {
                        this.folders.entry(folder.clone()).or_default().selected =
                            Some(SelectedEntry { path: created, dir: entry.dir });
                        this.rebuild_rows();
                        cx.notify();
                    }
                    this.code.update(cx, |code, cx| code.disk_changed(&folder, cx));
                }
                Err(err) => this.report_problem(err.message, cx),
            });
        })
        .detach();
    }

    fn confirm_trash(&mut self, entry: SelectedEntry, window: &mut Window, cx: &mut Context<Self>) {
        let name = base_name(&entry.path);
        let message = if entry.dir {
            format!("'{name}'을(를) 휴지통으로 옮길까요?\n폴더 안의 파일도 함께 옮겨져요.")
        } else {
            format!("'{name}'을(를) 휴지통으로 옮길까요?")
        };
        let tree = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (tree, entry) = (tree.clone(), entry.clone());
            dialog
                .centered()
                .title("휴지통으로 옮기기")
                .description(message.clone())
                .confirm()
                .ok_text("휴지통으로 옮기기")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("취소")
                .on_ok(move |_, _, cx| {
                    let _ = tree.update(cx, |tree, cx| tree.trash_now(entry.clone(), cx));
                    true
                })
        });
    }

    fn trash_now(&mut self, entry: SelectedEntry, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        cx.spawn(async move |this, cx| {
            let result = work.trash(&folder, &entry.path).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => {
                    if let Some(data) = this.folders.get_mut(&folder) {
                        prune_after_delete(data, &entry.path);
                    }
                    if this.clipboard.as_ref().is_some_and(|clip| clip.root == folder && is_within(&clip.path, &entry.path)) {
                        this.clipboard = None;
                    }
                    if this.folder.as_deref() == Some(folder.as_str()) {
                        this.rebuild_rows();
                        cx.notify();
                    }
                    this.code.update(cx, |code, cx| code.disk_changed(&folder, cx));
                }
                Err(err) => this.report_problem(err.message, cx),
            });
        })
        .detach();
    }

    fn move_selection(&mut self, key: KeyMove, cx: &mut Context<Self>) {
        if self.inline.is_some() {
            return;
        }
        let Some(folder) = self.folder.clone() else { return };
        let outcome = self.folders.get(&folder).map_or(MoveOutcome::None, |data| navigate(&self.rows, data, key));
        match outcome {
            MoveOutcome::None => {}
            MoveOutcome::Select(entry) => {
                let path = entry.path.clone();
                self.folders.entry(folder).or_default().selected = Some(entry);
                self.scroll_to_path(&path, ScrollStrategy::Nearest);
                cx.notify();
            }
            MoveOutcome::Expand(dir) => {
                let needs_load = {
                    let data = self.folders.entry(folder).or_default();
                    data.expanded.insert(dir.clone());
                    !data.children.contains_key(&dir)
                };
                self.rebuild_rows();
                cx.notify();
                if needs_load {
                    self.load_dir(dir, cx);
                }
            }
            MoveOutcome::Collapse(dir) => {
                self.folders.entry(folder).or_default().expanded.remove(&dir);
                self.rebuild_rows();
                cx.notify();
            }
        }
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        if self.inline.is_some() {
            return;
        }
        let Some(sel) = self.selected_entry() else { return };
        if sel.dir {
            self.toggle_dir(sel.path, cx);
        } else {
            self.open_file(sel.path, cx);
        }
    }

    fn cancel_cut(&mut self, cx: &mut Context<Self>) {
        if self.inline.is_some() {
            return;
        }
        if self.clipboard.as_ref().is_some_and(|clip| clip.mode == ClipMode::Cut) {
            self.clipboard = None;
            cx.notify();
        }
    }

    /// `buildTreeMenuSections` of `codeHelpers.ts`, for a file or folder.
    fn row_menu(&self, menu: PopupMenu, entry: SelectedEntry, tree: WeakEntity<Self>) -> PopupMenu {
        let Some(folder) = self.folder.clone() else { return menu };
        let has_clip = self.has_clipboard_for_folder();
        let create_dir = target_folder_for_selection(Some(&entry));
        let abs = join_native_path(&folder, &entry.path);
        let abs_text = abs.display().to_string();
        let rel_text = entry.path.clone();
        let [cut_key, copy_key, paste_key, delete_key] =
            if MAC { ["⌘X", "⌘C", "⌘V", "⌘⌫"] } else { ["Ctrl+X", "Ctrl+C", "Ctrl+V", "Delete"] };

        let plain = |label| menu_item(label, "", false, false);

        let (e_file, e_dir, e_cut, e_copy, e_paste, e_double, e_rename, e_trash) = (
            create_dir.clone(),
            create_dir.clone(),
            entry.clone(),
            entry.clone(),
            create_dir,
            entry.clone(),
            entry.clone(),
            entry.clone(),
        );

        let menu = menu
            .min_w(px(210.))
            .item(on_tree(plain("새 파일…"), &tree, move |t, w, cx| t.start_create(CreateKind::File, Some(e_file.clone()), w, cx)))
            .item(on_tree(plain("새 폴더…"), &tree, move |t, w, cx| t.start_create(CreateKind::Folder, Some(e_dir.clone()), w, cx)))
            .separator()
            .item(on_tree(
                menu_item("잘라내기", cut_key, false, false),
                &tree,
                move |t, _, cx| t.set_clipboard(ClipMode::Cut, e_cut.clone(), cx),
            ))
            .item(on_tree(
                menu_item("복사", copy_key, false, false),
                &tree,
                move |t, _, cx| t.set_clipboard(ClipMode::Copy, e_copy.clone(), cx),
            ))
            .item(on_tree(
                menu_item("붙여넣기", paste_key, false, !has_clip),
                &tree,
                move |t, _, cx| t.paste(e_paste.clone(), cx),
            ))
            .item(on_tree(plain("복제"), &tree, move |t, _, cx| t.duplicate(e_double.clone(), cx)))
            .separator()
            .item(on_tree(
                menu_item("이름 바꾸기…", "F2", false, false),
                &tree,
                move |t, w, cx| t.start_rename(e_rename.clone(), w, cx),
            ))
            .item(on_tree(
                menu_item("삭제", delete_key, true, false),
                &tree,
                move |t, w, cx| t.confirm_trash(e_trash.clone(), w, cx),
            ))
            .separator()
            .item(plain("경로 복사").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(abs_text.clone()));
            }))
            .item(plain("상대 경로 복사").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(rel_text.clone()));
            }))
            .item(plain(reveal_label()).on_click({
                let abs = abs.clone();
                move |_, _, cx| cx.reveal_path(&abs)
            }));
        if entry.dir {
            return menu;
        }
        menu.item(plain("채팅에 첨부").on_click(move |_, _, cx| attach_to_chat(vec![abs.clone()], cx)))
    }

    /// The menu of the space beside the rows.
    fn empty_menu(&self, menu: PopupMenu, tree: WeakEntity<Self>) -> PopupMenu {
        let Some(folder) = self.folder.clone() else { return menu };
        let has_clip = self.has_clipboard_for_folder();
        let plain = |label| menu_item(label, "", false, false);
        let paste_key = if MAC { "⌘V" } else { "Ctrl+V" };
        let (root, path_text) = (PathBuf::from(&folder), folder.clone());
        menu.min_w(px(210.))
            .item(on_tree(plain("새 파일…"), &tree, |t, w, cx| t.start_create(CreateKind::File, Some(String::new()), w, cx)))
            .item(on_tree(plain("새 폴더…"), &tree, |t, w, cx| t.start_create(CreateKind::Folder, Some(String::new()), w, cx)))
            .separator()
            .item(on_tree(menu_item("붙여넣기", paste_key, false, !has_clip), &tree, |t, _, cx| t.paste(String::new(), cx)))
            .separator()
            .item(on_tree(plain("새로고침"), &tree, |t, _, cx| t.request_reload(cx)))
            .item(on_tree(plain("모두 접기"), &tree, |t, _, cx| t.collapse_all(cx)))
            .separator()
            .item(plain(open_folder_label()).on_click(move |_, _, cx| cx.reveal_path(&root)))
            .item(plain("경로 복사").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(path_text.clone()));
            }))
    }

    /// The row with the name being typed: a new entry, or one being renamed.
    fn render_inline_row(
        &self,
        id: SharedString,
        depth: usize,
        chevron: Option<IconName>,
        dir: bool,
        icon_el: AnyElement,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let escape_input = input.clone();
        let error = self.inline.as_ref().is_some_and(|inline| inline.error.is_some());
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(5.))
            .w_full()
            .h(ROW_HEIGHT)
            .pl(px(row_indent(depth, dir)))
            .pr(px(8.))
            .when(dir, |d| d.child(chevron_slot(chevron, t)))
            .child(icon_el)
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .h(px(22.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if error { t.danger } else { t.accent })
                    .bg(t.surface)
                    .capture_action(cx.listener(move |this, _: &input::Escape, window, cx| {
                        // While composing, Escape belongs to the input method.
                        if !escape_input.read(cx).is_composing() {
                            cx.stop_propagation();
                            this.cancel_inline(true, window, cx);
                        }
                    }))
                    .child(Input::new(input).appearance(false).xsmall().px(px(5.)).text_size(text(12.5))),
            )
            .into_any_element()
    }

    fn render_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(ix).cloned() else { return Empty.into_any_element() };
        let t = tokens(cx);
        match row {
            TreeRow::Create { target_dir, kind, depth } => {
                let Some(inline) = self.inline.as_ref() else { return Empty.into_any_element() };
                let input = inline.input.clone();
                let dir = kind == CreateKind::Folder;
                let value = input.read(cx).value().to_string();
                let icon = if dir { IconName::Folder } else { file_icon(&value) };
                let color = if dir { t.accent } else { t.muted };
                let icon_el = file_icons::element(
                    &value,
                    dir,
                    false,
                    px(14.),
                    1.0,
                    move || Icon::new(icon).flex_none().size(px(14.)).text_color(color).into_any_element(),
                    cx,
                );
                let id = SharedString::from(format!("tree-create-{target_dir}"));
                self.render_inline_row(id, depth, None, dir, icon_el, &input, cx)
            }
            TreeRow::Loading { dir, depth } => {
                status_row(format!("tree-loading-{dir}"), depth, t).child("불러오는 중...").into_any_element()
            }
            TreeRow::EmptyDir { dir, depth } => {
                status_row(format!("tree-empty-{dir}"), depth, t).child("비어 있어요").into_any_element()
            }
            TreeRow::InputError { depth, message } => div()
                .id("tree-input-error")
                .debug_selector(|| "tree-input-error".into())
                .flex()
                .items_center()
                .w_full()
                .h(ROW_HEIGHT)
                // `.code-tree-create-error` starts 24px right of its row.
                .pl(px(row_indent(depth, true) + 24.))
                .pr(px(8.))
                .text_size(text(11.5))
                .text_color(t.danger)
                .child(div().min_w_0().truncate().child(message))
                .into_any_element(),
            TreeRow::Entry { path, name, dir, depth, expanded, ignored } => {
                let renaming = match &self.inline {
                    Some(InlineEdit { kind: InlineKind::Rename { path: p, .. }, input, .. }) if p == &path => {
                        Some(input.clone())
                    }
                    _ => None,
                };
                let chevron = if expanded { IconName::ChevronDown } else { IconName::ChevronRight };
                if let Some(input) = renaming {
                    let value = input.read(cx).value().to_string();
                    let lookup = if value.is_empty() { path.as_str() } else { value.as_str() };
                    let icon = if dir {
                        if expanded { IconName::FolderOpen } else { IconName::Folder }
                    } else {
                        file_icon(lookup)
                    };
                    let color = if dir { t.accent } else { t.muted };
                    let icon_el = file_icons::element(
                        lookup,
                        dir,
                        expanded,
                        px(14.),
                        1.0,
                        move || Icon::new(icon).flex_none().size(px(14.)).text_color(color).into_any_element(),
                        cx,
                    );
                    let id = SharedString::from(format!("tree-rename-{path}"));
                    return self.render_inline_row(id, depth, Some(chevron), dir, icon_el, &input, cx);
                }

                let folder = self.folder.clone().unwrap_or_default();
                let data = self.current_data();
                let selected = data.and_then(|d| d.selected.as_ref()).is_some_and(|sel| sel.path == path);
                let active = !dir && self.front_file.as_deref() == Some(path.as_str());
                let mark = data.and_then(|d| if dir { d.git.dir(&path) } else { d.git.file(&path) });
                let cut = self.is_cut(&path);
                let text_color = match mark {
                    Some(mark) => git_color(mark, t),
                    None if active => t.accent,
                    None if ignored => t.muted,
                    None => t.text,
                };
                let icon = if dir {
                    if expanded { IconName::FolderOpen } else { IconName::Folder }
                } else {
                    file_icon(&path)
                };
                let icon_color = if dir || active { t.accent } else { t.muted };
                let row_id = SharedString::from(format!("tree-row-{path}"));
                let selector = row_id.to_string();
                let (click_path, right_path, menu_entry) = (
                    path.clone(),
                    path.clone(),
                    SelectedEntry { path: path.clone(), dir },
                );
                let drag = DragEntry { folder: folder.clone(), path: path.clone(), name: name.clone(), dir };
                let tree = cx.weak_entity();
                let (drop_folder, drop_target, check_folder, check_target) =
                    (folder.clone(), path.clone(), folder.clone(), path.clone());
                let (style_folder, style_target) = (folder, path.clone());

                div()
                    .id(row_id)
                    .debug_selector(move || selector)
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .w_full()
                    .h(ROW_HEIGHT)
                    .pl(px(row_indent(depth, dir)))
                    .pr(px(8.))
                    .cursor_pointer()
                    .text_size(text(12.5))
                    .text_color(text_color)
                    .when(active, |d| d.bg(t.accent_soft).font_weight(FontWeight::MEDIUM))
                    .when(!active && selected, |d| d.bg(t.hover))
                    .when(cut, |d| d.opacity(0.55))
                    // The open file keeps its colour under the pointer.
                    .when(!active, |d| d.hover(|style| style.bg(t.hover)))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, _, cx| {
                        this.select_row(right_path.clone(), dir, cx);
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.focus(window, cx);
                        if dir {
                            this.toggle_dir(click_path.clone(), cx);
                        } else {
                            this.open_file(click_path.clone(), cx);
                        }
                    }))
                    .on_drag(drag, |drag, _, _, cx| {
                        cx.new(|_| DragGhost { name: drag.name.clone(), dir: drag.dir })
                    })
                    .when(dir, |d| {
                        d.can_drop(move |value, _, _| {
                            value.downcast_ref::<DragEntry>().is_some_and(|drag| {
                                drag.folder == check_folder && can_drop(&drag.path, drag.dir, &check_target)
                            })
                        })
                        .drag_over::<DragEntry>(move |style, drag, _, _| {
                            if drag.folder == style_folder && can_drop(&drag.path, drag.dir, &style_target) {
                                style.bg(t.accent_soft).border_1().border_color(t.accent)
                            } else {
                                style
                            }
                        })
                        .on_drop(cx.listener(move |this, drag: &DragEntry, _, cx| {
                            if drag.folder == drop_folder && can_drop(&drag.path, drag.dir, &drop_target) {
                                cx.stop_propagation();
                                this.move_entry(drag.path.clone(), drop_target.clone(), cx);
                            }
                        }))
                    })
                    .context_menu(move |menu, _, cx| {
                        match tree.upgrade() {
                            Some(open) => open.read(cx).row_menu(menu, menu_entry.clone(), tree.clone()),
                            None => menu,
                        }
                    })
                    .occlude(true)
                    .when(dir, |d| d.child(chevron_slot(Some(chevron), t)))
                    .child(file_icons::element(
                        &path,
                        dir,
                        expanded,
                        px(14.),
                        if ignored { 0.6 } else { 1.0 },
                        move || {
                            Icon::new(icon)
                                .flex_none()
                                .size(px(14.))
                                .text_color(icon_color)
                                .when(ignored, |i| i.opacity(0.6))
                                .into_any_element()
                        },
                        cx,
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .children(mark.map(|mark| {
                        if dir {
                            div()
                                .flex_none()
                                .size(px(6.))
                                .rounded_full()
                                .bg(git_color(mark, t))
                                .into_any_element()
                        } else {
                            div()
                                .flex_none()
                                .pl(px(4.))
                                .text_size(text(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(git_color(mark, t))
                                .child(mark.letter())
                                .into_any_element()
                        }
                    }))
                    .into_any_element()
            }
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        // Nothing can be made in a folder that cannot be read.
        let broken = self.current_data().is_some_and(|data| data.root_error.is_some());
        let btn = |id, icon, name, off: bool| {
            let mut button = icon_button(id, icon, 13., 22., cx).rounded(px(5.)).named(name);
            if off {
                button.hovered = None;
                button.opacity(0.5)
            } else {
                button.cursor_pointer()
            }
        };
        let new_file = btn("tree-new-file", IconName::FilePlus, "새 파일", broken).when(!broken, |d| {
            d.on_click(cx.listener(|this, _, window, cx| this.start_create(CreateKind::File, None, window, cx)))
        });
        let new_folder = btn("tree-new-folder", IconName::FolderPlus, "새 폴더", broken).when(!broken, |d| {
            d.on_click(cx.listener(|this, _, window, cx| this.start_create(CreateKind::Folder, None, window, cx)))
        });
        let refresh = btn("tree-refresh", IconName::RefreshCw, "새로고침", false)
            .on_click(cx.listener(|this, _, _, cx| this.request_reload(cx)));
        let name = self.folder.as_deref().map(|path| base_name(path).to_owned()).unwrap_or("파일".into());
        let mut title = Trigger::new("folders").min_w_0().h(px(22.)).px(px(6.)).gap(px(3.)).rounded(px(5.));
        title.hovered = Some((t.hover.into(), t.text.into()));
        let title = title
            .flex_shrink(1.)
            .cursor_pointer()
            .text_size(text(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_2)
            .named("폴더 바꾸기")
            .child(div().min_w_0().truncate().child(name))
            .child(Icon::new(IconName::ChevronDown).size(px(12.)).flex_none().text_color(t.muted));
        let title = match self.frame.clone() {
            Some(frame) => title
                .dropdown_menu(move |menu, window, cx| folder_menu(&frame, menu.min_w(px(220.)), window, cx))
                .into_any_element(),
            None => title.into_any_element(),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .h(px(30.))
            // With the trigger's own padding the name starts 10px in.
            .pl(px(4.))
            .pr(px(6.))
            .border_b_1()
            .border_color(t.border)
            .child(div().flex().flex_1().min_w_0().child(title))
            .child(div().flex().flex_none().items_center().gap(px(2.)).child(new_file).child(new_folder).child(refresh))
    }

    fn body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let status = |text: String, color: Rgba| {
            div().px(px(12.)).py(px(8.)).text_size(crate::theme::text(12.)).text_color(color).child(text).into_any_element()
        };
        let Some(data) = self.current_data() else {
            return status("열린 폴더가 없어요.".into(), t.muted);
        };
        if let Some(error) = &data.root_error {
            return status(error.clone(), t.danger);
        }
        if !data.children.contains_key("") {
            return status("불러오는 중...".into(), t.muted);
        }
        if self.rows.is_empty() {
            return status("표시할 파일이 없어요.".into(), t.muted);
        }
        uniform_list(
            "file-tree-rows",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range.map(|ix| this.render_row(ix, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full()
        .py(px(4.))
        .into_any_element()
    }
}

/// `.code-tree-chev`; empty for a folder that does not exist yet.
fn chevron_slot(chevron: Option<IconName>, t: Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(14.))
        .text_color(t.muted)
        .children(chevron.map(|chevron| Icon::new(chevron).size(px(13.))))
}

fn status_row(id: String, depth: usize, t: Tokens) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .flex()
        .items_center()
        .w_full()
        .h(ROW_HEIGHT)
        .pl(px(status_indent(depth)))
        .pr(px(8.))
        .text_size(text(12.))
        .text_color(t.muted)
}

impl Render for FileTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let header = self.header(cx);
        let body = self.body(cx);
        let tree = cx.weak_entity();
        let drop_folder = self.folder.clone().unwrap_or_default();
        let check_folder = drop_folder.clone();

        div()
            .id("file-tree")
            .track_focus(&self.focus)
            .when(self.inline.is_none(), |d| d.key_context(KEY_CONTEXT))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_selection(KeyMove::Up, cx)))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_selection(KeyMove::Down, cx)))
            .on_action(cx.listener(|this, _: &CollapseOrParent, _, cx| this.move_selection(KeyMove::Left, cx)))
            .on_action(cx.listener(|this, _: &ExpandOrChild, _, cx| this.move_selection(KeyMove::Right, cx)))
            .on_action(cx.listener(|this, _: &OpenSelected, _, cx| this.open_selected(cx)))
            .on_action(cx.listener(|this, _: &RenameSelected, window, cx| {
                if this.inline.is_none()
                    && let Some(sel) = this.selected_entry()
                {
                    this.start_rename(sel, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TrashSelected, window, cx| {
                if this.inline.is_none()
                    && let Some(sel) = this.selected_entry()
                {
                    this.confirm_trash(sel, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopyEntry, _, cx| {
                if this.inline.is_none()
                    && let Some(sel) = this.selected_entry()
                {
                    this.set_clipboard(ClipMode::Copy, sel, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CutEntry, _, cx| {
                if this.inline.is_none()
                    && let Some(sel) = this.selected_entry()
                {
                    this.set_clipboard(ClipMode::Cut, sel, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PasteEntry, _, cx| {
                if this.inline.is_none() {
                    let target = target_folder_for_selection(this.selected_entry().as_ref());
                    this.paste(target, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CancelCut, _, cx| this.cancel_cut(cx)))
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            // Inside the card's corners: GPUI does not clip children to them.
            .rounded_b(px(9.))
            .bg(t.sidebar)
            .text_color(t.text)
            .child(header)
            .child(
                div()
                    .id("file-tree-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .can_drop(move |value, _, _| {
                        value.downcast_ref::<DragEntry>().is_some_and(|drag| {
                            drag.folder == check_folder && can_drop(&drag.path, drag.dir, "")
                        })
                    })
                    .on_drop(cx.listener(move |this, drag: &DragEntry, _, cx| {
                        if drag.folder == drop_folder && can_drop(&drag.path, drag.dir, "") {
                            this.move_entry(drag.path.clone(), String::new(), cx);
                        }
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus(window, cx);
                        this.deselect(cx);
                    }))
                    .context_menu(move |menu, _, cx| {
                        match tree.upgrade() {
                            Some(open) => {
                                open.update(cx, |tree, cx| tree.deselect(cx));
                                open.read(cx).empty_menu(menu, tree.clone())
                            }
                            None => menu,
                        }
                    })
                    .occlude(true)
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        code::tests::{TempFolder, code_on},
        shell_menu::ShellAssets,
    };
    use gpui_component::Root;
    use std::prelude::v1::test;

    fn mount(code: Entity<Code>, cx: &mut TestAppContext) -> (Entity<FileTree>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        cx.update(bind_keys);
        let mut tree = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| FileTree::new(code.clone(), None, window, cx));
            tree = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        (tree.unwrap(), cx)
    }

    fn visible_paths(tree: &Entity<FileTree>, cx: &mut VisualTestContext) -> Vec<String> {
        tree.read_with(cx, |tree, _| {
            tree.rows
                .iter()
                .filter_map(|row| match row {
                    TreeRow::Entry { path, .. } => Some(path.clone()),
                    _ => None,
                })
                .collect()
        })
    }

    #[gpui::test]
    fn expands_folder_opens_file_tracks_front_doc_and_remembers_per_folder(cx: &mut TestAppContext) {
        let a = TempFolder::new("tree-open-a", &[("src/main.rs", "fn main() {}"), ("README.md", "hi")]);
        let b = TempFolder::new("tree-open-b", &[("only.txt", "b")]);
        let code = code_on(&a, cx);
        let (tree, cx) = mount(code.clone(), cx);

        assert_eq!(visible_paths(&tree, cx), ["src", "README.md"]);
        tree.update(cx, |tree, cx| tree.toggle_dir("src".into(), cx));
        cx.run_until_parked();
        assert_eq!(visible_paths(&tree, cx), ["src", "src/main.rs", "README.md"]);

        tree.update(cx, |tree, cx| tree.open_file("src/main.rs".into(), cx));
        cx.run_until_parked();
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::file("src/main.rs")));

        code.update(cx, |c, cx| c.open(Doc::file("README.md"), None, cx));
        cx.run_until_parked();
        assert_eq!(
            tree.read_with(cx, |t, _| t.selected_entry()),
            Some(SelectedEntry { path: "README.md".into(), dir: false })
        );

        code.update(cx, |c, cx| c.set_folder(Some(b.path().to_owned()), cx));
        cx.run_until_parked();
        assert_eq!(visible_paths(&tree, cx), ["only.txt"]);

        code.update(cx, |c, cx| c.set_folder(Some(a.path().to_owned()), cx));
        cx.run_until_parked();
        assert_eq!(visible_paths(&tree, cx), ["src", "src/main.rs", "README.md"]);
        assert_eq!(
            tree.read_with(cx, |t, _| t.selected_entry()),
            Some(SelectedEntry { path: "README.md".into(), dir: false })
        );
    }

    #[gpui::test]
    fn creates_nested_file_opens_it_and_ignores_enter_while_composing(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tree-create", &[]);
        let code = code_on(&folder, cx);
        let (tree, cx) = mount(code.clone(), cx);

        tree.update_in(cx, |tree, window, cx| tree.start_create(CreateKind::File, Some(String::new()), window, cx));
        cx.run_until_parked();

        let input = tree.read_with(cx, |tree, _| tree.inline.as_ref().unwrap().input.clone());
        input.update_in(cx, |input, window, cx| {
            input.replace_and_mark_text_in_range(None, "a/b.txt", None, window, cx);
            assert!(input.is_composing());
            cx.emit(InputEvent::PressEnter { secondary: false, shift: false });
        });
        cx.run_until_parked();
        assert!(!folder.0.join("a/b.txt").exists(), "Enter while composing must not commit");

        input.update_in(cx, |input, window, cx| {
            input.replace_text_in_range(None, "a/b.txt", window, cx);
            assert!(!input.is_composing());
            cx.emit(InputEvent::PressEnter { secondary: false, shift: false });
        });
        cx.run_until_parked();

        assert!(folder.0.join("a/b.txt").is_file());
        assert_eq!(visible_paths(&tree, cx), ["a", "a/b.txt"]);
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::file("a/b.txt")));
        assert_eq!(
            tree.read_with(cx, |t, _| t.selected_entry()),
            Some(SelectedEntry { path: "a/b.txt".into(), dir: false })
        );
    }

    #[gpui::test]
    fn renaming_folder_updates_open_tab_and_file_rename_selects_stem(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tree-rename", &[("src/lib.rs", "pub fn x() {}")]);
        let code = code_on(&folder, cx);
        let (tree, cx) = mount(code.clone(), cx);

        tree.update(cx, |tree, cx| tree.toggle_dir("src".into(), cx));
        cx.run_until_parked();
        code.update(cx, |code, cx| code.open(Doc::file("src/lib.rs"), None, cx));
        cx.run_until_parked();

        tree.update_in(cx, |tree, window, cx| {
            tree.start_rename(SelectedEntry { path: "src/lib.rs".into(), dir: false }, window, cx);
        });
        cx.run_until_parked();
        let file_input = tree.read_with(cx, |tree, _| tree.inline.as_ref().unwrap().input.clone());
        assert_eq!(file_input.read_with(cx, |i, _| i.selected_range()), 0..3);
        tree.update_in(cx, |tree, window, cx| tree.cancel_inline(true, window, cx));
        cx.run_until_parked();

        tree.update_in(cx, |tree, window, cx| {
            tree.start_rename(SelectedEntry { path: "src".into(), dir: true }, window, cx);
        });
        cx.run_until_parked();
        let dir_input = tree.read_with(cx, |tree, _| tree.inline.as_ref().unwrap().input.clone());
        dir_input.update_in(cx, |input, window, cx| {
            input.set_value("core", window, cx);
            cx.emit(InputEvent::PressEnter { secondary: false, shift: false });
        });
        cx.run_until_parked();

        assert!(folder.0.join("core/lib.rs").is_file());
        assert_eq!(visible_paths(&tree, cx), ["core", "core/lib.rs"]);
        assert_eq!(code.read_with(cx, |c, _| c.docs().iter().map(|d| d.doc.path.clone()).collect::<Vec<_>>()), ["core/lib.rs"]);
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::file("core/lib.rs")));
    }

    #[gpui::test]
    fn disk_changed_reloads_keeping_expansion_and_ignores_other_folders(cx: &mut TestAppContext) {
        let a = TempFolder::new("tree-disk-a", &[("src/old.rs", "")]);
        let b = TempFolder::new("tree-disk-b", &[("b.txt", "")]);
        let code = code_on(&a, cx);
        let (tree, cx) = mount(code.clone(), cx);

        tree.update(cx, |tree, cx| tree.toggle_dir("src".into(), cx));
        cx.run_until_parked();
        assert_eq!(visible_paths(&tree, cx), ["src", "src/old.rs"]);

        a.write("src/new.rs", "");
        code.update(cx, |code, cx| {
            code.disk_changed(a.path(), cx);
            code.disk_changed(a.path(), cx);
        });
        cx.run_until_parked();
        assert_eq!(visible_paths(&tree, cx), ["src", "src/new.rs", "src/old.rs"]);

        code.update(cx, |code, cx| code.set_folder(Some(b.path().to_owned()), cx));
        cx.run_until_parked();
        a.write("src/after.rs", "");
        code.update(cx, |code, cx| code.disk_changed(a.path(), cx));
        cx.run_until_parked();
        assert_eq!(visible_paths(&tree, cx), ["b.txt"]);
        let cached_a: Vec<_> = tree.read_with(cx, |tree, _| {
            tree.folders[a.path()].children["src"].iter().map(|e| e.name.clone()).collect()
        });
        assert_eq!(cached_a, ["new.rs", "old.rs"]);
    }

    #[gpui::test]
    fn reveal_in_tree_expands_ancestors_and_selects_deep_path(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tree-reveal", &[("a/b/c/deep.txt", "hi")]);
        let code = code_on(&folder, cx);
        let (tree, cx) = mount(code.clone(), cx);

        assert_eq!(visible_paths(&tree, cx), ["a"]);
        code.update(cx, |code, cx| code.reveal_in_tree("a/b/c/deep.txt", cx));
        cx.run_until_parked();

        assert_eq!(visible_paths(&tree, cx), ["a", "a/b", "a/b/c", "a/b/c/deep.txt"]);
        assert_eq!(
            tree.read_with(cx, |t, _| t.selected_entry()),
            Some(SelectedEntry { path: "a/b/c/deep.txt".into(), dir: false })
        );
    }

    #[gpui::test]
    fn git_status_marks_files_and_folders_including_subfolder_prefix(cx: &mut TestAppContext) {
        let repo = TempFolder::new(
            "tree-git",
            &[
                ("outside.txt", "1"),
                ("sub/mod.rs", "a"),
                ("sub/del.rs", "d"),
                ("sub/clean.rs", "c"),
            ],
        );
        repo.git(&["init"]);
        repo.git(&["add", "."]);
        repo.git(&["commit", "-m", "init"]);

        repo.write("outside.txt", "changed");
        repo.write("sub/mod.rs", "changed");
        std::fs::remove_file(repo.0.join("sub/del.rs")).unwrap();
        repo.write("sub/staged.rs", "new");
        repo.git(&["add", "sub/staged.rs"]);
        repo.write("sub/untracked.rs", "u");

        let code = code_on(&repo, cx);
        let (tree, cx) = mount(code.clone(), cx);
        tree.update(cx, |tree, cx| tree.toggle_dir("sub".into(), cx));
        cx.run_until_parked();

        let marks = tree.read_with(cx, |tree, _| tree.current_data().unwrap().git.clone());
        assert_eq!(marks.file("outside.txt"), Some(GitMark::Modified));
        assert_eq!(marks.file("sub/mod.rs"), Some(GitMark::Modified));
        assert_eq!(marks.file("sub/del.rs"), Some(GitMark::Deleted));
        assert_eq!(marks.file("sub/staged.rs"), Some(GitMark::Added));
        assert_eq!(marks.file("sub/untracked.rs"), Some(GitMark::Untracked));
        assert_eq!(marks.file("sub/clean.rs"), None);
        assert_eq!(marks.dir("sub"), Some(GitMark::Deleted));

        // Open the subfolder itself so `git_status` returns a non-empty `prefix`.
        let sub_path = repo.0.join("sub").to_str().unwrap().to_owned();
        code.update(cx, |code, cx| code.set_folder(Some(sub_path), cx));
        cx.run_until_parked();
        let sub_marks = tree.read_with(cx, |tree, _| tree.current_data().unwrap().git.clone());
        assert_eq!(sub_marks.file("outside.txt"), None);
        assert_eq!(sub_marks.file("mod.rs"), Some(GitMark::Modified));
        assert_eq!(sub_marks.file("staged.rs"), Some(GitMark::Added));
        assert_eq!(sub_marks.file("untracked.rs"), Some(GitMark::Untracked));
        assert_eq!(sub_marks.file("del.rs"), Some(GitMark::Deleted));

        let plain = TempFolder::new("tree-non-git", &[("x.txt", "1")]);
        code.update(cx, |code, cx| code.set_folder(Some(plain.path().to_owned()), cx));
        cx.run_until_parked();
        assert_eq!(tree.read_with(cx, |tree, _| tree.current_data().unwrap().git.clone()), GitMarks::default());
    }

    #[gpui::test]
    fn trash_opens_confirmation_dialog_without_deleting(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tree-trash", &[("keep.txt", "safe")]);
        let code = code_on(&folder, cx);
        let (tree, cx) = mount(code, cx);

        tree.update_in(cx, |tree, window, cx| {
            tree.focus(window, cx);
            tree.select_row("keep.txt".into(), false, cx);
        });
        cx.run_until_parked();
        cx.dispatch_action(TrashSelected);
        cx.run_until_parked();

        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        assert!(folder.0.join("keep.txt").is_file());
    }

    #[gpui::test]
    fn keyboard_clipboard_cut_cancel_and_move_work(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tree-keys", &[("dir/a.txt", "1"), ("note.txt", "2")]);
        let code = code_on(&folder, cx);
        let (tree, cx) = mount(code.clone(), cx);

        tree.update_in(cx, |tree, window, cx| tree.focus(window, cx));
        cx.run_until_parked();
        cx.dispatch_action(MoveDown);
        cx.run_until_parked();
        assert_eq!(
            tree.read_with(cx, |t, _| t.selected_entry()),
            Some(SelectedEntry { path: "dir".into(), dir: true })
        );

        cx.dispatch_action(ExpandOrChild);
        cx.run_until_parked();
        cx.dispatch_action(ExpandOrChild);
        cx.run_until_parked();
        assert_eq!(
            tree.read_with(cx, |t, _| t.selected_entry()),
            Some(SelectedEntry { path: "dir/a.txt".into(), dir: false })
        );

        cx.dispatch_action(OpenSelected);
        cx.run_until_parked();
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::file("dir/a.txt")));

        cx.dispatch_action(CutEntry);
        cx.run_until_parked();
        assert!(tree.read_with(cx, |t, _| t.is_cut("dir/a.txt")));
        cx.dispatch_action(CancelCut);
        cx.run_until_parked();
        assert!(!tree.read_with(cx, |t, _| t.is_cut("dir/a.txt")));

        cx.dispatch_action(CopyEntry);
        cx.run_until_parked();
        cx.dispatch_action(PasteEntry);
        cx.run_until_parked();
        assert!(folder.0.join("dir/a copy.txt").is_file());

        tree.update(cx, |tree, cx| tree.move_entry("dir/a.txt".into(), String::new(), cx));
        cx.run_until_parked();
        assert!(folder.0.join("a.txt").is_file());
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::file("a.txt")));
    }

    fn new_name(tree: &Entity<FileTree>, name: &str, cx: &mut VisualTestContext) -> Entity<InputState> {
        tree.update_in(cx, |tree, window, cx| tree.start_create(CreateKind::File, Some(String::new()), window, cx));
        cx.run_until_parked();
        let input = tree.read_with(cx, |tree, _| tree.inline.as_ref().unwrap().input.clone());
        input.update_in(cx, |input, window, cx| input.replace_text_in_range(None, name, window, cx));
        cx.run_until_parked();
        input
    }

    #[gpui::test]
    fn a_refused_name_says_why_under_the_input_and_leaving_it_takes_a_good_one(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tree-inline", &[("taken.txt", "1")]);
        let code = code_on(&folder, cx);
        let (tree, cx) = mount(code, cx);
        // Without an active window nothing is focused or blurred.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let error = |cx: &mut VisualTestContext| {
            tree.read_with(cx, |tree, _| tree.inline.as_ref().and_then(|inline| inline.error.clone()))
        };

        let input = new_name(&tree, "taken.txt", cx);
        input.update(cx, |_, cx| cx.emit(InputEvent::PressEnter { secondary: false, shift: false }));
        cx.run_until_parked();
        assert!(error(cx).is_some(), "the disk refused it");
        assert!(cx.debug_bounds("tree-input-error").is_some());

        input.update_in(cx, |input, window, cx| input.set_value("a/../b", window, cx));
        input.update(cx, |_, cx| cx.emit(InputEvent::Change));
        cx.run_until_parked();
        assert_eq!(error(cx), None, "typing clears it");
        input.update(cx, |_, cx| cx.emit(InputEvent::PressEnter { secondary: false, shift: false }));
        cx.run_until_parked();
        assert_eq!(error(cx).as_deref(), Some("'.'이나 '..'은 사용할 수 없어요."));
        tree.update_in(cx, |tree, window, cx| tree.cancel_inline(true, window, cx));
        cx.run_until_parked();

        new_name(&tree, "left.txt", cx);
        tree.update_in(cx, |tree, window, cx| tree.focus(window, cx));
        cx.run_until_parked();
        assert!(folder.0.join("left.txt").is_file());
        assert!(tree.read_with(cx, |tree, _| tree.inline.is_none()));
    }

    #[gpui::test]
    fn duplicating_from_the_menu_and_deselecting(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tree-duplicate", &[("a.txt", "1")]);
        let code = code_on(&folder, cx);
        let (tree, cx) = mount(code, cx);

        tree.update(cx, |tree, cx| tree.duplicate(SelectedEntry { path: "a.txt".into(), dir: false }, cx));
        cx.run_until_parked();
        assert!(folder.0.join("a copy.txt").is_file());
        assert_eq!(
            tree.read_with(cx, |t, _| t.selected_entry()),
            Some(SelectedEntry { path: "a copy.txt".into(), dir: false })
        );
        tree.update(cx, |tree, cx| tree.deselect(cx));
        assert_eq!(tree.read_with(cx, |t, _| t.selected_entry()), None);
    }

    #[test]
    fn every_tree_icon_is_bundled() {
        for icon in [
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::File,
            IconName::FileBraces,
            IconName::FileCodeCorner,
            IconName::FilePlus,
            IconName::FileText,
            IconName::Folder,
            IconName::FolderOpen,
            IconName::FolderPlus,
            IconName::RefreshCw,
        ] {
            assert!(ShellAssets.load(&icon.path()).unwrap().is_some(), "{icon:?} missing");
        }
    }
}
