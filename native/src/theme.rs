//! Baton's colour tokens (`src/styles.css`) and bundled fonts applied to the gpui-component theme.

use std::borrow::Cow;

use gpui::{App, Global, Hsla, Rems, Rgba, Window, WindowAppearance, px, rems, rgb, rgba, transparent_black};
use gpui_component::{ActiveTheme as _, Theme, ThemeMode, highlighter::SyntaxColors};
use serde_json::{Map, Value, json};

use crate::{prefs::Prefs, themes};

/// The families of the bundled fonts, as named inside the files.
const UI_FONT: &str = "Pretendard";
/// JetBrains Mono with Hangul from D2Coding, made by `scripts/build-mono-font.py`.
pub const MONO_FONT: &str = "Baton Mono";

pub const BASE_FONT_SIZE: f32 = 14.;
pub const BASE_MONO_SIZE: f32 = 12.5;
pub const FONT_SIZE_KEY: &str = "fontSize";
pub const FONT_SCALE_SMALL: f32 = 0.92;
pub const FONT_SCALE_MEDIUM: f32 = 1.;
pub const FONT_SCALE_LARGE: f32 = 1.12;

/// User-selectable text size preset, stored under [`FONT_SIZE_KEY`] in [`Prefs`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl FontSize {
    pub const ALL: [Self; 3] = [Self::Small, Self::Medium, Self::Large];

    pub fn factor(self) -> f32 {
        match self {
            Self::Small => FONT_SCALE_SMALL,
            Self::Medium => FONT_SCALE_MEDIUM,
            Self::Large => FONT_SCALE_LARGE,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "소",
            Self::Medium => "중",
            Self::Large => "대",
        }
    }

    pub fn from_pref(value: &Value) -> Self {
        match value.as_str() {
            Some("small") => Self::Small,
            Some("large") => Self::Large,
            _ => Self::Medium,
        }
    }
}

/// Converts a base pixel text size (designed at 14 px rem) into rems so every text scales with [`FontSize`].
pub fn text(size: f32) -> Rems {
    rems(size / BASE_FONT_SIZE)
}

pub fn font_size(cx: &App) -> FontSize {
    FontSize::from_pref(&Prefs::get(FONT_SIZE_KEY, cx))
}

pub fn font_scale(cx: &App) -> f32 {
    font_size(cx).factor()
}

/// Applies the saved [`FontSize`] to the component theme and refreshes every window.
pub fn apply_font_size(cx: &mut App) {
    let scale = font_scale(cx);
    Theme::update(cx, |theme| {
        theme.font_size = px(BASE_FONT_SIZE * scale);
        theme.mono_font_size = px(BASE_MONO_SIZE * scale);
    });
}

/// Saves and immediately applies a new [`FontSize`] preset.
pub fn set_font_size(size: FontSize, cx: &mut App) {
    Prefs::set(FONT_SIZE_KEY, json!(size.id()), cx);
    apply_font_size(cx);
}

/// Static faces only: shaping a variable font is much slower. There is no italic mono face; text
/// that asks for one gets an upright face (or one the system slants).
const FONTS: [&[u8]; 6] = [
    include_bytes!("../assets/fonts/Pretendard-Regular.otf"),
    include_bytes!("../assets/fonts/Pretendard-Medium.otf"),
    include_bytes!("../assets/fonts/Pretendard-SemiBold.otf"),
    include_bytes!("../assets/fonts/Pretendard-Bold.otf"),
    include_bytes!("../assets/fonts/BatonMono-Regular.ttf"),
    include_bytes!("../assets/fonts/BatonMono-Bold.ttf"),
];

/// Makes the bundled fonts available, ahead of installed ones of the same name. Call before the
/// first window opens. Characters they lack (emoji, ideographs) come from the system's fonts.
pub fn register_fonts(cx: &App) {
    if let Err(error) = cx.text_system().add_fonts(FONTS.map(Cow::Borrowed).into()) {
        // The system's fonts are used instead.
        eprintln!("글꼴을 불러올 수 없어요: {error:#}");
    }
}

