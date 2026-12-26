//! Interactive terminals for the 터미널 tab: the user's shell in a PTY, one per
//! id (the webview uses `<folder>#<n>`, several per folder).
//!
//! Output reaches the webview as `terminal-output { id, data }`, where `data`
//! is UTF-8 text. A character split across two reads is held back until the
//! rest of it arrives; bytes that are not UTF-8 become U+FFFD. Reads are
//! batched for a few milliseconds so a burst of output is one event, not
//! hundreds. `terminal-exit { id, code, gone }` follows the last output;
//! `gone` is true when the shell was ended because its folder was removed.
//!
//! Each terminal has three threads, all plain blocking ones (never the async
//! runtime): a reader, a writer fed by a channel, and a waiter that reaps the
//! shell. A fourth forwards the reader's chunks as batched events.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use serde_json::json;

use crate::context::Core;

/// How long output is held to batch it with what follows.
const BATCH: Duration = Duration::from_millis(8);
/// Send at once when this much is waiting.
const MAX_BATCH: usize = 64 * 1024;
/// Reads waiting to be forwarded. When a front end takes output slower than it comes, the reader waits
/// and the PTY slows the program down, instead of memory filling up.
const MAX_CHUNKS: usize = 64;
/// After the shell exits, how long to wait for the rest of its output (a
/// background job may keep the PTY open).
const EXIT_GRACE: Duration = Duration::from_millis(500);

/// A running shell.
struct Term {
    /// Tells this shell apart from a later one under the same id.
    gen: u64,
    /// The folder it started in, to end it when that folder is removed.
    cwd: PathBuf,
    /// Set before killing it because its folder was removed; reported in `terminal-exit`.
    gone: Arc<AtomicBool>,
    master: Box<dyn MasterPty + Send>,
    input: mpsc::Sender<Vec<u8>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

/// A running shell, for `terminal_list`.
#[derive(Serialize, Debug, PartialEq)]
pub struct TerminalInfo {
    id: String,
    cwd: String,
}

#[derive(Default)]
pub struct Terminals {
    map: Mutex<HashMap<String, Term>>,
    next_gen: AtomicU64,
}

impl Terminals {
    /// Start a shell for `id`. Does nothing (returns false) if one is running,
    /// so a reloaded webview reattaches to it.
    /// `command` runs instead of the shell when given.
    fn open(
        &self,
        app: &Core,
        id: String,
        cwd: &str,
        command: Option<(&TermCommand, bool)>,
        cols: u16,
        rows: u16,
    ) -> Result<bool, String> {
        if !Path::new(cwd).is_dir() {
            return Err(format!("폴더를 찾을 수 없어요: {cwd}"));
        }
        // Held while spawning, so two opens of one id can't both start a
        // shell, and a shell that exits at once is forgotten only after it's added.
        let mut map = self.map.lock().unwrap();
        if map.contains_key(&id) {
            return Ok(false);
        }
        let gen = self.next_gen.fetch_add(1, Ordering::Relaxed);
        let gone = Arc::new(AtomicBool::new(false));
        let (emit_app, emit_id, emit_gone) = (app.clone(), id.clone(), gone.clone());
        let emit = move |event: Output| {
            let _ = match event {
                Output::Data(data) => emit_app.emit("terminal-output", json!({ "id": emit_id, "data": data })),
                Output::Exit(code) => emit_app.emit(
                    "terminal-exit",
                    json!({ "id": emit_id, "code": code, "gone": emit_gone.load(Ordering::Relaxed) }),
                ),
            };
        };
        let (exit_app, exit_id) = (app.clone(), id.clone());
        let on_exit = move || exit_app.state::<Terminals>().forget(&exit_id, gen);
        let builder = command.map_or_else(|| shell_command(cwd), |(c, _)| c.builder(cwd));
        let term = start(builder, cols, rows, gen, emit, on_exit).map_err(|e| match command {
            // The PTY library's message can list the whole `PATH`.
            Some((_, true)) => "명령을 실행할 수 없어요.".into(),
            Some((_, false)) => "명령을 실행할 수 없어요. 에이전트가 설치돼 있는지 확인해 주세요.".into(),
            None => e,
        })?;
        map.insert(id, Term { cwd: PathBuf::from(cwd), gone, ..term });
        Ok(true)
    }

