//! Extensions being made: installs a copy of the author's folder and copies it again when something in it
//! changed. The folder itself is only ever read.

use super::{
    DEV_SOURCE, ExtensionManifest, InstalledExtension, MANIFEST_FILE, MAX_FILE_BYTES, blocking, check_app_version,
    check_id, check_rel_path, extensions_root, install_lock, load_state, place_files, read_capped, record_install,
    valid_rel_path,
};
use crate::context::Core;
use crate::files::FsError;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

const DEV_MAX_FILES: usize = 500;
const DEV_MAX_TOTAL_BYTES: u64 = 30 * 1024 * 1024;
/// Everything looked at, with what is left out: ends the walk through a folder that isn't an extension's.
const DEV_MAX_ENTRIES: usize = 5_000;
/// A build tool may still be writing until the newest change is this old.
const DEV_SETTLE: Duration = Duration::from_millis(300);
const TOO_MANY_ERROR: &str = "파일이 너무 많아요(최대 500개). 확장이 들어 있는 폴더를 직접 선택해 주세요.";
const TOO_BIG_ERROR: &str = "폴더 크기가 너무 커요(최대 30 MB). 확장이 들어 있는 폴더를 직접 선택해 주세요.";

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    path: String,
    size: u64,
    mtime: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Fingerprint {
    included: Vec<FileStamp>,
    oversized: Vec<FileStamp>,
}

/// Paths in the extension's folder and contents.
type Files = Vec<(String, Vec<u8>)>;

struct ScanResult {
    fingerprint: Fingerprint,
    newest_mtime: Option<SystemTime>,
}

#[derive(Clone)]
struct CacheEntry {
    folder: String,
    installed_at: u64,
    fingerprint: Fingerprint,
    outcome: Result<(), FsError>,
}

/// Process-wide cache of the last scanned dev-folder fingerprint per `(extensions_root, id)`.
static SYNC_CACHE: LazyLock<Mutex<HashMap<(PathBuf, String), CacheEntry>>> = LazyLock::new(Mutex::default);

pub(super) fn clear_sync_cache(root: &Path, id: &str) {
    SYNC_CACHE.lock().unwrap_or_else(|e| e.into_inner()).remove(&(root.to_path_buf(), id.to_owned()));
}

fn cache_get(root: &Path, id: &str) -> Option<CacheEntry> {
    SYNC_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&(root.to_path_buf(), id.to_owned())).cloned()
}

fn cache_set(root: &Path, id: &str, entry: CacheEntry) {
    SYNC_CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert((root.to_path_buf(), id.to_owned()), entry);
}

/// Without the `\\?\` that `canonicalize` puts before Windows paths: these are shown and stored.
fn clean_abs_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

/// Canonicalizes `path`, or its deepest existing ancestor plus the remaining tail.
fn canonicalize_or_ancestor(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(mut base) = std::fs::canonicalize(parent) {
            for part in tail.into_iter().rev() {
                base.push(part);
            }
            return base;
        }
        cur = parent;
    }
    path.to_path_buf()
}

fn is_inside(canon_folder: &Path, data_dir: &Path) -> bool {
    let canon_data = canonicalize_or_ancestor(data_dir);
    #[cfg(windows)]
    {
        let a = clean_abs_path(canon_folder).to_string_lossy().to_ascii_lowercase();
        let b = clean_abs_path(&canon_data).to_string_lossy().to_ascii_lowercase();
        let a = a.trim_end_matches(['\\', '/']);
        let b = b.trim_end_matches(['\\', '/']);
        a == b || a.starts_with(&format!("{b}\\")) || a.starts_with(&format!("{b}/"))
    }
    #[cfg(not(windows))]
    {
        canon_folder.starts_with(&canon_data)
    }
}

