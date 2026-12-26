//! Development aid (feature `snapshot`, macOS): runs the steps in the file named by
//! `BATON_NATIVE_SCRIPT` and saves pictures of the window without needing screen recording rights.
//!
//! One step per line: `open <folder>`, `show <chat key>`, `new <agent id>`, `type <text>`, `key <keystroke>`,
//! `mode <id>`, `config <option> <value>`, `team <id>` (agent mode with that team), `chat` (back to a plain chat),
//! `lead` / `task` (show the first lead or task chat), `merge` (the first task with changes), `allow` (first option of the first permission request), `idle` (until no agent works or one asks something),
//! `panel terminal|activity|logs`, `side files|search|git|history`, `file <path>`, `diff <path>` (unstaged changes), `front` (closes the front document), `split <right|down>` (splits the active tab),
//! `wait <ms>`, `gap <ms>` (waits and prints how long the main thread was blocked at most), `click <x> <y>`,
//! `right <x> <y>` (right click), `drag <x> <y> <to x> <to y>` (keeps holding), `drop <x> <y>`, `about` (the settings' last tab), `settings <tab>` (ids in `settings.rs`), `import` (the import dialog), `snap <file.png>`, `quit`.

use std::time::{Duration, Instant};

use gpui::{
    App, AsyncWindowContext, Entity, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, Window, point, px,
};

use crate::{
    code::Doc,
    shell_frame::{Frame, PanelTab, SideView},
};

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
        "show" => cx.update(|_, cx| store.update(cx, |s, cx| s.activate(arg.to_owned(), cx)))?,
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
        "config" => cx.update(|_, cx| store.update(cx, |s, cx| {
            let (Some(key), Some((id, value))) = (s.state.active_key.clone(), arg.split_once(' ')) else { return };
            s.set_config(&key, id.into(), value.into(), cx);
        }))?,
        "team" => cx.update(|_, cx| store.update(cx, |s, cx| {
            let key = s.state.active_key.clone();
            s.change_mode(key.as_deref(), Some(true), Some(arg.to_owned()), cx);
        }))?,
        "chat" => cx.update(|_, cx| store.update(cx, |s, cx| {
            let key = s.state.active_key.clone();
            s.change_mode(key.as_deref(), Some(false), None, cx);
        }))?,
        "merge" => cx.update(|_, cx| store.update(cx, |s, cx| {
            let lead = s.state.sessions.iter().find_map(|s| Some((s.key.clone(), s.tasks.iter().find(|t| t.can_review())?.id.clone())));
            let Some((lead, task)) = lead else { return eprintln!("nothing to merge") };
            s.merge_task(&lead, &task, None, cx);
        }))?,
        "task" => cx.update(|_, cx| store.update(cx, |s, cx| {
            let Some(key) = s.state.sessions.iter().find(|s| s.parent.is_some()).map(|s| s.key.clone()) else { return eprintln!("no task chat") };
            s.activate(key, cx);
        }))?,
        "lead" => cx.update(|_, cx| store.update(cx, |s, cx| {
            let Some(key) = s.state.sessions.iter().find(|s| s.lead.is_some()).map(|s| s.key.clone()) else { return eprintln!("no lead") };
            s.activate(key, cx);
        }))?,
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
        "side" => {
            let view = SideView::from_id(arg).ok_or("files, search, git, history or extensions")?;
            cx.update(|_, cx| frame.update(cx, |frame, cx| frame.reveal_side(view, cx)))?;
        }
        "panel" => {
            let tab = PanelTab::from_id(arg).ok_or("terminal, problems, activity or logs")?;
            cx.update(|_, cx| frame.update(cx, |frame, cx| frame.open_panel(tab, cx)))?;
        }
        "file" | "diff" | "front" => cx.update(|_, cx| {
            let code = frame.read(cx).code.clone();
            code.update(cx, |code, cx| match step {
                "file" => code.open(Doc::file(arg), None, cx),
                "diff" => code.open(Doc::diff(arg, false), None, cx),
                _ => match code.front().cloned() {
                    Some(doc) => code.close(&doc, cx),
                    None => eprintln!("no document in front"),
                },
            });
        })?,
        "split" => {
            let zone = match arg {
                "right" => crate::panes::Zone::Right,
                "down" => crate::panes::Zone::Bottom,
                _ => return Err("right or down".into()),
            };
            cx.update(|_, cx| frame.update(cx, |frame, cx| {
                frame.split_active(zone, cx);
            }))?;
        }
        "wait" => cx.background_executor().timer(pause(arg.parse()?)).await,
        "gap" => {
            let (start, length, mut longest) = (Instant::now(), pause(arg.parse()?), Duration::ZERO);
            while start.elapsed() < length {
                let before = Instant::now();
                cx.background_executor().timer(pause(1)).await;
                longest = longest.max(before.elapsed());
            }
            println!("longest gap {longest:?}");
        }
        "click" | "right" => {
            let (x, y) = arg.split_once(' ').ok_or("two numbers")?;
            let position = point(px(x.parse()?), px(y.parse()?));
            let button = if step == "right" { MouseButton::Right } else { MouseButton::Left };
            cx.update(|window, cx| {
                let down = MouseDownEvent { button, position, click_count: 1, ..Default::default() };
                window.dispatch_event(PlatformInput::MouseDown(down), cx);
                let up = MouseUpEvent { button, position, click_count: 1, ..Default::default() };
                window.dispatch_event(PlatformInput::MouseUp(up), cx);
            })?;
        }
        "drag" => {
            let at: Vec<f32> = arg.split_whitespace().map(str::parse).collect::<Result<_, _>>()?;
            let &[x, y, to_x, to_y] = at.as_slice() else { return Err("four numbers".into()) };
            let (button, from, to) = (MouseButton::Left, point(px(x), px(y)), point(px(to_x), px(to_y)));
            let down = MouseDownEvent { button, position: from, click_count: 1, ..Default::default() };
            cx.update(|window, cx| window.dispatch_event(PlatformInput::MouseDown(down), cx))?;
            // The first move starts the drag, the second is over the place to drop it.
            for position in [from + point(px(4.), px(0.)), to] {
                let moved = MouseMoveEvent { position, pressed_button: Some(button), ..Default::default() };
                cx.update(|window, cx| window.dispatch_event(PlatformInput::MouseMove(moved), cx))?;
                cx.background_executor().timer(pause(100)).await;
            }
        }
        "drop" => {
            let (x, y) = arg.split_once(' ').ok_or("two numbers")?;
            let position = point(px(x.parse()?), px(y.parse()?));
            let up = MouseUpEvent { button: MouseButton::Left, position, click_count: 1, ..Default::default() };
            cx.update(|window, cx| window.dispatch_event(PlatformInput::MouseUp(up), cx))?;
        }
        "about" => cx.update(|window, cx| window.dispatch_action(Box::new(crate::about::OpenAbout), cx))?,
        "settings" => {
            let tab = crate::settings::SettingsTab::from_id(arg).ok_or("a tab of the settings")?;
            let frame = frame.clone();
            cx.update(|window, cx| crate::settings::open(&frame, tab, window, cx))?;
        }
        "import" => cx.update(|window, cx| window.dispatch_action(Box::new(crate::import_dialog::OpenImport), cx))?,
        "snap" => cx.update(|window, cx| {
            // A window behind others isn't drawn by itself.
            window.refresh();
            window.draw(cx).clear(cx);
            window.render_to_image().map(|image| image.save(arg))
        })???,
        "quit" => cx.update(|_, cx| cx.quit())?,
        _ => return Err("unknown step".into()),
    }
    Ok(())
}