/// macOS thickens glyphs unless an app's preferences say otherwise; the desktop app draws text with
/// `-webkit-font-smoothing: antialiased`, which doesn't. GPUI reads `AppleFontSmoothing` from our own
/// preference domain once, at the first glyph, so call this before any window opens.
#[cfg(target_os = "macos")]
pub fn antialias_text() {
    use std::ffi::{c_char, c_void};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFPreferencesCurrentApplication: *const c_void;
        fn CFStringCreateWithCString(allocator: *const c_void, text: *const c_char, encoding: u32) -> *const c_void;
        fn CFNumberCreate(allocator: *const c_void, kind: isize, value: *const c_void) -> *const c_void;
        fn CFPreferencesSetAppValue(key: *const c_void, value: *const c_void, application: *const c_void);
        fn CFRelease(object: *const c_void);
    }
    const UTF8: u32 = 0x0800_0100;
    const SINT32: isize = 3;

    let off: i32 = 0;
    // SAFETY: the arguments are a NUL-terminated string, a 32-bit integer of the declared kind and
    // the system's constant; both objects made here are released after the call that copies them.
    unsafe {
        let key = CFStringCreateWithCString(std::ptr::null(), c"AppleFontSmoothing".as_ptr(), UTF8);
        let value = CFNumberCreate(std::ptr::null(), SINT32, (&raw const off).cast());
        if !key.is_null() && !value.is_null() {
            CFPreferencesSetAppValue(key, value, kCFPreferencesCurrentApplication);
        }
        for object in [key, value].into_iter().filter(|object| !object.is_null()) {
            CFRelease(object);
        }
    }
}

/// The tokens as they are in the CSS; `show` maps the ones gpui-component has a name for.
#[derive(Clone, Copy, PartialEq)]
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
    /// `.search-preview mark`: behind the text a search found.
    pub search_match: Rgba,
    pub danger: Rgba,
    pub danger_soft: Rgba,
    pub ok: Rgba,
    pub warn: Rgba,
    pub code_bg: Rgba,
    pub add_bg: Rgba,
    pub del_bg: Rgba,
    pub brand_soft: Rgba,
    /// Avatars of the agents that have a colour of their own.
    pub agent_claude: Rgba,
    pub agent_dsh: Rgba,
    /// Lines of the commit graph after the first, which has the accent (`--git-lane-1` to `-7`).
    /// Material Design colours: orange, green, purple, red, cyan, lime, pink; 600-800 in light, 300 in dark.
    pub git_lanes: [Rgba; 7],
}

/// The colours of code: keyword, string, comment, number, type, function, variable, property, operator,
/// tag and heading (`--cm-*` in `code.css`).
pub type Syntax = [Rgba; 11];

/// All colours in use, worked out once when the theme or the system's appearance changes.
#[derive(Clone, PartialEq)]
pub struct Look {
    pub dark: bool,
    /// Not Baton's own colours.
    pub custom: bool,
    pub tokens: Tokens,
    pub syntax: Syntax,
    pub terminal: TerminalColours,
}

impl Global for Look {}

impl Look {
    pub fn built_in(dark: bool) -> Self {
        let tokens = if dark { self::dark() } else { light() };
        let syntax = if dark { DARK_SYNTAX } else { LIGHT_SYNTAX };
        Self { dark, custom: false, tokens, syntax: syntax.map(rgb), terminal: terminal(&tokens, dark) }
    }
}

const LIGHT_SYNTAX: [u32; 11] =
    [0x8b3cd0, 0x1e7e46, 0x86868b, 0xb35c00, 0x146c94, 0x2558c9, 0x1d1d1f, 0x0f6e6e, 0x5a5a60, 0xc43c35, 0x2558c9];
const DARK_SYNTAX: [u32; 11] =
    [0xc594f5, 0x7fd49a, 0x8e8e8e, 0xe8a762, 0x6cc5e8, 0x7baaf7, 0xececec, 0x66d1c6, 0xb0b0b5, 0xf0837d, 0x7baaf7];

