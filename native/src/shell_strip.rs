//! The strip of conversation tabs on top of the content card.

use gpui::{prelude::*, *};
use gpui_component::{Icon, menu::ContextMenuExt as _};
use gpui_kit_assets::IconName;

use crate::{
    shell_frame::Frame,
    shell_menu::{agent_menu, icon_button, tip},
    shell_tabs::waiting_keys,
    theme::tokens,
};

pub const HEIGHT: Pixels = px(30.);
/// The card's inner radius, so the first tab follows the card's corner.
pub const RADIUS: Pixels = px(9.);

#[derive(Clone, PartialEq)]
struct Tab {
    key: SharedString,
    title: SharedString,
    lead: bool,
    busy: bool,
    waiting: bool,
    active: bool,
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

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame.read(cx);
        let state = &frame.store.read(cx).state;
        let waiting = waiting_keys(state);
        let shown = frame.tabs.shown(state);
        let tabs = frame.tabs.list(state).into_iter().map(|session| Tab {
            key: session.key.clone().into(),
            title: session.title.clone().into(),
            lead: session.extra.get("lead").is_some_and(|lead| !lead.is_null()),
            busy: session.busy,
            waiting: waiting.contains(&session.key),
            active: shown == Some(&session.key),
        });
        let tabs: Vec<Tab> = tabs.collect();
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
        let group = SharedString::from(format!("tab-{}", tab.key));
        let on_frame = |run: fn(&mut Frame, &str, &mut Context<Frame>)| {
            let (frame, key) = (self.frame.clone(), tab.key.clone());
            move |cx: &mut App| frame.update(cx, |frame, cx| run(frame, &key, cx))
        };
        let (open, close, middle) = (on_frame(Frame::open), on_frame(Frame::close), on_frame(Frame::close));
        let icon = Icon::new(if tab.lead { IconName::Workflow } else { IconName::MessageSquare });
        let icon_color = match (tab.lead, tab.active) {
            (true, _) => t.brand,
            (_, true) => t.text_2,
            _ => t.muted,
        };
        let tooltip = if tab.lead { format!("{} · 총괄", tab.title).into() } else { tab.title.clone() };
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
            .tooltip(tip(tooltip))
            .on_click(move |_, _, cx| open(cx))
            .on_aux_click(move |event, _, cx| {
                if event.is_middle_click() {
                    middle(cx);
                }
            })
            .child(icon.size(px(13.)).flex_none().text_color(icon_color))
            .child(div().min_w_0().truncate().child(tab.title.clone()))
            .when(tab.waiting, |d| d.child(Icon::new(IconName::Lock).size(px(11.)).flex_none().text_color(t.warn)))
            .when(tab.busy && !tab.waiting, |d| d.child(div().flex_none().size(px(6.)).rounded_full().bg(t.accent)))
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
                    .when(!tab.active, |d| d.invisible().group_hover(group.clone(), |style| style.visible()))
                    .hover(|style| style.bg(t.hover).text_color(t.text))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        close(cx);
                    })
                    .child(Icon::new(IconName::Close).size(px(12.))),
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
