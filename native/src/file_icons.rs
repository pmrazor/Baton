//! File icon themes from extensions: untrusted `icons.json` parsing and SVG safety checks,
//! 2×-crisp SVG normalization, app-wide selection in [`Prefs`], and the shared [`element`] helper
//! used by the file tree, editor tabs, quick open, search, history, and problems views.

use std::{collections::HashMap, rc::Rc, sync::Arc};

use baton_core::extensions::InstalledExtension;
use gpui::{prelude::*, *};
use gpui_component::ActiveTheme as _;
use serde_json::{Value, json};

use crate::{
    extensions_store::ExtensionsApi,
    prefs::Prefs,
    theme::Look,
    themes::credit,
};

/// Manifest contribution kind (`contributes.fileIcons`).
pub const KIND: &str = "fileIcons";
/// [`Prefs`] key holding `"<extension id>/<theme id>"` or `null` for built-in monochrome icons.
pub const CHOICE: &str = "fileIcons";
/// Maximum byte length of one inline SVG.
pub const MAX_SVG_BYTES: usize = 64 * 1024;
/// Nominal SVG root size; GPUI's `SvgRenderer` multiplies by `SMOOTH_SVG_SCALE_FACTOR` (2×),
/// rasterizing a crisp 64×64 image suitable for 13–24 px icons on Retina displays.
const TARGET_SVG_SIZE: f32 = 32.0;

/// Representative files/folders shown on an installed icon extension's page.
pub const PREVIEW_SAMPLES: &[(&str, bool, bool)] = &[
    ("src", true, false),
    ("main.rs", false, false),
    ("app.tsx", false, false),
    ("index.ts", false, false),
    ("style.css", false, false),
    ("package.json", false, false),
    ("README.md", false, false),
    ("Dockerfile", false, false),
];

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_rel_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 256 || path.contains('\\') || path.contains('\0') || path.starts_with('/') {
        return false;
    }
    if path.split('/').next().is_some_and(|seg| seg.contains(':')) {
        return false;
    }
    path.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// One entry of `contributes.fileIcons` in an extension manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileIconManifest {
    pub id: String,
    pub name: SharedString,
    pub path: String,
}

impl FileIconManifest {
    pub fn parse(raw: &Value) -> Option<Self> {
        let id = raw.get("id")?.as_str().filter(|id| valid_id(id))?;
        let name = raw.get("name")?.as_str()?.trim();
        if name.is_empty() {
            return None;
        }
        let path = raw.get("path")?.as_str().filter(|path| valid_rel_path(path))?;
        Some(Self { id: id.to_owned(), name: name.to_owned().into(), path: path.to_owned() })
    }
}

/// An installed, enabled file icon theme available for selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileIconEntry {
    /// `<extension id>/<theme id>`
    pub key: String,
    pub extension_id: String,
    pub id: String,
    pub name: SharedString,
    pub path: String,
    pub credit: String,
    pub installed_at: u64,
}

// ---------- SVG safety & normalization ----------

/// Rejects SVGs over 64 KB or containing scripts, external references, entities, imports,
/// foreignObject, or embedded images.
pub fn is_safe_svg(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_SVG_BYTES {
        return false;
    }
    let lower = raw.to_ascii_lowercase();
    if !has_svg_root(&lower) {
        return false;
    }
    for forbidden in ["<script", "<image", "<foreignobject", "<!doctype", "<!entity", "@import"] {
        if lower.contains(forbidden) {
            return false;
        }
    }
    check_urls(&lower) && check_hrefs(&lower)
}

fn has_svg_root(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut start = 0;
    while let Some(rel) = lower[start..].find("<svg") {
        let after = start + rel + 4;
        if bytes.get(after).is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/') {
            return true;
        }
        start = after;
    }
    false
}