/// The names gpui-component's grammars give to what each colour of [`Syntax`] is for. A name with a dot
/// that isn't here takes the colour of the part before it.
const CAPTURES: [&[&str]; 11] = [
    &["keyword", "preproc", "variable.special"],
    &["string", "string.escape", "string.regex", "string.special", "string.special.symbol", "text.literal"],
    &["comment"],
    &["number", "boolean", "constant"],
    &["type", "constructor", "enum", "variant"],
    &["function"],
    &["variable", "embedded", "label", "primary", "text.code.span"],
    &["property", "attribute"],
    &["operator", "punctuation"],
    &["tag"],
    &["title"],
];

fn syntax_colours(syntax: &Syntax) -> SyntaxColors {
    let mut styles = Map::new();
    for (names, colour) in CAPTURES.iter().zip(syntax) {
        for &name in *names {
            styles.insert(name.into(), json!({ "color": colour }));
        }
    }
    styles["title"]["font_weight"] = json!(600);
    styles.insert("emphasis".into(), json!({ "font_style": "italic" }));
    styles.insert("emphasis.strong".into(), json!({ "font_weight": 700 }));
    // The style's fields are private, but it can be read from what a theme file has.
    serde_json::from_value(styles.into()).unwrap_or_default()
}

/// The tokens of the theme in use. Called by every view that draws, so it only copies.
pub fn tokens(cx: &App) -> Tokens {
    match cx.try_global::<Look>() {
        Some(look) => look.tokens,
        // Tests that don't open the real window.
        None if cx.theme().is_dark() => dark(),
        None => light(),
    }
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
        search_match: rgba(0xfbc02d52),
        danger: rgb(0xd93f3a),
        danger_soft: rgba(0xd93f3a1a),
        ok: rgb(0x2e9b5a),
        warn: rgb(0xc98a12),
        code_bg: rgb(0xf4f4f3),
        add_bg: rgba(0x2e9b5a1f),
        del_bg: rgba(0xd93f3a1f),
        brand_soft: rgba(0x5a48d01c),
        agent_claude: rgb(0xc4693f),
        agent_dsh: rgb(0x4d6bfe),
        git_lanes: [0xef6c00, 0x388e3c, 0x8e24aa, 0xe53935, 0x0097a7, 0x9e9d24, 0xd81b60].map(rgb),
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
        search_match: rgba(0xfbc02d52),
        danger: rgb(0xf0625d),
        danger_soft: rgba(0xf0625d24),
        ok: rgb(0x4cc27f),
        warn: rgb(0xe0a83a),
        code_bg: rgb(0x212121),
        add_bg: rgba(0x4cc27f24),
        del_bg: rgba(0xf0625d24),
        brand_soft: rgba(0x8f80f526),
        agent_claude: rgb(0xc4693f),
        agent_dsh: rgb(0x4d6bfe),
        git_lanes: [0xffb74d, 0x81c784, 0xba68c8, 0xe57373, 0x4dd0e1, 0xdce775, 0xf06292].map(rgb),
    }
}

/// What a terminal is drawn with; `theme()` of the Tauri app's `TerminalView.tsx`.
#[derive(Clone, PartialEq)]
pub struct TerminalColours {
    pub foreground: Rgba,
    pub background: Rgba,
    pub cursor: Rgba,
    pub selection: Rgba,
    /// 0–7 normal, 8–15 bright.
    pub ansi: [Rgba; 16],
}

pub fn terminal_colours(cx: &App) -> TerminalColours {
    match cx.try_global::<Look>() {
        Some(look) => look.terminal.clone(),
        None => Look::built_in(cx.theme().is_dark()).terminal,
    }
}

/// The colours a terminal has unless the theme brings its own.
pub fn terminal(t: &Tokens, dark: bool) -> TerminalColours {
    let cyan = rgb(if dark { 0x4cc2c9 } else { 0x1b8a9b });
    // Black and white must stay readable on either background.
    let (black, white, bright_white) = if dark { (t.surface_3, t.text_2, t.text) } else { (t.text, t.muted, t.text_2) };
    TerminalColours {
        foreground: t.text,
        background: t.bg,
        cursor: t.text,
        selection: Rgba { a: if dark { 0x59 as f32 / 255. } else { 0x40 as f32 / 255. }, ..t.accent },
        ansi: [
            black, t.danger, t.ok, t.warn, t.accent, t.brand, cyan, white, //
            t.muted, t.danger, t.ok, t.warn, t.accent, t.brand, cyan, bright_white,
        ],
    }
}

