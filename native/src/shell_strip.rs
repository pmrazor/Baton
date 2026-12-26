//! A strip of tabs on top of a pane card: conversations and/or documents in one group (or all
//! open tabs together when a split layout is collapsed into a single card).

use gpui::{prelude::*, *};
use gpui_component::{
    Icon,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Doc, DocKind, OpenDoc},
    ext_view::icon_by_name,
    file_icons::{self, FileIcons},
    file_tree_rows::{FileIconKind, file_icon_kind},
    panes::{GroupId, Item, Kind, Zone},
    shell_frame::Frame,
    shell_menu::{close_docs_in, icon_button, tip},
    shell_tabs::{FINISHED_TASKS, base_name, waiting_keys},
    terminal_panel::{Close, closing},
    theme::{text, tokens},
};

pub const HEIGHT: Pixels = px(30.);
/// The card's inner radius, so the first tab follows the card's corner.
pub const RADIUS: Pixels = px(9.);

#[derive(Clone)]
pub(crate) struct DragTab {
    pub(crate) item: Item,
    pub(crate) source: Option<GroupId>,
    pub(crate) folder: String,
    pub(crate) title: SharedString,
    /// Position of the dragged tab in its strip, to pick left vs right drop line.
    pub(crate) index: usize,
}

struct DragTabGhost {
    title: SharedString,
}

impl Render for DragTabGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div()
            .flex()
            .items_center()
            .max_w(px(190.))
            .h(px(26.))
            .px(px(10.))
            .rounded_full()
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .shadow_md()
            .text_size(text(12.))
            .text_color(t.text)
            .child(div().min_w_0().truncate().child(self.title.clone()))
    }
}

fn can_drop_on_tab(drag: &DragTab, folder: Option<&str>, target: &Item) -> bool {
    folder.is_some_and(|f| f == drag.folder) && drag.item.kind() == target.kind() && drag.item != *target
}

fn can_drop_on_tail(drag: &DragTab, folder: Option<&str>, strip_group: Option<GroupId>, last: Option<&Item>) -> bool {
    if !folder.is_some_and(|f| f == drag.folder) {
        return false;
    }
    if let Some(gid) = strip_group
        && drag.source != Some(gid)
    {
        return true;
    }
    last.is_some_and(|last| drag.item.kind() == last.kind() && drag.item != *last)
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    None,
    Waiting,
    Busy,
    /// Unsaved changes; drawn in place of the ×.
    Dirty,
}

#[derive(Clone, PartialEq)]
struct Tab {
    item: Item,
    id: SharedString,
    title: SharedString,
    /// The parent folder, when another open file has the same name.
    note: Option<SharedString>,
    tip: SharedString,
    /// Explicit icon override (used by extension view tabs).
    icon: Option<IconName>,
    lead: bool,
    mark: Mark,
    active: bool,
}

/// `name`: what an extension's page or view tab is called.
fn doc_tab(
    doc: &Doc,
    name: Option<String>,
    icon: Option<IconName>,
    dirty: bool,
    all_open: &[OpenDoc],
    active: bool,
) -> Tab {
    let parent = |path: &str| path.rsplit_once('/').map(|(parent, _)| base_name(parent).to_owned());
    let virtual_tab = doc.is_virtual();
    let (path, name) = (&doc.path, name.unwrap_or_else(|| base_name(&doc.path).to_owned()));
    let twin = !virtual_tab
        && all_open.iter().any(|other| {
            !other.doc.is_virtual() && other.doc.path != *path && base_name(&other.doc.path) == name
        });
    let (id, tip) = match &doc.kind {
        DocKind::File => (format!("doc-{path}"), path.clone()),
        DocKind::Diff { staged: false } => (format!("diff-{path}"), path.clone()),
        DocKind::Diff { staged: true } => (format!("staged-{path}"), format!("{path} · 스테이지됨")),
        DocKind::Commit { hash, .. } => {
            (format!("commit-{hash}-{path}"), format!("{path} · {}", hash.chars().take(7).collect::<String>()))
        }
        DocKind::Extension => (format!("extension-{path}"), format!("확장: {name}")),
        DocKind::ExtView { ext, view, key } => {
            let id = if key.is_empty() {
                format!("ext-view-{ext}-{view}")
            } else {
                format!("ext-view-{ext}-{view}-{key}")
            };
            (id, name.clone())
        }
    };
    Tab {
        item: Item::Doc(doc.clone()),
        id: id.into(),
        title: name.into(),
        note: parent(path).filter(|_| twin).map(Into::into),
        tip: tip.into(),
        icon,
        lead: false,
        mark: if dirty { Mark::Dirty } else { Mark::None },
        active,
    }
}