/// Every `url(...)` must point to a local fragment (`#...`).
fn check_urls(lower: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = lower[start..].find("url(") {
        let after = start + rel + 4;
        let rest = lower[after..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        let rest = rest
            .strip_prefix('"')
            .or_else(|| rest.strip_prefix('\''))
            .map_or(rest, |inner| inner.trim_start_matches(|c: char| c.is_ascii_whitespace()));
        if !rest.starts_with('#') {
            return false;
        }
        start = after;
    }
    true
}

/// Every `href` or `xlink:href` attribute must start with `#`.
fn check_hrefs(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut start = 0;
    while let Some(rel) = lower[start..].find("href") {
        let pos = start + rel;
        let after = pos + 4;
        let before_ok = pos == 0 || bytes[pos - 1].is_ascii_whitespace() || bytes[pos - 1] == b':';
        if before_ok {
            let rest = lower[after..].trim_start_matches(|c: char| c.is_ascii_whitespace());
            if let Some(after_eq) = rest.strip_prefix('=') {
                let val = after_eq.trim_start_matches(|c: char| c.is_ascii_whitespace());
                let Some(inner) = val.strip_prefix('"').or_else(|| val.strip_prefix('\'')) else {
                    return false;
                };
                if !inner.trim_start_matches(|c: char| c.is_ascii_whitespace()).starts_with('#') {
                    return false;
                }
            }
        }
        start = after;
    }
    true
}

struct SvgAttr<'a> {
    name: &'a str,
    raw: &'a str,
    value: &'a str,
}

fn parse_svg_attrs(attrs: &str) -> Vec<SvgAttr<'_>> {
    let bytes = attrs.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'/' {
            break;
        }
        let attr_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let name = &attrs[attr_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        let (val_start, val_end, attr_end) = if quote == b'"' || quote == b'\'' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != quote {
                end += 1;
            }
            let next = if end < bytes.len() { end + 1 } else { end };
            (start, end, next)
        } else {
            let start = i;
            let mut end = start;
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b'/' {
                end += 1;
            }
            (start, end, end)
        };
        out.push(SvgAttr { name, raw: &attrs[attr_start..attr_end], value: &attrs[val_start..val_end] });
        i = attr_end;
    }
    out
}

fn parse_positive_px(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    let num = trimmed.strip_suffix("px").unwrap_or(trimmed).trim();
    let value: f32 = num.parse().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

fn parse_viewbox(raw: &str) -> Option<(f32, f32)> {
    let nums: Vec<f32> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f32>().ok())
        .collect::<Option<Vec<_>>>()?;
    if nums.len() != 4 || !nums[2].is_finite() || !nums[3].is_finite() || nums[2] <= 0.0 || nums[3] <= 0.0 {
        return None;
    }
    Some((nums[2], nums[3]))
}

fn fmt_dim(v: f32) -> String {
    let rounded = v.round();
    if (v - rounded).abs() < 0.005 {
        format!("{}", rounded as i32)
    } else {
        format!("{v:.2}")
    }
}

