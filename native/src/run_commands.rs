//! Default and user-saved run commands for open files, plus shell quoting, placeholder
//! expansion, and per-folder persistence in [`Prefs`].
//!
//! Saved commands live strictly in this device's `prefs.json` under [`PREF_KEY`] — never in the
//! workspace or `.baton/` — so a cloned repository can never supply a command.

use std::collections::{BTreeMap, HashSet};

pub use baton_core::terminal::{RunShell, run_shell as current_shell};
use gpui::App;
use serde_json::{Map, Value, json};

use crate::prefs::Prefs;

pub const PREF_KEY: &str = "runCommands";
pub const MAX_COMMANDS_PER_FOLDER: usize = 50;
pub const MAX_COMMAND_CHARS: usize = 2000;
pub const MAX_NAME_CHARS: usize = 120;

/// A concrete command ready to run in the terminal panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunCommand {
    pub name: String,
    pub command: String,
    /// Relative to the workspace folder (`""` = workspace folder).
    pub cwd: String,
}

/// Facts about files above a document in the workspace, passed into [`default_command`] so it
/// stays pure and testable without disk I/O.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFacts {
    /// Directory of the nearest `Cargo.toml` at or above the file (within the workspace), relative
    /// to the workspace folder (`""` = workspace root).
    pub cargo_dir: Option<String>,
}

/// One user-saved run command for a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedCommand {
    pub id: String,
    pub name: String,
    pub command: String,
    /// Relative to the workspace folder (`""` = workspace folder).
    pub cwd: String,
}

/// Saved commands and selection for one folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderCommands {
    pub commands: Vec<SavedCommand>,
    /// Selected saved command id, or `None` for "현재 파일".
    pub selected: Option<String>,
}

impl FolderCommands {
    pub fn selected_command(&self) -> Option<&SavedCommand> {
        let id = self.selected.as_deref()?;
        self.commands.iter().find(|cmd| cmd.id == id)
    }

    /// Drops a dangling selection that no longer matches any saved command.
    pub fn normalize_selected(&mut self) {
        if let Some(id) = &self.selected
            && !self.commands.iter().any(|cmd| cmd.id == *id)
        {
            self.selected = None;
        }
    }
}

/// Validation errors for the add/edit run command form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DraftErrors {
    pub name: Option<&'static str>,
    pub command: Option<&'static str>,
    pub cwd: Option<String>,
    pub general: Option<&'static str>,
}

impl DraftErrors {
    pub fn any(&self) -> bool {
        self.name.is_some() || self.command.is_some() || self.cwd.is_some() || self.general.is_some()
    }
}

/// Returns the `(dir, cargo_toml_path)` pairs to check, from the file's directory up to the
/// workspace root (`""`). Empty for non-`.rs` files.
pub fn cargo_toml_candidates(path_in_folder: &str) -> Vec<(String, String)> {
    let path = normalize_file_path(path_in_folder);
    if !path.ends_with(".rs") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut dir = parent_dir(&path);
    loop {
        let toml = if dir.is_empty() { "Cargo.toml".to_owned() } else { format!("{dir}/Cargo.toml") };
        out.push((dir.to_owned(), toml));
        if dir.is_empty() {
            break;
        }
        dir = parent_dir(dir);
    }
    out
}

/// Quotes a file path or argument safely for `shell`.
pub fn quote_shell(value: &str, shell: RunShell) -> String {
    match shell {
        RunShell::Posix => format!("'{}'", value.replace('\'', "'\\''")),
        RunShell::PowerShell => format!("'{}'", value.replace('\'', "''")),
        RunShell::Cmd => quote_cmd(value),
    }
}

/// Quotes `value` only when it contains characters outside plain ASCII identifiers/dots/dashes.
pub fn quote_token(value: &str, shell: RunShell) -> String {
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
        value.to_owned()
    } else {
        quote_shell(value, shell)
    }
}

