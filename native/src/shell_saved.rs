//! `shell.json`: open tabs, the window's place, the side bar, the docked conversation and the bottom panel, kept between runs.

use baton_core::atomic::write_atomic_bytes;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use gpui::{App, Bounds, Pixels, Size, WindowBounds, point, px, size};
use serde_json::{Map, Value, json};

use crate::{
    panes::Layout,
    shell_frame::{DOCK_MAX, DOCK_MIN, PanelTab, SIDE_MAX, SIDE_MIN, SideView},
    terminal_panel::MIN_HEIGHT,
};

const DEFAULT_SIZE: Size<Pixels> = size(px(1280.), px(820.));
pub const MIN_SIZE: Size<Pixels> = size(px(860.), px(560.));
/// How much of the title bar must be on a screen for the window to be reachable.
const REACHABLE: Pixels = px(80.);

pub struct Saved {
    pub tabs: BTreeMap<String, Vec<String>>,
    pub last_shown: BTreeMap<String, String>,
    /// Saved open file paths per folder (diffs and commits are not saved).
    pub docs: BTreeMap<String, Vec<String>>,
    /// Saved non-default split-pane layouts per folder.
    pub layouts: BTreeMap<String, Layout>,
    pub window: Option<WindowBounds>,
    pub panel_open: bool,
    pub panel_tab: PanelTab,
    /// `None`: the default height.
    pub panel_height: Option<Pixels>,
    /// `None`: hidden.
    pub side: Option<SideView>,
    pub last_side: SideView,
    /// `None`: the default width.
    pub side_width: Option<Pixels>,
    /// The order of the side view icons in the left bar.
    pub side_order: [SideView; 5],
    /// Default beside mode for folders without a saved layout (also read from old `shell.json`).
    pub chat_beside: bool,
    /// Legacy dock width from old `shell.json`; `None` uses the default.
    pub dock_width: Option<Pixels>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            tabs: BTreeMap::new(),
            last_shown: BTreeMap::new(),
            docs: BTreeMap::new(),
            layouts: BTreeMap::new(),
            window: None,
            panel_open: false,
            panel_tab: PanelTab::default(),
            panel_height: None,
            side: None,
            last_side: SideView::default(),
            side_width: None,
            side_order: SideView::ALL,
            chat_beside: false,
            dock_width: None,
        }
    }
}

