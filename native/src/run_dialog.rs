//! Dialogs for adding, editing, and managing per-folder saved run commands (`Prefs` key `runCommands`).
//!
//! In manage mode, edits and deletions happen in a working copy until "저장" is pressed, so
//! deleting asks nothing and is undone by canceling the dialog.

use baton_bridge::Work;
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogId,
    input::{Input, InputEvent, InputState},
};
use gpui_kit_assets::IconName;

use crate::{
    run_commands::{
        self, DraftErrors, FolderCommands, MAX_COMMANDS_PER_FOLDER, RunCommand, SavedCommand, next_command_id,
        validate_draft, validate_rel_cwd,
    },
    theme::{MONO_FONT, text, tokens},
};

const PLACEHOLDER_NOTE: &str =
    "{file}(작업 디렉터리 기준 파일 경로)과 {name}(확장자 없는 파일 이름)을 쓸 수 있어요. 자동으로 따옴표가 붙어요.";

/// Opens the dialog directly on the add form, prefilled with `prefill` if available.
pub fn open_add(folder: String, work: Work, prefill: Option<RunCommand>, window: &mut Window, cx: &mut App) {
    open(folder, work, prefill, true, window, cx);
}

/// Opens the dialog on the list of saved commands for `folder`.
pub fn open_manage(folder: String, work: Work, prefill: Option<RunCommand>, window: &mut Window, cx: &mut App) {
    open(folder, work, prefill, false, window, cx);
}

fn open(
    folder: String,
    work: Work,
    prefill: Option<RunCommand>,
    add_only: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let view = cx.new(|cx| RunDialog::new(folder, work, prefill, add_only, window, cx));
    let shown = view.clone();
    let title = if add_only { "실행 명령 추가" } else { "실행 명령 관리" };
    let dialog = window.open_dialog(cx, move |dialog, _, _| {
        let confirmed = shown.clone();
        dialog
            .w(px(520.))
            .title(title)
            .child(shown.clone())
            .on_ok(move |_, window, cx| {
                confirmed.update(cx, |view, cx| view.on_enter(window, cx));
                false
            })
    });
    view.update(cx, |view, _| view.dialog = Some(dialog));
}

struct Form {
    /// Id of the command being edited, or `None` when adding a new one.
    editing: Option<String>,
    name: Entity<InputState>,
    command: Entity<InputState>,
    cwd: Entity<InputState>,
    errors: DraftErrors,
    validating: bool,
    validate_task: Task<()>,
    _changes: [Subscription; 3],
}

impl Form {
    fn new(
        editing: Option<String>,
        initial: (String, String, String),
        window: &mut Window,
        cx: &mut Context<RunDialog>,
    ) -> Self {
        let mut field = |hint: &'static str, value: String, clear: fn(&mut DraftErrors)| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(value));
            let sub = cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change)
                    && let View::Form(form) = &mut this.view
                {
                    clear(&mut form.errors);
                    form.errors.general = None;
                    cx.notify();
                }
            });
            (input, sub)
        };
        let (name, sub_name) = field("예: 서버 실행", initial.0, |e| e.name = None);
        let (command, sub_cmd) = field("예: cargo run", initial.1, |e| e.command = None);
        let (cwd, sub_cwd) = field("비워 두면 폴더 루트", initial.2, |e| e.cwd = None);
        let focused = name.clone();
        window.defer(cx, move |window, cx| {
            focused.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        });
        Self {
            editing,
            name,
            command,
            cwd,
            errors: DraftErrors::default(),
            validating: false,
            validate_task: Task::ready(()),
            _changes: [sub_name, sub_cmd, sub_cwd],
        }
    }

    fn is_composing(&self, cx: &App) -> bool {
        self.name.read(cx).is_composing() || self.command.read(cx).is_composing() || self.cwd.read(cx).is_composing()
    }
}

enum View {
    List,
    Form(Box<Form>),
}

pub struct RunDialog {
    folder: String,
    work: Work,
    prefill: Option<RunCommand>,
    add_only: bool,
    draft: FolderCommands,
    view: View,
    focus: FocusHandle,
    dialog: Option<DialogId>,
}