fn resolve_dev_folder(folder: &str, data_dir: &Path) -> Result<(PathBuf, String), FsError> {
    let raw = Path::new(folder);
    if !raw.is_absolute() {
        return Err(FsError::invalid_path("확장 폴더는 절대 경로여야 해요."));
    }
    let canon = std::fs::canonicalize(raw).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            FsError::not_found(format!("확장 폴더를 찾을 수 없어요: {folder}"))
        } else {
            FsError::io(format!("확장 폴더를 확인하지 못했어요: {e}"))
        }
    })?;
    if !canon.is_dir() {
        return Err(FsError::invalid_path(format!("폴더가 아니에요: {folder}")));
    }
    if is_inside(&canon, data_dir) {
        return Err(FsError::invalid_path("Baton 데이터 폴더 안의 폴더는 불러올 수 없어요."));
    }
    let display = clean_abs_path(&canon).to_string_lossy().into_owned();
    Ok((canon, display))
}

fn scan_dev_folder(folder: &Path) -> Result<ScanResult, FsError> {
    let mut included = Vec::new();
    let mut oversized = Vec::new();
    let mut total_bytes = 0u64;
    let mut entries = 0usize;
    let mut newest_mtime: Option<SystemTime> = None;
    let mut stack: Vec<(PathBuf, String)> = vec![(folder.to_path_buf(), String::new())];

    while let Some((dir, prefix)) = stack.pop() {
        // A folder's own time tells of files that were removed or renamed.
        newest_mtime = newest_mtime.max(std::fs::metadata(&dir).and_then(|meta| meta.modified()).ok());
        let rd = std::fs::read_dir(&dir).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::not_found(format!("확장 폴더를 찾을 수 없어요: {}", clean_abs_path(&dir).display()))
            } else {
                FsError::io(format!("확장 폴더를 읽지 못했어요: {e}"))
            }
        })?;
        for entry in rd {
            let entry = entry.map_err(|e| FsError::io(format!("확장 폴더를 읽지 못했어요: {e}")))?;
            entries += 1;
            if entries > DEV_MAX_ENTRIES {
                return Err(FsError::invalid_path(TOO_MANY_ERROR));
            }
            let os_name = entry.file_name();
            let Some(name) = os_name.to_str() else { continue };
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            // `file_type()` never follows symlinks.
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let rel = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
            if !valid_rel_path(&rel) {
                continue;
            }
            if ft.is_dir() {
                stack.push((entry.path(), rel));
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            // Gone since the folder was listed, as with a build tool's temporary files.
            let Ok(meta) = entry.metadata() else { continue };
            let size = meta.len();
            let mtime = meta.modified().ok();
            newest_mtime = newest_mtime.max(mtime);
            if size > MAX_FILE_BYTES {
                oversized.push(FileStamp { path: rel, size, mtime });
                continue;
            }
            total_bytes = total_bytes.saturating_add(size);
            if included.len() >= DEV_MAX_FILES {
                return Err(FsError::invalid_path(TOO_MANY_ERROR));
            }
            if total_bytes > DEV_MAX_TOTAL_BYTES {
                return Err(FsError::invalid_path(TOO_BIG_ERROR));
            }
            included.push(FileStamp { path: rel, size, mtime });
        }
    }

    included.sort_by(|a, b| a.path.cmp(&b.path));
    oversized.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(ScanResult { fingerprint: Fingerprint { included, oversized }, newest_mtime })
}

