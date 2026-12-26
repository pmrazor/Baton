//! Language servers that extensions contribute (`contributes.languageServers` of `extension.json`):
//! reading them, installing their programs into the app's data folder, and how to start them.
//! The LSP client is the native front end's (`native/crates/bridge/src/lsp`).

use std::{
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    io::{BufWriter, Read, Write},
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{
    atomic::write_atomic_bytes,
    context::Core,
    extensions::{self, is_local_host, valid_id, valid_rel_path, ExtensionManifest},
    files::FsError,
    shell_env,
};

/// Kind of contribution: key in `contributes` and in a registry entry's `kinds`.
pub const KIND: &str = "languageServers";

/// One entry of `contributes.languageServers`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerSpec {
    /// Unique within the extension, `[a-z0-9-]+`.
    pub id: String,
    pub name: String,
    pub languages: Vec<ServerLanguage>,
    /// Files that mark a project's root, e.g. `Cargo.toml`.
    #[serde(default)]
    pub root_markers: Vec<String>,
    pub command: ServerCommand,
    /// How Baton can install the program; `None`: only the one on this computer is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<ServerInstall>,
    /// Sent as `initializationOptions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initialization_options: Option<Value>,
    /// Answers `workspace/configuration`: an object by section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
    /// Tell the server that snippets are supported: some offer completion only then. They are
    /// inserted as plain text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub snippets: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerLanguage {
    /// LSP `languageId`, e.g. `typescriptreact`.
    pub id: String,
    /// With the dot, lower case: `.rs`.
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub filenames: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerCommand {
    /// A program name to look for on the PATH, never a path.
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum ServerInstall {
    /// npm packages with exact versions; `bin` is the command one of them provides, run with `node`.
    Npm { packages: BTreeMap<String, String>, bin: String },
    /// A released program by platform: `macos-aarch64`, `macos-x86_64`, `linux-x86_64`, `linux-aarch64`, `windows-x86_64`.
    Download { version: String, targets: BTreeMap<String, DownloadTarget> },
    /// `go install <module>@<version>`.
    Go { module: String, version: String, bin: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DownloadTarget {
    /// https only.
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub archive: Archive,
    /// The program's path in the archive; for `gz` and `none`, the name to give the file.
    pub bin: String,
    /// Arguments for Baton's own downloaded copy; when non-empty, replaces `command.args`
    /// and expands `{dir}` and `{cache}` placeholders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Archive {
    None,
    Gz,
    TarGz,
    Zip,
}

/// Where a server's program would come from now. Baton's own copy goes before the one on the PATH.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerSource {
    /// Installed by Baton. `outdated`: the manifest asks for another version.
    Installed { version: String, outdated: bool },
    /// Found on the PATH.
    System { path: PathBuf },
    Missing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerStatus {
    /// The extension that contributes it.
    pub extension: String,
    pub spec: ServerSpec,
    /// The extension is in use.
    pub enabled: bool,
    pub source: ServerSource,
    /// Baton can install it on this platform.
    pub can_install: bool,
    /// Why it can't be installed now, e.g. that Node.js is missing; Korean, for the user.
    pub blocked: Option<String>,
    /// Bytes to download, if known.
    pub size: Option<u64>,
}

/// How to start a server.
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

// ---------- constants & persisted metadata ----------

const SERVERS_DIR: &str = "language-servers";
const CACHE_DIR: &str = "language-server-cache";
const INSTALLED_FILE: &str = "installed.json";
const MAX_DOWNLOAD_BYTES: u64 = 500 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 10_000;
const MAX_DOWNLOAD_ARGS: usize = 64;
const MAX_DOWNLOAD_ARG_BYTES: usize = 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const INSTALL_CMD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);
const STDERR_TAIL_BYTES: usize = 4096;
const PLATFORMS: &[&str] = &["macos-aarch64", "macos-x86_64", "linux-x86_64", "linux-aarch64", "windows-x86_64"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct InstalledMeta {
    version: String,
    kind: InstalledKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum InstalledKind {
    /// Direct executable relative to the server folder (`Download` / `Go`).
    /// When `args` is non-empty, it replaces `command.args` and expands `{dir}`/`{cache}`.
    Bin {
        path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
    },
    /// JS entrypoint relative to the server folder (`Npm`), launched with `node <script> <args>`.
    Node { script: String },
}

// ---------- concurrency lock per (data_dir, extension, server) ----------

type ServerKey = (PathBuf, String, String);

fn in_flight() -> &'static Mutex<HashSet<ServerKey>> {
    static LOCK: OnceLock<Mutex<HashSet<ServerKey>>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(HashSet::new()))
}

struct InFlightGuard(ServerKey);

impl InFlightGuard {
    fn acquire(data_dir: &Path, extension: &str, server: &str) -> Result<Self, FsError> {
        let key = (data_dir.to_path_buf(), extension.to_string(), server.to_string());
        let mut set = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        if !set.insert(key.clone()) {
            return Err(FsError::conflict("이미 이 언어 서버를 설치하거나 삭제하고 있어요."));
        }
        Ok(Self(key))
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut set = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.0);
    }
}

// ---------- validation & parsing ----------

fn npm_package_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(@[a-z0-9-~][a-z0-9-._~]*/)?[a-z0-9-~][a-z0-9-._~]*$").unwrap())
}

fn npm_version_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$").unwrap())
}

fn go_version_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^v\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+incompatible)?$").unwrap()
    })
}

/// LSP language ids may have dots, e.g. `go.mod`.
fn valid_language_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'_' | b'+'))
}

fn valid_program_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name == name.trim()
        && !name.starts_with('-')
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

fn valid_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_download_url(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw) else { return false };
    let host = parsed.host_str().unwrap_or("");
    match parsed.scheme() {
        "https" => !host.is_empty(),
        "http" => is_local_host(host),
        _ => false,
    }
}

fn valid_npm_package(name: &str) -> bool {
    !name.is_empty() && name.len() <= 214 && npm_package_re().is_match(name)
}

fn valid_npm_version(version: &str) -> bool {
    npm_version_re().is_match(version)
}

fn valid_go_module(module: &str) -> bool {
    if module.is_empty()
        || module.len() > 256
        || module.starts_with('-')
        || module.starts_with('/')
        || module.ends_with('/')
    {
        return false;
    }
    if !module
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~' | b'/'))
    {
        return false;
    }
    let mut segments = module.split('/');
    let Some(first) = segments.next() else { return false };
    if first.is_empty() || first == "." || first == ".." || first.starts_with('-') || !first.contains('.') {
        return false;
    }
    segments.all(|s| !s.is_empty() && s != "." && s != ".." && !s.starts_with('-'))
}

fn valid_go_version(version: &str) -> bool {
    go_version_re().is_match(version)
}