fn quote_cmd(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in value.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..backslashes * 2 + 1 {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            '%' => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                // Break out of quotes so `cmd.exe` does not expand `%VAR%`.
                out.push_str("\"^%\"");
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Computes the default run command for an open workspace file, if its language and context have one.
pub fn default_command(
    path_in_folder: &str,
    text: &str,
    facts: &FileFacts,
    shell: RunShell,
) -> Option<RunCommand> {
    default_command_or_reason(path_in_folder, text, facts, shell).ok()
}

/// Like [`default_command`], returning a short Korean reason when the file has no default command.
pub fn default_command_or_reason(
    path_in_folder: &str,
    text: &str,
    facts: &FileFacts,
    shell: RunShell,
) -> Result<RunCommand, &'static str> {
    let path = normalize_file_path(path_in_folder);
    if path.is_empty() {
        return Err("기본 실행 명령이 없어요");
    }
    let file_name = path.rsplit('/').next().unwrap_or(&path);
    let Some((_, ext)) = file_name.rsplit_once('.') else {
        return Err("기본 실행 명령이 없어요");
    };
    let ext_lower = ext.to_ascii_lowercase();
    let script = |runner: &str| {
        Ok(RunCommand {
            name: file_name.to_owned(),
            command: format!("{runner} {}", quote_shell(&path, shell)),
            cwd: String::new(),
        })
    };
    match ext_lower.as_str() {
        "py" => script(if shell == RunShell::Posix { "python3" } else { "python" }),
        "js" | "mjs" | "cjs" => script("node"),
        "ts" | "mts" | "cts" | "tsx" => script("npx tsx"),
        "sh" | "bash" => script("bash"),
        "zsh" => script("zsh"),
        "rb" => script("ruby"),
        "php" => script("php"),
        "lua" => script("lua"),
        "swift" => script("swift"),
        "java" => script("java"),
        "ps1" => script("pwsh -File"),
        "go" => {
            if file_name.to_ascii_lowercase().ends_with("_test.go") {
                return Err("테스트 파일이에요");
            }
            if !has_package_main(text) {
                return Err("package main이 없어요");
            }
            Ok(RunCommand {
                name: "go run .".into(),
                command: "go run .".into(),
                cwd: parent_dir(&path).to_owned(),
            })
        }
        "rs" => {
            let Some(raw_cargo_dir) = facts.cargo_dir.as_deref() else {
                return Err("Cargo.toml이 없어요");
            };
            let cargo_dir = normalize_file_path(raw_cargo_dir);
            let rel = if cargo_dir.is_empty() {
                path.as_str()
            } else {
                let Some(rest) = path.strip_prefix(&cargo_dir).and_then(|r| r.strip_prefix('/')) else {
                    return Err("Cargo.toml이 없어요");
                };
                rest
            };
            if rel == "src/main.rs" {
                return Ok(RunCommand {
                    name: "cargo run".into(),
                    command: "cargo run".into(),
                    cwd: cargo_dir,
                });
            }
            if let Some(rest) = rel.strip_prefix("src/bin/") {
                let bin = rest
                    .strip_suffix("/main.rs")
                    .or_else(|| rest.strip_suffix(".rs"))
                    .filter(|name| !name.is_empty() && !name.contains('/'));
                if let Some(bin) = bin {
                    return Ok(RunCommand {
                        name: format!("cargo run --bin {bin}"),
                        command: format!("cargo run --bin {}", quote_token(bin, shell)),
                        cwd: cargo_dir,
                    });
                }
            }
            if let Some(example) = rel
                .strip_prefix("examples/")
                .and_then(|rest| rest.strip_suffix(".rs"))
                .filter(|name| !name.is_empty() && !name.contains('/'))
            {
                return Ok(RunCommand {
                    name: format!("cargo run --example {example}"),
                    command: format!("cargo run --example {}", quote_token(example, shell)),
                    cwd: cargo_dir,
                });
            }
            Err("실행 대상이 아니에요")
        }
        _ => Err("기본 실행 명령이 없어요"),
    }
}

/// Whether `text` begins with a Go `package main` declaration (skipping leading BOM, whitespace,
/// and `//` or `/* ... */` comments).
pub fn has_package_main(text: &str) -> bool {
    let bytes = text.strip_prefix('\u{feff}').unwrap_or(text).as_bytes();
    let mut i = skip_go_trivia(bytes, 0);
    if !bytes[i..].starts_with(b"package") {
        return false;
    }
    i += b"package".len();
    // Must be separated from the package name by whitespace or a block comment.
    let after = skip_go_trivia(bytes, i);
    if after == i {
        return false;
    }
    i = after;
    let start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] >= 0x80) {
        i += 1;
    }
    &bytes[start..i] == b"main"
}

fn skip_go_trivia(bytes: &[u8], mut i: usize) -> usize {
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes[i..].starts_with(b"//") {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            return bytes.len();
        }
        return i;
    }
}