fn doc_icon(doc: &Doc) -> IconName {
    match doc.kind {
        DocKind::Diff { .. } => IconName::FileDiff,
        DocKind::Commit { .. } => IconName::GitCommitHorizontal,
        DocKind::Extension | DocKind::ExtView { .. } => IconName::Blocks,
        DocKind::File => match file_icon_kind(&doc.path) {
            FileIconKind::Json => IconName::FileBraces,
            FileIconKind::Text => IconName::FileText,
            FileIconKind::Code => IconName::FileCodeCorner,
            FileIconKind::File => IconName::File,
        },
    }
}

pub struct TabStrip {
    frame: Entity<Frame>,
    /// `Some(id)` for a leaf group in the layout, `None` for the collapsed single-card strip.
    group: Option<GroupId>,
    folder: Option<String>,
    tabs: Vec<Tab>,
    /// Index of the first document tab when both kinds share this strip.
    divider_at: Option<usize>,
    /// Whether this strip's group is the active group (always true for a single strip).
    group_active: bool,
    /// Whether this strip shows the `close-chat-beside` button (chat home in beside mode).
    show_close_beside: bool,
    /// True when only one strip is shown (single group or collapsed).
    single_strip: bool,
    scroll: ScrollHandle,
    #[cfg(test)]
    pub renders: usize,
    _subscriptions: [Subscription; 3],
}

impl TabStrip {
    pub fn new(frame: Entity<Frame>, group: Option<GroupId>, cx: &mut Context<Self>) -> Self {
        let ext_host = frame.read(cx).ext_host.clone();
        let subscriptions = [
            cx.observe(&frame, |this, _, cx| this.refresh(cx)),
            cx.observe(&ext_host, |this, _, cx| this.refresh(cx)),
            cx.observe_global::<FileIcons>(|_, cx| cx.notify()),
        ];
        let mut this = Self {
            frame,
            group,
            folder: None,
            tabs: Vec::new(),
            divider_at: None,
            group_active: true,
            show_close_beside: false,
            single_strip: true,
            scroll: ScrollHandle::new(),
            #[cfg(test)]
            renders: 0,
            _subscriptions: subscriptions,
        };
        this.refresh(cx);
        this
    }

    #[cfg(test)]
    pub fn active(&self) -> Vec<String> {
        self.tabs.iter().filter(|tab| tab.active).map(|tab| tab.id.to_string()).collect()
    }

    #[cfg(test)]
    pub fn ids(&self) -> Vec<String> {
        self.tabs.iter().map(|tab| tab.id.to_string()).collect()
    }

