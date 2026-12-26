//! Tests for file icon parsing, SVG validation/normalization, lookup, lifecycle, and UI integration.

use std::{prelude::v1::test, rc::Rc, sync::Arc};

use baton_core::extensions::{ExtensionManifest, InstalledExtension};
use gpui::{Empty, TestAppContext, VisualTestContext};
use gpui_component::Root;
use serde_json::json;

use super::*;
use crate::{
    code::{Doc, tests::TempFolder},
    extensions_panel::tests::FakeApi,
    extensions_store::ExtensionsStore,
    file_tree::FileTree,
    prefs::Prefs,
    shell_demo::sample,
    shell_frame::Frame,
    shell_saved::Saved,
    shell_strip::TabStrip,
    store::Store,
    theme,
};

const SVG_A: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#ff7043" d="M0 0h24v24H0z"/></svg>"##;
const SVG_B: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6" fill="#42a5f5"/></svg>"##;
const SVG_C: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" fill="#66bb6a"/></svg>"##;

fn sample_pack_json() -> String {
    json!({
        "icons": {
            "file": SVG_A,
            "file-light": SVG_B,
            "folder": SVG_A,
            "folder-open": SVG_B,
            "folder-src": SVG_C,
            "folder-src-open": SVG_B,
            "folder-only": SVG_C,
            "rust": SVG_A,
            "cargo": SVG_C,
            "ts": SVG_B,
            "ts-def": SVG_C,
            "toml": SVG_A,
            "toml-light": SVG_B,
            "git": SVG_C,
            "json": SVG_B
        },
        "file": "file",
        "folder": "folder",
        "folderOpen": "folder-open",
        "fileNames": {
            "cargo.toml": "cargo",
            ".gitignore": "git"
        },
        "fileExtensions": {
            "rs": "rust",
            "ts": "ts",
            "d.ts": "ts-def",
            "toml": "toml",
            "json": "json"
        },
        "folderNames": {
            "src": "folder-src",
            "only": "folder-only"
        },
        "folderNamesOpen": {
            "src": "folder-src-open"
        },
        "light": {
            "file": "file-light",
            "fileExtensions": {
                "toml": "toml-light"
            },
            "folderNames": {
                "src": "folder-only"
            }
        },
        "unknownTopField": { "ignored": true }
    })
    .to_string()
}

fn icon_extension(id: &str, theme_id: &str, name: &str, enabled: bool) -> InstalledExtension {
    let manifest: ExtensionManifest = serde_json::from_value(json!({
        "id": id,
        "name": name,
        "version": "1.0.0",
        "author": "Tester",
        "license": "MIT",
        "contributes": {
            "fileIcons": [
                { "id": theme_id, "name": name, "path": "icons.json" }
            ]
        }
    }))
    .unwrap();
    InstalledExtension { manifest, enabled, installed_at: 1, source: String::new() }
}

#[test]
fn lookup_order_extensions_case_and_light_overrides() {
    let pack = IconPack::parse(&sample_pack_json()).unwrap();
    assert_eq!(pack.skipped_icons, 0);

    // Exact file name beats extension, case-insensitively, on both slash kinds.
    assert_eq!(pack.resolve_name("Cargo.TOML", false, false, false), Some("cargo"));
    assert_eq!(pack.resolve_name("crates/core/CARGO.toml", false, false, false), Some("cargo"));
    assert_eq!(pack.resolve_name(r"crates\core\Cargo.toml", false, false, false), Some("cargo"));
    assert_eq!(pack.resolve_name("config.toml", false, false, false), Some("toml"));

    // Longest matching extension first: d.ts before ts.
    assert_eq!(pack.resolve_name("types/index.d.ts", false, false, false), Some("ts-def"));
    assert_eq!(pack.resolve_name("TYPES/INDEX.D.TS", false, false, false), Some("ts-def"));
    assert_eq!(pack.resolve_name("src/index.ts", false, false, false), Some("ts"));
    assert_eq!(pack.resolve_name("foo.bar.d.ts", false, false, false), Some("ts-def"));

    // Dotfiles match exact fileNames, not extension of whole name; multi-dot dotfiles still check trailing ext.
    assert_eq!(pack.resolve_name(".gitignore", false, false, false), Some("git"));
    assert_eq!(pack.resolve_name(".eslintrc.json", false, false, false), Some("json"));
    assert_eq!(pack.resolve_name(".unknown", false, false, false), Some("file"));

    // Fallback for unknown file and folders.
    assert_eq!(pack.resolve_name("README", false, false, false), Some("file"));
    assert_eq!(pack.resolve_name("src", true, false, false), Some("folder-src"));
    assert_eq!(pack.resolve_name("SRC/", true, true, false), Some("folder-src-open"));
    assert_eq!(pack.resolve_name("only", true, true, false), Some("folder-only"));
    assert_eq!(pack.resolve_name("other", true, false, false), Some("folder"));
    assert_eq!(pack.resolve_name("other", true, true, false), Some("folder-open"));

    // Light overrides: extension overridden, exact fileName still beats light extension override.
    assert_eq!(pack.resolve_name("config.toml", false, false, true), Some("toml-light"));
    assert_eq!(pack.resolve_name("Cargo.toml", false, false, true), Some("cargo"));
    assert_eq!(pack.resolve_name("unknown", false, false, true), Some("file-light"));
    assert_eq!(pack.resolve_name("src", true, false, true), Some("folder-only"));
    assert_eq!(pack.resolve_name("src", true, true, true), Some("folder-src-open"));
}

