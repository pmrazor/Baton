//! Pure tree flattening, Git badges, keyboard navigation, drop rules, and name validation for
//! [`crate::file_tree::FileTree`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use baton_core::files::FsEntry;
use baton_core::git::{GitStatus, StatusFile};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateKind {
    File,
    Folder,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedEntry {
    pub path: String,
    pub dir: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitMark {
    Conflict,
    Deleted,
    Modified,
    Added,
    Untracked,
}

impl GitMark {
    pub fn letter(self) -> &'static str {
        match self {
            Self::Conflict => "!",
            Self::Deleted => "D",
            Self::Modified => "M",
            Self::Added => "A",
            Self::Untracked => "U",
        }
    }

    fn severity(self) -> u8 {
        match self {
            Self::Conflict => 5,
            Self::Deleted => 4,
            Self::Modified => 3,
            Self::Added => 2,
            Self::Untracked => 1,
        }
    }

    fn classify(file: &StatusFile) -> Option<Self> {
        if file.conflicted || file.index == "U" || file.worktree == "U" {
            Some(Self::Conflict)
        } else if file.worktree == "D" || file.index == "D" {
            Some(Self::Deleted)
        } else if file.untracked || file.worktree == "?" {
            Some(Self::Untracked)
        } else if matches!(file.worktree.as_str(), "M" | "T")
            || matches!(file.index.as_str(), "M" | "R" | "C" | "T")
        {
            Some(Self::Modified)
        } else if file.index == "A" || file.worktree == "A" {
            Some(Self::Added)
        } else {
            None
        }
    }
}

/// Git marks keyed by paths relative to the workspace folder (`/` separated).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitMarks {
    pub files: HashMap<String, GitMark>,
    pub dirs: HashMap<String, GitMark>,
}

impl GitMarks {
    pub fn from_status(status: &GitStatus) -> Self {
        if !status.repo {
            return Self::default();
        }
        let prefix = status.prefix.trim_matches('/');
        let mut marks = Self::default();
        for file in &status.files {
            let inside = match prefix {
                "" => Some(file.path.as_str()),
                _ => file.path.strip_prefix(prefix).and_then(|rest| rest.strip_prefix('/')),
            };
            let Some(rel) = inside else { continue };
            let rel = normalize_rel(rel);
            if rel.is_empty() {
                continue;
            }
            let Some(mark) = GitMark::classify(file) else { continue };
            insert_stronger(&mut marks.files, rel.clone(), mark);
            for dir in ancestor_dirs(parent_dir(&rel)) {
                insert_stronger(&mut marks.dirs, dir, mark);
            }
        }
        marks
    }

    pub fn file(&self, path: &str) -> Option<GitMark> {
        self.files.get(path).copied()
    }

    pub fn dir(&self, path: &str) -> Option<GitMark> {
        self.dirs.get(path).copied()
    }
}

