//! `--session <file>`: shows one saved conversation read-only next to a code editor, and runs the
//! `--bench*` measurements. No backend. See README.md.

use std::{path::PathBuf, time::Instant};

use baton_bridge::Backend;
use baton_model::{AppState, Session};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Root, h_resizable,
    input::{Editor, EditorState},
    resizable_panel, v_flex,
};

use crate::{
    bench::{Bench, Mode, Subject},
    chat_pane::ChatPane,
    edition::APP_NAME,
    prefs::Prefs,
    store::Store,
    theme,
};

const USAGE: &str = "사용법: baton-native --session <file.json> [--file <소스 파일>] [--bench | --bench-type | --bench-scroll]";

actions!(baton_native, [Quit]);

#[derive(Default)]
struct Args {
    session: PathBuf,
    file: Option<PathBuf>,
    bench: Option<Mode>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Option<Args> {
    let mut parsed = Args::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--session" => parsed.session = args.next()?.into(),
            "--file" => parsed.file = Some(args.next()?.into()),
            "--bench" => parsed.bench = Some(Mode::Stream),
            "--bench-type" => parsed.bench = Some(Mode::Type),
            "--bench-scroll" => parsed.bench = Some(Mode::Scroll),
            _ => return None,
        }
    }
    (!parsed.session.as_os_str().is_empty()).then_some(parsed)
}

fn read(path: &PathBuf) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| fail(&format!("{}을(를) 읽을 수 없어요: {error}", path.display())))
}

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(2)
}

/// The window's content: two resizable panes.
struct Workspace {
    chat: Entity<ChatPane>,
    editor: Entity<EditorState>,
    file_name: SharedString,
    bench: Option<Bench>,
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(bench) = self.bench.clone() {
            // Drawing and handing the frame over happen in one update; deferred work runs right after it.
            let (started, chat) = (Instant::now(), self.chat.clone());
            cx.defer(move |cx| bench.frame_done(started, chat.read(cx).painted_answer_len(cx)));
        }
        let theme = cx.theme();
        let editor = v_flex()
            .size_full()
            .bg(theme.background)
            .child(
                div()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(self.file_name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(&self.editor).h(relative(1.)).bordered(false).appearance(false)),
            );
        div().size_full().bg(theme.background).text_color(theme.foreground).child(
            h_resizable("panes")
                .child(resizable_panel().child(self.chat.clone()))
                .child(resizable_panel().child(editor)),
        )
    }
}

pub fn run() {
    let launched = Instant::now();
    let args = parse_args(std::env::args().skip(1)).unwrap_or_else(|| fail(USAGE));
    let session = Session::from_saved_str(&read(&args.session))
        .unwrap_or_else(|error| fail(&format!("대화 파일을 해석할 수 없어요: {error}")));
    let source = args.file.as_ref().map(read).unwrap_or_default();

    gpui_platform::application().with_assets(crate::shell_menu::ShellAssets).run(move |cx: &mut App| {
        gpui_component::init(cx);
        crate::korean::install();
        theme::register_fonts(cx);
        // For the appearance and the themes chosen in the app, which the first frame has.
        if let Ok(dirs) = Backend::default_dirs() {
            Prefs::load(dirs.config.join("prefs.json"), cx);
        }
        cx.on_action(|_: &Quit, cx| cx.quit());
        let quit = if cfg!(target_os = "macos") { "cmd-q" } else { "ctrl-q" };
        cx.bind_keys([KeyBinding::new(quit, Quit, None)]);
        cx.set_menus(vec![Menu::new(APP_NAME).items([MenuItem::action("종료", Quit)])]);
        cx.on_window_closed(|cx, _| cx.quit()).detach();

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1400.), px(900.)), cx))),
            titlebar: Some(TitlebarOptions { title: Some(APP_NAME.into()), ..Default::default() }),
            ..Default::default()
        };
        let opened = cx.open_window(options, move |window, cx| {
            theme::apply(window, cx);
            window.observe_window_appearance(theme::apply).detach();

            let key = session.key.clone();
            let mut state = AppState::new();
            state.sessions.push(session);
            let store = cx.new(|_| Store::offline(state));
            let chat = cx.new(|cx| ChatPane::new(store.clone(), key.clone(), window, cx));
            let extension = args.file.as_ref().and_then(|f| f.extension()?.to_str()).unwrap_or("text").to_owned();
            let editor = cx.new(|cx| {
                EditorState::new(window, cx).language(extension).soft_wrap(false).default_value(source)
            });
            let bench = args.bench.map(|_| Bench::default());
            match (&bench, args.bench) {
                (Some(bench), Some(mode)) => {
                    let subject = Subject { store, key, chat: chat.clone(), editor: editor.clone() };
                    bench.run(launched, subject, mode, window, cx);
                }
                _ => window.focus(&chat.focus_handle(cx), cx),
            }
            let file_name = args.file.as_ref().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned());
            let workspace = cx.new(|_| Workspace {
                chat,
                editor,
                file_name: file_name.unwrap_or_else(|| "열린 파일이 없어요".into()).into(),
                bench,
            });
            cx.new(|cx| Root::new(workspace, window, cx))
        });
        cx.spawn(async move |_| {
            if let Err(error) = opened.await {
                fail(&format!("창을 열 수 없어요: {error}"));
            }
        })
        .detach();
        cx.activate(true);
    });
}