fn validate_spec(spec: &ServerSpec) -> Result<(), String> {
    if !valid_id(&spec.id) {
        return Err(format!("id {:?} 형식이 올바르지 않아요.", spec.id));
    }
    if spec.name.trim().is_empty() {
        return Err("name이 비어 있어요.".into());
    }
    if spec.languages.is_empty() {
        return Err("languages가 비어 있어요.".into());
    }
    for (i, lang) in spec.languages.iter().enumerate() {
        if !valid_language_id(&lang.id) {
            return Err(format!("languages[{i}].id {:?} 형식이 올바르지 않아요.", lang.id));
        }
        if lang.extensions.is_empty() && lang.filenames.is_empty() {
            return Err(format!("languages[{i}]에 extensions 또는 filenames가 필요해요."));
        }
        for ext in &lang.extensions {
            if ext.len() < 2
                || !ext.starts_with('.')
                || ext.contains('/')
                || ext.contains('\\')
                || ext.contains('\0')
                || ext.bytes().any(|b| b.is_ascii_whitespace())
            {
                return Err(format!("languages[{i}].extensions {ext:?} 형식이 올바르지 않아요."));
            }
        }
        for fname in &lang.filenames {
            if fname.trim().is_empty() || fname.contains('/') || fname.contains('\\') || fname.contains('\0') {
                return Err(format!("languages[{i}].filenames {fname:?} 형식이 올바르지 않아요."));
            }
        }
    }
    for marker in &spec.root_markers {
        if marker.trim().is_empty() || marker.contains('\0') {
            return Err(format!("rootMarkers {marker:?} 형식이 올바르지 않아요."));
        }
    }
    if !valid_program_name(&spec.command.program) {
        return Err(format!("command.program {:?} 형식이 올바르지 않아요.", spec.command.program));
    }
    if let Some(install) = &spec.install {
        match install {
            ServerInstall::Npm { packages, bin } => {
                if packages.is_empty() {
                    return Err("install.npm.packages가 비어 있어요.".into());
                }
                for (pkg, ver) in packages {
                    if !valid_npm_package(pkg) {
                        return Err(format!("npm 패키지 이름 {pkg:?} 형식이 올바르지 않아요."));
                    }
                    if !valid_npm_version(ver) {
                        return Err(format!("npm 패키지 {pkg}의 버전 {ver:?}은 정확한 버전이어야 해요."));
                    }
                }
                if !valid_program_name(bin) {
                    return Err(format!("install.npm.bin {bin:?} 형식이 올바르지 않아요."));
                }
            }
            ServerInstall::Download { version, targets } => {
                if version.is_empty()
                    || version.len() > 64
                    || version.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
                {
                    return Err(format!("install.download.version {version:?} 형식이 올바르지 않아요."));
                }
                if targets.is_empty() {
                    return Err("install.download.targets가 비어 있어요.".into());
                }
                for (plat, target) in targets {
                    if !PLATFORMS.contains(&plat.as_str()) {
                        return Err(format!("지원하지 않는 플랫폼 키예요: {plat:?}"));
                    }
                    if !valid_download_url(&target.url) {
                        return Err(format!("다운로드 주소가 올바르지 않아요 ({plat}): {:?}", target.url));
                    }
                    if !valid_sha256(&target.sha256) {
                        return Err(format!("sha256 형식이 올바르지 않아요 ({plat})."));
                    }
                    if target.size == 0 || target.size > MAX_DOWNLOAD_BYTES {
                        return Err(format!("다운로드 크기({})가 허용 범위를 벗어났어요 ({plat}).", target.size));
                    }
                    if !valid_rel_path(&target.bin) {
                        return Err(format!("bin 경로가 올바르지 않아요 ({plat}): {:?}", target.bin));
                    }
                    if target.args.len() > MAX_DOWNLOAD_ARGS {
                        return Err(format!(
                            "다운로드 인자가 너무 많아요 ({plat}): 최대 {MAX_DOWNLOAD_ARGS}개예요."
                        ));
                    }
                    for arg in &target.args {
                        if arg.len() > MAX_DOWNLOAD_ARG_BYTES || arg.contains('\0') {
                            return Err(format!("다운로드 인자 형식이 올바르지 않아요 ({plat})."));
                        }
                    }
                }
            }
            ServerInstall::Go { module, version, bin } => {
                if !valid_go_module(module) {
                    return Err(format!("go 모듈 경로 {module:?} 형식이 올바르지 않아요."));
                }
                if !valid_go_version(version) {
                    return Err(format!("go 버전 {version:?} 형식이 올바르지 않아요."));
                }
                if !valid_program_name(bin) {
                    return Err(format!("install.go.bin {bin:?} 형식이 올바르지 않아요."));
                }
            }
        }
    }
    Ok(())
}

/// Parses and validates `contributes.languageServers`. Invalid entries are skipped with `eprintln!`.
fn parse_specs(ext_id: &str, contributes: &Map<String, Value>) -> Vec<ServerSpec> {
    let Some(raw) = contributes.get(KIND) else {
        return Vec::new();
    };
    let Some(items) = raw.as_array() else {
        eprintln!("확장 {ext_id}: contributes.{KIND}가 배열이 아니어서 건너뛰어요.");
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (idx, item) in items.iter().enumerate() {
        let spec: ServerSpec = match serde_json::from_value(item.clone()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("확장 {ext_id}: {KIND}[{idx}]를 읽지 못해 건너뛰어요: {e}");
                continue;
            }
        };
        if let Err(reason) = validate_spec(&spec) {
            eprintln!("확장 {ext_id}: {KIND}[{idx}] ({}) 건너뛰어요: {reason}", spec.id);
            continue;
        }
        if !seen.insert(spec.id.clone()) {
            eprintln!("확장 {ext_id}: {KIND}[{idx}] id {:?}가 중복되어 건너뛰어요.", spec.id);
            continue;
        }
        out.push(spec);
    }
    out
}

fn spec_version(install: &ServerInstall) -> String {
    match install {
        ServerInstall::Npm { packages, .. } => {
            packages.iter().map(|(k, v)| format!("{k}@{v}")).collect::<Vec<_>>().join(", ")
        }
        ServerInstall::Download { version, .. } => version.clone(),
        ServerInstall::Go { version, .. } => version.clone(),
    }
}

fn current_platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("macos-aarch64"),
        ("macos", "x86_64") => Some("macos-x86_64"),
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("linux", "aarch64") => Some("linux-aarch64"),
        ("windows", "x86_64") => Some("windows-x86_64"),
        _ => None,
    }
}

// ---------- paths & storage helpers ----------

fn servers_root(data_dir: &Path) -> PathBuf {
    data_dir.join(SERVERS_DIR)
}

fn server_dir(data_dir: &Path, extension: &str, server: &str) -> PathBuf {
    servers_root(data_dir).join(extension).join(server)
}

fn cache_root(data_dir: &Path) -> PathBuf {
    data_dir.join(CACHE_DIR)
}

fn server_cache_dir(data_dir: &Path, extension: &str, server: &str) -> PathBuf {
    cache_root(data_dir).join(extension).join(server)
}

fn project_cache_dir(data_dir: &Path, extension: &str, server: &str, root: &Path) -> PathBuf {
    use std::fmt::Write as _;
    let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        let _ = write!(hex, "{b:02x}");
    }
    server_cache_dir(data_dir, extension, server).join(hex)
}

/// Expands `{dir}` and `{cache}` placeholders in one pass so substituted paths are never rescanned.
/// Returns the expanded `OsString` and whether `{cache}` appeared.
fn expand_arg(raw: &str, dir: &Path, cache: &Path) -> (OsString, bool) {
    let mut out = OsString::with_capacity(raw.len());
    let mut used_cache = false;
    let mut rest = raw;
    while !rest.is_empty() {
        match (rest.find("{dir}"), rest.find("{cache}")) {
            (Some(d), Some(c)) if d < c => {
                out.push(&rest[..d]);
                out.push(dir.as_os_str());
                rest = &rest[d + "{dir}".len()..];
            }
            (_, Some(c)) => {
                out.push(&rest[..c]);
                out.push(cache.as_os_str());
                used_cache = true;
                rest = &rest[c + "{cache}".len()..];
            }
            (Some(d), None) => {
                out.push(&rest[..d]);
                out.push(dir.as_os_str());
                rest = &rest[d + "{dir}".len()..];
            }
            (None, None) => {
                out.push(rest);
                break;
            }
        }
    }
    (out, used_cache)
}

fn remove_server_cache(data_dir: &Path, extension: &str, server: &str) {
    let ext_cache = cache_root(data_dir).join(extension);
    let _ = trash_and_remove(&ext_cache.join(server), server);
    cleanup_leftovers(&ext_cache, Some(server));
    let _ = std::fs::remove_dir(&ext_cache);
}

