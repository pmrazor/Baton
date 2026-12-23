//! Development aid (feature `snapshot`, macOS): runs the steps in the file named by
//! `BATON_NATIVE_SCRIPT` and saves pictures of the window without needing screen recording rights.
//!
//! One step per line: `open <folder>`, `new <agent id>`, `type <text>`, `key <keystroke>`,
//! `mode <id>`, `allow` (first option of the first permission request), `idle` (until no agent works or one asks something),
//! `wait <ms>`, `snap <file.png>`, `quit`.

use std::time::Duration;

use gpui::{App, AsyncWindowContext, Entity, Keystroke, Window};

use crate::shell_frame::Frame;

pub fn run(frame: Entity<Frame>, window: &mut Window, cx: &mut App) {
    let Ok(path) = std::env::var("BATON_NATIVE_SCRIPT") else { return };
    let script = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    window
        .spawn(cx, async move |cx| {
            for line in script.lines().filter(|line| !line.trim().is_empty()) {
                let (step, arg) = line.split_once(' ').unwrap_or((line, ""));
                if let Err(error) = run_step(&frame, step, arg, cx).await {
                    eprintln!("{line}: {error}");
                }
            }
        })
        .detach();
}

async fn run_step(frame: &Entity<Frame>, step: &str, arg: &str, cx: &mut AsyncWindowContext) -> Result<(), Box<dyn std::error::Error>> {
    let store = cx.update(|_, cx| frame.read(cx).store.clone())?;
    let pause = |ms| Duration::from_millis(ms);
    match step {
        "open" => cx.update(|_, cx| store.update(cx, |s, cx| s.open_workspace(arg.to_owned(), cx)))?,
        "new" => cx.update(|_, cx| store.update(cx, |s, cx| s.new_chat(Some(arg.to_owned()), cx)))?,
        "type" => {
            for char in arg.chars() {
                let key = if char == ' ' { "space".to_owned() } else { char.to_string() };
                let keystroke = Keystroke { key, key_char: Some(char.to_string()), ..Default::default() };
                cx.update(|window, cx| window.dispatch_keystroke(keystroke, cx))?;
            }
        }
        "key" => {
            let keystroke = Keystroke::parse(arg.to_owned().leak())?;
            cx.update(|window, cx| window.dispatch_keystroke(keystroke, cx))?;
        }
        "mode" => cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                let Some(key) = s.state.active_key.clone() else { return };
                s.set_config(&key, "mode".into(), arg.into(), cx);
            })
        })?,
        "allow" => cx.update(|_, cx| {
            store.update(cx, |s, cx| {
                let Some(request) = s.state.permissions.first() else { return eprintln!("no permission request") };
                let (key, option) = (request.key.clone(), request.options.first().map(|o| o.option_id.clone()));
                s.answer_permission(&key, option, cx);
            })
        })?,
        "idle" => loop {
            cx.background_executor().timer(pause(200)).await;
            let state = |cx: &mut App| {
                let store = store.read(cx);
                (store.connecting.is_none() && !store.state.sessions.iter().any(|s| s.busy), store.state.permissions.len() + store.state.elicitations.len())
            };
            let (idle, asking) = cx.update(|_, cx| state(cx))?;
            if idle || asking > 0 {
                break;
            }
        },
        "wait" => cx.background_executor().timer(pause(arg.parse()?)).await,
        "snap" => cx.update(|window, _| window.render_to_image().map(|image| image.save(arg)))???,
        "quit" => cx.update(|_, cx| cx.quit())?,
        _ => return Err("unknown step".into()),
    }
    Ok(())
}