    #[cfg(test)]
    pub fn is_group_active(&self) -> bool {
        self.group_active
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame.read(cx);
        let state = &frame.store.read(cx).state;
        let code = frame.code.read(cx);
        let folder = state.workspace.clone();
        let collapsed = frame.collapsed();

        let (items, front, group_active, show_close_beside, single_strip) = match (frame.layout(), self.group) {
            (Some(layout), None) => (
                layout.all_items().into_iter().cloned().collect::<Vec<_>>(),
                layout.active_item().cloned(),
                true,
                false,
                true,
            ),
            (Some(layout), Some(gid)) => match layout.group(gid) {
                Some(group) => {
                    let single = layout.is_single();
                    (
                        group.items.clone(),
                        group.front.clone(),
                        single || layout.active() == gid,
                        !collapsed && layout.is_beside() && layout.home(Kind::Chat) == Some(gid),
                        single,
                    )
                }
                None => (Vec::new(), None, false, false, false),
            },
            (None, _) => (Vec::new(), None, true, false, true),
        };

        let waiting = waiting_keys(state);
        let open_docs = code.docs();
        let mut tabs = Vec::with_capacity(items.len());
        let mut chat_count = 0;
        let mut doc_count = 0;
        for item in items {
            let active = front.as_ref() == Some(&item);
            match &item {
                Item::Chat(key) => {
                    let Some(session) = state.session(key) else { continue };
                    let lead = session.lead.is_some();
                    chat_count += 1;
                    tabs.push(Tab {
                        item: item.clone(),
                        id: format!("tab-{}", session.key).into(),
                        title: session.title.clone().into(),
                        note: None,
                        tip: if lead { format!("{} · 총괄", session.title).into() } else { session.title.clone().into() },
                        icon: None,
                        lead,
                        mark: match (waiting.contains(&session.key), session.busy) {
                            (true, _) => Mark::Waiting,
                            (_, true) => Mark::Busy,
                            _ => Mark::None,
                        },
                        active,
                    });
                }
                Item::Doc(doc) => {
                    let dirty = open_docs.iter().find(|open| open.doc == *doc).is_some_and(|open| open.dirty);
                    doc_count += 1;
                    let (name, icon) = match &doc.kind {
                        DocKind::Extension => (
                            frame.extensions.read(cx).extension(&doc.path, cx).map(|one| one.name),
                            None,
                        ),
                        DocKind::ExtView { ext, view, key } => {
                            let host = frame.ext_host.read(cx);
                            let title = host.tab_title(ext, view, key);
                            let icon = icon_by_name(host.view_spec(ext, view).and_then(|spec| spec.icon.as_deref()));
                            (Some(title), Some(icon))
                        }
                        _ => (None, None),
                    };
                    tabs.push(doc_tab(doc, name, icon, dirty, open_docs, active));
                }
            }
        }
        let divider_at = (chat_count > 0 && doc_count > 0).then_some(chat_count);

        if tabs == self.tabs
            && divider_at == self.divider_at
            && folder == self.folder
            && group_active == self.group_active
            && show_close_beside == self.show_close_beside
            && single_strip == self.single_strip
        {
            return;
        }
        let place = |tabs: &[Tab]| tabs.iter().position(|tab| tab.active).map(|at| (at, tabs.len()));
        if let Some((at, _)) = place(&tabs).filter(|place_now| Some(*place_now) != place(&self.tabs)) {
            let item = at + usize::from(divider_at.is_some_and(|div| at >= div));
            self.scroll.scroll_to_item(item);
        }
        self.folder = folder;
        self.tabs = tabs;
        self.divider_at = divider_at;
        self.group_active = group_active;
        self.show_close_beside = show_close_beside;
        self.single_strip = single_strip;
        cx.notify();
    }

