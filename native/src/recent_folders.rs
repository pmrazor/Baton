//! "최근 폴더 열기": the recently used folders, most recent first. Port of `src/recentFolders.ts`.

use gpui::App;
use serde_json::{Value, json};

use crate::prefs::Prefs;

pub const PREF_KEY: &str = "recentFolders";
pub const MAX_RECENT_FOLDERS: usize = 10;

/// An entry of "최근 폴더 열기".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentFolder {
    pub path: String,
    pub label: String,
}

/// Whether `path` uses Windows drive (`C:\`, `C:/`) or UNC (`\\server\share`) syntax.
fn is_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\'))
        || path.starts_with(r"\\")
}

/// Normalize a folder path for comparison: no trailing separators; case-insensitive for Windows paths.
fn folder_key(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if is_windows_path(path) { trimmed.replace('\\', "/").to_lowercase() } else { trimmed.to_owned() }
}

pub fn same_folder(a: &str, b: &str) -> bool {
    folder_key(a) == folder_key(b)
}

/// Moves `path` to the front, keeping at most [`MAX_RECENT_FOLDERS`] entries.
pub fn add_recent(list: &[String], path: &str) -> Vec<String> {
    if list.first().is_some_and(|first| first == path) {
        return list.to_vec();
    }
    std::iter::once(path.to_owned())
        .chain(list.iter().filter(|entry| !same_folder(entry, path)).cloned())
        .take(MAX_RECENT_FOLDERS)
        .collect()
}

/// Removes every entry referring to the same folder as `path`.
pub fn remove_recent(list: &[String], path: &str) -> Vec<String> {
    list.iter().filter(|entry| !same_folder(entry, path)).cloned().collect()
}

/// The list after `current` became the current folder. `None` (nothing stored yet)
/// starts from the open folders, the last added one being the most recent.
pub fn record_recent(list: Option<&[String]>, open: &[String], current: Option<&str>) -> Option<Vec<String>> {
    let Some(current) = current else {
        return list.map(ToOwned::to_owned);
    };
    let base = list
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| open.iter().fold(Vec::new(), |acc, path| add_recent(&acc, path)));
    Some(add_recent(&base, current))
}

/// `None` when nothing usable is stored; a cleared list is `Some(vec![])`.
pub fn parse_recent(value: &Value) -> Option<Vec<String>> {
    let Value::Array(items) = value else { return None };
    let paths = items.iter().filter_map(Value::as_str).filter(|path| !path.is_empty());
    Some(paths.rfold(Vec::new(), |acc, path| add_recent(&acc, path)))
}

/// Folder names; folders sharing one also show their parents, as far as needed.
pub fn folder_labels(paths: &[String]) -> Vec<String> {
    let parts: Vec<Vec<&str>> = paths.iter().map(|path| path.split(['/', '\\']).filter(|part| !part.is_empty()).collect()).collect();
    let label = |i: usize, depth: usize| {
        let Some(&name) = parts[i].last() else {
            return paths[i].clone();
        };
        if depth == 0 {
            return name.to_owned();
        }
        let parents = &parts[i][..parts[i].len() - 1];
        let start = parents.len().saturating_sub(depth);
        let joined = parents[start..].join("/");
        if joined.is_empty() { name.to_owned() } else { format!("{name} — {joined}") }
    };
    let mut depths = vec![0usize; paths.len()];
    loop {
        let labels: Vec<String> = depths.iter().enumerate().map(|(i, &depth)| label(i, depth)).collect();
        let mut grew = false;
        for i in 0..labels.len() {
            let max_depth = parts[i].len().saturating_sub(1);
            let duplicate = labels.iter().enumerate().any(|(j, other)| j != i && *other == labels[i]);
            if depths[i] < max_depth && duplicate {
                depths[i] += 1;
                grew = true;
            }
        }
        if !grew {
            return labels;
        }
    }
}

/// What the menus list: everything but the current folder.
pub fn recent_items(list: &[String], current: Option<&str>) -> Vec<RecentFolder> {
    let paths: Vec<String> = list.iter().filter(|path| !current.is_some_and(|cur| same_folder(path, cur))).cloned().collect();
    let labels = folder_labels(&paths);
    paths.into_iter().zip(labels).map(|(path, label)| RecentFolder { path, label }).collect()
}

pub fn read(cx: &App) -> Option<Vec<String>> {
    parse_recent(&Prefs::get(PREF_KEY, cx))
}

pub fn write(list: &[String], cx: &mut App) {
    Prefs::set(PREF_KEY, json!(list), cx);
}

pub fn record(open: &[String], current: Option<&str>, cx: &mut App) {
    let stored = read(cx);
    let next = record_recent(stored.as_deref(), open, current);
    if let Some(next) = next
        && stored.as_ref() != Some(&next)
    {
        write(&next, cx);
    }
}

pub fn remove(path: &str, cx: &mut App) {
    let Some(stored) = read(cx) else { return };
    let next = remove_recent(&stored, path);
    if next != stored {
        write(&next, cx);
    }
}

pub fn clear(cx: &mut App) {
    write(&[], cx);
}