fn random_hex() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("OS random source");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn read_installed(dir: &Path) -> Option<InstalledMeta> {
    let bytes = std::fs::read(dir.join(INSTALLED_FILE)).ok()?;
    let meta: InstalledMeta = serde_json::from_slice(&bytes).ok()?;
    let rel = match &meta.kind {
        InstalledKind::Bin { path, .. } => path.as_str(),
        InstalledKind::Node { script } => script.as_str(),
    };
    if !valid_rel_path(rel) {
        return None;
    }
    let full = dir.join(rel);
    if !full.is_file() {
        return None;
    }
    Some(meta)
}

fn load_extension_spec(data_dir: &Path, extension: &str, server: &str) -> Result<ServerSpec, FsError> {
    if !valid_id(extension) || !valid_id(server) {
        return Err(FsError::invalid_path("올바르지 않은 확장 또는 언어 서버 id예요."));
    }
    let manifest_path = data_dir.join("extensions").join(extension).join("extension.json");
    let bytes = std::fs::read(&manifest_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            FsError::not_found("설치된 확장을 찾을 수 없어요.")
        } else {
            FsError::io(format!("확장 정보를 읽지 못했어요: {e}"))
        }
    })?;
    let manifest: ExtensionManifest =
        serde_json::from_slice(&bytes).map_err(|e| FsError::invalid_path(format!("extension.json을 읽지 못했어요: {e}")))?;
    if manifest.id != extension {
        return Err(FsError::invalid_path("확장 id가 일치하지 않아요."));
    }
    parse_specs(extension, &manifest.contributes)
        .into_iter()
        .find(|s| s.id == server)
        .ok_or_else(|| FsError::not_found("확장에서 해당 언어 서버를 찾을 수 없어요."))
}

/// Removes stale `.tmp-<server>-*`, `.old-<server>-*`, `.trash-*` folders inside `ext_dir`.
/// Only touches `.tmp`/`.old` belonging to `server` so concurrent installs of sibling servers stay untouched.
fn cleanup_leftovers(ext_dir: &Path, server: Option<&str>) {
    let Ok(rd) = std::fs::read_dir(ext_dir) else { return };
    let tmp_prefix = server.map(|s| format!(".tmp-{s}-"));
    let old_prefix = server.map(|s| format!(".old-{s}-"));
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let remove = name.starts_with(".trash-")
            || tmp_prefix.as_deref().is_some_and(|p| name.starts_with(p))
            || old_prefix.as_deref().is_some_and(|p| name.starts_with(p));
        if remove {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Renames `dir` to a sibling `.trash-<label>-<random>` first, then deletes best effort
/// (on Windows a running server's files may be locked and will be swept later).
fn trash_and_remove(dir: &Path, label: &str) -> Result<(), FsError> {
    if !dir.exists() {
        return Ok(());
    }
    let Some(parent) = dir.parent() else {
        return Ok(());
    };
    let trash = parent.join(format!(".trash-{label}-{}", random_hex()));
    match std::fs::rename(dir, &trash) {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(&trash);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => std::fs::remove_dir_all(dir)
            .map_err(|e| FsError::io(format!("언어 서버를 삭제하지 못했어요: {e}"))),
    }
}

/// Atomically swaps `tmp_dir` into `target_dir`, keeping the previous version intact on failure.
fn swap_in(tmp_dir: &Path, target_dir: &Path, server: &str) -> Result<(), FsError> {
    let parent = target_dir.parent().ok_or_else(|| FsError::io("설치 경로가 올바르지 않아요."))?;
    let old_dir = parent.join(format!(".old-{server}-{}", random_hex()));
    let io = |e: std::io::Error| FsError::io(format!("언어 서버를 설치하지 못했어요: {e}"));
    let had_old = target_dir.exists();
    if had_old {
        if let Err(e) = std::fs::rename(target_dir, &old_dir) {
            let _ = std::fs::remove_dir_all(tmp_dir);
            return Err(io(e));
        }
    }
    if let Err(e) = std::fs::rename(tmp_dir, target_dir) {
        if had_old {
            let _ = std::fs::rename(&old_dir, target_dir);
        }
        let _ = std::fs::remove_dir_all(tmp_dir);
        return Err(io(e));
    }
    if had_old && std::fs::remove_dir_all(&old_dir).is_err() {
        let trash = parent.join(format!(".trash-{server}-{}", random_hex()));
        let _ = std::fs::rename(&old_dir, &trash);
    }
    Ok(())
}

/// Called by `extensions::ext_uninstall` to remove `<data>/language-servers/<extension>`
/// and `<data>/language-server-cache/<extension>`.
pub(crate) fn remove_extension_servers(data_dir: &Path, extension: &str) {
    if !valid_id(extension) {
        return;
    }
    let root = servers_root(data_dir);
    let _ = trash_and_remove(&root.join(extension), extension);
    cleanup_leftovers(&root, None);
    let c_root = cache_root(data_dir);
    let _ = trash_and_remove(&c_root.join(extension), extension);
    cleanup_leftovers(&c_root, None);
}

// ---------- PATH lookup, stubs & process helpers ----------

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata().is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn pathext_list(pathext_override: Option<&str>) -> Vec<String> {
    let raw = pathext_override
        .map(String::from)
        .or_else(|| std::env::var("PATHEXT").ok())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    raw.split(';')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.starts_with('.') && s.len() > 1)
        .collect()
}

fn candidates_on_path_with(program: &str, path_env: Option<&OsStr>, windows_mode: bool, pathext: Option<&str>) -> Vec<PathBuf> {
    let Some(dirs) = path_env else { return Vec::new() };
    let mut out = Vec::new();
    let exts = if windows_mode { pathext_list(pathext) } else { Vec::new() };
    let has_known_ext = windows_mode
        && Path::new(program)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| {
                let dotted = format!(".{}", e.to_ascii_lowercase());
                exts.iter().any(|x| x == &dotted)
            });

    for dir in std::env::split_paths(dirs) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if windows_mode {
            if has_known_ext {
                let cand = dir.join(program);
                if cand.is_file() {
                    out.push(cand);
                }
            } else {
                for ext in &exts {
                    let cand = dir.join(format!("{program}{ext}"));
                    if cand.is_file() {
                        out.push(cand);
                    }
                }
                let bare = dir.join(program);
                if bare.is_file() {
                    out.push(bare);
                }
            }
        } else {
            let cand = dir.join(program);
            if is_executable_file(&cand) {
                out.push(cand);
            }
        }
    }
    out
}

fn candidates_on_path(program: &str, path_env: Option<&OsStr>) -> Vec<PathBuf> {
    candidates_on_path_with(program, path_env, cfg!(windows), None)
}

fn find_first_on_path(program: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    candidates_on_path(program, path_env).into_iter().next()
}

