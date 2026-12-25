//! Updates of the app itself: looks for a newer release, downloads, checks its signature and installs it.
//!
//! `cargo-packager-updater` blocks, so everything runs on threads of its own. That also keeps it
//! working after [`crate::Backend::shutdown`], which on Windows comes before installing.

use std::cell::Cell;
use std::ffi::OsString;
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use cargo_packager_updater::http::{HeaderMap, HeaderValue, header};
use cargo_packager_updater::reqwest::{StatusCode, blocking::Client};
use cargo_packager_updater::semver::Version;
use cargo_packager_updater::{Config, Error, RemoteRelease, Update, UpdateFormat};

/// `plugins.updater.pubkey` of src-tauri/tauri.conf.json: both apps are signed with the same key.
const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDU5OUU4Qzk0ODc4MkU1QjIKUldTeTVZS0hsSXllV1UwU3BQdDk5VFBXTXY4NnlqME5TUXplU2tvUUhqQndIak1ob2NKd3ltTFAK";
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

const NOT_CHECKED: &str = "업데이트를 확인하지 못했어요.";
const BAD_MANIFEST: &str = "업데이트 정보를 읽지 못했어요.";
const NOT_DOWNLOADED: &str = "새 버전을 내려받지 못했어요.";
const NOT_INSTALLED: &str = "새 버전을 설치하지 못했어요.";
const READ_ONLY: &str = "지금 위치에서는 업데이트할 수 없어요. 이 앱을 응용 프로그램 폴더로 옮긴 다음 다시 열어 주세요.";

/// How the running app got onto this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// Replaces itself: a macOS app, the Windows installer, an AppImage.
    Installed,
    /// Belongs to the system's package manager; only the release page is offered.
    Package,
    /// Anything else, such as `target/release`. Never looks for updates by itself.
    Dev,
}

#[derive(Clone, Copy)]
enum Os {
    Mac,
    Windows,
    Linux,
}

const OS: Os = if cfg!(target_os = "macos") {
    Os::Mac
} else if cfg!(windows) {
    Os::Windows
} else {
    Os::Linux
};

/// What the kind of an install depends on.
struct Place<'a> {
    exe: &'a Path,
    /// `APPIMAGE` and `APPDIR`: the AppImage file and where it is mounted.
    appimage: Option<&'a Path>,
    appdir: Option<&'a Path>,
    /// The installer's `uninstall.exe` lies next to the executable.
    uninstaller: bool,
}

/// The kind, and what an update replaces: the app bundle, the installed folder or the AppImage.
fn install_kind(os: Os, place: &Place) -> (InstallKind, Option<PathBuf>) {
    let Place { exe, appimage, appdir, uninstaller } = *place;
    match os {
        Os::Mac => {
            let bundle = exe.parent().filter(|dir| dir.ends_with("Contents/MacOS")).and_then(|dir| dir.ancestors().nth(2));
            match bundle.filter(|bundle| bundle.extension().is_some_and(|ext| ext == "app")) {
                Some(bundle) => (InstallKind::Installed, Some(bundle.to_owned())),
                None => (InstallKind::Dev, None),
            }
        }
        Os::Windows if uninstaller => (InstallKind::Installed, exe.parent().map(Path::to_owned)),
        // A program started from some other AppImage inherits its variables; that one isn't ours to replace.
        Os::Linux if appdir.is_none_or(|dir| exe.starts_with(dir)) && appimage.is_some() => {
            (InstallKind::Installed, appimage.map(Path::to_owned))
        }
        Os::Linux if exe.starts_with("/usr") || exe.starts_with("/opt") => (InstallKind::Package, None),
        Os::Windows | Os::Linux => (InstallKind::Dev, None),
    }
}

fn this_install() -> (InstallKind, Option<PathBuf>) {
    let Ok(exe) = std::env::current_exe() else { return (InstallKind::Dev, None) };
    let var = |name| std::env::var_os(name).filter(|value: &OsString| !value.is_empty()).map(PathBuf::from);
    let (appimage, appdir) = (var("APPIMAGE"), var("APPDIR"));
    let appdir = appdir.map(|dir| dir.canonicalize().unwrap_or(dir));
    let uninstaller = exe.with_file_name("uninstall.exe").is_file();
    install_kind(OS, &Place { exe: &exe, appimage: appimage.as_deref(), appdir: appdir.as_deref(), uninstaller })
}

/// A newer version than the one running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub notes: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Download {
    /// Percent; `None` while the size is unknown.
    Progress(Option<u8>),
    /// The last one. After `Ok` the new version is verified and [`Updater::install`] can follow.
    Done(Result<(), String>),
}

/// A download that runs.
#[derive(Clone)]
pub struct Downloading(async_channel::Receiver<Download>);

impl Downloading {
    pub async fn next(&self) -> Download {
        self.0.recv().await.unwrap_or_else(|_| Download::Done(Err(NOT_DOWNLOADED.into())))
    }
}

#[derive(Default)]
struct Found {
    update: Option<Update>,
    package: Option<(Update, Vec<u8>)>,
}

