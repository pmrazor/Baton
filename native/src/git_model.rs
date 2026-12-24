//! Pure helpers and row flatteners for [`crate::git_panel::GitPanel`]
//! (ported from `src/components/git/gitHelpers.ts`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use baton_bridge::{Branch, Commit, CommitFile, StatusFile};

use crate::code::Doc;

/// Change groups in the source control panel, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GitGroupId {
    Conflicts,
    Staged,
    Changed,
}

impl GitGroupId {
    pub const ALL: [Self; 3] = [Self::Conflicts, Self::Staged, Self::Changed];

    pub fn label(self) -> &'static str {
        match self {
            Self::Conflicts => "병합 충돌",
            Self::Staged => "스테이지된 변경",
            Self::Changed => "변경",
        }
    }

    pub fn key_prefix(self) -> &'static str {
        match self {
            Self::Conflicts => "conflicts",
            Self::Staged => "staged",
            Self::Changed => "changed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitLetter {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    Conflict,
    Untracked,
}

impl GitLetter {
    /// Display letter matching `file_tree_rows.rs`: M, A, D, R, C, ! (conflict), U (untracked).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::Conflict => "!",
            Self::Untracked => "U",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Modified => "수정됨",
            Self::Added => "추가됨",
            Self::Deleted => "삭제됨",
            Self::Renamed => "이름 바뀜",
            Self::Copied => "복사됨",
            Self::Conflict => "충돌",
            Self::Untracked => "추적하지 않음",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitRow {
    /// Unique across groups (a file can be both staged and changed).
    pub key: String,
    pub group: GitGroupId,
    pub file: StatusFile,
    pub letter: GitLetter,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitGroups {
    pub conflicts: Vec<GitRow>,
    pub staged: Vec<GitRow>,
    pub changed: Vec<GitRow>,
}

impl GitGroups {
    pub fn rows(&self, group: GitGroupId) -> &[GitRow] {
        match group {
            GitGroupId::Conflicts => &self.conflicts,
            GitGroupId::Staged => &self.staged,
            GitGroupId::Changed => &self.changed,
        }
    }

    pub fn total(&self) -> usize {
        self.conflicts.len() + self.staged.len() + self.changed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

fn to_letter(code: &str) -> Option<GitLetter> {
    match code {
        "M" | "T" => Some(GitLetter::Modified),
        "A" => Some(GitLetter::Added),
        "D" => Some(GitLetter::Deleted),
        "R" => Some(GitLetter::Renamed),
        "C" => Some(GitLetter::Copied),
        "U" => Some(GitLetter::Conflict),
        "?" => Some(GitLetter::Untracked),
        _ => None,
    }
}

/// The letter shown on a file's row in the given group, or `None` when it has no change there.
pub fn status_letter(file: &StatusFile, group: GitGroupId) -> Option<GitLetter> {
    if group == GitGroupId::Conflicts {
        return file.conflicted.then_some(GitLetter::Conflict);
    }
    if file.conflicted {
        return None;
    }
    if group == GitGroupId::Staged {
        return to_letter(&file.index);
    }
    if file.untracked {
        return Some(GitLetter::Untracked);
    }
    to_letter(&file.worktree)
}

/// Sort files into conflicts / staged / changed (modified and untracked together), each by path.
pub fn group_status(files: &[StatusFile]) -> GitGroups {
    let mut groups = GitGroups::default();
    let mut sorted: Vec<&StatusFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    for file in sorted {
        for group in GitGroupId::ALL {
            if let Some(letter) = status_letter(file, group) {
                let row = GitRow {
                    key: format!("{}:{}", group.key_prefix(), file.path),
                    group,
                    file: file.clone(),
                    letter,
                };
                match group {
                    GitGroupId::Conflicts => groups.conflicts.push(row),
                    GitGroupId::Staged => groups.staged.push(row),
                    GitGroupId::Changed => groups.changed.push(row),
                }
            }
        }
    }
    groups
}

/// `"↑2 ↓1"`, `"↑2"`, `"↓1"`, or `""` when in sync.
pub fn ahead_behind_label(ahead: u32, behind: u32) -> String {
    let mut parts = Vec::new();
    if ahead > 0 {
        parts.push(format!("↑{ahead}"));
    }
    if behind > 0 {
        parts.push(format!("↓{behind}"));
    }
    parts.join(" ")
}

/// File name and its folder (`""` at the top level) of a `/`-separated path.
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((dir, name)) => (name, dir),
        None => (path, ""),
    }
}

fn unique_paths(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for path in paths {
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

pub fn stage_paths(rows: &[GitRow]) -> Vec<String> {
    unique_paths(rows.iter().map(|r| r.file.path.clone()))
}

/// Unstaging a rename restores the old path too.
pub fn unstage_paths(rows: &[GitRow]) -> Vec<String> {
    let mut out = Vec::new();
    for row in rows {
        out.push(row.file.path.clone());
        if let Some(orig) = &row.file.orig_path
            && !orig.is_empty()
        {
            out.push(orig.clone());
        }
    }
    unique_paths(out)
}

/// The confirmation shown before discarding `rows`.
pub fn discard_message(rows: &[GitRow]) -> String {
    let untracked = rows.iter().filter(|r| r.file.untracked).count();
    if rows.len() == 1 {
        let (name, _) = split_path(&rows[0].file.path);
        return if untracked > 0 {
            format!("'{name}'의 변경을 되돌릴까요? 파일은 휴지통으로 옮겨요.")
        } else {
            format!("'{name}'의 변경을 되돌릴까요? 되돌린 내용은 복구할 수 없어요.")
        };
    }
    let head = format!("변경 {}개를 되돌릴까요?", rows.len());
    if untracked == rows.len() {
        format!("{head} 파일은 휴지통으로 옮겨요.")
    } else if untracked > 0 {
        format!("{head} 되돌린 내용은 복구할 수 없어요. 추적하지 않는 파일 {untracked}개는 휴지통으로 옮겨요.")
    } else {
        format!("{head} 되돌린 내용은 복구할 수 없어요.")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitPlan {
    Commit,
    AskStageAll,
    Nothing,
}

/// What the commit button does: commit what is staged (an amend may just reword),
/// offer to stage every change first, or report that there is nothing to commit.
pub fn commit_plan(groups: &GitGroups, amend: bool) -> CommitPlan {
    if !groups.staged.is_empty() || amend {
        CommitPlan::Commit
    } else if !groups.changed.is_empty() {
        CommitPlan::AskStageAll
    } else {
        CommitPlan::Nothing
    }
}

/// `origin/feature/x` -> `feature/x`: switching to it creates a tracking branch.
pub fn local_name_for_remote(remote_branch: &str) -> &str {
    match remote_branch.split_once('/') {
        Some((_, rest)) => rest,
        None => remote_branch,
    }
}

/// A repository path relative to the opened folder (`prefix` from git), or `None` when outside it.
pub fn path_in_folder<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        Some(path)
    } else {
        path.strip_prefix(prefix)
    }
}

/// Document to open when clicking a status row: untracked or conflicted opens the file,
/// otherwise opens a diff relative to the selected folder.
pub fn open_doc_for_row(row: &GitRow, prefix: &str) -> Option<Doc> {
    let rel = path_in_folder(&row.file.path, prefix)?;
    if row.file.untracked || row.file.conflicted {
        Some(Doc::file(rel))
    } else {
        Some(Doc::diff(rel, row.group == GitGroupId::Staged))
    }
}

/// Map a `git show --name-status` code (A/M/D/R/C/T...) to a display letter.
pub fn commit_file_letter(status: &str) -> GitLetter {
    status.get(..1).and_then(to_letter).unwrap_or(GitLetter::Modified)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitRefKind {
    Head,
    Branch,
    Remote,
    Tag,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitRefBadge {
    pub label: String,
    pub kind: CommitRefKind,
    /// True when this ref is the checked-out HEAD / current branch.
    pub current: bool,
}

/// Parse `%D` decoration entries (e.g. `"HEAD -> main"`, `"origin/main"`, `"tag: v1.0"`)
/// into typed badges for the commit history list.
pub fn parse_commit_refs(refs: &[String], remote_prefixes: &[String]) -> Vec<CommitRefBadge> {
    let mut badges = Vec::new();
    for raw in refs {
        let r = raw.trim();
        if r.is_empty() {
            continue;
        }
        if let Some(label) = r.strip_prefix("HEAD -> ") {
            badges.push(CommitRefBadge {
                label: label.to_owned(),
                kind: CommitRefKind::Head,
                current: true,
            });
        } else if r == "HEAD" {
            badges.push(CommitRefBadge {
                label: "HEAD".to_owned(),
                kind: CommitRefKind::Head,
                current: true,
            });
        } else if let Some(label) = r.strip_prefix("tag: ") {
            badges.push(CommitRefBadge {
                label: label.to_owned(),
                kind: CommitRefKind::Tag,
                current: false,
            });
        } else if r.ends_with("/HEAD") {
            continue;
        } else if remote_prefixes
            .iter()
            .any(|p| !p.is_empty() && r.strip_prefix(p.as_str()).is_some_and(|rest| rest.starts_with('/')))
        {
            badges.push(CommitRefBadge {
                label: r.to_owned(),
                kind: CommitRefKind::Remote,
                current: false,
            });
        } else {
            badges.push(CommitRefBadge {
                label: r.to_owned(),
                kind: CommitRefKind::Branch,
                current: false,
            });
        }
    }
    badges
}

/// Extract unique remote names from remote branches, falling back to `["origin"]` when none exist.
pub fn remote_prefixes_from_branches(branches: &[Branch]) -> Vec<String> {
    let mut prefixes = unique_paths(
        branches
            .iter()
            .filter(|b| b.remote)
            .filter_map(|b| b.name.split_once('/').map(|(remote, _)| remote.to_owned()))
            .filter(|remote| !remote.is_empty()),
    );
    if prefixes.is_empty() {
        prefixes.push("origin".to_owned());
    }
    prefixes
}

/// Format a Unix timestamp (seconds) as a compact Korean relative time string.
pub fn relative_time(unix_secs: i64, now_secs: i64) -> String {
    let diff = (now_secs - unix_secs).max(0);
    if diff < 60 {
        return "방금 전".to_owned();
    }
    let mins = diff / 60;
    if mins < 60 {
        return format!("{mins}분 전");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}시간 전");
    }
    let days = hours / 24;
    if days < 30 {
        return format!("{days}일 전");
    }
    let months = days / 30;
    if months < 12 {
        return format!("{months}개월 전");
    }
    let years = days / 365;
    format!("{}년 전", years.max(1))
}

pub fn join_native_path(base: &str, rel: &str) -> PathBuf {
    let mut path = PathBuf::from(base);
    for segment in rel.split('/').filter(|s| !s.is_empty()) {
        path.push(segment);
    }
    path
}

pub const GIT_SPLIT_DEFAULT: f32 = 0.5;
pub const GIT_PANE_MIN_PX: f32 = 80.0;
#[cfg(test)]
pub const GIT_PANE_HEADER_PX: f32 = 26.0;
#[cfg(test)]
pub const GIT_SPLITTER_PX: f32 = 1.0;

#[allow(dead_code)]
pub fn parse_split_fraction(raw: &str) -> f32 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return GIT_SPLIT_DEFAULT;
    }
    match trimmed.parse::<f32>() {
        Ok(value) if value.is_finite() => value.clamp(0.0, 1.0),
        _ => GIT_SPLIT_DEFAULT,
    }
}

#[allow(dead_code)]
pub fn clamp_split_fraction(fraction: f32, available_height: f32, min_pane_px: f32) -> f32 {
    let f = if fraction.is_finite() { fraction } else { GIT_SPLIT_DEFAULT };
    if !available_height.is_finite() || available_height <= 0.0 {
        return f.clamp(0.0, 1.0);
    }
    let min_px = if min_pane_px.is_finite() { min_pane_px.max(0.0) } else { GIT_PANE_MIN_PX };
    if available_height <= min_px * 2.0 {
        return 0.5;
    }
    let min_frac = min_px / available_height;
    let max_frac = 1.0 - min_frac;
    f.clamp(min_frac, max_frac)
}

#[allow(dead_code)]
pub fn fraction_to_px(fraction: f32, available_height: f32) -> f32 {
    if !available_height.is_finite() || available_height <= 0.0 {
        return 0.0;
    }
    let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { GIT_SPLIT_DEFAULT };
    f * available_height
}

#[allow(dead_code)]
pub fn px_to_fraction(px: f32, available_height: f32) -> f32 {
    if !available_height.is_finite() || available_height <= 0.0 || !px.is_finite() {
        return GIT_SPLIT_DEFAULT;
    }
    (px / available_height).clamp(0.0, 1.0)
}

#[allow(dead_code)]
pub fn drag_split_fraction(start_fraction: f32, delta_px: f32, available_height: f32, min_pane_px: f32) -> f32 {
    if !available_height.is_finite() || available_height <= 0.0 {
        return clamp_split_fraction(start_fraction, 0.0, min_pane_px);
    }
    let start = clamp_split_fraction(start_fraction, available_height, min_pane_px);
    let delta = if delta_px.is_finite() { delta_px } else { 0.0 };
    let next_px = fraction_to_px(start, available_height) + delta;
    clamp_split_fraction(px_to_fraction(next_px, available_height), available_height, min_pane_px)
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct PaneLayoutInput {
    pub total_height: f32,
    pub fraction: f32,
    pub top_open: bool,
    pub bottom_open: bool,
    pub min_pane_px: f32,
    pub header_px: f32,
    pub splitter_px: f32,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaneLayout {
    pub top_height: f32,
    pub bottom_height: f32,
    pub fraction: f32,
    pub splitter_visible: bool,
}

#[allow(dead_code)]
pub fn resolve_pane_layout(input: PaneLayoutInput) -> PaneLayout {
    let total = if input.total_height.is_finite() { input.total_height.max(0.0) } else { 0.0 };
    if input.top_open && input.bottom_open {
        let available = (total - input.splitter_px).max(0.0);
        let fraction = clamp_split_fraction(input.fraction, available, input.min_pane_px);
        let top_height = fraction_to_px(fraction, available);
        let bottom_height = (available - top_height).max(0.0);
        return PaneLayout {
            top_height,
            bottom_height,
            fraction,
            splitter_visible: true,
        };
    }

    let preserved_fraction = clamp_split_fraction(input.fraction, 0.0, input.min_pane_px);
    if !input.top_open && !input.bottom_open {
        return PaneLayout {
            top_height: input.header_px,
            bottom_height: input.header_px,
            fraction: preserved_fraction,
            splitter_visible: false,
        };
    }
    if !input.top_open {
        return PaneLayout {
            top_height: input.header_px,
            bottom_height: (total - input.header_px).max(input.header_px),
            fraction: preserved_fraction,
            splitter_visible: false,
        };
    }
    PaneLayout {
        top_height: (total - input.header_px).max(input.header_px),
        bottom_height: input.header_px,
        fraction: preserved_fraction,
        splitter_visible: false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeListRow {
    GroupHeader(GitGroupId),
    File { group: GitGroupId, index: usize },
}

pub fn flatten_change_rows(groups: &GitGroups, collapsed: &HashSet<GitGroupId>) -> Vec<ChangeListRow> {
    let mut rows = Vec::new();
    for group in GitGroupId::ALL {
        let items = groups.rows(group);
        if items.is_empty() {
            continue;
        }
        rows.push(ChangeListRow::GroupHeader(group));
        if !collapsed.contains(&group) {
            for index in 0..items.len() {
                rows.push(ChangeListRow::File { group, index });
            }
        }
    }
    rows
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitFilesState {
    Loading,
    Loaded(Vec<CommitFile>),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitListRow {
    Commit { index: usize },
    CommitStatus { commit_index: usize, text: String, is_error: bool },
    CommitFile { commit_index: usize, file_index: usize },
    LoadMore { loading: bool },
}

pub fn flatten_commit_rows(
    commits: &[Commit],
    expanded: &HashSet<String>,
    files: &HashMap<String, CommitFilesState>,
    has_more: bool,
    loading_more: bool,
) -> Vec<CommitListRow> {
    let mut rows = Vec::new();
    for (index, commit) in commits.iter().enumerate() {
        rows.push(CommitListRow::Commit { index });
        if !expanded.contains(&commit.hash) {
            continue;
        }
        match files.get(&commit.hash) {
            None | Some(CommitFilesState::Loading) => rows.push(CommitListRow::CommitStatus {
                commit_index: index,
                text: "불러오는 중…".to_owned(),
                is_error: false,
            }),
            Some(CommitFilesState::Error(err)) => rows.push(CommitListRow::CommitStatus {
                commit_index: index,
                text: err.clone(),
                is_error: true,
            }),
            Some(CommitFilesState::Loaded(list)) if list.is_empty() => rows.push(CommitListRow::CommitStatus {
                commit_index: index,
                text: "변경된 파일이 없어요.".to_owned(),
                is_error: false,
            }),
            Some(CommitFilesState::Loaded(list)) => {
                for file_index in 0..list.len() {
                    rows.push(CommitListRow::CommitFile { commit_index: index, file_index });
                }
            }
        }
    }
    if has_more && !commits.is_empty() {
        rows.push(CommitListRow::LoadMore { loading: loading_more });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, index: &str, worktree: &str, untracked: bool, conflicted: bool, orig: Option<&str>) -> StatusFile {
        StatusFile {
            path: path.to_owned(),
            orig_path: orig.map(str::to_owned),
            index: index.to_owned(),
            worktree: worktree.to_owned(),
            untracked,
            conflicted,
        }
    }

    fn branch(name: &str, remote: bool) -> Branch {
        Branch {
            name: name.to_owned(),
            current: false,
            remote,
            upstream: None,
        }
    }

    fn commit(hash: &str) -> Commit {
        Commit {
            hash: hash.to_owned(),
            short: hash.chars().take(7).collect(),
            parents: Vec::new(),
            author: "Test".to_owned(),
            email: "t@example.com".to_owned(),
            time: 0,
            subject: "msg".to_owned(),
            refs: Vec::new(),
        }
    }

    fn sample_files() -> Vec<StatusFile> {
        vec![
            f("z.txt", "", "M", false, false, None),
            f("both.ts", "M", "M", false, false, None),
            f("new.ts", "A", "", false, false, None),
            f("conf.ts", "U", "U", false, true, None),
            f("dir/u.txt", "", "?", true, false, None),
            f("gone.ts", "D", "", false, false, None),
            f("renamed.ts", "R", "", false, false, Some("old.ts")),
            f("removed.ts", "", "D", false, false, None),
        ]
    }

    #[test]
    fn group_status_sorts_and_separates_groups() {
        let groups = group_status(&sample_files());
        let labels = |rows: &[GitRow]| {
            rows.iter()
                .map(|r| format!("{} {}", r.letter.as_str(), r.file.path))
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&groups.conflicts), ["! conf.ts"]);
        assert_eq!(
            labels(&groups.staged),
            ["M both.ts", "D gone.ts", "A new.ts", "R renamed.ts"]
        );
        assert_eq!(
            labels(&groups.changed),
            ["M both.ts", "U dir/u.txt", "D removed.ts", "M z.txt"]
        );

        let keys: HashSet<&str> = groups
            .staged
            .iter()
            .chain(&groups.changed)
            .map(|r| r.key.as_str())
            .collect();
        assert_eq!(keys.len(), groups.staged.len() + groups.changed.len());
        assert_eq!(groups.staged[0].key, "staged:both.ts");
        assert_eq!(groups.changed[0].key, "changed:both.ts");
        assert!(groups.staged.iter().chain(&groups.changed).all(|r| !r.file.conflicted));
        assert_eq!(group_status(&[]), GitGroups::default());
    }

    #[test]
    fn status_letters_and_tones_match_conventions() {
        assert_eq!(status_letter(&f("a", "T", "", false, false, None), GitGroupId::Staged), Some(GitLetter::Modified));
        assert_eq!(status_letter(&f("a", "C", "", false, false, None), GitGroupId::Staged), Some(GitLetter::Copied));
        assert_eq!(status_letter(&f("a", "", "A", false, false, None), GitGroupId::Changed), Some(GitLetter::Added));
        assert_eq!(
            status_letter(&f("a", "", "?", true, false, None), GitGroupId::Changed),
            Some(GitLetter::Untracked)
        );
        assert_eq!(status_letter(&f("a", "", "?", true, false, None), GitGroupId::Staged), None);
        assert_eq!(status_letter(&f("a", "M", "", false, false, None), GitGroupId::Changed), None);
        assert_eq!(
            status_letter(&f("a", "A", "U", false, true, None), GitGroupId::Conflicts),
            Some(GitLetter::Conflict)
        );
        assert_eq!(status_letter(&f("a", "A", "U", false, true, None), GitGroupId::Staged), None);

        assert_eq!(GitLetter::Conflict.as_str(), "!");
        assert_eq!(GitLetter::Untracked.as_str(), "U");
    }

    #[test]
    fn ahead_behind_and_paths() {
        assert_eq!(ahead_behind_label(2, 1), "↑2 ↓1");
        assert_eq!(ahead_behind_label(3, 0), "↑3");
        assert_eq!(ahead_behind_label(0, 4), "↓4");
        assert_eq!(ahead_behind_label(0, 0), "");

        assert_eq!(split_path("src/components/App.tsx"), ("App.tsx", "src/components"));
        assert_eq!(split_path("README.md"), ("README.md", ""));

        let groups = group_status(&[
            f("b.ts", "R", "", false, false, Some("a.ts")),
            f("c.ts", "M", "", false, false, None),
        ]);
        assert_eq!(unstage_paths(&groups.staged), ["b.ts", "a.ts", "c.ts"]);
        assert_eq!(stage_paths(&groups.staged), ["b.ts", "c.ts"]);

        assert_eq!(path_in_folder("src/a.ts", ""), Some("src/a.ts"));
        assert_eq!(path_in_folder("src/a.ts", "src/"), Some("a.ts"));
        assert_eq!(path_in_folder("docs/a.md", "src/"), None);

        assert_eq!(local_name_for_remote("origin/feature/x"), "feature/x");
        assert_eq!(local_name_for_remote("main"), "main");
    }

    #[test]
    fn open_doc_for_row_respects_prefix_and_file_kind() {
        let groups = group_status(&[
            f("sub/a.ts", "M", "M", false, false, None),
            f("sub/new.txt", "", "?", true, false, None),
            f("sub/conf.ts", "U", "U", false, true, None),
            f("outside.ts", "", "M", false, false, None),
        ]);
        assert_eq!(open_doc_for_row(&groups.staged[0], "sub/"), Some(Doc::diff("a.ts", true)));
        assert_eq!(open_doc_for_row(&groups.changed[0], "sub/"), None);
        assert_eq!(open_doc_for_row(&groups.changed[1], "sub/"), Some(Doc::diff("a.ts", false)));
        assert_eq!(open_doc_for_row(&groups.changed[2], "sub/"), Some(Doc::file("new.txt")));
        assert_eq!(open_doc_for_row(&groups.conflicts[0], "sub/"), Some(Doc::file("conf.ts")));
    }

    #[test]
    fn discard_message_and_commit_plan() {
        let rows = group_status(&[
            f("src/a.ts", "", "M", false, false, None),
            f("b.txt", "", "?", true, false, None),
        ])
        .changed;
        let untracked = rows.iter().find(|r| r.file.untracked).unwrap().clone();
        let tracked = rows.iter().find(|r| !r.file.untracked).unwrap().clone();
        assert_eq!(
            discard_message(&[tracked]),
            "'a.ts'의 변경을 되돌릴까요? 되돌린 내용은 복구할 수 없어요."
        );
        assert_eq!(
            discard_message(&[untracked]),
            "'b.txt'의 변경을 되돌릴까요? 파일은 휴지통으로 옮겨요."
        );
        assert_eq!(
            discard_message(&rows),
            "변경 2개를 되돌릴까요? 되돌린 내용은 복구할 수 없어요. 추적하지 않는 파일 1개는 휴지통으로 옮겨요."
        );

        assert_eq!(commit_plan(&group_status(&[f("a", "M", "", false, false, None)]), false), CommitPlan::Commit);
        assert_eq!(
            commit_plan(&group_status(&[f("a", "", "M", false, false, None)]), false),
            CommitPlan::AskStageAll
        );
        assert_eq!(commit_plan(&group_status(&[]), false), CommitPlan::Nothing);
        assert_eq!(
            commit_plan(&group_status(&[f("a", "", "M", false, false, None)]), true),
            CommitPlan::Commit
        );
    }

    #[test]
    fn commit_history_helpers() {
        assert_eq!(commit_file_letter("A"), GitLetter::Added);
        assert_eq!(commit_file_letter("M"), GitLetter::Modified);
        assert_eq!(commit_file_letter("D"), GitLetter::Deleted);
        assert_eq!(commit_file_letter("R100"), GitLetter::Renamed);
        assert_eq!(commit_file_letter("T"), GitLetter::Modified);
        assert_eq!(commit_file_letter("X"), GitLetter::Modified);

        let refs = vec![
            "HEAD -> main".to_owned(),
            "origin/main".to_owned(),
            "origin/HEAD".to_owned(),
            "tag: v1.0".to_owned(),
            "feat/x".to_owned(),
        ];
        assert_eq!(
            parse_commit_refs(&refs, &["origin".to_owned()]),
            [
                CommitRefBadge { label: "main".to_owned(), kind: CommitRefKind::Head, current: true },
                CommitRefBadge { label: "origin/main".to_owned(), kind: CommitRefKind::Remote, current: false },
                CommitRefBadge { label: "v1.0".to_owned(), kind: CommitRefKind::Tag, current: false },
                CommitRefBadge { label: "feat/x".to_owned(), kind: CommitRefKind::Branch, current: false },
            ]
        );
        assert_eq!(
            parse_commit_refs(&["HEAD".to_owned(), "upstream/dev".to_owned()], &["origin".to_owned(), "upstream".to_owned()]),
            [
                CommitRefBadge { label: "HEAD".to_owned(), kind: CommitRefKind::Head, current: true },
                CommitRefBadge { label: "upstream/dev".to_owned(), kind: CommitRefKind::Remote, current: false },
            ]
        );

        assert_eq!(
            remote_prefixes_from_branches(&[branch("main", false), branch("upstream/dev", true), branch("origin/main", true)]),
            ["upstream", "origin"]
        );
        assert_eq!(remote_prefixes_from_branches(&[branch("main", false)]), ["origin"]);

        let now = 1_700_000_000;
        assert_eq!(relative_time(now + 30, now), "방금 전");
        assert_eq!(relative_time(now - 45, now), "방금 전");
        assert_eq!(relative_time(now - 60 * 5, now), "5분 전");
        assert_eq!(relative_time(now - 3600 * 3, now), "3시간 전");
        assert_eq!(relative_time(now - 86_400 * 4, now), "4일 전");
        assert_eq!(relative_time(now - 86_400 * 65, now), "2개월 전");
        assert_eq!(relative_time(now - 86_400 * 400, now), "1년 전");
    }

    #[test]
    fn split_math_matches_helpers() {
        assert_eq!(parse_split_fraction("0.35"), 0.35);
        assert_eq!(parse_split_fraction("-0.2"), 0.0);
        assert_eq!(parse_split_fraction("1.8"), 1.0);
        assert_eq!(parse_split_fraction(""), GIT_SPLIT_DEFAULT);
        assert_eq!(parse_split_fraction("nope"), GIT_SPLIT_DEFAULT);

        assert!((clamp_split_fraction(0.05, 400.0, 80.0) - 0.2).abs() < 1e-5);
        assert!((clamp_split_fraction(0.95, 400.0, 80.0) - 0.8).abs() < 1e-5);
        assert_eq!(clamp_split_fraction(0.1, 160.0, 80.0), 0.5);
        assert_eq!(clamp_split_fraction(0.3, 0.0, 80.0), 0.3);

        assert_eq!(fraction_to_px(0.25, 400.0), 100.0);
        assert_eq!(px_to_fraction(100.0, 400.0), 0.25);
        assert!((drag_split_fraction(0.5, 40.0, 400.0, 80.0) - 0.6).abs() < 1e-5);

        let both = resolve_pane_layout(PaneLayoutInput {
            total_height: 401.0,
            fraction: 0.3,
            top_open: true,
            bottom_open: true,
            min_pane_px: GIT_PANE_MIN_PX,
            header_px: GIT_PANE_HEADER_PX,
            splitter_px: GIT_SPLITTER_PX,
        });
        assert!(both.splitter_visible);
        assert!((both.top_height - 120.0).abs() < 1e-4);
        assert!((both.bottom_height - 280.0).abs() < 1e-4);

        let top_closed = resolve_pane_layout(PaneLayoutInput {
            total_height: 400.0,
            fraction: 0.3,
            top_open: false,
            bottom_open: true,
            min_pane_px: GIT_PANE_MIN_PX,
            header_px: GIT_PANE_HEADER_PX,
            splitter_px: GIT_SPLITTER_PX,
        });
        assert_eq!(
            top_closed,
            PaneLayout {
                top_height: GIT_PANE_HEADER_PX,
                bottom_height: 400.0 - GIT_PANE_HEADER_PX,
                fraction: 0.3,
                splitter_visible: false,
            }
        );
    }

    #[test]
    fn flatteners_respect_collapsed_groups_and_expanded_commits() {
        let groups = group_status(&[
            f("a.rs", "M", "", false, false, None),
            f("b.rs", "", "M", false, false, None),
        ]);
        let mut collapsed = HashSet::new();
        assert_eq!(
            flatten_change_rows(&groups, &collapsed),
            [
                ChangeListRow::GroupHeader(GitGroupId::Staged),
                ChangeListRow::File { group: GitGroupId::Staged, index: 0 },
                ChangeListRow::GroupHeader(GitGroupId::Changed),
                ChangeListRow::File { group: GitGroupId::Changed, index: 0 },
            ]
        );
        collapsed.insert(GitGroupId::Staged);
        assert_eq!(
            flatten_change_rows(&groups, &collapsed),
            [
                ChangeListRow::GroupHeader(GitGroupId::Staged),
                ChangeListRow::GroupHeader(GitGroupId::Changed),
                ChangeListRow::File { group: GitGroupId::Changed, index: 0 },
            ]
        );

        let commits = vec![commit("h1"), commit("h2")];
        let mut expanded = HashSet::new();
        expanded.insert("h1".to_owned());
        let mut files = HashMap::new();
        files.insert(
            "h1".to_owned(),
            CommitFilesState::Loaded(vec![CommitFile {
                path: "src/lib.rs".to_owned(),
                status: "M".to_owned(),
                orig_path: None,
            }]),
        );
        assert_eq!(
            flatten_commit_rows(&commits, &expanded, &files, true, false),
            [
                CommitListRow::Commit { index: 0 },
                CommitListRow::CommitFile { commit_index: 0, file_index: 0 },
                CommitListRow::Commit { index: 1 },
                CommitListRow::LoadMore { loading: false },
            ]
        );
    }
}