fn is_cmd_or_bat(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

/// Extracts a JS entrypoint from a standard Windows npm `.cmd` shim (e.g. `npm.cmd` or a global npm bin shim)
/// so we can launch `node <js>` directly without `cmd.exe /c`.
fn unwrap_npm_cmd_shim(cmd_path: &Path) -> Option<PathBuf> {
    let dir = cmd_path.parent()?;
    let text = std::fs::read_to_string(cmd_path).ok()?;
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        for marker in ["%dp0%\\", "%~dp0\\", "%dp0%/", "%~dp0/"] {
            let mut search_from = 0;
            while let Some(pos) = lower[search_from..].find(marker) {
                let start = search_from + pos + marker.len();
                let rest = &line[start..];
                let end = rest
                    .find(|c: char| c == '"' || c == '\'' || c.is_ascii_whitespace() || c == '%')
                    .unwrap_or(rest.len());
                let rel_raw = &rest[..end];
                search_from = start + end;
                if rel_raw.is_empty() || rel_raw.contains('\0') {
                    continue;
                }
                let rel_norm = rel_raw.replace('\\', "/");
                let lower_rel = rel_norm.to_ascii_lowercase();
                if !(lower_rel.ends_with(".js") || lower_rel.ends_with(".mjs") || lower_rel.ends_with(".cjs")) {
                    continue;
                }
                if !valid_rel_path(&rel_norm) {
                    continue;
                }
                let candidate = dir.join(&rel_norm);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Resolves how to spawn a Windows PATH executable (`.exe`, npm `.cmd` shim, or arbitrary `.cmd`/`.bat`).
/// Preferentially unwraps npm `.cmd` shims to `node <js>` (no `cmd.exe /c`); falls back to `cmd.exe /D /C`
/// for generic batch files that Windows `CreateProcess` cannot run directly.
fn resolve_windows_command(
    program_path: PathBuf,
    args: &[OsString],
    path_env: Option<&OsStr>,
    windows_mode: bool,
) -> (PathBuf, Vec<OsString>) {
    if !windows_mode || !is_cmd_or_bat(&program_path) {
        return (program_path, args.to_vec());
    }
    if let Some(script) = unwrap_npm_cmd_shim(&program_path) {
        let sibling_node = program_path
            .parent()
            .map(|d| d.join(if windows_mode { "node.exe" } else { "node" }))
            .filter(|p| p.is_file());
        let node = sibling_node.or_else(|| {
            candidates_on_path_with("node", path_env, windows_mode, None)
                .into_iter()
                .find(|p| !is_cmd_or_bat(p))
        });
        if let Some(node_path) = node {
            let mut full_args = Vec::with_capacity(args.len() + 1);
            full_args.push(script.into_os_string());
            full_args.extend(args.iter().cloned());
            return (node_path, full_args);
        }
    }
    // Generic `.cmd`/`.bat` files cannot be spawned directly by CreateProcess on Windows.
    let mut full_args = Vec::with_capacity(args.len() + 3);
    full_args.push(OsString::from("/D"));
    full_args.push(OsString::from("/C"));
    full_args.push(program_path.into_os_string());
    full_args.extend(args.iter().cloned());
    (PathBuf::from("cmd.exe"), full_args)
}

enum CmdError {
    Spawn(std::io::Error),
    Timeout,
}

async fn read_tail<R: tokio::io::AsyncRead + Unpin>(mut reader: R, cap: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > cap * 2 {
            let drain = buf.len() - cap;
            buf.drain(..drain);
        }
    }
    if buf.len() > cap {
        let drain = buf.len() - cap;
        buf.drain(..drain);
    }
    buf
}

async fn run_command(
    program: &Path,
    args: &[OsString],
    cwd: Option<&Path>,
    path_env: Option<&OsStr>,
    extra_env: &[(&str, OsString)],
    timeout: Duration,
) -> Result<std::process::Output, CmdError> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    shell_env::clean_command(cmd.as_std_mut());
    if let Some(p) = path_env {
        cmd.env("PATH", p);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    cmd.creation_flags(crate::acp::CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(CmdError::Spawn)?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_task = tokio::spawn(async move {
        match stdout_pipe {
            Some(s) => read_tail(s, STDERR_TAIL_BYTES).await,
            None => Vec::new(),
        }
    });
    let err_task = tokio::spawn(async move {
        match stderr_pipe {
            Some(s) => read_tail(s, STDERR_TAIL_BYTES).await,
            None => Vec::new(),
        }
    });

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout = out_task.await.unwrap_or_default();
            let stderr = err_task.await.unwrap_or_default();
            Ok(std::process::Output { status, stdout, stderr })
        }
        Ok(Err(e)) => {
            let _ = child.kill().await;
            out_task.abort();
            err_task.abort();
            Err(CmdError::Spawn(e))
        }
        Err(_) => {
            let _ = child.kill().await;
            out_task.abort();
            err_task.abort();
            Err(CmdError::Timeout)
        }
    }
}

fn format_stderr_tail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return String::new();
    }
    let start = lines.len().saturating_sub(12);
    lines[start..].join("\n")
}

fn is_rustup_proxy(candidate: &Path) -> bool {
    if let Ok(target) = std::fs::read_link(candidate) {
        if target
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("rustup") || n.eq_ignore_ascii_case("rustup.exe"))
        {
            return true;
        }
    }
    let Some(dir) = candidate.parent() else { return false };
    let rustup_name = if cfg!(windows) { "rustup.exe" } else { "rustup" };
    let sibling = dir.join(rustup_name);
    let (Ok(cm), Ok(sm)) = (std::fs::metadata(candidate), std::fs::metadata(&sibling)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if cm.dev() == sm.dev() && cm.ino() == sm.ino() {
            return true;
        }
        cm.is_file() && sm.is_file() && cm.len() > 100_000 && cm.len() == sm.len()
    }
    #[cfg(not(unix))]
    {
        cm.is_file() && sm.is_file() && cm.len() > 0 && cm.len() == sm.len()
    }
}

async fn rustup_has_rust_analyzer(candidate: &Path, path_env: Option<&OsStr>) -> bool {
    let sibling = candidate
        .parent()
        .map(|d| d.join(if cfg!(windows) { "rustup.exe" } else { "rustup" }))
        .filter(|p| is_executable_file(p));
    let Some(rustup) = sibling.or_else(|| find_first_on_path("rustup", path_env)) else {
        return false;
    };
    let args = [OsString::from("which"), OsString::from("rust-analyzer")];
    run_command(&rustup, &args, None, path_env, &[], PROBE_TIMEOUT)
        .await
        .is_ok_and(|out| out.status.success())
}

#[cfg(target_os = "macos")]
async fn macos_usr_bin_present(program: &str, path_env: Option<&OsStr>) -> bool {
    let ok_select = run_command(
        Path::new("/usr/bin/xcode-select"),
        &[OsString::from("-p")],
        None,
        path_env,
        &[],
        PROBE_TIMEOUT,
    )
    .await
    .is_ok_and(|out| out.status.success());
    if !ok_select {
        return false;
    }
    run_command(
        Path::new("/usr/bin/xcrun"),
        &[OsString::from("--find"), OsString::from(program)],
        None,
        path_env,
        &[],
        PROBE_TIMEOUT,
    )
    .await
    .is_ok_and(|out| out.status.success())
}

async fn find_system_program(program: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    for cand in candidates_on_path(program, path_env) {
        if program == "rust-analyzer" && is_rustup_proxy(&cand) {
            if !rustup_has_rust_analyzer(&cand, path_env).await {
                continue;
            }
            return Some(cand);
        }
        #[cfg(target_os = "macos")]
        if cand.parent() == Some(Path::new("/usr/bin")) && !macos_usr_bin_present(program, path_env).await {
            continue;
        }
        return Some(cand);
    }
    None
}

// ---------- download & safe archive extraction ----------

fn download_client() -> Result<reqwest::Client, FsError> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        let ok = attempt.previous().len() < 5
            && (attempt.url().scheme() == "https"
                || (attempt.url().scheme() == "http" && attempt.url().host_str().is_some_and(is_local_host)));
        if ok {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(DOWNLOAD_READ_TIMEOUT)
        .redirect(policy)
        .user_agent("Baton-extensions")
        .build()
        .map_err(|e| FsError::io(format!("네트워크를 준비하지 못했어요: {e}")))
}