/// Where one edition of the app gets its newer versions.
#[derive(Clone, Copy, Debug)]
pub struct Channel {
    /// The address of the release manifest.
    pub endpoint: &'static str,
    pub user_agent: &'static str,
}

/// Looks for, downloads and installs a newer version of the app. The work starts with each call and
/// goes on when the reply is dropped; replies can be awaited from any executor. Errors are for the user.
#[derive(Clone)]
pub struct Updater {
    version: String,
    endpoint: String,
    user_agent: &'static str,
    public_key: String,
    kind: InstallKind,
    /// What an update replaces.
    target: Option<PathBuf>,
    found: Arc<Mutex<Found>>,
}

impl Updater {
    /// `version` is the running app's.
    pub fn new(version: &str, channel: Channel) -> Self {
        let (kind, target) = this_install();
        Self {
            version: version.to_owned(),
            endpoint: channel.endpoint.to_owned(),
            user_agent: channel.user_agent,
            public_key: PUBLIC_KEY.to_owned(),
            kind,
            target,
            found: Arc::default(),
        }
    }

    pub fn kind(&self) -> InstallKind {
        self.kind
    }

    /// Whether [`Self::install`] starts an installer and ends this process, which then opens the new version.
    pub fn exits_to_install(&self) -> bool {
        matches!(OS, Os::Windows)
    }

    /// What to open after [`Self::install`].
    pub fn restart_path(&self) -> Option<PathBuf> {
        self.target.clone().filter(|_| !matches!(OS, Os::Windows))
    }

    /// The newer release, if there is one.
    pub fn check(&self) -> impl Future<Output = Result<Option<Release>, String>> + Send + 'static {
        let this = self.clone();
        reply(NOT_CHECKED, move || {
            let found = this.find()?;
            let release = found.as_ref().map(|(release, _)| release.clone());
            this.found().update = found.and_then(|(_, update)| update);
            Ok(release)
        })
    }

    /// Downloads what [`Self::check`] found last and checks its signature.
    pub fn download(&self) -> Downloading {
        let (tx, rx) = async_channel::unbounded();
        let this = self.clone();
        run(move || {
            let result = this.fetch(|percent| {
                let _ = tx.try_send(Download::Progress(percent));
            });
            let _ = tx.try_send(Download::Done(result));
        });
        Downloading(rx)
    }

    /// Installs what [`Self::download`] got. When it [exits](Self::exits_to_install), this only
    /// comes back with an error.
    pub fn install(&self) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let this = self.clone();
        reply(NOT_INSTALLED, move || {
            let (update, package) = this.found().package.take().ok_or(NOT_INSTALLED)?;
            check_place(&update.extract_path)?;
            let place = update.extract_path.clone();
            update.install(package).map_err(|error| install_error(&error))?;
            open_to_everyone(&place);
            Ok(())
        })
    }

    fn found(&self) -> MutexGuard<'_, Found> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads the manifest itself instead of with the crate's `check`, which can't tell "nothing
    /// released yet" from a broken server, and on Linux changes this process's environment.
    fn find(&self) -> Result<Option<(Release, Option<Update>)>, String> {
        let failed = |error| check_error(&error);
        let client = Client::builder().timeout(CHECK_TIMEOUT).build().map_err(|error| failed(error.into()))?;
        let request = client.get(&self.endpoint).header(header::ACCEPT, "application/json").header(header::USER_AGENT, self.user_agent);
        let response = request.send().map_err(|error| failed(error.into()))?;
        match response.status() {
            StatusCode::NOT_FOUND | StatusCode::NO_CONTENT => return Ok(None),
            status if !status.is_success() => return Err(format!("업데이트 서버가 응답하지 않아요 ({}).", status.as_u16())),
            _ => {}
        }
        let text = response.text().map_err(|error| failed(error.into()))?;
        let remote: RemoteRelease = serde_json::from_str(&text).map_err(|error| failed(error.into()))?;
        let current: Version = self.version.parse().map_err(|_| NOT_CHECKED)?;
        if remote.version <= current {
            return Ok(None);
        }
        let release = Release {
            version: remote.version.to_string(),
            notes: remote.notes.clone().filter(|notes| !notes.trim().is_empty()),
        };
        let update = self.target.as_ref().map(|target| self.update(&remote, target)).transpose()?;
        Ok(Some((release, update)))
    }

    /// The release's package for this computer.
    fn update(&self, remote: &RemoteRelease, target: &Path) -> Result<Update, String> {
        let missing = |error| check_error(&error);
        let platform = cargo_packager_updater::target().ok_or("이 컴퓨터에서는 업데이트할 수 없어요.")?;
        let format = remote.format(&platform).map_err(missing)?;
        // Installing would notice only after the app has shut down.
        if !matches!(
            (OS, format),
            (Os::Mac, UpdateFormat::App) | (Os::Windows, UpdateFormat::Nsis) | (Os::Linux, UpdateFormat::AppImage)
        ) {
            return Err(BAD_MANIFEST.into());
        }
        Ok(Update {
            config: Config { pubkey: self.public_key.clone(), ..Config::default() },
            body: None,
            current_version: self.version.clone(),
            version: remote.version.to_string(),
            date: remote.pub_date,
            download_url: remote.download_url(&platform).map_err(missing)?.clone(),
            signature: remote.signature(&platform).map_err(missing)?.clone(),
            target: platform,
            extract_path: target.to_owned(),
            // One for the whole download; without it, 30 seconds without any data.
            timeout: None,
            headers: HeaderMap::from_iter([(header::USER_AGENT, HeaderValue::from_static(self.user_agent))]),
            format,
        })
    }

    fn fetch(&self, progress: impl Fn(Option<u8>)) -> Result<(), String> {
        let update = self.found().update.clone().ok_or(NOT_DOWNLOADED)?;
        // Better known before a long download.
        check_place(&update.extract_path)?;
        let (received, shown) = (Cell::new(0), Cell::new(None));
        let on_chunk = |length: usize, total: Option<u64>| {
            received.set(received.get() + length as u64);
            let now = percent(received.get(), total);
            if shown.replace(Some(now)) != Some(now) {
                progress(now);
            }
        };
        let package = update.download_extended(on_chunk, || ()).map_err(|error| download_error(&error))?;
        self.found().package = Some((update, package));
        Ok(())
    }
}

