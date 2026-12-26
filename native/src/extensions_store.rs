//! The extensions: what is installed, what the registry lists, their language servers and what is
//! being done to them. One entity (`Frame::extensions`) that the side view, the pages of single
//! extensions and the settings' tab observe, so that all of them show and do the same.
//!
//! The installed extensions themselves are kept by [`crate::themes`], which needs them for the colours.

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use baton_bridge::Admin;
use baton_core::{
    extensions::{InstalledExtension, Registry, RegistryEntry},
    lang_servers::{self, ServerInstall, ServerSource, ServerSpec, ServerStatus},
};
use baton_ext::manifest::Contributions;
use gpui::{prelude::*, *};
use gpui_component::WindowExt as _;
use serde_json::{Value, json};

use crate::{file_icons, prefs::Prefs, store_api::Reply, themes};

pub const DEFAULT_REGISTRY: &str = "https://raw.githubusercontent.com/Baton-IDE/extensions/main/index.json";
/// The default up to 0.3.4, a folder of the app's own repository; one saved as the user's choice means the default.
const OLD_REGISTRY: &str = "https://raw.githubusercontent.com/pmrazor/Baton/main/extensions/index.json";
/// The setting with another address, if one was entered.
pub const REGISTRY: &str = "extensionRegistry";
/// The sources of language servers that the user agreed to download from, by extension.
const CONSENT: &str = "languageServerDownloads";
pub const THEMES: &str = "themes";
pub const FILE_ICONS: &str = file_icons::KIND;
pub const CODE: &str = "code";
pub const VIEWS: &str = "views";
pub const COMMANDS: &str = "commands";
/// How often enabled dev extensions are checked for saved changes.
pub const DEV_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// What the extensions need from the backend; faked in the tests.
pub trait ExtensionsApi {
    fn registry(&self, url: String) -> Reply<Result<Registry, String>>;
    fn install(&self, url: String, id: String) -> Reply<Result<(), String>>;
    fn load_dev(&self, folder: String) -> Reply<Result<String, String>>;
    fn sync_dev(&self, id: String) -> Reply<Result<bool, String>>;
    fn create(&self, parent: String, id: String, name: String) -> Reply<Result<String, String>>;
    fn uninstall(&self, id: String) -> Reply<Result<(), String>>;
    fn enable(&self, id: String, enabled: bool) -> Reply<Result<(), String>>;
    fn installed(&self) -> Reply<Result<Vec<InstalledExtension>, String>>;
    fn read_file(&self, id: String, path: String) -> Reply<Result<String, String>>;
    fn servers(&self) -> Reply<Result<Vec<ServerStatus>, String>>;
    fn install_server(&self, extension: String, server: String) -> Reply<Result<(), String>>;
    fn uninstall_server(&self, extension: String, server: String) -> Reply<Result<(), String>>;
}

impl ExtensionsApi for Admin {
    fn registry(&self, url: String) -> Reply<Result<Registry, String>> {
        Box::pin(self.fetch_registry(url))
    }
    fn install(&self, url: String, id: String) -> Reply<Result<(), String>> {
        Box::pin(self.install_extension(url, id))
    }
    fn load_dev(&self, folder: String) -> Reply<Result<String, String>> {
        Box::pin(self.load_dev_extension(folder))
    }
    fn sync_dev(&self, id: String) -> Reply<Result<bool, String>> {
        Box::pin(self.sync_dev_extension(id))
    }
    fn create(&self, parent: String, id: String, name: String) -> Reply<Result<String, String>> {
        Box::pin(self.create_extension(parent, id, name))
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
    fn read_file(&self, id: String, path: String) -> Reply<Result<String, String>> {
        Box::pin(self.read_extension_file(id, path))
    }
    fn servers(&self) -> Reply<Result<Vec<ServerStatus>, String>> {
        Box::pin(self.language_servers())
    }
    fn install_server(&self, extension: String, server: String) -> Reply<Result<(), String>> {
        Box::pin(self.install_language_server(extension, server))
    }
    fn uninstall_server(&self, extension: String, server: String) -> Reply<Result<(), String>> {
        Box::pin(self.uninstall_language_server(extension, server))
    }
}

/// The language servers of the installed extensions, after the first read and after every change.
pub struct ServersChanged(pub Vec<ServerStatus>);

/// What is being done to an extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    Install,
    Update,
    Uninstall,
    Toggle,
    Download,
    RemoveServer,
    Check,
    Reload,
    /// Taking an extension that is being made out of the list.
    Unlist,
}

