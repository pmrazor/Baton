//! Colour themes from extensions (`src/extensions/themes.ts`): which are installed, which one is
//! chosen for light and for dark, and the [`Look`] that comes of it.
//!
//! The choice is the setting `theme`: `{light, dark}`, each `<extension id>:<theme id>` or null. The
//! chosen themes themselves are kept in `themeCache`, so the first frame has them before the
//! installed extensions are read. Which of the two is in use follows the system, unless the setting
//! `appearance` ([`Mode`]) keeps the window light or dark.

use std::{collections::BTreeMap, rc::Rc};

use baton_core::extensions::InstalledExtension;
use gpui::{App, Global, Rgba, SharedString, Task, hsla, rgba};
use serde_json::{Map, Value, json};

use crate::{
    extensions_store::ExtensionsApi,
    prefs::Prefs,
    theme::{self, Look, Tokens},
};

pub const CHOICE: &str = "theme";
pub const MODE: &str = "appearance";
const CACHE: &str = "themeCache";

const COLOUR_KEYS: [&str; 22] = [
    "bg", "sidebar", "surface", "surface-2", "surface-3", "hover", "border", "text", "text-2", "muted", "accent", "accent-soft",
    "on-accent", "brand", "brand-soft", "danger", "danger-soft", "ok", "warn", "add-bg", "del-bg", "code-bg",
];
/// In the order of [`theme::Syntax`].
const SYNTAX_KEYS: [&str; 11] = ["keyword", "string", "comment", "number", "type", "func", "var", "prop", "op", "tag", "heading"];
/// The first 16 are the ANSI colours in their order.
const TERMINAL_KEYS: [&str; 20] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "brightBlack", "brightRed", "brightGreen",
    "brightYellow", "brightBlue", "brightMagenta", "brightCyan", "brightWhite", "background", "foreground", "cursor", "selection",
];

/// Reads a CSS colour, but only a plain one: `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb()` and `hsl()` with
/// commas or spaces and an optional alpha. No names, `var()`, `url()` or anything else.
pub fn parse_colour(text: &str) -> Option<Rgba> {
    let text = text.trim();
    if text.len() > 64 || !text.is_ascii() {
        return None;
    }
    if let Some(digits) = text.strip_prefix('#') {
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        return match digits.len() {
            3 => {
                let [r, g, b] = [value >> 8, value >> 4 & 0xf, value & 0xf].map(|digit| digit * 0x11);
                Some(rgba(r << 24 | g << 16 | b << 8 | 0xff))
            }
            6 => Some(rgba(value << 8 | 0xff)),
            8 => Some(rgba(value)),
            _ => None,
        };
    }
    let text = text.to_ascii_lowercase();
    let (name, rest) = text.split_once('(')?;
    let hue = match name {
        "rgb" | "rgba" => false,
        "hsl" | "hsla" => true,
        _ => return None,
    };
    let mut rest = rest.strip_suffix(')')?.trim();
    let mut parts = [Number::default(); 3];
    for (at, part) in parts.iter_mut().enumerate() {
        if at > 0 {
            rest = separator(rest)?;
        }
        (*part, rest) = number(rest)?;
    }
    let alpha = match rest.trim_start() {
        "" => 1.,
        rest => {
            let (alpha, rest) = number(rest.strip_prefix([',', '/'])?.trim_start())?;
            if !rest.is_empty() || alpha.degrees {
                return None;
            }
            alpha.of(1.)
        }
    };
    let [a, b, c] = parts;
    if b.degrees || c.degrees || (a.degrees && !hue) || (a.percent && hue) {
        return None;
    }
    Some(if hue {
        // Saturation and lightness are percentages with or without the sign.
        hsla((a.value / 360.).rem_euclid(1.), (b.value / 100.).clamp(0., 1.), (c.value / 100.).clamp(0., 1.), alpha).into()
    } else {
        Rgba { r: a.of(255.), g: b.of(255.), b: c.of(255.), a: alpha }
    })
}

#[derive(Clone, Copy, Default)]
struct Number {
    value: f32,
    percent: bool,
    degrees: bool,
}

impl Number {
    /// The share of `full` it stands for, from 0 to 1.
    fn of(self, full: f32) -> f32 {
        (self.value / if self.percent { 100. } else { full }).clamp(0., 1.)
    }
}