/// Expands `{file}` (path relative to `cwd`, quoted) and `{name}` (file stem, quoted) in a single
/// pass. Commands without placeholders succeed even when no file is open.
pub fn expand_placeholders(
    command: &str,
    file_path_in_folder: Option<&str>,
    cwd: &str,
    shell: RunShell,
) -> Result<String, &'static str> {
    if !command.contains("{file}") && !command.contains("{name}") {
        return Ok(command.to_owned());
    }
    let Some(file_path) = file_path_in_folder.map(normalize_file_path).filter(|p| !p.is_empty()) else {
        return Err("열린 파일이 없어서 {file}이나 {name}을 채울 수 없어요.");
    };
    let cwd_norm = normalize_file_path(cwd);
    let rel_file = relative_path(&cwd_norm, &file_path);
    let quoted_file = quote_shell(&rel_file, shell);
    let quoted_name = quote_shell(file_stem(&file_path), shell);

    let mut out = String::with_capacity(command.len() + 32);
    let mut rest = command;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("{file}") {
            out.push_str(&quoted_file);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{name}") {
            out.push_str(&quoted_name);
            rest = after;
        } else {
            // Past the first character, which may be longer than a byte.
            let next = rest.char_indices().skip(1).find(|(_, ch)| *ch == '{').map_or(rest.len(), |(at, _)| at);
            out.push_str(&rest[..next]);
            rest = &rest[next..];
        }
    }
    Ok(out)
}

/// Computes `file_path` relative to `cwd` (both normalized, `/`-separated, relative to workspace).
pub fn relative_path(cwd: &str, file_path: &str) -> String {
    if cwd.is_empty() {
        return file_path.to_owned();
    }
    let cwd_parts: Vec<&str> = cwd.split('/').filter(|s| !s.is_empty()).collect();
    let file_parts: Vec<&str> = file_path.split('/').filter(|s| !s.is_empty()).collect();
    if file_parts.is_empty() {
        return String::new();
    }
    let max_common = cwd_parts.len().min(file_parts.len().saturating_sub(1));
    let mut common = 0;
    while common < max_common && cwd_parts[common] == file_parts[common] {
        common += 1;
    }
    let mut out = Vec::with_capacity((cwd_parts.len() - common) + (file_parts.len() - common));
    out.extend(std::iter::repeat_n("..", cwd_parts.len() - common));
    out.extend_from_slice(&file_parts[common..]);
    out.join("/")
}

/// File name without its last extension (matches `std::path::Path::file_stem` on `/`-separated paths).
pub fn file_stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some(("", _)) | None => name,
        Some((stem, _)) => stem,
    }
}

/// Validates and normalizes a relative working directory (`""` = workspace root).
/// Rejects `..`, absolute paths, Windows drive letters, and NUL bytes.
pub fn validate_rel_cwd(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Ok(String::new());
    }
    if trimmed.contains('\0') {
        return Err("올바르지 않은 경로예요.");
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err("작업 폴더 기준의 상대 경로만 입력할 수 있어요.");
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err("작업 폴더 기준의 상대 경로만 입력할 수 있어요.");
    }
    let mut segments = Vec::new();
    for seg in trimmed.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err("작업 폴더 밖의 경로는 사용할 수 없어요.");
        }
        segments.push(seg);
    }
    Ok(segments.join("/"))
}

/// Validates the add/edit form fields (before the async disk check on `cwd`).
pub fn validate_draft(
    name: &str,
    command: &str,
    cwd: &str,
    existing_count: usize,
    is_new: bool,
) -> DraftErrors {
    let mut errors = DraftErrors::default();
    let name = name.trim();
    if name.is_empty() {
        errors.name = Some("이름을 입력해 주세요.");
    } else if name.chars().count() > MAX_NAME_CHARS {
        errors.name = Some("이름은 120자 이하로 입력해 주세요.");
    }
    let command = command.trim();
    if command.is_empty() {
        errors.command = Some("실행할 명령을 입력해 주세요.");
    } else if command.chars().count() > MAX_COMMAND_CHARS {
        errors.command = Some("명령은 2000자 이하로 입력해 주세요.");
    }
    if let Err(msg) = validate_rel_cwd(cwd) {
        errors.cwd = Some(msg.to_owned());
    }
    if is_new && existing_count >= MAX_COMMANDS_PER_FOLDER {
        errors.general = Some("폴더당 실행 명령은 최대 50개까지 저장할 수 있어요.");
    }
    errors
}

/// Generates a unique saved command id within `existing`.
pub fn next_command_id(existing: &[SavedCommand]) -> String {
    let taken: HashSet<&str> = existing.iter().map(|c| c.id.as_str()).collect();
    let mut n = 1usize;
    loop {
        let candidate = format!("cmd-{n}");
        if !taken.contains(candidate.as_str()) {
            return candidate;
        }
        n += 1;
    }
}

/// Key identifying a run terminal tab for a default (`현재 파일`) command.
pub fn run_key_for_default(cmd: &RunCommand) -> String {
    format!("default:{}\0{}", cmd.cwd, cmd.command)
}

