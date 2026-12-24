//! The strip on top of the content card: the conversations' tabs, then the open files and diffs.

use gpui::{prelude::*, *};
use gpui_component::{Icon, menu::ContextMenuExt as _};
use gpui_kit_assets::IconName;

use crate::{
    code::{Doc, DocKind, OpenDoc},
    file_tree_rows::{FileIconKind, file_icon_kind},
    shell_frame::Frame,
    shell_menu::{agent_menu, icon_button, tip},
    shell_tabs::{base_name, waiting_keys},
    theme::tokens,
};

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
    tabs: Vec<Tab>,
    scroll: ScrollHandle,
    #[cfg(test)]
    pub renders: usize,
    _subscription: Subscription,
}

impl TabStrip {
    pub fn new(frame: Entity<Frame>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&frame, |this, _, cx| this.refresh(cx));
        let mut this = Self {
            frame,
            tabs: Vec::new(),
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

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame.read(cx);
        let state = &frame.store.read(cx).state;
        let waiting = waiting_keys(state);
        let shown = frame.tabs.shown(state);
        let code = frame.code.read(cx);
        let front = code.front();
        let chats = frame.tabs.list(state).into_iter().map(|session| {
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
                active: front.is_none() && shown == Some(&session.key),
            }
        });
        let tabs: Vec<Tab> = chats.chain(doc_tabs(code.docs(), front)).collect();
        if tabs == self.tabs {
            return;
        }
        let place = |tabs: &[Tab]| tabs.iter().position(|tab| tab.active).map(|at| (at, tabs.len()));
        if let Some((at, _)) = place(&tabs).filter(|place_now| Some(*place_now) != place(&self.tabs)) {
            self.scroll.scroll_to_item(at);
        }
        self.tabs = tabs;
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
            .text_size(px(12.))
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
            .children(tab.note.clone().map(|note| div().min_w_0().truncate().text_size(px(11.)).text_color(t.muted).child(note)))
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
    }
}

impl Render for TabStrip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let (frame, menu_frame) = (self.frame.clone(), self.frame.clone());
        let add = icon_button("new-tab", IconName::Plus, 14., 30., cx)
            .rounded_none()
            .cursor_pointer()
            .named("새 대화 (오른쪽 클릭: 에이전트 고르기)")
            .on_click(move |_, _, cx| frame.update(cx, |frame, cx| frame.new_chat(None, cx)))
            .context_menu(move |menu, _, cx| agent_menu(&menu_frame, menu, cx))
            .occlude(true);
        div()
            .flex()
            .size_full()
            .rounded_t(RADIUS)
            .bg(tokens(cx).sidebar)
            .child(
                div()
                    .id("tabs")
                    .flex()
                    .h_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.scroll)
                    .children(self.tabs.iter().map(|tab| self.tab(tab, cx))),
            )
            .child(add)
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
}
