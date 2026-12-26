//! Renders one code-extension view (`Page`) in either the side bar or a main-area tab,
//! plus the lucide-style icon lookup table shared across extension UI.

use std::{collections::HashMap, ops::Range, rc::Rc};

use baton_ext::page::{Body, Button as ExtButton, Page, Row as PageRow, Section as PageSection, Target, Tone};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    menu::{ContextMenuExt as _, PopupMenu},
    spinner::Spinner,
};
use gpui_kit_assets::IconName;

use crate::{
    ext_host::{ExtHost, ExtState},
    file_icons::FileIcons,
    shell_frame::Frame,
    shell_menu::tip,
    side_ui::{self, ROW_HEIGHT, chevron_slot, count_pill, empty_page, head_button, head_row, menu_item, note, row_actions, row_button, section_title},
    theme::{Tokens, text, tokens},
};

const KEY_CONTEXT: &str = "ExtView";
const UNKNOWN_BODY_TEXT: &str = "이 버전의 Baton에서는 볼 수 없는 화면이에요. Baton을 업데이트해 주세요.";

actions!(
    baton_ext_view,
    [
        MoveUp,
        MoveDown,
        CollapseOrParent,
        ExpandOrChild,
        ActivateSelected,
    ]
);

/// Registers keyboard navigation shortcuts for extension views.
pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", MoveUp, context),
        KeyBinding::new("down", MoveDown, context),
        KeyBinding::new("left", CollapseOrParent, context),
        KeyBinding::new("right", ExpandOrChild, context),
        KeyBinding::new("enter", ActivateSelected, context),
        KeyBinding::new("space", ActivateSelected, context),
    ]);
}