async fn stream_verified_download(url: &str, dest: &Path, expected_size: u64, expected_sha256: &str) -> Result<(), FsError> {
    if expected_size == 0 || expected_size > MAX_DOWNLOAD_BYTES {
        return Err(FsError::invalid_path("허용되지 않은 다운로드 크기예요."));
    }
    let client = download_client()?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| FsError::io(format!("다운로드하지 못했어요: {e}")))?;
    if !resp.status().is_success() {
        return Err(FsError::io(format!("다운로드하지 못했어요 (HTTP {}).", resp.status().as_u16())));
    }
    let file = std::fs::File::create(dest).map_err(|e| FsError::io(format!("임시 파일을 만들지 못했어요: {e}")))?;
    let mut writer = BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| FsError::io(format!("다운로드 중 오류가 발생했어요: {e}")))?
    {
        total = total.saturating_add(chunk.len() as u64);
        if total > expected_size || total > MAX_DOWNLOAD_BYTES {
            return Err(FsError::io("다운로드 파일이 예상보다 커요."));
        }
        hasher.update(&chunk);
        writer
            .write_all(&chunk)
            .map_err(|e| FsError::io(format!("임시 파일에 쓰지 못했어요: {e}")))?;
    }
    writer
        .flush()
        .map_err(|e| FsError::io(format!("임시 파일을 저장하지 못했어요: {e}")))?;
    drop(writer);

    if total != expected_size {
        return Err(FsError::io(format!("다운로드한 파일 크기가 달라요 (예상 {expected_size}, 실제 {total}).")));
    }
    let actual: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if actual != expected_sha256 {
        return Err(FsError::io("다운로드한 파일이 변조되었거나 손상되었어요."));
    }
    Ok(())
}

/// Validates and normalizes a relative archive path into safe path components (no root, no `..`, no prefix, no `\0`).
fn safe_archive_rel_path(path: &Path, reject_backslash: bool) -> Result<PathBuf, FsError> {
    if reject_backslash && path.to_string_lossy().contains('\\') {
        return Err(FsError::invalid_path("아카이브에 올바르지 않은 경로가 포함되어 있어요."));
    }
    if path.to_string_lossy().contains('\0') {
        return Err(FsError::invalid_path("아카이브에 올바르지 않은 경로가 포함되어 있어요."));
    }
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => clean.push(part),
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => {
                return Err(FsError::invalid_path(format!(
                    "아카이브에 안전하지 않은 경로가 포함되어 있어요: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(clean)
}

/// Verifies that a symlink at `link_rel` (relative to root) pointing to `target` cannot escape the root.
fn validate_symlink_target(link_rel: &Path, target: &Path) -> Result<(), FsError> {
    if target.as_os_str().is_empty() || target.to_string_lossy().contains('\0') {
        return Err(FsError::invalid_path("아카이브에 올바르지 않은 링크가 포함되어 있어요."));
    }
    if target.is_absolute() {
        return Err(FsError::invalid_path("아카이브에 절대 경로 링크가 포함되어 있어요."));
    }
    let mut depth: isize = link_rel
        .parent()
        .map(|p| p.components().filter(|c| matches!(c, Component::Normal(_))).count() as isize)
        .unwrap_or(0);
    for comp in target.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return Err(FsError::invalid_path("아카이브에 폴더 밖을 가리키는 링크가 포함되어 있어요."));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(FsError::invalid_path("아카이브에 절대 경로 링크가 포함되어 있어요."));
            }
        }
    }
    Ok(())
}

/// Ensures no existing path component between `root` and `rel` (inclusive) is a symlink.
fn ensure_no_symlink_components(root: &Path, rel: &Path) -> Result<(), FsError> {
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                if meta.file_type().is_symlink() {
                    return Err(FsError::invalid_path("아카이브가 심볼릭 링크를 통해 파일을 덮어쓰려 해요."));
                }
            }
        }
    }
    Ok(())
}

fn copy_capped<R: Read, W: Write>(reader: &mut R, writer: &mut W, total: &mut u64, limit: u64) -> Result<(), FsError> {
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| FsError::io(format!("압축을 풀지 못했어요: {e}")))?;
        if n == 0 {
            return Ok(());
        }
        *total = total.saturating_add(n as u64);
        if *total > limit {
            return Err(FsError::io("압축을 푼 크기가 허용 한도를 초과해요."));
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| FsError::io(format!("파일을 쓰지 못했어요: {e}")))?;
    }
}

fn set_executable_if_unix(path: &Path) -> Result<(), FsError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| FsError::io(format!("실행 권한을 설정하지 못했어요: {e}")))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn set_safe_unix_mode(path: &Path, raw_mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if raw_mode & 0o111 != 0 { 0o755 } else { 0o644 };
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (path, raw_mode);
}

fn extract_archive(downloaded: &Path, dest_root: &Path, archive: Archive, bin_rel: &str, unpacked_limit: u64) -> Result<(), FsError> {
    if !valid_rel_path(bin_rel) {
        return Err(FsError::invalid_path("올바르지 않은 실행 파일 경로예요."));
    }
    match archive {
        Archive::None => {
            let bin_dest = dest_root.join(bin_rel);
            if let Some(parent) = bin_dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| FsError::io(format!("폴더를 만들지 못했어요: {e}")))?;
            }
            std::fs::rename(downloaded, &bin_dest)
                .map_err(|e| FsError::io(format!("실행 파일을 옮기지 못했어요: {e}")))?;
            set_executable_if_unix(&bin_dest)?;
        }
        Archive::Gz => {
            let file = std::fs::File::open(downloaded).map_err(|e| FsError::io(format!("파일을 열지 못했어요: {e}")))?;
            let mut decoder = flate2::read::GzDecoder::new(file);
            let bin_dest = dest_root.join(bin_rel);
            if let Some(parent) = bin_dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| FsError::io(format!("폴더를 만들지 못했어요: {e}")))?;
            }
            let out_file =
                std::fs::File::create(&bin_dest).map_err(|e| FsError::io(format!("파일을 만들지 못했어요: {e}")))?;
            let mut writer = BufWriter::new(out_file);
            let mut total = 0u64;
            copy_capped(&mut decoder, &mut writer, &mut total, unpacked_limit)?;
            writer.flush().map_err(|e| FsError::io(format!("파일을 저장하지 못했어요: {e}")))?;
            let _ = std::fs::remove_file(downloaded);
            set_executable_if_unix(&bin_dest)?;
        }
        Archive::TarGz => {
            extract_tar_gz(downloaded, dest_root, unpacked_limit)?;
            let _ = std::fs::remove_file(downloaded);
        }
        Archive::Zip => {
            extract_zip(downloaded, dest_root, unpacked_limit)?;
            let _ = std::fs::remove_file(downloaded);
        }
    }

    // Confirm the declared `bin` exists inside `dest_root` (no symlink escape) and is executable.
    let bin_path = dest_root.join(bin_rel);
    let canon_root = std::fs::canonicalize(dest_root)
        .map_err(|e| FsError::io(format!("설치 폴더를 확인하지 못했어요: {e}")))?;
    let canon_bin = std::fs::canonicalize(&bin_path)
        .map_err(|_| FsError::not_found(format!("압축을 푼 뒤 실행 파일을 찾을 수 없어요: {bin_rel}")))?;
    if !canon_bin.starts_with(&canon_root) || !canon_bin.is_file() {
        return Err(FsError::invalid_path(format!("실행 파일 경로가 올바르지 않아요: {bin_rel}")));
    }
    set_executable_if_unix(&canon_bin)?;
    Ok(())
}

