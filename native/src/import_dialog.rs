//! The dialog that copies the shipping app's chats, accounts and teams into this app.

use std::{collections::HashSet, path::PathBuf};

use baton_bridge::{FolderPreview, Imported, Preview};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::DialogId,
    notification::Notification,
    spinner::Spinner,
};

use crate::{
    edition,
    shell_frame::Frame,
    shell_menu::tip,
    shell_tabs::base_name,
    theme::{Tokens, text, tokens},
    toast,
};

actions!(baton_import, [OpenImport]);

const TITLE: &str = "기존 Baton에서 가져오기";
const EXPLANATION: &str = if edition::SHIPPING {
    // This app took the old one's place: there is no second app to go on in.
    "원본은 그대로 두고 복사해요."
} else {
    "원본은 그대로 두고 복사해요. 가져온 대화를 두 앱에서 동시에 이어 가면 내용이 섞일 수 있으니 한쪽에서만 이어 가 주세요."
};
const LEFT_OUT: &str = "두 앱에서 모두 이어 쓴 대화는 가져오지 않아요.";
const NOTHING: &str = "가져올 새 대화가 없어요.";
const ROW_HEIGHT: Pixels = px(32.);

enum Stage {
    /// Looking for chats.
    Searching,
    NoSource,
    Choosing,
    Copying,
    Done(Imported),
    Failed(String),
}

struct ImportDialog {
    frame: Entity<Frame>,
    stage: Stage,
    found: Preview,
    /// Folders the user doesn't want, also ones a later search may not find.
    unchecked: HashSet<String>,
    /// Folders the user added.
    also: Vec<String>,
    /// About the folder added last.
    note: Option<SharedString>,
    /// Has the keys unless a control does, which may disappear with its stage.
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// `None` once it is closed.
    dialog: Option<DialogId>,
    /// Replacing it, or closing the dialog, drops the result.
    search: Option<Task<()>>,
}

/// The dialog that is open, or whose import is still running.
struct Current(WeakEntity<ImportDialog>);

impl Global for Current {}

/// Opens the dialog, unless a dialog is open already. An import that is under way is shown again.
pub fn open(frame: &Entity<Frame>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let running = cx.try_global::<Current>().and_then(|current| current.0.upgrade());
    let view = match running.filter(|view| matches!(view.read(cx).stage, Stage::Copying)) {
        Some(view) => view,
        None => {
            let view = cx.new(|cx| ImportDialog::new(frame.clone(), cx));
            cx.set_global(Current(view.downgrade()));
            view.update(cx, |view, cx| view.find(window, cx));
            view
        }
    };
    let shown = view.clone();
    let dialog = window.open_dialog(cx, move |dialog, _, _| {
        let (confirmed, closed) = (shown.clone(), shown.clone());
        dialog
            .w(px(560.))
            .title(TITLE)
            .child(shown.clone())
            .on_ok(move |_, window, cx| {
                confirmed.update(cx, |view, cx| view.confirm(window, cx));
                false
            })
            .on_close(move |_, _, cx| closed.update(cx, |view, _| view.closed()))
    });
    view.update(cx, |view, cx| {
        view.dialog = Some(dialog);
        view.focus.focus(window, cx);
    });
}

fn can_choose(folder: &FolderPreview) -> bool {
    folder.new + folder.updated > 0
}

/// "새 대화 12개 · 업데이트 3개"
fn counts(folder: &FolderPreview) -> String {
    let parts = [("새 대화", folder.new), ("업데이트", folder.updated), ("제외", folder.diverged)];
    let parts = parts.iter().filter(|(_, n)| *n > 0).map(|(name, n)| format!("{name} {n}개"));
    parts.collect::<Vec<_>>().join(" · ")
}

