//! Extensions to download: a tab of the settings (`ExtensionsPanel.tsx`). Only those with themes are
//! listed: the others are grammars for the desktop app's editor, which this one can't use.

use std::{cmp::Ordering, collections::HashMap, rc::Rc};

use baton_bridge::Admin;
use baton_core::extensions::{InstalledExtension, Registry, RegistryEntry};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};
use gpui_kit_assets::IconName;
use serde_json::json;

use crate::{
    prefs::Prefs,
    settings,
    store_api::Reply,
    theme::{MONO_FONT, text, tokens},
    themes::{self, Themes},
};

pub const DEFAULT_REGISTRY: &str = "https://raw.githubusercontent.com/pmrazor/Baton/main/extensions/index.json";
/// The setting with another address, if one was entered.
pub const REGISTRY: &str = "extensionRegistry";
const THEMES: &str = "themes";

/// What the panel needs from the backend; faked in its tests.
pub trait ExtensionsApi {
    fn registry(&self, url: String) -> Reply<Result<Registry, String>>;
    fn install(&self, url: String, id: String) -> Reply<Result<(), String>>;
    fn uninstall(&self, id: String) -> Reply<Result<(), String>>;
    fn enable(&self, id: String, enabled: bool) -> Reply<Result<(), String>>;
    fn installed(&self) -> Reply<Result<Vec<InstalledExtension>, String>>;
}

impl ExtensionsApi for Admin {
    fn registry(&self, url: String) -> Reply<Result<Registry, String>> {
        Box::pin(self.fetch_registry(url))
    }
    fn install(&self, url: String, id: String) -> Reply<Result<(), String>> {
        Box::pin(self.install_extension(url, id))
    }
    fn uninstall(&self, id: String) -> Reply<Result<(), String>> {
        Box::pin(self.uninstall_extension(id))
    }
    fn enable(&self, id: String, enabled: bool) -> Reply<Result<(), String>> {
        Box::pin(self.enable_extension(id, enabled))
    }
    fn installed(&self) -> Reply<Result<Vec<InstalledExtension>, String>> {
        Box::pin(self.installed_extensions())
    }
}

/// The last list that was fetched and its address, kept until the app quits.
struct Catalog {
    url: String,
    entries: Vec<RegistryEntry>,
}

impl Global for Catalog {}

fn registry_url(cx: &App) -> String {
    Prefs::get(REGISTRY, cx).as_str().unwrap_or(DEFAULT_REGISTRY).to_owned()
}

/// The fetched list, if it is the one of the current address.
fn catalog(cx: &App) -> Option<&[RegistryEntry]> {
    let url = registry_url(cx);
    cx.try_global::<Catalog>().filter(|catalog| catalog.url == url).map(|catalog| &catalog.entries[..])
}

fn version(text: &str) -> Option<[u64; 3]> {
    let text = text.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    let mut parts = text.split(['-', '+']).next()?.split('.').map(|part| part.parse().ok());
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

/// Whether the list has a newer version; not when one of the two can't be read.
fn is_newer(listed: &str, installed: &str) -> bool {
    matches!((version(listed), version(installed)), (Some(listed), Some(installed)) if listed.cmp(&installed) == Ordering::Greater)
}

/// Whether one of the texts contains the query, in any case.
fn matches<'a>(query: &str, texts: impl IntoIterator<Item = &'a str>) -> bool {
    query.is_empty() || texts.into_iter().any(|text| text.to_lowercase().contains(query))
}

#[derive(Clone, Copy, PartialEq)]
enum Busy {
    Install,
    Uninstall,
    Toggle,
}

pub struct ExtensionsPanel {
    /// `None` in the demo.
    api: Option<Rc<dyn ExtensionsApi>>,
    address: Entity<InputState>,
    search: Entity<InputState>,
    loading: bool,
    /// Counts the fetches, so that only the last one counts.
    asked: u64,
    load_error: Option<String>,
    action_error: Option<String>,
    busy: HashMap<String, Busy>,
    /// The theme that was just installed, to say where it can be chosen.
    fresh: Option<String>,
    _subscriptions: [Subscription; 3],
}

