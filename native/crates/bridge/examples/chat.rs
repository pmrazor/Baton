//! Minimal CLI driver for [`baton_bridge`].
//!
//!   cargo run -p baton-bridge --example chat -- <agent id> <folder> "<message>"
//!
//! Streams agent text, answers permission requests with a reject option, saves
//! nothing, and shuts down cleanly.

use std::io::Write;
use std::sync::Arc;
use std::thread;

use baton_bridge::Backend;
use serde_json::Value;

fn pick_reject_option(options: Option<&Vec<Value>>) -> Option<String> {
    let options = options?;
    options
        .iter()
        .find(|o| o["kind"] == "reject_once")
        .or_else(|| options.iter().find(|o| o["kind"] == "reject_always"))
        .and_then(|o| o["optionId"].as_str())
        .map(str::to_owned)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        eprintln!("usage: chat <agent id> <folder> \"<message>\"");
        std::process::exit(2);
    }
    let [agent_id, folder, message] = <[String; 3]>::try_from(args).unwrap();

    // Must run before any background threads start.
    baton_core::shell_env::inherit_login_shell_path();

    let dirs = match Backend::default_dirs() {
        Ok(dirs) => dirs,
        Err(e) => {
            eprintln!("failed to resolve dirs: {e}");
            std::process::exit(1);
        }
    };
    let (backend, rx) = match Backend::start(dirs, env!("CARGO_PKG_VERSION")) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("failed to start backend: {e}");
            std::process::exit(1);
        }
    };
    let backend = Arc::new(backend);

    let event_backend = Arc::clone(&backend);
    let event_thread = thread::spawn(move || {
        futures_executor::block_on(async move {
            while let Some((event, payload)) = rx.recv().await {
                match event.as_str() {
                    "acp-update" => {
                        let update = &payload["update"];
                        if update["sessionUpdate"] == "agent_message_chunk"
                            && let Some(text) = update["content"]["text"].as_str()
                        {
                            print!("{text}");
                            let _ = std::io::stdout().flush();
                        }
                    }
                    "acp-permission" => {
                        if let Some(key) = payload["key"].as_str() {
                            let option_id = pick_reject_option(payload["options"].as_array());
                            let _ = event_backend.respond_permission(key, option_id).await;
                        }
                    }
                    _ => {}
                }
            }
        });
    });

    let result = futures_executor::block_on(async {
        let session = backend.new_session(&agent_id, &folder, None).await?;
        let session_id = session["sessionId"]
            .as_str()
            .ok_or_else(|| baton_bridge::HubError {
                message: "세션 ID가 응답에 없어요.".into(),
                auth_required: false,
                auth_methods: Value::Null,
            })?;
        backend.send_prompt(&agent_id, session_id, &message, Vec::new()).await?;
        Ok::<(), baton_bridge::HubError>(())
    });

    backend.shutdown();
    let _ = event_thread.join();

    match result {
        Ok(()) => println!(),
        Err(e) => {
            eprintln!("error: {}", e.message);
            std::process::exit(1);
        }
    }
}