/// A number with its unit, and what follows it.
fn number(text: &str) -> Option<(Number, &str)> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let whole = digits.len() - digits.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let fraction = digits[whole..].strip_prefix('.').map_or(0, |rest| {
        1 + rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len()
    });
    if whole == 0 && fraction < 2 {
        return None;
    }
    let (value, rest) = text.split_at(text.len() - digits.len() + whole + fraction);
    let mut number = Number { value: value.parse().ok()?, ..Number::default() };
    let rest = match (rest.strip_prefix("deg"), rest.strip_prefix('%')) {
        (Some(rest), _) => {
            number.degrees = true;
            rest
        }
        (_, Some(rest)) => {
            number.percent = true;
            rest
        }
        _ => rest,
    };
    Some((number, rest))
}

/// Skips the comma or the spaces between two numbers.
fn separator(text: &str) -> Option<&str> {
    let rest = text.trim_start();
    match rest.strip_prefix(',') {
        Some(rest) => Some(rest.trim_start()),
        None => (rest.len() < text.len()).then_some(rest),
    }
}

/// Colours by key, with the text they were read from.
type Colours = BTreeMap<&'static str, (String, Rgba)>;

/// The colours of known keys that can be read; the rest is left out.
fn colours(raw: &Value, known: &[&'static str]) -> Colours {
    let read = |&key: &&'static str| {
        let text = raw.get(key)?.as_str()?;
        Some((key, (text.trim().to_owned(), parse_colour(text)?)))
    };
    known.iter().filter_map(read).collect()
}

/// A theme of an extension.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeData {
    pub id: String,
    pub name: SharedString,
    /// What it is made for; Baton's built-in colours of the same kind fill its gaps.
    pub dark: bool,
    colours: Colours,
    syntax: Colours,
    terminal: Colours,
}

impl ThemeData {
    /// `None` when it isn't a theme; single values that are wrong are only left out.
    pub fn parse(raw: &Value) -> Option<Self> {
        let id = raw["id"].as_str().filter(|id| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })?;
        let dark = match raw["type"].as_str()? {
            "light" => false,
            "dark" => true,
            _ => return None,
        };
        raw["colors"].as_object()?;
        Some(Self {
            id: id.to_owned(),
            name: raw["name"].as_str()?.to_owned().into(),
            dark,
            colours: colours(&raw["colors"], &COLOUR_KEYS),
            syntax: colours(&raw["syntax"], &SYNTAX_KEYS),
            terminal: colours(&raw["terminal"], &TERMINAL_KEYS),
        })
    }

    /// What [`Self::parse`] reads back.
    fn to_json(&self) -> Value {
        let texts = |colours: &Colours| colours.iter().map(|(&key, (text, _))| (key.to_owned(), json!(text))).collect::<Map<_, _>>();
        json!({
            "id": self.id,
            "name": &*self.name,
            "type": if self.dark { "dark" } else { "light" },
            "colors": texts(&self.colours),
            "syntax": texts(&self.syntax),
            "terminal": texts(&self.terminal),
        })
    }

    /// The colours that show what it looks like; `None` where it has none of its own.
    pub fn swatches(&self) -> [Option<Rgba>; 6] {
        let colour = |from: &Colours, key| from.get(key).map(|(_, colour)| *colour);
        let own = ["bg", "surface", "text", "accent"].map(|key| colour(&self.colours, key));
        [own[0], own[1], own[2], own[3], colour(&self.syntax, "keyword"), colour(&self.syntax, "string")]
    }
}

fn slot<'a>(t: &'a mut Tokens, key: &str) -> Option<&'a mut Rgba> {
    Some(match key {
        "bg" => &mut t.bg,
        "sidebar" => &mut t.sidebar,
        "surface" => &mut t.surface,
        "surface-2" => &mut t.surface_2,
        "surface-3" => &mut t.surface_3,
        "hover" => &mut t.hover,
        "border" => &mut t.border,
        "text" => &mut t.text,
        "text-2" => &mut t.text_2,
        "muted" => &mut t.muted,
        "accent" => &mut t.accent,
        "accent-soft" => &mut t.accent_soft,
        "on-accent" => &mut t.on_accent,
        "brand" => &mut t.brand,
        "brand-soft" => &mut t.brand_soft,
        "danger" => &mut t.danger,
        "danger-soft" => &mut t.danger_soft,
        "ok" => &mut t.ok,
        "warn" => &mut t.warn,
        "add-bg" => &mut t.add_bg,
        "del-bg" => &mut t.del_bg,
        "code-bg" => &mut t.code_bg,
        _ => return None,
    })
}

