//! File URI construction, parsing, and workspace-relative path resolution.
//!
//! Handles percent-encoding (spaces, Korean/Unicode, reserved characters) and
//! Windows drive-letter variants (`file:///C:/...`, `file:///c%3A/...`, UNC).

use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use lsp_types::Uri;

/// Converts a filesystem path into a percent-encoded `file://` [`Uri`].
pub fn path_to_uri(path: &Path) -> Result<Uri, String> {
    let raw = path_str_to_uri_for(&path.to_string_lossy(), cfg!(windows));
    Uri::from_str(&raw).map_err(|err| format!("파일 URI를 만들지 못했어요: {err}"))
}

/// Converts a `file://` [`Uri`] back to a local filesystem [`PathBuf`].
/// Returns `None` for non-`file` schemes or invalid UTF-8 percent sequences.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    uri_to_path_for(uri.as_str(), cfg!(windows)).map(PathBuf::from)
}

/// Joins a workspace-relative `/`-separated path onto `folder`.
pub fn join_relative(folder: &Path, relative: &str) -> PathBuf {
    let mut out = folder.to_path_buf();
    for segment in relative.split('/').filter(|s| !s.is_empty()) {
        out.push(segment);
    }
    out
}

/// Returns the `/`-separated path of `target` relative to `folder`, if `target`
/// is inside `folder`. Falls back to canonicalized paths when symlinks differ
/// (e.g. `/var` vs `/private/var` on macOS).
pub fn to_relative_path(folder: &Path, target: &Path) -> Option<String> {
    if let Some(rel) = strip_prefix_str(folder, target, cfg!(windows)) {
        return Some(rel);
    }
    let canon_folder = std::fs::canonicalize(folder).ok()?;
    let canon_target = canonicalize_best_effort(target)?;
    strip_prefix_str(&canon_folder, &canon_target, cfg!(windows))
}

fn canonicalize_best_effort(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(canon);
    }
    // If the file doesn't exist yet, canonicalize its nearest existing ancestor.
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(canon) = std::fs::canonicalize(cur) {
            let mut out = canon;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        let name = cur.file_name()?.to_os_string();
        tail.push(name);
        cur = cur.parent()?;
    }
}

fn strip_prefix_str(folder: &Path, target: &Path, is_windows: bool) -> Option<String> {
    if is_windows {
        return to_relative_str_for(&folder.to_string_lossy(), &target.to_string_lossy(), true);
    }
    let rel = target.strip_prefix(folder).ok()?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

pub(crate) fn path_str_to_uri_for(raw: &str, is_windows: bool) -> String {
    if is_windows {
        let mut s = raw;
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            // UNC extended path -> \\server\share\...
            let normalized = rest.replace('\\', "/");
            return format_unc_uri(&normalized);
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            s = rest;
        }
        let normalized = s.replace('\\', "/");
        if let Some(unc) = normalized.strip_prefix("//") {
            return format_unc_uri(unc);
        }
        let bytes = normalized.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = (bytes[0] as char).to_ascii_uppercase();
            let rest = &normalized[2..];
            let encoded = encode_path_segments(rest);
            if encoded.starts_with('/') {
                return format!("file:///{drive}:{encoded}");
            }
            return format!("file:///{drive}:/{encoded}");
        }
        let encoded = encode_path_segments(&normalized);
        if encoded.starts_with('/') {
            return format!("file://{encoded}");
        }
        return format!("file:///{encoded}");
    }

    let encoded = encode_path_segments(raw);
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

fn format_unc_uri(unc_no_slashes: &str) -> String {
    let mut parts = unc_no_slashes.splitn(2, '/');
    let host = parts.next().unwrap_or_default();
    let rest = parts.next().unwrap_or_default();
    let encoded_host = percent_encode_segment(host);
    let encoded_rest = encode_path_segments(rest);
    if encoded_rest.is_empty() {
        format!("file://{encoded_host}/")
    } else {
        format!("file://{encoded_host}/{encoded_rest}")
    }
}

pub(crate) fn uri_to_path_for(uri_str: &str, is_windows: bool) -> Option<String> {
    let uri = Uri::from_str(uri_str).ok()?;
    if !uri.scheme()?.as_str().eq_ignore_ascii_case("file") {
        return None;
    }
    let host = uri.authority().map(|a| a.host().as_str()).unwrap_or("");
    let raw_path = uri.path().as_str();
    let decoded = percent_decode(raw_path)?;

    if is_windows {
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            let decoded_host = percent_decode(host)?;
            let tail = decoded.replace('/', "\\");
            return Some(format!("\\\\{decoded_host}{tail}"));
        }
        let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = (bytes[0] as char).to_ascii_uppercase();
            let rest = trimmed[2..].replace('/', "\\");
            return Some(format!("{drive}:{rest}"));
        }
        return Some(decoded.replace('/', "\\"));
    }

    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        let decoded_host = percent_decode(host)?;
        return Some(format!("//{decoded_host}{decoded}"));
    }
    Some(decoded)
}