/// Normalizes the root `<svg>` tag so GPUI rasterizes it crisply at 2× Retina scale: ensures
/// `xmlns` and `viewBox` are present and sets `width`/`height` proportional to [`TARGET_SVG_SIZE`].
pub fn prepare_svg_bytes(raw: &str) -> Vec<u8> {
    let lower = raw.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut start = 0;
    let svg_start = loop {
        let Some(rel) = lower[start..].find("<svg") else { return raw.as_bytes().to_vec() };
        let pos = start + rel;
        let after = pos + 4;
        if bytes.get(after).is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/') {
            break pos;
        }
        start = after;
    };
    let Some(rel_end) = raw[svg_start..].find('>') else { return raw.as_bytes().to_vec() };
    let tag_end = svg_start + rel_end;
    let self_closing = raw[svg_start..tag_end].trim_end().ends_with('/');
    let attr_slice = raw[svg_start + 4..tag_end].trim_end().strip_suffix('/').unwrap_or(&raw[svg_start + 4..tag_end]);
    let attrs = parse_svg_attrs(attr_slice);

    let mut has_xmlns = false;
    let mut has_viewbox = false;
    let mut vb_dims: Option<(f32, f32)> = None;
    let mut orig_w: Option<f32> = None;
    let mut orig_h: Option<f32> = None;
    let mut kept = Vec::with_capacity(attrs.len());

    for attr in attrs {
        if attr.name.eq_ignore_ascii_case("xmlns") {
            has_xmlns = true;
            kept.push(attr.raw);
        } else if attr.name.eq_ignore_ascii_case("viewbox") {
            has_viewbox = true;
            vb_dims = parse_viewbox(attr.value);
            kept.push(attr.raw);
        } else if attr.name.eq_ignore_ascii_case("width") {
            orig_w = parse_positive_px(attr.value);
        } else if attr.name.eq_ignore_ascii_case("height") {
            orig_h = parse_positive_px(attr.value);
        } else {
            kept.push(attr.raw);
        }
    }

    let dims = vb_dims.or_else(|| orig_w.zip(orig_h));
    let mut out = String::with_capacity(raw.len() + 64);
    out.push_str(&raw[..svg_start]);
    out.push_str("<svg");
    if !has_xmlns {
        out.push_str(r#" xmlns="http://www.w3.org/2000/svg""#);
    }
    for attr in kept {
        out.push(' ');
        out.push_str(attr);
    }
    if let Some((w, h)) = dims {
        if !has_viewbox {
            out.push_str(&format!(r#" viewBox="0 0 {} {}""#, fmt_dim(w), fmt_dim(h)));
        }
        let scale = TARGET_SVG_SIZE / w.max(h);
        out.push_str(&format!(
            r#" width="{}" height="{}""#,
            fmt_dim((w * scale).max(1.0)),
            fmt_dim((h * scale).max(1.0))
        ));
    }
    if self_closing {
        out.push('/');
    }
    out.push_str(&raw[tag_end..]);
    out.into_bytes()
}

// ---------- Parsed icon pack ----------

#[derive(Clone, Debug, Default)]
pub struct IconOverrides {
    pub file: Option<String>,
    pub folder: Option<String>,
    pub folder_open: Option<String>,
    pub file_names: HashMap<String, String>,
    pub file_extensions: HashMap<String, String>,
    pub folder_names: HashMap<String, String>,
    pub folder_names_open: HashMap<String, String>,
}

/// Parsed `icons.json` with one reusable [`Arc<Image>`] per icon name.
pub struct IconPack {
    pub images: HashMap<String, Arc<Image>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub skipped_icons: usize,
    pub file: Option<String>,
    pub folder: Option<String>,
    pub folder_open: Option<String>,
    pub file_names: HashMap<String, String>,
    pub file_extensions: HashMap<String, String>,
    pub folder_names: HashMap<String, String>,
    pub folder_names_open: HashMap<String, String>,
    pub light: IconOverrides,
}

fn read_ref(obj: &serde_json::Map<String, Value>, key: &str, images: &HashMap<String, Arc<Image>>) -> Option<String> {
    let icon = obj.get(key)?.as_str()?;
    images.contains_key(icon).then(|| icon.to_owned())
}

fn read_map(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    images: &HashMap<String, Arc<Image>>,
    strip_dot: bool,
) -> HashMap<String, String> {
    let Some(map) = obj.get(key).and_then(Value::as_object) else { return HashMap::new() };
    let mut out = HashMap::with_capacity(map.len());
    for (entry_key, icon_val) in map {
        let Some(icon) = icon_val.as_str().filter(|icon| images.contains_key(*icon)) else { continue };
        let k = entry_key.to_lowercase();
        let k = if strip_dot { k.trim_start_matches('.').to_owned() } else { k };
        if !k.is_empty() {
            out.insert(k, icon.to_owned());
        }
    }
    out
}

impl IconPack {
    /// Parses `icons.json`. Unknown fields and broken/unsafe individual icons are skipped rather
    /// than failing the whole pack; non-JSON or missing `icons` object returns `Err`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text).map_err(|e| format!("JSON 형식이 올바르지 않아요: {e}"))?;
        let obj = value.as_object().ok_or_else(|| "아이콘 정의가 JSON 객체가 아니에요.".to_owned())?;
        let raw_icons = obj
            .get("icons")
            .and_then(Value::as_object)
            .ok_or_else(|| "icons 항목이 없어요.".to_owned())?;

        let mut images = HashMap::with_capacity(raw_icons.len());
        let mut skipped_icons = 0;
        for (name, raw_svg) in raw_icons {
            let Some(svg) = raw_svg.as_str().filter(|svg| is_safe_svg(svg)) else {
                skipped_icons += 1;
                continue;
            };
            let bytes = prepare_svg_bytes(svg);
            images.insert(name.clone(), Arc::new(Image::from_bytes(ImageFormat::Svg, bytes)));
        }

        let light = obj
            .get("light")
            .and_then(Value::as_object)
            .map(|l| IconOverrides {
                file: read_ref(l, "file", &images),
                folder: read_ref(l, "folder", &images),
                folder_open: read_ref(l, "folderOpen", &images),
                file_names: read_map(l, "fileNames", &images, false),
                file_extensions: read_map(l, "fileExtensions", &images, true),
                folder_names: read_map(l, "folderNames", &images, false),
                folder_names_open: read_map(l, "folderNamesOpen", &images, false),
            })
            .unwrap_or_default();

        Ok(Self {
            file: read_ref(obj, "file", &images),
            folder: read_ref(obj, "folder", &images),
            folder_open: read_ref(obj, "folderOpen", &images),
            file_names: read_map(obj, "fileNames", &images, false),
            file_extensions: read_map(obj, "fileExtensions", &images, true),
            folder_names: read_map(obj, "folderNames", &images, false),
            folder_names_open: read_map(obj, "folderNamesOpen", &images, false),
            light,
            images,
            skipped_icons,
        })
    }

    /// Resolves the icon key for `path` (file or folder), honoring light-theme overrides.
    pub fn resolve_name(&self, path: &str, dir: bool, expanded: bool, light: bool) -> Option<&str> {
        let trimmed = path.trim_end_matches(['/', '\\']);
        let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
        let name = base.to_lowercase();
        if dir {
            if expanded {
                if light && let Some(icon) = self.light.folder_names_open.get(&name) {
                    return Some(icon.as_str());
                }
                if let Some(icon) = self.folder_names_open.get(&name) {
                    return Some(icon.as_str());
                }
            }
            if light && let Some(icon) = self.light.folder_names.get(&name) {
                return Some(icon.as_str());
            }
            if let Some(icon) = self.folder_names.get(&name) {
                return Some(icon.as_str());
            }
            if expanded {
                if light && let Some(icon) = self.light.folder_open.as_deref() {
                    return Some(icon);
                }
                if let Some(icon) = self.folder_open.as_deref() {
                    return Some(icon);
                }
            }
            if light && let Some(icon) = self.light.folder.as_deref() {
                return Some(icon);
            }
            return self.folder.as_deref();
        }
        if light && let Some(icon) = self.light.file_names.get(&name) {
            return Some(icon.as_str());
        }
        if let Some(icon) = self.file_names.get(&name) {
            return Some(icon.as_str());
        }
        for (dot, ch) in name.char_indices() {
            if ch == '.' && dot > 0 && dot + 1 < name.len() {
                let ext = &name[dot + 1..];
                if light && let Some(icon) = self.light.file_extensions.get(ext) {
                    return Some(icon.as_str());
                }
                if let Some(icon) = self.file_extensions.get(ext) {
                    return Some(icon.as_str());
                }
            }
        }
        if light && let Some(icon) = self.light.file.as_deref() {
            return Some(icon);
        }
        self.file.as_deref()
    }

    pub fn lookup(&self, path: &str, dir: bool, expanded: bool, light: bool) -> Option<Arc<Image>> {
        let name = self.resolve_name(path, dir, expanded, light)?;
        self.images.get(name).cloned()
    }

    pub fn sample_images(&self, light: bool) -> Vec<Arc<Image>> {
        PREVIEW_SAMPLES
            .iter()
            .filter_map(|&(path, dir, expanded)| self.lookup(path, dir, expanded, light))
            .collect()
    }
}

// ---------- App-wide state ----------

enum PreviewState {
    Loading,
    Ready(Arc<IconPack>),
    Failed(String),
}

/// App-wide file icon theme state. Views showing file icons observe `FileIcons` so they redraw
/// when the choice changes or an icon pack finishes loading.
#[derive(Default)]
pub struct FileIcons {
    api: Option<Rc<dyn ExtensionsApi>>,
    entries: Vec<FileIconEntry>,
    loaded: Option<(String, u64)>,
    active: Option<Arc<IconPack>>,
    error: Option<String>,
    previews: HashMap<String, (u64, PreviewState)>,
    generation: u64,
}

impl Global for FileIcons {}

fn is_light(cx: &App) -> bool {
    match cx.try_global::<Look>() {
        Some(look) => !look.dark,
        None => !cx.theme().is_dark(),
    }
}

pub fn entries(cx: &App) -> &[FileIconEntry] {
    cx.try_global::<FileIcons>().map(|icons| &icons.entries[..]).unwrap_or_default()
}

/// The chosen icon theme entry, or `None` for built-in icons (or when the extension is off/gone).
pub fn chosen(cx: &App) -> Option<&FileIconEntry> {
    let key = Prefs::get(CHOICE, cx).as_str()?.to_owned();
    entries(cx).iter().find(|entry| entry.key == key)
}

/// Whether a custom icon pack is currently loaded and active.
#[cfg(test)]
pub fn is_active(cx: &App) -> bool {
    cx.try_global::<FileIcons>().is_some_and(|icons| icons.active.is_some())
}

/// Error from loading the currently chosen icon pack, if any.
pub fn load_error(cx: &App) -> Option<&str> {
    cx.try_global::<FileIcons>().and_then(|icons| icons.error.as_deref())
}

/// Selects the icon theme with `key` (`"<extension id>/<theme id>"`), or `None` for built-in icons.
pub fn choose(key: Option<&str>, cx: &mut App) {
    Prefs::set(CHOICE, json!(key), cx);
    refresh(cx);
}

/// Selects the first enabled icon theme of `extension_id` when the current choice is built-in.
pub fn select_if_default(extension_id: &str, cx: &mut App) {
    if chosen(cx).is_some() {
        return;
    }
    let key = entries(cx).iter().find(|entry| entry.extension_id == extension_id).map(|entry| entry.key.clone());
    if let Some(key) = key {
        choose(Some(&key), cx);
    }
}

/// Updates the list of installed file icon themes from `installed` and reloads the active pack if
/// needed.
pub fn sync(api: &Rc<dyn ExtensionsApi>, installed: &[InstalledExtension], cx: &mut App) {
    let next_entries = extract_entries(installed);
    {
        let icons = cx.default_global::<FileIcons>();
        icons.api = Some(api.clone());
        icons.entries = next_entries;
        icons.previews.retain(|key, (stamp, _)| {
            icons.entries.iter().any(|entry| entry.key == *key && entry.installed_at == *stamp)
        });
    }
    refresh(cx);
}

/// Reads the installed extensions from `api` and refreshes the icon themes (mirrors `themes::reload`).
#[cfg(test)]
pub fn reload(api: &Rc<dyn ExtensionsApi>, cx: &mut App) -> Task<Result<(), String>> {
    let api = api.clone();
    let list = api.installed();
    cx.spawn(async move |cx| {
        let list = list.await?;
        cx.update(|cx| sync(&api, &list, cx));
        Ok(())
    })
}

fn extract_entries(installed: &[InstalledExtension]) -> Vec<FileIconEntry> {
    installed
        .iter()
        .filter(|ext| ext.enabled)
        .flat_map(|ext| {
            let manifest = &ext.manifest;
            let raw = manifest.contributes.get(KIND).and_then(Value::as_array);
            raw.into_iter().flatten().filter_map(FileIconManifest::parse).map(|item| FileIconEntry {
                key: format!("{}/{}", manifest.id, item.id),
                extension_id: manifest.id.clone(),
                id: item.id,
                name: item.name,
                path: item.path,
                credit: credit(manifest.author.as_deref(), manifest.license.as_deref()),
                installed_at: ext.installed_at,
            })
        })
        .collect()
}

fn refresh(cx: &mut App) {
    let target = chosen(cx).cloned();
    let Some(entry) = target else {
        let icons = cx.default_global::<FileIcons>();
        icons.generation += 1;
        icons.loaded = None;
        icons.active = None;
        icons.error = None;
        return;
    };

    let stamp = (entry.key.clone(), entry.installed_at);
    let already = cx.try_global::<FileIcons>().is_some_and(|icons| icons.loaded.as_ref() == Some(&stamp));
    if already {
        return;
    }

    // Reuse a preview pack if already loaded for the exact same extension version.
    let cached_preview = cx.try_global::<FileIcons>().and_then(|icons| match icons.previews.get(&entry.key) {
        Some((s, PreviewState::Ready(pack))) if *s == entry.installed_at => Some(pack.clone()),
        _ => None,
    });
    if let Some(pack) = cached_preview {
        let icons = cx.default_global::<FileIcons>();
        icons.generation += 1;
        icons.loaded = Some(stamp);
        icons.active = Some(pack);
        icons.error = None;
        return;
    }

    let api = {
        let icons = cx.default_global::<FileIcons>();
        icons.generation += 1;
        icons.loaded = Some(stamp.clone());
        icons.active = None;
        icons.error = None;
        icons.api.clone()
    };
    let Some(api) = api else { return };
    let generation = cx.global::<FileIcons>().generation;
    let key = entry.key.clone();
    let read = api.read_file(entry.extension_id, entry.path);
    cx.spawn(async move |cx| {
        let result = match read.await {
            Ok(text) => cx.background_executor().spawn(async move { IconPack::parse(&text).map(Arc::new) }).await,
            Err(error) => Err(error),
        };
        cx.update(|cx| {
            let icons = cx.default_global::<FileIcons>();
            if icons.generation != generation {
                return;
            }
            match result {
                Ok(pack) => {
                    icons.active = Some(pack.clone());
                    icons.error = None;
                    icons.previews.insert(key, (stamp.1, PreviewState::Ready(pack)));
                }
                Err(error) => {
                    eprintln!("파일 아이콘 테마 {key}을(를) 불러오지 못했어요: {error}");
                    icons.active = None;
                    icons.error = Some(format!("파일 아이콘을 불러오지 못했어요: {error}"));
                }
            }
        });
    })
    .detach();
}

/// Ensures the preview icons for an installed `entry` are loaded (e.g. for its extension page).
pub fn ensure_preview(entry: &FileIconEntry, cx: &mut App) {
    let key = entry.key.clone();
    let stamp = entry.installed_at;
    if let Some(icons) = cx.try_global::<FileIcons>() {
        if icons.loaded.as_ref().is_some_and(|(k, s)| k == &key && *s == stamp) && icons.active.is_some() {
            return;
        }
        if icons.previews.get(&key).is_some_and(|(s, _)| *s == stamp) {
            return;
        }
    }
    let api = {
        let icons = cx.default_global::<FileIcons>();
        let Some(api) = icons.api.clone() else { return };
        icons.previews.insert(key.clone(), (stamp, PreviewState::Loading));
        api
    };
    let read = api.read_file(entry.extension_id.clone(), entry.path.clone());
    cx.spawn(async move |cx| {
        let result = match read.await {
            Ok(text) => cx.background_executor().spawn(async move { IconPack::parse(&text).map(Arc::new) }).await,
            Err(error) => Err(error),
        };
        cx.update(|cx| {
            let icons = cx.default_global::<FileIcons>();
            let still_same = icons.entries.iter().any(|e| e.key == key && e.installed_at == stamp);
            if !still_same {
                return;
            }
            let next = match result {
                Ok(pack) => PreviewState::Ready(pack),
                Err(error) => {
                    eprintln!("파일 아이콘 미리보기 {key}을(를) 불러오지 못했어요: {error}");
                    PreviewState::Failed(format!("파일 아이콘을 불러오지 못했어요: {error}"))
                }
            };
            icons.previews.insert(key, (stamp, next));
        });
    })
    .detach();
}

/// Returns up to 8 sample icon images for `key`, if loaded.
pub fn preview_images(key: &str, cx: &App) -> Option<Vec<Arc<Image>>> {
    let light = is_light(cx);
    let icons = cx.try_global::<FileIcons>()?;
    if icons.loaded.as_ref().is_some_and(|(k, _)| k == key)
        && let Some(pack) = &icons.active
    {
        return Some(pack.sample_images(light));
    }
    match icons.previews.get(key) {
        Some((_, PreviewState::Ready(pack))) => Some(pack.sample_images(light)),
        _ => None,
    }
}

/// Returns any error encountered when loading `key`.
pub fn preview_error<'a>(key: &str, cx: &'a App) -> Option<&'a str> {
    let icons = cx.try_global::<FileIcons>()?;
    if icons.loaded.as_ref().is_some_and(|(k, _)| k == key)
        && let Some(err) = &icons.error
    {
        return Some(err.as_str());
    }
    match icons.previews.get(key) {
        Some((_, PreviewState::Failed(err))) => Some(err.as_str()),
        _ => None,
    }
}