fn read_and_validate(
    folder: &Path,
    scan: &ScanResult,
    app_version: &str,
    expected_id: Option<&str>,
) -> Result<(ExtensionManifest, Files), FsError> {
    let oversized = |path: &str| scan.fingerprint.oversized.iter().any(|f| f.path == path);
    if oversized(MANIFEST_FILE) {
        return Err(FsError::invalid_path("extension.json 파일이 1 MB를 넘어 불러올 수 없어요."));
    }
    if !scan.fingerprint.included.iter().any(|f| f.path == MANIFEST_FILE) {
        return Err(FsError::not_found("extension.json 파일을 찾을 수 없어요."));
    }

    let mut files = Vec::with_capacity(scan.fingerprint.included.len());
    let mut total_bytes = 0u64;
    for stamp in &scan.fingerprint.included {
        let full = folder.join(&stamp.path);
        // Re-check symlink status on the target path before opening.
        let Ok(meta) = std::fs::symlink_metadata(&full) else { continue };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let bytes = match read_capped(&full, MAX_FILE_BYTES as usize) {
            Ok(bytes) => bytes,
            Err(e) if e.kind == "not_found" => continue,
            Err(e) => return Err(FsError { message: format!("{}: {}", stamp.path, e.message), ..e }),
        };
        // They may have grown since they were listed.
        total_bytes += bytes.len() as u64;
        if total_bytes > DEV_MAX_TOTAL_BYTES {
            return Err(FsError::invalid_path(TOO_BIG_ERROR));
        }
        files.push((stamp.path.clone(), bytes));
    }

    let manifest_bytes = files
        .iter()
        .find(|(p, _)| p == MANIFEST_FILE)
        .map(|(_, b)| b.as_slice())
        .ok_or_else(|| FsError::not_found("extension.json 파일을 찾을 수 없어요."))?;

    let manifest: ExtensionManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|e| FsError::invalid_path(format!("extension.json을 읽지 못했어요: {e}")))?;
    check_id(&manifest.id)?;
    if let Some(expected) = expected_id {
        if manifest.id != expected {
            return Err(FsError::invalid_path(format!(
                "extension.json의 id가 '{expected}'에서 '{}'로 바뀌었어요. 폴더에서 다시 불러와 주세요.",
                manifest.id
            )));
        }
    }
    check_app_version(manifest.baton.as_deref(), app_version)?;

    if let Some(code) = manifest.contributes.get("code") {
        let Some(main) = code.get("main").and_then(Value::as_str) else {
            return Err(FsError::invalid_path("extension.json의 contributes.code.main을 읽을 수 없어요."));
        };
        check_rel_path(main)?;
        if oversized(main) {
            return Err(FsError::invalid_path(format!("{main} 파일이 1 MB를 넘어 불러올 수 없어요.")));
        }
        if !files.iter().any(|(p, _)| p == main) {
            return Err(FsError::not_found(format!("확장의 시작 파일({main})을 찾을 수 없어요.")));
        }
    }

    Ok((manifest, files))
}

fn installed_matches(installed_dir: &Path, files: &[(String, Vec<u8>)]) -> bool {
    if !installed_dir.is_dir() {
        return false;
    }
    let mut existing: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(installed_dir.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { return false };
        for entry in rd {
            let Ok(entry) = entry else { return false };
            let os_name = entry.file_name();
            let Some(name) = os_name.to_str() else { return false };
            let Ok(ft) = entry.file_type() else { return false };
            if ft.is_symlink() {
                return false;
            }
            let rel = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
            if ft.is_dir() {
                stack.push((entry.path(), rel));
            } else if ft.is_file() {
                existing.insert(rel, entry.path());
            }
        }
    }
    if existing.len() != files.len() {
        return false;
    }
    for (rel, bytes) in files {
        let Some(path) = existing.get(rel) else { return false };
        let Ok(disk) = std::fs::read(path) else { return false };
        if disk != *bytes {
            return false;
        }
    }
    true
}

fn is_settled(newest: Option<SystemTime>, settle: Duration) -> bool {
    if settle.is_zero() {
        return true;
    }
    let Some(mt) = newest else { return true };
    match SystemTime::now().duration_since(mt) {
        Ok(age) => age >= settle,
        // Future mtime (clock skew): don't stall forever.
        Err(_) => true,
    }
}

fn dev_load_inner(root: &Path, data_dir: &Path, app_version: &str, folder: &str) -> Result<InstalledExtension, FsError> {
    let (canon_folder, folder) = resolve_dev_folder(folder, data_dir)?;
    let scan = scan_dev_folder(&canon_folder)?;
    let (manifest, files) = read_and_validate(&canon_folder, &scan, app_version, None)?;
    let source = format!("{DEV_SOURCE}{folder}");

    let _installing = install_lock();
    place_files(root, &manifest.id, &files)?;
    let (enabled, installed_at) = record_install(root, &manifest.id, &source)?;
    cache_set(root, &manifest.id, CacheEntry { folder, installed_at, fingerprint: scan.fingerprint, outcome: Ok(()) });
    Ok(InstalledExtension { manifest, enabled, installed_at, source })
}