impl Saved {
    /// Reads what it can; anything missing or malformed is left out.
    pub fn load(path: &Path) -> Self {
        fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).map_or_else(Self::default, |v| Self::parse(&v))
    }

    pub(crate) fn parse(value: &Value) -> Self {
        let object = |key: &str| value.get(key).and_then(Value::as_object).into_iter().flatten();
        let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let tabs = object("tabs").filter_map(|(folder, list)| {
            let mut keys: Vec<String> = Vec::new();
            for key in list.as_array()?.iter().filter_map(text) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            Some((folder.clone(), keys))
        });
        let last_shown = object("lastShown").filter_map(|(folder, key)| Some((folder.clone(), text(key)?)));
        let docs = object("docs").filter_map(|(folder, list)| {
            let mut paths: Vec<String> = Vec::new();
            for path in list.as_array()?.iter().filter_map(text) {
                if !path.starts_with('/') && !path.split('/').any(|part| part == "..") && !paths.contains(&path) {
                    paths.push(path);
                }
            }
            (!paths.is_empty()).then(|| (folder.clone(), paths))
        });
        let layouts = object("layouts").filter_map(|(folder, raw)| Some((folder.clone(), Layout::from_json(raw)?)));
        let panel = |key: &str| value.get("panel").and_then(|panel| panel.get(key));
        let side = |key: &str| value.get("side").and_then(|side| side.get(key));
        let chat = |key: &str| value.get("chat").and_then(|chat| chat.get(key));
        let length = |v: Option<&Value>| v.and_then(Value::as_f64).filter(|n| (0. ..100_000.).contains(n)).map(|n| px(n as f32));
        let view = |key: &str| side(key).and_then(Value::as_str).and_then(SideView::from_id);
        Self {
            tabs: tabs.collect(),
            last_shown: last_shown.collect(),
            docs: docs.collect(),
            layouts: layouts.collect(),
            window: value.get("window").and_then(parse_window),
            panel_open: panel("open").and_then(Value::as_bool).unwrap_or(false),
            panel_tab: panel("tab").and_then(Value::as_str).and_then(PanelTab::from_id).unwrap_or_default(),
            panel_height: length(panel("height")).map(|height| height.max(MIN_HEIGHT)),
            side: view("view"),
            last_side: view("last").or(view("view")).unwrap_or_default(),
            side_width: length(side("width")).map(|width| width.clamp(SIDE_MIN, SIDE_MAX)),
            side_order: parse_side_order(side("order")),
            chat_beside: chat("beside").and_then(Value::as_bool).unwrap_or(false),
            dock_width: length(chat("width")).map(|width| width.clamp(DOCK_MIN, DOCK_MAX)),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("tabs".into(), json!(self.tabs));
        out.insert("lastShown".into(), json!(self.last_shown));
        if !self.docs.is_empty() {
            out.insert("docs".into(), json!(self.docs));
        }
        if !self.layouts.is_empty() {
            let layouts: Map<String, Value> =
                self.layouts.iter().map(|(folder, layout)| (folder.clone(), layout.to_json())).collect();
            out.insert("layouts".into(), Value::Object(layouts));
        }
        let mut panel = Map::new();
        panel.insert("open".into(), json!(self.panel_open));
        panel.insert("tab".into(), json!(self.panel_tab.id()));
        if let Some(height) = self.panel_height {
            panel.insert("height".into(), json!(f64::from(height).round()));
        }
        out.insert("panel".into(), Value::Object(panel));
        let mut side = Map::new();
        side.insert("view".into(), json!(self.side.map(SideView::id)));
        side.insert("last".into(), json!(self.last_side.id()));
        if let Some(width) = self.side_width {
            side.insert("width".into(), json!(f64::from(width).round()));
        }
        if self.side_order != SideView::ALL {
            side.insert("order".into(), json!(self.side_order.map(SideView::id)));
        }
        out.insert("side".into(), Value::Object(side));
        let mut chat = Map::new();
        chat.insert("beside".into(), json!(self.chat_beside));
        if let Some(width) = self.dock_width {
            chat.insert("width".into(), json!(f64::from(width).round()));
        }
        out.insert("chat".into(), Value::Object(chat));
        if let Some(window) = self.window {
            let (state, bounds) = match window {
                WindowBounds::Windowed(bounds) => ("windowed", bounds),
                WindowBounds::Maximized(bounds) => ("maximized", bounds),
                WindowBounds::Fullscreen(bounds) => ("fullscreen", bounds),
            };
            let n = |v: Pixels| f64::from(v).round();
            let (origin, size) = (bounds.origin, bounds.size);
            out.insert(
                "window".into(),
                json!({ "state": state, "x": n(origin.x), "y": n(origin.y), "width": n(size.width), "height": n(size.height) }),
            );
        }
        Value::Object(out)
    }
}

/// Parses `side.order`: ignores unknown or duplicate ids and appends missing views in default order.
fn parse_side_order(value: Option<&Value>) -> [SideView; 5] {
    let mut order = SideView::ALL;
    let Some(items) = value.and_then(Value::as_array) else { return order };
    let mut len = 0;
    for view in items.iter().filter_map(Value::as_str).filter_map(SideView::from_id) {
        if !order[..len].contains(&view) {
            order[len] = view;
            len += 1;
        }
    }
    for view in SideView::ALL {
        if !order[..len].contains(&view) {
            order[len] = view;
            len += 1;
        }
    }
    order
}

fn parse_window(value: &Value) -> Option<WindowBounds> {
    let number = |key: &str| value.get(key)?.as_f64().filter(|n| n.abs() < 100_000.).map(|n| px(n as f32));
    let bounds = Bounds {
        origin: point(number("x")?, number("y")?),
        size: size(number("width")?.max(MIN_SIZE.width), number("height")?.max(MIN_SIZE.height)),
    };
    Some(match value.get("state").and_then(Value::as_str) {
        Some("maximized") => WindowBounds::Maximized(bounds),
        Some("fullscreen") => WindowBounds::Fullscreen(bounds),
        _ => WindowBounds::Windowed(bounds),
    })
}

/// Where to open the window: the saved place if a screen still shows it, else the middle.
pub fn window_bounds(saved: Option<WindowBounds>, cx: &App) -> WindowBounds {
    let screens: Vec<_> = cx.displays().iter().map(|display| display.bounds()).collect();
    match saved {
        Some(saved) if is_reachable(saved.get_bounds(), &screens) => saved,
        saved => {
            let size = saved.map_or(DEFAULT_SIZE, |saved| saved.get_bounds().size);
            let screen = cx.primary_display().map_or(size, |display| display.visible_bounds().size);
            WindowBounds::Windowed(Bounds::centered(None, size.min(&screen).max(&MIN_SIZE), cx))
        }
    }
}