pub fn items(current: Option<&str>, cx: &App) -> Vec<RecentFolder> {
    recent_items(&read(cx).unwrap_or_default(), current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::prelude::v1::test;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn add_recent_moves_to_front_and_deduplicates() {
        assert_eq!(add_recent(&vec_s(&["/a"]), "/b"), vec_s(&["/b", "/a"]));
        assert_eq!(add_recent(&vec_s(&["/b", "/a"]), "/a"), vec_s(&["/a", "/b"]));
        assert_eq!(add_recent(&vec_s(&["/a", "/b"]), "/a"), vec_s(&["/a", "/b"]));
    }

    #[test]
    fn add_recent_ignores_trailing_separators_and_case_only_for_windows() {
        assert_eq!(add_recent(&vec_s(&["/a/", "/b"]), "/a"), vec_s(&["/a", "/b"]));
        assert_eq!(add_recent(&vec_s(&[r"C:\Work\App", "/x"]), "c:/work/app/"), vec_s(&["c:/work/app/", "/x"]));
        assert_eq!(add_recent(&vec_s(&[r"\\Server\Share"]), r"\\server\share\"), vec_s(&[r"\\server\share\"]));
        assert_eq!(add_recent(&vec_s(&["/App"]), "/app"), vec_s(&["/app", "/App"]));
    }

    #[test]
    fn add_recent_keeps_at_most_ten() {
        let mut list = Vec::new();
        for i in 0..15 {
            list = add_recent(&list, &format!("/p{i}"));
        }
        assert_eq!(list.len(), MAX_RECENT_FOLDERS);
        assert_eq!(list[0], "/p14");
        assert_eq!(list[9], "/p5");
    }

    #[test]
    fn remove_recent_matches_same_folder() {
        assert_eq!(remove_recent(&vec_s(&[r"C:\Work\App", "/b", "/c/"]), "c:/work/app/"), vec_s(&["/b", "/c/"]));
        assert_eq!(remove_recent(&vec_s(&["/App", "/app"]), "/app"), vec_s(&["/App"]));
    }

    #[test]
    fn record_recent_initializes_from_open_folders_only_when_unset() {
        assert_eq!(record_recent(None, &vec_s(&["/a", "/b", "/c"]), Some("/b")), Some(vec_s(&["/b", "/c", "/a"])));
        assert_eq!(record_recent(Some(&[]), &vec_s(&["/a", "/b"]), Some("/b")), Some(vec_s(&["/b"])));
        assert_eq!(record_recent(None, &[], None), None);
        assert_eq!(record_recent(Some(&vec_s(&["/a"])), &[], None), Some(vec_s(&["/a"])));
    }

    #[test]
    fn parse_recent_reads_leniently_and_rejects_non_arrays() {
        assert_eq!(parse_recent(&json!(["/a", 3, "", null, "/b", "/a/"])), Some(vec_s(&["/a", "/b"])));
        assert_eq!(parse_recent(&json!([])), Some(Vec::new()));
        assert_eq!(parse_recent(&Value::Null), None);
        assert_eq!(parse_recent(&json!({ "a": 1 })), None);
    }

    #[test]
    fn folder_labels_add_parents_only_for_equal_names() {
        assert_eq!(folder_labels(&vec_s(&["/work/app", "/home/app", "/work/lib/"])), vec_s(&["app — work", "app — home", "lib"]));
        assert_eq!(folder_labels(&vec_s(&[r"C:\one\app", r"C:\two\app"])), vec_s(&["app — one", "app — two"]));
        assert_eq!(folder_labels(&vec_s(&["/a/src/app", "/b/src/app"])), vec_s(&["app — a/src", "app — b/src"]));
        assert_eq!(folder_labels(&vec_s(&["/", "/app", "/x/app"])), vec_s(&["/", "app", "app — x"]));
    }

    #[test]
    fn recent_items_leave_out_the_current_folder() {
        assert_eq!(
            recent_items(&vec_s(&[r"C:\a", "/b", "/c"]), Some("c:/A/")),
            vec![
                RecentFolder { path: "/b".into(), label: "b".into() },
                RecentFolder { path: "/c".into(), label: "c".into() },
            ]
        );
    }

    #[gpui::test]
    fn recent_folders_persist_in_prefs_and_work_without_load(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert_eq!(read(cx), None);
            assert!(items(None, cx).is_empty());
            record(&vec_s(&["/a", "/b"]), Some("/b"), cx);
            assert_eq!(read(cx), Some(vec_s(&["/b", "/a"])));
            remove("/a", cx);
            assert_eq!(read(cx), Some(vec_s(&["/b"])));
            clear(cx);
            assert_eq!(read(cx), Some(Vec::new()));
        });

        let folder = std::env::temp_dir().join(format!("baton-recent-prefs-{}", std::process::id()));
        let path = folder.join("prefs.json");
        cx.update(|cx| {
            Prefs::load(path.clone(), cx);
            assert_eq!(read(cx), None);
            record(&vec_s(&["/one", "/two"]), Some("/one"), cx);
            assert_eq!(read(cx), Some(vec_s(&["/one", "/two"])));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            Prefs::load(path, cx);
            assert_eq!(read(cx), Some(vec_s(&["/one", "/two"])));
            assert_eq!(items(Some("/one"), cx), vec![RecentFolder { path: "/two".into(), label: "two".into() }]);
        });
        std::fs::remove_dir_all(folder).unwrap();
    }
}