fn insert_stronger(map: &mut HashMap<String, GitMark>, key: String, mark: GitMark) {
    match map.get_mut(&key) {
        Some(existing) if existing.severity() >= mark.severity() => {}
        Some(existing) => *existing = mark,
        None => {
            map.insert(key, mark);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileIconKind {
    File,
    Code,
    Json,
    Text,
}

/// `FileIcon` of `FileTree.tsx`: braces for JSON, a page of text for Markdown, brackets for code.
pub fn file_icon_kind(path: &str) -> FileIconKind {
    let base = base_name(path).to_ascii_lowercase();
    if matches!(base.as_str(), "cargo.lock" | "dockerfile" | "makefile" | "gnumakefile") {
        return FileIconKind::Code;
    }
    let Some((_, ext)) = base.rsplit_once('.').filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty()) else {
        return FileIconKind::File;
    };
    match ext {
        "json" | "jsonc" | "webmanifest" => FileIconKind::Json,
        "md" | "markdown" | "mdx" => FileIconKind::Text,
        "rs" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx" | "py" | "pyi" | "pyw" | "css"
        | "scss" | "html" | "htm" | "xhtml" | "svg" | "yaml" | "yml" | "toml" | "sh" | "bash" | "zsh" | "c"
        | "h" | "cpp" | "hpp" | "go" | "java" | "kt" | "swift" | "rb" | "php" | "sql" | "lua" | "zig" => {
            FileIconKind::Code
        }
        _ => FileIconKind::File,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRow {
    Entry { path: String, name: String, dir: bool, depth: usize, expanded: bool, ignored: bool },
    Create { target_dir: String, kind: CreateKind, depth: usize },
    Loading { dir: String, depth: usize },
    EmptyDir { dir: String, depth: usize },
    /// Why the name being typed in the row above was not taken.
    InputError { depth: usize, message: String },
}

/// Width of one level of the tree, and of the chevron in front of a folder.
const INDENT: f32 = 14.;

/// Left padding of an entry: a file has no chevron and is moved in by its width instead.
pub fn row_indent(depth: usize, dir: bool) -> f32 {
    8. + depth as f32 * INDENT + if dir { 0. } else { INDENT }
}

/// Left padding of the "loading" and "empty" lines `depth` levels down.
pub fn status_indent(depth: usize) -> f32 {
    18. + depth as f32 * INDENT
}

/// Cached directory listings, expansion, selection, and Git marks for one workspace folder.
#[derive(Debug, Default)]
pub struct TreeData {
    pub expanded: HashSet<String>,
    pub children: HashMap<String, Vec<FsEntry>>,
    pub loading: HashSet<String>,
    pub selected: Option<SelectedEntry>,
    pub root_error: Option<String>,
    pub git: GitMarks,
}

impl TreeData {
    pub fn find_entry(&self, path: &str) -> Option<&FsEntry> {
        let dir = parent_dir(path);
        self.children.get(dir)?.iter().find(|entry| entry.path == path)
    }
}

pub fn normalize_rel(rel: &str) -> String {
    rel.split(['/', '\\'])
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

pub fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

pub fn base_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

pub fn join_rel(dir: &str, name: &str) -> String {
    let dir = normalize_rel(dir);
    let name = normalize_rel(name);
    if dir.is_empty() {
        name
    } else if name.is_empty() {
        dir
    } else {
        format!("{dir}/{name}")
    }
}

pub fn join_native_path(root: &str, rel: &str) -> PathBuf {
    let mut path = PathBuf::from(root);
    for seg in rel.split('/').filter(|seg| !seg.is_empty()) {
        path.push(seg);
    }
    path
}

/// Ancestor folders of `dir` from shallowest to deepest, including `dir` itself.
pub fn ancestor_dirs(dir: &str) -> Vec<String> {
    let norm = normalize_rel(dir);
    if norm.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    for seg in norm.split('/') {
        if !cur.is_empty() {
            cur.push('/');
        }
        cur.push_str(seg);
        out.push(cur.clone());
    }
    out
}

/// Whether `path` equals `prefix` or sits below it.
pub fn is_within(path: &str, prefix: &str) -> bool {
    !prefix.is_empty() && path.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

pub fn rewrite_prefix(path: &str, from: &str, to: &str) -> String {
    if is_within(path, from) { format!("{to}{}", &path[from.len()..]) } else { path.to_owned() }
}

pub fn target_folder_for_selection(selected: Option<&SelectedEntry>) -> String {
    match selected {
        None => String::new(),
        Some(entry) if entry.dir => entry.path.clone(),
        Some(entry) => parent_dir(&entry.path).to_owned(),
    }
}

/// Byte offset where inline rename selection ends: leaves off the extension for files.
pub fn rename_selection_end(name: &str, is_dir: bool) -> usize {
    if is_dir {
        return name.len();
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot < name.len() - 1 => dot,
        _ => name.len(),
    }
}

pub fn validate_new_entry_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("이름을 입력해 주세요.");
    }
    if name.contains('\\') {
        return Err("역슬래시(\\)는 사용할 수 없어요.");
    }
    if name.contains('\0') {
        return Err("올바르지 않은 이름이에요.");
    }
    if name.starts_with('/') || name.ends_with('/') {
        return Err("경로는 '/'로 시작하거나 끝날 수 없어요.");
    }
    for seg in name.split('/') {
        if seg.trim().is_empty() {
            return Err("빈 경로 이름은 사용할 수 없어요.");
        }
        if seg == "." || seg == ".." {
            return Err("'.'이나 '..'은 사용할 수 없어요.");
        }
    }
    Ok(name.to_owned())
}

pub fn validate_rename_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("이름을 입력해 주세요.");
    }
    if name.contains('/') || name.contains('\\') {
        return Err("이름에는 '/'나 '\\'를 사용할 수 없어요.");
    }
    if name.contains('\0') {
        return Err("올바르지 않은 이름이에요.");
    }
    if name == "." || name == ".." {
        return Err("'.'이나 '..'은 사용할 수 없어요.");
    }
    Ok(name.to_owned())
}

/// Whether dragging `src_path` onto `target_dir` (`""` for root) is a valid move.
pub fn can_drop(src_path: &str, src_dir: bool, target_dir: &str) -> bool {
    let src = normalize_rel(src_path);
    let target = normalize_rel(target_dir);
    if src.is_empty() || parent_dir(&src) == target {
        return false;
    }
    !(src_dir && is_within(&target, &src))
}

pub fn flatten_rows(data: &TreeData, creating: Option<(CreateKind, &str)>) -> Vec<TreeRow> {
    fn walk(
        data: &TreeData,
        dir: &str,
        depth: usize,
        creating: Option<(CreateKind, &str)>,
        out: &mut Vec<TreeRow>,
    ) {
        let creating_here = creating.filter(|(_, target)| *target == dir).map(|(kind, _)| kind);
        if let Some(kind) = creating_here {
            out.push(TreeRow::Create { target_dir: dir.to_owned(), kind, depth });
        }
        match data.children.get(dir) {
            Some(entries) => {
                if entries.is_empty() && !dir.is_empty() && creating_here.is_none() {
                    out.push(TreeRow::EmptyDir { dir: dir.to_owned(), depth });
                    return;
                }
                for entry in entries {
                    let expanded = entry.dir && data.expanded.contains(&entry.path);
                    out.push(TreeRow::Entry {
                        path: entry.path.clone(),
                        name: entry.name.clone(),
                        dir: entry.dir,
                        depth,
                        expanded,
                        ignored: entry.ignored,
                    });
                    if expanded {
                        walk(data, &entry.path, depth + 1, creating, out);
                    }
                }
            }
            None if !dir.is_empty() && data.loading.contains(dir) => {
                out.push(TreeRow::Loading { dir: dir.to_owned(), depth });
            }
            None => {}
        }
    }

    let mut out = Vec::new();
    walk(data, "", 0, creating, &mut out);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyMove {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveOutcome {
    None,
    Select(SelectedEntry),
    Expand(String),
    Collapse(String),
}

pub fn navigate(rows: &[TreeRow], data: &TreeData, key: KeyMove) -> MoveOutcome {
    match key {
        KeyMove::Down | KeyMove::Up => {
            let entries: Vec<(&str, bool)> = rows
                .iter()
                .filter_map(|row| match row {
                    TreeRow::Entry { path, dir, .. } => Some((path.as_str(), *dir)),
                    _ => None,
                })
                .collect();
            if entries.is_empty() {
                return MoveOutcome::None;
            }
            let current = data.selected.as_ref().and_then(|sel| entries.iter().position(|(p, _)| *p == sel.path));
            let next = match (key, current) {
                (KeyMove::Down, None) => 0,
                (KeyMove::Up, None) => entries.len() - 1,
                (KeyMove::Down, Some(idx)) => (idx + 1).min(entries.len() - 1),
                (KeyMove::Up, Some(idx)) => idx.saturating_sub(1),
                _ => unreachable!(),
            };
            if current == Some(next) {
                MoveOutcome::None
            } else {
                let (path, dir) = entries[next];
                MoveOutcome::Select(SelectedEntry { path: path.to_owned(), dir })
            }
        }
        KeyMove::Right => {
            let Some(sel) = data.selected.as_ref().filter(|sel| sel.dir) else {
                return MoveOutcome::None;
            };
            if !data.expanded.contains(&sel.path) {
                MoveOutcome::Expand(sel.path.clone())
            } else if let Some(first) = data.children.get(&sel.path).and_then(|children| children.first()) {
                MoveOutcome::Select(SelectedEntry { path: first.path.clone(), dir: first.dir })
            } else {
                MoveOutcome::None
            }
        }
        KeyMove::Left => {
            let Some(sel) = data.selected.as_ref() else {
                return MoveOutcome::None;
            };
            if sel.dir && data.expanded.contains(&sel.path) {
                MoveOutcome::Collapse(sel.path.clone())
            } else {
                let parent = parent_dir(&sel.path);
                if parent.is_empty() {
                    MoveOutcome::None
                } else {
                    MoveOutcome::Select(SelectedEntry { path: parent.to_owned(), dir: true })
                }
            }
        }
    }
}

pub fn rewrite_after_move(data: &mut TreeData, from: &str, to: &str) {
    data.expanded = data
        .expanded
        .drain()
        .map(|dir| rewrite_prefix(&dir, from, to))
        .collect();
    data.loading = data
        .loading
        .drain()
        .map(|dir| rewrite_prefix(&dir, from, to))
        .collect();
    let old_children = std::mem::take(&mut data.children);
    data.children = old_children
        .into_iter()
        .map(|(dir, entries)| {
            let dir = if dir.is_empty() { dir } else { rewrite_prefix(&dir, from, to) };
            let entries = entries
                .into_iter()
                .map(|entry| {
                    if is_within(&entry.path, from) {
                        let path = rewrite_prefix(&entry.path, from, to);
                        let name = base_name(&path).to_owned();
                        FsEntry { name, path, dir: entry.dir, ignored: entry.ignored }
                    } else {
                        entry
                    }
                })
                .collect();
            (dir, entries)
        })
        .collect();
    if let Some(sel) = &mut data.selected
        && is_within(&sel.path, from)
    {
        sel.path = rewrite_prefix(&sel.path, from, to);
    }
}

pub fn prune_after_delete(data: &mut TreeData, path: &str) {
    data.expanded.retain(|dir| !is_within(dir, path));
    data.loading.retain(|dir| !is_within(dir, path));
    data.children.retain(|dir, _| dir.is_empty() || !is_within(dir, path));
    let parent = parent_dir(path);
    if let Some(entries) = data.children.get_mut(parent) {
        entries.retain(|entry| !is_within(&entry.path, path));
    }
    if data.selected.as_ref().is_some_and(|sel| is_within(&sel.path, path)) {
        data.selected = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, dir: bool) -> FsEntry {
        FsEntry { name: base_name(path).to_owned(), path: path.to_owned(), dir, ignored: false }
    }

    fn status_file(path: &str, index: &str, worktree: &str, untracked: bool, conflicted: bool) -> StatusFile {
        StatusFile { path: path.into(), orig_path: None, index: index.into(), worktree: worktree.into(), untracked, conflicted }
    }

    fn sample_tree() -> TreeData {
        let mut data = TreeData::default();
        data.children.insert("".into(), vec![entry("src", true), entry("empty", true), entry("wait", true), entry("README.md", false)]);
        data.children.insert("src".into(), vec![entry("src/sub", true), entry("src/main.rs", false)]);
        data.children.insert("src/sub".into(), vec![entry("src/sub/mod.rs", false)]);
        data.children.insert("empty".into(), vec![]);
        data.loading.insert("wait".into());
        data
    }

    #[test]
    fn flattens_visible_rows_with_create_empty_and_loading() {
        let mut data = sample_tree();
        data.expanded.extend(["src".into(), "empty".into(), "wait".into()]);

        let rows = flatten_rows(&data, Some((CreateKind::File, "")));
        let summary: Vec<_> = rows
            .iter()
            .map(|row| match row {
                TreeRow::Entry { path, depth, expanded, .. } => format!("{depth}:{path}:{}", if *expanded { "+" } else { "-" }),
                TreeRow::Create { target_dir, depth, .. } => format!("{depth}:create:{target_dir}"),
                TreeRow::Loading { dir, depth } => format!("{depth}:loading:{dir}"),
                TreeRow::EmptyDir { dir, depth } => format!("{depth}:empty:{dir}"),
                TreeRow::InputError { depth, .. } => format!("{depth}:error"),
            })
            .collect();
        assert_eq!(
            summary,
            [
                "0:create:",
                "0:src:+",
                "1:src/sub:-",
                "1:src/main.rs:-",
                "0:empty:+",
                "1:empty:empty",
                "0:wait:+",
                "1:loading:wait",
                "0:README.md:-",
            ]
        );

        let rows = flatten_rows(&data, Some((CreateKind::Folder, "empty")));
        assert!(rows.contains(&TreeRow::Create { target_dir: "empty".into(), kind: CreateKind::Folder, depth: 1 }));
        assert!(!rows.contains(&TreeRow::EmptyDir { dir: "empty".into(), depth: 1 }));
    }

    #[test]
    fn rows_are_indented_and_files_iconed_as_in_the_web_tree() {
        // A file's icon sits under the gap between a folder's chevron and its icon.
        assert_eq!([row_indent(0, true), row_indent(0, false), row_indent(2, true), row_indent(2, false)], [8., 22., 36., 50.]);
        // As under its folder `depth - 1` levels down: that folder's padding plus 24.
        assert_eq!(status_indent(1), row_indent(0, true) + 24.);
        assert_eq!(
            ["a.rs", "b.json", "c.md", "d.txt", ".gitignore", "Cargo.lock"].map(file_icon_kind),
            {
                use FileIconKind::*;
                [Code, Json, Text, File, File, Code]
            }
        );
    }

    #[test]
    fn computes_git_marks_including_prefix_and_folder_precedence() {
        let non_repo = GitStatus {
            repo: false,
            files: vec![status_file("a.rs", "", "M", false, false)],
            ..Default::default()
        };
        assert_eq!(GitMarks::from_status(&non_repo), GitMarks::default());

        let status = GitStatus {
            repo: true,
            prefix: "app/".into(),
            files: vec![
                status_file("other.rs", "", "M", false, false),
                status_file("app2/x.rs", "", "M", false, false),
                status_file("app/src/mod.rs", "", "M", false, false),
                status_file("app/src/new.rs", "A", "", false, false),
                status_file("app/src/untracked.rs", "", "?", true, false),
                status_file("app/src/gone.rs", "", "D", false, false),
                status_file("app/deep/dir/conflict.rs", "U", "U", false, true),
                status_file("app/renamed.rs", "R", "", false, false),
            ],
            ..Default::default()
        };
        let marks = GitMarks::from_status(&status);
        assert_eq!(marks.file("other.rs"), None);
        assert_eq!(marks.file("app2/x.rs"), None);
        assert_eq!(marks.file("src/mod.rs"), Some(GitMark::Modified));
        assert_eq!(marks.file("src/new.rs"), Some(GitMark::Added));
        assert_eq!(marks.file("src/untracked.rs"), Some(GitMark::Untracked));
        assert_eq!(marks.file("src/gone.rs"), Some(GitMark::Deleted));
        assert_eq!(marks.file("deep/dir/conflict.rs"), Some(GitMark::Conflict));
        assert_eq!(marks.file("renamed.rs"), Some(GitMark::Modified));

        assert_eq!(marks.file("src/mod.rs").map(GitMark::letter), Some("M"));
        assert_eq!(marks.file("src/new.rs").map(GitMark::letter), Some("A"));
        assert_eq!(marks.file("src/untracked.rs").map(GitMark::letter), Some("U"));
        assert_eq!(marks.file("src/gone.rs").map(GitMark::letter), Some("D"));
        assert_eq!(marks.file("deep/dir/conflict.rs").map(GitMark::letter), Some("!"));

        assert_eq!(marks.dir("src"), Some(GitMark::Deleted));
        assert_eq!(marks.dir("deep"), Some(GitMark::Conflict));
        assert_eq!(marks.dir("deep/dir"), Some(GitMark::Conflict));
    }

    #[test]
    fn keyboard_navigation_matches_tree_rules() {
        let mut data = sample_tree();
        data.expanded.insert("empty".into());
        data.expanded.insert("wait".into());
        let rows = flatten_rows(&data, None);

        assert_eq!(navigate(&rows, &data, KeyMove::Down), MoveOutcome::Select(SelectedEntry { path: "src".into(), dir: true }));
        assert_eq!(navigate(&rows, &data, KeyMove::Up), MoveOutcome::Select(SelectedEntry { path: "README.md".into(), dir: false }));

        data.selected = Some(SelectedEntry { path: "src".into(), dir: true });
        assert_eq!(navigate(&rows, &data, KeyMove::Left), MoveOutcome::None);
        assert_eq!(navigate(&rows, &data, KeyMove::Right), MoveOutcome::Expand("src".into()));

        data.expanded.insert("src".into());
        let rows = flatten_rows(&data, None);
        assert_eq!(navigate(&rows, &data, KeyMove::Right), MoveOutcome::Select(SelectedEntry { path: "src/sub".into(), dir: true }));
        assert_eq!(navigate(&rows, &data, KeyMove::Left), MoveOutcome::Collapse("src".into()));

        data.selected = Some(SelectedEntry { path: "src/main.rs".into(), dir: false });
        assert_eq!(navigate(&rows, &data, KeyMove::Left), MoveOutcome::Select(SelectedEntry { path: "src".into(), dir: true }));
        // Down skips non-entry rows (empty/loading placeholders).
        assert_eq!(navigate(&rows, &data, KeyMove::Down), MoveOutcome::Select(SelectedEntry { path: "empty".into(), dir: true }));
        data.selected = Some(SelectedEntry { path: "wait".into(), dir: true });
        assert_eq!(navigate(&rows, &data, KeyMove::Down), MoveOutcome::Select(SelectedEntry { path: "README.md".into(), dir: false }));
    }

    #[test]
    fn drop_validation_blocks_self_descendants_and_same_parent() {
        assert!(!can_drop("src/main.rs", false, "src"));
        assert!(can_drop("src/main.rs", false, ""));
        assert!(can_drop("src/main.rs", false, "lib"));
        assert!(!can_drop("src", true, ""));
        assert!(!can_drop("src", true, "src"));
        assert!(!can_drop("src", true, "src/nested"));
        assert!(can_drop("src", true, "src2"));
        assert!(can_drop("src/sub", true, "lib"));
        assert!(!can_drop("", true, "lib"));
    }

    #[test]
    fn name_validation_rename_selection_and_cache_rewrites() {
        assert_eq!(rename_selection_end("lib.rs", false), 3);
        assert_eq!(rename_selection_end("archive.tar.gz", false), 11);
        assert_eq!(rename_selection_end(".gitignore", false), 10);
        assert_eq!(rename_selection_end("v1.0", true), 4);
        assert_eq!(rename_selection_end("메모.txt", false), "메모".len());

        assert_eq!(validate_new_entry_name(" a/b.txt "), Ok("a/b.txt".into()));
        assert!(validate_new_entry_name("").is_err());
        assert!(validate_new_entry_name("/abs").is_err());
        assert!(validate_new_entry_name("a/").is_err());
        assert!(validate_new_entry_name("a//b").is_err());
        assert!(validate_new_entry_name("a/../b").is_err());
        assert!(validate_new_entry_name("a\\b").is_err());

        assert_eq!(validate_rename_name("new.rs"), Ok("new.rs".into()));
        assert!(validate_rename_name("a/b").is_err());
        assert!(validate_rename_name("..").is_err());

        let mut data = sample_tree();
        data.expanded.insert("src".into());
        data.expanded.insert("src/sub".into());
        data.selected = Some(SelectedEntry { path: "src/sub/mod.rs".into(), dir: false });
        rewrite_after_move(&mut data, "src", "core");
        assert!(data.expanded.contains("core") && data.expanded.contains("core/sub"));
        assert_eq!(data.selected, Some(SelectedEntry { path: "core/sub/mod.rs".into(), dir: false }));
        assert_eq!(data.find_entry("core/sub/mod.rs").map(|e| e.name.as_str()), Some("mod.rs"));

        prune_after_delete(&mut data, "core");
        assert!(!data.expanded.contains("core") && !data.children.contains_key("core"));
        assert_eq!(data.selected, None);
        assert!(data.find_entry("core").is_none());
    }

    #[test]
    fn ignored_flag_survives_flattening_and_rename() {
        let ignored_entry = |path: &str, dir: bool| FsEntry { ignored: true, ..entry(path, dir) };
        let mut data = TreeData::default();
        data.children.insert("".into(), vec![ignored_entry("dist", true), entry("src", true)]);
        data.children.insert("dist".into(), vec![ignored_entry("dist/app.js", false)]);
        data.expanded.insert("dist".into());

        let rows = flatten_rows(&data, None);
        let flags: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                TreeRow::Entry { path, ignored, .. } => Some((path.as_str(), *ignored)),
                _ => None,
            })
            .collect();
        assert_eq!(flags, [("dist", true), ("dist/app.js", true), ("src", false)]);

        rewrite_after_move(&mut data, "dist", "out");
        assert_eq!(data.find_entry("out").map(|e| e.ignored), Some(true));
        assert_eq!(data.find_entry("out/app.js").map(|e| e.ignored), Some(true));
        assert_eq!(data.find_entry("src").map(|e| e.ignored), Some(false));
    }
}
