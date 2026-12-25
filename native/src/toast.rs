//! Every toast is pushed here, to line its icon up with its first line.

use gpui::{App, Pixels, Styled as _, Window, px};
use gpui_component::{ActiveTheme as _, WindowExt as _, notification::Notification};

/// Where gpui-component puts the top of a toast's icon, whatever the padding is.
const ICON_TOP: Pixels = px(18.);
/// A fixed line height, so the centre of the first line is known.
const LINE_HEIGHT: Pixels = px(20.);

pub fn push(window: &mut Window, note: Notification, cx: &mut App) {
    // The icon is as large as the theme's font size. This padding makes the first line's centre
    // (padding + half a line) meet the icon's (its top + half the icon).
    let padding = ICON_TOP + (cx.theme().font_size - LINE_HEIGHT) / 2.;
    window.push_notification(note.line_height(LINE_HEIGHT).py(padding), cx);
}