/// Key identifying a run terminal tab for a saved command.
pub fn run_key_for_saved(id: &str) -> String {
    format!("saved:{id}")
}

/// Parses the `runCommands` preference value, tolerating broken or out-of-range entries.
pub fn parse_all(value: &Value) -> BTreeMap<String, FolderCommands> {
    let Some(map) = value.as_object() else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (folder, raw) in map {
        if folder.is_empty() {
            continue;
        }
        let Some(obj) = raw.as_object() else { continue };
        let mut commands = Vec::new();
        let mut seen_ids = HashSet::new();
        if let Some(list) = obj.get("commands").and_then(Value::as_array) {
            for item in list {
                if commands.len() >= MAX_COMMANDS_PER_FOLDER {
                    break;
                }
                let Some(entry) = item.as_object() else { continue };
                let Some(id) = entry.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if !seen_ids.insert(id.to_owned()) {
                    continue;
                }
                let Some(name) = entry.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if name.chars().count() > MAX_NAME_CHARS {
                    continue;
                }
                let Some(command) =
                    entry.get("command").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if command.chars().count() > MAX_COMMAND_CHARS {
                    continue;
                }
                let cwd = match entry.get("cwd") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => match validate_rel_cwd(s) {
                        Ok(norm) => norm,
                        Err(_) => continue,
                    },
                    Some(_) => continue,
                };
                commands.push(SavedCommand {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    command: command.to_owned(),
                    cwd,
                });
            }
        }
        let selected = obj
            .get("selected")
            .and_then(Value::as_str)
            .filter(|id| commands.iter().any(|cmd| cmd.id == *id))
            .map(str::to_owned);
        if !commands.is_empty() || selected.is_some() {
            out.insert(folder.clone(), FolderCommands { commands, selected });
        }
    }
    out
}

/// Serializes the map back to JSON for [`Prefs`].
pub fn to_value(all: &BTreeMap<String, FolderCommands>) -> Value {
    let mut map = Map::new();
    for (folder, entry) in all {
        if entry.commands.is_empty() {
            continue;
        }
        let commands: Vec<Value> = entry
            .commands
            .iter()
            .take(MAX_COMMANDS_PER_FOLDER)
            .map(|cmd| {
                json!({
                    "id": cmd.id,
                    "name": cmd.name,
                    "command": cmd.command,
                    "cwd": cmd.cwd,
                })
            })
            .collect();
        let selected = entry
            .selected
            .as_deref()
            .filter(|id| entry.commands.iter().take(MAX_COMMANDS_PER_FOLDER).any(|c| c.id == *id));
        map.insert(folder.clone(), json!({ "commands": commands, "selected": selected }));
    }
    if map.is_empty() { Value::Null } else { Value::Object(map) }
}

/// Reads the saved commands for `folder` from [`Prefs`].
pub fn load_folder(folder: &str, cx: &App) -> FolderCommands {
    let all = parse_all(&Prefs::get(PREF_KEY, cx));
    all.get(folder).cloned().unwrap_or_default()
}

/// Writes `folder`'s saved commands to [`Prefs`], keeping other folders intact.
pub fn save_folder(folder: &str, entry: &FolderCommands, cx: &mut App) {
    let mut all = parse_all(&Prefs::get(PREF_KEY, cx));
    let mut clean = entry.clone();
    clean.commands.truncate(MAX_COMMANDS_PER_FOLDER);
    clean.normalize_selected();
    if clean.commands.is_empty() {
        all.remove(folder);
    } else {
        all.insert(folder.to_owned(), clean);
    }
    Prefs::set(PREF_KEY, to_value(&all), cx);
}

/// Persists `selected` (`None` = 현재 파일) for `folder` in [`Prefs`].
pub fn select_folder(folder: &str, selected: Option<String>, cx: &mut App) {
    let mut entry = load_folder(folder, cx);
    if entry.commands.is_empty() {
        return;
    }
    entry.selected = selected;
    entry.normalize_selected();
    save_folder(folder, &entry, cx);
}

/// Truncates a command preview cleanly on character boundaries for tooltips/menus.
pub fn preview_command(command: &str, max_chars: usize) -> String {
    let single_line = command.lines().next().unwrap_or(command).trim();
    if single_line.chars().count() <= max_chars {
        single_line.to_owned()
    } else {
        let head: String = single_line.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn normalize_file_path(path: &str) -> String {
    path.split(['/', '\\']).filter(|seg| !seg.is_empty() && *seg != ".").collect::<Vec<_>>().join("/")
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

#[cfg(test)]
#[path = "run_commands_tests.rs"]
mod tests;