/// Every lucide-style icon name Baton ships (from `gpui-kit-assets` default bundle and `ExtraIcons`),
/// sorted alphabetically for documentation and lookup.
pub const ICONS: &[(&str, IconName)] = &[
    ("a-large-small", IconName::ALargeSmall),
    ("arrow-down", IconName::ArrowDown),
    ("arrow-down-to-line", IconName::ArrowDownToLine),
    ("arrow-left", IconName::ArrowLeft),
    ("arrow-left-right", IconName::ArrowLeftRight),
    ("arrow-right", IconName::ArrowRight),
    ("arrow-up", IconName::ArrowUp),
    ("arrow-up-from-line", IconName::ArrowUpFromLine),
    ("asterisk", IconName::Asterisk),
    ("atom", IconName::Atom),
    ("ban", IconName::Ban),
    ("battery", IconName::Battery),
    ("battery-charging", IconName::BatteryCharging),
    ("battery-full", IconName::BatteryFull),
    ("battery-low", IconName::BatteryLow),
    ("battery-medium", IconName::BatteryMedium),
    ("battery-warning", IconName::BatteryWarning),
    ("bell", IconName::Bell),
    ("blocks", IconName::Blocks),
    ("book-open", IconName::BookOpen),
    ("bot", IconName::Bot),
    ("braces", IconName::Braces),
    ("building-2", IconName::Building2),
    ("calendar", IconName::Calendar),
    ("case-sensitive", IconName::CaseSensitive),
    ("chart-pie", IconName::ChartPie),
    ("check", IconName::Check),
    ("chevron-down", IconName::ChevronDown),
    ("chevron-left", IconName::ChevronLeft),
    ("chevron-right", IconName::ChevronRight),
    ("chevron-up", IconName::ChevronUp),
    ("chevrons-down-up", IconName::ChevronsDownUp),
    ("chevrons-up-down", IconName::ChevronsUpDown),
    ("circle-alert", IconName::CircleAlert),
    ("circle-check", IconName::CircleCheck),
    ("circle-user", IconName::CircleUser),
    ("circle-x", IconName::CircleX),
    ("clock", IconName::Clock),
    ("close", IconName::Close),
    ("cloud-download", IconName::CloudDownload),
    ("columns-2", IconName::Columns2),
    ("copy", IconName::Copy),
    ("cpu", IconName::Cpu),
    ("dash", IconName::Dash),
    ("delete", IconName::Delete),
    ("download", IconName::Download),
    ("ellipsis", IconName::Ellipsis),
    ("ellipsis-vertical", IconName::EllipsisVertical),
    ("external-link", IconName::ExternalLink),
    ("eye", IconName::Eye),
    ("eye-off", IconName::EyeOff),
    ("file", IconName::File),
    ("file-braces", IconName::FileBraces),
    ("file-code-corner", IconName::FileCodeCorner),
    ("file-diff", IconName::FileDiff),
    ("file-pen", IconName::FilePen),
    ("file-plus", IconName::FilePlus),
    ("file-text", IconName::FileText),
    ("files", IconName::Files),
    ("film", IconName::Film),
    ("folder", IconName::Folder),
    ("folder-closed", IconName::FolderClosed),
    ("folder-open", IconName::FolderOpen),
    ("folder-plus", IconName::FolderPlus),
    ("frame", IconName::Frame),
    ("gallery-vertical-end", IconName::GalleryVerticalEnd),
    ("git-branch", IconName::GitBranch),
    ("git-commit-horizontal", IconName::GitCommitHorizontal),
    ("github", IconName::Github),
    ("globe", IconName::Globe),
    ("hard-drive", IconName::HardDrive),
    ("heart", IconName::Heart),
    ("heart-off", IconName::HeartOff),
    ("image", IconName::Image),
    ("inbox", IconName::Inbox),
    ("info", IconName::Info),
    ("inspector", IconName::Inspector),
    ("layers", IconName::Layers),
    ("layout-dashboard", IconName::LayoutDashboard),
    ("list-checks", IconName::ListChecks),
    ("loader", IconName::Loader),
    ("loader-circle", IconName::LoaderCircle),
    ("lock", IconName::Lock),
    ("log-in", IconName::LogIn),
    ("map", IconName::Map),
    ("maximize", IconName::Maximize),
    ("memory-stick", IconName::MemoryStick),
    ("menu", IconName::Menu),
    ("message-circle-question-mark", IconName::MessageCircleQuestionMark),
    ("message-square", IconName::MessageSquare),
    ("mic", IconName::Mic),
    ("minimize", IconName::Minimize),
    ("minus", IconName::Minus),
    ("moon", IconName::Moon),
    ("network", IconName::Network),
    ("palette", IconName::Palette),
    ("panel-bottom", IconName::PanelBottom),
    ("panel-bottom-open", IconName::PanelBottomOpen),
    ("panel-left", IconName::PanelLeft),
    ("panel-left-close", IconName::PanelLeftClose),
    ("panel-left-open", IconName::PanelLeftOpen),
    ("panel-right", IconName::PanelRight),
    ("panel-right-close", IconName::PanelRightClose),
    ("panel-right-open", IconName::PanelRightOpen),
    ("paperclip", IconName::Paperclip),
    ("pause", IconName::Pause),
    ("pencil", IconName::Pencil),
    ("play", IconName::Play),
    ("plug", IconName::Plug),
    ("plus", IconName::Plus),
    ("redo", IconName::Redo),
    ("redo-2", IconName::Redo2),
    ("refresh-cw", IconName::RefreshCw),
    ("regex", IconName::Regex),
    ("replace", IconName::Replace),
    ("replace-all", IconName::ReplaceAll),
    ("resize-corner", IconName::ResizeCorner),
    ("rotate-cw", IconName::RotateCw),
    ("rows-2", IconName::Rows2),
    ("search", IconName::Search),
    ("settings", IconName::Settings),
    ("settings-2", IconName::Settings2),
    ("shield-check", IconName::ShieldCheck),
    ("sliders-horizontal", IconName::SlidersHorizontal),
    ("sort-ascending", IconName::SortAscending),
    ("sort-descending", IconName::SortDescending),
    ("square", IconName::Square),
    ("square-terminal", IconName::SquareTerminal),
    ("star", IconName::Star),
    ("star-fill", IconName::StarFill),
    ("star-off", IconName::StarOff),
    ("sun", IconName::Sun),
    ("tally-1", IconName::Tally1),
    ("terminal", IconName::Terminal),
    ("text-wrap", IconName::TextWrap),
    ("thumbs-down", IconName::ThumbsDown),
    ("thumbs-up", IconName::ThumbsUp),
    ("trash", IconName::Trash),
    ("triangle-alert", IconName::TriangleAlert),
    ("undo", IconName::Undo),
    ("undo-2", IconName::Undo2),
    ("upload", IconName::Upload),
    ("user", IconName::User),
    ("users", IconName::Users),
    ("whole-word", IconName::WholeWord),
    ("window-close", IconName::WindowClose),
    ("window-maximize", IconName::WindowMaximize),
    ("window-minimize", IconName::WindowMinimize),
    ("window-restore", IconName::WindowRestore),
    ("workflow", IconName::Workflow),
    ("wrench", IconName::Wrench),
];

/// Every supported lucide-style icon name, for docs and validation.
#[allow(dead_code)]
pub fn icon_names() -> impl Iterator<Item = &'static str> {
    ICONS.iter().map(|(name, _)| *name)
}

/// Resolves a lucide-style icon name (e.g. `list-checks`) to a bundled [`IconName`];
/// unknown names fall back to [`IconName::Blocks`].
pub fn icon_by_name(name: Option<&str>) -> IconName {
    let Some(name) = name else { return IconName::Blocks };
    ICONS.binary_search_by_key(&name, |(key, _)| *key).map_or(IconName::Blocks, |idx| ICONS[idx].1)
}