/// Looks up the cached [`Arc<Image>`] for `path` in the currently active icon pack.
pub fn lookup_image(path: &str, dir: bool, expanded: bool, cx: &App) -> Option<Arc<Image>> {
    let pack = cx.try_global::<FileIcons>()?.active.as_ref()?;
    pack.lookup(path, dir, expanded, is_light(cx))
}

/// Renders a file or folder icon from the active icon theme, or falls back to the built-in
/// monochrome icon produced by `fallback`.
///
/// `opacity` (e.g. `1.0`, `0.7` for inactive tabs, `0.6` for ignored tree rows) is applied only
/// to the coloured SVG icon; `fallback` carries its own monochrome colours and opacity.
pub fn element(
    path: &str,
    dir: bool,
    expanded: bool,
    size: Pixels,
    opacity: f32,
    fallback: impl Fn() -> AnyElement + 'static,
    cx: &App,
) -> AnyElement {
    let Some(image) = lookup_image(path, dir, expanded, cx) else {
        return fallback();
    };
    img(image)
        .size(size)
        .flex_none()
        .object_fit(ObjectFit::Contain)
        .when(opacity < 1.0, |el| el.opacity(opacity))
        .with_fallback(fallback)
        .into_any_element()
}

#[cfg(test)]
#[path = "file_icons_tests.rs"]
pub mod tests;
