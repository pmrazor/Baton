//! A strip of tabs on top of a card: conversations and documents together, or one group in split mode.

use gpui::{prelude::*, *};
use gpui_component::{
    Icon,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
};
use gpui_kit_assets::IconName;

use crate::{
    code::{Doc, DocKind, OpenDoc},
    file_tree_rows::{FileIconKind, file_icon_kind},
    shell_frame::Frame,
    shell_menu::{close_docs, icon_button, tip},
    shell_tabs::{FINISHED_TASKS, base_name, waiting_keys},
    terminal_panel::{Close, closing},
    theme::{text, tokens},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StripKind {
    /// Conversations and documents together, or documents alone in split mode.
    Main,
    /// Conversations in the right card during split mode, with the close button.
    Chats,
}

pub const HEIGHT: Pixels = px(30.);
/// The card's inner radius, so the first tab follows the card's corner.
pub const RADIUS: Pixels = px(9.);

#[derive(Clone, PartialEq)]
enum Target {
    Chat(String),
    Doc(Doc),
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
    target: Target,
    id: SharedString,
    title: SharedString,
    /// The parent folder, when another open file has the same name.
    note: Option<SharedString>,
    tip: SharedString,
    lead: bool,
    mark: Mark,
    active: bool,
}

/// The tabs of the open files and diffs.
fn doc_tabs(open: &[OpenDoc], front: Option<&Doc>) -> Vec<Tab> {
    let parent = |path: &str| path.rsplit_once('/').map(|(parent, _)| base_name(parent).to_owned());
    let tabs = open.iter().map(|OpenDoc { doc, dirty }| {
        let (path, name) = (&doc.path, base_name(&doc.path));
        let twin = open.iter().any(|other| other.doc.path != *path && base_name(&other.doc.path) == name);
        let (id, tip) = match &doc.kind {
            DocKind::File => (format!("doc-{path}"), path.clone()),
            DocKind::Diff { staged: false } => (format!("diff-{path}"), path.clone()),
            DocKind::Diff { staged: true } => (format!("staged-{path}"), format!("{path} · 스테이지됨")),
            DocKind::Commit { hash, .. } => {
                (format!("commit-{hash}-{path}"), format!("{path} · {}", hash.chars().take(7).collect::<String>()))
            }
        };
        Tab {
            target: Target::Doc(doc.clone()),
            id: id.into(),
            title: name.to_owned().into(),
            note: parent(path).filter(|_| twin).map(Into::into),
            tip: tip.into(),
            lead: false,
            mark: if *dirty { Mark::Dirty } else { Mark::None },
            active: front == Some(doc),
        }
    });
    tabs.collect()
}

fn doc_icon(doc: &Doc) -> IconName {
    match doc.kind {
        DocKind::Diff { .. } => IconName::FileDiff,
        DocKind::Commit { .. } => IconName::GitCommitHorizontal,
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
    kind: StripKind,
    tabs: Vec<Tab>,
    /// Index of the first document tab when both groups share this strip.
    divider_at: Option<usize>,
    scroll: ScrollHandle,
    #[cfg(test)]
    pub renders: usize,
    _subscription: Subscription,
}

impl TabStrip {
    pub fn new(frame: Entity<Frame>, kind: StripKind, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&frame, |this, _, cx| this.refresh(cx));
        let mut this = Self {
            frame,
            kind,
            tabs: Vec::new(),
            divider_at: None,
            scroll: ScrollHandle::new(),
            #[cfg(test)]
            renders: 0,
            _subscription: subscription,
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

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame.read(cx);
        let split = frame.is_split();
        let (tabs, divider_at) = if self.kind == StripKind::Chats && !split {
            (Vec::new(), None)
        } else {
            let state = &frame.store.read(cx).state;
            let code = frame.code.read(cx);
            let front = code.front();
            let chat_tabs = || {
                let waiting = waiting_keys(state);
                let shown = frame.tabs.shown(state);
                frame
                    .tabs
                    .list(state)
                    .into_iter()
                    .map(|session| {
                        let lead = session.lead.is_some();
                        Tab {
                            target: Target::Chat(session.key.clone()),
                            id: format!("tab-{}", session.key).into(),
                            title: session.title.clone().into(),
                            note: None,
                            tip: if lead { format!("{} · 총괄", session.title).into() } else { session.title.clone().into() },
                            lead,
                            mark: match (waiting.contains(&session.key), session.busy) {
                                (true, _) => Mark::Waiting,
                                (_, true) => Mark::Busy,
                                _ => Mark::None,
                            },
                            active: (split || front.is_none()) && shown == Some(&session.key),
                        }
                    })
                    .collect::<Vec<_>>()
            };
            match (self.kind, split) {
                (StripKind::Chats, true) => (chat_tabs(), None),
                (StripKind::Main, true) => (doc_tabs(code.docs(), front), None),
                (StripKind::Main, false) => {
                    let mut tabs = chat_tabs();
                    let docs = doc_tabs(code.docs(), front);
                    let divider_at = (!tabs.is_empty() && !docs.is_empty()).then_some(tabs.len());
                    tabs.extend(docs);
                    (tabs, divider_at)
                }
                (StripKind::Chats, false) => unreachable!(),
            }
        };
        if tabs == self.tabs && divider_at == self.divider_at {
            return;
        }
        let place = |tabs: &[Tab]| tabs.iter().position(|tab| tab.active).map(|at| (at, tabs.len()));
        if let Some((at, _)) = place(&tabs).filter(|place_now| Some(*place_now) != place(&self.tabs)) {
            let item = at + usize::from(divider_at.is_some_and(|div| at >= div));
            self.scroll.scroll_to_item(item);
        }
        self.tabs = tabs;
        self.divider_at = divider_at;
        cx.notify();
    }

    fn tab(&self, tab: &Tab, cx: &App) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let group = tab.id.clone();
        let (frame, target) = (self.frame.clone(), tab.target.clone());
        let open = move |cx: &mut App| {
            frame.update(cx, |frame, cx| match &target {
                Target::Chat(key) => frame.open(key, cx),
                Target::Doc(doc) => frame.code.update(cx, |code, cx| code.open(doc.clone(), None, cx)),
            });
        };
        let (frame, target) = (self.frame.clone(), tab.target.clone());
        let close = move |cx: &mut App| {
            frame.update(cx, |frame, cx| match &target {
                Target::Chat(key) => frame.close(key, cx),
                Target::Doc(doc) => frame.code.update(cx, |code, cx| code.close(doc, cx)),
            });
        };
        let middle = close.clone();
        let (menu_frame, menu_target) = (self.frame.clone(), tab.target.clone());
        let icon = Icon::new(match &tab.target {
            Target::Doc(doc) => doc_icon(doc),
            Target::Chat(_) if tab.lead => IconName::Workflow,
            Target::Chat(_) => IconName::MessageSquare,
        });
        let icon_color = match (tab.lead, tab.active) {
            (true, _) => t.brand,
            (_, true) => t.text_2,
            _ => t.muted,
        };
        let dirty = tab.mark == Mark::Dirty;
        let dot = |color: Rgba| div().flex_none().size(px(6.)).rounded_full().bg(color);
        div()
            .id(group.clone())
            .group(group.clone())
            .debug_selector(|| group.to_string())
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
                true => d.rounded_t(RADIUS).bg(t.bg).text_color(t.text),
                false => d.hover(|style| style.text_color(t.text_2)),
            })
            .tooltip(tip(tab.tip.clone()))
            .on_click(move |_, _, cx| open(cx))
            .on_aux_click(move |event, _, cx| {
                if event.is_middle_click() {
                    middle(cx);
                }
            })
            .child(icon.size(px(13.)).flex_none().text_color(icon_color))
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
                        d.child(place.group_hover(group.clone(), |style| style.invisible()).child(dot(t.text_2)))
                    })
                    .child(
                        div()
                            .id("close")
                            .debug_selector(|| format!("close-{group}"))
                            .aria_label(format!("{} 탭 닫기", tab.title))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(18.))
                            .rounded(px(5.))
                            .text_color(t.muted)
                            .when(dirty || !tab.active, |d| d.invisible().group_hover(group.clone(), |style| style.visible()))
                            .hover(|style| style.bg(t.hover).text_color(t.text))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                close(cx);
                            })
                            .child(Icon::new(IconName::Close).size(px(12.))),
                    ),
            )
            .context_menu(move |menu, _, cx| tab_menu(menu, &menu_frame, &menu_target, cx))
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