impl Busy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "설치 중…",
            Self::Update => "업데이트 중…",
            Self::Download => "내려받는 중…",
            Self::Uninstall | Self::RemoveServer => "삭제 중…",
            Self::Toggle => "바꾸는 중…",
            Self::Check => "확인 중…",
            Self::Reload => "불러오는 중…",
            Self::Unlist => "빼는 중…",
        }
    }
}

/// What "다시 시도" does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Retry {
    Install,
    /// These language servers.
    Download(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub text: String,
    pub retry: Option<Retry>,
}

/// What is known of one extension: from its manifest when it is installed, from the list otherwise.
#[derive(Clone, Debug, PartialEq)]
pub struct Extension {
    pub id: String,
    pub name: String,
    /// The installed one, or else the listed one.
    pub version: String,
    pub description: Option<String>,
    pub publisher: Option<String>,
    pub author: Option<String>,
    pub license: Option<String>,
    pub homepage: Option<String>,
    /// Only the list has them.
    pub keywords: Vec<String>,
    pub themes: bool,
    pub servers: bool,
    pub file_icons: bool,
    pub code: bool,
    /// Minimum Baton version required by the installable/updatable registry entry, if any.
    pub baton: Option<String>,
    /// `None`: not installed; otherwise whether it is in use.
    pub enabled: Option<bool>,
    /// The newer version that the list has for an installed one.
    pub update: Option<String>,
    /// Author's folder if loaded as a dev extension.
    pub dev_folder: Option<String>,
}

impl Extension {
    pub fn installed(&self) -> bool {
        self.enabled.is_some()
    }

    pub fn is_dev(&self) -> bool {
        self.dev_folder.is_some()
    }

    /// Notice when this extension (or its update) requires a newer Baton than the running app.
    pub fn baton_notice(&self) -> Option<String> {
        version_notice(self.baton.as_deref(), env!("CARGO_PKG_VERSION"))
    }

    /// Whether the name, the description, the publisher or a keyword has `query` (in lower case).
    pub fn matches(&self, query: &str) -> bool {
        let more = [&self.description, &self.publisher].into_iter().flatten();
        query.is_empty() || [&self.name].into_iter().chain(more).chain(&self.keywords).any(|text| text.to_lowercase().contains(query))
    }