    /// The running shells, so a reloaded webview can rebuild its tabs.
    fn list(&self) -> Vec<TerminalInfo> {
        let map = self.map.lock().unwrap();
        let mut list: Vec<_> = map
            .iter()
            .map(|(id, t)| TerminalInfo { id: id.clone(), cwd: t.cwd.display().to_string() })
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }

    /// Drop a shell that has exited, unless the id was reopened since.
    fn forget(&self, id: &str, gen: u64) {
        let mut map = self.map.lock().unwrap();
        if map.get(id).is_some_and(|t| t.gen == gen) {
            map.remove(id);
        }
    }

    fn write(&self, id: &str, data: String) -> Result<(), String> {
        let map = self.map.lock().unwrap();
        let term = map.get(id).ok_or("터미널이 실행 중이 아니에요")?;
        term.input.send(data.into_bytes()).map_err(|_| "터미널이 닫혔어요".to_string())
    }

    fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), String> {
        let map = self.map.lock().unwrap();
        let Some(term) = map.get(id) else { return Ok(()) };
        term.master.resize(size(cols, rows)).map_err(|e| e.to_string())
    }

    /// Kill the shell; `terminal-exit` follows once it's gone.
    fn close(&self, id: &str) {
        let term = self.map.lock().unwrap().remove(id);
        if let Some(mut term) = term {
            let _ = term.killer.kill();
        }
    }

    /// End every shell whose folder is `root` or inside it, once that folder
    /// has been removed (a task's worktree). Their `terminal-exit` says `gone`.
    /// Returns the ids ended.
    pub fn close_under(&self, root: &Path) -> Vec<String> {
        let ended: Vec<(String, Term)> = {
            let mut map = self.map.lock().unwrap();
            let ids: Vec<String> = map.iter().filter(|(_, t)| is_under(&t.cwd, root)).map(|(id, _)| id.clone()).collect();
            ids.into_iter().filter_map(|id| map.remove(&id).map(|t| (id, t))).collect()
        };
        ended
            .into_iter()
            .map(|(id, mut term)| {
                term.gone.store(true, Ordering::Relaxed);
                let _ = term.killer.kill();
                id
            })
            .collect()
    }

    /// On app exit: end every shell.
    pub fn kill_all(&self) {
        for term in self.map.lock().unwrap().values_mut() {
            let _ = term.killer.kill();
        }
    }
}

enum Output {
    Data(String),
    Exit(u32),
}

enum Msg {
    Data(Vec<u8>),
    Eof,
    Exit(u32),
}

/// Whether `path` is `root` or inside it. Compares whole components, so
/// `/a/wt-10` is not under `/a/wt-1`.
fn is_under(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { rows: rows.max(1), cols: cols.max(1), pixel_width: 0, pixel_height: 0 }
}

/// Which shell syntax [`terminal_open_run`] uses on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunShell {
    Posix,
    PowerShell,
    Cmd,
}

/// Returns the shell syntax used by [`terminal_open_run`] on this machine.
pub fn run_shell() -> RunShell {
    #[cfg(unix)]
    {
        RunShell::Posix
    }
    #[cfg(windows)]
    {
        if is_powershell(&windows_shell()) { RunShell::PowerShell } else { RunShell::Cmd }
    }
}

fn program_basename_lower(program: &str) -> String {
    // Handle both `/` and `\` so Windows paths work in cross-platform unit tests.
    program.rsplit(['/', '\\']).next().unwrap_or(program).to_ascii_lowercase()
}

fn is_powershell(program: &str) -> bool {
    matches!(program_basename_lower(program).as_str(), "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe")
}

fn is_windows_shell(program: &str) -> bool {
    is_powershell(program) || matches!(program_basename_lower(program).as_str(), "cmd" | "cmd.exe")
}

