//! Workspace text search for the Pro mode 찾기 view.
//!
//! Walks `root` with the `ignore` crate, so `.gitignore`, `.ignore` and
//! hidden-file rules apply, and matches line by line with the `regex` crate.
//! Binary files and files over [`MAX_READ_BYTES`] are skipped.

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::WalkBuilder;
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};

use crate::files::{self, canonical_root, FsError, MAX_READ_BYTES};

/// Maximum number of changed files kept for edit-history line counts when undo overflows its cap.
const HISTORY_SAMPLE_LIMIT: usize = 50;

/// Folders never searched, even when no ignore file lists them.
const ALWAYS_SKIPPED: &[&str] = &[".git", "node_modules", "target", ".baton"];

/// A NUL byte within this many leading bytes marks a file as binary.
const BINARY_SNIFF_BYTES: usize = 8 * 1024;

/// Default cap on the number of matches returned.
const DEFAULT_MAX_RESULTS: usize = 2000;

/// Default cap on the number of files returned by `list_files`.
const DEFAULT_MAX_FILES: usize = 20_000;

/// Preview text is trimmed to about this many characters around the first match.
const PREVIEW_CHARS: usize = 200;

/// Characters kept before the first match when a long line is trimmed.
const PREVIEW_CONTEXT_BEFORE: usize = 40;

/// Each new search bumps this, so a search the user has already replaced
/// (for example while still typing) stops early.
static SEARCH_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Comma-separated globs; when non-empty only matching files are searched.
    pub include: String,
    /// Comma-separated globs of files and folders to leave out.
    pub exclude: String,
    pub max_results: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineMatch {
    /// 1-based line number.
    pub line: usize,
    /// 1-based column of the first match, in UTF-16 code units.
    pub column: usize,
    /// The line, trimmed around the match when long.
    pub preview: String,
    /// `[start, end)` ranges inside `preview`, in UTF-16 code units.
    pub ranges: Vec<[usize; 2]>,
    /// Full untrimmed line text without BOM or line ending, for replace verification and previews.
    #[serde(skip_serializing)]
    pub line_text: String,
    /// `[start, end)` ranges inside `line_text`, in UTF-16 code units.
    #[serde(skip_serializing)]
    pub line_ranges: Vec<[usize; 2]>,
}

/// Parameters shared by dry-run count, replace-all, replace-in-file, and single-match replace.
#[derive(Debug, Clone, Default)]
pub struct ReplaceRequest {
    pub query: String,
    pub replacement: String,
    pub options: SearchOptions,
    /// Workspace-relative `/`-separated paths that have unsaved edits and must be skipped.
    pub excluded_paths: Vec<String>,
    /// Maximum total bytes of old + new texts retained for undo; 0 disables undo capture.
    pub undo_budget_bytes: usize,
}

/// Identifies a match (or span of matches) on one line for verified single-match replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleMatchTarget {
    /// 1-based line number.
    pub line: usize,
    /// 0-based `[start, end)` column range on the line in UTF-16 code units.
    pub columns: [usize; 2],
    /// Exact untrimmed line text (without BOM or line ending) expected on disk.
    pub expected_line: String,
}

/// Result of a dry-run count across the folder before replacing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplacePreviewCount {
    pub files: usize,
    pub matches: usize,
    pub skipped_dirty: usize,
    /// Estimated total bytes of old + new contents needed to support undo.
    pub undo_bytes: u64,
}

/// Snapshot of one file changed by a replace operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacedFile {
    pub path: String,
    pub replacements: usize,
    pub old_text: String,
    pub new_text: String,
}

/// Outcome of a replace operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplaceResult {
    pub files_changed: usize,
    pub replacements: usize,
    pub skipped_dirty: usize,
    pub failed_files: Vec<String>,
    /// Per-file old/new texts for undo (empty when `undo_overflow` is true).
    pub undo_files: Vec<ReplacedFile>,
    /// Set when total old + new bytes exceeded `undo_budget_bytes`.
    pub undo_overflow: bool,
    /// Up to [`HISTORY_SAMPLE_LIMIT`] `(path, old_text, new_text)` samples populated only when
    /// `undo_overflow` drops `undo_files`, so edit history can still record line counts.
    pub history_samples: Vec<(String, String, String)>,
}

/// One file to restore during undo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    pub path: String,
    pub old_text: String,
    pub written_text: String,
}

/// Outcome of undoing the last replacement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UndoResult {
    pub restored: Vec<String>,
    pub skipped_dirty: usize,
    pub skipped_changed: usize,
    pub failed_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileMatches {
    /// Relative to `root`, always `/`-separated.
    pub path: String,
    pub matches: Vec<LineMatch>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub files: Vec<FileMatches>,
    /// More matches exist than were returned.
    pub truncated: bool,
    pub searched_files: usize,
}

fn invalid_query(message: impl Into<String>) -> FsError {
    FsError { kind: "invalid_query", message: message.into() }
}

/// Compiled search matcher shared by search, replace, and replacement previews.
#[derive(Clone)]
pub struct SearchMatcher {
    re: Regex,
    regex_mode: bool,
}

impl SearchMatcher {
    pub fn new(query: &str, opts: &SearchOptions) -> Result<Self, FsError> {
        Ok(Self { re: build_regex(query, opts)?, regex_mode: opts.regex })
    }

    /// For each non-empty match on `line`, returns `(byte_start, byte_end, expanded_replacement)`.
    pub fn line_replacements(&self, line: &str, replacement: &str) -> Vec<(usize, usize, String)> {
        let mut out = Vec::new();
        for caps in self.re.captures_iter(line) {
            let m = caps.get(0).expect("full match");
            if m.start() == m.end() {
                continue;
            }
            let mut expanded = String::new();
            expand_replacement(&caps, replacement, self.regex_mode, &mut expanded);
            out.push((m.start(), m.end(), expanded));
        }
        out
    }
}

fn expand_replacement(caps: &Captures<'_>, replacement: &str, regex_mode: bool, out: &mut String) {
    if regex_mode {
        caps.expand(replacement, out);
    } else {
        out.push_str(replacement);
    }
}

fn strip_bom(text: &str) -> (&'static str, &str) {
    match text.strip_prefix('\u{FEFF}') {
        Some(rest) => ("\u{FEFF}", rest),
        None => ("", text),
    }
}