fn extract_tar_gz(downloaded: &Path, dest_root: &Path, unpacked_limit: u64) -> Result<(), FsError> {
    let file = std::fs::File::open(downloaded).map_err(|e| FsError::io(format!("아카이브를 열지 못했어요: {e}")))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);
    let entries = archive
        .entries()
        .map_err(|e| FsError::io(format!("tar 아카이브를 읽지 못했어요: {e}")))?;

    let mut count = 0usize;
    let mut total_unpacked = 0u64;

    for entry in entries {
        count += 1;
        if count > MAX_ARCHIVE_ENTRIES {
            return Err(FsError::invalid_path("아카이브의 파일 수가 너무 많아요."));
        }
        let mut entry = entry.map_err(|e| FsError::io(format!("tar 항목을 읽지 못했어요: {e}")))?;
        let raw_path = entry
            .path()
            .map_err(|e| FsError::invalid_path(format!("tar 경로를 읽지 못했어요: {e}")))?;
        let rel = safe_archive_rel_path(&raw_path, true)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let dest = dest_root.join(&rel);
        let entry_type = entry.header().entry_type();

        if entry_type.is_dir() {
            ensure_no_symlink_components(dest_root, &rel)?;
            std::fs::create_dir_all(&dest).map_err(|e| FsError::io(format!("폴더를 만들지 못했어요: {e}")))?;
        } else if entry_type.is_file() {
            ensure_no_symlink_components(dest_root, &rel)?;
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| FsError::io(format!("폴더를 만들지 못했어요: {e}")))?;
            }
            let mode = entry.header().mode().unwrap_or(0o644);
            let out_file =
                std::fs::File::create(&dest).map_err(|e| FsError::io(format!("파일을 만들지 못했어요: {e}")))?;
            let mut writer = BufWriter::new(out_file);
            copy_capped(&mut entry, &mut writer, &mut total_unpacked, unpacked_limit)?;
            writer.flush().map_err(|e| FsError::io(format!("파일을 저장하지 못했어요: {e}")))?;
            set_safe_unix_mode(&dest, mode);
        } else if entry_type.is_symlink() {
            let link_target = entry
                .link_name()
                .map_err(|e| FsError::invalid_path(format!("심볼릭 링크를 읽지 못했어요: {e}")))?
                .ok_or_else(|| FsError::invalid_path("심볼릭 링크 대상이 비어 있어요."))?;
            validate_symlink_target(&rel, &link_target)?;
            ensure_no_symlink_components(dest_root, &rel)?;
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| FsError::io(format!("폴더를 만들지 못했어요: {e}")))?;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link_target, &dest)
                .map_err(|e| FsError::io(format!("심볼릭 링크를 만들지 못했어요: {e}")))?;
        } else if entry_type.is_hard_link() {
            let link_target = entry
                .link_name()
                .map_err(|e| FsError::invalid_path(format!("하드 링크를 읽지 못했어요: {e}")))?
                .ok_or_else(|| FsError::invalid_path("하드 링크 대상이 비어 있어요."))?;
            let target_rel = safe_archive_rel_path(&link_target, true)?;
            if target_rel.as_os_str().is_empty() {
                return Err(FsError::invalid_path("하드 링크 대상이 올바르지 않아요."));
            }
            ensure_no_symlink_components(dest_root, &target_rel)?;
            ensure_no_symlink_components(dest_root, &rel)?;
            let target_abs = dest_root.join(&target_rel);
            if !target_abs.is_file() {
                return Err(FsError::invalid_path("하드 링크 대상 파일이 없어요."));
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| FsError::io(format!("폴더를 만들지 못했어요: {e}")))?;
            }
            std::fs::hard_link(&target_abs, &dest)
                .map_err(|e| FsError::io(format!("하드 링크를 만들지 못했어요: {e}")))?;
        } else {
            return Err(FsError::invalid_path("아카이브에 지원하지 않는 항목이 포함되어 있어요."));
        }
    }
    Ok(())
}

fn extract_zip(downloaded: &Path, dest_root: &Path, unpacked_limit: u64) -> Result<(), FsError> {
    let file = std::fs::File::open(downloaded).map_err(|e| FsError::io(format!("zip 파일을 열지 못했어요: {e}")))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| FsError::io(format!("zip 아카이브를 읽지 못했어요: {e}")))?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(FsError::invalid_path("아카이브의 파일 수가 너무 많아요."));
    }

    let mut total_unpacked = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| FsError::io(format!("zip 항목을 읽지 못했어요: {e}")))?;
        let Some(enclosed) = entry.enclosed_name() else {
            return Err(FsError::invalid_path("zip에 안전하지 않은 경로가 포함되어 있어요."));
        };
        let rel = safe_archive_rel_path(&enclosed, false)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let dest = dest_root.join(&rel);

        if entry.is_symlink() {
            let mut raw = Vec::new();
            entry
                .take(4097)
                .read_to_end(&mut raw)
                .map_err(|e| FsError::io(format!("zip 링크를 읽지 못했어요: {e}")))?;
            if raw.len() > 4096 {
                return Err(FsError::invalid_path("zip 심볼릭 링크가 너무 길어요."));
            }
            let target_str =
                String::from_utf8(raw).map_err(|_| FsError::invalid_path("zip 심볼릭 링크가 올바르지 않아요."))?;
            let link_target = PathBuf::from(&target_str);
            validate_symlink_target(&rel, &link_target)?;
            ensure_no_symlink_components(dest_root, &rel)?;
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| FsError::io(format!("폴더를 만들지 못했어요: {e}")))?;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link_target, &dest)
                .map_err(|e| FsError::io(format!("심볼릭 링크를 만들지 못했어요: {e}")))?;
        } else if entry.is_dir() {
            ensure_no_symlink_components(dest_root, &rel)?;
            std::fs::create_dir_all(&dest).map_err(|e| FsError::io(format!("폴더를 만들지 못했어요: {e}")))?;
        } else {
            ensure_no_symlink_components(dest_root, &rel)?;
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| FsError::io(format!("폴더를 만들지 못했어요: {e}")))?;
            }
            let mode = entry.unix_mode().unwrap_or(0o644);
            let out_file =
                std::fs::File::create(&dest).map_err(|e| FsError::io(format!("파일을 만들지 못했어요: {e}")))?;
            let mut writer = BufWriter::new(out_file);
            copy_capped(&mut entry, &mut writer, &mut total_unpacked, unpacked_limit)?;
            writer.flush().map_err(|e| FsError::io(format!("파일을 저장하지 못했어요: {e}")))?;
            set_safe_unix_mode(&dest, mode);
        }
    }
    Ok(())
}

// ---------- npm & go installers ----------

fn normalize_npm_bin_rel(pkg_name: &str, raw_bin: &str) -> Result<String, FsError> {
    if raw_bin.is_empty() || raw_bin.starts_with('/') || raw_bin.contains('\\') || raw_bin.contains('\0') {
        return Err(FsError::invalid_path(format!("npm bin 경로가 올바르지 않아요: {raw_bin}")));
    }
    let mut parts: Vec<&str> = vec!["node_modules"];
    parts.extend(pkg_name.split('/'));
    for seg in raw_bin.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains(':') {
            return Err(FsError::invalid_path(format!("npm bin 경로가 올바르지 않아요: {raw_bin}")));
        }
        parts.push(seg);
    }
    let joined = parts.join("/");
    if !valid_rel_path(&joined) {
        return Err(FsError::invalid_path(format!("npm bin 경로가 올바르지 않아요: {joined}")));
    }
    Ok(joined)
}

fn resolve_npm_bin(tmp_dir: &Path, packages: &BTreeMap<String, String>, bin: &str) -> Result<String, FsError> {
    let canon_root = std::fs::canonicalize(tmp_dir)
        .map_err(|e| FsError::io(format!("임시 폴더를 확인하지 못했어요: {e}")))?;
    for pkg in packages.keys() {
        let mut pkg_json = tmp_dir.join("node_modules");
        for seg in pkg.split('/') {
            pkg_json.push(seg);
        }
        pkg_json.push("package.json");
        let Ok(bytes) = std::fs::read(&pkg_json) else { continue };
        let Ok(val) = serde_json::from_slice::<Value>(&bytes) else { continue };
        let found_rel = match val.get("bin") {
            Some(Value::String(s)) => {
                let unscoped = pkg.rsplit('/').next().unwrap_or(pkg);
                (unscoped == bin).then_some(s.as_str())
            }
            Some(Value::Object(map)) => map.get(bin).and_then(Value::as_str),
            _ => None,
        };
        if let Some(raw_rel) = found_rel {
            let rel = normalize_npm_bin_rel(pkg, raw_rel)?;
            let full = tmp_dir.join(&rel);
            let canon = std::fs::canonicalize(&full)
                .map_err(|_| FsError::not_found(format!("npm 실행 파일을 찾을 수 없어요: {rel}")))?;
            if !canon.starts_with(&canon_root) || !canon.is_file() {
                return Err(FsError::invalid_path("npm 실행 파일이 설치 폴더 밖에 있어요."));
            }
            return Ok(rel);
        }
    }
    Err(FsError::not_found(format!("설치된 npm 패키지에서 '{bin}' 실행 파일을 찾지 못했어요.")))
}

