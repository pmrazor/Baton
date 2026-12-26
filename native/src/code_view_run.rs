//! Running files and saved commands from the editor header (`code_view.rs` child module).

use baton_bridge::RunRequest;
use gpui_component::{
    Icon,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit_assets::IconName;

use super::*;
use crate::{
    run_commands::{
        self, FileFacts, RunCommand, SavedCommand, cargo_toml_candidates, current_shell, default_command,
        default_command_or_reason, expand_placeholders, has_package_main, preview_command, run_key_for_default,
        run_key_for_saved,
    },
    run_dialog,
    shell_menu::Trigger,
};

/// Bytes read from the start of a `.go` buffer to check for `package main`.
const GO_PREFIX_BYTES: usize = 4096;

/// A resolved run command waiting for the file's save to finish cleanly.
#[derive(Clone, Debug)]
pub(super) struct PendingRun {
    pub key: String,
    pub name: String,
    pub command: String,
    pub cwd: String,
}

impl CodeView {
    /// Looks up the nearest `Cargo.toml` directory for a `.rs` buffer without blocking the UI thread.
    pub(super) fn refresh_cargo_dir(&mut self, id: u64, cx: &mut Context<Self>) {
        let work = self.code.read(cx).work.clone();
        let Some(buffer) = self.buffer(id) else { return };
        let candidates = cargo_toml_candidates(&buffer.path);
        if candidates.is_empty() {
            let changed = buffer.cargo_dir.take().is_some();
            buffer.cargo_task = Task::ready(());
            if changed {
                self.notify_buffer(id, cx);
            }
            return;
        }
        let folder = buffer.folder.clone();
        let path = buffer.path.clone();
        let toml_paths: Vec<String> = candidates.iter().map(|(_, toml)| toml.clone()).collect();
        let stat = work.stat_files(&folder, &toml_paths);
        buffer.cargo_task = cx.spawn(async move |this, cx| {
            let Ok(times) = stat.await else { return };
            let found = candidates
                .into_iter()
                .zip(times)
                .find_map(|((dir, _), mtime)| mtime.map(|_| dir));
            let _ = this.update(cx, |this, cx| {
                if let Some(buffer) = this.buffer(id).filter(|b| b.path == path)
                    && buffer.cargo_dir != found
                {
                    buffer.cargo_dir = found;
                    this.notify_buffer(id, cx);
                }
            });
        });
    }

    /// Updates cached `package main` detection for `.go` buffers; returns whether it changed.
    pub(super) fn update_go_main(&mut self, id: u64, cx: &App) -> bool {
        let Some(buffer) = self.buffer(id) else { return false };
        let next = if buffer.path.ends_with(".go") {
            buffer.editor.as_ref().is_some_and(|ed| has_package_main(&go_prefix(ed.read(cx).text())))
        } else {
            false
        };
        let changed = buffer.go_main != next;
        buffer.go_main = next;
        changed
    }

    pub(super) fn buffer_default_command(&self, buffer: &Buffer, cx: &App) -> Option<RunCommand> {
        let facts = FileFacts { cargo_dir: buffer.cargo_dir.clone() };
        if buffer.path.ends_with(".go") {
            let text = buffer.editor.as_ref().map(|ed| go_prefix(ed.read(cx).text())).unwrap_or_default();
            default_command(&buffer.path, &text, &facts, current_shell())
        } else {
            default_command(&buffer.path, "", &facts, current_shell())
        }
    }

    fn buffer_default_command_or_reason(&self, buffer: &Buffer, cx: &App) -> Result<RunCommand, &'static str> {
        let facts = FileFacts { cargo_dir: buffer.cargo_dir.clone() };
        if buffer.path.ends_with(".go") {
            let text = buffer.editor.as_ref().map(|ed| go_prefix(ed.read(cx).text())).unwrap_or_default();
            default_command_or_reason(&buffer.path, &text, &facts, current_shell())
        } else {
            default_command_or_reason(&buffer.path, "", &facts, current_shell())
        }
    }

    fn selected_run_key(&self, buffer: &Buffer, cx: &App) -> Option<String> {
        let folder_cmds = run_commands::load_folder(&buffer.folder, cx);
        if let Some(saved) = folder_cmds.selected_command() {
            return Some(run_key_for_saved(&saved.id));
        }
        self.buffer_default_command(buffer, cx).map(|cmd| run_key_for_default(&cmd))
    }

    /// Draws the ▶ / chevron split control (or muted ▶) and the ■ stop button for a text file header.
    pub(super) fn run_controls(&self, id: u64, t: Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(buffer) = self.buffers.iter().find(|b| b.id == id) else { return Vec::new() };
        if buffer.editor.is_none() {
            return Vec::new();
        }
        let folder = buffer.folder.clone();
        let folder_cmds = run_commands::load_folder(&folder, cx);
        let default_cmd = self.buffer_default_command(buffer, cx);
        let selected_saved = folder_cmds.selected_command().cloned();
        let has_anything = default_cmd.is_some() || !folder_cmds.commands.is_empty();

        if !has_anything {
            let btn = icon_button("code-run", IconName::Play, 13., 24., cx)
                .rounded(px(6.))
                .opacity(0.55)
                .named("실행 명령 추가…")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_add_run_dialog_for(id, window, cx);
                }));
            return vec![btn.into_any_element()];
        }

        let (can_run_now, play_tip) = match (&selected_saved, &default_cmd) {
            (Some(saved), _) => (true, format!("실행: {} (Ctrl+F5)", preview_command(&saved.command, 60))),
            (None, Some(def)) => (true, format!("실행: {} (Ctrl+F5)", preview_command(&def.command, 60))),
            (None, None) => (false, "현재 파일은 실행할 수 없어요 · 실행 명령 추가…".to_owned()),
        };

        let mut play = Trigger::new("code-run")
            .w(px(22.))
            .h(px(24.))
            .rounded_l(px(6.))
            .justify_center()
            .text_color(t.muted);
        play.hovered = Some((t.hover.into(), t.text.into()));
        let play = play
            .when(!can_run_now, |d| d.opacity(0.55))
            .named(play_tip)
            .child(Icon::new(IconName::Play).size(px(13.)))
            .on_click(cx.listener(move |this, _, window, cx| {
                if can_run_now {
                    this.run_buffer(id, window, cx);
                } else {
                    this.open_add_run_dialog_for(id, window, cx);
                }
            }));

        let view = cx.weak_entity();
        let mut chevron = Trigger::new("code-run-menu")
            .w(px(16.))
            .h(px(24.))
            .rounded_r(px(6.))
            .justify_center()
            .text_color(t.muted);
        chevron.hovered = Some((t.hover.into(), t.text.into()));
        let chevron = chevron
            .named("실행 명령 선택")
            .child(Icon::new(IconName::ChevronDown).size(px(11.)))
            .dropdown_menu(move |menu, _, cx| {
                let Some(view_entity) = view.upgrade() else { return menu };
                let (folder, default_res, folder_cmds) = view_entity.read_with(cx, |this, cx| {
                    let Some(buf) = this.buffers.iter().find(|b| b.id == id) else {
                        return (String::new(), Err("기본 실행 명령이 없어요"), run_commands::FolderCommands::default());
                    };
                    (
                        buf.folder.clone(),
                        this.buffer_default_command_or_reason(buf, cx),
                        run_commands::load_folder(&buf.folder, cx),
                    )
                });
                let menu = menu.max_w(px(360.));
                let is_default_selected = folder_cmds.selected.is_none();
                let menu = match default_res {
                    Ok(def) => {
                        let label = format!("현재 파일 · {}", preview_command(&def.command, 42));
                        let view = view.clone();
                        let folder = folder.clone();
                        menu.item(PopupMenuItem::new(label).checked(is_default_selected).on_click(
                            move |_, window, cx| {
                                run_commands::select_folder(&folder, None, cx);
                                let _ = view.update(cx, |this, cx| this.run_default_in(id, window, cx));
                            },
                        ))
                    }
                    Err(reason) => menu.item(
                        PopupMenuItem::new(format!("현재 파일 ({reason})"))
                            .checked(is_default_selected)
                            .disabled(true),
                    ),
                };
                let menu = folder_cmds.commands.iter().fold(menu, |menu, saved| {
                    let checked = folder_cmds.selected.as_deref() == Some(saved.id.as_str());
                    let view = view.clone();
                    let folder = folder.clone();
                    let saved = saved.clone();
                    menu.item(PopupMenuItem::new(saved.name.clone()).checked(checked).on_click(
                        move |_, window, cx| {
                            run_commands::select_folder(&folder, Some(saved.id.clone()), cx);
                            let _ = view.update(cx, |this, cx| this.run_saved_in(id, &saved, window, cx));
                        },
                    ))
                });
                let add_view = view.clone();
                let manage_view = view.clone();
                menu.separator()
                    .item(PopupMenuItem::new("실행 명령 추가…").on_click(move |_, window, cx| {
                        let _ = add_view.update(cx, |this, cx| this.open_add_run_dialog_for(id, window, cx));
                    }))
                    .item(PopupMenuItem::new("실행 명령 관리…").on_click(move |_, window, cx| {
                        let _ = manage_view.update(cx, |this, cx| this.open_manage_run_dialog_for(id, window, cx));
                    }))
            });

        let split = div().flex().flex_none().items_center().rounded(px(6.)).child(play).child(chevron);
        let mut out = vec![split.into_any_element()];

        if let Some(key) = self.selected_run_key(buffer, cx)
            && self.terminals.as_ref().is_some_and(|terms| terms.read(cx).is_run_active(&folder, &key, cx))
        {
            let mut stop = Trigger::new("code-run-stop")
                .size(px(24.))
                .rounded(px(6.))
                .justify_center()
                .text_color(t.danger);
            stop.hovered = Some((t.hover.into(), t.danger.into()));
            let stop = stop
                .named("실행 중지")
                .child(Icon::new(IconName::Square).size(px(11.)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.stop_run(&folder, &key, cx);
                }));
            out.push(stop.into_any_element());
        }
        out
    }

    pub(super) fn run_shown(&mut self, _: &Run, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            let id = self.buffers[at].id;
            self.run_buffer(id, window, cx);
        }
    }

    /// Runs the front file (saving first), or if no file is open, runs the folder's selected saved command.
    pub fn run_front_or_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            let id = self.buffers[at].id;
            return self.run_buffer(id, window, cx);
        }
        let Some(folder) = self.code.read(cx).folder().map(str::to_owned) else { return };
        let Some(saved) = run_commands::load_folder(&folder, cx).selected_command().cloned() else { return };
        match expand_placeholders(&saved.command, None, &saved.cwd, current_shell()) {
            Ok(command) => {
                let pending = PendingRun {
                    key: run_key_for_saved(&saved.id),
                    name: saved.name,
                    command,
                    cwd: saved.cwd,
                };
                self.launch_run(&folder, pending, cx);
            }
            Err(msg) => self.code.update(cx, |code, cx| code.problem(msg, cx)),
        }
    }

    pub fn run_doc(&mut self, folder: &str, doc: &Doc, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.buffer_at(folder, doc) {
            let id = self.buffers[at].id;
            self.run_buffer(id, window, cx);
        }
    }

    fn run_buffer(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.buffers.iter().find(|b| b.id == id).map(|b| b.folder.clone()) else { return };
        let folder_cmds = run_commands::load_folder(&folder, cx);
        if let Some(saved) = folder_cmds.selected_command() {
            self.run_saved_in(id, saved, window, cx);
        } else {
            self.run_default_in(id, window, cx);
        }
    }

    fn run_default_in(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let default_cmd = self
            .buffers
            .iter()
            .find(|b| b.id == id)
            .and_then(|b| self.buffer_default_command(b, cx));
        let Some(cmd) = default_cmd else {
            return self.open_add_run_dialog_for(id, window, cx);
        };
        let pending = PendingRun {
            key: run_key_for_default(&cmd),
            name: cmd.name,
            command: cmd.command,
            cwd: cmd.cwd,
        };
        self.save_then_run(id, pending, window, cx);
    }

    fn run_saved_in(&mut self, id: u64, saved: &SavedCommand, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.buffers.iter().find(|b| b.id == id).map(|b| b.path.clone()) else { return };
        let command = match expand_placeholders(&saved.command, Some(&path), &saved.cwd, current_shell()) {
            Ok(cmd) => cmd,
            Err(msg) => {
                self.code.update(cx, |code, cx| code.problem(msg, cx));
                return;
            }
        };
        let pending = PendingRun {
            key: run_key_for_saved(&saved.id),
            name: saved.name.clone(),
            command,
            cwd: saved.cwd.clone(),
        };
        self.save_then_run(id, pending, window, cx);
    }

    /// Saves the buffer through the same path as Cmd+S and launches `pending` only if saving succeeds
    /// without prompting the user.
    fn save_then_run(&mut self, id: u64, pending: PendingRun, window: &mut Window, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffer(id) else { return };
        if buffer.editor.is_none() || buffer.bar.is_some() {
            return;
        }
        buffer.run_when_saved = Some(pending);
        self.save(id, false, window, cx);
    }

    pub(super) fn launch_run(&mut self, folder: &str, pending: PendingRun, cx: &mut Context<Self>) {
        if let Some(terminals) = &self.terminals {
            let req = RunRequest { command: pending.command, cwd: pending.cwd };
            terminals.update(cx, |terminals, cx| {
                terminals.run(folder, pending.key, pending.name, req, cx);
            });
        }
    }

    fn stop_run(&mut self, folder: &str, key: &str, cx: &mut Context<Self>) {
        if let Some(terminals) = &self.terminals {
            terminals.update(cx, |terminals, cx| {
                terminals.stop_run(folder, key, cx);
            });
        }
    }

    fn open_add_run_dialog_for(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((folder, prefill)) = self
            .buffers
            .iter()
            .find(|b| b.id == id)
            .map(|b| (b.folder.clone(), self.buffer_default_command(b, cx)))
        else {
            return;
        };
        let work = self.code.read(cx).work.clone();
        run_dialog::open_add(folder, work, prefill, window, cx);
    }

    fn open_manage_run_dialog_for(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((folder, prefill)) = self
            .buffers
            .iter()
            .find(|b| b.id == id)
            .map(|b| (b.folder.clone(), self.buffer_default_command(b, cx)))
        else {
            return;
        };
        let work = self.code.read(cx).work.clone();
        run_dialog::open_manage(folder, work, prefill, window, cx);
    }

    pub fn open_manage_run_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.front_buffer(cx) {
            let id = self.buffers[at].id;
            return self.open_manage_run_dialog_for(id, window, cx);
        }
        let Some(folder) = self.code.read(cx).folder().map(str::to_owned) else { return };
        let work = self.code.read(cx).work.clone();
        run_dialog::open_manage(folder, work, None, window, cx);
    }
}