fn split_line_ending(raw_line: &str) -> (&str, &'static str) {
    if let Some(line) = raw_line.strip_suffix("\r\n") {
        (line, "\r\n")
    } else if let Some(line) = raw_line.strip_suffix('\n') {
        (line, "\n")
    } else {
        (raw_line, "")
    }
}

fn build_walker(canon: &Path, exclude: Option<Gitignore>) -> ignore::Walk {
    let mut walker = WalkBuilder::new(canon);
    walker
        .hidden(true)
        .git_ignore(true)
        .git_exclude(true)
        .ignore(true)
        .require_git(false)
        .follow_links(false)
        .sort_by_file_name(|a, b| a.cmp(b));
    // Excluded folders are pruned here, so their contents are never visited.
    let root = canon.to_path_buf();
    walker.filter_entry(move |entry| {
        let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
        if is_dir && entry.depth() > 0 {
            let name = entry.file_name().to_string_lossy();
            if ALWAYS_SKIPPED.contains(&name.as_ref()) {
                return false;
            }
        }
        match (&exclude, entry.path().strip_prefix(&root)) {
            (Some(ex), Ok(rel)) if entry.depth() > 0 => !ex.matched(rel, is_dir).is_ignore(),
            _ => true,
        }
    });
    walker.build()
}

/// Build the line matcher from the query and the toggles.
pub(crate) fn build_regex(query: &str, opts: &SearchOptions) -> Result<Regex, FsError> {
    let mut pattern = if opts.regex { query.to_string() } else { regex::escape(query) };
    if opts.whole_word {
        pattern = format!(r"\b(?:{pattern})\b");
    }
    if !opts.case_sensitive {
        pattern = format!("(?i){pattern}");
    }
    Regex::new(&pattern).map_err(|e| match e {
        regex::Error::CompiledTooBig(_) => invalid_query("정규식이 너무 복잡해요. 조금 더 단순하게 바꿔 주세요."),
        _ => invalid_query("정규식이 올바르지 않아요. 괄호나 특수 문자를 확인해 주세요."),
    })
}

/// Split a comma-separated glob list, keeping commas inside `{a,b}` groups.
pub(crate) fn parse_globs(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '{' => {
                depth += 1;
                cur.push(ch);
            }
            '}' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ',' if depth == 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(ch),
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|g| {
            let g = g.trim();
            let g = g.trim_start_matches('!');
            let g = g.strip_prefix("./").unwrap_or(g);
            g.trim_end_matches('/').to_string()
        })
        .filter(|g| !g.is_empty())
        .collect()
}

/// Compile globs with gitignore semantics: `*.ts` matches at any depth,
/// `src/**` is anchored to the root, and a folder name covers its contents.
fn build_globs(root: &Path, raw: &str, label: &str) -> Result<Option<Gitignore>, FsError> {
    let globs = parse_globs(raw);
    if globs.is_empty() {
        return Ok(None);
    }
    let mut builder = GitignoreBuilder::new(root);
    for glob in &globs {
        builder
            .add_line(None, glob)
            .map_err(|_| invalid_query(format!("{label} 패턴이 올바르지 않아요: {glob}")))?;
    }
    builder
        .build()
        .map(Some)
        .map_err(|_| invalid_query(format!("{label} 패턴이 올바르지 않아요.")))
}