fn is_reachable(window: Bounds<Pixels>, screens: &[Bounds<Pixels>]) -> bool {
    let title_bar = Bounds { origin: window.origin, size: size(window.size.width, px(38.)) };
    screens.iter().any(|screen| {
        let seen = screen.intersect(&title_bar);
        seen.size.width >= REACHABLE && seen.size.height >= px(20.)
    })
}

/// Writes one file; an older write that comes late never replaces a newer one.
#[derive(Clone)]
pub struct Writer {
    path: PathBuf,
    written: Arc<Mutex<u64>>,
}

impl Writer {
    pub fn new(path: PathBuf) -> Self {
        Self { path, written: Arc::default() }
    }

    pub fn load(&self) -> Saved {
        Saved::load(&self.path)
    }

    /// Blocks; `version` grows with every change.
    pub fn write(&self, version: u64, value: &Value) {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        if version <= *written {
            return;
        }
        let folder = self.path.parent().map_or(Ok(()), fs::create_dir_all);
        match folder.and_then(|()| write_atomic_bytes(&self.path, format!("{value:#}\n").as_bytes())) {
            Ok(()) => *written = version,
            Err(error) => eprintln!("{}을(를) 저장할 수 없어요: {error}", self.path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_saved_is_read_back() {
        let saved = Saved {
            tabs: BTreeMap::from([("/a".into(), vec!["c:1".into()]), ("/b".into(), vec![])]),
            last_shown: BTreeMap::from([("/a".into(), "c:1".into())]),
            docs: BTreeMap::from([("/a".into(), vec!["src/main.rs".into(), "README.md".into()])]),
            layouts: BTreeMap::from([("/a".into(), Layout::beside(0.35))]),
            window: Some(WindowBounds::Maximized(Bounds { origin: point(px(-10.), px(20.)), size: size(px(900.), px(700.)) })),
            panel_open: true,
            panel_tab: PanelTab::Logs,
            panel_height: Some(px(312.)),
            side: None,
            last_side: SideView::Git,
            side_width: Some(px(300.)),
            side_order: [SideView::Git, SideView::Files, SideView::History, SideView::Search, SideView::Extensions],
            chat_beside: true,
            dock_width: Some(px(420.)),
        };
        let encoded = saved.to_json();
        assert_eq!(encoded["side"]["order"], json!(["git", "files", "history", "search", "extensions"]));
        let read = Saved::parse(&encoded);
        assert_eq!((read.tabs, read.last_shown, read.docs), (saved.tabs, saved.last_shown, saved.docs));
        assert_eq!(read.layouts, saved.layouts);
        assert_eq!(read.window, saved.window);
        assert_eq!((read.panel_open, read.panel_tab, read.panel_height), (true, PanelTab::Logs, Some(px(312.))));
        assert_eq!(
            (read.side, read.last_side, read.side_width, read.side_order),
            (None, SideView::Git, Some(px(300.)), saved.side_order)
        );
        assert_eq!((read.chat_beside, read.dock_width), (true, Some(px(420.))));
        for view in SideView::ALL {
            let saved = Saved { side: Some(view), last_side: view, ..Saved::default() };
            let read = Saved::parse(&saved.to_json());
            assert_eq!((read.side, read.last_side, read.side_width, read.side_order), (Some(view), view, None, SideView::ALL));
        }
    }

    #[test]
    fn side_order_ignores_unknowns_duplicates_and_appends_missing_views() {
        assert_eq!(parse_side_order(None), SideView::ALL);
        for bad in [json!(null), json!("git"), json!(42), json!({}), json!([])] {
            assert_eq!(parse_side_order(Some(&bad)), SideView::ALL, "{bad}");
        }
        assert_eq!(
            parse_side_order(Some(&json!(["history", "git", "search", "files"]))),
            [SideView::History, SideView::Git, SideView::Search, SideView::Files, SideView::Extensions]
        );
        assert_eq!(
            parse_side_order(Some(&json!(["git", "mail", 3, null, "git", "files"]))),
            [SideView::Git, SideView::Files, SideView::Search, SideView::History, SideView::Extensions]
        );
        assert_eq!(
            parse_side_order(Some(&json!(["search", "files", "git"]))),
            [SideView::Search, SideView::Files, SideView::Git, SideView::History, SideView::Extensions]
        );
        // Saved before there were extensions.
        assert_eq!(
            parse_side_order(Some(&json!(["history", "git", "search", "files"]))).last(),
            Some(&SideView::Extensions)
        );
        assert_eq!(
            parse_side_order(Some(&json!(["extensions", "git"]))),
            [SideView::Extensions, SideView::Git, SideView::Files, SideView::Search, SideView::History]
        );
    }

    #[test]
    fn a_malformed_side_bar_falls_back_to_hidden_files_and_the_default_width() {
        for side in [json!(null), json!(3), json!({ "view": "mail", "last": 4, "width": "wide" }), json!({ "width": -5 })] {
            let read = Saved::parse(&json!({ "side": side }));
            assert_eq!((read.side, read.last_side, read.side_width), (None, SideView::Files, None), "{side}");
        }
        let width = |n: u32| Saved::parse(&json!({ "side": { "width": n } })).side_width;
        assert_eq!((width(10), width(9000)), (Some(SIDE_MIN), Some(SIDE_MAX)));
    }

    #[test]
    fn a_missing_or_malformed_dock_falls_back_to_hidden_and_the_default_width() {
        assert!(!Saved::parse(&json!({ "side": { "view": "git" } })).chat_beside, "a file of an older version");
        for chat in [json!(null), json!(3), json!({ "beside": "yes", "width": "wide" }), json!({ "width": -5 })] {
            let read = Saved::parse(&json!({ "chat": chat }));
            assert_eq!((read.chat_beside, read.dock_width), (false, None), "{chat}");
        }
        let width = |n: u32| Saved::parse(&json!({ "chat": { "width": n } })).dock_width;
        assert_eq!((width(10), width(9000)), (Some(DOCK_MIN), Some(DOCK_MAX)));
    }

    #[test]
    fn a_malformed_panel_falls_back_to_closed_and_the_default_height() {
        for panel in [json!(null), json!(3), json!({ "open": "yes", "height": "tall", "tab": "mail" }), json!({ "height": -5 })] {
            let read = Saved::parse(&json!({ "panel": panel }));
            assert_eq!((read.panel_open, read.panel_tab, read.panel_height), (false, PanelTab::Terminal, None), "{panel}");
        }
        assert_eq!(Saved::parse(&json!({ "panel": { "height": 10 } })).panel_height, Some(MIN_HEIGHT));
    }

    #[test]
    fn malformed_parts_are_left_out() {
        let read = Saved::parse(&json!({
            "tabs": { "/a": ["c:1", 3, "", "c:1", "c:2"], "/b": "c:3" },
            "lastShown": { "/a": null },
            "window": { "x": 1, "y": "2", "width": 900, "height": 700 },
        }));
        assert_eq!(read.tabs, BTreeMap::from([("/a".into(), vec!["c:1".into(), "c:2".into()])]));
        assert!(read.last_shown.is_empty() && read.window.is_none());
        assert!(Saved::parse(&json!([1, 2])).tabs.is_empty());
        assert!(Saved::load(Path::new("/없는/shell.json")).tabs.is_empty());
    }

    #[test]
    fn a_window_off_every_screen_is_not_reachable() {
        let screen = Bounds { origin: point(px(0.), px(0.)), size: size(px(1440.), px(900.)) };
        let at = |x: f32, y: f32| Bounds { origin: point(px(x), px(y)), size: size(px(900.), px(700.)) };
        assert!(is_reachable(at(100., 100.), &[screen]));
        assert!(is_reachable(at(-700., 100.), &[screen]));
        assert!(!is_reachable(at(3000., 100.), &[screen]));
        assert!(!is_reachable(at(100., 895.), &[screen]));
    }

    #[test]
    fn a_late_write_does_not_replace_a_newer_one() {
        let dir = std::env::temp_dir().join(format!("baton-shell-saved-{}", std::process::id()));
        let path = dir.join("config/shell.json");
        let writer = Writer::new(path.clone());
        writer.write(2, &json!({ "tabs": { "/new": [] } }));
        writer.write(1, &json!({ "tabs": { "/old": [] } }));
        let read = Saved::load(&path);
        let files = fs::read_dir(path.parent().unwrap()).unwrap().count();
        fs::remove_dir_all(&dir).unwrap();
        assert!(read.tabs.contains_key("/new"));
        assert_eq!(files, 1, "no temporary file stays");
    }
}
