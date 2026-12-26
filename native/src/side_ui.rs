//! Small shared UI building blocks used across Baton's side views and bottom-panel lists.
//! See `native/UI.md` for sizes, colours, states and conventions.

use gpui::{prelude::*, *};
use gpui_component::{Icon, menu::PopupMenuItem};
use gpui_kit_assets::IconName;

use crate::{
    file_icons,
    git_model::split_path,
    shell_menu::{Trigger, icon_button, tip},
    theme::{Tokens, text, tokens},
};

/// Standard height of a single-line row in side views (`file_tree`, `git_panel`, `search_panel`, `problems_view`).
pub const ROW_HEIGHT: Pixels = px(24.);
/// Compact height of a child row under a file or commit (`search_panel` matches, `git_panel` commit files).
pub const SUB_ROW_HEIGHT: Pixels = px(22.);
/// Height of a side view's top head bar (`file_tree`, `git_panel`).
pub const HEAD_HEIGHT: Pixels = px(30.);

const ROW_BUTTON_SIZE: f32 = 20.;

/// The 30 px top bar of a side view, with its bottom border. Callers set padding and layout gap/justify.
pub fn head_row(t: Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(HEAD_HEIGHT)
        .border_b_1()
        .border_color(t.border)
}

/// A 22 px icon button for a view's head row, with tooltip, aria label and 0.5 disabled opacity.
pub fn head_button(
    id: &'static str,
    icon: IconName,
    name: impl Into<SharedString>,
    enabled: bool,
    cx: &App,
) -> Trigger {
    let mut button = icon_button(id, icon, 13., 22., cx).rounded(px(5.)).named(name);
    if enabled {
        button.cursor_pointer()
    } else {
        button.hovered = None;
        button.opacity(0.5)
    }
}

/// A 20 px icon button inside a list row; stops click propagation even when disabled.
/// Disabled opacity defaults to `0.5`; callers that need another opacity can chain `.opacity(...)`.
pub fn row_button(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
    enabled: bool,
    t: Tokens,
) -> Stateful<Div> {
    let id = id.into();
    let label = label.into();
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(ROW_BUTTON_SIZE))
        .rounded(px(4.))
        .text_color(t.muted)
        .aria_label(label.clone())
        .tooltip(tip(label))
        .map(|d| {
            if enabled {
                d.cursor_pointer().hover(move |s| s.bg(t.hover).text_color(t.text))
            } else {
                d.opacity(0.5)
            }
        })
        // The row below must not take the click, also when the button is disabled.
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(Icon::new(icon).size(px(13.)))
}

/// The hover action slot of a row, taking room only under the pointer. `gap` is the row's flex gap.
pub fn row_actions(
    id: impl Into<SharedString>,
    group: SharedString,
    gap: f32,
    buttons: Vec<AnyElement>,
) -> Stateful<Div> {
    let count = buttons.len() as f32;
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(1.))
        .w_0()
        .ml(px(-gap))
        .overflow_hidden()
        .group_hover(group, move |s| s.w(px(count * ROW_BUTTON_SIZE + (count - 1.))).ml_0())
        .children(buttons)
}

/// A 13 px open/closed disclosure chevron in `t.muted`.
pub fn chevron(open: bool, t: Tokens) -> Icon {
    let icon = if open { IconName::ChevronDown } else { IconName::ChevronRight };
    Icon::new(icon).size(px(13.)).text_color(t.muted)
}

/// A 14 px slot holding a disclosure [`chevron`], or empty (`None`) while reserving its width.
pub fn chevron_slot(open: Option<bool>, t: Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(14.))
        .text_color(t.muted)
        .children(open.map(|open| chevron(open, t)))
}

/// The disclosure chevron and truncated label of a collapsible section or group.
pub fn section_title(label: impl Into<SharedString>, open: bool, t: Tokens) -> Div {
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
        .child(chevron_slot(Some(open), t))
        .child(div().min_w_0().truncate().child(label.into()))
}

/// A muted rounded count badge for collapsible sections and groups.
pub fn count_pill(count: impl Into<SharedString>, t: Tokens) -> Div {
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

/// A padded 12 px status, empty-state or error line inside a side view.
pub fn note(words: impl Into<SharedString>, color: Rgba) -> Div {
    div().flex_none().px(px(12.)).py(px(8.)).text_size(text(12.)).text_color(color).child(words.into())
}

/// A centred 12.5 px muted message for an empty view; callers add sizing, padding and text alignment.
pub fn empty_page(words: impl Into<SharedString>, t: Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .text_size(text(12.5))
        .text_color(t.muted)
        .child(words.into())
}

/// A file's name (capped at 70 % width, truncated) and its muted 11.5 px parent folder.
pub fn file_label(path: &str, t: Tokens) -> [Div; 2] {
    let (name, dir) = split_path(path);
    [
        div().flex_none().max_w(relative(0.7)).truncate().child(name.to_owned()),
        div().flex_1().min_w_0().truncate().text_size(text(11.5)).text_color(t.muted).child(dir.to_owned()),
    ]
}

/// A 14 px file icon from the active icon theme, falling back to Baton's own file icon.
pub fn file_icon(path: &str, t: Tokens, cx: &App) -> AnyElement {
    let fallback = crate::file_tree::file_icon(path);
    let muted = t.muted;
    file_icons::element(
        path,
        false,
        false,
        px(14.),
        1.0,
        move || Icon::new(fallback).flex_none().size(px(14.)).text_color(muted).into_any_element(),
        cx,
    )
}

/// A row of the side views' context menus (`.context-menu-item`): its label, the shortcut at the
/// right, red for what destroys.
pub fn menu_item(
    label: impl Into<SharedString>,
    shortcut: impl Into<SharedString>,
    danger: bool,
    disabled: bool,
) -> PopupMenuItem {
    let label = label.into();
    let shortcut = shortcut.into();
    let aria = label.clone();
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
            .child(div().whitespace_nowrap().child(label.clone()))
            .child(div().pl(px(18.)).text_size(text(11.5)).text_color(t.muted).child(shortcut.clone()))
    })
    .accessibility_label(aria)
    .disabled(disabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Look;
    use std::prelude::v1::test;

    #[test]
    fn row_button_later_opacity_overrides_disabled_default() {
        let t = Look::built_in(false).tokens;
        let mut disabled = row_button("test-btn", IconName::Replace, "바꾸기", false, t);
        assert_eq!(disabled.style().opacity, Some(0.5));
        let mut overridden = disabled.opacity(0.45);
        assert_eq!(overridden.style().opacity, Some(0.45));
    }
}