fn rel_string(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Read a text file for searching, or `None` when it is too large, binary or unreadable.
fn read_text(path: &Path, len: u64) -> Option<String> {
    if len > MAX_READ_BYTES {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::with_capacity(len as usize);
    file.by_ref().take(MAX_READ_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_READ_BYTES {
        return None;
    }
    let sniff = &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)];
    if sniff.contains(&0) {
        return None;
    }
    Some(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Byte offset `n` characters before `from`, but not before `floor`.
fn back_chars(line: &str, from: usize, n: usize, floor: usize) -> usize {
    line[floor..from]
        .char_indices()
        .rev()
        .take(n)
        .last()
        .map_or(from, |(i, _)| floor + i)
}

/// Byte offset `n` characters after `from`, or the end of the line.
fn forward_chars(line: &str, from: usize, n: usize) -> usize {
    line[from..].char_indices().nth(n).map_or(line.len(), |(i, _)| from + i)
}

/// Build the preview for one line from byte ranges of its matches.
pub(crate) fn make_preview(line: &str, spans: &[(usize, usize)]) -> (String, usize, Vec<[usize; 2]>) {
    let first = spans.first().map_or(0, |s| s.0);
    let column = utf16_len(&line[..first]) + 1;
    let lead = (line.len() - line.trim_start().len()).min(first);

    let (start, end) = if line[lead..].chars().count() <= PREVIEW_CHARS {
        (lead, line.len())
    } else {
        let start = back_chars(line, first, PREVIEW_CONTEXT_BEFORE, lead);
        (start, forward_chars(line, start, PREVIEW_CHARS))
    };
    let prefix = if start > lead { "…" } else { "" };
    let suffix = if end < line.len() { "…" } else { "" };
    let preview = format!("{prefix}{}{suffix}", &line[start..end]);

    let shift = utf16_len(prefix);
    let ranges = spans
        .iter()
        .filter(|(s, e)| *e > start && *s < end)
        .map(|&(s, e)| {
            let s = s.max(start);
            let e = e.min(end);
            let a = shift + utf16_len(&line[start..s]);
            [a, a + utf16_len(&line[s..e])]
        })
        .collect();
    (preview, column, ranges)
}

/// Search `root` for `query`. `cancelled` is polled between files.
pub(crate) fn search(
    root: &str,
    query: &str,
    opts: &SearchOptions,
    cancelled: &dyn Fn() -> bool,
) -> Result<SearchResult, FsError> {
    let canon = canonical_root(root)?;
    if query.is_empty() {
        return Ok(SearchResult::default());
    }
    let re = build_regex(query, opts)?;
    let include = build_globs(&canon, &opts.include, "포함할 파일")?;
    let exclude = build_globs(&canon, &opts.exclude, "제외할 파일")?;
    let max = opts.max_results.filter(|&m| m > 0).unwrap_or(DEFAULT_MAX_RESULTS);

    let mut result = SearchResult::default();
    let mut total = 0usize;
    'files: for entry in build_walker(&canon, exclude) {
        if cancelled() {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&canon) else { continue };
        if let Some(inc) = &include {
            if !inc.matched_path_or_any_parents(rel, false).is_ignore() {
                continue;
            }
        }
        let len = entry.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
        let Some(text) = read_text(entry.path(), len) else { continue };
        result.searched_files += 1;

        let (_, body) = strip_bom(&text);
        let mut matches = Vec::new();
        for (idx, raw_line) in body.split_inclusive('\n').enumerate() {
            let (line, _) = split_line_ending(raw_line);
            let mut spans = Vec::new();
            for m in re.find_iter(line) {
                if m.start() == m.end() {
                    continue;
                }
                if total == max {
                    result.truncated = true;
                    break;
                }
                total += 1;
                spans.push((m.start(), m.end()));
            }
            if !spans.is_empty() {
                let (preview, column, ranges) = make_preview(line, &spans);
                let line_ranges = spans
                    .iter()
                    .map(|&(s, e)| {
                        let a = utf16_len(&line[..s]);
                        [a, a + utf16_len(&line[s..e])]
                    })
                    .collect();
                matches.push(LineMatch {
                    line: idx + 1,
                    column,
                    preview,
                    ranges,
                    line_text: line.to_owned(),
                    line_ranges,
                });
            }
            if result.truncated {
                break;
            }
        }
        if !matches.is_empty() {
            result.files.push(FileMatches { path: rel_string(rel), matches });
        }
        if result.truncated {
            break 'files;
        }
    }
    Ok(result)
}

/// Replace every non-empty match in `text`, preserving BOM, CRLF/LF, and missing final newline.
/// Returns `(new_text, count)` with `count == 0` when nothing changed.
fn replace_in_text(text: &str, matcher: &SearchMatcher, replacement: &str) -> (String, usize) {
    let (bom, body) = strip_bom(text);
    let mut out = String::new();
    let mut total = 0usize;

    for raw_line in body.split_inclusive('\n') {
        let (line, ending) = split_line_ending(raw_line);
        let mut last = 0usize;
        let mut line_matches = 0usize;
        for caps in matcher.re.captures_iter(line) {
            let m = caps.get(0).expect("full match");
            if m.start() == m.end() {
                continue;
            }
            if total == 0 {
                // Lazily copy everything up to the start of this line.
                let prefix_len = raw_line.as_ptr() as usize - body.as_ptr() as usize;
                out.reserve(text.len());
                out.push_str(bom);
                out.push_str(&body[..prefix_len]);
            }
            out.push_str(&line[last..m.start()]);
            expand_replacement(&caps, replacement, matcher.regex_mode, &mut out);
            last = m.end();
            line_matches += 1;
            total += 1;
        }
        if line_matches > 0 {
            out.push_str(&line[last..]);
            out.push_str(ending);
        } else if total > 0 {
            out.push_str(raw_line);
        }
    }

    if total == 0 || out == text {
        return (String::new(), 0);
    }
    (out, total)
}

/// Replace the verified match(es) within `target.columns` on `target.line`, refusing if the line
/// changed or the match no longer occupies `target.columns`.
fn replace_single_in_text(
    text: &str,
    matcher: &SearchMatcher,
    replacement: &str,
    target: &SingleMatchTarget,
) -> Result<(String, usize), FsError> {
    if target.line == 0 || target.columns[0] >= target.columns[1] {
        return Err(FsError::conflict("바꿀 항목을 찾을 수 없어요."));
    }
    let (bom, body) = strip_bom(text);
    let mut out = String::with_capacity(text.len());
    out.push_str(bom);

    let mut found_line = false;
    let mut replaced = 0usize;

    for (idx, raw_line) in body.split_inclusive('\n').enumerate() {
        if idx + 1 != target.line {
            out.push_str(raw_line);
            continue;
        }
        found_line = true;
        let (line, ending) = split_line_ending(raw_line);
        if line != target.expected_line {
            return Err(FsError::conflict("파일 내용이 바뀌어서 항목을 바꿀 수 없어요."));
        }

        let mut selected: Vec<(usize, usize, usize, usize, String)> = Vec::new();
        for caps in matcher.re.captures_iter(line) {
            let m = caps.get(0).expect("full match");
            if m.start() == m.end() {
                continue;
            }
            let c_start = utf16_len(&line[..m.start()]);
            let c_end = c_start + utf16_len(&line[m.start()..m.end()]);
            if c_start >= target.columns[0] && c_end <= target.columns[1] {
                let mut expanded = String::new();
                expand_replacement(&caps, replacement, matcher.regex_mode, &mut expanded);
                selected.push((m.start(), m.end(), c_start, c_end, expanded));
            }
        }
        let valid = selected
            .first()
            .zip(selected.last())
            .is_some_and(|(first, last)| first.2 == target.columns[0] && last.3 == target.columns[1]);
        if !valid {
            return Err(FsError::conflict("바꿀 항목을 찾을 수 없어요."));
        }

        let mut last = 0usize;
        for (b_start, b_end, _, _, expanded) in selected {
            out.push_str(&line[last..b_start]);
            out.push_str(&expanded);
            last = b_end;
            replaced += 1;
        }
        out.push_str(&line[last..]);
        out.push_str(ending);
    }

    if !found_line {
        return Err(FsError::conflict("파일 내용이 바뀌어서 항목을 바꿀 수 없어요."));
    }
    if out == text {
        return Ok((String::new(), 0));
    }
    Ok((out, replaced))
}

fn record_replaced_file(
    result: &mut ReplaceResult,
    undo_bytes: &mut usize,
    undo_budget_bytes: usize,
    path: String,
    replacements: usize,
    old_text: String,
    new_text: String,
) {
    result.files_changed += 1;
    result.replacements += replacements;
    let delta = old_text.len().saturating_add(new_text.len());
    *undo_bytes = undo_bytes.saturating_add(delta);
    if !result.undo_overflow && *undo_bytes <= undo_budget_bytes {
        result.undo_files.push(ReplacedFile { path, replacements, old_text, new_text });
        return;
    }
    if !result.undo_overflow {
        result.undo_overflow = true;
        result.history_samples = result
            .undo_files
            .drain(..)
            .take(HISTORY_SAMPLE_LIMIT)
            .map(|f| (f.path, f.old_text, f.new_text))
            .collect();
        result.undo_files.clear();
    }
    if result.history_samples.len() < HISTORY_SAMPLE_LIMIT {
        result.history_samples.push((path, old_text, new_text));
    }
}

/// Dry-run count of every match across `root` (without display limit), skipping dirty files.
pub fn count_replace_blocking(root: &str, req: &ReplaceRequest) -> Result<ReplacePreviewCount, FsError> {
    let canon = canonical_root(root)?;
    if req.query.is_empty() {
        return Ok(ReplacePreviewCount::default());
    }
    let matcher = SearchMatcher::new(&req.query, &req.options)?;
    let include = build_globs(&canon, &req.options.include, "포함할 파일")?;
    let exclude = build_globs(&canon, &req.options.exclude, "제외할 파일")?;
    let excluded: HashSet<&str> = req.excluded_paths.iter().map(String::as_str).collect();

    let mut preview = ReplacePreviewCount::default();
    for entry in build_walker(&canon, exclude) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&canon) else { continue };
        if let Some(inc) = &include {
            if !inc.matched_path_or_any_parents(rel, false).is_ignore() {
                continue;
            }
        }
        let rel_path = rel_string(rel);
        let Ok(content) = files::read_file_in(&canon, &rel_path) else { continue };
        let (new_text, count) = replace_in_text(&content.text, &matcher, &req.replacement);
        if count == 0 {
            continue;
        }
        if excluded.contains(rel_path.as_str()) {
            preview.skipped_dirty += 1;
            continue;
        }
        preview.files += 1;
        preview.matches += count;
        let bytes = (content.text.len() as u64).saturating_add(new_text.len() as u64);
        preview.undo_bytes = preview.undo_bytes.saturating_add(bytes);
    }
    Ok(preview)
}