#[cfg(windows)]
fn windows_shell() -> String {
    ["pwsh", "powershell"]
        .into_iter()
        .find(|s| crate::agents::command_exists(s))
        .map(String::from)
        .or_else(|| std::env::var("COMSPEC").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "cmd.exe".into())
}

/// Builds a Unix shell [`TermCommand`] for `command`: `<shell> -l -i -c <command>` for known
/// interactive shells so rc-configured PATHs work, falling back to `/bin/sh -c <command>`.
pub fn unix_run_command(shell: Option<&str>, command: &str) -> TermCommand {
    unix_run_command_with(shell, command, |path| {
        if path.contains('/') { Path::new(path).is_file() } else { crate::agents::command_exists(path) }
    })
}

fn unix_run_command_with(shell: Option<&str>, command: &str, exists: impl Fn(&str) -> bool) -> TermCommand {
    if let Some(shell) = shell.filter(|s| !s.is_empty()) {
        let name = Path::new(shell).file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(name, "bash" | "zsh" | "fish" | "ksh" | "mksh" | "ash" | "dash") && exists(shell) {
            return TermCommand {
                program: shell.to_owned(),
                args: vec!["-l".into(), "-i".into(), "-c".into(), command.to_owned()],
                env: Vec::new(),
            };
        }
    }
    TermCommand {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), command.to_owned()],
        env: Vec::new(),
    }
}

/// Builds a Windows shell [`TermCommand`] for `command`, preserving the program's exit code.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_run_command(shell: &str, command: &str) -> TermCommand {
    if is_powershell(shell) {
        // PowerShell's `-Command` exits 0/1 instead of forwarding a native command's `$LASTEXITCODE`.
        let script = format!(
            "$global:LASTEXITCODE = 0\n{command}\n$batonOk = $?\nif ($LASTEXITCODE -is [int] -and $LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}\nif (-not $batonOk) {{ exit 1 }}\nexit 0"
        );
        TermCommand {
            program: shell.to_owned(),
            args: vec!["-NoLogo".into(), "-Command".into(), script],
            env: Vec::new(),
        }
    } else {
        TermCommand {
            program: shell.to_owned(),
            args: vec!["/D".into(), "/S".into(), "/C".into(), command.to_owned()],
            env: Vec::new(),
        }
    }
}

/// Builds the [`TermCommand`] that executes a user run command in the machine's shell.
pub fn shell_run_command(command: &str) -> TermCommand {
    #[cfg(unix)]
    {
        let shell = std::env::var("SHELL").ok();
        unix_run_command(shell.as_deref(), command)
    }
    #[cfg(windows)]
    {
        windows_run_command(&windows_shell(), command)
    }
}

/// A program to run in a terminal instead of the shell, such as an agent's login.
/// `env` may point at an account's folder, so this never leaves the backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl TermCommand {
    fn builder(&self, cwd: &str) -> CommandBuilder {
        // npm's launchers are `.cmd` files, which only cmd.exe can start; Windows shells run directly.
        let mut cmd = if cfg!(windows) && !is_windows_shell(&self.program) {
            let mut cmd = CommandBuilder::new("cmd.exe");
            cmd.args(["/C", &self.program]);
            cmd
        } else {
            CommandBuilder::new(&self.program)
        };
        cmd.args(&self.args);
        prepare(&mut cmd, cwd);
        for (key, value) in &self.env {
            cmd.env(key, value);
        }
        cmd
    }
}

/// The user's shell, in `cwd`.
fn shell_command(cwd: &str) -> CommandBuilder {
    #[cfg(unix)]
    let mut cmd = {
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
        let mut cmd = CommandBuilder::new(shell);
        cmd.arg("-l");
        cmd
    };
    #[cfg(windows)]
    let mut cmd = CommandBuilder::new(windows_shell());
    prepare(&mut cmd, cwd);
    cmd
}