/// "계정 2개, 팀 1개", if there are any.
fn extras(accounts: usize, teams: usize) -> Option<String> {
    let parts = [("계정", accounts), ("팀", teams)].into_iter().filter(|(_, n)| *n > 0);
    let parts: Vec<_> = parts.map(|(name, n)| format!("{name} {n}개")).collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// What was imported, and what else there is to say about it.
pub fn outcome(done: &Imported) -> (String, Vec<String>) {
    let chats: usize = done.folders.iter().map(|f| f.new + f.updated).sum();
    let left_out: usize = done.folders.iter().map(|f| f.diverged).sum();
    let extras = extras(done.accounts, done.teams);
    let mut more = Vec::new();
    let title = match (chats, extras) {
        (0, None) => "가져온 대화가 없어요.".into(),
        (0, Some(extras)) => format!("{extras}를 가져왔어요."),
        (n, extras) => {
            more.extend(extras.map(|extras| format!("{extras}도 함께 가져왔어요.")));
            format!("대화 {n}개를 가져왔어요.")
        }
    };
    if left_out > 0 {
        more.push(format!("대화 {left_out}개는 두 앱에서 모두 이어 썼거나 지금 열려 있어서 건너뛰었어요."));
    }
    (title, more)
}

impl ImportDialog {
    fn new(frame: Entity<Frame>, cx: &mut Context<Self>) -> Self {
        Self {
            frame,
            stage: Stage::Searching,
            found: Preview::default(),
            unchecked: HashSet::new(),
            also: Vec::new(),
            note: None,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            dialog: None,
            search: None,
        }
    }

    fn closed(&mut self) {
        self.dialog = None;
        self.search = None;
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
        self.closed();
    }

    fn enter(&mut self, stage: Stage, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = stage;
        // The focused button may be gone now, and with it Enter and Escape.
        if self.dialog.is_some() {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter(Stage::Searching, window, cx);
        let store = self.frame.read(cx).store.clone();
        let reply = store.read(cx).import_preview(&self.also);
        self.search = Some(cx.spawn_in(window, async move |this, cx| {
            let result = reply.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let stage = match result {
                    Ok(Some(mut found)) => {
                        // Imported before, and nothing new since.
                        found.folders.retain(|folder| can_choose(folder) || folder.diverged > 0);
                        this.found = found;
                        Stage::Choosing
                    }
                    Ok(None) => Stage::NoSource,
                    Err(error) => Stage::Failed(error),
                };
                this.enter(stage, window, cx);
            });
        }));
    }

    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("폴더 추가".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(paths)) => paths.and_then(|paths| paths.into_iter().next()),
                Ok(Err(error)) => {
                    let message = format!("폴더 선택 창을 열 수 없어요: {error}");
                    let _ = cx.update(|window, cx| toast::push(window, Notification::error(message), cx));
                    return;
                }
                Err(_) => return,
            };
            let Some(path) = path else { return };
            let _ = this.update_in(cx, |this, window, cx| this.add_folder(path, window, cx));
        })
        .detach();
    }

    /// Searches again with this folder. The choices stay as they are.
    fn add_folder(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_none() || !matches!(self.stage, Stage::Choosing) {
            return;
        }
        let Ok(path) = path.into_os_string().into_string() else {
            self.note = Some("폴더 이름에 읽을 수 없는 글자가 있어서 추가할 수 없어요.".into());
            return cx.notify();
        };
        self.unchecked.remove(&path);
        self.note = None;
        if !self.also.contains(&path) {
            self.also.push(path);
        }
        self.find(window, cx);
    }

    /// The folder added last, if the search found nothing in it.
    fn empty_folder(&self) -> Option<String> {
        let path = self.also.last()?;
        let found = self.found.folders.iter().any(|folder| &folder.path == path);
        (!found).then(|| format!("‘{}’ 폴더에는 가져올 대화가 없어요.", base_name(path)))
    }

    fn is_checked(&self, folder: &FolderPreview) -> bool {
        can_choose(folder) && !self.unchecked.contains(&folder.path)
    }

    fn chosen(&self) -> Vec<String> {
        self.found.folders.iter().filter(|f| self.is_checked(f)).map(|f| f.path.clone()).collect()
    }

    fn can_import(&self) -> bool {
        self.found.accounts + self.found.teams > 0 || self.found.folders.iter().any(|f| self.is_checked(f))
    }

    fn check(&mut self, path: &str, checked: bool, cx: &mut Context<Self>) {
        if checked {
            self.unchecked.remove(path);
        } else {
            self.unchecked.insert(path.to_owned());
        }
        cx.notify();
    }

    fn check_all(&mut self, checked: bool, cx: &mut Context<Self>) {
        for folder in &self.found.folders {
            if checked {
                self.unchecked.remove(&folder.path);
            } else {
                self.unchecked.insert(folder.path.clone());
            }
        }
        cx.notify();
    }

    /// Enter, or a click on the main button.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.stage {
            Stage::Searching | Stage::Copying => {}
            Stage::Choosing if self.can_import() => self.import(window, cx),
            Stage::Choosing => {}
            Stage::Failed(_) => self.find(window, cx),
            Stage::NoSource | Stage::Done(_) => self.close(window, cx),
        }
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folders = self.chosen();
        let frame = self.frame.read(cx);
        let shown = frame.tabs.open_keys().cloned().collect();
        let work = frame.store.clone().update(cx, |store, cx| store.import_chats(folders, shown, cx));
        self.enter(Stage::Copying, window, cx);
        // Goes on without the dialog, which finds it again through this entity.
        let this = cx.entity();
        cx.spawn_in(window, async move |_, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.dialog.is_none() {
                    toast::push(
                        window,
                        match &result {
                            Ok(done) if done.failed.is_empty() => Notification::success(outcome(done).0),
                            Ok(done) => {
                                let failed = done.failed.len();
                                Notification::warning(format!("{} 가져오지 못한 항목이 {failed}개 있어요.", outcome(done).0))
                            }
                            Err(error) => Notification::error(error.clone()),
                        },
                        cx,
                    );
                }
                this.enter(result.map_or_else(Stage::Failed, Stage::Done), window, cx);
            });
        })
        .detach();
    }

    // ---- drawing ----

    fn row(&self, at: usize, locked: bool, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let folder = &self.found.folders[at];
        let (enabled, checked) = (can_choose(folder) && !locked, self.is_checked(folder));
        let name = base_name(&folder.path).to_owned();
        let (boxed, clicked) = (folder.path.clone(), folder.path.clone());
        let check = Checkbox::new(("import-folder", at))
            .debug_selector(move || format!("import-check-{at}"))
            .checked(checked)
            .disabled(!enabled)
            .accessibility_label(format!("{name}, {}", counts(folder)))
            .on_change(cx.listener(move |this, checked: &bool, _, cx| this.check(&boxed, *checked, cx)))
            // The key that moved the focus here comes up here.
            .on_key_up(cx.listener(move |this, event: &KeyUpEvent, _, _| {
                if event.keystroke.key == "tab" {
                    this.scroll.scroll_to_item(at);
                }
            }));
        let label = div()
            .id(("import-name", at))
            .debug_selector(move || format!("import-name-{at}"))
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .h_full()
            .when(enabled, |label| {
                label.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.check(&clicked, !checked, cx)))
            })
            .tooltip(tip(folder.path.clone()))
            .child(
                div()
                    .flex_none()
                    .max_w(px(200.))
                    .truncate()
                    .when(!can_choose(folder), |name| name.text_color(t.muted))
                    .child(name),
            )
            .child(div().flex_1().min_w_0().truncate().text_size(text(12.)).text_color(t.muted).child(folder.path.clone()));
        let counts = div()
            .id(("import-counts", at))
            .flex_none()
            .text_size(text(12.))
            .text_color(if can_choose(folder) { t.text_2 } else { t.muted })
            .when(folder.diverged > 0, |counts| counts.tooltip(tip(LEFT_OUT)))
            .child(counts(folder));
        div()
            .debug_selector(move || format!("import-row-{at}"))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(ROW_HEIGHT)
            .px(px(8.))
            .rounded(px(6.))
            .when(enabled, |row| row.hover(|style| style.bg(t.hover)))
            .child(check)
            .child(label)
            .child(counts)
    }

    fn choices(&self, height: Pixels, locked: bool, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let folders = &self.found.folders;
        let usable = folders.iter().filter(|folder| can_choose(folder)).count();
        let checked = folders.iter().filter(|folder| self.is_checked(folder)).count();
        let all = (folders.len() > 1 && usable > 0).then(|| {
            // In line with the boxes in the list, which has a border and padding.
            div().px(px(13.)).child(
                Checkbox::new("import-all")
                    .debug_selector(|| "import-all".into())
                    .label("모두 선택")
                    .checked(checked == usable)
                    .indeterminate(checked > 0 && checked < usable)
                    .disabled(locked)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| this.check_all(*checked, cx))),
            )
        });
        let rows: Vec<_> = (0..folders.len()).map(|at| self.row(at, locked, t, cx)).collect();
        let list = (!rows.is_empty()).then(|| {
            div()
                .id("import-folders")
                .flex()
                .flex_col()
                .max_h(height)
                .p(px(4.))
                .border_1()
                .border_color(t.border)
                .rounded(px(8.))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(rows)
        });
        let muted = |text: SharedString| div().text_color(t.muted).child(text);
        let extras = extras(self.found.accounts, self.found.teams);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(all)
            .children(list)
            .when(usable == 0, |column| {
                column.child(div().debug_selector(|| "import-nothing".into()).child(NOTHING))
            })
            .children(extras.map(|extras| muted(format!("{extras}도 함께 가져와요.").into())))
            .children(self.note.clone().or_else(|| self.empty_folder().map(Into::into)).map(muted))
    }

    fn result(&self, done: &Imported, t: &Tokens) -> Div {
        let (title, more) = outcome(done);
        let failed = (!done.failed.is_empty()).then(|| {
            let text = done.failed.join("\n");
            let copy = Button::new("import-copy")
                .debug_selector(|| "import-copy".into())
                .ghost()
                .small()
                .label("복사")
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())));
            let lines = done.failed.iter().map(|line| div().flex_none().child(line.clone()));
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_color(t.danger)
                        .child(format!("가져오지 못한 항목 {}개", done.failed.len()))
                        .child(copy),
                )
                .child(
                    div()
                        .id("import-failed")
                        .debug_selector(|| "import-failed".into())
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .max_h(px(96.))
                        .overflow_y_scroll()
                        .p(px(8.))
                        .rounded(px(8.))
                        .bg(t.code_bg)
                        .text_size(crate::theme::text(12.))
                        .children(lines),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().debug_selector(|| "import-done".into()).font_weight(FontWeight::SEMIBOLD).child(title))
            .children(more.into_iter().map(|line| div().text_color(t.muted).child(line)))
            .children(failed)
    }

    fn buttons(&self, cx: &mut Context<Self>) -> Div {
        let close = |label: &'static str, cx: &mut Context<Self>| {
            Button::new("import-close")
                .debug_selector(|| "import-close".into())
                .label(label)
                .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
        };
        let main = |label: &'static str, cx: &mut Context<Self>| {
            Button::new("import-main")
                .debug_selector(|| "import-main".into())
                .primary()
                .label(label)
                .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx)))
        };
        let row = div().flex().items_center().justify_end().gap(px(8.));
        match self.stage {
            Stage::Searching => row.child(close("취소", cx)),
            Stage::NoSource | Stage::Done(_) => row.child(main("닫기", cx)),
            Stage::Choosing => {
                let add = Button::new("import-add")
                    .debug_selector(|| "import-add".into())
                    .ghost()
                    .label("다른 폴더 추가…")
                    .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx)));
                let import = main("가져오기", cx).disabled(!self.can_import());
                row.child(add).child(div().flex_1()).child(close("취소", cx)).child(import)
            }
            Stage::Copying => row.child(close("닫기", cx)).child(main("가져오는 중…", cx).loading(true)),
            Stage::Failed(_) => row.child(close("닫기", cx)).child(main("다시 시도", cx)),
        }
    }
}

