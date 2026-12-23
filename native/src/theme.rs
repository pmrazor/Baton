//! Baton's colour tokens (`src/styles.css`) applied to the gpui-component theme.

use gpui::{App, Hsla, Rgba, Window, px, rgb, rgba};
use gpui_component::Theme;

struct Tokens {
    bg: Rgba,
    sidebar: Rgba,
    surface: Rgba,
    surface_2: Rgba,
    hover: Rgba,
    border: Rgba,
    text: Rgba,
    muted: Rgba,
    accent: Rgba,
    selection: Rgba,
    danger: Rgba,
    code_bg: Rgba,
}

fn light() -> Tokens {
    Tokens {
        bg: rgb(0xffffff),
        sidebar: rgb(0xf6f6f5),
        surface: rgb(0xffffff),
        surface_2: rgb(0xf1f1f0),
        hover: rgba(0x0000000d),
        border: rgb(0xe4e4e2),
        text: rgb(0x1d1d1f),
        muted: rgb(0x86868b),
        accent: rgb(0x2f6fed),
        selection: rgba(0x2f6fed33),
        danger: rgb(0xd93f3a),
        code_bg: rgb(0xf4f4f3),
    }
}

fn dark() -> Tokens {
    Tokens {
        bg: rgb(0x1a1a1a),
        sidebar: rgb(0x232323),
        surface: rgb(0x262626),
        surface_2: rgb(0x2c2c2c),
        hover: rgba(0xffffff0f),
        border: rgb(0x333333),
        text: rgb(0xececec),
        muted: rgb(0x8e8e8e),
        accent: rgb(0x4f8cff),
        selection: rgba(0x4f8cff44),
        danger: rgb(0xf0625d),
        code_bg: rgb(0x212121),
    }
}

/// Loads the light or dark theme that matches the system, then overrides it with Baton's tokens.
pub fn apply(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    Theme::update(cx, |theme| {
        let t = if theme.is_dark() { dark() } else { light() };
        let c = |color: Rgba| Hsla::from(color);
        // The prototype bundles no fonts (Baton ships Pretendard). This is the closest installed
        // font; the variable system font also makes shaping Korean text about twice as slow.
        if cfg!(target_os = "macos") {
            theme.font_family = "Apple SD Gothic Neo".into();
        }
        theme.font_size = px(14.);
        theme.mono_font_size = px(12.5);
        theme.radius = px(8.);
        theme.background = c(t.bg);
        theme.foreground = c(t.text);
        theme.sidebar = c(t.sidebar);
        theme.popover = c(t.surface);
        theme.secondary = c(t.surface_2);
        theme.muted = c(t.code_bg);
        theme.muted_foreground = c(t.muted);
        theme.accent = c(t.surface_2);
        theme.list_hover = c(t.hover);
        theme.border = c(t.border);
        theme.input = c(t.border);
        theme.link = c(t.accent);
        theme.link_hover = c(t.accent);
        theme.caret = c(t.accent);
        theme.ring = c(t.accent);
        theme.selection = c(t.selection);
        theme.danger = c(t.danger);
        theme.table_head = c(t.surface_2);
        // The gutter paints this colour from the syntax theme rather than from the UI theme.
        std::sync::Arc::make_mut(&mut theme.highlight_theme).style.editor_background = Some(c(t.bg));
    });
}
