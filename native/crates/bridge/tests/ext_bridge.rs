//! End-to-end integration tests for [`baton_bridge::Backend::extensions`] running the real
//! QuickJS helper via `current_exe() --extension-host` (identical to `native/src/main.rs`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use baton_bridge::{Backend, Dirs, ExtEvent};
use baton_ext::protocol::Call;
use serde_json::json;

fn pid_file_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let mut hash: u64 = 14695981039346656037;
    for b in exe.to_string_lossy().as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(1099511628211);
    }
    std::env::temp_dir().join(format!("baton-ext-bridge-host-{hash:016x}.pid"))
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--extension-host") {
        let _ = std::fs::write(pid_file_path(), std::process::id().to_string());
        baton_ext::host::run();
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        test_storage_ui_and_disabled_refusal().await;
        test_process_killed_emits_stopped_and_restarts().await;
    });

    let _ = std::fs::remove_file(pid_file_path());
    println!("ext_bridge integration tests: all passed");
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("baton-ext-bridge-{name}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn dirs(&self) -> Dirs {
        Dirs { config: self.0.join("config"), data: self.0.join("data") }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn install_code_ext(data_dir: &Path, id: &str, script: &str) {
    let dir = data_dir.join("extensions").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = json!({
        "id": id,
        "name": id,
        "version": "1.0.0",
        "contributes": {
            "code": { "api": 1, "main": "main.js" },
            "views": [{ "id": "main", "title": "Main" }],
            "commands": [{ "id": "run", "title": "Run" }],
        }
    });
    std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    std::fs::write(dir.join("main.js"), script).unwrap();
}

#[cfg(unix)]
fn kill_pid(pid: u32) {
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(windows)]
fn kill_pid(pid: u32) {
    use std::process::{Command, Stdio};
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

async fn recv_event(rx: &baton_bridge::ExtReceiver) -> ExtEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for ExtEvent")
        .expect("ExtReceiver closed unexpectedly")
}

async fn test_storage_ui_and_disabled_refusal() {
    let tmp = TempDir::new("storage-ui");
    let dirs = tmp.dirs();
    let script = r#"
        let folderLog = [];
        baton.workspace.onChange((name) => folderLog.push(name));

        baton.commands.on("storageTest", async () => {
            await baton.storage.set("gkey", { v: 1 });
            const gval = await baton.storage.get("gkey");
            const gkeys = await baton.storage.keys();
            await baton.storage.workspace.set("wkey", "hello-ws");
            const wval = await baton.storage.workspace.get("wkey");
            return { gval, gkeys, wval, folder: baton.workspace.name, folderLog };
        });

        baton.commands.on("noFolderStorage", async () => {
            try {
                await baton.storage.workspace.get("wkey");
                return "unexpected";
            } catch (e) {
                return "err:" + e.message;
            }
        });

        baton.commands.on("askUi", async () => {
            const ok = await baton.ui.confirm({ title: "확인", text: "진행할까요?", ok: "예", danger: false });
            return { ok };
        });
    "#;
    install_code_ext(&dirs.data, "ext-one", script);

    let (backend, _events) = Backend::start(dirs.clone(), "0.3.4").unwrap();
    let (ext, rx) = backend.extensions();
    let ws = tmp.0.join("my-project");
    std::fs::create_dir_all(&ws).unwrap();
    let ws_str = ws.display().to_string();

    ext.start("ext-one".into(), "main.js".into(), Some(ws_str.clone())).await.unwrap();
    assert_eq!(recv_event(&rx).await, ExtEvent::Started { ext: "ext-one".into() });

    // Storage round-trips are handled in the bridge and NEVER appear on ExtReceiver.
    let res = ext
        .call("ext-one", Call::Command { command: "storageTest".into(), args: json!(null) })
        .await
        .unwrap();
    assert_eq!(res["gval"], json!({ "v": 1 }));
    assert_eq!(res["gkeys"], json!(["gkey"]));
    assert_eq!(res["wval"], json!("hello-ws"));
    assert_eq!(res["folder"], json!("my-project"));
    assert!(dirs.data.join("extension-storage/ext-one/global.json").is_file());

    // Clearing folder updates workspace.name and makes workspace storage fail cleanly.
    ext.set_folder(None);
    let err_res = ext
        .call("ext-one", Call::Command { command: "noFolderStorage".into(), args: json!(null) })
        .await
        .unwrap();
    assert!(err_res.as_str().unwrap().starts_with("err:"), "got {err_res}");

    // Window request (`ui.confirm`) arrives on ExtReceiver and resolves when replied.
    let call_fut = ext.call("ext-one", Call::Command { command: "askUi".into(), args: json!(null) });
    let ext_clone = ext.clone();
    let rx_clone = rx.clone();
    let responder = tokio::spawn(async move {
        let ev = recv_event(&rx_clone).await;
        match ev {
            ExtEvent::Request { id, ext, method, params } => {
                assert_eq!(ext, "ext-one");
                assert_eq!(method, "ui.confirm");
                assert_eq!(params["title"], "확인");
                ext_clone.reply(id, Ok(json!(true)));
            }
            other => panic!("expected ExtEvent::Request, got {other:?}"),
        }
    });
    let ui_res = call_fut.await.unwrap();
    responder.await.unwrap();
    assert_eq!(ui_res, json!({ "ok": true }));

    // Disabling an extension prevents starting it.
    backend.admin().enable_extension("ext-one".into(), false).await.unwrap();
    ext.stop("ext-one");
    let err = ext.start("ext-one".into(), "main.js".into(), None).await.unwrap_err();
    assert!(err.contains("비활성화"), "err: {err}");

    backend.shutdown();
    assert_eq!(tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap(), None);
}

async fn test_process_killed_emits_stopped_and_restarts() {
    let tmp = TempDir::new("kill-restart");
    let dirs = tmp.dirs();
    let script = r#"
        baton.commands.on("waitForever", async () => {
            return await baton.ui.input({ title: "hold" });
        });
        baton.commands.on("ping", () => "pong");
    "#;
    install_code_ext(&dirs.data, "ext-live", script);

    let (backend, _events) = Backend::start(dirs, "0.3.4").unwrap();
    let (ext, rx) = backend.extensions();

    let _ = std::fs::remove_file(pid_file_path());
    ext.start("ext-live".into(), "main.js".into(), None).await.unwrap();
    assert_eq!(recv_event(&rx).await, ExtEvent::Started { ext: "ext-live".into() });

    let pid_text = std::fs::read_to_string(pid_file_path()).expect("helper wrote pid");
    let first_pid: u32 = pid_text.trim().parse().unwrap();

    // Start an in-flight call so we verify pending calls fail when the process dies.
    let pending_call = ext.call("ext-live", Call::Command { command: "waitForever".into(), args: json!(null) });
    // Wait until the request arrives so we know the call reached the helper.
    assert!(matches!(recv_event(&rx).await, ExtEvent::Request { method, .. } if method == "ui.input"));

    kill_pid(first_pid);

    let call_err = tokio::time::timeout(Duration::from_secs(5), pending_call)
        .await
        .expect("pending call did not fail on process death")
        .unwrap_err();
    assert_eq!(call_err, "확장 실행기가 종료됐어요.");

    let stopped = recv_event(&rx).await;
    assert_eq!(
        stopped,
        ExtEvent::Stopped { ext: "ext-live".into(), error: "확장 실행기가 종료됐어요.".into() }
    );

    // Next start spawns a fresh helper process and works normally.
    ext.start("ext-live".into(), "main.js".into(), None).await.unwrap();
    assert_eq!(recv_event(&rx).await, ExtEvent::Started { ext: "ext-live".into() });
    let second_pid: u32 = std::fs::read_to_string(pid_file_path()).unwrap().trim().parse().unwrap();
    assert_ne!(first_pid, second_pid, "expected a new helper process");

    let pong = ext
        .call("ext-live", Call::Command { command: "ping".into(), args: json!(null) })
        .await
        .unwrap();
    assert_eq!(pong, json!("pong"));

    backend.shutdown();
}
