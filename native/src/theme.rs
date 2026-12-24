//! Baton's colour tokens (`src/styles.css`) applied to the gpui-component theme.

use gpui::{App, Hsla, Rgba, Window, px, rgb, rgba};
use gpui_component::{ActiveTheme as _, Theme};

/// The tokens as they are in the CSS; `apply` maps the ones gpui-component has a name for.
#[derive(Clone, Copy)]
pub struct Tokens {
    pub bg: Rgba,
    pub sidebar: Rgba,
    pub surface: Rgba,
    pub surface_2: Rgba,
    pub surface_3: Rgba,
    pub hover: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub text_2: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub accent_soft: Rgba,
    pub accent_hover: Rgba,
    pub on_accent: Rgba,
    pub brand: Rgba,
    pub selection: Rgba,
    pub danger: Rgba,
    pub ok: Rgba,
    pub warn: Rgba,
    pub code_bg: Rgba,
}

/// The tokens of the theme in use.
pub fn tokens(cx: &App) -> Tokens {
    if cx.theme().is_dark() { dark() } else { light() }
}

fn light() -> Tokens {
    Tokens {
        bg: rgb(0xffffff),
        sidebar: rgb(0xf6f6f5),
        surface: rgb(0xffffff),
        surface_2: rgb(0xf1f1f0),
        surface_3: rgb(0xe9e9e7),
        hover: rgba(0x0000000d),
        border: rgb(0xe4e4e2),
        text: rgb(0x1d1d1f),
        text_2: rgb(0x3c3c40),
        muted: rgb(0x86868b),
        accent: rgb(0x2f6fed),
        accent_soft: rgba(0x2f6fed1a),
        accent_hover: rgb(0x2962d1),
        on_accent: rgb(0xffffff),
        brand: rgb(0x5a48d0),
        selection: rgba(0x2f6fed33),
        danger: rgb(0xd93f3a),
        ok: rgb(0x2e9b5a),
        warn: rgb(0xc98a12),
        code_bg: rgb(0xf4f4f3),
    }
}

fn dark() -> Tokens {
    Tokens {
        bg: rgb(0x1a1a1a),
        sidebar: rgb(0x232323),
        surface: rgb(0x262626),
        surface_2: rgb(0x2c2c2c),
        surface_3: rgb(0x363636),
        hover: rgba(0xffffff0f),
        border: rgb(0x333333),
        text: rgb(0xececec),
        text_2: rgb(0xcfcfcf),
        muted: rgb(0x8e8e8e),
        accent: rgb(0x4f8cff),
        accent_soft: rgba(0x4f8cff24),
        accent_hover: rgb(0x467be0),
        on_accent: rgb(0xffffff),
        brand: rgb(0x8f80f5),
        selection: rgba(0x4f8cff44),
        danger: rgb(0xf0625d),
        ok: rgb(0x4cc27f),
        warn: rgb(0xe0a83a),
        code_bg: rgb(0x212121),
    }
}

/// What a terminal is drawn with; `theme()` of the Tauri app's `TerminalView.tsx`.
#[derive(Clone, PartialEq)]
pub struct TerminalColours {
    pub foreground: Rgba,
    pub background: Rgba,
    pub selection: Rgba,
    /// 0–7 normal, 8–15 bright.
    pub ansi: [Rgba; 16],
}

pub fn terminal_colours(cx: &App) -> TerminalColours {
    if cx.theme().is_dark() { terminal(&dark(), true) } else { terminal(&light(), false) }
}

fn terminal(t: &Tokens, dark: bool) -> TerminalColours {
    let cyan = rgb(if dark { 0x4cc2c9 } else { 0x1b8a9b });
    // Black and white must stay readable on either background.
    let (black, white, bright_white) = if dark { (t.surface_3, t.text_2, t.text) } else { (t.text, t.muted, t.text_2) };
    TerminalColours {
        foreground: t.text,
        background: t.bg,
        selection: Rgba { a: if dark { 0x59 as f32 / 255. } else { 0x40 as f32 / 255. }, ..t.accent },
        ansi: [
            black, t.danger, t.ok, t.warn, t.accent, t.brand, cyan, white, //
            t.muted, t.danger, t.ok, t.warn, t.accent, t.brand, cyan, bright_white,
        ],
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
        theme.primary = c(t.accent);
        theme.primary_hover = c(t.accent_hover);
        theme.primary_active = c(t.accent_hover);
        theme.primary_foreground = c(t.on_accent);
        theme.button_primary = c(t.accent);
        theme.button_primary_hover = c(t.accent_hover);
        theme.button_primary_active = c(t.accent_hover);
        theme.button_primary_foreground = c(t.on_accent);
        theme.table_head = c(t.surface_2);
        theme.table_head_foreground = c(t.text_2);
        // The gutter paints this colour from the syntax theme rather than from the UI theme.
        std::sync::Arc::make_mut(&mut theme.highlight_theme).style.editor_background = Some(c(t.bg));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_colours_match_the_tauri_app() {
        let hex = |colours: TerminalColours| colours.ansi.map(|c| u32::from(c) >> 8);
        assert_eq!(
            hex(terminal(&dark(), true)),
            [
                0x363636, 0xf0625d, 0x4cc27f, 0xe0a83a, 0x4f8cff, 0x8f80f5, 0x4cc2c9, 0xcfcfcf, //
                0x8e8e8e, 0xf0625d, 0x4cc27f, 0xe0a83a, 0x4f8cff, 0x8f80f5, 0x4cc2c9, 0xececec,
            ]
        );
        assert_eq!(
            hex(terminal(&light(), false)),
            [
                0x1d1d1f, 0xd93f3a, 0x2e9b5a, 0xc98a12, 0x2f6fed, 0x5a48d0, 0x1b8a9b, 0x86868b, //
                0x86868b, 0xd93f3a, 0x2e9b5a, 0xc98a12, 0x2f6fed, 0x5a48d0, 0x1b8a9b, 0x3c3c40,
            ]
        );
    }
}