/// Replace every match across `root` (without display limit). One failing file does not stop others.
pub fn replace_all_blocking(root: &str, req: &ReplaceRequest) -> Result<ReplaceResult, FsError> {
    let canon = canonical_root(root)?;
    if req.query.is_empty() {
        return Ok(ReplaceResult::default());
    }
    let matcher = SearchMatcher::new(&req.query, &req.options)?;
    let include = build_globs(&canon, &req.options.include, "포함할 파일")?;
    let exclude = build_globs(&canon, &req.options.exclude, "제외할 파일")?;
    let excluded: HashSet<&str> = req.excluded_paths.iter().map(String::as_str).collect();

    let mut result = ReplaceResult::default();
    let mut undo_bytes = 0usize;
    for entry in build_walker(&canon, exclude) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&canon) else { continue };
        if let Some(inc) = &include {
            if !inc.matched_path_or_any_parents(rel, false).is_ignore() {
                continue;
            }
        }
        let rel_path = rel_string(rel);
        let content = match files::read_file_in(&canon, &rel_path) {
            Ok(content) => content,
            Err(err) if matches!(err.kind, "too_large" | "binary" | "invalid_path") => continue,
            Err(_) => {
                result.failed_files.push(rel_path);
                continue;
            }
        };
        let (new_text, count) = replace_in_text(&content.text, &matcher, &req.replacement);
        if count == 0 {
            continue;
        }
        if excluded.contains(rel_path.as_str()) {
            result.skipped_dirty += 1;
            continue;
        }
        match files::write_file_in(&canon, &rel_path, &new_text, Some(content.mtime)) {
            Ok(_) => record_replaced_file(
                &mut result,
                &mut undo_bytes,
                req.undo_budget_bytes,
                rel_path,
                count,
                content.text,
                new_text,
            ),
            Err(_) => result.failed_files.push(rel_path),
        }
    }
    Ok(result)
}

/// Replace every match in one file, skipping it when listed in `req.excluded_paths`.
pub fn replace_in_file_blocking(
    root: &str,
    path: &str,
    req: &ReplaceRequest,
) -> Result<ReplaceResult, FsError> {
    let canon = canonical_root(root)?;
    if req.query.is_empty() {
        return Ok(ReplaceResult::default());
    }
    let matcher = SearchMatcher::new(&req.query, &req.options)?;
    if req.excluded_paths.iter().any(|p| p == path) {
        return Ok(ReplaceResult { skipped_dirty: 1, ..Default::default() });
    }
    let content = files::read_file_in(&canon, path)?;
    let (new_text, count) = replace_in_text(&content.text, &matcher, &req.replacement);
    if count == 0 {
        return Ok(ReplaceResult::default());
    }
    files::write_file_in(&canon, path, &new_text, Some(content.mtime))?;
    let mut result = ReplaceResult::default();
    let mut undo_bytes = 0usize;
    record_replaced_file(
        &mut result,
        &mut undo_bytes,
        req.undo_budget_bytes,
        path.to_owned(),
        count,
        content.text,
        new_text,
    );
    Ok(result)
}

/// Replace a single verified match in one file, refusing if the line changed.
pub fn replace_match_blocking(
    root: &str,
    path: &str,
    req: &ReplaceRequest,
    target: &SingleMatchTarget,
) -> Result<ReplaceResult, FsError> {
    let canon = canonical_root(root)?;
    if req.query.is_empty() {
        return Ok(ReplaceResult::default());
    }
    let matcher = SearchMatcher::new(&req.query, &req.options)?;
    if req.excluded_paths.iter().any(|p| p == path) {
        return Ok(ReplaceResult { skipped_dirty: 1, ..Default::default() });
    }
    let content = files::read_file_in(&canon, path)?;
    let (new_text, count) = replace_single_in_text(&content.text, &matcher, &req.replacement, target)?;
    if count == 0 {
        return Ok(ReplaceResult::default());
    }
    files::write_file_in(&canon, path, &new_text, Some(content.mtime))?;
    let mut result = ReplaceResult::default();
    let mut undo_bytes = 0usize;
    record_replaced_file(
        &mut result,
        &mut undo_bytes,
        req.undo_budget_bytes,
        path.to_owned(),
        count,
        content.text,
        new_text,
    );
    Ok(result)
}