#[test]
fn unsafe_svgs_are_skipped_and_missing_refs_ignored() {
    let safe_refs = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="g"/></defs><path fill="url(#g)" d="M0 0h24v24H0z"/><use href="#g" xlink:href="#g"/></svg>"##;
    assert!(is_safe_svg(safe_refs));
    assert!(is_safe_svg(r##"<svg viewBox="0 0 16 16"><path fill="url( '#g' )" d="M0 0h1v1z"/></svg>"##));

    let unsafe_cases = [
        "",
        "not svg at all",
        "<svgx/>",
        "<svg><script>alert(1)</script></svg>",
        "<svg><SCRIPT>alert(1)</SCRIPT></svg>",
        "<svg><image href=\"#x\"/></svg>",
        "<svg><foreignObject><div/></foreignObject></svg>",
        "<!DOCTYPE svg><svg/>",
        "<!ENTITY a \"b\"><svg/>",
        "<svg><style>@import url(#a);</style></svg>",
        "<svg><path fill=\"url(https://evil.example/a)\"/></svg>",
        "<svg><path fill=\"url('data:image/png;base64,AA')\"/></svg>",
        "<svg><use href=\"https://evil.example/a.svg#x\"/></svg>",
        "<svg><use xlink:href=\"javascript:alert(1)\"/></svg>",
        "<svg><use href=https://evil.example/></svg>",
    ];
    for svg in unsafe_cases {
        assert!(!is_safe_svg(svg), "should reject: {svg}");
    }
    let huge = format!("<svg>{}</svg>", "a".repeat(MAX_SVG_BYTES + 1));
    assert!(!is_safe_svg(&huge));

    let pack_json = json!({
        "icons": {
            "good": safe_refs,
            "bad-script": "<svg><script/></svg>",
            "bad-url": "<svg><path fill=\"url(http://x)\"/></svg>",
            "bad-type": 123
        },
        "file": "missing",
        "fileExtensions": {
            "rs": "good",
            "js": "bad-script",
            "py": "does-not-exist"
        }
    })
    .to_string();
    let pack = IconPack::parse(&pack_json).unwrap();
    assert_eq!(pack.images.len(), 1);
    assert_eq!(pack.skipped_icons, 3);
    assert_eq!(pack.resolve_name("main.rs", false, false, false), Some("good"));
    assert_eq!(pack.resolve_name("app.js", false, false, false), None);
    assert_eq!(pack.resolve_name("app.py", false, false, false), None);
}

#[test]
fn prepare_svg_bytes_normalizes_for_2x_crispness() {
    let from_vb = String::from_utf8(prepare_svg_bytes(r#"<svg viewBox="0 0 16 16"><path d="M0 0h16v16z"/></svg>"#)).unwrap();
    assert!(from_vb.contains(r#"xmlns="http://www.w3.org/2000/svg""#));
    assert!(from_vb.contains(r#"viewBox="0 0 16 16""#));
    assert!(from_vb.contains(r#"width="32" height="32""#));

    let from_wh = String::from_utf8(prepare_svg_bytes(r#"<svg xmlns="http://www.w3.org/2000/svg" width="24px" height="12px"><rect/></svg>"#)).unwrap();
    assert!(from_wh.contains(r#"viewBox="0 0 24 12""#));
    assert!(from_wh.contains(r#"width="32" height="16""#));
    assert!(!from_wh.contains("24px"));
}

#[test]
fn broken_json_returns_error() {
    assert!(IconPack::parse("{broken").is_err());
    assert!(IconPack::parse("[]").is_err());
    assert!(IconPack::parse(r#"{"file":"x"}"#).is_err());
}

#[test]
fn real_material_icons_json_parses_with_zero_skipped_icons() {
    let raw = include_str!("../../extensions/icons-material/icons.json");
    let pack = IconPack::parse(raw).expect("material icons.json should parse");
    assert_eq!(pack.skipped_icons, 0, "no SVG in Material Icons should be skipped");
    assert!(pack.images.len() >= 250, "expected at least 250 icons, got {}", pack.images.len());
    assert_eq!(pack.resolve_name("main.rs", false, false, false), Some("rust"));
    assert_eq!(pack.resolve_name("Cargo.toml", false, false, false), Some("rust"));
    assert_eq!(pack.resolve_name("app.d.ts", false, false, false), Some("typescript-def"));
    assert_eq!(pack.resolve_name("app.ts", false, false, false), Some("typescript"));
    assert_eq!(pack.resolve_name("package.json", false, false, false), Some("nodejs"));
    assert_eq!(pack.resolve_name("Dockerfile", false, false, false), Some("docker"));
    assert_eq!(pack.resolve_name("src", true, false, false), Some("folder-src"));
    assert_eq!(pack.resolve_name("src", true, true, false), Some("folder-src-open"));
    assert_eq!(pack.resolve_name("config.toml", false, false, false), Some("toml"));
    assert_eq!(pack.resolve_name("config.toml", false, false, true), Some("toml_light"));
}

fn setup_window(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        theme::apply(window, cx);
        Root::new(cx.new(|_| Empty), window, cx)
    });
    cx
}

#[gpui::test]
fn broken_file_falls_back_to_builtin_and_reports_error(cx: &mut TestAppContext) {
    let cx = setup_window(cx);
    let api = Rc::new(FakeApi::default());
    api.installed.borrow_mut().push(icon_extension("icons-broken", "broken", "Broken", true));
    api.files.borrow_mut().insert(("icons-broken".into(), "icons.json".into()), "{ not valid json".into());

    cx.update(|_, cx| {
        let ext_api: Rc<dyn ExtensionsApi> = api.clone();
        let installed = api.installed.borrow().clone();
        sync(&ext_api, &installed, cx);
        choose(Some("icons-broken/broken"), cx);
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        assert!(!is_active(cx));
        assert!(lookup_image("main.rs", false, false, cx).is_none());
        assert!(load_error(cx).is_some());
    });
}

#[gpui::test]
fn choice_lifecycle_install_disable_uninstall_preserves_other_prefs(cx: &mut TestAppContext) {
    let cx = setup_window(cx);
    let api = Rc::new(FakeApi::default());
    api.files.borrow_mut().insert(("icons-one".into(), "icons.json".into()), sample_pack_json());
    api.files.borrow_mut().insert(("icons-two".into(), "icons.json".into()), sample_pack_json());

    let store = cx.update(|_, cx| {
        Prefs::set(theme::FONT_SIZE_KEY, json!("large"), cx);
        cx.new(|_| ExtensionsStore::default())
    });
    store.update(cx, |store, cx| store.connect(api.clone(), cx));
    cx.run_until_parked();

    // Initially built-in.
    cx.update(|_, cx| {
        assert!(chosen(cx).is_none());
        assert!(!is_active(cx));
    });

    // Simulate installing icons-one while built-in is chosen -> selects it at once.
    let one = icon_extension("icons-one", "one", "One Icons", true);
    api.installed.borrow_mut().push(one.clone());
    store.update(cx, |store, cx| store.reload(cx).detach());
    cx.run_until_parked();
    cx.update(|_, cx| {
        select_if_default("icons-one", cx);
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        assert_eq!(Prefs::get(CHOICE, cx), json!("icons-one/one"));
        assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("large"));
        assert!(is_active(cx));
        // Repeated lookups reuse the exact same Arc<Image>.
        let first = lookup_image("main.rs", false, false, cx).unwrap();
        let second = lookup_image("lib.rs", false, false, cx).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    });

    // Installing a second icon extension does not override an existing choice.
    api.installed.borrow_mut().push(icon_extension("icons-two", "two", "Two Icons", true));
    store.update(cx, |store, cx| store.reload(cx).detach());
    cx.run_until_parked();
    cx.update(|_, cx| {
        select_if_default("icons-two", cx);
        assert_eq!(Prefs::get(CHOICE, cx), json!("icons-one/one"));
    });

    // Disabling icons-one falls back to built-in without losing other prefs.
    api.installed.borrow_mut()[0].enabled = false;
    store.update(cx, |store, cx| store.reload(cx).detach());
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(chosen(cx).is_none());
        assert!(!is_active(cx));
        assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("large"));
    });

    // Re-enabling restores it (also exercises `file_icons::reload`).
    api.installed.borrow_mut()[0].enabled = true;
    cx.update(|_, cx| {
        let ext_api: Rc<dyn ExtensionsApi> = api.clone();
        reload(&ext_api, cx).detach();
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(chosen(cx).map(|e| e.key.as_str()), Some("icons-one/one"));
        assert!(is_active(cx));
    });

    // Uninstalling icons-one falls back to built-in without losing other prefs.
    api.installed.borrow_mut().retain(|e| e.manifest.id != "icons-one");
    store.update(cx, |store, cx| store.reload(cx).detach());
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(chosen(cx).is_none());
        assert!(!is_active(cx));
        assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("large"));
    });
}

#[gpui::test]
fn tabs_and_file_tree_redraw_when_icon_theme_changes(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let folder = TempFolder::new("file-icons-ui", &[("src/main.rs", "fn main() {}\n"), ("Cargo.toml", "")]);
    let mut state = sample();
    let old = state.workspace.replace(folder.path().to_owned()).unwrap();
    state.workspaces.iter_mut().filter(|p| **p == old).for_each(|p| *p = folder.path().to_owned());
    state.sessions.iter_mut().filter(|s| s.cwd == old).for_each(|s| s.cwd = folder.path().to_owned());

    let api = Rc::new(FakeApi::default());
    api.installed.borrow_mut().push(icon_extension("icons-one", "one", "One Icons", true));
    api.files.borrow_mut().insert(("icons-one".into(), "icons.json".into()), sample_pack_json());

    let mut strip_handle = None;
    let mut frame_handle = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        theme::apply(window, cx);
        let store = cx.new(|_| Store::offline(state));
        let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
        let extensions = frame.read(cx).extensions.clone();
        extensions.update(cx, |ext, cx| ext.connect(api.clone(), cx));
        frame.update(cx, |frame, cx| {
            frame.code.update(cx, |code, cx| {
                code.open(Doc::file("src/main.rs"), None, cx);
                code.open(Doc::diff("src/main.rs", false), None, cx);
            });
        });
        let strip = cx.new(|cx| TabStrip::new(frame.clone(), None, cx));
        let tree = cx.new(|cx| FileTree::new(frame.read(cx).code.clone(), Some(frame.clone()), window, cx));
        strip_handle = Some(strip.clone());
        frame_handle = Some(frame);
        let body = cx.new(|_| Body { strip, tree });
        Root::new(body, window, cx)
    });
    let strip = strip_handle.unwrap();
    let _frame = frame_handle.unwrap();
    cx.run_until_parked();

    let before = strip.read_with(cx, |strip, _| strip.renders);
    cx.update(|_, cx| choose(Some("icons-one/one"), cx));
    cx.run_until_parked();
    let after_enable = strip.read_with(cx, |strip, _| strip.renders);
    assert!(after_enable > before, "TabStrip should redraw when icon theme loads");
    assert!(cx.update(|_, cx| is_active(cx)));

    cx.update(|_, cx| choose(None, cx));
    cx.run_until_parked();
    let after_builtin = strip.read_with(cx, |strip, _| strip.renders);
    assert!(after_builtin > after_enable, "TabStrip should redraw when switching back to built-in");
    assert!(!cx.update(|_, cx| is_active(cx)));
}

struct Body {
    strip: gpui::Entity<TabStrip>,
    tree: gpui::Entity<FileTree>,
}

impl gpui::Render for Body {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        gpui::div()
            .flex()
            .flex_col()
            .size_full()
            .child(gpui::div().h(crate::shell_strip::HEIGHT).child(self.strip.clone()))
            .child(gpui::div().flex_1().child(self.tree.clone()))
    }
}