impl RunDialog {
    fn new(
        folder: String,
        work: Work,
        prefill: Option<RunCommand>,
        add_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft = run_commands::load_folder(&folder, cx);
        let focus = cx.focus_handle();
        let view = if add_only {
            let initial = prefill
                .as_ref()
                .map(|c| (c.name.clone(), c.command.clone(), c.cwd.clone()))
                .unwrap_or_default();
            View::Form(Box::new(Form::new(None, initial, window, cx)))
        } else {
            focus.focus(window, cx);
            View::List
        };
        Self { folder, work, prefill, add_only, draft, view, focus, dialog: None }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        } else {
            window.close_dialog(cx);
        }
    }

    fn on_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.view {
            View::Form(form) => {
                if !form.is_composing(cx) {
                    self.submit_form(window, cx);
                }
            }
            View::List => self.save_manage(window, cx),
        }
    }

    fn open_form(&mut self, editing: Option<&SavedCommand>, window: &mut Window, cx: &mut Context<Self>) {
        let initial = match editing {
            Some(cmd) => (cmd.name.clone(), cmd.command.clone(), cmd.cwd.clone()),
            None => self
                .prefill
                .as_ref()
                .map(|c| (c.name.clone(), c.command.clone(), c.cwd.clone()))
                .unwrap_or_default(),
        };
        self.view = View::Form(Box::new(Form::new(editing.map(|c| c.id.clone()), initial, window, cx)));
        cx.notify();
    }

    fn back_to_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.add_only {
            return self.close(window, cx);
        }
        self.view = View::List;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn delete_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.draft.commands.len() {
            self.draft.commands.remove(index);
            self.draft.normalize_selected();
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let existing_count = self.draft.commands.len();
        let View::Form(form) = &mut self.view else { return };
        if form.validating {
            return;
        }
        let name = form.name.read(cx).value().trim().to_owned();
        let command = form.command.read(cx).value().trim().to_owned();
        let raw_cwd = form.cwd.read(cx).value().to_string();
        let is_new = form.editing.is_none();
        let errors = validate_draft(&name, &command, &raw_cwd, existing_count, is_new);
        if errors.any() {
            form.errors = errors;
            cx.notify();
            return;
        }
        let cwd = validate_rel_cwd(&raw_cwd).unwrap_or_default();
        let editing = form.editing.clone();
        form.errors = DraftErrors::default();
        form.validating = true;
        let check = self.work.validate_dir(&self.folder, &cwd);
        form.validate_task = cx.spawn_in(window, async move |this, cx| {
            let checked = check.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let View::Form(form) = &mut this.view else { return };
                form.validating = false;
                if let Err(err) = checked {
                    form.errors.cwd = Some(err.message);
                    cx.notify();
                    return;
                }
                this.apply_form(editing, name, command, cwd, window, cx);
            });
        });
        cx.notify();
    }

    fn apply_form(
        &mut self,
        editing: Option<String>,
        name: String,
        command: String,
        cwd: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.add_only {
            let mut latest = run_commands::load_folder(&self.folder, cx);
            if latest.commands.len() >= MAX_COMMANDS_PER_FOLDER {
                if let View::Form(form) = &mut self.view {
                    form.errors.general = Some("폴더당 실행 명령은 최대 50개까지 저장할 수 있어요.");
                }
                cx.notify();
                return;
            }
            let id = next_command_id(&latest.commands);
            latest.commands.push(SavedCommand { id: id.clone(), name, command, cwd });
            latest.selected = Some(id);
            run_commands::save_folder(&self.folder, &latest, cx);
            self.close(window, cx);
            return;
        }
        match editing.and_then(|id| self.draft.commands.iter_mut().find(|c| c.id == id)) {
            Some(existing) => {
                existing.name = name;
                existing.command = command;
                existing.cwd = cwd;
            }
            None => {
                if self.draft.commands.len() >= MAX_COMMANDS_PER_FOLDER {
                    if let View::Form(form) = &mut self.view {
                        form.errors.general = Some("폴더당 실행 명령은 최대 50개까지 저장할 수 있어요.");
                    }
                    cx.notify();
                    return;
                }
                let id = next_command_id(&self.draft.commands);
                self.draft.commands.push(SavedCommand { id, name, command, cwd });
            }
        }
        self.view = View::List;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn save_manage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.normalize_selected();
        run_commands::save_folder(&self.folder, &self.draft, cx);
        self.close(window, cx);
    }

    fn render_form(&self, form: &Form, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let field = |label: &'static str, body: AnyElement, error: Option<&str>, selector: &'static str| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().text_size(text(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(label))
                .child(body)
                .children(error.map(|msg| {
                    div()
                        .debug_selector(move || selector.into())
                        .text_size(text(11.5))
                        .text_color(t.danger)
                        .child(msg.to_owned())
                }))
        };

        let name_input = Input::new(&form.name).small().aria_label("이름").into_any_element();
        let cmd_body = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(Input::new(&form.command).small().font_family(MONO_FONT).aria_label("명령"))
            .child(div().text_size(text(11.5)).text_color(t.muted).child(PLACEHOLDER_NOTE))
            .into_any_element();
        let cwd_input =
            Input::new(&form.cwd).small().font_family(MONO_FONT).aria_label("작업 디렉터리").into_any_element();

        let confirm_label = if form.validating {
            "확인 중…"
        } else if self.add_only {
            "추가"
        } else if form.editing.is_some() {
            "적용"
        } else {
            "목록에 추가"
        };
        let cancel_label = if self.add_only { "취소" } else { "목록으로" };

        div()
            .debug_selector(|| "run-dialog-form".into())
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(field("이름", name_input, form.errors.name, "run-error-name"))
            .child(field("명령", cmd_body, form.errors.command, "run-error-command"))
            .child(field("작업 디렉터리", cwd_input, form.errors.cwd.as_deref(), "run-error-cwd"))
            .children(form.errors.general.map(|msg| {
                div()
                    .debug_selector(|| "run-error-general".into())
                    .text_size(text(12.))
                    .text_color(t.danger)
                    .child(msg)
            }))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("run-form-cancel")
                            .debug_selector(|| "run-form-cancel".into())
                            .small()
                            .label(cancel_label)
                            .disabled(form.validating)
                            .on_click(cx.listener(|this, _, window, cx| this.back_to_list(window, cx))),
                    )
                    .child(
                        Button::new("run-form-submit")
                            .debug_selector(|| "run-form-submit".into())
                            .primary()
                            .small()
                            .label(confirm_label)
                            .loading(form.validating)
                            .disabled(form.validating)
                            .on_click(cx.listener(|this, _, window, cx| this.submit_form(window, cx))),
                    ),
            )
    }

    fn render_list(&self, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let full = self.draft.commands.len() >= MAX_COMMANDS_PER_FOLDER;
        let rows: AnyElement = if self.draft.commands.is_empty() {
            div()
                .py(px(24.))
                .text_center()
                .text_size(text(12.5))
                .text_color(t.muted)
                .child("저장된 실행 명령이 없어요.")
                .into_any_element()
        } else {
            let items = self.draft.commands.iter().enumerate().map(|(at, cmd)| {
                let edit_cmd = cmd.clone();
                let name = cmd.name.clone();
                let subtitle = if cmd.cwd.is_empty() {
                    cmd.command.clone()
                } else {
                    format!("{}  ·  {}", cmd.command, cmd.cwd)
                };
                div()
                    .id(("run-item", at))
                    .debug_selector(move || format!("run-item-{at}"))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.surface)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().text_size(text(13.)).font_weight(FontWeight::MEDIUM).truncate().child(name.clone()))
                            .child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_size(text(11.5))
                                    .text_color(t.muted)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        Button::new(("run-edit", at))
                            .debug_selector(move || format!("run-edit-{at}"))
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Pencil))
                            .tooltip("편집")
                            .accessibility_label(format!("{name} 편집"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_form(Some(&edit_cmd), window, cx);
                            })),
                    )
                    .child(
                        Button::new(("run-delete", at))
                            .debug_selector(move || format!("run-delete-{at}"))
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Trash))
                            .tooltip("삭제")
                            .accessibility_label(format!("{name} 삭제"))
                            .on_click(cx.listener(move |this, _, window, cx| this.delete_at(at, window, cx))),
                    )
            });
            div()
                .id("run-list-scroll")
                .flex()
                .flex_col()
                .gap(px(6.))
                .max_h(px(300.))
                .overflow_y_scroll()
                .children(items)
                .into_any_element()
        };

        div()
            .debug_selector(|| "run-dialog-list".into())
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(text(12.))
                            .text_color(t.muted)
                            .child("이 기기에만 저장되며 프로젝트 폴더에는 기록되지 않아요."),
                    )
                    .child(
                        Button::new("run-list-add")
                            .debug_selector(|| "run-list-add".into())
                            .small()
                            .icon(Icon::new(IconName::Plus))
                            .label("명령 추가")
                            .disabled(full)
                            .on_click(cx.listener(|this, _, window, cx| this.open_form(None, window, cx))),
                    ),
            )
            .child(rows)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("run-manage-cancel")
                            .debug_selector(|| "run-manage-cancel".into())
                            .small()
                            .label("취소")
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .child(
                        Button::new("run-manage-save")
                            .debug_selector(|| "run-manage-save".into())
                            .primary()
                            .small()
                            .label("저장")
                            .on_click(cx.listener(|this, _, window, cx| this.save_manage(window, cx))),
                    ),
            )
    }
}