/// Restore previous texts from the last replacement, only for files whose content still equals
/// what was written and that are not in `excluded_paths`.
pub fn undo_replace_blocking(
    root: &str,
    entries: &[UndoEntry],
    excluded_paths: &[String],
) -> Result<UndoResult, FsError> {
    let canon = canonical_root(root)?;
    let excluded: HashSet<&str> = excluded_paths.iter().map(String::as_str).collect();
    let mut result = UndoResult::default();

    for entry in entries {
        if excluded.contains(entry.path.as_str()) {
            result.skipped_dirty += 1;
            continue;
        }
        let current = match files::read_file_in(&canon, &entry.path) {
            Ok(content) => content,
            Err(err) if err.kind == "not_found" => {
                result.skipped_changed += 1;
                continue;
            }
            Err(_) => {
                result.failed_files.push(entry.path.clone());
                continue;
            }
        };
        if current.text != entry.written_text {
            result.skipped_changed += 1;
            continue;
        }
        match files::write_file_in(&canon, &entry.path, &entry.old_text, Some(current.mtime)) {
            Ok(_) => result.restored.push(entry.path.clone()),
            Err(err) if err.kind == "conflict" => result.skipped_changed += 1,
            Err(_) => result.failed_files.push(entry.path.clone()),
        }
    }
    Ok(result)
}

pub async fn search_text(root: String, query: String, opts: SearchOptions) -> Result<SearchResult, FsError> {
    let cancelled = next_search();
    tokio::task::spawn_blocking(move || search(&root, &query, &opts, &cancelled))
        .await
        .map_err(|e| FsError::io(format!("작업 실행에 실패했어요: {e}")))?
}

/// Like [`search_text`], on the calling thread.
pub fn search_text_blocking(root: &str, query: &str, opts: &SearchOptions) -> Result<SearchResult, FsError> {
    search(root, query, opts, &next_search())
}

/// Stops the search that is running; the returned check says whether a later one has stopped this one.
fn next_search() -> impl Fn() -> bool + Send {
    let seq = SEARCH_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    move || SEARCH_SEQ.load(Ordering::SeqCst) != seq
}

/// Walk `root` with the same ignore/hidden rules as [`search`] and return `/`-separated relative file paths.
pub fn list_files_in(root: &str, limit: Option<usize>) -> Result<Vec<String>, FsError> {
    let canon = canonical_root(root)?;
    let max = limit.filter(|&n| n > 0).unwrap_or(DEFAULT_MAX_FILES);

    let mut walker = WalkBuilder::new(&canon);
    walker
        .hidden(true)
        .git_ignore(true)
        .git_exclude(true)
        .ignore(true)
        .require_git(false)
        .follow_links(false)
        .sort_by_file_name(|a, b| a.cmp(b));
    walker.filter_entry(|entry| {
        if entry.depth() > 0 && entry.file_type().is_some_and(|t| t.is_dir()) {
            let name = entry.file_name().to_string_lossy();
            if ALWAYS_SKIPPED.contains(&name.as_ref()) {
                return false;
            }
        }
        true
    });

    let mut files = Vec::new();
    for entry in walker.build() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&canon) else { continue };
        files.push(rel_string(rel));
        if files.len() >= max {
            break;
        }
    }
    Ok(files)
}