fn go_prefix(rope: &Rope) -> String {
    let mut out = String::new();
    for chunk in rope.chunks() {
        out.push_str(chunk);
        if out.len() >= GO_PREFIX_BYTES {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        code::tests::{TempFolder, code_on},
        run_commands::{FolderCommands, SavedCommand},
        terminals::{Status, Terminals, tests::FakeTerm},
    };
    use gpui_component::Root;
    use std::prelude::v1::test;

    struct RunHarness<'a> {
        view: Entity<CodeView>,
        code: Entity<Code>,
        terminals: Entity<Terminals>,
        fake: Rc<FakeTerm>,
        cx: &'a mut VisualTestContext,
    }

    fn mount<'a>(folder: &TempFolder, cx: &'a mut TestAppContext) -> RunHarness<'a> {
        cx.update(gpui_component::init);
        cx.update(bind_keys);
        cx.update(|cx| Prefs::set(run_commands::PREF_KEY, serde_json::Value::Null, cx));
        let code = code_on(folder, cx);
        let fake = Rc::new(FakeTerm::default());
        let api = fake.clone();
        let terminals = cx.new(|_| {
            let mut t = Terminals::default();
            t.use_api(api);
            t
        });
        let mut view = None;
        let terms_for_view = terminals.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let shown = cx.new(|cx| CodeView::with_terminals(code.clone(), terms_for_view, window, cx));
            view = Some(shown.clone());
            Root::new(shown, window, cx)
        });
        cx.run_until_parked();
        RunHarness { view: view.unwrap(), code, terminals, fake, cx }
    }

    impl RunHarness<'_> {
        fn open(&mut self, doc: Doc) {
            self.code.update(self.cx, |code, cx| code.open(doc, None, cx));
            self.view.update_in(self.cx, |view, window, cx| view.focus(window, cx));
            self.cx.run_until_parked();
        }

        fn click(&mut self, name: &'static str) {
            let bounds = self.cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not drawn"));
            self.cx.simulate_click(bounds.center(), Modifiers::default());
            self.cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn run_control_visibility_follows_doc_kind_and_saved_commands(cx: &mut TestAppContext) {
        let folder = TempFolder::new(
            "run-visibility",
            &[("main.py", "print(1)\n"), ("notes.txt", "hello\n")],
        );
        folder.git(&["init"]);
        folder.git(&["add", "."]);
        folder.git(&["commit", "-m", "init"]);
        folder.write("main.py", "print(2)\n");

        let mut h = mount(&folder, cx);

        // Text file with default command shows split control (play + menu).
        h.open(Doc::file("main.py"));
        assert!(h.cx.debug_bounds("code-run").is_some());
        assert!(h.cx.debug_bounds("code-run-menu").is_some());
        assert!(h.cx.debug_bounds("code-run-stop").is_none());

        // Plain text file with no default and no saved commands shows muted play only (no chevron).
        h.open(Doc::file("notes.txt"));
        assert!(h.cx.debug_bounds("code-run").is_some());
        assert!(h.cx.debug_bounds("code-run-menu").is_none());

        // Diff and commit tabs never show run controls.
        h.open(Doc::diff("main.py", false));
        assert!(h.cx.debug_bounds("code-run").is_none());
        assert!(h.cx.debug_bounds("code-run-menu").is_none());

        h.open(Doc::commit("main.py", "HEAD", None));
        assert!(h.cx.debug_bounds("code-run").is_none());
        assert!(h.cx.debug_bounds("code-run-menu").is_none());

        h.open(Doc::extension("theme-nord"));
        assert!(h.cx.debug_bounds("code-run").is_none());
        assert!(h.cx.debug_bounds("code-run-menu").is_none());
    }

    #[gpui::test]
    fn menu_selection_persists_per_folder_and_runs_selected_entry(cx: &mut TestAppContext) {
        let folder_a = TempFolder::new("run-menu-a", &[("main.py", "print(1)\n")]);
        let folder_b = TempFolder::new("run-menu-b", &[("app.js", "console.log(1)\n")]);
        let (path_a, path_b) = (folder_a.path().to_owned(), folder_b.path().to_owned());
        let mut h = mount(&folder_a, cx);
        h.cx.update(|_, cx| {
            run_commands::save_folder(
                &path_a,
                &FolderCommands {
                    commands: vec![SavedCommand {
                        id: "s1".into(),
                        name: "Custom A".into(),
                        command: "python3 {file}".into(),
                        cwd: String::new(),
                    }],
                    selected: None,
                },
                cx,
            );
            run_commands::save_folder(
                &path_b,
                &FolderCommands {
                    commands: vec![SavedCommand {
                        id: "b1".into(),
                        name: "Custom B".into(),
                        command: "node {file}".into(),
                        cwd: String::new(),
                    }],
                    selected: None,
                },
                cx,
            );
        });
        h.open(Doc::file("main.py"));

        // Selecting a saved command for folder_a persists it for folder_a only and runs it.
        h.cx.update(|_, cx| run_commands::select_folder(&path_a, Some("s1".into()), cx));
        assert_eq!(h.cx.read(|cx| run_commands::load_folder(&path_a, cx).selected), Some("s1".into()));
        assert_eq!(h.cx.read(|cx| run_commands::load_folder(&path_b, cx).selected), None);

        h.click("code-run");
        let tabs = h.terminals.read_with(h.cx, |t, _| t.tabs(&path_a).to_vec());
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].read_with(h.cx, |t, _| t.label()), "Custom A");
    }

    #[gpui::test]
    fn run_saves_unsaved_edits_first_and_skips_run_when_save_conflicts(cx: &mut TestAppContext) {
        let folder = TempFolder::new("run-save-first", &[("main.py", "print(1)\n")]);
        let mut h = mount(&folder, cx);
        h.open(Doc::file("main.py"));

        // Edit the file without saving, then trigger Ctrl+F5.
        h.cx.simulate_input("# edited\n");
        h.cx.run_until_parked();
        assert!(h.code.read_with(h.cx, |code, _| code.docs()[0].dirty));

        h.cx.simulate_keystrokes("ctrl-f5");
        h.cx.run_until_parked();

        // File was saved to disk AND a run tab was created.
        assert_eq!(folder.read("main.py"), "# edited\nprint(1)\n");
        assert!(!h.code.read_with(h.cx, |code, _| code.docs()[0].dirty));
        let tabs = h.terminals.read_with(h.cx, |t, _| t.tabs(folder.path()).to_vec());
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].read_with(h.cx, |t, _| t.label()), "main.py");

        // Now create an external modification conflict while dirty: saving conflicts, so run MUST NOT happen.
        h.cx.simulate_input("# local\n");
        h.cx.run_until_parked();
        folder.write("main.py", "# changed on disk\n");
        let before_count = h.fake.calls.borrow().len();
        h.click("code-run");

        // Conflict bar appeared, and no new terminal was opened.
        assert!(h.cx.debug_bounds("code-overwrite").is_some(), "conflict bar shown");
        assert_eq!(h.fake.calls.borrow().len(), before_count);
    }

    #[gpui::test]
    fn stop_button_tracks_running_selected_command_and_stops_it(cx: &mut TestAppContext) {
        let folder = TempFolder::new("run-stop-btn", &[("main.py", "print(1)\n")]);
        let path = folder.path().to_owned();
        let mut h = mount(&folder, cx);
        h.cx.update(|_, cx| {
            run_commands::save_folder(
                &path,
                &FolderCommands {
                    commands: vec![SavedCommand {
                        id: "s1".into(),
                        name: "Dev".into(),
                        command: "python3 {file}".into(),
                        cwd: String::new(),
                    }],
                    selected: Some("s1".into()),
                },
                cx,
            );
        });
        h.open(Doc::file("main.py"));
        h.click("code-run");

        let tab = h.terminals.read_with(h.cx, |t, _| t.tabs(&path)[0].clone());
        tab.update(h.cx, |tab, cx| tab.resize(80, 24, cx));
        h.fake.opens.borrow()[0].give(Ok(()));
        h.cx.run_until_parked();

        // While running, the stop button is drawn; clicking it stops the run and hides the stop button.
        assert!(h.cx.debug_bounds("code-run-stop").is_some());
        h.click("code-run-stop");
        assert_eq!(tab.read_with(h.cx, |t, _| t.status), Status::Ended);
        assert!(h.cx.debug_bounds("code-run-stop").is_none());
        assert!(h.fake.calls.borrow().iter().any(|c| c.starts_with("close ")));
    }
}