    /// Whether a keyword is one of these file names, or the ending of one (`.rs`).
    pub fn recommended_for(&self, files: &[String]) -> bool {
        self.keywords.iter().any(|keyword| {
            let keyword = keyword.to_lowercase();
            files.iter().any(|file| {
                let file = file.to_lowercase();
                file == keyword || (keyword.starts_with('.') && file.ends_with(&keyword))
            })
        })
    }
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

/// Returns `"Baton x.y.z 이상 필요해요"` if `needed` parses as a version greater than `current`.
/// Unparsable versions are allowed (`None`).
pub fn version_notice(needed: Option<&str>, current: &str) -> Option<String> {
    let req = needed?.trim();
    if is_newer(req, current) {
        let display = req.strip_prefix('v').unwrap_or(req);
        Some(format!("Baton {display} 이상 필요해요"))
    } else {
        None
    }
}

fn shown_kind(kind: &str) -> bool {
    matches!(kind, THEMES | FILE_ICONS | CODE | VIEWS | COMMANDS) || kind == lang_servers::KIND
}

/// The `languageServers` of a manifest that can be read.
pub fn server_specs(extension: &InstalledExtension) -> Vec<ServerSpec> {
    let raw = extension.manifest.contributes.get(lang_servers::KIND).and_then(Value::as_array);
    raw.into_iter().flatten().filter_map(|spec| serde_json::from_value(spec.clone()).ok()).collect()
}

/// Whether Baton has something to download for it: the program, or with `update` another version of
/// its own copy.
fn wants_download(status: &ServerStatus, update: bool) -> bool {
    let wanted = match status.source {
        ServerSource::Missing => !update,
        ServerSource::Installed { outdated, .. } => update && outdated,
        ServerSource::System { .. } => false,
    };
    wanted && status.can_install && status.blocked.is_none()
}

/// What `std::env::consts` calls this platform is what the manifests call it.
fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The host of an https address.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// Where the program comes from: hosts, npm packages or a Go module; without versions, so that an
/// update from the same place isn't asked about again.
fn sources(spec: &ServerSpec) -> Vec<String> {
    match &spec.install {
        Some(ServerInstall::Npm { packages, .. }) => packages.keys().map(|name| format!("npm:{name}")).collect(),
        Some(ServerInstall::Download { targets, .. }) => match targets.get(&platform()) {
            Some(target) => vec![host(&target.url).to_owned()],
            None => targets.values().map(|target| host(&target.url).to_owned()).collect(),
        },
        Some(ServerInstall::Go { module, .. }) => vec![format!("go:{module}")],
        None => Vec::new(),
    }
}

/// Where the program comes from, for the user.
pub fn source_text(spec: &ServerSpec) -> String {
    match &spec.install {
        Some(ServerInstall::Npm { packages, .. }) => {
            let list = packages.iter().map(|(name, version)| format!("{name}@{version}")).collect::<Vec<_>>();
            format!("npm 패키지 {}", list.join(", "))
        }
        Some(ServerInstall::Download { version, targets }) => {
            let target = targets.get(&platform()).or_else(|| targets.values().next());
            let from = target.map_or(String::new(), |target| format!("{}에서 ", host(&target.url)));
            format!("{from}내려받는 {version} 버전")
        }
        Some(ServerInstall::Go { module, version, .. }) => format!("Go 모듈 {module}@{version}"),
        None => format!("이 컴퓨터에 설치된 {}만 사용해요", spec.command.program),
    }
}

pub fn size_text(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes >= MB { format!("약 {} MB", (bytes + MB / 2) / MB) } else { format!("약 {} KB", bytes.div_ceil(1024)) }
}

/// What the dialog before the first download says.
fn consent_text(servers: &[&ServerStatus]) -> String {
    let lines = servers.iter().map(|server| {
        let size = server.size.map_or(String::new(), |size| format!(" ({})", size_text(size)));
        format!("• {}: {}{size}", server.spec.name, source_text(&server.spec))
    });
    format!(
        "게시자가 배포하는 프로그램을 내려받아 이 컴퓨터에서 실행해요.\n{}",
        lines.collect::<Vec<_>>().join("\n")
    )
}

fn consented(extension: &str, wanted: &[String], cx: &App) -> bool {
    let choice = Prefs::get(CONSENT, cx);
    let Some(agreed) = choice[extension].as_array() else { return false };
    wanted.iter().all(|source| agreed.iter().any(|agreed| agreed.as_str() == Some(source)))
}

fn consent(extension: &str, sources: Vec<String>, cx: &mut App) {
    let mut choice = Prefs::get(CONSENT, cx);
    if !choice.is_object() {
        choice = json!({});
    }
    choice[extension] = json!(sources);
    Prefs::set(CONSENT, choice, cx);
}

pub fn registry_url(cx: &App) -> String {
    let saved = Prefs::get(REGISTRY, cx);
    saved.as_str().filter(|url| !is_default(url)).unwrap_or(DEFAULT_REGISTRY).to_owned()
}

/// Whether the address stands for the default one.
pub fn is_default(url: &str) -> bool {
    [DEFAULT_REGISTRY, OLD_REGISTRY].contains(&url)
}

pub struct ExtensionsStore {
    /// `None` in the demo and in tests of other parts.
    api: Option<Rc<dyn ExtensionsApi>>,
    /// The last list that was fetched and its address, kept until the app quits.
    catalog: Option<(String, Vec<RegistryEntry>)>,
    loading: bool,
    /// Counts the fetches, so that only the last one counts.
    fetched: u64,
    load_error: Option<String>,
    /// Counts the reads of what is installed, and which of those answers is in use.
    read: u64,
    answered: u64,
    installed_error: Option<String>,
    servers: Vec<ServerStatus>,
    busy: HashMap<String, Busy>,
    failures: HashMap<String, Failure>,
    /// Last live-sync or reload error per dev extension, cleared on the next success.
    dev_errors: HashMap<String, String>,
    /// Dev extension ids with a `sync_dev` call currently in flight.
    syncing_dev: HashSet<String>,
    /// Whether the window is currently visible (pauses live-reload polling while minimized/hidden).
    window_visible: bool,
    /// Active ~1s live-reload polling task; `None` when no enabled dev extensions exist or window is hidden.
    dev_poll: Option<Task<()>>,
}

impl Default for ExtensionsStore {
    fn default() -> Self {
        Self {
            api: None,
            catalog: None,
            loading: false,
            fetched: 0,
            load_error: None,
            read: 0,
            answered: 0,
            installed_error: None,
            servers: Vec::new(),
            busy: HashMap::new(),
            failures: HashMap::new(),
            dev_errors: HashMap::new(),
            syncing_dev: HashSet::new(),
            window_visible: true,
            dev_poll: None,
        }
    }
}

impl EventEmitter<ServersChanged> for ExtensionsStore {}

impl ExtensionsStore {
    /// Takes the backend and reads what is installed, in the background. The list of the registry is
    /// only fetched once something shows it ([`Self::ensure_catalog`]).
    pub fn connect(&mut self, api: Rc<dyn ExtensionsApi>, cx: &mut Context<Self>) {
        self.api = Some(api);
        self.reload(cx).detach();
    }