fn dev_sync_inner(
    root: &Path,
    data_dir: &Path,
    app_version: &str,
    id: &str,
    settle: Duration,
) -> Result<bool, FsError> {
    check_id(id)?;
    let state = load_state(root);
    let Some(entry) = state.get(id) else { return Ok(false) };
    let Some(dev_folder) = entry.source.strip_prefix(DEV_SOURCE) else { return Ok(false) };

    let (canon_folder, folder) = resolve_dev_folder(dev_folder, data_dir)?;
    let scan = scan_dev_folder(&canon_folder)?;
    let cached = cache_get(root, id).filter(|c| c.folder == folder && c.installed_at == entry.installed_at);
    let unsettled = !is_settled(scan.newest_mtime, settle);
    // While the next change is still being written, what was said of the last one stays true.
    if let Some(cached) = cached.filter(|c| unsettled || c.fingerprint == scan.fingerprint) {
        return cached.outcome.map(|()| false);
    }
    if unsettled {
        return Ok(false);
    }

    let remember = |installed_at: u64, outcome: Result<(), FsError>| {
        let fingerprint = scan.fingerprint.clone();
        cache_set(root, id, CacheEntry { folder: folder.clone(), installed_at, fingerprint, outcome });
    };
    let files = match read_and_validate(&canon_folder, &scan, app_version, Some(id)) {
        Ok((_, files)) => files,
        Err(err) => {
            remember(entry.installed_at, Err(err.clone()));
            return Err(err);
        }
    };

    let _installing = install_lock();
    // Deleted or installed anew while the folder was read: nothing of it is wanted any more.
    if !load_state(root).get(id).is_some_and(|now| now.source == entry.source && now.installed_at == entry.installed_at) {
        return Ok(false);
    }
    if installed_matches(&root.join(id), &files) {
        remember(entry.installed_at, Ok(()));
        return Ok(false);
    }
    place_files(root, id, &files)?;
    let (_, installed_at) = record_install(root, id, &entry.source)?;
    remember(installed_at, Ok(()));
    Ok(true)
}

/// Installs a copy of the extension in the author's `folder` (absolute) and remembers the folder. Also replaces an
/// installed one with the same id.
pub async fn ext_dev_load(core: &Core, app_version: String, folder: String) -> Result<InstalledExtension, FsError> {
    let root = extensions_root(core);
    let data_dir = core.data_dir().to_path_buf();
    blocking(move || dev_load_inner(&root, &data_dir, &app_version, &folder)).await
}

/// Copies the author's folder of `id` again if something in it changed and tells whether it did; cheap otherwise.
/// On an error the installed copy stays, and the same error comes again until something changes.
pub async fn ext_dev_sync(core: &Core, app_version: String, id: String) -> Result<bool, FsError> {
    let root = extensions_root(core);
    let data_dir = core.data_dir().to_path_buf();
    blocking(move || dev_sync_inner(&root, &data_dir, &app_version, &id, DEV_SETTLE)).await
}

