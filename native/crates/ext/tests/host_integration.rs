//! Integration tests driving the real `baton-ext-host` binary over stdin/stdout pipes.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use baton_ext::host::{FLOOD_ERROR, MEMORY_ERROR, TIMEOUT_ERROR};
use baton_ext::protocol::{Call, Folder, Level, ToApp, ToHost};
use serde_json::json;

struct HostHarness {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<ToApp>,
}

impl HostHarness {
    fn spawn() -> Self {
        let bin = env!("CARGO_BIN_EXE_baton-ext-host");
        let mut child = Command::new(bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .spawn()
            .expect("spawn baton-ext-host");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");

        thread::spawn(move || {
            let mut lines = BufReader::new(stderr).lines();
            while let Some(Ok(_)) = lines.next() {}
        });

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut lines = BufReader::new(stdout).lines();
            while let Some(Ok(line)) = lines.next() {
                if line.trim().is_empty() {
                    continue;
                }
                let msg: ToApp = serde_json::from_str(&line)
                    .unwrap_or_else(|e| panic!("non-protocol line on stdout: {line:?} ({e})"));
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });

        Self { child, stdin: Some(stdin), rx }
    }

    fn send(&mut self, msg: &ToHost) {
        let line = serde_json::to_string(msg).unwrap();
        self.send_raw(&line);
    }

