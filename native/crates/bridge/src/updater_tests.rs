//! The package in `fixtures/` was signed with a throwaway key, of which only the public half was kept.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_executor::block_on;
use serde_json::{Value, json};

use super::*;

const PACKAGE: &[u8] = include_bytes!("../fixtures/update.app.tar.gz");
const SIGNATURE: &str = include_str!("../fixtures/update.app.tar.gz.sig");
const KEY: &str = include_str!("../fixtures/update.pub");

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("baton-updater-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Answers every request on 127.0.0.1 with what `answer` has for its path, until the test process ends.
fn serve(answer: impl Fn(&str, &str) -> (u16, Vec<u8>) + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let own = base.clone();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
                request.push(byte[0]);
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let path = request.split(' ').nth(1).unwrap_or_default();
            let (status, body) = answer(path, &own);
            let head = format!("HTTP/1.1 {status} x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
        }
    });
    base
}

fn format() -> &'static str {
    match OS {
        Os::Mac => "app",
        Os::Windows => "nsis",
        Os::Linux => "appimage",
    }
}

fn manifest(base: &str, version: &str, signature: &str) -> Value {
    let platform = json!({ "url": format!("{base}/package"), "signature": signature, "format": format() });
    json!({
        "version": version, "notes": "고친 것들", "pub_date": "2026-12-24T09:00:00Z",
        "platforms": { cargo_packager_updater::target().unwrap(): platform },
    })
}

/// Serves the manifest and a package.
fn release(version: &'static str, signature: &'static str, package: &'static [u8]) -> String {
    serve(move |path, base| match path {
        "/latest.json" => (200, manifest(base, version, signature).to_string().into_bytes()),
        "/package" => (200, package.to_vec()),
        _ => (404, Vec::new()),
    })
}

fn updater(base: &str, target: Option<&Path>) -> Updater {
    Updater {
        version: "0.1.0".into(),
        endpoint: format!("{base}/latest.json"),
        user_agent: "Baton-test",
        public_key: KEY.into(),
        kind: if target.is_some() { InstallKind::Installed } else { InstallKind::Package },
        target: target.map(Path::to_owned),
        found: Arc::default(),
    }
}

fn download(updater: &Updater) -> (Vec<Option<u8>>, Result<(), String>) {
    let events = updater.download();
    let mut progress = Vec::new();
    loop {
        match block_on(events.next()) {
            Download::Progress(percent) => progress.push(percent),
            Download::Done(result) => return (progress, result),
        }
    }
}

/// What an update replaces, with some content.
fn installed(dir: &TempDir) -> PathBuf {
    let target = dir.0.join(if matches!(OS, Os::Mac) { "내 Baton.app" } else { "baton" });
    if matches!(OS, Os::Mac) {
        std::fs::create_dir_all(target.join("Contents/MacOS")).unwrap();
        std::fs::write(target.join("Contents/MacOS/old"), "old").unwrap();
    } else {
        std::fs::write(&target, "old").unwrap();
    }
    target
}

#[test]
fn the_kind_of_install_follows_from_where_the_app_is() {
    let kind = |os, exe: &str, appimage: Option<&str>, appdir: Option<&str>, uninstaller| {
        let place = Place { exe: Path::new(exe), appimage: appimage.map(Path::new), appdir: appdir.map(Path::new), uninstaller };
        let (kind, target) = install_kind(os, &place);
        (kind, target.map(|target| target.to_string_lossy().into_owned()))
    };
    let installed = |target: &str| (InstallKind::Installed, Some(target.to_owned()));
    let (package, dev) = ((InstallKind::Package, None), (InstallKind::Dev, None));

    let app = "/Applications/Baton Preview.app";
    assert_eq!(kind(Os::Mac, &format!("{app}/Contents/MacOS/baton-native"), None, None, false), installed(app));
    assert_eq!(kind(Os::Mac, "/src/native/target/release/baton-native", None, None, false), dev);
    assert_eq!(kind(Os::Mac, "/src/Contents/MacOS/baton-native", None, None, false), dev);
    assert_eq!(kind(Os::Mac, "/usr/local/bin/baton-native", None, None, false), dev);

    assert_eq!(kind(Os::Windows, "/Baton Preview/baton-native.exe", None, None, true), installed("/Baton Preview"));
    assert_eq!(kind(Os::Windows, "/src/target/release/baton-native.exe", None, None, false), dev);

    let (image, mount) = (Some("/home/me/Baton.AppImage"), Some("/tmp/.mount_Baton"));
    assert_eq!(kind(Os::Linux, "/tmp/.mount_Baton/usr/bin/baton-native", image, mount, false), installed(image.unwrap()));
    assert_eq!(kind(Os::Linux, "/anywhere/baton-native", image, None, false), installed(image.unwrap()));
    // Started from a terminal inside another AppImage.
    assert_eq!(kind(Os::Linux, "/src/target/release/baton-native", image, mount, false), dev);
    assert_eq!(kind(Os::Linux, "/usr/bin/baton-native", image, mount, false), package);
    assert_eq!(kind(Os::Linux, "/usr/bin/baton-native", None, None, false), package);
    assert_eq!(kind(Os::Linux, "/opt/baton/baton-native", None, None, false), package);
    assert_eq!(kind(Os::Linux, "/home/me/baton-native", None, None, false), dev);
}