/// Folder and environment of everything started here.
fn prepare(cmd: &mut CommandBuilder, cwd: &str) {
    crate::shell_env::clean_pty_command(cmd);
    cmd.cwd(cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    if let Some(path) = crate::shell_env::refreshed_path() {
        cmd.env("PATH", path);
    }
}

/// Spawn `cmd` in a new PTY and start its threads. `emit` gets the output and,
/// last, the exit code; `on_exit` runs as soon as the process has ended.
fn start(
    cmd: CommandBuilder,
    cols: u16,
    rows: u16,
    gen: u64,
    emit: impl FnMut(Output) + Send + 'static,
    on_exit: impl FnOnce() + Send + 'static,
) -> Result<Term, String> {
    let pair = native_pty_system().openpty(size(cols, rows)).map_err(|e| e.to_string())?;
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    // Our copy of the slave must go, or the reader never sees the shell end.
    drop(pair.slave);
    let killer = child.clone_killer();
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;

    let (tx, rx) = mpsc::sync_channel::<Msg>(MAX_CHUNKS);
    let out = tx.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if out.send(Msg::Data(chunk[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                // Linux reports EIO once the shell's side is closed.
                Err(_) => break,
            }
        }
        let _ = out.send(Msg::Eof);
    });

    let (input, input_rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        for data in input_rx {
            if writer.write_all(&data).and_then(|_| writer.flush()).is_err() {
                break;
            }
        }
    });

    std::thread::spawn(move || {
        let code = child.wait().map(|s| s.exit_code()).unwrap_or(1);
        // Dropping the master here also ends the reader on Windows, where
        // ConPTY output stays open until the pseudoconsole is closed.
        on_exit();
        let _ = tx.send(Msg::Exit(code));
    });

    std::thread::spawn(move || forward(rx, emit));
    Ok(Term { gen, cwd: PathBuf::new(), gone: Arc::default(), master: pair.master, input, killer })
}