/// The colours to draw with. A theme decides itself whether the window is light or dark, whichever
/// of the two it was chosen for.
fn look(theme: Option<&ThemeData>, dark: bool) -> Look {
    let Some(theme) = theme else { return Look::built_in(dark) };
    let mut look = Look::built_in(theme.dark);
    look.custom = true;
    let tokens = &mut look.tokens;
    for (key, (_, colour)) in &theme.colours {
        if let Some(slot) = slot(tokens, key) {
            *slot = *colour;
        }
    }
    if theme.colours.contains_key("accent") {
        // Not keys of their own: the CSS mixes them from the accent.
        tokens.accent_hover = darker(tokens.accent);
        tokens.selection = Rgba { a: tokens.selection.a, ..tokens.accent };
    }
    look.terminal = theme::terminal(tokens, theme.dark);
    for (key, (_, colour)) in &theme.syntax {
        if let Some(at) = SYNTAX_KEYS.iter().position(|known| known == key) {
            look.syntax[at] = *colour;
        }
    }
    for (&key, (_, colour)) in &theme.terminal {
        let terminal = &mut look.terminal;
        *match key {
            "background" => &mut terminal.background,
            "foreground" => &mut terminal.foreground,
            "cursor" => &mut terminal.cursor,
            "selection" => &mut terminal.selection,
            _ => match TERMINAL_KEYS.iter().position(|&known| known == key).and_then(|at| terminal.ansi.get_mut(at)) {
                Some(ansi) => ansi,
                None => continue,
            },
        } = *colour;
    }
    look
}

/// `color-mix(in srgb, <colour> 88%, black)`.
fn darker(colour: Rgba) -> Rgba {
    let a = colour.a * 0.88 + 0.12;
    let part = |part: f32| part * colour.a * 0.88 / a;
    Rgba { r: part(colour.r), g: part(colour.g), b: part(colour.b), a }
}

/// The appearance that a theme is chosen for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Light,
    Dark,
}

impl Scheme {
    pub fn id(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// Whether the window is kept light or dark, or follows the system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
    #[default]
    System,
}

impl Mode {
    pub const ALL: [Self; 3] = [Self::Light, Self::Dark, Self::System];

    pub fn id(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "라이트",
            Self::Dark => "다크",
            Self::System => "자동(시스템)",
        }
    }
}

pub struct ThemeEntry {
    /// `<extension id>:<theme id>`
    pub key: String,
    /// Who made it and under which licence.
    pub credit: String,
    pub theme: ThemeData,
}