fn percent(received: u64, total: Option<u64>) -> Option<u8> {
    let total = total.filter(|total| *total > 0)?;
    Some((received.saturating_mul(100) / total).min(100) as u8)
}

/// Without a thread, `work` is dropped, and with it the channel its reply comes from.
fn run(work: impl FnOnce() + Send + 'static) {
    let _ = thread::Builder::new().name("baton-update".into()).spawn(work);
}

/// `stopped` is the error when `work` ends without a result, as in a panic.
fn reply<T: Send + 'static>(
    stopped: &'static str,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> impl Future<Output = Result<T, String>> + Send + 'static {
    let (tx, rx) = async_channel::bounded(1);
    run(move || {
        let _ = tx.try_send(work());
    });
    async move { rx.recv().await.unwrap_or_else(|_| Err(stopped.into())) }
}

/// Refuses a disk image and the read-only copy macOS runs an app from until it has been moved.
fn check_place(target: &Path) -> Result<(), String> {
    if !matches!(OS, Os::Mac) {
        return Ok(());
    }
    let parent = target.parent().unwrap_or(target);
    // A lack of rights is fine: the installer asks for the administrator's password.
    let probe = parent.join(format!(".baton-update-{}", std::process::id()));
    let read_only = match std::fs::File::create_new(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            false
        }
        Err(error) => error.kind() == ErrorKind::ReadOnlyFilesystem,
    };
    if read_only || is_translocated(target) {
        return Err(READ_ONLY.into());
    }
    // The crate puts the path into a shell command that runs as the administrator.
    if target.to_string_lossy().contains(['\'', '"', '\\']) {
        return Err("이 앱이 있는 폴더 이름에 따옴표나 역슬래시가 있어서 업데이트할 수 없어요.".into());
    }
    Ok(())
}

fn is_translocated(target: &Path) -> bool {
    target.components().any(|part| part.as_os_str() == "AppTranslocation")
}

/// The new bundle was unpacked into a private temporary folder, whose rights it may have kept.
fn open_to_everyone(place: &Path) {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(place, std::fs::Permissions::from_mode(0o755));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = place;
}

fn check_error(error: &Error) -> String {
    match error {
        Error::Reqwest(error) if error.is_timeout() || error.is_connect() || error.is_request() => {
            "업데이트 서버에 연결하지 못했어요. 인터넷 연결을 확인해 주세요."
        }
        Error::Serialization(_) => BAD_MANIFEST,
        Error::TargetNotFound(_) => "이 컴퓨터에 맞는 새 버전이 아직 없어요.",
        _ => NOT_CHECKED,
    }
    .into()
}

fn download_error(error: &Error) -> String {
    match error {
        Error::Minisign(_) | Error::Base64(_) | Error::SignatureUtf8(_) => {
            "내려받은 파일의 서명이 맞지 않아서 설치하지 않았어요."
        }
        Error::Network(_) => "새 버전 파일을 찾지 못했어요. 잠시 뒤 다시 시도해 주세요.",
        Error::Reqwest(_) | Error::Io(_) => "내려받다가 연결이 끊겼어요. 인터넷 연결을 확인해 주세요.",
        _ => NOT_DOWNLOADED,
    }
    .into()
}

fn install_error(error: &Error) -> String {
    match error {
        Error::Io(error) if error.kind() == ErrorKind::PermissionDenied => {
            "이 앱이 있는 폴더에 쓸 수 없어서 설치하지 못했어요."
        }
        Error::Io(error) if error.kind() == ErrorKind::ReadOnlyFilesystem => READ_ONLY,
        Error::Io(error) if error.kind() == ErrorKind::StorageFull => "디스크에 남은 공간이 없어서 설치하지 못했어요.",
        Error::Io(error) if error.kind() == ErrorKind::CrossesDevices && matches!(OS, Os::Mac) => READ_ONLY,
        _ => NOT_INSTALLED,
    }
    .into()
}

#[cfg(test)]
#[path = "updater_tests.rs"]
mod tests;