async fn install_npm(
    tmp_dir: &Path,
    packages: &BTreeMap<String, String>,
    bin: &str,
    path_env: Option<&OsStr>,
) -> Result<InstalledMeta, FsError> {
    let _node = find_first_on_path("node", path_env)
        .ok_or_else(|| FsError::not_found("Node.js가 필요해요. Node.js(node, npm)를 먼저 설치해 주세요."))?;
    let npm = find_first_on_path("npm", path_env)
        .ok_or_else(|| FsError::not_found("Node.js가 필요해요. Node.js(node, npm)를 먼저 설치해 주세요."))?;

    let pkg_json = serde_json::json!({
        "private": true,
        "dependencies": packages,
    });
    let pkg_bytes = serde_json::to_vec_pretty(&pkg_json).map_err(|e| FsError::io(e.to_string()))?;
    write_atomic_bytes(&tmp_dir.join("package.json"), &pkg_bytes)
        .map_err(|e| FsError::io(format!("package.json을 쓰지 못했어요: {e}")))?;

    let npm_args: Vec<OsString> = ["install", "--ignore-scripts", "--no-audit", "--no-fund", "--omit=dev"]
        .into_iter()
        .map(OsString::from)
        .collect();
    let (program, args) = resolve_windows_command(npm, &npm_args, path_env, cfg!(windows));

    let out = run_command(&program, &args, Some(tmp_dir), path_env, &[], INSTALL_CMD_TIMEOUT)
        .await
        .map_err(|e| match e {
            CmdError::Spawn(err) => FsError::io(format!("npm을 실행하지 못했어요: {err}")),
            CmdError::Timeout => FsError::io("npm 설치 시간이 10분을 초과했어요."),
        })?;
    if !out.status.success() {
        let tail = format_stderr_tail(&out.stderr);
        let msg = if tail.is_empty() {
            format!("npm 설치에 실패했어요 (종료 코드 {:?}).", out.status.code())
        } else {
            format!("npm 설치에 실패했어요:\n{tail}")
        };
        return Err(FsError::io(msg));
    }

    let tmp_owned = tmp_dir.to_path_buf();
    let pkgs_owned = packages.clone();
    let bin_owned = bin.to_string();
    let script = tokio::task::spawn_blocking(move || resolve_npm_bin(&tmp_owned, &pkgs_owned, &bin_owned))
        .await
        .map_err(|e| FsError::io(e.to_string()))??;

    Ok(InstalledMeta {
        version: spec_version(&ServerInstall::Npm { packages: packages.clone(), bin: bin.to_string() }),
        kind: InstalledKind::Node { script },
    })
}

async fn install_go(
    tmp_dir: &Path,
    module: &str,
    version: &str,
    bin: &str,
    path_env: Option<&OsStr>,
) -> Result<InstalledMeta, FsError> {
    let go = find_first_on_path("go", path_env)
        .ok_or_else(|| FsError::not_found("Go가 필요해요. Go를 먼저 설치해 주세요."))?;
    let gobin = tmp_dir.join("bin");
    std::fs::create_dir_all(&gobin).map_err(|e| FsError::io(format!("bin 폴더를 만들지 못했어요: {e}")))?;

    let args = [OsString::from("install"), OsString::from(format!("{module}@{version}"))];
    let extra_env = [("GOBIN", gobin.clone().into_os_string())];
    let out = run_command(&go, &args, Some(tmp_dir), path_env, &extra_env, INSTALL_CMD_TIMEOUT)
        .await
        .map_err(|e| match e {
            CmdError::Spawn(err) => FsError::io(format!("go를 실행하지 못했어요: {err}")),
            CmdError::Timeout => FsError::io("go 설치 시간이 10분을 초과했어요."),
        })?;
    if !out.status.success() {
        let tail = format_stderr_tail(&out.stderr);
        let msg = if tail.is_empty() {
            format!("go install에 실패했어요 (종료 코드 {:?}).", out.status.code())
        } else {
            format!("go install에 실패했어요:\n{tail}")
        };
        return Err(FsError::io(msg));
    }

    let exe_name = if cfg!(windows) {
        let with_exe = format!("{bin}.exe");
        if gobin.join(&with_exe).is_file() { with_exe } else { bin.to_string() }
    } else {
        bin.to_string()
    };
    let bin_path = gobin.join(&exe_name);
    if !bin_path.is_file() {
        return Err(FsError::not_found(format!("go install 뒤 '{exe_name}' 실행 파일을 찾지 못했어요.")));
    }
    set_executable_if_unix(&bin_path)?;

    Ok(InstalledMeta {
        version: version.to_string(),
        kind: InstalledKind::Bin { path: format!("bin/{exe_name}"), args: Vec::new() },
    })
}

async fn install_download(
    tmp_dir: &Path,
    version: &str,
    targets: &BTreeMap<String, DownloadTarget>,
    platform: Option<&str>,
) -> Result<InstalledMeta, FsError> {
    let target = platform
        .and_then(|p| targets.get(p))
        .ok_or_else(|| FsError::invalid_path("이 운영체제에서는 자동 설치를 지원하지 않아요."))?;
    let download_file = tmp_dir.join(".download");
    stream_verified_download(&target.url, &download_file, target.size, &target.sha256).await?;

    let tmp_owned = tmp_dir.to_path_buf();
    let archive = target.archive;
    let bin = target.bin.clone();
    tokio::task::spawn_blocking(move || extract_archive(&download_file, &tmp_owned, archive, &bin, MAX_UNPACKED_BYTES))
        .await
        .map_err(|e| FsError::io(e.to_string()))??;

    Ok(InstalledMeta {
        version: version.to_string(),
        kind: InstalledKind::Bin { path: target.bin.clone(), args: target.args.clone() },
    })
}

// ---------- core implementations (testable without Core / process env) ----------

async fn list_servers_inner(data_dir: &Path, path_env: Option<&OsStr>, platform: Option<&str>) -> Result<Vec<ServerStatus>, FsError> {
    let ext_root = data_dir.join("extensions");
    let installed_exts = tokio::task::spawn_blocking(move || extensions::list_inner(&ext_root))
        .await
        .map_err(|e| FsError::io(e.to_string()))?;

    let has_node = find_first_on_path("node", path_env).is_some();
    let has_npm = find_first_on_path("npm", path_env).is_some();
    let has_go = find_first_on_path("go", path_env).is_some();

    let mut statuses = Vec::new();
    for ext in installed_exts {
        let specs = parse_specs(&ext.manifest.id, &ext.manifest.contributes);
        for spec in specs {
            let dir = server_dir(data_dir, &ext.manifest.id, &spec.id);
            let source = if let Some(meta) = read_installed(&dir) {
                let outdated = spec.install.as_ref().is_some_and(|i| spec_version(i) != meta.version);
                ServerSource::Installed { version: meta.version, outdated }
            } else if let Some(path) = find_system_program(&spec.command.program, path_env).await {
                ServerSource::System { path }
            } else {
                ServerSource::Missing
            };

            let (can_install, blocked, size) = match &spec.install {
                None => (false, None, None),
                Some(ServerInstall::Npm { .. }) => {
                    let blocked = (!(has_node && has_npm))
                        .then(|| "Node.js가 필요해요. Node.js(node, npm)를 먼저 설치해 주세요.".to_string());
                    (true, blocked, None)
                }
                Some(ServerInstall::Go { .. }) => {
                    let blocked = (!has_go).then(|| "Go가 필요해요. Go를 먼저 설치해 주세요.".to_string());
                    (true, blocked, None)
                }
                Some(ServerInstall::Download { targets, .. }) => match platform.and_then(|p| targets.get(p)) {
                    Some(t) => (true, None, Some(t.size)),
                    None => (false, None, None),
                },
            };

            statuses.push(ServerStatus {
                extension: ext.manifest.id.clone(),
                spec,
                enabled: ext.enabled,
                source,
                can_install,
                blocked,
                size,
            });
        }
    }
    Ok(statuses)
}

