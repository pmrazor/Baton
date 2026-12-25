//! The flat buttons under the message box and the cards they open (`.chip` and `Popover.tsx` of the React app).

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon,
    popover::{Popover, PopoverState},
};
use gpui_kit_assets::IconName;

use crate::{shell_menu::Trigger, theme::{text, tokens}};

pub type Card<'a> = Context<'a, PopoverState>;

pub fn icon(name: IconName, size: f32) -> Icon {
    Icon::new(name).size(px(size)).flex_none()
}

/// A flat button. It only reacts to the pointer while it is `enabled`.
pub fn chip(id: impl Into<ElementId>, enabled: bool, cx: &App) -> Trigger {
    let t = tokens(cx);
    let mut chip = Trigger::new(id)
        .h(px(28.))
        .px(px(8.))
        .gap(px(6.))
        .rounded(px(8.))
        .text_size(text(13.))
        .line_height(relative(1.6))
        .whitespace_nowrap()
        .text_color(t.muted);
    if enabled {
        chip.hovered = Some((t.hover.into(), t.text_2.into()));
    }
    chip
}

/// Opens a card above `trigger`, at its left or right edge.
pub fn popover(
    id: impl Into<ElementId>,
    right: bool,
    trigger: Trigger,
    content: impl Fn(&mut Window, &mut Card) -> Vec<AnyElement> + 'static,
) -> Popover {
    Popover::new(id)
        .anchor(if right { Anchor::BottomRight } else { Anchor::BottomLeft })
        .offset(px(6.))
        .appearance(false)
        .trigger(trigger)
        .content(move |_, window, cx| {
            let t = tokens(cx);
            div()
                .id("card")
                .flex()
                .flex_col()
                .min_w(px(220.))
                .max_w(px(340.))
                .max_h(px(420.))
                .overflow_y_scroll()
                .p(px(6.))
                .rounded(px(12.))
                .border_1()
                .border_color(t.border)
                .bg(t.surface)
                .shadow(shadow(cx))
                .text_color(t.text)
                .text_size(text(14.))
                .line_height(relative(1.6))
                .children(content(window, cx))
        })
}

/// `--shadow` of the CSS.
pub fn shadow(cx: &App) -> Vec<BoxShadow> {
    let (y, blur, far, near) = if cx.theme().is_dark() { (10., 32., 0.45, 0.3) } else { (8., 28., 0.12, 0.08) };
    let layer = |y, blur, alpha| BoxShadow {
        color: black().opacity(alpha),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    };
    vec![layer(y, blur, far), layer(1., 3., near)]
}

/// A titled part of a card; every one but the `first` has a line above it.
pub fn section(first: bool, title: &str, cx: &App) -> Div {
    let t = tokens(cx);
    div().flex().flex_col().when(!first, |d| d.mt(px(4.)).pt(px(4.)).border_t_1().border_color(t.border)).when(
        !title.is_empty(),
        |d| d.child(div().px(px(10.)).pt(px(6.)).pb(px(4.)).text_size(text(11.5)).text_color(t.muted).child(title.to_owned())),
    )
}

/// One choice. Picking it closes the card, unless it is one of several that can be switched in a row (`stay`).
pub struct Item {
    pub id: ElementId,
    pub label: String,
    pub description: Option<String>,
    pub selected: bool,
    pub stay: bool,
}

impl Item {
    pub fn new(id: impl Into<ElementId>, label: impl Into<String>, selected: bool) -> Self {
        Self { id: id.into(), label: label.into(), description: None, selected, stay: false }
    }

    pub fn description(mut self, text: Option<String>) -> Self {
        self.description = text.filter(|text| !text.is_empty());
        self
    }

    pub fn stay(mut self) -> Self {
        self.stay = true;
        self
    }

    pub fn build(self, cx: &mut Card, on_pick: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
        let t = tokens(cx);
        let stay = self.stay;
        let selector = self.id.to_string();
        div()
            .id(self.id)
            .debug_selector(move || selector.clone())
            .tab_index(0)
            .aria_label(self.label.clone())
            .aria_selected(self.selected)
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .px(px(10.))
            .py(px(7.))
            .rounded(px(8.))
            .hover(|d| d.bg(t.hover))
            .focus_visible(|d| d.bg(t.hover))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(self.label)
                    .children(self.description.map(|text| div().text_size(crate::theme::text(12.)).text_color(t.muted).child(text))),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(16.))
                    .text_color(t.accent)
                    .when(self.selected, |d| d.child(icon(IconName::Check, 14.))),
            )
            .on_click(cx.listener(move |card, _, window, cx| {
                on_pick(window, cx);
                if !stay {
                    card.dismiss(window, cx);
                }
            }))
            .into_any_element()
    }
}
