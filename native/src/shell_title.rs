//! The title bar: back/forward and the button with the folder's name, centred in the window.

use gpui::{prelude::*, *};
use gpui_component::{Icon, TitleBar};
use gpui_kit_assets::IconName;

use crate::{
    quick_open,
    shell_frame::Frame,
    shell_menu::{Trigger, back_label, forward_label, icon_button, panel_label, quick_open_label, side_toggle_label},
    shell_menus::MenuBar,
    shell_tabs::base_name,
    theme::{text, tokens},
};

const HEIGHT: Pixels = px(38.);
/// The buttons' centre is at 20 px, the middle of the content below its 2 px of padding.
pub const TRAFFIC_LIGHTS: Point<Pixels> = point(px(13.), px(13.));
/// The width of the window buttons gpui-component draws on Windows and Linux.
const WINDOW_BUTTONS: Pixels = px(3. * 34.);

#[derive(Default, PartialEq)]
struct Shown {
    folder: Option<SharedString>,
    back: bool,
    forward: bool,
    /// Whether the bottom panel is open; `None` without a folder, where there is none.
    panel: Option<bool>,
    side: bool,
    /// Whether the conversation is wanted beside a document.
    chat: bool,
}

/// What the buttons at the end show and hide.
enum Part {
    Side,
    Panel,
    Chat,
}

/// Whether the bar ends with the window buttons gpui-component draws.
fn has_window_buttons(window: &Window) -> bool {
    // On Linux the desktop may draw them itself, in a bar of its own.
    cfg!(target_os = "windows") || matches!(window.window_decorations(), Decorations::Client { .. })
}

/// The bar around [`Title`], for the shell to draw on every frame. It is not part of the cached view:
/// a reused view loses its `window_control_area`s, and on Windows with them dragging and the window
/// buttons.
pub fn title_bar(title: &Entity<Title>, window: &Window, cx: &App) -> TitleBar {
    let has_menu = title.read(cx).menu_bar.is_some();
    let mac = cfg!(target_os = "macos");
    let buttons = has_window_buttons(window);
    TitleBar::new()
        .h(HEIGHT)
        .border_b_0()
        .bg(tokens(cx).bg)
        .pr(px(0.))
        // The same space on both sides keeps the middle in the middle.
        .map(|bar| match (has_menu, mac) {
            (true, true) => bar.pt(px(2.)).pl(px(80.)).pr(px(12.)),
            (true, false) => bar.pl(px(8.)).pr(if buttons { px(0.) } else { px(8.) }),
            (false, true) => bar.pt(px(2.)).px(px(12.)),
            (false, false) if buttons => bar.pl(WINDOW_BUTTONS),
            (false, false) => bar.px(px(8.)),
        })
        .child(title.clone().cached(StyleRefinement::default().size_full().min_w_0()))
}

pub struct Title {
    frame: Entity<Frame>,
    menu_bar: Option<Entity<MenuBar>>,
    shown: Shown,
    #[cfg(test)]
    pub renders: usize,
    _subscriptions: Vec<Subscription>,
}

impl Title {
    pub fn new_with(frame: Entity<Frame>, show_menu_bar: bool, cx: &mut Context<Self>) -> Self {
        let menu_bar = show_menu_bar.then(|| cx.new(MenuBar::new));
        let mut subscriptions = vec![cx.observe(&frame, |this, _, cx| this.refresh(cx))];
        if let Some(bar) = &menu_bar {
            subscriptions.push(cx.observe(bar, |_, _, cx| cx.notify()));
        }
        let mut this = Self {
            frame,
            menu_bar,
            shown: Shown::default(),
            #[cfg(test)]
            renders: 0,
            _subscriptions: subscriptions,
        };
        this.refresh(cx);
        this
    }

    #[cfg(test)]
    pub fn menu_bar(&self) -> Option<Entity<MenuBar>> {
        self.menu_bar.clone()
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame.read(cx);
        let state = &frame.store.read(cx).state;
        let shown = Shown {
            folder: state.workspace.as_deref().map(|path| base_name(path).to_owned().into()),
            back: frame.tabs.can_step(true, state),
            forward: frame.tabs.can_step(false, state),
            panel: state.workspace.as_ref().map(|_| frame.panel_open),
            side: frame.side.is_some(),
            chat: frame.chat_beside,
        };
        if shown != self.shown {
            self.shown = shown;
            cx.notify();
        }
    }