impl Render for ImportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // What the rest of the dialog takes is left out, down to a few rows in a low window. Half a
        // row shows that there are more.
        let height = (window.viewport_size().height - px(380.)).clamp(ROW_HEIGHT * 3.5, ROW_HEIGHT * 8.5);
        let explain = matches!(self.stage, Stage::Searching | Stage::Choosing | Stage::Copying);
        let body = match &self.stage {
            Stage::Searching => div()
                .debug_selector(|| "import-searching".into())
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(12.))
                .text_color(t.muted)
                .child(Spinner::new().small())
                .child("대화를 찾고 있어요…"),
            Stage::NoSource => {
                div().debug_selector(|| "import-no-source".into()).child("이 컴퓨터에서 기존 Baton을 찾지 못했어요.")
            }
            Stage::Choosing => self.choices(height, false, &t, cx),
            Stage::Copying => self.choices(height, true, &t, cx),
            Stage::Done(done) => self.result(done, &t),
            Stage::Failed(error) => {
                div().debug_selector(|| "import-error".into()).text_color(t.danger).child(error.clone())
            }
        };
        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .w_full()
            .gap(px(14.))
            .text_size(text(13.))
            .text_color(t.text)
            .when(explain, |view| view.child(div().text_color(t.muted).line_height(relative(1.5)).child(EXPLANATION)))
            .child(body)
            .child(self.buttons(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        shell_menu,
        shell_saved::Saved,
        store::tests::{FakeApi, counted, fake, open as open_store, put},
    };
    use gpui_component::Root;
    use serde_json::json;
    use std::{collections::BTreeMap, prelude::v1::test, rc::Rc};

    struct Opened {
        api: Rc<FakeApi>,
        frame: Entity<Frame>,
    }

    /// The dialog in a window of its own, with `tabs` open in the folder.
    fn show<'a>(source: bool, tabs: &[&str], cx: &'a mut TestAppContext) -> (Opened, &'a mut VisualTestContext) {
        cx.update(gpui_component::init);
        let api = fake();
        api.source.set(source);
        for tab in tabs {
            put(&api, tab, json!({ "importedAt": 1 }));
        }
        let store = open_store(&api, None, cx);
        let tabs = tabs.iter().map(|tab| format!("claude:{tab}")).collect();
        let saved = Saved { tabs: BTreeMap::from([(api.folder(), tabs)]), ..Saved::default() };
        let frame = cx.new(|cx| Frame::new(store, saved, None, cx));
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx.update(|_, cx| shell_menu::install(&frame, cx));
        cx.run_until_parked();
        cx.dispatch_action(OpenImport);
        cx.run_until_parked();
        (Opened { api, frame }, cx)
    }

    fn is_open(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
        cx.simulate_click(place, Modifiers::default());
        cx.run_until_parked();
    }

    fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
        cx.debug_bounds(selector).is_some()
    }

    impl Opened {
        fn find(&self, result: Result<Preview, String>, cx: &mut VisualTestContext) {
            self.api.previews.borrow().last().unwrap().1.give(result);
            cx.run_until_parked();
        }

        /// Gives the running import its result, once what it waits for is saved.
        fn finish(&self, result: Result<Imported, String>, cx: &mut VisualTestContext) {
            self.api.imports.borrow().last().unwrap().2.give(result);
            cx.run_until_parked();
        }

        fn folders(&self) -> Vec<String> {
            self.api.imports.borrow().last().unwrap().0.clone()
        }
    }

    fn found(folders: Vec<FolderPreview>) -> Result<Preview, String> {
        Ok(Preview { folders, accounts: 0, teams: 0 })
    }

    #[test]
    fn counts_and_results_are_told_in_words() {
        assert_eq!(counts(&counted("/a", 12, 3, 0)), "새 대화 12개 · 업데이트 3개");
        assert_eq!(counts(&counted("/a", 0, 0, 2)), "제외 2개");
        assert_eq!(extras(2, 1).as_deref(), Some("계정 2개, 팀 1개"));
        assert_eq!(extras(0, 0), None);

        let done = Imported { folders: vec![counted("/a", 12, 3, 0)], ..Imported::default() };
        assert_eq!(outcome(&done), ("대화 15개를 가져왔어요.".into(), vec![]));
        let done = Imported { folders: vec![counted("/a", 1, 0, 2)], accounts: 1, ..Imported::default() };
        let (title, more) = outcome(&done);
        assert_eq!(title, "대화 1개를 가져왔어요.");
        assert_eq!(more[0], "계정 1개도 함께 가져왔어요.");
        assert!(more[1].starts_with("대화 2개는"));
        assert_eq!(outcome(&Imported { teams: 2, ..Imported::default() }).0, "팀 2개를 가져왔어요.");
        assert_eq!(outcome(&Imported::default()).0, "가져온 대화가 없어요.");
    }

    #[gpui::test]
    fn folders_are_chosen_and_imported(cx: &mut TestAppContext) {
        let (app, cx) = show(true, &["tab", "second"], cx);
        assert!(drawn("import-searching", cx));
        assert_eq!(app.api.previews.borrow()[0].0, [app.api.folder()], "the open folder is known");
        let folders = vec![counted("/a", 2, 0, 0), counted("/b", 0, 1, 0), counted("/c", 0, 0, 1), counted("/d", 0, 0, 0)];
        app.find(found(folders), cx);
        assert!(drawn("import-row-2", cx) && !drawn("import-row-3", cx), "nothing to say about /d");

        // The name works like the box; a folder with nothing to import can't be chosen.
        click("import-name-0", cx);
        click("import-name-2", cx);
        click("import-main", cx);
        assert_eq!(app.folders(), ["/b"]);
        let mut open = app.api.imports.borrow()[0].1.clone();
        open.sort();
        assert_eq!(open, ["claude:second", "claude:tab"], "conversations with a tab");

        let done = Imported { folders: vec![counted("/b", 0, 1, 0)], failed: vec!["/b/x.json: 이유".into()], ..Imported::default() };
        app.finish(Ok(done), cx);
        assert!(drawn("import-done", cx) && drawn("import-failed", cx));
        click("import-copy", cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("/b/x.json: 이유"));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!is_open(cx), "enter closes the result");
    }

    #[gpui::test]
    fn choices_are_kept_when_a_folder_is_added(cx: &mut TestAppContext) {
        let (app, cx) = show(true, &[], cx);
        app.find(found(vec![counted("/a", 1, 0, 0), counted("/b", 1, 0, 0)]), cx);
        click("import-check-0", cx);
        click("import-add", cx);
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files);
            Some(vec!["/new".into()])
        });
        cx.run_until_parked();
        assert_eq!(app.api.previews.borrow()[1].0, [app.api.folder(), "/new".into()]);
        app.find(found(vec![counted("/a", 1, 0, 0), counted("/b", 1, 0, 0), counted("/new", 1, 0, 0)]), cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(app.folders(), ["/b", "/new"], "enter imports");
    }

    #[gpui::test]
    fn all_folders_can_be_chosen_at_once(cx: &mut TestAppContext) {
        let (app, cx) = show(true, &[], cx);
        app.find(found(vec![counted("/a", 1, 0, 0), counted("/b", 1, 0, 0)]), cx);
        click("import-all", cx);
        click("import-main", cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(app.api.imports.borrow().is_empty(), "nothing is chosen");
        click("import-check-1", cx);
        // Some are chosen: the box takes the rest.
        click("import-all", cx);
        click("import-main", cx);
        assert_eq!(app.folders(), ["/a", "/b"]);
    }

    #[gpui::test]
    fn with_nothing_new_only_accounts_and_teams_can_be_imported(cx: &mut TestAppContext) {
        let (app, cx) = show(true, &[], cx);
        app.find(found(vec![counted("/a", 0, 0, 3)]), cx);
        assert!(drawn("import-nothing", cx) && !drawn("import-all", cx));
        click("import-main", cx);
        assert!(app.api.imports.borrow().is_empty());
        click("import-close", cx);
        assert!(!is_open(cx));

        cx.dispatch_action(OpenImport);
        cx.run_until_parked();
        app.find(Ok(Preview { accounts: 1, ..Preview::default() }), cx);
        click("import-main", cx);
        assert!(app.folders().is_empty());
    }

    #[gpui::test]
    fn without_the_other_app_there_is_only_a_way_out(cx: &mut TestAppContext) {
        let (_, cx) = show(false, &[], cx);
        assert!(drawn("import-no-source", cx) && !drawn("import-close", cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_open(cx));
    }

    #[gpui::test]
    fn a_failure_can_be_tried_again(cx: &mut TestAppContext) {
        let (app, cx) = show(true, &[], cx);
        app.find(Err("읽지 못했어요".into()), cx);
        assert!(drawn("import-error", cx));
        click("import-main", cx);
        app.find(found(vec![counted("/a", 1, 0, 0)]), cx);
        click("import-main", cx);
        app.finish(Err("쓰지 못했어요".into()), cx);
        assert!(drawn("import-error", cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(app.api.previews.borrow().len(), 3);
    }

    #[gpui::test]
    fn an_import_goes_on_without_the_dialog(cx: &mut TestAppContext) {
        let (app, cx) = show(true, &[], cx);
        app.find(found(vec![counted("/a", 1, 0, 0)]), cx);
        click("import-main", cx);
        cx.simulate_keystrokes("escape");
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(!is_open(cx));

        // It is shown again, still running.
        cx.dispatch_action(OpenImport);
        cx.run_until_parked();
        assert_eq!(app.api.previews.borrow().len(), 1);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        put(&app.api, "new", json!({ "importedAt": 1 }));
        let done = Imported { folders: vec![counted("/a", 1, 0, 0)], changed_keys: vec!["claude:new".into()], ..Imported::default() };
        app.finish(Ok(done), cx);
        let store = app.frame.read_with(cx, |frame, _| frame.store.clone());
        assert!(store.read_with(cx, |store, _| store.state.session("claude:new").is_some()));

        cx.dispatch_action(OpenImport);
        cx.run_until_parked();
        assert_eq!(app.api.previews.borrow().len(), 2, "a new search after it is done");
    }
}