impl Render for RunDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.view {
            View::Form(form) => self.render_form(form, cx),
            View::List => self.render_list(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{code::tests::TempFolder, dialog_keys, prefs::Prefs};
    use gpui_component::Root;
    use std::{prelude::v1::test, time::Duration};

    fn mount(cx: &mut TestAppContext) -> &mut VisualTestContext {
        cx.update(gpui_component::init);
        cx.update(dialog_keys::install);
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx
    }

    fn settle(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    fn click(name: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not drawn"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        settle(cx);
    }

    #[gpui::test]
    fn add_dialog_prefills_validates_cwd_and_saves_to_prefs(cx: &mut TestAppContext) {
        let folder = TempFolder::new("run-dialog-add", &[("sub/main.py", "print(1)")]);
        let path = folder.path().to_owned();
        let cx = mount(cx);
        let prefill = Some(RunCommand { name: "main.py".into(), command: "python3 'sub/main.py'".into(), cwd: String::new() });

        cx.update(|window, cx| open_add(path.clone(), Work::inline(), prefill, window, cx));
        settle(cx);
        assert!(cx.debug_bounds("run-dialog-form").is_some());

        // Submitting prefilled form saves to Prefs and selects the new command.
        click("run-form-submit", cx);
        assert!(cx.update(|window, cx| !window.has_active_dialog(cx)));
        let saved = cx.read(|cx| run_commands::load_folder(&path, cx));
        assert_eq!(saved.commands.len(), 1);
        assert_eq!(saved.commands[0].name, "main.py");
        assert_eq!(saved.commands[0].command, "python3 'sub/main.py'");
        assert_eq!(saved.selected.as_deref(), Some(saved.commands[0].id.as_str()));

        // Empty fields show inline validation errors and keep the dialog open.
        cx.update(|window, cx| open_add(path.clone(), Work::inline(), None, window, cx));
        settle(cx);
        click("run-form-submit", cx);
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(cx.debug_bounds("run-error-name").is_some());
        assert!(cx.debug_bounds("run-error-command").is_some());

        // Nonexistent or escaping cwd shows cwd error and keeps dialog open.
        click("run-form-cancel", cx);
        cx.update(|window, cx| {
            open_add(
                path.clone(),
                Work::inline(),
                Some(RunCommand { name: "Bad".into(), command: "echo 1".into(), cwd: "missing-dir".into() }),
                window,
                cx,
            );
        });
        settle(cx);
        click("run-form-submit", cx);
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(cx.debug_bounds("run-error-cwd").is_some());
    }

    #[gpui::test]
    fn manage_dialog_delete_is_undoable_by_cancel_and_persists_on_save(cx: &mut TestAppContext) {
        let folder = TempFolder::new("run-dialog-manage", &[]);
        let path = folder.path().to_owned();
        let cx = mount(cx);
        cx.update(|_, cx| {
            Prefs::set(run_commands::PREF_KEY, serde_json::Value::Null, cx);
            run_commands::save_folder(
                &path,
                &FolderCommands {
                    commands: vec![
                        SavedCommand { id: "c1".into(), name: "One".into(), command: "echo 1".into(), cwd: String::new() },
                        SavedCommand { id: "c2".into(), name: "Two".into(), command: "echo 2".into(), cwd: String::new() },
                    ],
                    selected: Some("c1".into()),
                },
                cx,
            );
        });

        // Deleting then canceling leaves Prefs untouched.
        cx.update(|window, cx| open_manage(path.clone(), Work::inline(), None, window, cx));
        settle(cx);
        click("run-delete-0", cx);
        assert!(cx.debug_bounds("run-item-1").is_none());
        click("run-manage-cancel", cx);
        assert_eq!(cx.read(|cx| run_commands::load_folder(&path, cx).commands.len()), 2);

        // Deleting then saving updates Prefs and clears dangling selection.
        cx.update(|window, cx| open_manage(path.clone(), Work::inline(), None, window, cx));
        settle(cx);
        click("run-delete-0", cx);
        click("run-manage-save", cx);
        let saved = cx.read(|cx| run_commands::load_folder(&path, cx));
        assert_eq!(saved.commands.len(), 1);
        assert_eq!(saved.commands[0].id, "c2");
        assert_eq!(saved.selected, None);
    }
}