#[cfg(test)]
mod tests {
    use super::super::{install_inner, list_inner, read_file_inner, set_enabled_inner, uninstall_inner};
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp(name: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("baton-ext-dev-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_dev_ext(dir: &Path, id: &str, main: &str, script: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let manifest = json!({
            "id": id,
            "name": "Dev Demo",
            "version": "0.1.0",
            "contributes": { "code": { "api": 1, "main": main } }
        });
        std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
        let main_path = dir.join(main);
        if let Some(parent) = main_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(main_path, script).unwrap();
    }

    #[test]
    fn load_filters_files_ignores_folder_name_and_bumps_installed_at() {
        let base = temp("load");
        let data = base.join("data");
        let root = data.join("extensions");
        // Folder name ("my-work") intentionally differs from extension id ("dev-notes").
        let src = base.join("my-work");
        write_dev_ext(&src, "dev-notes", "dist/main.js", "console.log('v1');");
        std::fs::write(src.join(".hidden"), "secret").unwrap();
        std::fs::create_dir_all(src.join(".git")).unwrap();
        std::fs::write(src.join(".git/config"), "git").unwrap();
        std::fs::create_dir_all(src.join("node_modules/pkg")).unwrap();
        std::fs::write(src.join("node_modules/pkg/index.js"), "nm").unwrap();
        std::fs::write(src.join("extra.txt"), "hello").unwrap();
        // Over 1 MB non-essential file is skipped without failing.
        std::fs::write(src.join("big.bin"), vec![b'x'; MAX_FILE_BYTES as usize + 10]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(src.join("extra.txt"), src.join("link.txt")).unwrap();

        let src_str = src.to_string_lossy().into_owned();
        let loaded = dev_load_inner(&root, &data, "0.4.0", &src_str).unwrap();
        assert_eq!(loaded.manifest.id, "dev-notes");
        assert!(loaded.enabled);
        assert!(loaded.dev_folder().is_some());
        assert_eq!(read_file_inner(&root, "dev-notes", "dist/main.js").unwrap(), "console.log('v1');");
        assert_eq!(read_file_inner(&root, "dev-notes", "extra.txt").unwrap(), "hello");
        assert!(!root.join("dev-notes/.hidden").exists());
        assert!(!root.join("dev-notes/.git").exists());
        assert!(!root.join("dev-notes/node_modules").exists());
        assert!(!root.join("dev-notes/big.bin").exists());
        assert!(!root.join("dev-notes/link.txt").exists());

        // Disabled state survives reload, and installed_at strictly advances even within 1 ms.
        set_enabled_inner(&root, "dev-notes", false).unwrap();
        let reloaded = dev_load_inner(&root, &data, "0.4.0", &src_str).unwrap();
        assert!(!reloaded.enabled);
        assert!(reloaded.installed_at > loaded.installed_at);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn load_rejects_data_dir_missing_or_oversized_required_files_and_limits() {
        let base = temp("rejects");
        let data = base.join("data");
        let root = data.join("extensions");
        std::fs::create_dir_all(&data).unwrap();

        // Inside Baton's data directory.
        let inside = data.join("my-ext");
        write_dev_ext(&inside, "inside-ext", "main.js", "");
        let err = dev_load_inner(&root, &data, "0.4.0", &inside.to_string_lossy()).unwrap_err();
        assert!(err.message.contains("데이터 폴더"), "err: {}", err.message);

        // Missing extension.json.
        let empty = base.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let err = dev_load_inner(&root, &data, "0.4.0", &empty.to_string_lossy()).unwrap_err();
        assert!(err.message.contains("extension.json"), "err: {}", err.message);

        // Missing contributes.code.main.
        let no_main = base.join("no-main");
        std::fs::create_dir_all(&no_main).unwrap();
        std::fs::write(
            no_main.join("extension.json"),
            json!({ "id": "no-main", "name": "No Main", "version": "0.1.0", "contributes": { "code": { "api": 1, "main": "dist/entry.js" } } }).to_string(),
        )
        .unwrap();
        let err = dev_load_inner(&root, &data, "0.4.0", &no_main.to_string_lossy()).unwrap_err();
        assert!(err.message.contains("dist/entry.js"), "err: {}", err.message);

        // Oversized contributes.code.main.
        let big_main = base.join("big-main");
        write_dev_ext(&big_main, "big-main", "main.js", &"a".repeat(MAX_FILE_BYTES as usize + 1));
        let err = dev_load_inner(&root, &data, "0.4.0", &big_main.to_string_lossy()).unwrap_err();
        assert!(err.message.contains("main.js"), "err: {}", err.message);

        // Oversized extension.json.
        let big_manifest = base.join("big-manifest");
        std::fs::create_dir_all(&big_manifest).unwrap();
        std::fs::write(big_manifest.join("extension.json"), vec![b' '; MAX_FILE_BYTES as usize + 1]).unwrap();
        let err = dev_load_inner(&root, &data, "0.4.0", &big_manifest.to_string_lossy()).unwrap_err();
        assert!(err.message.contains("extension.json"), "err: {}", err.message);

        // Newer Baton required.
        let future = base.join("future");
        std::fs::create_dir_all(&future).unwrap();
        std::fs::write(
            future.join("extension.json"),
            json!({ "id": "future-ext", "name": "Future", "version": "0.1.0", "baton": "99.0.0", "contributes": {} }).to_string(),
        )
        .unwrap();
        let err = dev_load_inner(&root, &data, "0.4.0", &future.to_string_lossy()).unwrap_err();
        assert!(err.message.contains("99.0.0"), "err: {}", err.message);

        // Too many files (> 500).
        assert_eq!(list_inner(&root), []);
        let many = base.join("many");
        write_dev_ext(&many, "many-ext", "main.js", "");
        for i in 0..DEV_MAX_FILES {
            std::fs::write(many.join(format!("f-{i}.txt")), "x").unwrap();
        }
        let err = dev_load_inner(&root, &data, "0.4.0", &many.to_string_lossy()).unwrap_err();
        assert!(err.message.contains("폴더"), "err: {}", err.message);

        // Total size > 30 MB.
        let heavy = base.join("heavy");
        write_dev_ext(&heavy, "heavy-ext", "main.js", "");
        let chunk = vec![b'z'; MAX_FILE_BYTES as usize];
        for i in 0..31 {
            std::fs::write(heavy.join(format!("blob-{i}.bin")), &chunk).unwrap();
        }
        let err = dev_load_inner(&root, &data, "0.4.0", &heavy.to_string_lossy()).unwrap_err();
        assert!(err.message.contains("폴더"), "err: {}", err.message);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sync_handles_cache_cold_start_settle_errors_and_id_change() {
        let base = temp("sync");
        let data = base.join("data");
        let root = data.join("extensions");
        let src = base.join("my-ext");
        write_dev_ext(&src, "sync-demo", "main.js", "console.log(1);");

        let loaded = dev_load_inner(&root, &data, "0.4.0", &src.to_string_lossy()).unwrap();
        // Unchanged -> cheap false.
        assert!(!dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::ZERO).unwrap());

        // Cold start (no cache) with identical contents -> false, installed_at unchanged.
        clear_sync_cache(&root, "sync-demo");
        assert!(!dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::ZERO).unwrap());
        assert_eq!(list_inner(&root)[0].installed_at, loaded.installed_at);

        // Another size, since the time alone may be the same where the clock is coarse.
        std::fs::write(src.join("main.js"), "console.log('two');").unwrap();
        // Too new: nothing is copied yet.
        assert!(!dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::from_secs(60)).unwrap());
        assert_eq!(read_file_inner(&root, "sync-demo", "main.js").unwrap(), "console.log(1);");

        // After settling -> copies and bumps installed_at.
        std::thread::sleep(Duration::from_millis(330));
        assert!(dev_sync_inner(&root, &data, "0.4.0", "sync-demo", DEV_SETTLE).unwrap());
        assert_eq!(read_file_inner(&root, "sync-demo", "main.js").unwrap(), "console.log('two');");
        let after_update = list_inner(&root)[0].installed_at;
        assert!(after_update > loaded.installed_at);

        // Broken JSON: returns error, keeps installed copy and installed_at untouched, caches error.
        std::fs::write(src.join("extension.json"), "{broken").unwrap();
        let err1 = dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::ZERO).unwrap_err();
        let err2 = dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::ZERO).unwrap_err();
        assert_eq!(err1, err2);
        assert_eq!(read_file_inner(&root, "sync-demo", "main.js").unwrap(), "console.log('two');");
        assert_eq!(list_inner(&root)[0].installed_at, after_update);

        // While the next change is still being written, the error stays rather than flickering.
        std::fs::write(src.join("extension.json"), "{still broken").unwrap();
        assert_eq!(dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::from_secs(60)).unwrap_err(), err1);

        // Changed id in manifest: clear error naming both ids, installed copy untouched.
        std::fs::write(
            src.join("extension.json"),
            json!({ "id": "other-id", "name": "Dev Demo", "version": "0.1.0", "contributes": { "code": { "api": 1, "main": "main.js" } } }).to_string(),
        )
        .unwrap();
        let err = dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::ZERO).unwrap_err();
        assert!(err.message.contains("sync-demo") && err.message.contains("other-id"), "err: {}", err.message);
        assert_eq!(list_inner(&root)[0].installed_at, after_update);

        // Restore valid manifest with updated script -> recovers cleanly.
        write_dev_ext(&src, "sync-demo", "main.js", "console.log(3);");
        assert!(dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::ZERO).unwrap());
        assert_eq!(read_file_inner(&root, "sync-demo", "main.js").unwrap(), "console.log(3);");

        // Source folder removed -> error, installed copy still intact.
        std::fs::remove_dir_all(&src).unwrap();
        assert!(dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::ZERO).is_err());
        assert_eq!(read_file_inner(&root, "sync-demo", "main.js").unwrap(), "console.log(3);");

        // Deleted here while its folder is gone: neither an error nor back again.
        uninstall_inner(&root, "sync-demo").unwrap();
        assert!(!dev_sync_inner(&root, &data, "0.4.0", "sync-demo", Duration::ZERO).unwrap());
        assert!(!root.join("sync-demo").exists());

        // Unknown id -> Ok(false).
        assert!(!dev_sync_inner(&root, &data, "0.4.0", "not-installed", Duration::ZERO).unwrap());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_removed_file_counts_as_a_change_and_waits_for_a_quiet_moment() {
        let base = temp("removed");
        let data = base.join("data");
        let root = data.join("extensions");
        let src = base.join("my-ext");
        write_dev_ext(&src, "removed-demo", "dist/main.js", "1;");
        std::fs::write(src.join("dist/old.txt"), "old").unwrap();
        dev_load_inner(&root, &data, "0.4.0", &src.to_string_lossy()).unwrap();

        // A build tool that empties `dist` first must not cause an error in between.
        std::fs::remove_file(src.join("dist/main.js")).unwrap();
        assert!(!dev_sync_inner(&root, &data, "0.4.0", "removed-demo", Duration::from_secs(60)).unwrap());
        let err = dev_sync_inner(&root, &data, "0.4.0", "removed-demo", Duration::ZERO).unwrap_err();
        assert!(err.message.contains("dist/main.js"), "err: {}", err.message);
        assert_eq!(read_file_inner(&root, "removed-demo", "dist/main.js").unwrap(), "1;");

        std::fs::write(src.join("dist/main.js"), "2;").unwrap();
        std::fs::remove_file(src.join("dist/old.txt")).unwrap();
        assert!(dev_sync_inner(&root, &data, "0.4.0", "removed-demo", Duration::ZERO).unwrap());
        assert!(!root.join("removed-demo/dist/old.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn uninstall_preserves_source_and_registry_install_replaces_dev_source() {
        let base = temp("lifecycle");
        let data = base.join("data");
        let root = data.join("extensions");
        let src = base.join("author-folder");
        write_dev_ext(&src, "dev-demo", "main.js", "console.log('dev');");

        dev_load_inner(&root, &data, "0.4.0", &src.to_string_lossy()).unwrap();
        // Uninstall removes copy only, NEVER the author's folder.
        uninstall_inner(&root, "dev-demo").unwrap();
        assert!(!root.join("dev-demo").exists());
        assert!(src.join("extension.json").is_file());
        assert!(src.join("main.js").is_file());

        // Load again, then install from a registry with the same id -> source becomes the registry.
        dev_load_inner(&root, &data, "0.4.0", &src.to_string_lossy()).unwrap();
        let reg = base.join("reg");
        let manifest_str = json!({ "id": "dev-demo", "name": "Reg Demo", "version": "1.0.0", "contributes": {} }).to_string();
        std::fs::create_dir_all(reg.join("dev-demo")).unwrap();
        std::fs::write(reg.join("dev-demo/extension.json"), &manifest_str).unwrap();
        let index = json!({
            "version": 1,
            "extensions": [{
                "id": "dev-demo",
                "name": "Reg Demo",
                "version": "1.0.0",
                "kinds": [],
                "files": [{
                    "path": "extension.json",
                    "sha256": super::super::sha256_hex(manifest_str.as_bytes()),
                    "size": manifest_str.len()
                }]
            }]
        });
        let index_path = reg.join("index.json");
        std::fs::write(&index_path, index.to_string()).unwrap();
        let reg_url = index_path.to_string_lossy().into_owned();

        let installed = install_inner(root.clone(), "0.4.0".into(), reg_url.clone(), "dev-demo".into()).await.unwrap();
        assert_eq!(installed.source, reg_url);
        assert!(installed.dev_folder().is_none());
        assert!(!dev_sync_inner(&root, &data, "0.4.0", "dev-demo", Duration::ZERO).unwrap());
        // Source folder still untouched.
        assert!(src.join("main.js").is_file());

        let _ = std::fs::remove_dir_all(&base);
    }
}