/// The author and the licence of an extension on one line; empty when it names neither.
pub fn credit(author: Option<&str>, license: Option<&str>) -> String {
    [author, license].into_iter().flatten().filter(|text| !text.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// The installed extensions and their themes. `cx.observe_global::<Themes>` tells of new ones and of
/// another choice.
#[derive(Default)]
pub struct Themes {
    /// `None` until the window is there.
    system_dark: Option<bool>,
    /// `None` until they were read.
    installed: Option<Vec<InstalledExtension>>,
    entries: Vec<ThemeEntry>,
    /// Counts the times the list was asked for, and which of those answers is in use, so that an older
    /// one doesn't replace a newer one.
    asked: u64,
    answered: u64,
}

impl Global for Themes {}

pub fn installed(cx: &App) -> &[InstalledExtension] {
    cx.try_global::<Themes>().and_then(|themes| themes.installed.as_deref()).unwrap_or_default()
}

/// The themes of the extensions in use.
pub fn entries(cx: &App) -> &[ThemeEntry] {
    cx.try_global::<Themes>().map(|themes| &themes.entries[..]).unwrap_or_default()
}

/// The theme chosen for that appearance; `None` for Baton's own colours, and while the extension is
/// off or gone.
pub fn chosen(scheme: Scheme, cx: &App) -> Option<&ThemeEntry> {
    let choice = Prefs::get(CHOICE, cx);
    let key = choice[scheme.id()].as_str()?;
    entries(cx).iter().find(|entry| entry.key == key)
}

/// Uses the theme with this key, or Baton's own colours, for that appearance.
pub fn choose(scheme: Scheme, key: Option<&str>, cx: &mut App) {
    let choice = Prefs::get(CHOICE, cx);
    let mut next = json!({ "light": choice["light"].as_str(), "dark": choice["dark"].as_str() });
    next[scheme.id()] = json!(key);
    Prefs::set(CHOICE, next, cx);
    refresh(cx);
}

/// The saved [`Mode`]; [`Mode::System`] when there is none.
pub fn mode(cx: &App) -> Mode {
    let saved = Prefs::get(MODE, cx);
    Mode::ALL.into_iter().find(|mode| saved.as_str() == Some(mode.id())).unwrap_or_default()
}

/// Saves and immediately applies another [`Mode`].
pub fn set_mode(mode: Mode, cx: &mut App) {
    Prefs::set(MODE, json!(mode.id()), cx);
    refresh(cx);
}

/// Takes note of the appearance of the system, which [`Mode::System`] follows.
pub fn set_system(dark: bool, cx: &mut App) {
    cx.default_global::<Themes>().system_dark = Some(dark);
    refresh(cx);
}

/// Reads the installed extensions and applies what changed.
pub fn reload(api: &Rc<dyn ExtensionsApi>, cx: &mut App) -> Task<Result<(), String>> {
    let themes = cx.default_global::<Themes>();
    themes.asked += 1;
    let asked = themes.asked;
    let list = api.installed();
    cx.spawn(async move |cx| {
        let list = list.await?;
        cx.update(|cx| {
            // Not only the latest one: whoever asked goes on to use what came.
            if asked > cx.global::<Themes>().answered {
                cx.default_global::<Themes>().answered = asked;
                set_installed(list, cx);
            }
        });
        Ok(())
    })
}

fn set_installed(list: Vec<InstalledExtension>, cx: &mut App) {
    let themes = cx.default_global::<Themes>();
    themes.entries = list
        .iter()
        .filter(|extension| extension.enabled)
        .flat_map(|extension| {
            let manifest = &extension.manifest;
            let raw = manifest.contributes.get("themes").and_then(Value::as_array);
            raw.into_iter().flatten().filter_map(ThemeData::parse).map(|theme| ThemeEntry {
                key: format!("{}:{}", manifest.id, theme.id),
                credit: credit(manifest.author.as_deref(), manifest.license.as_deref()),
                theme,
            })
        })
        .collect();
    themes.installed = Some(list);
    refresh(cx);
}

/// The chosen theme as it was when the extensions were last read.
fn cached(scheme: Scheme, cx: &App) -> Option<ThemeData> {
    let (choice, cache) = (Prefs::get(CHOICE, cx), Prefs::get(CACHE, cx));
    let (key, cache) = (choice[scheme.id()].as_str()?, &cache[scheme.id()]);
    (cache["key"].as_str() == Some(key)).then(|| ThemeData::parse(&cache["theme"])).flatten()
}

/// Works out the colours again after something they depend on changed, and announces it.
fn refresh(cx: &mut App) {
    let themes = cx.default_global::<Themes>();
    let (system_dark, read) = (themes.system_dark, themes.installed.is_some());
    if read {
        let mut cache = Map::new();
        for scheme in [Scheme::Light, Scheme::Dark] {
            if let Some(entry) = chosen(scheme, cx) {
                cache.insert(scheme.id().into(), json!({ "key": entry.key, "theme": entry.theme.to_json() }));
            }
        }
        Prefs::set(CACHE, if cache.is_empty() { Value::Null } else { cache.into() }, cx);
    }
    let Some(system_dark) = system_dark else { return };
    let dark = match mode(cx) {
        Mode::Light => false,
        Mode::Dark => true,
        Mode::System => system_dark,
    };
    let scheme = if dark { Scheme::Dark } else { Scheme::Light };
    let look = if read {
        look(chosen(scheme, cx).map(|entry| &entry.theme), dark)
    } else {
        look(cached(scheme, cx).as_ref(), dark)
    };
    theme::show(look, cx);
}

#[cfg(test)]
#[path = "themes_tests.rs"]
pub mod tests;
