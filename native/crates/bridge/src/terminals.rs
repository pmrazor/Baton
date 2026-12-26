//! Terminals: commands and their own event stream, apart from the conversations' events so that
//! heavy output never delays a chat.

use std::future::Future;

use baton_core::terminal;
use baton_core::{Core, ops};
use serde_json::Value;

use crate::SHUTDOWN_MESSAGE;

/// Small enough for the emulator to take in a few milliseconds.
const MAX_BATCH: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum TermEvent {
    Output { id: String, data: String },
    /// Follows the last output. `gone`: ended because its folder was removed.
    Exit { id: String, code: u32, gone: bool },
}

impl TermEvent {
    /// `None` for events that aren't about terminals.
    pub(crate) fn parse(event: &str, payload: &mut Value) -> Option<Self> {
        let mut text = |key: &str| match payload[key].take() {
            Value::String(text) => text,
            _ => String::new(),
        };
        match event {
            "terminal-output" => Some(Self::Output { id: text("id"), data: text("data") }),
            "terminal-exit" => Some(Self::Exit {
                id: text("id"),
                code: payload["code"].as_u64().unwrap_or(1) as u32,
                gone: payload["gone"].as_bool().unwrap_or(false),
            }),
            _ => None,
        }
    }
}

/// How to log an agent in: with `args`, one of its ACP `terminal` auth methods, else its own login command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginRequest {
    pub agent_id: String,
    pub profile_id: String,
    pub args: Option<Vec<String>>,
}

/// A user shell command to run inside a workspace folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRequest {
    pub command: String,
    /// Relative to the workspace folder (`""` = workspace folder).
    pub cwd: String,
}

/// What a terminal tab runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermKind {
    Shell,
    Login(LoginRequest),
    Run(RunRequest),
}

/// Terminal commands; from [`crate::Backend::terminals`]. They fail once the backend has shut down.
#[derive(Clone)]
pub struct TerminalBackend {
    pub(crate) core: Core,
    pub(crate) handle: tokio::runtime::Handle,
    pub(crate) events: async_channel::Receiver<TermEvent>,
    #[cfg(test)]
    pub(crate) test_shell: Option<(String, String)>,
}

impl TerminalBackend {
    /// The next event and those already waiting, up to about [`MAX_BATCH`] of output; `None` after
    /// shutdown. For one consumer.
    pub async fn recv_batch(&self) -> Option<Vec<TermEvent>> {
        let size = |event: &TermEvent| if let TermEvent::Output { data, .. } = event { data.len() } else { 0 };
        let mut batch = vec![self.events.recv().await.ok()?];
        let mut bytes = size(&batch[0]);
        while bytes < MAX_BATCH
            && let Ok(event) = self.events.try_recv()
        {
            bytes += size(&event);
            batch.push(event);
        }
        Some(batch)
    }

    /// Starts a shell, login, or run command in the workspace folder `cwd`. Ids must not be reused.
    pub fn open(
        &self,
        id: String,
        cwd: String,
        kind: TermKind,
        cols: u16,
        rows: u16,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        #[cfg(test)]
        let test_shell = self.test_shell.clone();
        self.run(move |core| async move {
            match kind {
                TermKind::Shell => terminal::terminal_open(&core, id, cwd, cols, rows).await,
                TermKind::Login(login) => {
                    let command = ops::login_command(&core, &login.agent_id, login.args.as_deref(), Some(&login.profile_id))
                        .map_err(|e| e.message)?;
                    terminal::terminal_open_command(&core, id, cwd, command, cols, rows).await
                }
                TermKind::Run(run) => {
                    #[cfg(test)]
                    if let Some((shell, home)) = test_shell {
                        let mut cmd = terminal::unix_run_command(Some(&shell), &run.command);
                        cmd.env.push(("HOME".into(), home));
                        return terminal::terminal_open_run_command(&core, id, cwd, run.cwd, cmd, cols, rows)
                            .await
                            .map(|_| ());
                    }
                    terminal::terminal_open_run(&core, id, cwd, run.cwd, run.command, cols, rows).await
                }
            }
            .map(|_| ())
        })
    }

    /// Queues input; calls keep their order.
    pub fn write(&self, id: &str, data: String) -> Result<(), String> {
        terminal::terminal_write(&self.core, id.to_owned(), data)
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), String> {
        terminal::terminal_resize(&self.core, id.to_owned(), cols, rows)
    }

