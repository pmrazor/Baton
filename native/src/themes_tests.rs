//! Themes against the ones of the repository's own registry.

use std::prelude::v1::test;

use baton_core::extensions::ExtensionManifest;
use gpui::{AppContext as _, Empty, TestAppContext, VisualTestContext, rgb};
use gpui_component::ActiveTheme as _;

use super::*;
use crate::theme::{terminal_colours, tokens};

/// An extension of the registry as if it were installed.
pub fn extension(id: &str) -> InstalledExtension {
    let path = format!("{}/../extensions/{id}/extension.json", env!("CARGO_MANIFEST_DIR"));
    let manifest: ExtensionManifest = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    InstalledExtension { manifest, enabled: true, installed_at: 1, source: String::new() }
}

fn theme(extension_id: &str, at: usize) -> ThemeData {
    ThemeData::parse(&extension(extension_id).manifest.contributes["themes"][at]).unwrap()
}

/// A colour as the text it would have in the CSS, so that rounding doesn't matter.
fn hex(colour: Rgba) -> String {
    serde_json::to_value(colour).unwrap().as_str().unwrap().trim_start_matches('#').to_owned()
}

/// A window on a light system.
fn window(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        theme::apply(window, cx);
        gpui_component::Root::new(cx.new(|_| Empty), window, cx)
    });
    cx
}

fn background(cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| hex(tokens(cx).bg))
}

#[test]
fn plain_colours_are_read() {
    for (text, expected) in [
        ("#fff", "ffffffff"),
        ("#1D1d1f", "1d1d1fff"),
        (" #1d1d1f80 ", "1d1d1f80"),
        ("rgb(1 2 3)", "010203ff"),
        ("rgb(1, 2, 3)", "010203ff"),
        ("RGB( 1 ,2,3 )", "010203ff"),
        ("rgba(0,0,0,0.5)", "00000080"),
        ("rgb(0 0 0 / 5%)", "0000000d"),
        ("rgb(100% 0% 50%)", "ff0080ff"),
        ("rgb(300 -5 0)", "ff0000ff"),
        ("hsl(210, 50%, 40%)", "336699ff"),
        ("hsla(210 50% 40% / .5)", "33669980"),
        ("hsl(-150deg 50% 40%)", "336699ff"),
    ] {
        assert_eq!(parse_colour(text).map(hex).as_deref(), Some(expected), "{text}");
    }
}

#[test]
fn anything_else_is_not_a_colour() {
    for text in [
        "", "#", "red", "#ffff", "#fffff", "#ggg", "#+ff", "#fff; color: red", "#fff}", "url(x)", "var(--bg)", "rgb(url(a))",
        "rgb(0 0 0); x", "rgb(0 0 0", "rgb(0 0)", "rgb(0 0 0 0)", "rgb(0 0 0 / )", "rgb(0 0 0 / 1 1)", "rgb(1deg 0 0)", "rgb(. 0 0)",
        "rgb(1e3 0 0)", "rgb(nan 0 0)", "hsl(10% 0% 0%)", "rgb(000", "calc(1)", "빨강", "color(srgb 1 0 0)",
    ] {
        assert_eq!(parse_colour(text), None, "{text}");
    }
    assert_eq!(parse_colour(&format!("rgb(0 0 {}0)", " ".repeat(64))), None, "too long");
}

#[test]
fn every_theme_of_the_registry_is_complete() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../extensions");
    let names = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut count = 0;
    for name in names.filter(|name| name.starts_with("theme-")) {
        for raw in extension(&name).manifest.contributes["themes"].as_array().unwrap() {
            let theme = ThemeData::parse(raw).unwrap_or_else(|| panic!("{name}"));
            assert_eq!((theme.colours.len(), theme.syntax.len(), theme.terminal.len()), (22, 11, 20), "{name}");
            assert_eq!(ThemeData::parse(&theme.to_json()), Some(theme), "{name} survives the cache");
            count += 1;
        }
    }
    assert!(count >= 13);
}