    fn tab(&self, index: usize, tab: &Tab, cx: &App) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let group_name = tab.id.clone();
        let (frame, item) = (self.frame.clone(), tab.item.clone());
        let open = move |cx: &mut App| {
            frame.update(cx, |frame, cx| frame.open_item(&item, cx));
        };
        let (frame, item) = (self.frame.clone(), tab.item.clone());
        let close = move |cx: &mut App| {
            frame.update(cx, |frame, cx| match &item {
                Item::Chat(key) => frame.close(key, cx),
                Item::Doc(doc) => frame.code.update(cx, |code, cx| code.close(doc, cx)),
            });
        };
        let middle = close.clone();
        let (menu_frame, menu_group, menu_item) = (self.frame.clone(), self.group, tab.item.clone());
        let drag = self.folder.clone().map(|folder| DragTab {
            item: tab.item.clone(),
            source: self.group,
            folder,
            title: tab.title.clone(),
            index,
        });
        let (check_folder, check_item) = (self.folder.clone(), tab.item.clone());
        let (style_folder, style_item, style_group) = (self.folder.clone(), tab.item.clone(), self.group);
        let (drop_frame, drop_item) = (self.frame.clone(), tab.item.clone());
        let icon_color = match (tab.lead, tab.active, self.group_active) {
            (true, _, _) => t.brand,
            (_, true, true) => t.text_2,
            _ => t.muted,
        };
        let icon_opacity = if tab.active && self.group_active { 1.0 } else { 0.7 };
        let (icon_el, diff_badge) = match &tab.item {
            Item::Doc(doc) => match doc.kind {
                DocKind::File => {
                    let fallback = doc_icon(doc);
                    let el = file_icons::element(
                        &doc.path,
                        false,
                        false,
                        px(13.),
                        icon_opacity,
                        move || Icon::new(fallback).size(px(13.)).flex_none().text_color(icon_color).into_any_element(),
                        cx,
                    );
                    (el, false)
                }
                DocKind::Diff { .. } => {
                    let has_themed = file_icons::lookup_image(&doc.path, false, false, cx).is_some();
                    if has_themed {
                        let el = file_icons::element(
                            &doc.path,
                            false,
                            false,
                            px(13.),
                            icon_opacity,
                            move || {
                                Icon::new(IconName::FileDiff)
                                    .size(px(13.))
                                    .flex_none()
                                    .text_color(icon_color)
                                    .into_any_element()
                            },
                            cx,
                        );
                        (el, true)
                    } else {
                        (Icon::new(IconName::FileDiff).size(px(13.)).flex_none().text_color(icon_color).into_any_element(), false)
                    }
                }
                DocKind::Commit { .. } | DocKind::Extension | DocKind::ExtView { .. } => {
                    let icon = tab.icon.unwrap_or_else(|| doc_icon(doc));
                    (Icon::new(icon).size(px(13.)).flex_none().text_color(icon_color).into_any_element(), false)
                }
            },
            Item::Chat(_) => {
                let icon = if tab.lead { IconName::Workflow } else { IconName::MessageSquare };
                (Icon::new(icon).size(px(13.)).flex_none().text_color(icon_color).into_any_element(), false)
            }
        };
        let front_text_color = if self.group_active { t.text } else { t.text_2 };
        let dirty = tab.mark == Mark::Dirty;
        let dot = |color: Rgba| div().flex_none().size(px(6.)).rounded_full().bg(color);
        div()
            .id(group_name.clone())
            .group(group_name.clone())
            .relative()
            .debug_selector(|| group_name.to_string())
            .role(accesskit::Role::Tab)
            .aria_selected(tab.active)
            .aria_label(tab.title.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .h_full()
            .max_w(px(190.))
            .pl(px(10.))
            .pr(px(4.))
            .cursor_pointer()
            .text_size(text(12.))
            .text_color(t.muted)
            .map(|d| match tab.active {
                true => d.rounded_t(RADIUS).bg(t.bg).text_color(front_text_color),
                false => d.hover(|style| style.text_color(t.text_2)),
            })
            .tooltip(tip(tab.tip.clone()))
            .on_click(move |_, _, cx| open(cx))
            .on_aux_click(move |event, _, cx| {
                if event.is_middle_click() {
                    middle(cx);
                }
            })
            .when_some(drag, |d, drag| {
                d.on_drag(drag, |drag, _, _, cx| cx.new(|_| DragTabGhost { title: drag.title.clone() }))
            })
            .can_drop(move |value, _, _| {
                value.downcast_ref::<DragTab>().is_some_and(|drag| can_drop_on_tab(drag, check_folder.as_deref(), &check_item))
            })
            .on_drop(move |drag: &DragTab, _, cx| {
                if drag.item.kind() == drop_item.kind() && drag.item != drop_item {
                    cx.stop_propagation();
                    drop_frame.update(cx, |frame, cx| {
                        if frame.store.read(cx).state.workspace.as_deref() == Some(drag.folder.as_str()) {
                            frame.reorder_tab(&drag.item, &drop_item, cx);
                        }
                    });
                }
            })
            .child(icon_el)
            .when(diff_badge, |d| {
                d.child(div().flex_none().text_size(text(10.5)).text_color(t.muted).child("±"))
            })
            .child(div().min_w_0().truncate().child(tab.title.clone()))
            .children(tab.note.clone().map(|note| div().min_w_0().truncate().text_size(text(11.)).text_color(t.muted).child(note)))
            .when(tab.mark == Mark::Waiting, |d| d.child(Icon::new(IconName::Lock).size(px(11.)).flex_none().text_color(t.warn)))
            .when(tab.mark == Mark::Busy, |d| d.child(dot(t.accent)))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .size(px(18.))
                    .when(dirty, |d| {
                        let place = div().absolute().inset_0().flex().items_center().justify_center();
                        d.child(place.group_hover(group_name.clone(), |style| style.invisible()).child(dot(t.text_2)))
                    })
                    .child(
                        div()
                            .id("close")
                            .debug_selector(|| format!("close-{group_name}"))
                            .aria_label(format!("{} 탭 닫기", tab.title))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(18.))
                            .rounded(px(5.))
                            .text_color(t.muted)
                            .when(dirty || !tab.active, |d| d.invisible().group_hover(group_name.clone(), |style| style.visible()))
                            .hover(|style| style.bg(t.hover).text_color(t.text))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                close(cx);
                            })
                            .child(Icon::new(IconName::Close).size(px(12.))),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .drag_over::<DragTab>(move |style, drag, _, _| {
                        if can_drop_on_tab(drag, style_folder.as_deref(), &style_item) {
                            if drag.source == style_group && drag.index < index {
                                style.border_r_2().border_color(t.accent)
                            } else {
                                style.border_l_2().border_color(t.accent)
                            }
                        } else {
                            style
                        }
                    }),
            )
            .context_menu(move |menu, _, cx| tab_menu(menu, &menu_frame, menu_group, &menu_item, cx))
            .occlude(true)
    }
}