pub(crate) fn to_relative_str_for(folder: &str, target: &str, is_windows: bool) -> Option<String> {
    if !is_windows {
        let f = folder.trim_end_matches('/');
        let t = target;
        if t == f {
            return Some(String::new());
        }
        let rest = t.strip_prefix(f)?.strip_prefix('/')?;
        return Some(rest.to_owned());
    }
    let norm = |s: &str| -> String {
        let s = s.strip_prefix(r"\\?\").unwrap_or(s).replace('\\', "/");
        let s = s.trim_end_matches('/');
        let b = s.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            format!("{}{}", (b[0] as char).to_ascii_uppercase(), &s[1..])
        } else {
            s.to_owned()
        }
    };
    let f = norm(folder);
    let t = norm(target);
    if t.eq_ignore_ascii_case(&f) {
        return Some(String::new());
    }
    // Compare prefix case-insensitively on Windows drive/path, preserving target's original case in the suffix.
    let f_chars: Vec<char> = f.chars().collect();
    let t_chars: Vec<char> = t.chars().collect();
    if t_chars.len() <= f_chars.len() {
        return None;
    }
    for (fc, tc) in f_chars.iter().zip(t_chars.iter()) {
        if !fc.eq_ignore_ascii_case(tc) {
            return None;
        }
    }
    if t_chars[f_chars.len()] != '/' {
        return None;
    }
    Some(t_chars[f_chars.len() + 1..].iter().collect())
}

fn encode_path_segments(path: &str) -> String {
    path.split('/')
        .map(percent_encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn percent_encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for &b in segment.as_bytes() {
        if is_unreserved_or_safe_pchar(b) {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn is_unreserved_or_safe_pchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b'@'
        )
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = from_hex(bytes[i + 1])?;
            let lo = from_hex(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_roundtrip_spaces_korean_and_specials() {
        let path = "/Users/dev/내 프로젝트/hello world#1?v=2%ok.rs";
        let uri_str = path_str_to_uri_for(path, false);
        assert!(uri_str.starts_with("file:///Users/dev/"));
        assert!(!uri_str.contains(' '));
        assert!(!uri_str.contains('#'));
        assert!(!uri_str.contains('?'));
        assert!(Uri::from_str(&uri_str).is_ok());
        assert_eq!(uri_to_path_for(&uri_str, false).as_deref(), Some(path));
    }

    #[test]
    fn windows_drive_letter_variants_and_unicode() {
        let uri = path_str_to_uri_for(r"c:\Users\한글 폴더\main.rs", true);
        assert_eq!(uri, "file:///C:/Users/%ED%95%9C%EA%B8%80%20%ED%8F%B4%EB%8D%94/main.rs");
        assert!(Uri::from_str(&uri).is_ok());
        assert_eq!(
            uri_to_path_for(&uri, true).as_deref(),
            Some(r"C:\Users\한글 폴더\main.rs")
        );

        // Lowercase and percent-encoded colon variants sent by VS Code / tsserver / rust-analyzer.
        assert_eq!(
            uri_to_path_for("file:///c%3A/proj/src/lib.rs", true).as_deref(),
            Some(r"C:\proj\src\lib.rs")
        );
        assert_eq!(
            uri_to_path_for("file:///c%3a/proj/src/lib.rs", true).as_deref(),
            Some(r"C:\proj\src\lib.rs")
        );
        assert_eq!(
            uri_to_path_for("file:///d:/work/a%20b.ts", true).as_deref(),
            Some(r"D:\work\a b.ts")
        );
        assert_eq!(
            uri_to_path_for("file://localhost/c%3A/work/x.rs", true).as_deref(),
            Some(r"C:\work\x.rs")
        );
    }

    #[test]
    fn windows_unc_and_extended_prefix() {
        let uri = path_str_to_uri_for(r"\\server\share\한글\a.rs", true);
        assert_eq!(uri, "file://server/share/%ED%95%9C%EA%B8%80/a.rs");
        assert_eq!(
            uri_to_path_for(&uri, true).as_deref(),
            Some(r"\\server\share\한글\a.rs")
        );

        let ext = path_str_to_uri_for(r"\\?\C:\repo\src\lib.rs", true);
        assert_eq!(ext, "file:///C:/repo/src/lib.rs");
    }

    #[test]
    fn relative_path_windows_case_insensitive_drive() {
        assert_eq!(
            to_relative_str_for(r"C:\Repo\App", r"c:\repo\app\src\Main.rs", true).as_deref(),
            Some("src/Main.rs")
        );
        assert_eq!(
            to_relative_str_for(r"C:\Repo\App", r"D:\Other\Main.rs", true),
            None
        );
        assert_eq!(
            to_relative_str_for("/repo/app", "/repo/app/src/lib.rs", false).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(to_relative_str_for("/repo/app", "/repo/app2/src/lib.rs", false), None);
    }

    #[test]
    fn non_file_uri_returns_none() {
        assert_eq!(uri_to_path_for("https://example.com/a.rs", false), None);
        assert_eq!(uri_to_path_for("untitled:Untitled-1", false), None);
    }
}