/// Batch the reader's chunks into `Output::Data`, then send `Output::Exit`.
fn forward(rx: mpsc::Receiver<Msg>, mut emit: impl FnMut(Output)) {
    let mut buf = Vec::new();
    let mut flush_at: Option<Instant> = None;
    let mut exit: Option<(u32, Instant)> = None;
    let mut eof = false;
    loop {
        let deadline = [flush_at, exit.map(|(_, t)| t)].into_iter().flatten().min();
        let msg = match deadline {
            Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match msg {
            Ok(Msg::Data(data)) => {
                buf.extend_from_slice(&data);
                flush_at.get_or_insert_with(|| Instant::now() + BATCH);
            }
            Ok(Msg::Eof) => eof = true,
            Ok(Msg::Exit(code)) => exit = Some((code, Instant::now() + EXIT_GRACE)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let now = Instant::now();
        if buf.len() >= MAX_BATCH || flush_at.is_some_and(|t| t <= now) {
            let text = take_utf8(&mut buf);
            if !text.is_empty() {
                emit(Output::Data(text));
            }
            flush_at = None;
        }
        if exit.is_some_and(|(_, t)| eof || t <= now) {
            break;
        }
    }
    if !buf.is_empty() {
        emit(Output::Data(String::from_utf8_lossy(&buf).into_owned()));
    }
    emit(Output::Exit(exit.map_or(1, |(code, _)| code)));
}

/// Decode `buf`, leaving in it an incomplete character at the end.
fn take_utf8(buf: &mut Vec<u8>) -> String {
    let rest = buf.split_off(buf.len() - incomplete_tail(buf));
    let text = String::from_utf8_lossy(buf).into_owned();
    *buf = rest;
    text
}

/// Length of a UTF-8 sequence cut off at the end of `bytes` (0 if none).
fn incomplete_tail(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let byte = bytes[bytes.len() - back];
        if byte & 0xC0 == 0x80 {
            continue; // continuation byte: the start is further back
        }
        let len = match byte {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if len > back { back } else { 0 };
    }
    0
}

pub async fn terminal_open(core: &Core, id: String, cwd: String, cols: u16, rows: u16) -> Result<bool, String> {
    open_blocking(core, id, cwd, None, cols, rows).await
}

/// Like `terminal_open`, but runs `command`; `terminal-exit` reports its exit code.
pub async fn terminal_open_command(
    core: &Core,
    id: String,
    cwd: String,
    command: TermCommand,
    cols: u16,
    rows: u16,
) -> Result<bool, String> {
    open_blocking(core, id, cwd, Some((command, false)), cols, rows).await
}

/// Validates `rel_cwd` inside `workspace` and executes `command` in the user's shell.
pub async fn terminal_open_run(
    core: &Core,
    id: String,
    workspace: String,
    rel_cwd: String,
    command: String,
    cols: u16,
    rows: u16,
) -> Result<bool, String> {
    let cmd = shell_run_command(&command);
    terminal_open_run_command(core, id, workspace, rel_cwd, cmd, cols, rows).await
}

/// Like [`terminal_open_run`], using a caller-built [`TermCommand`] (e.g. for tests).
pub async fn terminal_open_run_command(
    core: &Core,
    id: String,
    workspace: String,
    rel_cwd: String,
    command: TermCommand,
    cols: u16,
    rows: u16,
) -> Result<bool, String> {
    let app = core.clone();
    tokio::task::spawn_blocking(move || {
        crate::files::resolve_existing_dir(&workspace, &rel_cwd).map_err(|e| e.message)?;
        // Not the resolved path: on Windows it starts with `\\?\`, which cmd.exe and other programs refuse.
        let mut cwd = PathBuf::from(&workspace);
        cwd.extend(rel_cwd.split(['/', '\\']).filter(|part| !part.is_empty() && *part != "."));
        let cwd_str = cwd.to_string_lossy().into_owned();
        app.state::<Terminals>().open(&app, id, &cwd_str, Some((&command, true)), cols, rows)
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn open_blocking(
    core: &Core,
    id: String,
    cwd: String,
    command: Option<(TermCommand, bool)>,
    cols: u16,
    rows: u16,
) -> Result<bool, String> {
    let app = core.clone();
    tokio::task::spawn_blocking(move || {
        let cmd = command.as_ref().map(|(c, is_run)| (c, *is_run));
        app.state::<Terminals>().open(&app, id, &cwd, cmd, cols, rows)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Only queues the input for the terminal's writer thread.
pub fn terminal_write(core: &Core, id: String, data: String) -> Result<(), String> {
    core.state::<Terminals>().write(&id, data)
}

pub fn terminal_resize(core: &Core, id: String, cols: u16, rows: u16) -> Result<(), String> {
    core.state::<Terminals>().resize(&id, cols, rows)
}

pub fn terminal_list(core: &Core) -> Vec<TerminalInfo> {
    core.state::<Terminals>().list()
}

/// Off the main thread: closing a Windows pseudoconsole can wait on its output.
pub async fn terminal_close(core: &Core, id: String) -> Result<(), String> {
    let app = core.clone();
    tokio::task::spawn_blocking(move || app.state::<Terminals>().close(&id)).await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::context::{tests::Recorder, Dirs, Options};

    #[test]
    fn keeps_a_split_character_for_the_next_read() {
        let mut buf = "가나".as_bytes().to_vec();
        buf.truncate(4); // "가" and the first byte of "나"
        assert_eq!(take_utf8(&mut buf), "가");
        assert_eq!(buf.len(), 1);
        buf.extend_from_slice(&"나".as_bytes()[1..]);
        assert_eq!(take_utf8(&mut buf), "나");
        assert!(buf.is_empty());
    }

    #[test]
    fn replaces_invalid_bytes() {
        let mut buf = vec![b'a', 0xFF, b'b'];
        assert_eq!(take_utf8(&mut buf), "a\u{FFFD}b");
        assert!(buf.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn runs_a_command_and_reports_its_exit() {
        let mut cmd = CommandBuilder::new("/bin/sh");
        // The sleep keeps the PTY open while "hi" is read: some systems drop
        // unread output when the last writer closes.
        cmd.args(["-c", "printf hi; sleep 1; exit 3"]);
        let (tx, rx) = mpsc::channel();
        let _term = start(cmd, 80, 24, 0, move |o| {
            let _ = tx.send(o);
        }, || {}).unwrap();

        let deadline = Instant::now() + Duration::from_secs(20);
        let mut text = String::new();
        let code = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left).expect("terminal timed out") {
                Output::Data(data) => text.push_str(&data),
                Output::Exit(code) => break code,
            }
        };
        assert!(text.contains("hi"), "output was {text:?}");
        assert_eq!(code, 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_command_opens_with_its_args_and_env_and_reports_its_exit() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let sink = Arc::<Recorder>::default();
        let dirs = Dirs { config: "config".into(), data: "data".into() };
        let core = Core::new(dirs, "1.2.3", sink.clone(), rt.handle().clone(), Options::default());
        core.manage(Terminals::default());
        let cwd = std::env::temp_dir().display().to_string();
        let open = |id: &str, program: &str| {
            let command = TermCommand {
                program: program.into(),
                // The sleep keeps the PTY open while the output is read.
                args: vec!["-c".into(), "printf '%s/%s' \"$BATON_TEST\" \"$0\"; sleep 1; exit 4".into(), "arg".into()],
                env: vec![("BATON_TEST".into(), "env".into())],
            };
            rt.block_on(terminal_open_command(&core, id.into(), cwd.clone(), command, 80, 24))
        };

        assert_eq!(open("run#1", "/bin/sh"), Ok(true));
        let deadline = Instant::now() + Duration::from_secs(20);
        let (text, code) = loop {
            let events = sink.0.lock().unwrap().clone();
            let text: String = events.iter().filter_map(|(_, p)| p["data"].as_str()).collect();
            if let Some((_, exit)) = events.iter().find(|(name, _)| name == "terminal-exit") {
                break (text, exit["code"].as_u64());
            }
            assert!(Instant::now() < deadline, "terminal timed out");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(text.contains("env/arg"), "output was {text:?}");
        assert_eq!(code, Some(4));

        let error = open("run#2", "baton-no-such-program").unwrap_err();
        assert!(!error.contains("PATH") && !error.contains('/'), "{error}");
    }

    #[test]
    fn matches_whole_path_components() {
        let root = Path::new("/a/wt-1");
        assert!(is_under(Path::new("/a/wt-1"), root));
        assert!(is_under(Path::new("/a/wt-1/"), root));
        assert!(is_under(Path::new("/a/wt-1/src/app"), root));
        assert!(is_under(Path::new("/a/wt-1/src"), Path::new("/a/wt-1/")));
        assert!(!is_under(Path::new("/a/wt-10"), root));
        assert!(!is_under(Path::new("/a/wt-10/src"), root));
        assert!(!is_under(Path::new("/a"), root));
        assert!(!is_under(Path::new("/b/wt-1"), root));
    }

    #[cfg(unix)]
    #[test]
    fn closes_only_the_shells_under_a_removed_folder() {
        let terminals = Terminals::default();
        let (tx, rx) = mpsc::channel();
        for (id, cwd) in [("wt#1", "/a/wt-1"), ("src#1", "/a/wt-1/src"), ("other#1", "/a/wt-10")] {
            let mut cmd = CommandBuilder::new("/bin/sh");
            cmd.args(["-c", "sleep 30"]);
            let tx = tx.clone();
            let emit = move |o| {
                if let Output::Exit(_) = o {
                    let _ = tx.send(id);
                }
            };
            let term = start(cmd, 80, 24, 0, emit, || {}).unwrap();
            terminals.map.lock().unwrap().insert(id.into(), Term { cwd: cwd.into(), ..term });
        }

        let mut ended = terminals.close_under(Path::new("/a/wt-1/"));
        ended.sort();
        assert_eq!(ended, ["src#1", "wt#1"]);
        assert_eq!(terminals.list(), [TerminalInfo { id: "other#1".into(), cwd: "/a/wt-10".into() }]);
        // The ended shells still report their exit.
        let mut exited: Vec<_> = (0..2).map(|_| rx.recv_timeout(Duration::from_secs(20)).expect("no exit")).collect();
        exited.sort();
        assert_eq!(exited, ["src#1", "wt#1"]);
        terminals.kill_all();
    }

    #[test]
    fn builds_unix_and_windows_run_commands() {
        for shell in ["/bin/zsh", "/bin/bash", "/opt/homebrew/bin/fish", "/bin/ksh"] {
            let cmd = unix_run_command_with(Some(shell), "cargo run", |_| true);
            assert_eq!(cmd.program, shell);
            assert_eq!(cmd.args, ["-l", "-i", "-c", "cargo run"]);
        }
        // Unknown, missing, or /bin/sh falls back to /bin/sh -c.
        for (shell, exists) in [
            (None, true),
            (Some(""), true),
            (Some("/bin/sh"), true),
            (Some("/usr/bin/tcsh"), true),
            (Some("/usr/bin/nu"), true),
            (Some("/bin/zsh"), false),
        ] {
            let cmd = unix_run_command_with(shell, "echo hi", |_| exists);
            assert_eq!(cmd.program, "/bin/sh", "{shell:?} {exists}");
            assert_eq!(cmd.args, ["-c", "echo hi"]);
        }

        let ps = windows_run_command("pwsh", "python main.py");
        assert_eq!(ps.program, "pwsh");
        assert_eq!(ps.args[0], "-NoLogo");
        assert_eq!(ps.args[1], "-Command");
        assert!(ps.args[2].contains("python main.py"));
        assert!(ps.args[2].contains("LASTEXITCODE"));
        // `$?` tells about the command only right after it.
        assert!(ps.args[2].contains("python main.py\n$batonOk = $?\n"));

        let cmd = windows_run_command("C:\\Windows\\System32\\cmd.exe", "python main.py");
        assert_eq!(cmd.program, "C:\\Windows\\System32\\cmd.exe");
        assert_eq!(cmd.args, ["/D", "/S", "/C", "python main.py"]);

        assert!(is_windows_shell("pwsh"));
        assert!(is_windows_shell("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"));
        assert!(is_windows_shell("cmd.exe"));
        assert!(!is_windows_shell("claude"));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_open_run_validates_cwd_and_runs_in_subdir() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let sink = Arc::<Recorder>::default();
        let dirs = Dirs { config: "config".into(), data: "data".into() };
        let core = Core::new(dirs, "1.2.3", sink.clone(), rt.handle().clone(), Options::default());
        core.manage(Terminals::default());

        let base = std::env::temp_dir().join(format!("baton-term-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ws = base.join("ws");
        let sub = ws.join("sub");
        let outside = base.join("outside");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("escape")).unwrap();
        let ws_str = ws.to_str().unwrap().to_owned();

        let sh_cmd = |script: &str| TermCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: vec![("HOME".into(), base.display().to_string())],
        };

        for bad in ["..", "../outside", "escape", "missing"] {
            let err = rt
                .block_on(terminal_open_run_command(&core, "bad#1".into(), ws_str.clone(), bad.into(), sh_cmd("true"), 80, 24))
                .unwrap_err();
            assert!(!err.is_empty(), "{bad}");
        }

        assert_eq!(
            rt.block_on(terminal_open_run_command(
                &core,
                "ok#1".into(),
                ws_str,
                "sub".into(),
                sh_cmd("printf 'dir=%s' \"$(basename \"$PWD\")\"; sleep 1; exit 5"),
                80,
                24,
            )),
            Ok(true)
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        let (text, code) = loop {
            let events = sink.0.lock().unwrap().clone();
            let text: String = events.iter().filter_map(|(_, p)| p["data"].as_str()).collect();
            if let Some((_, exit)) = events.iter().find(|(name, _)| name == "terminal-exit") {
                break (text, exit["code"].as_u64());
            }
            assert!(Instant::now() < deadline, "terminal timed out");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(text.contains("dir=sub"), "output was {text:?}");
        assert_eq!(code, Some(5));
        let _ = std::fs::remove_dir_all(&base);
    }
}