#[test]
fn a_theme_sets_every_colour() {
    let look = look(Some(&theme("theme-nord", 0)), false);
    assert!(look.dark, "the theme decides");
    let t = look.tokens;
    assert_eq!([t.bg, t.surface_2, t.on_accent, t.code_bg].map(hex), ["2e3440ff", "434c5eff", "2e3440ff", "292f3aff"]);
    assert_eq!(hex(t.hover), "d8dee90f");
    // 88% of #88c0d0, and the accent as thin as Baton's own selection.
    assert_eq!([t.accent_hover, t.selection].map(hex), ["78a9b7ff", "88c0d044"]);
    assert_eq!([look.syntax[0], look.syntax[10]].map(hex), ["81a1c1ff", "88c0d0ff"]);
    let terminal = look.terminal;
    let own = [terminal.background, terminal.foreground, terminal.cursor, terminal.selection, terminal.ansi[0], terminal.ansi[15]];
    assert_eq!(own.map(hex), ["2e3440ff", "d8dee9ff", "d8dee9ff", "4c566aff", "3b4252ff", "eceff4ff"]);
}

#[test]
fn gaps_and_unsafe_values_get_the_built_in_colours() {
    let raw = json!({
        "id": "t", "name": "T", "type": "light",
        "colors": { "bg": "#000", "text": "url(x)", "danger": 5, "ok": "#0f0", "bogus": "#fff" },
        "syntax": { "keyword": "#f0f", "string": "var(--x)", "nope": "#fff" },
        "terminal": { "blue": "#00f", "red": "red" },
    });
    let theme = ThemeData::parse(&raw).unwrap();
    let (own, built_in) = (look(Some(&theme), true), Look::built_in(false));
    assert!(!own.dark);
    assert_eq!([own.tokens.bg, own.tokens.ok].map(hex), ["000000ff", "00ff00ff"]);
    assert!(own.tokens.text == built_in.tokens.text && own.tokens.danger == built_in.tokens.danger);
    assert!(own.tokens.accent_hover == built_in.tokens.accent_hover && own.tokens.selection == built_in.tokens.selection);
    assert_eq!(hex(own.syntax[0]), "ff00ffff");
    assert_eq!(own.syntax[1..], built_in.syntax[1..]);
    // The terminal follows the theme's other colours where it has none for it.
    assert_eq!([own.terminal.background, own.terminal.ansi[2], own.terminal.ansi[4]].map(hex), ["000000ff", "00ff00ff", "0000ffff"]);
    assert!(own.terminal.ansi[1] == built_in.tokens.danger);

    for wrong in [
        json!({ "id": "A!", "name": "A", "type": "dark", "colors": {} }),
        json!({ "id": "a", "name": "A", "type": "x", "colors": {} }),
        json!({ "id": "a", "name": "A", "type": "dark" }),
        json!({ "id": "a", "type": "dark", "colors": {} }),
        json!("a"),
    ] {
        assert!(ThemeData::parse(&wrong).is_none(), "{wrong}");
    }
}

#[test]
fn the_built_in_accent_is_mixed_the_same_way() {
    for dark in [false, true] {
        let t = Look::built_in(dark).tokens;
        assert_eq!(hex(darker(t.accent)), hex(t.accent_hover));
    }
}

#[gpui::test]
fn the_choice_follows_the_system(cx: &mut TestAppContext) {
    let cx = window(cx);
    cx.update(|_, cx| set_installed(vec![extension("theme-catppuccin"), extension("theme-nord")], cx));
    assert_eq!(background(cx), "ffffffff");
    cx.update(|_, cx| {
        choose(Scheme::Light, Some("theme-catppuccin:latte"), cx);
        choose(Scheme::Dark, Some("theme-nord:nord"), cx);
        assert_eq!(chosen(Scheme::Light, cx).unwrap().credit, "Catppuccin · MIT");
    });
    let latte = hex(theme("theme-catppuccin", 0).colours["bg"].1);
    assert_eq!(background(cx), latte);
    cx.update(|_, cx| set_system(true, cx));
    assert_eq!(background(cx), "2e3440ff");
    cx.update(|_, cx| {
        assert!(cx.theme().is_dark());
        assert_eq!(hex(terminal_colours(cx).ansi[1]), "bf616aff");
        let keyword = cx.theme().highlight_theme.style.syntax.style("keyword").unwrap().color;
        assert_eq!(keyword, Some(rgb(0x81a1c1).into()));

        // A light theme for the dark system makes the window light.
        choose(Scheme::Dark, Some("theme-catppuccin:latte"), cx);
        assert!(!cx.theme().is_dark());
    });
    assert_eq!(background(cx), latte);
    cx.update(|_, cx| choose(Scheme::Dark, None, cx));
    assert_eq!(background(cx), "1a1a1aff");
    cx.update(|_, cx| assert_eq!(Prefs::get("theme", cx), json!({ "light": "theme-catppuccin:latte", "dark": null })));
}