    /// Shows or hides a part of the window.
    fn toggle_button(&self, part: Part, open: bool, cx: &App) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let frame = self.frame.clone();
        let (id, icon, label, toggle): (_, _, _, fn(&mut Frame, &mut Context<Frame>)) = match part {
            Part::Side => ("toggle-side", IconName::PanelLeft, side_toggle_label(), Frame::toggle_side),
            Part::Panel => ("toggle-panel", IconName::PanelBottom, panel_label(), Frame::toggle_panel),
            Part::Chat => ("toggle-chat-beside", IconName::PanelRight, "대화 옆에 보기", Frame::toggle_chat_beside),
        };
        let mut button = icon_button(id, icon, 15., 26., cx)
            .named(label)
            .aria_selected(open)
            .cursor_pointer()
            .on_click(move |_, _, cx| frame.update(cx, toggle));
        if open {
            button = button.bg(t.surface_3).text_color(t.text);
        }
        // Occluding keeps a press on it from dragging the window.
        div().occlude().child(button)
    }

    fn step_button(&self, back: bool, cx: &App) -> impl IntoElement {
        let (id, icon, label, enabled) = if back {
            ("back", IconName::ArrowLeft, back_label(), self.shown.back)
        } else {
            ("forward", IconName::ArrowRight, forward_label(), self.shown.forward)
        };
        let frame = self.frame.clone();
        let mut button = icon_button(id, icon, 15., 26., cx).named(label);
        if !enabled {
            button.hovered = None;
            return button.opacity(0.35);
        }
        button.cursor_pointer().on_click(move |_, _, cx| frame.update(cx, |frame, cx| frame.step(back, cx)))
    }
}

impl Render for Title {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let t = tokens(cx);
        let mac = cfg!(target_os = "macos");
        let buttons = has_window_buttons(window);
        let mut search = Trigger::new("search")
            .w_full()
            .h(px(26.))
            .px(px(10.))
            .gap(px(7.))
            .border_1()
            .border_color(t.border)
            .rounded(px(8.))
            .bg(t.surface_2)
            .text_size(text(12.5))
            .text_color(t.text_2)
            .cursor_pointer()
            .named(if self.shown.folder.is_some() { quick_open_label() } else { "폴더 열기" });
        search.hovered = Some((t.surface_3.into(), t.text_2.into()));
        let label = self.shown.folder.clone().unwrap_or("폴더 열기".into());
        let search = search
            .child(Icon::new(IconName::Search).size(px(13.)).text_color(t.muted))
            .child(div().min_w_0().truncate().child(label));
        let frame = self.frame.clone();
        let search = search.on_click(move |_, window, cx| {
            if frame.read(cx).store.read(cx).state.workspace.is_none() {
                return frame.update(cx, Frame::pick_folder);
            }
            let frame = frame.clone();
            window.defer(cx, move |window, cx| quick_open::toggle(&frame, window, cx));
        });
        let has_menu = self.menu_bar.is_some();
        let left = match self.menu_bar.clone() {
            // No `min_w_0`, so the menu bar keeps its width and the search box gives way first.
            Some(menu_bar) if !mac => div()
                .flex()
                .flex_grow_1()
                .flex_shrink_1()
                .flex_basis(if buttons { WINDOW_BUTTONS - px(8.) } else { px(0.) })
                .items_center()
                .child(menu_bar),
            Some(menu_bar) => div().flex().flex_1().items_center().child(menu_bar),
            None => div().flex_1().min_w(px(84.)),
        };
        // Balance the macOS traffic-light padding (80 px left vs 12 px right) when the menu bar is forced on macOS.
        let right = if has_menu && mac {
            div().flex().flex_grow_1().flex_shrink_1().flex_basis(px(68.)).min_w(px(84.)).items_center().justify_end().gap(px(2.))
        } else {
            div().flex().flex_1().min_w(px(84.)).items_center().justify_end().gap(px(2.))
        };
        div()
            .flex()
            .w_full()
            .h_full()
            .items_center()
            .gap(px(6.))
            .child(left)
            .child(
                div()
                    .debug_selector(|| "title-center".into())
                    .flex()
                    .flex_basis(px(540.))
                    .flex_grow_0()
                    .flex_shrink_1()
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .child(
                        // Occluding keeps a press on a button from dragging the window.
                        div()
                            .occlude()
                            .flex()
                            .flex_none()
                            .gap(px(2.))
                            .child(self.step_button(true, cx))
                            .child(self.step_button(false, cx)),
                    )
                    .child(div().occlude().flex_1().min_w_0().child(search)),
            )
            .child(
                right
                    .children(self.shown.panel.map(|_| self.toggle_button(Part::Side, self.shown.side, cx)))
                    .children(self.shown.panel.map(|open| self.toggle_button(Part::Panel, open, cx)))
                    .children(self.shown.panel.map(|_| self.toggle_button(Part::Chat, self.shown.chat, cx))),
            )
    }
}