async fn install_server_inner(
    data_dir: &Path,
    extension: &str,
    server: &str,
    path_env: Option<&OsStr>,
    platform: Option<&str>,
) -> Result<(), FsError> {
    let spec = load_extension_spec(data_dir, extension, server)?;
    let install = spec
        .install
        .as_ref()
        .ok_or_else(|| FsError::invalid_path("이 언어 서버는 자동 설치를 지원하지 않아요."))?;

    let _guard = InFlightGuard::acquire(data_dir, extension, server)?;

    let ext_dir = servers_root(data_dir).join(extension);
    let target_dir = ext_dir.join(server);
    std::fs::create_dir_all(&ext_dir).map_err(|e| FsError::io(format!("언어 서버 폴더를 만들지 못했어요: {e}")))?;
    cleanup_leftovers(&ext_dir, Some(server));

    let tmp_dir = ext_dir.join(format!(".tmp-{server}-{}", random_hex()));
    std::fs::create_dir_all(&tmp_dir).map_err(|e| FsError::io(format!("임시 폴더를 만들지 못했어요: {e}")))?;

    let prepared = match install {
        ServerInstall::Download { version, targets } => install_download(&tmp_dir, version, targets, platform).await,
        ServerInstall::Npm { packages, bin } => install_npm(&tmp_dir, packages, bin, path_env).await,
        ServerInstall::Go { module, version, bin } => install_go(&tmp_dir, module, version, bin, path_env).await,
    };

    let meta = match prepared {
        Ok(m) => m,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(e);
        }
    };

    let meta_bytes = match serde_json::to_vec_pretty(&meta) {
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(FsError::io(e.to_string()));
        }
    };
    if let Err(e) = write_atomic_bytes(&tmp_dir.join(INSTALLED_FILE), &meta_bytes) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(FsError::io(format!("설치 정보를 저장하지 못했어요: {e}")));
    }

    let data_owned = data_dir.to_path_buf();
    let ext_owned = extension.to_string();
    let server_owned = server.to_string();
    tokio::task::spawn_blocking(move || {
        swap_in(&tmp_dir, &target_dir, &server_owned)?;
        remove_server_cache(&data_owned, &ext_owned, &server_owned);
        Ok(())
    })
    .await
    .map_err(|e| FsError::io(e.to_string()))?
}

fn uninstall_server_inner(data_dir: &Path, extension: &str, server: &str) -> Result<(), FsError> {
    if !valid_id(extension) || !valid_id(server) {
        return Err(FsError::invalid_path("올바르지 않은 확장 또는 언어 서버 id예요."));
    }
    let _guard = InFlightGuard::acquire(data_dir, extension, server)?;
    let ext_dir = servers_root(data_dir).join(extension);
    let target_dir = ext_dir.join(server);
    trash_and_remove(&target_dir, server)?;
    cleanup_leftovers(&ext_dir, Some(server));
    let _ = std::fs::remove_dir(&ext_dir);
    remove_server_cache(data_dir, extension, server);
    Ok(())
}

async fn launch_inner(
    data_dir: &Path,
    extension: &str,
    server: &str,
    root: &Path,
    path_env: Option<&OsStr>,
) -> Result<Launch, FsError> {
    let spec = load_extension_spec(data_dir, extension, server)?;
    let env = path_env
        .map(|p| vec![(OsString::from("PATH"), p.to_os_string())])
        .unwrap_or_default();
    let spec_args: Vec<OsString> = spec.command.args.iter().map(OsString::from).collect();

    let dir = server_dir(data_dir, extension, server);
    if let Some(meta) = read_installed(&dir) {
        return match meta.kind {
            InstalledKind::Bin { path, args: installed_args } => {
                let args = if installed_args.is_empty() {
                    spec_args
                } else {
                    let cache = project_cache_dir(data_dir, extension, server, root);
                    let mut used_cache = false;
                    let expanded: Vec<OsString> = installed_args
                        .iter()
                        .map(|raw| {
                            let (expanded, hit) = expand_arg(raw, &dir, &cache);
                            used_cache |= hit;
                            expanded
                        })
                        .collect();
                    if used_cache {
                        std::fs::create_dir_all(&cache)
                            .map_err(|e| FsError::io(format!("언어 서버 캐시 폴더를 만들지 못했어요: {e}")))?;
                    }
                    expanded
                };
                Ok(Launch { program: dir.join(path), args, env })
            }
            InstalledKind::Node { script } => {
                let node = find_first_on_path("node", path_env)
                    .ok_or_else(|| FsError::not_found("Node.js를 찾을 수 없어요. Node.js를 설치해 주세요."))?;
                let mut args = Vec::with_capacity(spec_args.len() + 1);
                args.push(dir.join(script).into_os_string());
                args.extend(spec_args);
                Ok(Launch { program: node, args, env })
            }
        };
    }

    let Some(sys_path) = find_system_program(&spec.command.program, path_env).await else {
        return Err(FsError::not_found("언어 서버가 설치되어 있지 않아요."));
    };
    let (program, args) = resolve_windows_command(sys_path, &spec_args, path_env, cfg!(windows));
    Ok(Launch { program, args, env })
}

// ---------- public API ----------

/// The servers of all installed extensions, also of those switched off.
pub async fn list_servers(core: &Core) -> Result<Vec<ServerStatus>, FsError> {
    let path_env = shell_env::path();
    list_servers_inner(core.data_dir(), path_env.as_deref(), current_platform()).await
}

/// Installs the server's program, or replaces the version that is there.
pub async fn install_server(core: &Core, extension: String, server: String) -> Result<(), FsError> {
    let path_env = shell_env::path();
    install_server_inner(core.data_dir(), &extension, &server, path_env.as_deref(), current_platform()).await
}

/// Removes Baton's own copy; a program on the PATH is never touched.
pub async fn uninstall_server(core: &Core, extension: String, server: String) -> Result<(), FsError> {
    let data_dir = core.data_dir().to_path_buf();
    tokio::task::spawn_blocking(move || uninstall_server_inner(&data_dir, &extension, &server))
        .await
        .map_err(|e| FsError::io(e.to_string()))?
}

/// How to start the server; an error when its program is missing.
///
/// On Windows, PATH hits resolved via `PATHEXT` that end in `.cmd`/`.bat` are unwrapped to
/// `node <script>` when they are standard npm shims; other batch scripts fall back to
/// `cmd.exe /D /C <script> <args>` because `CreateProcess` cannot run `.cmd`/`.bat` directly.
pub async fn launch(core: &Core, extension: String, server: String, root: &Path) -> Result<Launch, FsError> {
    let path_env = shell_env::path();
    launch_inner(core.data_dir(), &extension, &server, root, path_env.as_deref()).await
}

#[cfg(test)]
#[path = "lang_servers_tests.rs"]
mod tests;