#[gpui::test]
fn an_extension_that_is_off_or_gone_leaves_the_built_in_colours(cx: &mut TestAppContext) {
    let cx = window(cx);
    let nord = extension("theme-nord");
    cx.update(|_, cx| {
        set_installed(vec![nord.clone()], cx);
        choose(Scheme::Light, Some("theme-nord:nord"), cx);
    });
    assert_eq!(background(cx), "2e3440ff");
    cx.update(|_, cx| set_installed(vec![InstalledExtension { enabled: false, ..nord.clone() }], cx));
    assert_eq!(background(cx), "ffffffff");
    cx.update(|_, cx| assert_eq!(Prefs::get("themeCache", cx), Value::Null));
    cx.update(|_, cx| set_installed(vec![nord], cx));
    assert_eq!(background(cx), "2e3440ff", "the choice was kept");
    cx.update(|_, cx| set_installed(Vec::new(), cx));
    assert_eq!(background(cx), "ffffffff");
}

#[gpui::test]
fn the_first_frame_has_the_cached_theme(cx: &mut TestAppContext) {
    let nord = theme("theme-nord", 0);
    cx.update(|cx| {
        Prefs::set("theme", json!({ "light": "theme-nord:nord", "dark": "theme-nord:other" }), cx);
        let cache = json!({ "key": "theme-nord:nord", "theme": nord.to_json() });
        Prefs::set("themeCache", json!({ "light": cache, "dark": cache }), cx);
    });
    let cx = window(cx);
    assert_eq!(background(cx), "2e3440ff");
    cx.update(|_, cx| set_system(true, cx));
    assert_eq!(background(cx), "1a1a1aff", "a cache of another choice isn't used");
    cx.update(|_, cx| set_system(false, cx));
    // Then the extensions are read, and it isn't there any more.
    cx.update(|_, cx| set_installed(Vec::new(), cx));
    assert_eq!(background(cx), "ffffffff");
}

#[gpui::test]
fn a_forced_mode_outweighs_the_system(cx: &mut TestAppContext) {
    let cx = window(cx);
    cx.update(|_, cx| {
        set_installed(vec![extension("theme-catppuccin"), extension("theme-nord")], cx);
        choose(Scheme::Light, Some("theme-catppuccin:latte"), cx);
        choose(Scheme::Dark, Some("theme-nord:nord"), cx);
        assert_eq!(mode(cx), Mode::System);
    });
    let latte = hex(theme("theme-catppuccin", 0).colours["bg"].1);

    // Dark on a light system, with the theme chosen for dark.
    cx.update(|_, cx| set_mode(Mode::Dark, cx));
    assert_eq!(background(cx), "2e3440ff");
    cx.update(|_, cx| {
        assert!(cx.theme().is_dark());
        assert_eq!(Prefs::get(MODE, cx), json!("dark"));
    });
    cx.update(|_, cx| set_system(true, cx));
    cx.update(|_, cx| set_system(false, cx));
    assert_eq!(background(cx), "2e3440ff");

    // Light on a dark system.
    cx.update(|_, cx| set_mode(Mode::Light, cx));
    assert_eq!(background(cx), latte);
    cx.update(|_, cx| set_system(true, cx));
    assert_eq!(background(cx), latte);
    cx.update(|_, cx| assert!(!cx.theme().is_dark()));

    // What the system said meanwhile is in use at once.
    cx.update(|_, cx| set_mode(Mode::System, cx));
    assert_eq!(background(cx), "2e3440ff");

    cx.update(|_, cx| {
        set_mode(Mode::Light, cx);
        Prefs::set(MODE, json!("sepia"), cx);
        assert_eq!(mode(cx), Mode::System);
        set_system(true, cx);
    });
    assert_eq!(background(cx), "2e3440ff");
}

#[gpui::test]
fn the_first_frame_has_the_forced_mode(cx: &mut TestAppContext) {
    cx.update(|cx| {
        Prefs::set(MODE, json!("dark"), cx);
        Prefs::set("theme", json!({ "light": null, "dark": "theme-nord:nord" }), cx);
        let cache = json!({ "key": "theme-nord:nord", "theme": theme("theme-nord", 0).to_json() });
        Prefs::set("themeCache", json!({ "dark": cache }), cx);
    });
    let cx = window(cx);
    assert_eq!(background(cx), "2e3440ff");
}