    fn send_raw(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    fn recv_timeout(&self, timeout: Duration) -> ToApp {
        self.rx
            .recv_timeout(timeout)
            .unwrap_or_else(|e| panic!("expected ToApp within {timeout:?}: {e}"))
    }

    fn recv_matching(&self, timeout: Duration, mut pred: impl FnMut(&ToApp) -> bool) -> (ToApp, Vec<ToApp>) {
        let deadline = Instant::now() + timeout;
        let mut skipped = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let msg = self
                .rx
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("timed out waiting for message; saw {skipped:?}"));
            if pred(&msg) {
                return (msg, skipped);
            }
            skipped.push(msg);
        }
    }

    fn close_and_wait(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "host exited with {status}");
                return;
            }
            assert!(Instant::now() < deadline, "host did not exit after stdin closed");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for HostHarness {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn start_view_command_timer_and_toast_round_trip() {
    let mut host = HostHarness::spawn();
    let script = r#"
        let count = 0;
        let timerFired = false;
        setTimeout(() => {
            timerFired = true;
            console.log("timer-done", { ok: true });
        }, 30);

        baton.views.provide("main", async ({ key, params }) => {
            return {
                body: {
                    type: "message",
                    text: `${baton.workspace.name}:${key}:${params.q}:${count}:${timerFired}`,
                },
            };
        });

        baton.commands.on("ping", async (args) => {
            count += 1;
            await baton.ui.toast("안녕 " + args.who, { tone: "ok" });
            return { count, folder: baton.workspace.name };
        });
    "#;

    host.send(&ToHost::Start {
        ext: "demo".into(),
        script: script.into(),
        folder: Some(Folder { name: "proj".into() }),
    });
    assert_eq!(host.recv_timeout(Duration::from_secs(5)), ToApp::Started { ext: "demo".into() });

    // Wait for timer log.
    let (log_msg, _) = host.recv_matching(Duration::from_secs(5), |m| matches!(m, ToApp::Log { .. }));
    assert_eq!(
        log_msg,
        ToApp::Log { ext: "demo".into(), level: Level::Info, text: r#"timer-done {"ok":true}"#.into() }
    );

    // Command triggers a ui.toast request; reply to complete the round trip.
    host.send(&ToHost::Call {
        id: 10,
        ext: "demo".into(),
        call: Call::Command { command: "ping".into(), args: json!({ "who": "baton" }) },
    });
    let (req, _) = host.recv_matching(Duration::from_secs(5), |m| matches!(m, ToApp::Request { .. }));
    let ToApp::Request { id: req_id, ext, method, params } = req else { unreachable!() };
    assert_eq!(ext, "demo");
    assert_eq!(method, "ui.toast");
    assert_eq!(params, json!({ "text": "안녕 baton", "tone": "ok" }));

    host.send(&ToHost::Reply { id: req_id, result: Ok(json!(null)) });
    let (reply, _) = host.recv_matching(Duration::from_secs(5), |m| matches!(m, ToApp::Reply { id: 10, .. }));
    assert_eq!(
        reply,
        ToApp::Reply { id: 10, result: Ok(json!({ "count": 1, "folder": "proj" })) }
    );

    // View call reflects updated state + timer + folder.
    host.send(&ToHost::Call {
        id: 11,
        ext: "demo".into(),
        call: Call::View { view: "main".into(), key: "k1".into(), params: json!({ "q": "hi" }) },
    });
    let (reply, _) = host.recv_matching(Duration::from_secs(5), |m| matches!(m, ToApp::Reply { id: 11, .. }));
    assert_eq!(
        reply,
        ToApp::Reply {
            id: 11,
            result: Ok(json!({ "body": { "type": "message", "text": "proj:k1:hi:1:true" } })),
        }
    );

    host.close_and_wait();
}

#[test]
fn infinite_loops_including_try_catch_stop_at_turn_limit() {
    // Run both loops concurrently on two extensions so total wall time is ~2s.
    let mut host = HostHarness::spawn();
    host.send(&ToHost::Start {
        ext: "loop-plain".into(),
        script: "while (true) {}".into(),
        folder: None,
    });
    host.send(&ToHost::Start {
        ext: "loop-caught".into(),
        script: "while (true) { try { while (true) {} } catch (e) {} }".into(),
        folder: None,
    });

    let started = Instant::now();
    let mut stopped = Vec::new();
    while stopped.len() < 2 {
        let msg = host.recv_timeout(Duration::from_secs(6));
        if let ToApp::Stopped { ext, error } = msg {
            assert_eq!(error, TIMEOUT_ERROR);
            stopped.push(ext);
        }
    }
    stopped.sort();
    assert_eq!(stopped, vec!["loop-caught", "loop-plain"]);
    assert!(started.elapsed() >= Duration::from_millis(1800));
    assert!(started.elapsed() < Duration::from_secs(6));

    host.close_and_wait();
}

#[test]
fn memory_bomb_exception_isolation_flood_and_garbage_lines() {
    let mut host = HostHarness::spawn();

    // 1. Garbage input lines do not crash the host.
    host.send_raw("not valid json at all {{{");
    host.send_raw("");
    host.send_raw("{\"type\":\"unknown\"}");

    // 2. Two isolated extensions: A sets a global and throws in a call; B cannot see A's global
    // and keeps working even if A dies.
    host.send(&ToHost::Start {
        ext: "ext-a".into(),
        script: r#"
            globalThis.secret = "from-a";
            baton.commands.on("boom", () => { throw new Error("kaboom"); });
            baton.commands.on("ok", () => globalThis.secret);
            baton.commands.on("oom", () => {
                const chunks = [];
                while (true) chunks.push("x".repeat(1024 * 1024));
            });
        "#
        .into(),
        folder: None,
    });
    host.send(&ToHost::Start {
        ext: "ext-b".into(),
        script: r#"
            baton.commands.on("check", () => ({
                secret: typeof globalThis.secret,
                globals: [
                    typeof globalThis.require,
                    typeof globalThis.process,
                    typeof globalThis.fetch,
                    typeof globalThis.std,
                    typeof globalThis.os,
                    typeof globalThis.Deno,
                    typeof globalThis.Bun,
                ],
            }));
        "#
        .into(),
        folder: None,
    });
    let mut started = Vec::new();
    while started.len() < 2 {
        if let ToApp::Started { ext } = host.recv_timeout(Duration::from_secs(5)) {
            started.push(ext);
        }
    }
    started.sort();
    assert_eq!(started, vec!["ext-a", "ext-b"]);

    // Call exception in ext-a returns Reply Err + logs stack, and ext-a stays alive.
    host.send(&ToHost::Call {
        id: 1,
        ext: "ext-a".into(),
        call: Call::Command { command: "boom".into(), args: json!(null) },
    });
    let (reply, skipped) = host.recv_matching(Duration::from_secs(5), |m| matches!(m, ToApp::Reply { id: 1, .. }));
    assert_eq!(reply, ToApp::Reply { id: 1, result: Err("kaboom".into()) });
    assert!(
        skipped.iter().any(|m| matches!(m, ToApp::Log { ext, level: Level::Error, text } if ext == "ext-a" && text.contains("kaboom"))),
        "expected error stack log, saw {skipped:?}"
    );

    host.send(&ToHost::Call {
        id: 2,
        ext: "ext-a".into(),
        call: Call::Command { command: "ok".into(), args: json!(null) },
    });
    let (reply, _) = host.recv_matching(Duration::from_secs(5), |m| matches!(m, ToApp::Reply { id: 2, .. }));
    assert_eq!(reply, ToApp::Reply { id: 2, result: Ok(json!("from-a")) });

    // Memory bomb stops ext-a only.
    host.send(&ToHost::Call {
        id: 3,
        ext: "ext-a".into(),
        call: Call::Command { command: "oom".into(), args: json!(null) },
    });
    let (stopped, _) = host.recv_matching(Duration::from_secs(5), |m| {
        matches!(m, ToApp::Stopped { ext, .. } if ext == "ext-a")
    });
    assert_eq!(stopped, ToApp::Stopped { ext: "ext-a".into(), error: MEMORY_ERROR.into() });

    // ext-b is unaffected and isolated from ext-a.
    host.send(&ToHost::Call {
        id: 4,
        ext: "ext-b".into(),
        call: Call::Command { command: "check".into(), args: json!(null) },
    });
    let (reply, _) = host.recv_matching(Duration::from_secs(5), |m| matches!(m, ToApp::Reply { id: 4, .. }));
    assert_eq!(
        reply,
        ToApp::Reply {
            id: 4,
            result: Ok(json!({
                "secret": "undefined",
                "globals": ["undefined", "undefined", "undefined", "undefined", "undefined", "undefined", "undefined"],
            })),
        }
    );

    // 3. Startup exception -> Stopped.
    host.send(&ToHost::Start {
        ext: "bad-start".into(),
        script: "throw new Error('startup-fail');".into(),
        folder: None,
    });
    let (stopped, _) = host.recv_matching(Duration::from_secs(5), |m| {
        matches!(m, ToApp::Stopped { ext, .. } if ext == "bad-start")
    });
    assert!(matches!(stopped, ToApp::Stopped { ref error, .. } if error.contains("startup-fail")));

    // 4. Flood (>1000 logs/s) -> Stopped.
    host.send(&ToHost::Start {
        ext: "flood".into(),
        script: "for (let i = 0; i < 5000; i++) console.log('spam', i);".into(),
        folder: None,
    });
    let (stopped, _) = host.recv_matching(Duration::from_secs(5), |m| {
        matches!(m, ToApp::Stopped { ext, .. } if ext == "flood")
    });
    assert_eq!(stopped, ToApp::Stopped { ext: "flood".into(), error: FLOOD_ERROR.into() });

    host.close_and_wait();
}

#[test]
fn a_built_in_that_never_yields_ends_the_process() {
    let mut host = HostHarness::spawn();
    host.send(&ToHost::Start {
        ext: "stuck".into(),
        script: "try { Array.prototype.reverse.call({ length: 2 ** 53 - 1 }) } catch {}".into(),
        folder: None,
    });
    let (stopped, _) = host.recv_matching(Duration::from_secs(8), |m| matches!(m, ToApp::Stopped { .. }));
    assert_eq!(stopped, ToApp::Stopped { ext: "stuck".into(), error: TIMEOUT_ERROR.into() });
    let deadline = Instant::now() + Duration::from_secs(3);
    while host.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the helper goes on");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn timers_that_are_always_due_leave_room_for_calls() {
    let mut host = HostHarness::spawn();
    host.send(&ToHost::Start {
        ext: "busy".into(),
        script: "const tick = () => { const end = Date.now() + 5; while (Date.now() < end); setTimeout(tick, 0); }; tick();\
                 baton.commands.on('hi', () => 'there');"
            .into(),
        folder: None,
    });
    host.recv_matching(Duration::from_secs(5), |m| matches!(m, ToApp::Started { .. }));
    host.send(&ToHost::Call { id: 7, ext: "busy".into(), call: Call::Command { command: "hi".into(), args: json!(null) } });
    let (reply, _) = host.recv_matching(Duration::from_secs(3), |m| matches!(m, ToApp::Reply { .. }));
    assert_eq!(reply, ToApp::Reply { id: 7, result: Ok(json!("there")) });
}