pub async fn list_files(root: String, limit: Option<usize>) -> Result<Vec<String>, FsError> {
    tokio::task::spawn_blocking(move || list_files_in(&root, limit))
        .await
        .map_err(|e| FsError::io(format!("작업 실행에 실패했어요: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!("baton-search-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, rel: &str, contents: impl AsRef<[u8]>) {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        fn root(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn run(dir: &TempDir, query: &str, opts: SearchOptions) -> SearchResult {
        search(&dir.root(), query, &opts, &|| false).unwrap()
    }

    fn paths(r: &SearchResult) -> Vec<&str> {
        r.files.iter().map(|f| f.path.as_str()).collect()
    }

    fn count(r: &SearchResult) -> usize {
        r.files.iter().flat_map(|f| &f.matches).map(|m| m.ranges.len()).sum()
    }

    #[test]
    fn literal_search_escapes_special_characters() {
        let dir = TempDir::new("literal");
        dir.write("a.txt", "let x = foo(1);\nfoo.bar\nfooXbar\n");
        let r = run(&dir, "foo.bar", SearchOptions::default());
        assert_eq!(paths(&r), ["a.txt"]);
        let m = &r.files[0].matches;
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].line, 2);
        assert_eq!(m[0].column, 1);
        assert_eq!(m[0].ranges, [[0, 7]]);
        assert_eq!(r.searched_files, 1);
        assert!(!r.truncated);

        let r = run(&dir, "foo(1)", SearchOptions::default());
        assert_eq!(r.files[0].matches[0].line, 1);
        assert_eq!(r.files[0].matches[0].column, 9);
    }

    #[test]
    fn case_sensitivity_toggle() {
        let dir = TempDir::new("case");
        dir.write("a.txt", "Hello\nhello\nHELLO\n");
        let r = run(&dir, "hello", SearchOptions::default());
        assert_eq!(count(&r), 3);
        let r = run(&dir, "hello", SearchOptions { case_sensitive: true, ..Default::default() });
        assert_eq!(count(&r), 1);
        assert_eq!(r.files[0].matches[0].line, 2);
    }

    #[test]
    fn whole_word_toggle() {
        let dir = TempDir::new("word");
        dir.write("a.txt", "cat concat cats cat\n");
        let r = run(&dir, "cat", SearchOptions::default());
        assert_eq!(count(&r), 4);
        let r = run(&dir, "cat", SearchOptions { whole_word: true, ..Default::default() });
        assert_eq!(r.files[0].matches[0].ranges, [[0, 3], [16, 19]]);
    }

    #[test]
    fn regex_search() {
        let dir = TempDir::new("regex");
        dir.write("a.rs", "fn alpha() {}\nlet beta = 1;\nfn gamma_2() {}\n");
        let opts = SearchOptions { regex: true, ..Default::default() };
        let r = run(&dir, r"fn \w+\(", opts.clone());
        let lines: Vec<usize> = r.files[0].matches.iter().map(|m| m.line).collect();
        assert_eq!(lines, [1, 3]);
        assert_eq!(r.files[0].matches[1].ranges, [[0, 11]]);
        // Empty matches are skipped instead of flooding results.
        let r = run(&dir, "x*", opts);
        assert!(r.files.is_empty());
    }

    #[test]
    fn invalid_regex_returns_korean_error() {
        let dir = TempDir::new("badregex");
        dir.write("a.txt", "x\n");
        let opts = SearchOptions { regex: true, ..Default::default() };
        let err = search(&dir.root(), "(unclosed", &opts, &|| false).unwrap_err();
        assert_eq!(err.kind, "invalid_query");
        assert!(err.message.contains("정규식이 올바르지 않아요"), "{}", err.message);
        // The same text is fine as a literal search.
        assert!(search(&dir.root(), "(unclosed", &SearchOptions::default(), &|| false).is_ok());
    }

    #[test]
    fn include_and_exclude_globs() {
        let dir = TempDir::new("globs");
        dir.write("src/a.ts", "needle\n");
        dir.write("src/b.tsx", "needle\n");
        dir.write("src/gen/c.ts", "needle\n");
        dir.write("docs/d.md", "needle\n");
        dir.write("e.ts", "needle\n");

        let r = run(&dir, "needle", SearchOptions { include: "*.ts".into(), ..Default::default() });
        assert_eq!(paths(&r), ["e.ts", "src/a.ts", "src/gen/c.ts"]);

        let r = run(&dir, "needle", SearchOptions { include: "src/**, *.md".into(), ..Default::default() });
        assert_eq!(paths(&r), ["docs/d.md", "src/a.ts", "src/b.tsx", "src/gen/c.ts"]);

        let r = run(&dir, "needle", SearchOptions { include: "src".into(), ..Default::default() });
        assert_eq!(paths(&r), ["src/a.ts", "src/b.tsx", "src/gen/c.ts"]);

        let r = run(&dir, "needle", SearchOptions { include: "*.{ts,tsx}".into(), ..Default::default() });
        assert_eq!(paths(&r), ["e.ts", "src/a.ts", "src/b.tsx", "src/gen/c.ts"]);

        let r = run(
            &dir,
            "needle",
            SearchOptions { include: "src/**".into(), exclude: "gen, *.tsx".into(), ..Default::default() },
        );
        assert_eq!(paths(&r), ["src/a.ts"]);
        assert_eq!(r.searched_files, 1);
    }

    #[test]
    fn parse_globs_splits_outside_braces() {
        assert_eq!(parse_globs(" src/**, *.ts ,, ./lib/ "), ["src/**", "*.ts", "lib"]);
        assert_eq!(parse_globs("*.{ts,tsx},docs"), ["*.{ts,tsx}", "docs"]);
        assert!(parse_globs("  ").is_empty());
    }

    #[test]
    fn respects_gitignore_hidden_and_always_skipped_folders() {
        let dir = TempDir::new("ignore");
        dir.write(".gitignore", "dist/\n*.log\n");
        dir.write("keep.txt", "needle\n");
        dir.write("dist/out.js", "needle\n");
        dir.write("debug.log", "needle\n");
        dir.write(".hidden/x.txt", "needle\n");
        dir.write("node_modules/pkg/index.js", "needle\n");
        dir.write("target/debug/y.txt", "needle\n");
        dir.write(".baton/z.txt", "needle\n");
        dir.write("sub/.ignore", "skip.txt\n");
        dir.write("sub/skip.txt", "needle\n");
        dir.write("sub/ok.txt", "needle\n");
        let r = run(&dir, "needle", SearchOptions::default());
        assert_eq!(paths(&r), ["keep.txt", "sub/ok.txt"]);
    }

    #[test]
    fn skips_binary_and_large_files() {
        let dir = TempDir::new("binary");
        let mut bin = b"needle\n".to_vec();
        bin.push(0);
        dir.write("bin.dat", bin);
        let mut big = "needle\n".repeat(10).into_bytes();
        big.resize(MAX_READ_BYTES as usize + 1, b'a');
        dir.write("big.txt", big);
        dir.write("text.txt", "needle\n");
        let r = run(&dir, "needle", SearchOptions::default());
        assert_eq!(paths(&r), ["text.txt"]);
        assert_eq!(r.searched_files, 1);
    }

    #[test]
    fn stops_at_max_results_and_sets_truncated() {
        let dir = TempDir::new("limit");
        dir.write("a.txt", "x x x\nx\n");
        dir.write("b.txt", "x\n");
        let r = run(&dir, "x", SearchOptions { max_results: Some(3), ..Default::default() });
        assert_eq!(count(&r), 3);
        assert!(r.truncated);
        assert_eq!(paths(&r), ["a.txt"]);

        // Exactly at the limit is not truncated.
        let r = run(&dir, "x", SearchOptions { max_results: Some(5), ..Default::default() });
        assert_eq!(count(&r), 5);
        assert!(!r.truncated);
    }

    #[test]
    fn cancelled_search_stops_early() {
        let dir = TempDir::new("cancel");
        dir.write("a.txt", "x\n");
        let r = search(&dir.root(), "x", &SearchOptions::default(), &|| true).unwrap();
        assert!(r.files.is_empty());
    }

    #[test]
    fn missing_root_is_rejected() {
        let err = search("/definitely/not/here/baton", "x", &SearchOptions::default(), &|| false).unwrap_err();
        assert_eq!(err.kind, "not_found");
    }

    #[test]
    fn preview_trims_long_lines_and_shifts_ranges() {
        let line = format!("{}needle{}", "a".repeat(300), "b".repeat(300));
        let (preview, column, ranges) = make_preview(&line, &[(300, 306)]);
        assert_eq!(column, 301);
        assert!(preview.starts_with('…') && preview.ends_with('…'));
        assert_eq!(preview.chars().count(), PREVIEW_CHARS + 2);
        let [s, e] = ranges[0];
        let units: Vec<u16> = preview.encode_utf16().collect();
        assert_eq!(String::from_utf16(&units[s..e]).unwrap(), "needle");
    }

    #[test]
    fn preview_strips_indent_and_counts_utf16() {
        let line = "    const 한글 = \"😀 needle\";";
        let start = line.find("needle").unwrap();
        let (preview, column, ranges) = make_preview(line, &[(start, start + 6)]);
        assert_eq!(preview, "const 한글 = \"😀 needle\";");
        // 4 spaces + `const 한글 = "` (12 units) + emoji (2 units) + space, then 1-based.
        assert_eq!(column, 4 + 12 + 2 + 1 + 1);
        let units: Vec<u16> = preview.encode_utf16().collect();
        assert_eq!(String::from_utf16(&units[ranges[0][0]..ranges[0][1]]).unwrap(), "needle");
    }

    #[test]
    fn list_files_respects_gitignore_hidden_and_always_skipped() {
        let dir = TempDir::new("list-ignore");
        dir.write(".gitignore", "dist/\n*.log\n");
        dir.write("README.md", "hi\n");
        dir.write("src/main.rs", "fn main() {}\n");
        dir.write("dist/bundle.js", "x\n");
        dir.write("app.log", "x\n");
        dir.write(".hidden/secret.txt", "x\n");
        dir.write("node_modules/pkg/index.js", "x\n");
        dir.write("target/debug/bin", "x\n");
        dir.write(".baton/session.json", "x\n");

        let files = list_files_in(&dir.root(), None).unwrap();
        assert_eq!(files, ["README.md", "src/main.rs"]);
    }

    #[test]
    fn list_files_respects_limit() {
        let dir = TempDir::new("list-limit");
        dir.write("a.txt", "1");
        dir.write("b.txt", "2");
        dir.write("c.txt", "3");

        let files = list_files_in(&dir.root(), Some(2)).unwrap();
        assert_eq!(files, ["a.txt", "b.txt"]);
    }

    #[test]
    fn list_files_rejects_missing_root() {
        let err = list_files_in("/definitely/not/here/baton", None).unwrap_err();
        assert_eq!(err.kind, "not_found");
    }

    fn req(query: &str, replacement: &str, options: SearchOptions) -> ReplaceRequest {
        ReplaceRequest {
            query: query.into(),
            replacement: replacement.into(),
            options,
            excluded_paths: Vec::new(),
            undo_budget_bytes: 50 * 1024 * 1024,
        }
    }

    #[test]
    fn replace_literal_dollar_and_empty_deletion() {
        let dir = TempDir::new("rep-literal");
        dir.write("a.txt", "price is foo and foo\n");
        let r = replace_all_blocking(&dir.root(), &req("foo", "$1 $$ ${name}", SearchOptions::default())).unwrap();
        assert_eq!((r.files_changed, r.replacements), (1, 2));
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "price is $1 $$ ${name} and $1 $$ ${name}\n");

        // Empty replacement deletes matched text.
        let r = replace_all_blocking(&dir.root(), &req("$1 $$ ", "", SearchOptions::default())).unwrap();
        assert_eq!((r.files_changed, r.replacements), (1, 2));
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "price is ${name} and ${name}\n");
    }

    #[test]
    fn replace_regex_captures_named_and_escaped_dollar() {
        let dir = TempDir::new("rep-regex");
        dir.write("a.rs", "alpha_12 and beta_34\n");
        let opts = SearchOptions { regex: true, ..Default::default() };
        let r = replace_all_blocking(
            &dir.root(),
            &req(r"(?P<word>[a-z]+)_(?P<num>\d+)", "$$${num}:$1", opts),
        )
        .unwrap();
        assert_eq!((r.files_changed, r.replacements), (1, 2));
        assert_eq!(fs::read_to_string(dir.0.join("a.rs")).unwrap(), "$12:alpha and $34:beta\n");
    }

    #[test]
    fn replace_respects_case_whole_word_and_globs() {
        let dir = TempDir::new("rep-opts");
        dir.write("src/a.rs", "cat Cat concat cat\n");
        dir.write("docs/b.md", "cat Cat\n");
        let opts = SearchOptions {
            case_sensitive: true,
            whole_word: true,
            include: "src/**".into(),
            ..Default::default()
        };
        let r = replace_all_blocking(&dir.root(), &req("cat", "dog", opts)).unwrap();
        assert_eq!((r.files_changed, r.replacements), (1, 2));
        assert_eq!(fs::read_to_string(dir.0.join("src/a.rs")).unwrap(), "dog Cat concat dog\n");
        assert_eq!(fs::read_to_string(dir.0.join("docs/b.md")).unwrap(), "cat Cat\n");
    }

    #[test]
    fn replace_preserves_crlf_bom_missing_final_newline_and_permissions() {
        let dir = TempDir::new("rep-format");
        let original = "\u{FEFF}foo one\r\nfoo two\r\nfoo three";
        dir.write("a.txt", original.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.0.join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let r = replace_all_blocking(&dir.root(), &req("foo", "bar", SearchOptions::default())).unwrap();
        assert_eq!((r.files_changed, r.replacements), (1, 3));
        assert_eq!(fs::read(dir.0.join("a.txt")).unwrap(), "\u{FEFF}bar one\r\nbar two\r\nbar three".as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.0.join("a.txt")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
    }

    #[test]
    fn replace_multiple_matches_per_line_and_single_match_verification() {
        let dir = TempDir::new("rep-single");
        dir.write("a.txt", "cat and cat and cat\nsecond line\n");
        let found = run(&dir, "cat", SearchOptions::default());
        let line_match = &found.files[0].matches[0];
        assert_eq!(line_match.line_ranges, [[0, 3], [8, 11], [16, 19]]);

        // Replace only the second occurrence using its column range.
        let target = SingleMatchTarget {
            line: 1,
            columns: line_match.line_ranges[1],
            expected_line: line_match.line_text.clone(),
        };
        let r = replace_match_blocking(&dir.root(), "a.txt", &req("cat", "dog", SearchOptions::default()), &target)
            .unwrap();
        assert_eq!((r.files_changed, r.replacements), (1, 1));
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "cat and dog and cat\nsecond line\n");

        // Passing the stale expected_line is refused and leaves the file untouched.
        let err =
            replace_match_blocking(&dir.root(), "a.txt", &req("cat", "fox", SearchOptions::default()), &target)
                .unwrap_err();
        assert_eq!(err.kind, "conflict");
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "cat and dog and cat\nsecond line\n");
    }

    #[test]
    fn replace_zero_length_regex_does_not_loop_or_corrupt() {
        let dir = TempDir::new("rep-zero");
        dir.write("a.txt", "baab\n");
        let opts = SearchOptions { regex: true, ..Default::default() };
        let r = replace_all_blocking(&dir.root(), &req("x*", "Z", opts.clone())).unwrap();
        assert_eq!((r.files_changed, r.replacements), (0, 0));
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "baab\n");

        let r = replace_all_blocking(&dir.root(), &req("a*", "X", opts)).unwrap();
        assert_eq!((r.files_changed, r.replacements), (1, 1));
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "bXb\n");
    }

    #[test]
    fn replace_skips_dirty_binary_invalid_utf8_and_large_files() {
        let dir = TempDir::new("rep-skip");
        dir.write("clean.txt", "needle\n");
        dir.write("dirty.txt", "needle\n");
        dir.write("dirty-unrelated.txt", "other\n");
        let mut bin = b"needle\n".to_vec();
        bin.push(0);
        dir.write("bin.dat", bin);
        dir.write("bad-utf8.txt", [b'n', b'e', b'e', b'd', b'l', b'e', 0xff, b'\n']);
        let mut big = b"needle\n".to_vec();
        big.resize(MAX_READ_BYTES as usize + 1, b'a');
        dir.write("big.txt", big);

        let mut request = req("needle", "pin", SearchOptions::default());
        request.excluded_paths = vec!["dirty.txt".into(), "dirty-unrelated.txt".into()];

        let preview = count_replace_blocking(&dir.root(), &request).unwrap();
        assert_eq!((preview.files, preview.matches, preview.skipped_dirty), (1, 1, 1));

        let r = replace_all_blocking(&dir.root(), &request).unwrap();
        assert_eq!((r.files_changed, r.replacements, r.skipped_dirty), (1, 1, 1));
        assert!(r.failed_files.is_empty());
        assert_eq!(fs::read_to_string(dir.0.join("clean.txt")).unwrap(), "pin\n");
        assert_eq!(fs::read_to_string(dir.0.join("dirty.txt")).unwrap(), "needle\n");
        assert_eq!(fs::read(dir.0.join("bad-utf8.txt")).unwrap(), [b'n', b'e', b'e', b'd', b'l', b'e', 0xff, b'\n']);
    }

    #[test]
    fn replace_all_covers_matches_beyond_display_limit() {
        let dir = TempDir::new("rep-over-limit");
        let content = "needle\n".repeat(DEFAULT_MAX_RESULTS + 50);
        dir.write("many.txt", &content);

        let found = run(&dir, "needle", SearchOptions::default());
        assert!(found.truncated);

        let request = req("needle", "pin", SearchOptions::default());
        let preview = count_replace_blocking(&dir.root(), &request).unwrap();
        assert_eq!((preview.files, preview.matches), (1, DEFAULT_MAX_RESULTS + 50));

        let r = replace_all_blocking(&dir.root(), &request).unwrap();
        assert_eq!((r.files_changed, r.replacements), (1, DEFAULT_MAX_RESULTS + 50));
        assert_eq!(fs::read_to_string(dir.0.join("many.txt")).unwrap(), "pin\n".repeat(DEFAULT_MAX_RESULTS + 50));
    }

    #[test]
    fn undo_restores_only_unchanged_and_non_dirty_files() {
        let dir = TempDir::new("rep-undo");
        dir.write("a.txt", "old one\n");
        dir.write("b.txt", "old two\n");
        dir.write("c.txt", "old three\n");
        let r = replace_all_blocking(&dir.root(), &req("old", "new", SearchOptions::default())).unwrap();
        assert_eq!(r.files_changed, 3);
        let entries: Vec<UndoEntry> = r
            .undo_files
            .into_iter()
            .map(|f| UndoEntry { path: f.path, old_text: f.old_text, written_text: f.new_text })
            .collect();

        // Externally edit b.txt after the replacement.
        dir.write("b.txt", "edited outside\n");

        let undone = undo_replace_blocking(&dir.root(), &entries, &["c.txt".into()]).unwrap();
        assert_eq!(undone.restored, ["a.txt"]);
        assert_eq!(undone.skipped_changed, 1);
        assert_eq!(undone.skipped_dirty, 1);
        assert!(undone.failed_files.is_empty());
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "old one\n");
        assert_eq!(fs::read_to_string(dir.0.join("b.txt")).unwrap(), "edited outside\n");
        assert_eq!(fs::read_to_string(dir.0.join("c.txt")).unwrap(), "new three\n");
    }

    #[test]
    fn replace_and_undo_refuse_escaping_symlinks() {
        #[cfg(unix)]
        {
            let dir = TempDir::new("rep-symlink");
            let outside = TempDir::new("rep-outside");
            outside.write("secret.txt", "needle\n");
            dir.write("inside.txt", "needle\n");
            std::os::unix::fs::symlink(outside.0.join("secret.txt"), dir.0.join("escape.txt")).unwrap();

            let request = req("needle", "pin", SearchOptions::default());
            let err = replace_in_file_blocking(&dir.root(), "escape.txt", &request).unwrap_err();
            assert_eq!(err.kind, "invalid_path");

            let target = SingleMatchTarget { line: 1, columns: [0, 6], expected_line: "needle".into() };
            let err = replace_match_blocking(&dir.root(), "escape.txt", &request, &target).unwrap_err();
            assert_eq!(err.kind, "invalid_path");

            // replace_all ignores the escaping symlink and only touches inside.txt.
            let r = replace_all_blocking(&dir.root(), &request).unwrap();
            assert_eq!(r.files_changed, 1);
            assert_eq!(fs::read_to_string(dir.0.join("inside.txt")).unwrap(), "pin\n");
            assert_eq!(fs::read_to_string(outside.0.join("secret.txt")).unwrap(), "needle\n");

            // undo also refuses an escaping symlink.
            let entry = UndoEntry {
                path: "escape.txt".into(),
                old_text: "hacked\n".into(),
                written_text: "needle\n".into(),
            };
            let undone = undo_replace_blocking(&dir.root(), &[entry], &[]).unwrap();
            assert!(undone.restored.is_empty());
            assert_eq!(undone.failed_files, ["escape.txt"]);
            assert_eq!(fs::read_to_string(outside.0.join("secret.txt")).unwrap(), "needle\n");
        }
    }

    #[test]
    fn undo_budget_overflow_drops_undo_files_and_keeps_history_samples() {
        let dir = TempDir::new("rep-budget");
        dir.write("a.txt", "needle ".repeat(20));
        dir.write("b.txt", "needle ".repeat(20));
        let mut request = req("needle", "pin", SearchOptions::default());
        request.undo_budget_bytes = 50;
        let r = replace_all_blocking(&dir.root(), &request).unwrap();
        assert_eq!(r.files_changed, 2);
        assert!(r.undo_overflow);
        assert!(r.undo_files.is_empty());
        assert_eq!(r.history_samples.len(), 2);
    }
}