/// Takes note of the system's appearance and draws with the colours that belong to it, or to the
/// appearance the user keeps the window at: Baton's, or the theme chosen for it.
pub fn apply(window: &mut Window, cx: &mut App) {
    let dark = matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark);
    themes::set_system(dark, cx);
}

/// Draws everything with these colours: ours directly, gpui-component's parts through its theme.
pub fn show(look: Look, cx: &mut App) {
    if cx.try_global::<Look>() == Some(&look) {
        return;
    }
    let (t, custom, syntax) = (look.tokens, look.custom, syntax_colours(&look.syntax));
    let mode = if look.dark { ThemeMode::Dark } else { ThemeMode::Light };
    let scale = font_scale(cx);
    cx.set_global(look);
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        let c = |color: Rgba| Hsla::from(color);
        theme.font_family = UI_FONT.into();
        theme.mono_font_family = MONO_FONT.into();
        theme.font_size = px(BASE_FONT_SIZE * scale);
        theme.mono_font_size = px(BASE_MONO_SIZE * scale);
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
        // The desktop app's markdown tables don't light up under the pointer.
        theme.table_hover = transparent_black();
        if custom {
            let ui = &mut theme.colors;
            // What Baton's own colours leave at gpui-component's greys, which don't suit a coloured ui.
            for text in [
                &mut ui.popover_foreground, &mut ui.sidebar_foreground, &mut ui.accent_foreground,
                &mut ui.secondary_foreground, &mut ui.button_foreground, &mut ui.button_secondary_foreground,
                &mut ui.group_box_foreground, &mut ui.tab_foreground, &mut ui.tab_active_foreground,
            ] {
                *text = c(t.text);
            }
            ui.button = c(t.surface);
            ui.button_hover = c(t.surface_2);
            ui.button_active = c(t.surface_3);
            ui.button_secondary = c(t.surface_2);
            for raised in [
                &mut ui.secondary_hover, &mut ui.secondary_active, &mut ui.button_secondary_hover,
                &mut ui.button_secondary_active, &mut ui.switch, &mut ui.skeleton,
            ] {
                *raised = c(t.surface_3);
            }
            ui.group_box = c(t.surface_2);
            ui.list = c(t.bg);
            ui.list_active = c(t.accent_soft);
            ui.list_active_border = c(t.accent);
            ui.table_row_border = c(t.border);
            ui.drag_border = c(t.accent);
            ui.drop_target = c(t.accent_soft);
            ui.progress_bar = c(t.accent);
            ui.scrollbar_thumb = Hsla { a: 0.5, ..c(t.muted) };
            ui.scrollbar_thumb_hover = c(t.muted);
        }
        let style = &mut std::sync::Arc::make_mut(&mut theme.highlight_theme).style;
        style.syntax = syntax;
        // The gutter paints these from the syntax theme rather than from the UI theme.
        style.editor_background = Some(c(t.bg));
        style.editor_foreground = Some(c(t.text));
        style.editor_active_line = Some(c(t.hover));
        style.editor_line_number = Some(c(t.muted));
        style.editor_active_line_number = Some(c(t.text_2));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, Empty, TestAppContext};
    use std::prelude::v1::test;

    /// The few things a test needs to read from a TrueType or OpenType file.
    struct Sfnt<'a>(&'a [u8]);

    impl<'a> Sfnt<'a> {
        fn u16(&self, at: usize) -> u16 {
            u16::from_be_bytes([self.0[at], self.0[at + 1]])
        }

        fn u32(&self, at: usize) -> u32 {
            u32::from(self.u16(at)) << 16 | u32::from(self.u16(at + 2))
        }

        fn table(&self, tag: &str) -> usize {
            let record = (0..usize::from(self.u16(4))).map(|i| 12 + 16 * i).find(|&at| &self.0[at..at + 4] == tag.as_bytes());
            self.u32(record.unwrap_or_else(|| panic!("no {tag} table")) + 8) as usize
        }

        /// A Windows English entry of the name table.
        fn name(&self, id: u16) -> Option<String> {
            let table = self.table("name");
            let strings = table + usize::from(self.u16(table + 4));
            let mut records = (0..usize::from(self.u16(table + 2))).map(|i| table + 6 + 12 * i);
            let at = records.find(|&at| [0, 4, 6].map(|field| self.u16(at + field)) == [3, 0x409, id])?;
            let (length, start) = (usize::from(self.u16(at + 8)), strings + usize::from(self.u16(at + 10)));
            let units: Vec<u16> = (0..length / 2).map(|i| self.u16(start + 2 * i)).collect();
            Some(String::from_utf16_lossy(&units))
        }

        /// The family that systems group the faces by.
        fn family(&self) -> String {
            self.name(16).or_else(|| self.name(1)).expect("a family name")
        }

        fn weight(&self) -> u16 {
            self.u16(self.table("OS/2") + 4)
        }

        fn glyph(&self, c: char) -> u16 {
            let (cmap, code) = (self.table("cmap"), c as u16);
            let mut subtables = (0..usize::from(self.u16(cmap + 2))).map(|i| cmap + self.u32(cmap + 8 + 8 * i) as usize);
            let at = subtables.find(|&at| self.u16(at) == 4).expect("a cmap of format 4");
            let segments = usize::from(self.u16(at + 6)) / 2;
            let (ends, starts) = (at + 14, at + 16 + 2 * segments);
            let (deltas, offsets) = (starts + 2 * segments, starts + 4 * segments);
            let Some(i) = (0..segments).find(|i| self.u16(ends + 2 * i) >= code) else { return 0 };
            let (start, delta, offset) = (self.u16(starts + 2 * i), self.u16(deltas + 2 * i), self.u16(offsets + 2 * i));
            match offset {
                _ if code < start => 0,
                0 => code.wrapping_add(delta),
                _ => match self.u16(offsets + 2 * i + usize::from(offset) + 2 * usize::from(code - start)) {
                    0 => 0,
                    glyph => glyph.wrapping_add(delta),
                },
            }
        }

        fn advance(&self, c: char) -> u16 {
            let glyph = self.glyph(c);
            assert_ne!(glyph, 0, "no glyph for {c}");
            let count = self.u16(self.table("hhea") + 34);
            self.u16(self.table("hmtx") + 4 * usize::from(glyph.min(count - 1)))
        }
    }

    #[test]
    fn bundled_fonts_have_the_families_and_weights_asked_for() {
        let faces = FONTS.map(|bytes| {
            assert!(!bytes.is_empty());
            (Sfnt(bytes).family(), Sfnt(bytes).weight())
        });
        let expected = [(UI_FONT, 400), (UI_FONT, 500), (UI_FONT, 600), (UI_FONT, 700), (MONO_FONT, 400), (MONO_FONT, 700)];
        assert_eq!(faces, expected.map(|(family, weight)| (family.to_owned(), weight)));
    }

    /// Hangul comes from the same file and fits into the two cells a terminal gives it.
    #[test]
    fn the_mono_font_has_hangul() {
        for mono in [Sfnt(FONTS[4]), Sfnt(FONTS[5])] {
            let cell = mono.advance('0');
            assert!(['M', 'i', ' ', '~'].into_iter().all(|c| mono.advance(c) == cell));
            assert!(['가', '한', '힣', 'ㄱ', 'ㅎ', '漢'].into_iter().all(|c| (cell + 1..=2 * cell).contains(&mono.advance(c))));
        }
    }

    #[gpui::test]
    fn the_theme_uses_the_bundled_fonts(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            register_fonts(cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            apply(window, cx);
            gpui_component::Root::new(cx.new(|_| Empty), window, cx)
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(cx.theme().font_family, UI_FONT);
            assert_eq!(cx.theme().mono_font_family, MONO_FONT);
        });
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn antialias_text_disables_apple_font_smoothing() {
        use std::ffi::{c_char, c_void};

        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            static kCFPreferencesCurrentApplication: *const c_void;
            fn CFStringCreateWithCString(allocator: *const c_void, text: *const c_char, encoding: u32) -> *const c_void;
            fn CFPreferencesCopyAppValue(key: *const c_void, application: *const c_void) -> *const c_void;
            fn CFNumberGetValue(number: *const c_void, kind: isize, value: *mut c_void) -> bool;
            fn CFRelease(object: *const c_void);
        }
        const UTF8: u32 = 0x0800_0100;
        const SINT32: isize = 3;

        antialias_text();
        let mut got: i32 = -1;
        // SAFETY: key is a NUL-terminated UTF-8 string; `got` matches SINT32; non-null CF objects are released.
        unsafe {
            let key = CFStringCreateWithCString(std::ptr::null(), c"AppleFontSmoothing".as_ptr(), UTF8);
            assert!(!key.is_null());
            let value = CFPreferencesCopyAppValue(key, kCFPreferencesCurrentApplication);
            assert!(!value.is_null());
            assert!(CFNumberGetValue(value, SINT32, (&raw mut got).cast()));
            CFRelease(value);
            CFRelease(key);
        }
        assert_eq!(got, 0);
    }

    /// A name gpui-component doesn't know would be dropped without a word.
    #[test]
    fn code_has_the_colours_of_the_tauri_app() {
        let look = Look::built_in(true);
        let colours = syntax_colours(&look.syntax);
        for (names, colour) in CAPTURES.iter().zip(look.syntax) {
            for name in *names {
                let style = colours.style(name).unwrap_or_else(|| panic!("{name} has no style"));
                assert_eq!(style.color, Some(colour.into()), "{name}");
            }
        }
        assert_eq!(colours.style("punctuation.bracket").unwrap().color, Some(rgb(0xb0b0b5).into()));
    }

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

    #[gpui::test]
    fn font_size_pref_loads_saves_and_defaults_invalid(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("baton-font-pref-{}", std::process::id()));
        let path = folder.join("prefs.json");
        cx.update(|cx| {
            gpui_component::init(cx);
            Prefs::load(path.clone(), cx);
            assert_eq!(font_size(cx), FontSize::Medium);
            for invalid in [json!("huge"), json!(42), Value::Null, json!({})] {
                assert_eq!(FontSize::from_pref(&invalid), FontSize::Medium);
            }
            set_font_size(FontSize::Large, cx);
            assert_eq!(Prefs::get(FONT_SIZE_KEY, cx), json!("large"));
            assert_eq!(cx.theme().font_size, px(BASE_FONT_SIZE * FONT_SCALE_LARGE));
            assert_eq!(cx.theme().mono_font_size, px(BASE_MONO_SIZE * FONT_SCALE_LARGE));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            Prefs::load(path, cx);
            assert_eq!(font_size(cx), FontSize::Large);
            set_font_size(FontSize::Small, cx);
            assert_eq!(Prefs::get(FONT_SIZE_KEY, cx), json!("small"));
            assert_eq!(cx.theme().font_size, px(BASE_FONT_SIZE * FONT_SCALE_SMALL));
            assert_eq!(cx.theme().mono_font_size, px(BASE_MONO_SIZE * FONT_SCALE_SMALL));
            set_font_size(FontSize::Medium, cx);
            assert_eq!(Prefs::get(FONT_SIZE_KEY, cx), json!("medium"));
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn medium_matches_original_sizes() {
        assert_eq!(FontSize::Medium.factor(), 1.);
        assert_eq!(BASE_FONT_SIZE, 14.);
        assert_eq!(BASE_MONO_SIZE, 12.5);
        assert_eq!(crate::terminal_paint::font_size(1.), px(13.));
        for size in [10.5, 11., 11.5, 12., 12.5, 13., 13.5, 14., 14.5, 15., 19.375, 24.] {
            assert!((text(size).to_pixels(px(14.)) - px(size)).abs() < px(1e-4), "size {size}");
        }
    }
}