    pub fn connected(&self) -> bool {
        self.api.is_some()
    }

    /// Whether the initial read of installed extensions has completed (or no backend is connected).
    pub fn has_loaded(&self) -> bool {
        self.answered > 0 || self.api.is_none()
    }

    /// Reads the installed extensions and their language servers again.
    pub fn reload(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let Some(api) = self.api.clone() else { return Task::ready(Ok(())) };
        self.read += 1;
        let read = self.read;
        let installed = themes::reload(&api, cx);
        let servers = api.servers();
        cx.spawn(async move |this, cx| {
            let installed = installed.await;
            let servers = servers.await;
            let done = installed.clone().and(servers.as_ref().map(|_| ()).map_err(Clone::clone));
            let _ = this.update(cx, |this, cx| {
                // Not only the latest one: whoever asked goes on to use what came.
                if read <= this.answered {
                    return;
                }
                this.answered = read;
                this.installed_error = installed.err();
                if let Ok(servers) = servers {
                    this.servers = servers.clone();
                    cx.emit(ServersChanged(servers));
                }
                let list = themes::installed(cx).to_vec();
                this.dev_errors.retain(|id, _| {
                    list.iter().any(|one| one.manifest.id == *id && one.dev_folder().is_some())
                });
                file_icons::sync(&api, &list, cx);
                this.update_dev_polling(cx);
                cx.notify();
            });
            done
        })
    }

    /// Fetches the list unless the one of the current address is here or on its way.
    pub fn ensure_catalog(&mut self, cx: &mut Context<Self>) {
        if self.entries(cx).is_none() && !self.loading {
            self.fetch(cx);
        }
    }