#[test]
fn a_test_run_is_a_development_build() {
    let channel = Channel { endpoint: "http://127.0.0.1:1/latest.json", user_agent: "Baton-test" };
    assert_eq!(Updater::new("0.1.0", channel).kind(), InstallKind::Dev);
}

#[test]
fn the_public_key_is_the_one_of_the_shipping_app() {
    let config: Value = serde_json::from_str(include_str!("../../../../src-tauri/tauri.conf.json")).unwrap();
    assert_eq!(config["plugins"]["updater"]["pubkey"], PUBLIC_KEY);
}

#[test]
fn only_a_newer_version_is_an_update() {
    let dir = TempDir::new();
    for (version, newer) in [("0.0.9", false), ("0.1.0", false), ("0.1.0-alpha.2", false), ("0.1.1", true), ("v0.2.0-beta.1", true)] {
        let updater = updater(&release(version, SIGNATURE, PACKAGE), Some(&installed(&dir)));
        let found = block_on(updater.check()).unwrap();
        let release = Release { version: version.trim_start_matches('v').into(), notes: Some("고친 것들".into()) };
        assert_eq!(found, newer.then_some(release), "{version}");
    }
}

#[test]
fn nothing_released_yet_is_no_update_but_a_broken_server_is_an_error() {
    let check = |status: u16, body: &'static str| {
        let base = serve(move |_, _| (status, body.into()));
        block_on(updater(&base, Some(Path::new("/x"))).check())
    };
    assert_eq!(check(404, ""), Ok(None));
    assert_eq!(check(503, ""), Err("업데이트 서버가 응답하지 않아요 (503).".into()));
    assert_eq!(check(200, "<html>"), Err(BAD_MANIFEST.into()));
    assert!(block_on(updater("http://127.0.0.1:1", None).check()).unwrap_err().contains("연결"));
}

/// A shipping release has one `latest.json`, which the Tauri updater reads as well.
#[test]
fn the_manifest_shared_with_the_tauri_updater_offers_the_next_version() {
    const PLATFORMS: [(&str, &str); 4] =
        [("darwin-aarch64", "app"), ("macos-aarch64", "app"), ("windows-x86_64", "nsis"), ("linux-x86_64", "appimage")];
    let manifest = |base: &str| {
        let entry = |format| json!({ "url": format!("{base}/package"), "signature": SIGNATURE, "format": format, "extra": true });
        let platforms: serde_json::Map<_, _> = PLATFORMS.iter().map(|(name, format)| (name.to_string(), entry(*format))).collect();
        json!({
            "version": "0.3.0", "notes": "새 Baton이에요.", "pub_date": "2026-12-25T09:00:00.000Z",
            "extra": { "url": "ignored" }, "platforms": platforms,
        })
    };

    let remote: RemoteRelease = serde_json::from_value(manifest("https://example.com")).unwrap();
    for (name, format) in PLATFORMS {
        assert_eq!(remote.format(name).unwrap().to_string(), format, "{name}");
        assert_eq!(remote.download_url(name).unwrap().as_str(), "https://example.com/package");
        assert_eq!(remote.signature(name).unwrap(), SIGNATURE);
    }

    let base = serve(move |_, base| (200, manifest(base).to_string().into_bytes()));
    let platform = cargo_packager_updater::target().unwrap();
    // With a package of its own on the computers the release is for; elsewhere it is only news.
    let covered = PLATFORMS.iter().any(|(name, _)| *name == platform);
    let target = covered.then(|| Path::new("/x"));
    for (current, newer) in [("0.2.0", true), ("0.2.21", true), ("0.2.99", true), ("0.3.0", false)] {
        let mut updater = updater(&base, target);
        updater.version = current.into();
        let found = block_on(updater.check()).unwrap().map(|release| release.version);
        assert_eq!(found.as_deref(), newer.then_some("0.3.0"), "{current}");
        assert_eq!(updater.found().update.is_some(), newer && covered, "{current}");
    }
}