    /// Kills what runs there; its `Exit` still follows.
    pub fn close(&self, id: String) -> impl Future<Output = Result<(), String>> + Send + 'static {
        self.run(move |core| async move { terminal::terminal_close(&core, id).await })
    }

    fn run<T, F, Fut>(&self, work: F) -> impl Future<Output = Result<T, String>> + Send + 'static
    where
        T: Send + 'static,
        F: FnOnce(Core) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, String>> + Send + 'static,
    {
        let (tx, rx) = async_channel::bounded(1);
        let core = self.core.clone();
        self.handle.spawn(async move {
            let _ = tx.try_send(work(core).await);
        });
        async move { rx.recv().await.unwrap_or_else(|_| Err(SHUTDOWN_MESSAGE.into())) }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{Backend, Dirs};

    #[test]
    fn terminal_events_go_to_the_terminals_stream_only() {
        let root = scratch("routing");
        let (backend, events) = Backend::start(dirs(&root), "0.1.0").unwrap();
        let terminals = backend.terminals();
        let core = backend.core();
        core.emit("terminal-output", json!({ "id": "a#1", "data": "hi" })).unwrap();
        core.emit("agent-status", json!({})).unwrap();
        core.emit("terminal-exit", json!({ "id": "a#1", "code": 3, "gone": true })).unwrap();

        let got = futures_executor::block_on(terminals.recv_batch()).unwrap();
        assert_eq!(
            got,
            [
                TermEvent::Output { id: "a#1".into(), data: "hi".into() },
                TermEvent::Exit { id: "a#1".into(), code: 3, gone: true },
            ]
        );
        assert_eq!(events.drain().into_iter().map(|(name, _)| name).collect::<Vec<_>>(), ["agent-status"]);
        backend.shutdown();
        assert!(futures_executor::block_on(terminals.recv_batch()).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// `sh` runs as the login command of a made-up agent, so no account or shell profile is touched.
    #[cfg(unix)]
    #[test]
    fn a_real_shell_reports_its_output_and_exit_and_ends_on_shutdown() {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };

        let root = scratch("sh");
        let pid_file = root.join("pid");
        let agent = |id: &str, script: String| {
            json!({ "id": id, "name": id, "command": "/bin/sh", "loginArgs": ["-c", script] })
        };
        let agents = json!([
            // The sleep keeps the PTY open while "hi" is read.
            agent("quick", "printf hi; sleep 1; exit 3".into()),
            agent("slow", format!("echo $$ > '{}'; exec sleep 30", pid_file.display())),
        ]);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config/agents.json"), agents.to_string()).unwrap();
        let (backend, _events) = Backend::start(dirs(&root), "0.1.0").unwrap();
        let terminals = backend.terminals();
        let open = |id: &str, agent: &str| {
            let login = LoginRequest { agent_id: agent.into(), profile_id: "default".into(), args: None };
            let cwd = root.display().to_string();
            futures_executor::block_on(terminals.open(id.into(), cwd, TermKind::Login(login), 80, 24)).unwrap();
        };

        open("quick#1", "quick");
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = terminals.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            while let Some(batch) = futures_executor::block_on(reader.recv_batch()) {
                for event in batch {
                    match event {
                        TermEvent::Output { data, .. } => text.push_str(&data),
                        TermEvent::Exit { code, .. } => return tx.send((text, code)).unwrap(),
                    }
                }
            }
        });
        let (text, code) = rx.recv_timeout(Duration::from_secs(20)).expect("no exit");
        assert!(text.contains("hi"), "output was {text:?}");
        assert_eq!(code, 3);

        open("slow#1", "slow");
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let pid = || std::fs::read_to_string(&pid_file).unwrap_or_default().trim().to_owned();
        wait("the shell did not start", &|| !pid().is_empty());
        let alive = || {
            let mut kill = Command::new("kill");
            kill.args(["-0", &pid()]).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
        };
        assert!(alive());
        backend.shutdown();
        wait("shutdown left the shell running", &|| !alive());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_real_run_command_reports_its_output_and_exit_and_validates_cwd() {
        use std::time::Duration;

        let root = scratch("run");
        let ws = root.join("ws");
        let sub = ws.join("sub");
        let outside = root.join("outside");
        let home = root.join("home");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("link")).unwrap();

        let (backend, _events) = Backend::start(dirs(&root), "0.1.0").unwrap();
        let mut terminals = backend.terminals();
        terminals.test_shell = Some(("/bin/sh".into(), home.display().to_string()));
        let ws_str = ws.display().to_string();

        // Escaping or missing cwd is rejected before spawning.
        for bad in ["..", "../outside", "link", "nope"] {
            let req = RunRequest { command: "echo no".into(), cwd: bad.into() };
            let err = futures_executor::block_on(terminals.open("bad#1".into(), ws_str.clone(), TermKind::Run(req), 80, 24))
                .unwrap_err();
            assert!(!err.is_empty(), "{bad}");
        }

        // Valid relative cwd runs the command via /bin/sh without user rc files and returns its exit code.
        let req = RunRequest {
            command: "printf 'ran:%s:%s' \"$(basename \"$PWD\")\" \"$HOME\"; sleep 1; exit 7".into(),
            cwd: "sub".into(),
        };
        futures_executor::block_on(terminals.open("run#1".into(), ws_str, TermKind::Run(req), 80, 24)).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let reader = terminals.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            while let Some(batch) = futures_executor::block_on(reader.recv_batch()) {
                for event in batch {
                    match event {
                        TermEvent::Output { id, data } if id == "run#1" => text.push_str(&data),
                        TermEvent::Exit { id, code, .. } if id == "run#1" => return tx.send((text, code)).unwrap(),
                        _ => {}
                    }
                }
            }
        });
        let (text, code) = rx.recv_timeout(Duration::from_secs(20)).expect("no exit");
        let expected = format!("ran:sub:{}", home.display());
        assert!(text.contains(&expected), "output was {text:?}");
        assert_eq!(code, 7);
        backend.shutdown();
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("baton-bridge-terminals-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn dirs(root: &std::path::Path) -> Dirs {
        Dirs { config: root.join("config"), data: root.join("data") }
    }
}