    pub fn fetch(&mut self, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        let url = registry_url(cx);
        let list = api.registry(url.clone());
        self.fetched += 1;
        self.loading = true;
        self.load_error = None;
        let fetched = self.fetched;
        cx.spawn(async move |this, cx| {
            let list = list.await;
            let _ = this.update(cx, |this, cx| {
                if this.fetched != fetched {
                    return;
                }
                this.loading = false;
                match list {
                    Ok(mut list) => {
                        list.extensions.retain(|entry| entry.kinds.iter().any(|kind| shown_kind(kind)));
                        this.catalog = Some((url, list.extensions));
                    }
                    Err(error) => this.load_error = Some(format!("확장 목록을 불러오지 못했어요: {error}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Takes the address that was entered (none restores the default) and reads everything again.
    pub fn set_registry(&mut self, entered: &str, cx: &mut Context<Self>) {
        let entered = entered.trim();
        let own = !entered.is_empty() && !is_default(entered);
        Prefs::set(REGISTRY, own.then_some(entered).map_or(Value::Null, Into::into), cx);
        self.refresh(cx);
    }

    /// Fetches the list again and reads what is installed.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.fetch(cx);
        self.reload(cx).detach();
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn installed_error(&self) -> Option<&str> {
        self.installed_error.as_deref()
    }

    /// The fetched list, if it is the one of the current address.
    pub fn entries(&self, cx: &App) -> Option<&[RegistryEntry]> {
        let url = registry_url(cx);
        self.catalog.as_ref().filter(|(of, _)| *of == url).map(|(_, entries)| &entries[..])
    }

    fn listed(&self, id: &str, cx: &App) -> Option<&RegistryEntry> {
        self.entries(cx)?.iter().find(|entry| entry.id == id)
    }

    fn of_installed(&self, installed: &InstalledExtension, cx: &App) -> Extension {
        let manifest = &installed.manifest;
        let listed = self.listed(&manifest.id, cx);
        let dev_folder = installed.dev_folder().map(str::to_owned);
        let is_dev = dev_folder.is_some();
        Extension {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            publisher: manifest.publisher.clone(),
            author: manifest.author.clone(),
            license: manifest.license.clone(),
            homepage: manifest.homepage.clone(),
            keywords: listed.and_then(|entry| entry.keywords.clone()).unwrap_or_default(),
            themes: manifest.contributes.contains_key(THEMES),
            servers: manifest.contributes.contains_key(lang_servers::KIND),
            file_icons: manifest.contributes.contains_key(FILE_ICONS),
            code: manifest.contributes.contains_key(CODE),
            baton: if is_dev { None } else { listed.and_then(|entry| entry.baton.clone()) },
            enabled: Some(installed.enabled),
            update: if is_dev {
                None
            } else {
                listed.filter(|entry| is_newer(&entry.version, &manifest.version)).map(|entry| entry.version.clone())
            },
            dev_folder,
        }
    }

    fn from_listed(entry: &RegistryEntry) -> Extension {
        Extension {
            id: entry.id.clone(),
            name: entry.name.clone(),
            version: entry.version.clone(),
            description: entry.description.clone(),
            publisher: entry.publisher.clone(),
            author: entry.author.clone(),
            license: entry.license.clone(),
            homepage: entry.homepage.clone(),
            keywords: entry.keywords.clone().unwrap_or_default(),
            themes: entry.kinds.iter().any(|kind| kind == THEMES),
            servers: entry.kinds.iter().any(|kind| kind == lang_servers::KIND),
            file_icons: entry.kinds.iter().any(|kind| kind == FILE_ICONS),
            code: entry.kinds.iter().any(|kind| matches!(kind.as_str(), CODE | VIEWS | COMMANDS)),
            baton: entry.baton.clone(),
            enabled: None,
            update: None,
            dev_folder: None,
        }
    }

    /// The installed extensions with themes, file icons, code or language servers (plus all dev extensions);
    /// the others are grammars for the desktop app's editor, which this one can't use.
    pub fn installed(&self, cx: &App) -> Vec<Extension> {
        let shown = themes::installed(cx)
            .iter()
            .filter(|one| one.dev_folder().is_some() || one.manifest.contributes.keys().any(|kind| shown_kind(kind)));
        shown.map(|one| self.of_installed(one, cx)).collect()
    }

    /// What the list has that isn't installed.
    pub fn available(&self, cx: &App) -> Vec<Extension> {
        let installed = themes::installed(cx);
        let entries = self.entries(cx).unwrap_or_default().iter();
        let there = |entry: &&RegistryEntry| installed.iter().all(|one| one.manifest.id != entry.id);
        entries.filter(there).map(Self::from_listed).collect()
    }

    /// The extension with this id, installed or listed.
    pub fn extension(&self, id: &str, cx: &App) -> Option<Extension> {
        match themes::installed(cx).iter().find(|one| one.manifest.id == id) {
            Some(installed) => Some(self.of_installed(installed, cx)),
            None => self.listed(id, cx).map(Self::from_listed),
        }
    }

    pub fn servers_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a ServerStatus> {
        self.servers.iter().filter(move |server| server.extension == id)
    }

    /// The servers Baton can install now.
    pub fn installable(&self, id: &str) -> Vec<String> {
        self.servers_of(id).filter(|server| wants_download(server, false)).map(|server| server.spec.id.clone()).collect()
    }

    /// The servers Baton installed itself.
    pub fn removable(&self, id: &str) -> Vec<String> {
        let own = |server: &&ServerStatus| matches!(server.source, ServerSource::Installed { .. });
        self.servers_of(id).filter(own).map(|server| server.spec.id.clone()).collect()
    }

    /// Why a server of the extension can't be installed or run now.
    pub fn blocked(&self, id: &str) -> Option<&str> {
        let needed = |server: &&ServerStatus| server.extension == id && !matches!(server.source, ServerSource::System { .. });
        self.servers.iter().filter(needed).find_map(|server| server.blocked.as_deref())
    }

    pub fn busy(&self, id: &str) -> Option<Busy> {
        self.busy.get(id).copied()
    }

    pub fn failure(&self, id: &str) -> Option<&Failure> {
        self.failures.get(id)
    }

    /// Last live-sync or reload error for a dev extension, if any.
    pub fn dev_error(&self, id: &str) -> Option<&str> {
        self.dev_errors.get(id).map(String::as_str)
    }

    /// The same, or else what is wrong in the manifest of the copy that is installed.
    pub fn dev_problem(&self, id: &str, cx: &App) -> Option<String> {
        self.dev_error(id).map(str::to_owned).or_else(|| {
            let installed = themes::installed(cx).iter().find(|one| one.manifest.id == id && one.dev_folder().is_some())?;
            Contributions::read(&installed.manifest.contributes).err()
        })
    }

    /// Enabled dev extensions that should be polled for saved changes.
    pub fn enabled_dev_ids(&self, cx: &App) -> Vec<String> {
        themes::installed(cx)
            .iter()
            .filter(|one| one.enabled && one.dev_folder().is_some())
            .map(|one| one.manifest.id.clone())
            .collect()
    }

    /// Whether the live-reload polling loop is currently active.
    #[cfg(test)]
    pub fn is_polling_dev(&self) -> bool {
        self.dev_poll.is_some()
    }

    /// Tracks window visibility so live-reload polling pauses while minimized or hidden.
    pub fn set_window_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.window_visible == visible {
            return;
        }
        self.window_visible = visible;
        self.update_dev_polling(cx);
        if visible {
            for id in self.enabled_dev_ids(cx) {
                self.sync_dev(id, cx).detach();
            }
        }
    }

    fn update_dev_polling(&mut self, cx: &mut Context<Self>) {
        let should_poll = self.api.is_some() && self.window_visible && !self.enabled_dev_ids(cx).is_empty();
        if !should_poll {
            self.dev_poll = None;
            return;
        }
        if self.dev_poll.is_some() {
            return;
        }
        self.dev_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(DEV_POLL_INTERVAL).await;
                let ids = match this.update(cx, |this, cx| {
                    if !this.window_visible || this.api.is_none() {
                        this.dev_poll = None;
                        return Vec::new();
                    }
                    let ids = this.enabled_dev_ids(cx);
                    if ids.is_empty() {
                        this.dev_poll = None;
                    }
                    ids
                }) {
                    Ok(ids) if !ids.is_empty() => ids,
                    _ => break,
                };
                for id in ids {
                    let _ = this.update(cx, |this, cx| {
                        this.sync_dev(id, cx).detach();
                    });
                }
            }
        }));
    }

    /// Creates a starter extension folder at `<parent>/<id>` without loading it.
    pub fn create(&mut self, parent: String, id: String, name: String, cx: &mut Context<Self>) -> Task<Result<String, String>> {
        let Some(api) = self.api.clone() else {
            return Task::ready(Err("확장 기능이 연결되지 않았어요.".to_owned()));
        };
        let fut = api.create(parent, id, name);
        cx.spawn(async move |_, _| fut.await)
    }

    /// Loads an extension from a local folder and reloads the installed list.
    pub fn load_dev(&mut self, folder: String, cx: &mut Context<Self>) -> Task<Result<String, String>> {
        let Some(api) = self.api.clone() else {
            return Task::ready(Err("확장 기능이 연결되지 않았어요.".to_owned()));
        };
        let fut = api.load_dev(folder);
        cx.spawn(async move |this, cx| {
            let id = fut.await?;
            let reload = this.update(cx, |this, cx| {
                this.dev_errors.remove(&id);
                this.failures.remove(&id);
                this.reload(cx)
            });
            if let Ok(reload) = reload {
                let _ = reload.await;
            }
            Ok(id)
        })
    }

    /// Syncs one dev extension from its folder if anything changed; skips if a sync is already in flight.
    pub fn sync_dev(&mut self, id: String, cx: &mut Context<Self>) -> Task<Result<bool, String>> {
        let Some(api) = self.api.clone() else {
            return Task::ready(Ok(false));
        };
        if self.syncing_dev.contains(&id) || self.busy.contains_key(&id) {
            return Task::ready(Ok(false));
        }
        self.syncing_dev.insert(id.clone());
        let fut = api.sync_dev(id.clone());
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            let reload = this.update(cx, |this, cx| {
                this.syncing_dev.remove(&id);
                match &res {
                    Ok(changed) => {
                        let cleared = this.dev_errors.remove(&id).is_some();
                        if *changed {
                            return Some(this.reload(cx));
                        }
                        if cleared {
                            cx.notify();
                        }
                    }
                    // It may have been taken out of the list meanwhile.
                    Err(err) if this.enabled_dev_ids(cx).contains(&id) => {
                        if this.dev_errors.get(&id).map(String::as_str) != Some(err.as_str()) {
                            this.dev_errors.insert(id.clone(), err.clone());
                            cx.notify();
                        }
                    }
                    Err(_) => {}
                }
                None
            });
            if let Ok(Some(reload)) = reload {
                let _ = reload.await;
            }
            res
        })
    }

    /// Loads a dev extension from its folder again, whether something changed or not.
    pub fn reload_dev(&mut self, id: &str, cx: &mut Context<Self>) {
        let installed = themes::installed(cx).iter().find(|one| one.manifest.id == id);
        let Some(folder) = installed.and_then(InstalledExtension::dev_folder).map(str::to_owned) else { return };
        if self.start(id, Busy::Reload, cx).is_none() {
            return;
        }
        let load = self.load_dev(folder, cx);
        let id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let loaded = load.await;
            let _ = this.update(cx, |this, cx| {
                this.busy.remove(&id);
                if let Err(error) = loaded {
                    this.dev_errors.insert(id, error);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Marks the extension as being worked on; `None` if it is already, or without a backend.
    fn start(&mut self, id: &str, busy: Busy, cx: &mut Context<Self>) -> Option<Rc<dyn ExtensionsApi>> {
        let api = self.api.clone().filter(|_| !self.busy.contains_key(id))?;
        self.failures.remove(id);
        self.busy.insert(id.to_owned(), busy);
        cx.notify();
        Some(api)
    }

    fn end(&mut self, id: &str, done: Result<(), String>, failed: &str, retry: Option<Retry>, cx: &mut Context<Self>) -> bool {
        self.busy.remove(id);
        let ok = done.is_ok();
        if let Err(error) = done {
            self.failures.insert(id.to_owned(), Failure { text: format!("{failed}: {error}"), retry });
        }
        cx.notify();
        ok
    }

    /// Installs the listed version, over the one that is there if any, and then the language servers
    /// it needs.
    pub fn install(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.extension(id, cx).is_some_and(|one| one.baton_notice().is_some()) {
            return;
        }
        let update = themes::installed(cx).iter().any(|one| one.manifest.id == id);
        let Some(api) = self.start(id, if update { Busy::Update } else { Busy::Install }, cx) else { return };
        let work = api.install(registry_url(cx), id.to_owned());
        let id = id.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let installed = work.await;
            let mut read = Ok(());
            if installed.is_ok() {
                let Ok(reload) = this.update(cx, |this, cx| this.reload(cx)) else { return };
                read = reload.await;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                let (failed, retry) = match installed.is_ok() {
                    true => ("설치한 확장의 상태를 읽지 못했어요", None),
                    false => ("확장을 설치하지 못했어요", Some(Retry::Install)),
                };
                if this.end(&id, installed.and(read), failed, retry, cx) {
                    if !update {
                        file_icons::select_if_default(&id, cx);
                    }
                    let wanted = this.servers_of(&id).filter(|server| wants_download(server, update));
                    let wanted: Vec<_> = wanted.map(|server| server.spec.id.clone()).collect();
                    this.download(&id, wanted, window, cx);
                }
            });
        })
        .detach();
    }

    /// Installs these language servers. Asks first, unless the user agreed to download for this
    /// extension from the same places before.
    pub fn download(&mut self, id: &str, servers: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let wanted: Vec<&ServerStatus> = self.servers_of(id).filter(|server| servers.contains(&server.spec.id)).collect();
        if wanted.is_empty() || self.busy.contains_key(id) {
            return;
        }
        let from: Vec<String> = wanted.iter().flat_map(|server| sources(&server.spec)).collect();
        if !consented(id, &from, cx) {
            let name = self.extension(id, cx).map_or_else(|| id.to_owned(), |one| one.name);
            let title = SharedString::from(format!("{name} 언어 서버를 설치할까요?"));
            let text = SharedString::from(consent_text(&wanted));
            let (store, id) = (cx.weak_entity(), id.to_owned());
            // The caller may be inside something that draws the window's root.
            window.defer(cx, move |window, cx| {
                window.open_alert_dialog(cx, move |dialog, _, _| {
                    let (store, id, servers, from) = (store.clone(), id.clone(), servers.clone(), from.clone());
                    dialog
                        .centered()
                        .title(title.clone())
                        .description(text.clone())
                        .confirm()
                        .ok_text("설치")
                        .cancel_text("취소")
                        .on_ok(move |_, window, cx| {
                            consent(&id, from.clone(), cx);
                            let _ = store.update(cx, |store, cx| store.download(&id, servers.clone(), window, cx));
                            true
                        })
                });
            });
            return;
        }
        let Some(api) = self.start(id, Busy::Download, cx) else { return };
        let id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let mut done = Ok(());
            for server in &servers {
                done = api.install_server(id.clone(), server.clone()).await;
                if done.is_err() {
                    break;
                }
            }
            let Ok(reload) = this.update(cx, |this, cx| this.reload(cx)) else { return };
            let read = reload.await;
            let _ = this.update(cx, |this, cx| {
                this.end(&id, done.and(read), "언어 서버를 설치하지 못했어요", Some(Retry::Download(servers)), cx);
            });
        })
        .detach();
    }