#[test]
fn a_release_without_this_platform_is_only_news_to_packages() {
    let base = serve(|_, _| (200, json!({ "version": "9.0.0", "platforms": {} }).to_string().into_bytes()));
    let error = block_on(updater(&base, Some(Path::new("/x"))).check()).unwrap_err();
    assert_eq!(error, "이 컴퓨터에 맞는 새 버전이 아직 없어요.");
    let packaged = updater(&base, None);
    assert_eq!(block_on(packaged.check()), Ok(Some(Release { version: "9.0.0".into(), notes: None })));
    assert!(download(&packaged).1.is_err());
}

#[test]
fn a_package_that_does_not_match_its_signature_is_refused() {
    let dir = TempDir::new();
    let target = installed(&dir);
    for (signature, package) in [(SIGNATURE, &PACKAGE[1..]), ("bm90IGEgc2lnbmF0dXJl", PACKAGE), ("?", PACKAGE)] {
        let updater = updater(&release("0.2.0", signature, package), Some(&target));
        block_on(updater.check()).unwrap();
        assert_eq!(download(&updater).1, Err("내려받은 파일의 서명이 맞지 않아서 설치하지 않았어요.".into()));
        assert_eq!(block_on(updater.install()), Err(NOT_INSTALLED.into()));
    }
    let mut other_key = updater(&release("0.2.0", SIGNATURE, PACKAGE), Some(&target));
    other_key.public_key = PUBLIC_KEY.into();
    block_on(other_key.check()).unwrap();
    assert!(download(&other_key).1.unwrap_err().contains("서명"));
}

// The Windows installer would end the test process.
#[cfg(not(windows))]
#[test]
fn a_signed_package_replaces_the_app() {
    let dir = TempDir::new();
    let target = installed(&dir);
    let updater = updater(&release("0.2.0", SIGNATURE, PACKAGE), Some(&target));
    assert!(block_on(updater.check()).unwrap().is_some());
    let (progress, result) = download(&updater);
    assert_eq!(result, Ok(()));
    assert_eq!(progress.last(), Some(&Some(100)));
    assert_eq!(block_on(updater.install()), Ok(()));
    assert_eq!(updater.restart_path(), Some(target.clone()));
    if matches!(OS, Os::Mac) {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert!(std::fs::read_to_string(target.join("Contents/MacOS/baton-native")).unwrap().contains("0.2.0"));
        assert!(!target.join("Contents/MacOS/old").exists());
        assert_eq!((mode(&target), mode(&target.join("Contents/MacOS/baton-native"))), (0o755, 0o755));
    } else {
        assert_eq!(std::fs::read(&target).unwrap(), PACKAGE);
    }
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1, "nothing is left beside it");
}

#[cfg(target_os = "macos")]
#[test]
fn a_place_that_cannot_be_updated_is_refused_before_downloading() {
    let dir = TempDir::new();
    let moved = dir.0.join("AppTranslocation/1/d/Baton Preview.app");
    std::fs::create_dir_all(&moved).unwrap();
    let updater = updater(&release("0.2.0", SIGNATURE, PACKAGE), Some(&moved));
    block_on(updater.check()).unwrap();
    assert_eq!(download(&updater), (Vec::new(), Err(READ_ONLY.into())));

    assert_eq!(check_place(Path::new("/System/Volumes/없는 곳/Baton Preview.app")), Ok(()), "only a read-only disk counts");
    assert!(check_place(&dir.0.join("it's/Baton Preview.app")).unwrap_err().contains("따옴표"));
}

#[test]
fn progress_is_a_percentage() {
    assert_eq!(percent(0, Some(200)), Some(0));
    assert_eq!(percent(199, Some(200)), Some(99));
    assert_eq!(percent(300, Some(200)), Some(100));
    assert_eq!((percent(5, None), percent(5, Some(0))), (None, None));
}