/// What a row shows, from the manifest of an installed extension or an entry of the list.
struct Shown<'a> {
    id: &'a str,
    name: &'a str,
    version: &'a str,
    publisher: Option<&'a str>,
    description: Option<&'a str>,
    credit: String,
}

impl ExtensionsPanel {
    pub fn new(api: Option<Rc<dyn ExtensionsApi>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = registry_url(cx);
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_REGISTRY).default_value(url));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("확장 검색 (이름, 설명, 키워드…)"));
        let subscriptions = [
            cx.observe_global::<Themes>(|_, cx| cx.notify()),
            cx.subscribe_in(&address, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.refresh(window, cx);
                }
            }),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let mut this = Self {
            api,
            address,
            search,
            loading: false,
            asked: 0,
            load_error: None,
            action_error: None,
            busy: HashMap::new(),
            fresh: None,
            _subscriptions: subscriptions,
        };
        if catalog(cx).is_none() {
            this.fetch(cx);
        }
        this
    }

    /// Takes the address that was entered (none restores the default) and reads everything again.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entered = self.address.read(cx).value().trim().to_owned();
        let own = !entered.is_empty() && entered != DEFAULT_REGISTRY;
        Prefs::set(REGISTRY, own.then_some(entered).map_or(json!(null), Into::into), cx);
        let url = registry_url(cx);
        self.address.update(cx, |address, cx| address.set_value(url, window, cx));
        self.fetch(cx);
        if let Some(api) = &self.api {
            themes::reload(api, cx).detach();
        }
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        let url = registry_url(cx);
        let list = api.registry(url.clone());
        self.asked += 1;
        self.loading = true;
        self.load_error = None;
        let asked = self.asked;
        cx.spawn(async move |this, cx| {
            let list = list.await;
            let _ = this.update(cx, |this, cx| {
                if this.asked != asked {
                    return;
                }
                this.loading = false;
                match list {
                    Ok(mut list) => {
                        list.extensions.retain(|entry| entry.kinds.iter().any(|kind| kind == THEMES));
                        cx.set_global(Catalog { url, entries: list.extensions });
                    }
                    Err(error) => this.load_error = Some(format!("확장 목록을 불러오지 못했어요: {error}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Changes an installed extension, then reads them all again. `failed` begins the error message.
    fn change(&mut self, id: &str, busy: Busy, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        if self.busy.contains_key(id) {
            return;
        }
        let id = id.to_owned();
        let (work, failed) = match busy {
            Busy::Install => (api.install(registry_url(cx), id.clone()), "확장을 설치하지 못했어요"),
            Busy::Uninstall => (api.uninstall(id.clone()), "확장을 삭제하지 못했어요"),
            Busy::Toggle => {
                let on = themes::installed(cx).iter().any(|extension| extension.manifest.id == id && extension.enabled);
                (api.enable(id.clone(), !on), "확장 상태를 바꾸지 못했어요")
            }
        };
        self.action_error = None;
        self.busy.insert(id.clone(), busy);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut done = work.await;
            if done.is_ok() {
                // Even if the settings were closed meanwhile: the theme in use may have changed.
                done = cx.update(|cx| themes::reload(&api, cx)).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.busy.remove(&id);
                match done {
                    Ok(()) if busy == Busy::Install => this.fresh = Some(id),
                    Ok(()) => {}
                    Err(error) => this.action_error = Some(format!("{failed}: {error}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn row(&self, list: &'static str, shown: Shown, faded: bool, cx: &App) -> Div {
        let t = tokens(cx);
        let title = div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap(px(6.))
            .child(div().font_weight(FontWeight::MEDIUM).child(shown.name.to_owned()))
            .child(settings::note(format!("v{}", shown.version), cx).font_family(MONO_FONT))
            .children(shown.publisher.map(|publisher| settings::note(format!("· {publisher}"), cx)))
            .child(div().px(px(6.)).rounded_full().bg(t.surface_3).text_size(text(12.)).text_color(t.text_2).child("테마"));
        let selector = format!("{list}-{}", shown.id);
        let text = div()
            .flex_1()
            .min_w_0()
            .when(faded, |text| text.opacity(0.6))
            .child(title)
            .children(shown.description.map(|text| settings::note(text.to_owned(), cx)))
            .children((!shown.credit.is_empty()).then(|| settings::note(shown.credit, cx)));
        settings::list_row(cx).debug_selector(move || selector.clone()).child(text)
    }

    fn button(&self, list: &'static str, action: &'static str, id: &str, busy: Busy, cx: &Context<Self>) -> Button {
        let (name, id) = (format!("{list}-{action}-{id}"), id.to_owned());
        let selector = name.clone();
        Button::new(SharedString::from(name))
            .debug_selector(move || selector.clone())
            .small()
            .disabled(self.busy.contains_key(&id))
            .on_click(cx.listener(move |this, _, _, cx| this.change(&id, busy, cx)))
    }

    /// Installs the version in the list over the one that is there.
    fn update_button(&self, list: &'static str, id: &str, version: &str, cx: &Context<Self>) -> Button {
        let label = match self.busy.get(id) {
            Some(Busy::Install) => "업데이트 중…".to_owned(),
            _ => format!("업데이트 ({version})"),
        };
        self.button(list, "update", id, Busy::Install, cx).primary().icon(Icon::new(IconName::Download)).label(label)
    }

    fn installed_row(&self, extension: &InstalledExtension, cx: &Context<Self>) -> Div {
        const LIST: &str = "installed";
        let (manifest, busy) = (&extension.manifest, self.busy.get(&extension.manifest.id));
        let id = manifest.id.clone();
        let listed = catalog(cx).into_iter().flatten().find(|entry| entry.id == id);
        let toggle = SharedString::from(format!("{LIST}-toggle-{id}"));
        let selector = toggle.to_string();
        let shown = Shown {
            id: &manifest.id,
            name: &manifest.name,
            version: &manifest.version,
            publisher: manifest.publisher.as_deref(),
            description: manifest.description.as_deref(),
            credit: themes::credit(manifest.author.as_deref(), manifest.license.as_deref()),
        };
        let delete = if busy == Some(&Busy::Uninstall) { "삭제 중…" } else { "삭제" };
        self.row(LIST, shown, !extension.enabled, cx)
            .children(
                listed
                    .filter(|entry| is_newer(&entry.version, &manifest.version))
                    .map(|entry| self.update_button(LIST, &id, &entry.version, cx)),
            )
            .child(
                div().flex_none().debug_selector(move || selector.clone()).child(
                    Checkbox::new(toggle)
                        .text_size(text(12.5))
                        .checked(extension.enabled)
                        .disabled(busy.is_some())
                        .label(if extension.enabled { "사용" } else { "사용 안 함" })
                        .on_change(cx.listener(move |this, _: &bool, _, cx| this.change(&id, Busy::Toggle, cx))),
                ),
            )
            .child(self.button(LIST, "delete", &manifest.id, Busy::Uninstall, cx).icon(Icon::new(IconName::Trash)).label(delete))
    }

    fn listed_row(&self, entry: &RegistryEntry, cx: &Context<Self>) -> Div {
        const LIST: &str = "listed";
        let there = themes::installed(cx).iter().find(|extension| extension.manifest.id == entry.id);
        let shown = Shown {
            id: &entry.id,
            name: &entry.name,
            version: &entry.version,
            publisher: entry.publisher.as_deref(),
            description: entry.description.as_deref(),
            credit: themes::credit(entry.author.as_deref(), entry.license.as_deref()),
        };
        let action = match there {
            None => {
                let label = if self.busy.contains_key(&entry.id) { "설치 중…" } else { "설치" };
                self.button(LIST, "install", &entry.id, Busy::Install, cx).primary().icon(Icon::new(IconName::Download)).label(label)
            }
            Some(there) if is_newer(&entry.version, &there.manifest.version) => self.update_button(LIST, &entry.id, &entry.version, cx),
            Some(_) => {
                let done = Button::new(SharedString::from(format!("{LIST}-done-{}", entry.id)));
                done.small().disabled(true).icon(Icon::new(IconName::Check)).label("설치됨")
            }
        };
        let fresh = there.is_some() && self.fresh.as_ref() == Some(&entry.id);
        let row = self.row(LIST, shown, false, cx).child(action);
        div().child(row).when(fresh, |row| {
            let hint = div().py(px(6.)).text_size(text(12.5)).child("설정 → 화면에서 고를 수 있어요");
            row.child(hint.debug_selector(|| "theme-installed".into()))
        })
    }

    /// The part below "확장 목록": what the registry has, and how reading it went.
    fn listed(&self, query: &str, cx: &Context<Self>) -> Div {
        let part = div();
        if self.api.is_none() {
            return part.child(settings::note("데모에서는 확장을 설치할 수 없어요.", cx));
        }
        let part = part.children(self.load_error.as_ref().map(|error| failure(error, cx).debug_selector(|| "load-error".into())));
        // After an error the last list stays, so what it has can still be looked at.
        let Some(entries) = catalog(cx) else {
            let loading = settings::note("확장 목록을 불러오는 중이에요…", cx).debug_selector(|| "list-loading".into());
            return part.when(self.loading, |part| part.child(loading));
        };
        let found: Vec<_> = entries
            .iter()
            .filter(|entry| {
                let more = [&entry.description, &entry.publisher].into_iter().flatten();
                let texts = [&entry.name, &entry.id].into_iter().chain(more).chain(entry.keywords.iter().flatten());
                matches(query, texts.map(String::as_str))
            })
            .map(|entry| self.listed_row(entry, cx))
            .collect();
        if found.is_empty() {
            let text = if query.is_empty() { "사용 가능한 확장이 없어요." } else { "검색 결과가 없어요." };
            return part.child(settings::note(text, cx).debug_selector(|| "list-empty".into()));
        }
        part.children(found)
    }
}

fn failure(text: &str, cx: &App) -> Div {
    div().py(px(4.)).text_size(crate::theme::text(12.5)).text_color(tokens(cx).danger).child(text.to_owned())
}

impl Render for ExtensionsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let query = self.search.read(cx).value().trim().to_lowercase();
        let refresh = Button::new("extensions-refresh")
            .debug_selector(|| "extensions-refresh".into())
            .small()
            .icon(Icon::new(IconName::RefreshCw))
            .label(if self.loading { "불러오는 중…" } else { "새로고침" })
            .disabled(self.loading || self.api.is_none())
            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx)));
        let installed: Vec<_> =
            themes::installed(cx).iter().filter(|extension| extension.manifest.contributes.contains_key(THEMES)).collect();
        let any = !installed.is_empty();
        let found: Vec<_> = installed
            .into_iter()
            .filter(|extension| {
                let m = &extension.manifest;
                let more = [&m.description, &m.publisher].into_iter().flatten();
                matches(&query, [&m.name, &m.id].into_iter().chain(more).map(String::as_str))
            })
            .map(|extension| self.installed_row(extension, cx))
            .collect();
        div()
            // Room for the button's focus ring, which the scrolling body would cut off.
            .child(div().pt(px(3.)).pr(px(3.)).flex().items_center().justify_between().child(settings::heading("확장", cx).mt_0().mb_0()).child(refresh))
            .child(settings::note("언어별 코드 색은 기본으로 들어 있어서 테마 확장만 보여요.", cx).mt(px(4.)))
            .child(settings::note("레지스트리 URL", cx).mt(px(10.)).mb(px(4.)).text_size(text(12.)))
            .child(Input::new(&self.address).small())
            .child(
                div().mt(px(10.)).child(
                    Input::new(&self.search).focus_bordered(false).prefix(Icon::new(IconName::Search).size(px(14.)).text_color(t.muted)),
                ),
            )
            .children(self.action_error.as_ref().map(|error| failure(error, cx).debug_selector(|| "action-error".into())))
            .when(any, |panel| {
                let nothing = found.is_empty().then(|| settings::note("검색 결과가 없어요.", cx));
                panel.child(settings::heading("설치된 확장", cx)).children(nothing).children(found)
            })
            .child(settings::heading("확장 목록", cx))
            .child(self.listed(&query, cx))
    }
}

#[cfg(test)]
#[path = "settings_extensions_tests.rs"]
mod tests;