fn tone_color(tone: Tone, t: Tokens) -> Rgba {
    match tone {
        Tone::Normal => t.text,
        Tone::Muted => t.muted,
        Tone::Accent => t.accent,
        Tone::Ok => t.ok,
        Tone::Warn => t.warn,
        Tone::Danger => t.danger,
    }
}

/// Toolbar buttons for a side-bar extension view, rendered inside `Shell::side_card`'s head bar.
pub fn head_buttons(frame: &Entity<Frame>, ext: &str, view: &str, cx: &App) -> Div {
    let host = frame.read(cx).ext_host.clone();
    let snap = host.read(cx).page(ext, view, "");
    toolbar_buttons(&host, ext, view, "", snap.page.as_deref(), snap.loading && snap.page.is_some(), cx)
}

fn toolbar_buttons(
    host: &Entity<ExtHost>,
    ext: &str,
    view: &str,
    key: &str,
    page: Option<&Page>,
    refreshing: bool,
    cx: &App,
) -> Div {
    let mut row = div().flex().flex_none().items_center().gap(px(2.));
    if refreshing {
        row = row.child(div().flex().items_center().px(px(2.)).child(Spinner::new().xsmall()));
    }
    let Some(page) = page else { return row };
    for (idx, button) in page.toolbar.iter().enumerate() {
        let btn_key = format!("toolbar:{ext}/{view}/{key}:{idx}:{}", button.invoke.command);
        let busy = host.read(cx).is_button_busy(&btn_key);
        let enabled = !button.disabled && !busy;
        let icon = icon_by_name(button.icon.as_deref());
        let id = match idx {
            0 => "ext-tb-0",
            1 => "ext-tb-1",
            2 => "ext-tb-2",
            3 => "ext-tb-3",
            4 => "ext-tb-4",
            _ => "ext-tb-5",
        };
        let host_click = host.clone();
        let ext_id = ext.to_owned();
        let invoke = button.invoke.clone();
        let mut el = head_button(id, icon, button.label.clone(), enabled, cx);
        if enabled {
            el = el.on_click(move |_, _, cx| {
                host_click.update(cx, |host, cx| {
                    host.run_button(btn_key.clone(), &ext_id, &invoke.command, invoke.args.clone(), cx);
                });
            });
        }
        row = row.child(el);
    }
    row
}

// ---- pure list flattening & collapse state ----

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CollapseState {
    pub sections: HashMap<String, bool>,
    pub rows: HashMap<String, bool>,
}

impl CollapseState {
    pub fn section_open(&mut self, section: &PageSection) -> bool {
        *self.sections.entry(section.id.clone()).or_insert(!section.collapsed)
    }

    pub fn row_open(&mut self, row: &PageRow) -> bool {
        *self.rows.entry(row.id.clone()).or_insert(!row.collapsed)
    }

    pub fn toggle_section(&mut self, id: &str) -> bool {
        let entry = self.sections.entry(id.to_owned()).or_insert(true);
        *entry = !*entry;
        *entry
    }

    pub fn toggle_row(&mut self, id: &str) -> bool {
        let entry = self.rows.entry(id.to_owned()).or_insert(true);
        *entry = !*entry;
        *entry
    }

    pub fn set_section(&mut self, id: &str, open: bool) {
        self.sections.insert(id.to_owned(), open);
    }