fn menu_entries(len: usize, at: Option<usize>) -> [(&'static str, Close, bool); 5] {
    [
        ("닫기", Close::One),
        ("다른 탭 모두 닫기", Close::Others),
        ("왼쪽 닫기", Close::Left),
        ("오른쪽 닫기", Close::Right),
        ("모두 닫기", Close::All),
    ]
    .map(|(label, what)| (label, what, at.is_none_or(|at| closing(len, at, what).is_empty())))
}

fn tab_menu(menu: PopupMenu, frame: &Entity<Frame>, group: Option<GroupId>, item: &Item, cx: &App) -> PopupMenu {
    let (len, at, finished, can_right, can_down) = {
        let frame = frame.read(cx);
        let (len, at) = match group.and_then(|gid| frame.layout().map(|l| l.group_items_of_kind(gid, item.kind()))) {
            Some(items) => {
                let target = match item {
                    Item::Chat(key) => Item::Chat(frame.store.read(cx).current_key(key).to_owned()),
                    Item::Doc(doc) => Item::Doc(doc.clone()),
                };
                (items.len(), items.iter().position(|it| **it == target))
            }
            None => match item {
                Item::Chat(key) => {
                    let store = frame.store.read(cx);
                    let key = store.current_key(key);
                    let list = frame.tabs.list(&store.state);
                    (list.len(), list.iter().position(|s| s.key == key))
                }
                Item::Doc(doc) => {
                    let docs = frame.code.read(cx).docs();
                    (docs.len(), docs.iter().position(|open| open.doc == *doc))
                }
            },
        };
        let finished = matches!(item, Item::Chat(_)) && {
            let state = &frame.store.read(cx).state;
            state.workspace.as_deref().is_some_and(|f| frame.tabs.has_finished_tasks(f, state))
        };
        let can_right = group.is_some_and(|gid| frame.can_split_item(gid, item, Zone::Right));
        let can_down = group.is_some_and(|gid| frame.can_split_item(gid, item, Zone::Bottom));
        (len, at, finished, can_right, can_down)
    };
    let menu = menu_entries(len, at).into_iter().fold(menu, |menu, (label, what, disabled)| {
        let (frame, item) = (frame.clone(), item.clone());
        let entry = PopupMenuItem::new(label).disabled(disabled);
        menu.item(entry.on_click(move |_, window, cx| match &item {
            Item::Chat(key) => frame.update(cx, |frame, cx| frame.close_group_chats(group, key, what, cx)),
            Item::Doc(doc) => close_docs_in(&frame, group, doc, what, window, cx),
        }))
    });
    let menu = if matches!(item, Item::Chat(_)) {
        let frame = frame.clone();
        let entry = PopupMenuItem::new(FINISHED_TASKS).disabled(!finished);
        menu.separator().item(entry.on_click(move |_, _, cx| frame.update(cx, Frame::close_finished_tasks)))
    } else {
        menu
    };
    let split_item = |label: &'static str, zone: Zone, enabled: bool| {
        let (frame, item) = (frame.clone(), item.clone());
        PopupMenuItem::new(label).disabled(!enabled).on_click(move |_, _, cx| {
            if let Some(gid) = group {
                frame.update(cx, |frame, cx| {
                    frame.split_item(gid, &item, zone, cx);
                });
            }
        })
    };
    menu.separator()
        .item(split_item("오른쪽으로 나누기", Zone::Right, can_right))
        .item(split_item("아래로 나누기", Zone::Bottom, can_down))
}