fn tab_menu(menu: PopupMenu, frame: &Entity<Frame>, target: &Target, cx: &App) -> PopupMenu {
    let (len, at, finished) = {
        let frame = frame.read(cx);
        match target {
            Target::Chat(key) => {
                let store = frame.store.read(cx);
                let key = store.current_key(key);
                let list = frame.tabs.list(&store.state);
                let finished = store.state.workspace.as_deref().is_some_and(|f| frame.tabs.has_finished_tasks(f, &store.state));
                (list.len(), list.iter().position(|s| s.key == key), finished)
            }
            Target::Doc(doc) => {
                let docs = frame.code.read(cx).docs();
                (docs.len(), docs.iter().position(|open| open.doc == *doc), false)
            }
        }
    };
    let menu = menu_entries(len, at).into_iter().fold(menu, |menu, (label, what, disabled)| {
        let (frame, target) = (frame.clone(), target.clone());
        let item = PopupMenuItem::new(label).disabled(disabled);
        menu.item(item.on_click(move |_, window, cx| match &target {
            Target::Chat(key) => frame.update(cx, |frame, cx| frame.close_tabs(key, what, cx)),
            Target::Doc(doc) => close_docs(&frame, doc, what, window, cx),
        }))
    });
    if !matches!(target, Target::Chat(_)) {
        return menu;
    }
    let frame = frame.clone();
    let item = PopupMenuItem::new(FINISHED_TASKS).disabled(!finished);
    menu.separator().item(item.on_click(move |_, _, cx| frame.update(cx, Frame::close_finished_tasks)))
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
            children.push(self.tab(tab, cx).into_any_element());
        }
        let close = (self.kind == StripKind::Chats).then(|| {
            let frame = self.frame.clone();
            div().flex().flex_none().items_center().px(px(4.)).child(
                icon_button("close-chat-beside", IconName::Close, 14., 26., cx)
                    .cursor_pointer()
                    .named("대화 옆에 보기 닫기")
                    .on_click(move |_, _, cx| frame.update(cx, Frame::toggle_chat_beside)),
            )
        });
        let id = match self.kind {
            StripKind::Main => "tabs",
            StripKind::Chats => "dock-tabs",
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
                    .children(children),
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
        let tabs = doc_tabs(&open, Some(&docs[1]));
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
