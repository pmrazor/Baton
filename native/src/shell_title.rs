//! The title bar: back/forward and the button with the folder's name, centred in the window.

use gpui::{prelude::*, *};
use gpui_component::{Icon, TitleBar};
use gpui_kit_assets::IconName;

use crate::{
    quick_open,
    shell_frame::Frame,
    shell_menu::{Trigger, back_label, forward_label, icon_button, panel_label, side_toggle_label, quick_open_label},
    shell_tabs::base_name,
    theme::tokens,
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
}

pub struct Title {
    frame: Entity<Frame>,
    shown: Shown,
    #[cfg(test)]
    pub renders: usize,
    _subscription: Subscription,
}

impl Title {
    pub fn new(frame: Entity<Frame>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&frame, |this, _, cx| this.refresh(cx));
        let mut this = Self {
            frame,
            shown: Shown::default(),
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
        let shown = Shown {
            folder: state.workspace.as_deref().map(|path| base_name(path).to_owned().into()),
            back: frame.tabs.can_step(true, state),
            forward: frame.tabs.can_step(false, state),
            panel: state.workspace.as_ref().map(|_| frame.panel_open),
            side: frame.side.is_some(),
        };
        if shown != self.shown {
            self.shown = shown;
            cx.notify();
        }
    }

    /// Shows or hides the side bar or the bottom panel.
    fn toggle_button(&self, side: bool, open: bool, cx: &App) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let frame = self.frame.clone();
        let (id, icon, label) = if side {
            ("toggle-side", IconName::PanelLeft, side_toggle_label())
        } else {
            ("toggle-panel", IconName::PanelBottom, panel_label())
        };
        let mut button = icon_button(id, icon, 15., 26., cx)
            .named(label)
            .aria_selected(open)
            .cursor_pointer()
            .on_click(move |_, _, cx| frame.update(cx, if side { Frame::toggle_side } else { Frame::toggle_panel }));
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let t = tokens(cx);
        let mac = cfg!(target_os = "macos");
        let mut search = Trigger::new("search")
            // The smallest window has room for this.
            .w(px(480.))
            .h(px(26.))
            .px(px(10.))
            .gap(px(7.))
            .border_1()
            .border_color(t.border)
            .rounded(px(8.))
            .bg(t.surface_2)
            .text_size(px(12.5))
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
        let side = || div().flex_1().min_w(if mac { px(84.) } else { px(0.) });
        TitleBar::new()
            .h(HEIGHT)
            .border_b_0()
            .bg(t.bg)
            .pr(px(0.))
            // The same space on both sides keeps the middle in the middle.
            .map(|bar| if mac { bar.pt(px(2.)).px(px(12.)) } else { bar.pl(WINDOW_BUTTONS) })
            .child(
                div()
                    .flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .gap(px(6.))
                    .child(side())
                    .child(
                        div()
                            .flex()
                            .w(px(540.))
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
                            .child(div().occlude().child(search)),
                    )
                    .child(
                        side()
                            .flex()
                            .justify_end()
                            .gap(px(2.))
                            .children(self.shown.panel.map(|_| self.toggle_button(true, self.shown.side, cx)))
                            .children(self.shown.panel.map(|open| self.toggle_button(false, open, cx))),
                    ),
            )
    }
}