    pub fn set_row(&mut self, id: &str, open: bool) {
        self.rows.insert(id.to_owned(), open);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum FlatItem {
    Section {
        id: String,
        title: String,
        count: usize,
        open: bool,
    },
    Row {
        id: String,
        depth: usize,
        parent: Option<SelectedId>,
        has_children: bool,
        open: bool,
        row: Box<PageRow>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SelectedId {
    Section(String),
    Row(String),
}

impl FlatItem {
    pub fn selected_id(&self) -> SelectedId {
        match self {
            Self::Section { id, .. } => SelectedId::Section(id.clone()),
            Self::Row { id, .. } => SelectedId::Row(id.clone()),
        }
    }
}

/// Flattens top-level rows, sections, and nested children into virtual-list rows while preserving
/// open/closed state by `id` across page refreshes.
pub fn flatten_list(rows: &[PageRow], sections: &[PageSection], state: &mut CollapseState) -> Vec<FlatItem> {
    let mut out = Vec::new();
    flatten_rows(rows, 0, None, state, &mut out);
    for section in sections {
        let open = state.section_open(section);
        out.push(FlatItem::Section {
            id: section.id.clone(),
            title: section.title.clone(),
            count: section.rows.len(),
            open,
        });
        if open {
            let parent = Some(SelectedId::Section(section.id.clone()));
            flatten_rows(&section.rows, 0, parent, state, &mut out);
        }
    }
    out
}

fn flatten_rows(
    rows: &[PageRow],
    depth: usize,
    parent: Option<SelectedId>,
    state: &mut CollapseState,
    out: &mut Vec<FlatItem>,
) {
    for row in rows {
        let has_children = !row.children.is_empty();
        let open = if has_children { state.row_open(row) } else { false };
        let id = row.id.clone();
        out.push(FlatItem::Row {
            id: id.clone(),
            depth,
            parent: parent.clone(),
            has_children,
            open,
            row: Box::new(row.clone()),
        });
        if has_children && open {
            flatten_rows(&row.children, depth + 1, Some(SelectedId::Row(id)), state, out);
        }
    }
}

// ---- ExtView GPUI entity ----

pub struct ExtView {
    host: Entity<ExtHost>,
    ext: String,
    view: String,
    key: String,
    is_tab: bool,
    collapse: CollapseState,
    selected: Option<SelectedId>,
    /// Last flattened items (for keyboard nav & rendering).
    items: Vec<FlatItem>,
    /// Pointer to the `Page` that `items` was built from, to avoid unnecessary rebuilds.
    items_page: Option<Rc<Page>>,
    /// Whether any row in the current page has children (controls chevron slot reservation).
    has_tree: bool,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _subscriptions: [Subscription; 2],
}

impl ExtView {
    pub fn new(
        frame: Entity<Frame>,
        ext: String,
        view: String,
        key: String,
        is_tab: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let host = frame.read(cx).ext_host.clone();
        let subscriptions = [
            cx.observe(&host, |this, _, cx| {
                this.sync_items(cx);
                cx.notify();
            }),
            cx.observe_global::<FileIcons>(|_, cx| cx.notify()),
        ];
        let mut this = Self {
            host,
            ext,
            view,
            key,
            is_tab,
            collapse: CollapseState::default(),
            selected: None,
            items: Vec::new(),
            items_page: None,
            has_tree: false,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.sync_items(cx);
        this
    }

    pub fn set_target(&mut self, ext: String, view: String, key: String, cx: &mut Context<Self>) {
        if self.ext == ext && self.view == view && self.key == key {
            return;
        }
        self.ext = ext;
        self.view = view;
        self.key = key;
        self.collapse = CollapseState::default();
        self.selected = None;
        self.items.clear();
        self.items_page = None;
        self.has_tree = false;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.sync_items(cx);
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn sync_items(&mut self, cx: &App) {
        let snap = self.host.read(cx).page(&self.ext, &self.view, &self.key);
        let same = match (&self.items_page, &snap.page) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.items_page = snap.page.clone();
        self.rebuild_items();
    }

    fn rebuild_items(&mut self) {
        self.items.clear();
        self.has_tree = false;
        let Some(page) = &self.items_page else { return };
        if let Body::List { rows, sections } = &page.body {
            self.items = flatten_list(rows, sections, &mut self.collapse);
            self.has_tree = rows.iter().any(|r| !r.children.is_empty())
                || sections.iter().any(|s| s.rows.iter().any(|r| !r.children.is_empty()));
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let sel = self.selected.as_ref()?;
        self.items.iter().position(|item| item.selected_id() == *sel)
    }

    fn select_at(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.items.get(idx) {
            self.selected = Some(item.selected_id());
            self.scroll.scroll_to_item(idx, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn move_vertical(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        let next = match self.selected_index() {
            Some(cur) => (cur as isize + delta).clamp(0, (self.items.len() - 1) as isize) as usize,
            None if delta >= 0 => 0,
            None => self.items.len() - 1,
        };
        self.select_at(next, cx);
    }

    fn expand_or_child(&mut self, cx: &mut Context<Self>) {
        let Some(idx) = self.selected_index() else {
            if !self.items.is_empty() {
                self.select_at(0, cx);
            }
            return;
        };
        match &self.items[idx] {
            FlatItem::Section { id, open: false, .. } => {
                let id = id.clone();
                self.collapse.set_section(&id, true);
                self.rebuild_items();
                cx.notify();
            }
            FlatItem::Section { open: true, count, .. } if *count > 0 => {
                if idx + 1 < self.items.len() {
                    self.select_at(idx + 1, cx);
                }
            }
            FlatItem::Row { id, has_children: true, open: false, .. } => {
                let id = id.clone();
                self.collapse.set_row(&id, true);
                self.rebuild_items();
                cx.notify();
            }
            FlatItem::Row { has_children: true, open: true, .. } if idx + 1 < self.items.len() => {
                self.select_at(idx + 1, cx);
            }
            _ => {}
        }
    }

    fn collapse_or_parent(&mut self, cx: &mut Context<Self>) {
        let Some(idx) = self.selected_index() else { return };
        match &self.items[idx] {
            FlatItem::Section { id, open: true, .. } => {
                let id = id.clone();
                self.collapse.set_section(&id, false);
                self.rebuild_items();
                cx.notify();
            }
            FlatItem::Row { id, has_children: true, open: true, .. } => {
                let id = id.clone();
                self.collapse.set_row(&id, false);
                self.rebuild_items();
                cx.notify();
            }
            FlatItem::Row { parent: Some(parent), .. } => {
                let parent = parent.clone();
                if let Some(parent_idx) = self.items.iter().position(|it| it.selected_id() == parent) {
                    self.select_at(parent_idx, cx);
                }
            }
            _ => {}
        }
    }

    fn activate_selected(&mut self, cx: &mut Context<Self>) {
        let Some(idx) = self.selected_index() else { return };
        let item = self.items[idx].clone();
        self.activate_item(&item, cx);
    }

    fn activate_item(&mut self, item: &FlatItem, cx: &mut Context<Self>) {
        match item {
            FlatItem::Section { id, .. } => {
                self.collapse.toggle_section(id);
                self.rebuild_items();
                cx.notify();
            }
            FlatItem::Row { id, has_children, row, .. } => {
                if let Some(target) = &row.open {
                    self.open_target(target.clone(), cx);
                } else if let Some(invoke) = &row.command {
                    let btn_key = format!("row:{}/{}/{}:{id}:{}", self.ext, self.view, self.key, invoke.command);
                    self.host.update(cx, |host, cx| {
                        host.run_button(btn_key, &self.ext, &invoke.command, invoke.args.clone(), cx);
                    });
                } else if *has_children {
                    self.collapse.toggle_row(id);
                    self.rebuild_items();
                    cx.notify();
                }
            }
        }
    }

    fn open_target(&mut self, target: Target, cx: &mut Context<Self>) {
        let ext = self.ext.clone();
        match target {
            Target::File { path, line } => {
                self.host.update(cx, |host, cx| host.open_workspace_file(&ext, path, line, cx));
            }
            Target::View(open) => {
                let res = self.host.update(cx, |host, cx| host.open_own_view(&ext, open, cx));
                if let Err(err) = res {
                    let ext_name = self.host.read(cx).ext_name(&ext).unwrap_or(&ext).to_owned();
                    self.host.update(cx, |_, cx| {
                        cx.emit(crate::ext_host::ExtHostEvent::Toast {
                            text: format!("{ext_name}: {err}"),
                            tone: Tone::Danger,
                        });
                    });
                }
            }
        }
    }

    fn render_item(&self, idx: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.items.get(idx)?;
        let t = tokens(cx);
        let selected = self.selected.as_ref() == Some(&item.selected_id());
        match item {
            FlatItem::Section { id, title, count, open } => {
                let id_click = id.clone();
                let open = *open;
                let selector = format!("ext-section-{id}");
                let el = div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .role(Role::Button)
                    .aria_expanded(open)
                    .aria_selected(selected)
                    .aria_label(format!("{title} {count}개"))
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .w_full()
                    .h(ROW_HEIGHT)
                    .pr(px(8.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(transparent_black())
                    .focus_visible(|s| s.border_color(t.accent))
                    .when(selected, |s| s.bg(t.accent_soft))
                    .when(!selected, |s| s.hover(|h| h.bg(t.hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.selected = Some(SelectedId::Section(id_click.clone()));
                        this.collapse.toggle_section(&id_click);
                        this.rebuild_items();
                        cx.notify();
                    }))
                    .child(section_title(title.clone(), open, t))
                    .child(count_pill(count.to_string(), t));
                Some(el.into_any_element())
            }
            FlatItem::Row { id, depth, has_children, open, row, .. } => {
                let row_id = id.clone();
                let group_name: SharedString = format!("ext-row-{}", id).into();
                let selector = format!("ext-row-{id}");
                let has_children = *has_children;
                let open = *open;
                let indent = px(8. + *depth as f32 * 14.);

                let chevron = (self.has_tree || has_children).then(|| {
                    let toggle_id = row_id.clone();
                    let slot = chevron_slot(has_children.then_some(open), t);
                    if has_children {
                        div()
                            .id(SharedString::from(format!("ext-chevron-{id}")))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.collapse.toggle_row(&toggle_id);
                                this.rebuild_items();
                                cx.notify();
                            }))
                            .child(slot)
                            .into_any_element()
                    } else {
                        slot.into_any_element()
                    }
                });

                let icon_el: Option<AnyElement> = if let Some(path) = &row.file {
                    Some(side_ui::file_icon(path, t, cx))
                } else {
                    row.icon.as_deref().map(|name| {
                        let color = if row.tone == Tone::Normal { t.muted } else { tone_color(row.tone, t) };
                        Icon::new(icon_by_name(Some(name))).flex_none().size(px(14.)).text_color(color).into_any_element()
                    })
                };

                let title_color = tone_color(row.tone, t);
                let title_el = div()
                    .flex_none()
                    .max_w(relative(0.85))
                    .truncate()
                    .text_size(text(12.5))
                    .text_color(title_color)
                    .child(row.title.clone());

                let subtitle_el = row.subtitle.as_ref().map(|sub| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(text(11.5))
                        .text_color(t.muted)
                        .child(sub.clone())
                });

                let spacer = subtitle_el.is_none().then(|| div().flex_1().min_w_0());

                let detail_el = row.detail.as_ref().map(|det| {
                    div()
                        .flex_none()
                        .text_size(text(11.))
                        .text_color(t.muted)
                        .child(det.clone())
                });

                let action_buttons: Vec<AnyElement> = row
                    .actions
                    .iter()
                    .enumerate()
                    .map(|(act_idx, btn)| {
                        let btn_key = format!("act:{}/{}/{}:{id}:{act_idx}:{}", self.ext, self.view, self.key, btn.invoke.command);
                        let busy = self.host.read(cx).is_button_busy(&btn_key);
                        let enabled = !btn.disabled && !busy;
                        let icon = icon_by_name(btn.icon.as_deref());
                        let host = self.host.clone();
                        let ext = self.ext.clone();
                        let invoke = btn.invoke.clone();
                        let mut el = row_button(
                            SharedString::from(format!("ext-act-{id}-{act_idx}")),
                            icon,
                            btn.label.clone(),
                            enabled,
                            t,
                        );
                        if enabled {
                            el = el.on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                host.update(cx, |host, cx| {
                                    host.run_button(btn_key.clone(), &ext, &invoke.command, invoke.args.clone(), cx);
                                });
                            });
                        }
                        el.into_any_element()
                    })
                    .collect();

                let actions_el = (!action_buttons.is_empty()).then(|| {
                    row_actions(format!("ext-acts-{id}"), group_name.clone(), 5., action_buttons)
                });

                let item_for_click = item.clone();
                let id_for_select = row_id.clone();
                let el = div()
                    .id(group_name.clone())
                    .group(group_name)
                    .debug_selector(move || selector.clone())
                    .role(if self.has_tree { Role::TreeItem } else { Role::ListItem })
                    .aria_selected(selected)
                    .aria_label(row.title.clone())
                    .when(has_children, |d| d.aria_expanded(open))
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .w_full()
                    .h(ROW_HEIGHT)
                    .pl(indent)
                    .pr(px(8.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(transparent_black())
                    .focus_visible(|s| s.border_color(t.accent))
                    .when(selected, |s| s.bg(t.accent_soft))
                    .when(!selected, |s| s.hover(|h| h.bg(t.hover)))
                    .when_some(row.tooltip.clone(), |d, text| d.tooltip(tip(text)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.selected = Some(SelectedId::Row(id_for_select.clone()));
                        this.activate_item(&item_for_click, cx);
                        cx.notify();
                    }))
                    .children(chevron)
                    .children(icon_el)
                    .child(title_el)
                    .children(subtitle_el)
                    .children(spacer)
                    .children(detail_el)
                    .children(actions_el);

                if !row.menu.is_empty() {
                    let menu_items = row.menu.clone();
                    let host = self.host.clone();
                    let ext = self.ext.clone();
                    let prefix = format!("menu:{}/{}/{}:{row_id}", self.ext, self.view, self.key);
                    return Some(
                        el.context_menu(move |menu, _, cx| {
                            build_row_menu(menu, &menu_items, &host, &ext, &prefix, cx)
                        })
                        .occlude(true)
                        .into_any_element(),
                    );
                }

                Some(el.into_any_element())
            }
        }
    }

    fn render_failed(&self, error: &str, blocked: bool, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let host = self.host.clone();
        let ext = self.ext.clone();
        let restart = Button::new("ext-view-restart")
            .debug_selector(|| "ext-view-restart".into())
            .xsmall()
            .label("다시 시작")
            .on_click(move |_, _, cx| host.update(cx, |host, cx| host.restart(&ext, cx)));
        let blocked_note = blocked.then(|| {
            div()
                .text_size(text(11.5))
                .text_color(t.muted)
                .child("반복해서 중지되어 자동 시작을 멈췄어요.")
        });
        div()
            .debug_selector(|| "ext-view-failed".into())
            .flex()
            .flex_col()
            .items_start()
            .gap(px(8.))
            .p(px(12.))
            .child(div().text_size(text(12.)).text_color(t.danger).child(error.to_owned()))
            .children(blocked_note)
            .child(restart)
    }

    fn render_message(&self, msg_text: &str, tone: Tone, button: Option<&ExtButton>, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let color = if tone == Tone::Normal { t.muted } else { tone_color(tone, t) };
        let btn = button.map(|btn| {
            let btn_key = format!("msg:{}/{}/{}:{}", self.ext, self.view, self.key, btn.invoke.command);
            let busy = self.host.read(cx).is_button_busy(&btn_key);
            let host = self.host.clone();
            let ext = self.ext.clone();
            let invoke = btn.invoke.clone();
            let mut el = Button::new("ext-msg-btn")
                .debug_selector(|| "ext-msg-btn".into())
                .xsmall()
                .label(btn.label.clone())
                .disabled(btn.disabled || busy)
                .on_click(move |_, _, cx| {
                    host.update(cx, |host, cx| {
                        host.run_button(btn_key.clone(), &ext, &invoke.command, invoke.args.clone(), cx);
                    });
                });
            if btn.danger {
                el = el.danger();
            } else {
                el = el.primary();
            }
            el
        });
        div()
            .debug_selector(|| "ext-view-message".into())
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .p(px(16.))
            .text_center()
            .child(empty_page(msg_text.to_owned(), t).text_color(color))
            .children(btn)
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let (state, blocked, snap) = {
            let host = self.host.read(cx);
            (
                host.state(&self.ext),
                host.auto_start_blocked(&self.ext),
                host.page(&self.ext, &self.view, &self.key),
            )
        };

        if let ExtState::Failed(error) = state {
            return self.render_failed(&error, blocked, cx).into_any_element();
        }

        let Some(page) = snap.page else {
            if let Some(err) = snap.error {
                let host = self.host.clone();
                let (ext, view, key) = (self.ext.clone(), self.view.clone(), self.key.clone());
                let retry = Button::new("ext-page-retry")
                    .debug_selector(|| "ext-page-retry".into())
                    .xsmall()
                    .label("다시 시도")
                    .on_click(move |_, _, cx| host.update(cx, |host, cx| host.retry_page(&ext, &view, &key, cx)));
                return div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(8.))
                    .p(px(12.))
                    .child(div().text_size(text(12.)).text_color(t.danger).child(err))
                    .child(retry)
                    .into_any_element();
            }
            if snap.loading || matches!(state, ExtState::Starting) {
                return note("불러오는 중...", t.muted).into_any_element();
            }
            return empty_page("표시할 내용이 없어요.", t).flex_1().size_full().p(px(16.)).into_any_element();
        };

        let inline_err = snap.error.map(|err| note(err, t.danger));

        let content: AnyElement = match &page.body {
            Body::List { .. } => {
                if self.items.is_empty() {
                    empty_page("표시할 항목이 없어요.", t)
                        .flex_1()
                        .size_full()
                        .p(px(16.))
                        .into_any_element()
                } else {
                    let list = uniform_list(
                        "ext-view-list",
                        self.items.len(),
                        cx.processor(|this, range: Range<usize>, _, cx| {
                            range.filter_map(|at| this.render_item(at, cx)).collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .size_full();
                    div()
                        .id("ext-view-list-wrap")
                        .role(if self.has_tree { Role::Tree } else { Role::List })
                        .flex_1()
                        .min_h_0()
                        .py(px(4.))
                        .child(list)
                        .into_any_element()
                }
            }
            Body::Message { text: msg, tone, button } => {
                self.render_message(msg, *tone, button.as_ref(), cx).into_any_element()
            }
            Body::Unknown => empty_page(UNKNOWN_BODY_TEXT, t)
                .debug_selector(|| "ext-view-unknown".into())
                .flex_1()
                .size_full()
                .p(px(16.))
                .text_center()
                .into_any_element(),
        };

        if let Some(err) = inline_err {
            div().flex().flex_col().flex_1().min_h_0().child(err).child(content).into_any_element()
        } else {
            content
        }
    }
}

fn build_row_menu(
    menu: PopupMenu,
    items: &[ExtButton],
    host: &Entity<ExtHost>,
    ext: &str,
    prefix: &str,
    cx: &App,
) -> PopupMenu {
    items.iter().enumerate().fold(menu.min_w(px(170.)), |menu, (idx, btn)| {
        let btn_key = format!("{prefix}:{idx}:{}", btn.invoke.command);
        let busy = host.read(cx).is_button_busy(&btn_key);
        let disabled = btn.disabled || busy;
        let host = host.clone();
        let ext = ext.to_owned();
        let invoke = btn.invoke.clone();
        menu.item(menu_item(btn.label.clone(), "", btn.danger, disabled).on_click(move |_, _, cx| {
            if !disabled {
                host.update(cx, |host, cx| {
                    host.run_button(btn_key.clone(), &ext, &invoke.command, invoke.args.clone(), cx);
                });
            }
        }))
    })
}

impl Focusable for ExtView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ExtView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_items(cx);
        let t = tokens(cx);
        let bg = if self.is_tab { t.bg } else { t.sidebar };

        let tab_head = self.is_tab.then(|| {
            let (title, snap) = {
                let host = self.host.read(cx);
                (host.tab_title(&self.ext, &self.view, &self.key), host.page(&self.ext, &self.view, &self.key))
            };
            let buttons = toolbar_buttons(
                &self.host,
                &self.ext,
                &self.view,
                &self.key,
                snap.page.as_deref(),
                snap.loading && snap.page.is_some(),
                cx,
            );
            head_row(t)
                .px(px(12.))
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(text(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text_2)
                        .child(title),
                )
                .child(buttons)
        });

        div()
            .id(SharedString::from(format!("ext-view-{}-{}-{}", self.ext, self.view, self.key)))
            .track_focus(&self.focus)
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_vertical(-1, cx)))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_vertical(1, cx)))
            .on_action(cx.listener(|this, _: &CollapseOrParent, _, cx| this.collapse_or_parent(cx)))
            .on_action(cx.listener(|this, _: &ExpandOrChild, _, cx| this.expand_or_child(cx)))
            .on_action(cx.listener(|this, _: &ActivateSelected, _, cx| this.activate_selected(cx)))
            .flex()
            .flex_col()
            .size_full()
            .bg(bg)
            .text_color(t.text)
            .when(!self.is_tab, |d| d.rounded_b(px(9.)))
            .children(tab_head)
            .child(self.render_body(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell_menu::ShellAssets;
    use baton_ext::page::Page;
    use serde_json::json;
    use std::prelude::v1::test;

    #[test]
    fn icon_table_is_sorted_unique_and_every_name_resolves_to_a_shipped_svg() {
        let mut prev: Option<&str> = None;
        for &(name, expected) in ICONS {
            if let Some(p) = prev {
                assert!(p < name, "ICONS must be strictly sorted: {p} >= {name}");
            }
            prev = Some(name);
            let resolved = icon_by_name(Some(name));
            assert_eq!(resolved, expected, "lookup failed for {name}");
            let asset = ShellAssets.load(&resolved.path()).expect("load should not error");
            assert!(asset.is_some(), "ShellAssets missing SVG for {name} ({})", resolved.path());
        }
        let typed = baton_ext::template::TYPES.lines().filter_map(|line| line.strip_prefix("  | \"")?.strip_suffix('"'));
        assert!(typed.eq(icon_names()), "the icon names in baton.d.ts must be those of ICONS, in the same order");
        assert_eq!(icon_by_name(Some("list-checks")), IconName::ListChecks);
        assert_eq!(icon_by_name(Some("no-such-icon")), IconName::Blocks);
        assert_eq!(icon_by_name(None), IconName::Blocks);
    }

    #[test]
    fn flatten_list_preserves_collapse_state_by_id_across_refreshes() {
        let make_page = || {
            Page::read(json!({
                "body": {
                    "type": "list",
                    "rows": [
                        {
                            "id": "r1",
                            "title": "Top",
                            "collapsed": false,
                            "children": [
                                { "id": "r1a", "title": "Child A" },
                                { "id": "r1b", "title": "Child B" }
                            ]
                        }
                    ],
                    "sections": [
                        {
                            "id": "s1",
                            "title": "Open Section",
                            "collapsed": false,
                            "rows": [{ "id": "sr1", "title": "In S1" }]
                        },
                        {
                            "id": "s2",
                            "title": "Closed Section",
                            "collapsed": true,
                            "rows": [{ "id": "sr2", "title": "In S2" }]
                        }
                    ]
                }
            }))
            .unwrap()
        };

        let page1 = make_page();
        let Body::List { rows, sections } = &page1.body else { panic!() };
        let mut state = CollapseState::default();
        let flat = flatten_list(rows, sections, &mut state);
        let ids: Vec<SelectedId> = flat.iter().map(FlatItem::selected_id).collect();
        assert_eq!(
            ids,
            [
                SelectedId::Row("r1".into()),
                SelectedId::Row("r1a".into()),
                SelectedId::Row("r1b".into()),
                SelectedId::Section("s1".into()),
                SelectedId::Row("sr1".into()),
                SelectedId::Section("s2".into()),
            ]
        );

        // User collapses r1 and opens s2.
        state.toggle_row("r1");
        state.toggle_section("s2");

        // On refresh with a freshly parsed page (where r1.collapsed=false, s2.collapsed=true),
        // the user's open/closed choices stay preserved by id.
        let page2 = make_page();
        let Body::List { rows, sections } = &page2.body else { panic!() };
        let flat2 = flatten_list(rows, sections, &mut state);
        let ids2: Vec<SelectedId> = flat2.iter().map(FlatItem::selected_id).collect();
        assert_eq!(
            ids2,
            [
                SelectedId::Row("r1".into()),
                SelectedId::Section("s1".into()),
                SelectedId::Row("sr1".into()),
                SelectedId::Section("s2".into()),
                SelectedId::Row("sr2".into()),
            ]
        );
    }
}