    /// Does `work`, then reads everything again.
    fn change(
        &mut self,
        id: &str,
        busy: Busy,
        failed: &'static str,
        work: impl AsyncFnOnce(Rc<dyn ExtensionsApi>) -> Result<(), String> + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(api) = self.start(id, busy, cx) else { return };
        let id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let done = work(api).await;
            let Ok(reload) = this.update(cx, |this, cx| this.reload(cx)) else { return };
            let read = reload.await;
            let _ = this.update(cx, |this, cx| this.end(&id, done.and(read), failed, None, cx));
        })
        .detach();
    }

    /// Removes the extension, and first the language servers Baton installed for it: nothing else
    /// could remove those afterwards. The folder of one that is being made stays.
    pub fn uninstall(&mut self, id: &str, cx: &mut Context<Self>) {
        let (busy, failed) = match self.extension(id, cx).is_some_and(|one| one.is_dev()) {
            true => (Busy::Unlist, "확장을 목록에서 빼지 못했어요"),
            false => (Busy::Uninstall, "확장을 삭제하지 못했어요"),
        };
        let (extension, servers) = (id.to_owned(), self.removable(id));
        let work = async move |api: Rc<dyn ExtensionsApi>| {
            for server in servers {
                api.uninstall_server(extension.clone(), server).await?;
            }
            api.uninstall(extension).await
        };
        self.change(id, busy, failed, work, cx);
    }

    /// Turns the extension on or off.
    pub fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        let on = themes::installed(cx).iter().any(|one| one.manifest.id == id && one.enabled);
        let extension = id.to_owned();
        let work = async move |api: Rc<dyn ExtensionsApi>| api.enable(extension, !on).await;
        self.change(id, Busy::Toggle, "확장 상태를 바꾸지 못했어요", work, cx);
    }

    /// Removes Baton's own copies of these language servers.
    pub fn remove_servers(&mut self, id: &str, servers: Vec<String>, cx: &mut Context<Self>) {
        let extension = id.to_owned();
        let work = async move |api: Rc<dyn ExtensionsApi>| {
            for server in servers {
                api.uninstall_server(extension.clone(), server).await?;
            }
            Ok(())
        };
        self.change(id, Busy::RemoveServer, "언어 서버를 삭제하지 못했어요", work, cx);
    }

    /// Looks again at what stands in the way of a language server.
    pub fn check(&mut self, id: &str, cx: &mut Context<Self>) {
        let work = async |_: Rc<dyn ExtensionsApi>| Ok(());
        self.change(id, Busy::Check, "언어 서버 상태를 확인하지 못했어요", work, cx);
    }

    /// Does again what failed.
    pub fn retry(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.failures.get(id).and_then(|failure| failure.retry.clone()) {
            Some(Retry::Install) => self.install(id, window, cx),
            Some(Retry::Download(servers)) => self.download(id, servers, window, cx),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;

    #[test]
    fn versions_compare_by_number() {
        assert!(is_newer("1.10.0", "1.9.9") && is_newer("v2.0.0", "1.0.0-beta"));
        assert!(!is_newer("1.0.0", "1.0.0") && !is_newer("1.0", "0.1.0") && !is_newer("2.0.0", "next") && !is_newer("1.0.0.1", "0.1.0"));
    }

    #[test]
    fn keywords_recommend_by_file_name_or_ending() {
        let mut one = ExtensionsStore::from_listed(&RegistryEntry {
            id: "x".into(),
            name: "X".into(),
            version: "1.0.0".into(),
            description: None,
            publisher: None,
            baton: None,
            license: None,
            author: None,
            homepage: None,
            kinds: vec![lang_servers::KIND.into()],
            keywords: Some(vec!["rust".into(), ".rs".into(), "Cargo.toml".into()]),
            files: Vec::new(),
        });
        let files = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        assert!(one.recommended_for(&files(&["a.txt", "Main.RS"])) && one.recommended_for(&files(&["cargo.toml"])));
        assert!(!one.recommended_for(&files(&["rs", "a.rust", "Cargo.lock"])) && !one.recommended_for(&[]));
        one.keywords = Vec::new();
        assert!(!one.recommended_for(&files(&["main.rs"])));
    }

    #[test]
    fn sizes_and_hosts() {
        assert_eq!((size_text(100), size_text(3 * 1024 * 1024 + 700_000)), ("약 1 KB".into(), "약 4 MB".into()));
        assert_eq!(host("https://github.com/a/b.gz"), "github.com");
    }

    #[test]
    fn baton_version_requirement_text_and_code_kinds() {
        assert_eq!(version_notice(Some("0.4.0"), "0.3.4"), Some("Baton 0.4.0 이상 필요해요".into()));
        assert_eq!(version_notice(Some("v1.0.0"), "0.3.4"), Some("Baton 1.0.0 이상 필요해요".into()));
        assert_eq!(version_notice(Some("0.3.4"), "0.3.4"), None);
        assert_eq!(version_notice(Some("0.2.0"), "0.3.4"), None);
        // Unparsable versions are allowed.
        assert_eq!(version_notice(Some("next"), "0.3.4"), None);
        assert_eq!(version_notice(Some("0.4"), "0.3.4"), None);
        assert_eq!(version_notice(None, "0.3.4"), None);

        assert!(shown_kind(CODE) && shown_kind(VIEWS) && shown_kind(COMMANDS));
    }
}