impl Render for TabStrip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let t = tokens(cx);
        let mut children: Vec<AnyElement> = Vec::with_capacity(self.tabs.len() + usize::from(self.divider_at.is_some()));
        for (i, tab) in self.tabs.iter().enumerate() {
            if self.divider_at == Some(i) {
                children.push(
                    div()
                        .debug_selector(|| "tab-divider".into())
                        .flex_none()
                        .self_center()
                        .w(px(1.))
                        .h(px(14.))
                        .mx(px(8.))
                        .bg(t.border)
                        .into_any_element(),
                );
            }
            children.push(self.tab(i, tab, cx).into_any_element());
        }
        let last_item = self.tabs.last().map(|t| t.item.clone());
        let tail = {
            let folder = self.folder.clone();
            let strip_group = self.group;
            let (check_folder, check_last) = (folder.clone(), last_item.clone());
            let (style_folder, style_last) = (folder, last_item.clone());
            let frame = self.frame.clone();
            let tail_id: String = if self.single_strip {
                "tabs-tail".into()
            } else if let Some(gid) = strip_group {
                format!("tabs-tail-{gid}")
            } else {
                "tabs-tail".into()
            };
            let tail_frame = frame.clone();
            div()
                .debug_selector(move || tail_id.clone())
                .relative()
                .flex_1()
                .h_full()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    if let Some(gid) = strip_group {
                        tail_frame.update(cx, |frame, cx| frame.activate_group(gid, cx));
                    }
                })
                .can_drop(move |value, _, _| {
                    value
                        .downcast_ref::<DragTab>()
                        .is_some_and(|drag| can_drop_on_tail(drag, check_folder.as_deref(), strip_group, check_last.as_ref()))
                })
                .on_drop(move |drag: &DragTab, _, cx| {
                    if let Some(gid) = strip_group
                        && drag.source != Some(gid)
                    {
                        cx.stop_propagation();
                        frame.update(cx, |frame, cx| {
                            if frame.store.read(cx).state.workspace.as_deref() == Some(drag.folder.as_str()) {
                                frame.drop_tab(&drag.item, gid, Zone::Center, cx);
                            }
                        });
                    } else if let Some(last) = &last_item
                        && drag.item.kind() == last.kind()
                        && drag.item != *last
                    {
                        cx.stop_propagation();
                        frame.update(cx, |frame, cx| {
                            if frame.store.read(cx).state.workspace.as_deref() == Some(drag.folder.as_str()) {
                                frame.reorder_tab(&drag.item, last, cx);
                            }
                        });
                    }
                })
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .drag_over::<DragTab>(move |style, drag, _, _| {
                            if can_drop_on_tail(drag, style_folder.as_deref(), strip_group, style_last.as_ref()) {
                                style.border_l_2().border_color(t.accent)
                            } else {
                                style
                            }
                        }),
                )
        };
        let close = self.show_close_beside.then(|| {
            let frame = self.frame.clone();
            div().flex().flex_none().items_center().px(px(4.)).child(
                icon_button("close-chat-beside", IconName::Close, 14., 26., cx)
                    .cursor_pointer()
                    .named("대화 옆에 보기 닫기")
                    .on_click(move |_, _, cx| frame.update(cx, Frame::toggle_chat_beside)),
            )
        });
        let id: SharedString = match self.group {
            None => "tabs".into(),
            Some(gid) => format!("tabs-{gid}").into(),
        };
        div()
            .flex()
            .size_full()
            .rounded_t(RADIUS)
            .bg(t.sidebar)
            .child(
                div()
                    .id(id)
                    .flex()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.scroll)
                    .children(children)
                    .child(tail),
            )
            .children(close)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;

    #[test]
    fn files_with_the_same_name_show_their_folder() {
        let docs = [
            Doc::file("src/a/mod.rs"),
            Doc::file("mod.rs"),
            Doc::diff("src/lib.rs", true),
            Doc::file("src/lib.rs"),
            Doc::commit("src/lib.rs", "0123456789", None),
        ];
        let open = docs.clone().map(|doc| OpenDoc { dirty: doc == docs[3], doc });
        let tabs: Vec<Tab> = open
            .iter()
            .map(|OpenDoc { doc, dirty }| doc_tab(doc, None, None, *dirty, &open, *doc == docs[1]))
            .collect();
        let shown = |at: usize| (tabs[at].title.as_ref(), tabs[at].note.as_deref(), tabs[at].tip.as_ref());
        assert_eq!(shown(0), ("mod.rs", Some("a"), "src/a/mod.rs"));
        assert_eq!(shown(1), ("mod.rs", None, "mod.rs"));
        assert_eq!(shown(2), ("lib.rs", None, "src/lib.rs · 스테이지됨"));
        assert_eq!(shown(4), ("lib.rs", None, "src/lib.rs · 0123456"));
        assert!(tabs[3].mark == Mark::Dirty && tabs[2].mark == Mark::None);
        assert_eq!(tabs.iter().map(|tab| tab.active).collect::<Vec<_>>(), [false, true, false, false, false]);
    }

    #[test]
    fn menu_entries_disable_actions_that_close_nothing() {
        let disabled = |len, at| menu_entries(len, at).map(|(_, _, off)| off);
        assert_eq!(disabled(1, Some(0)), [false, true, true, true, false]);
        assert_eq!(disabled(3, Some(0)), [false, false, true, false, false]);
        assert_eq!(disabled(3, Some(1)), [false, false, false, false, false]);
        assert_eq!(disabled(3, Some(2)), [false, false, false, true, false]);
        assert_eq!(disabled(3, None), [true, true, true, true, true]);
    }
}
