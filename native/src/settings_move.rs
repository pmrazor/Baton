//! Chats from the shipping app, and of folders that moved: a tab of the settings.

use std::{path::PathBuf, rc::Rc};

use baton_bridge::{Admin, MigrateCandidate, MigrateOrphan, MigrateScan, MigrateSummary};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    notification::Notification,
    spinner::Spinner,
};

use crate::{
    chat_banners::{fmt_age, now_ms},
    import_dialog,
    settings,
    shell_frame::Frame,
    shell_menu::tip,
    store_api::Reply,
    theme::{Tokens, text, tokens},
    toast,
};

/// What the panel needs from the backend; faked in its tests.
pub trait MoveApi {
    fn migrate_orphans(&self) -> Reply<Result<Vec<MigrateOrphan>, String>>;
    fn migrate_scan(&self, workspace: String) -> Reply<Result<MigrateScan, String>>;
    fn migrate_apply(
        &self,
        old_path: String,
        new_path: String,
        workspace: Option<String>,
    ) -> Reply<Result<MigrateSummary, String>>;
}

impl MoveApi for Admin {
    fn migrate_orphans(&self) -> Reply<Result<Vec<MigrateOrphan>, String>> {
        Box::pin(Admin::migrate_orphans(self))
    }

    fn migrate_scan(&self, workspace: String) -> Reply<Result<MigrateScan, String>> {
        Box::pin(Admin::migrate_scan(self, workspace))
    }

    fn migrate_apply(
        &self,
        old_path: String,
        new_path: String,
        workspace: Option<String>,
    ) -> Reply<Result<MigrateSummary, String>> {
        Box::pin(Admin::migrate_apply(self, old_path, new_path, workspace))
    }
}

/// Human-readable summary of a completed move, matching `MigratePanel.tsx`.
fn format_summary(summary: &MigrateSummary) -> String {
    let mut text = format!("대화 {}개와 Claude 기록 {}개를 옮겼어요", summary.baton_chats, summary.claude_sessions);
    if summary.codex_sessions > 0 {
        text += &format!(" · Codex 기록 {}개", summary.codex_sessions);
    }
    if !summary.backup_dir.is_empty() {
        text += &format!(" · 백업: {}", summary.backup_dir);
    }
    if !summary.notes.is_empty() {
        text += &format!(" · {}", summary.notes.join(" "));
    }
    text
}

enum PendingMove {
    /// Reviewing a chosen new folder for one orphan record.
    Orphan {
        old_path: String,
        new_path: String,
        claude_sessions: usize,
        candidate: Option<MigrateCandidate>,
    },
    /// Reviewing scan candidates found in a chosen folder.
    FolderScan {
        new_path: String,
        candidates: Vec<MigrateCandidate>,
    },
}

impl PendingMove {
    fn is_for(&self, orphan: &str) -> bool {
        matches!(self, Self::Orphan { old_path, .. } if old_path == orphan)
    }
}

pub struct MovePanel {
    frame: Entity<Frame>,
    /// `None` in the demo.
    api: Option<Rc<dyn MoveApi>>,
    can_import: bool,
    orphans: Option<Vec<MigrateOrphan>>,
    load_error: Option<String>,
    scanning: bool,
    applying: bool,
    pending: Option<PendingMove>,
    /// Shown in the card of the pending move.
    apply_error: Option<String>,
    last_summary: Option<String>,
    error: Option<String>,
    orphans_task: Option<Task<()>>,
    pick_task: Option<Task<()>>,
    scan_task: Option<Task<()>>,
    _store_obs: Subscription,
}

impl MovePanel {
    pub fn new(frame: Entity<Frame>, api: Option<Rc<dyn MoveApi>>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = frame.read(cx).store.clone();
        let can_import = store.read(cx).can_import;
        let _store_obs = cx.observe(&store, |this, store, cx| {
            let next = store.read(cx).can_import;
            if next != this.can_import {
                this.can_import = next;
                cx.notify();
            }
        });
        let orphans = api.is_none().then(Vec::new);
        let mut this = Self {
            frame,
            api,
            can_import,
            orphans,
            load_error: None,
            scanning: false,
            applying: false,
            pending: None,
            apply_error: None,
            last_summary: None,
            error: None,
            orphans_task: None,
            pick_task: None,
            scan_task: None,
            _store_obs,
        };
        if this.api.is_some() {
            this.load_orphans(cx);
        }
        this
    }

    fn is_busy(&self) -> bool {
        self.scanning || self.applying || self.pick_task.is_some()
    }

    fn load_orphans(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        let reply = api.migrate_orphans();
        self.orphans_task = Some(cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                this.orphans_task = None;
                match result {
                    Ok(list) => {
                        this.orphans = Some(list);
                        this.load_error = None;
                    }
                    Err(error) => {
                        this.orphans = Some(Vec::new());
                        this.load_error = Some(error);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn open_import(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        // `import_dialog::open` returns early while another dialog is still open.
        window.defer(cx, |window, cx| {
            window.dispatch_action(Box::new(import_dialog::OpenImport), cx);
        });
    }

    fn pick_folder(&mut self, orphan: Option<MigrateOrphan>, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() || self.api.is_none() {
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("새 폴더 선택".into()),
        });
        self.pick_task = Some(cx.spawn_in(window, async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(paths)) => paths.and_then(|paths| paths.into_iter().next()),
                Ok(Err(error)) => {
                    let message = format!("폴더 선택 창을 열 수 없어요: {error}");
                    let _ = cx.update(|window, cx| toast::push(window, Notification::error(message), cx));
                    None
                }
                Err(_) => None,
            };
            let _ = this.update(cx, |this, cx| {
                this.pick_task = None;
                if let Some(path) = path {
                    this.on_folder_picked(path, orphan, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn on_folder_picked(&mut self, path: PathBuf, orphan: Option<MigrateOrphan>, cx: &mut Context<Self>) {
        let Ok(new_path) = path.into_os_string().into_string() else {
            self.error = Some("폴더 이름에 읽을 수 없는 글자가 있어서 열 수 없어요.".into());
            cx.notify();
            return;
        };
        let Some(api) = self.api.clone() else { return };
        (self.error, self.apply_error, self.last_summary) = (None, None, None);
        self.pending = None;
        self.scanning = true;
        cx.notify();
        let reply = api.migrate_scan(new_path.clone());
        self.scan_task = Some(cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                this.scanning = false;
                this.scan_task = None;
                match result {
                    Ok(scan) => {
                        this.pending = Some(match orphan {
                            Some(orphan) => {
                                let candidate = scan.candidates.into_iter().find(|c| c.old_path == orphan.old_path);
                                PendingMove::Orphan {
                                    old_path: orphan.old_path,
                                    new_path,
                                    claude_sessions: orphan.claude_sessions,
                                    candidate,
                                }
                            }
                            None => PendingMove::FolderScan { new_path, candidates: scan.candidates },
                        });
                    }
                    Err(error) => {
                        this.error = Some(format!("폴더를 검사하지 못했어요. {error}"));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn apply_move(&mut self, old_path: String, new_path: String, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(api) = self.api.clone() else { return };
        self.applying = true;
        self.apply_error = None;
        cx.notify();
        let reply = api.migrate_apply(old_path, new_path.clone(), Some(new_path.clone()));
        let store = self.frame.read(cx).store.downgrade();
        // The chats are read again even if the settings were closed meanwhile: their files changed.
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            if result.is_ok() {
                store.update(cx, |store, cx| store.reload_moved(&new_path, cx)).ok();
            }
            this.update(cx, |this, cx| {
                this.applying = false;
                match result {
                    Ok(summary) => {
                        this.last_summary = Some(format_summary(&summary));
                        this.pending = None;
                        this.load_orphans(cx);
                    }
                    Err(error) => this.apply_error = Some(format!("옮기지 못했어요. {error}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn import_section(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().text_size(text(13.)).font_weight(FontWeight::MEDIUM).text_color(tokens(cx).muted).child("기존 Baton에서 가져오기"))
                    .child(
                        Button::new("move-open-import")
                            .debug_selector(|| "move-open-import".into())
                            .small()
                            .label("가져오기…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_import(window, cx))),
                    ),
            )
            .child(settings::note("기존 Baton 앱의 대화, 계정, 팀을 이 앱으로 복사해 올 수 있어요.", cx))
    }

    fn pending_card(&self, pending: &PendingMove, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let card = div()
            .debug_selector(|| "move-scan-card".into())
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface_2);
        let busy = self.is_busy();
        let error = self.apply_error.clone().map(|msg| {
            div().debug_selector(|| "move-error".into()).text_size(text(12.5)).text_color(t.danger).child(msg)
        });
        match pending {
            PendingMove::Orphan { old_path, new_path, claude_sessions, candidate } => {
                let detail = match candidate {
                    Some(c) => format!(
                        "Baton 대화 {}개 · Claude 기록 {}개 · Codex 기록 {}개",
                        c.baton_chats, c.claude_sessions, c.codex_sessions
                    ),
                    None => format!("Claude 기록 {claude_sessions}개"),
                };
                let (old_for_apply, new_for_apply) = (old_path.clone(), new_path.clone());
                card.child(div().text_size(text(13.)).font_weight(FontWeight::MEDIUM).child(format!("‘{old_path}’ → ‘{new_path}’")))
                    .child(settings::note(detail, cx))
                    .child(settings::note("옮기기 전에 백업을 만들어 둬요.", cx))
                    .children(error)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                Button::new("move-cancel")
                                    .debug_selector(|| "move-cancel".into())
                                    .small()
                                    .label("취소")
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pending = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("move-apply")
                                    .debug_selector(|| "move-apply".into())
                                    .primary()
                                    .small()
                                    .label("옮기기")
                                    .loading(self.applying)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.apply_move(old_for_apply.clone(), new_for_apply.clone(), cx);
                                    })),
                            ),
                    )
            }
            PendingMove::FolderScan { new_path, candidates } => {
                let header = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().text_size(text(13.)).font_weight(FontWeight::MEDIUM).truncate().child(format!("검사한 폴더: {new_path}")))
                    .child(
                        Button::new("move-cancel")
                            .debug_selector(|| "move-cancel".into())
                            .ghost()
                            .small()
                            .label("닫기")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pending = None;
                                cx.notify();
                            })),
                    );
                if candidates.is_empty() {
                    return card.child(header).child(settings::note("선택한 폴더에서 예전 위치 기록을 찾지 못했어요.", cx));
                }
                let rows = candidates.iter().enumerate().map(|(i, c)| {
                    let (old, new) = (c.old_path.clone(), new_path.clone());
                    let sel = format!("move-apply-{i}");
                    settings::list_row(cx)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().child(c.old_path.clone()))
                                .child(settings::note(
                                    format!(
                                        "Baton 대화 {}개 · Claude 기록 {}개 · Codex 기록 {}개",
                                        c.baton_chats, c.claude_sessions, c.codex_sessions
                                    ),
                                    cx,
                                )),
                        )
                        .child(
                            Button::new(SharedString::from(format!("move-apply-{i}")))
                                .debug_selector(move || sel.clone())
                                .primary()
                                .small()
                                .label("옮기기")
                                .loading(self.applying)
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.apply_move(old.clone(), new.clone(), cx);
                                })),
                        )
                });
                card.child(header)
                    .children(rows)
                    .child(settings::note("옮기기 전에 백업을 만들어 둬요.", cx))
                    .children(error)
            }
        }
    }
}

impl Render for MovePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let busy = self.is_busy();
        let now = now_ms();
        let move_header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .when(self.can_import, |d| d.mt(px(18.)))
            .mb(px(8.))
            .child(div().text_size(text(13.)).font_weight(FontWeight::MEDIUM).text_color(t.muted).child("대화 이전하기"))
            .child(
                Button::new("move-scan-folder")
                    .debug_selector(|| "move-scan-folder".into())
                    .small()
                    .label("폴더 검사…")
                    .loading(self.scanning)
                    .disabled(busy || self.api.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.pick_folder(None, window, cx))),
            );

        let scanned = self.pending.as_ref().filter(|p| matches!(p, PendingMove::FolderScan { .. }));
        let body: AnyElement = match &self.orphans {
            None => div()
                .debug_selector(|| "move-loading".into())
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(6.))
                .text_size(text(12.5))
                .text_color(t.muted)
                .child(Spinner::new().small())
                .child("기록을 찾는 중이에요…")
                .into_any_element(),
            Some(list) if list.is_empty() => settings::note("폴더가 사라진 기록이 없어요.", cx).into_any_element(),
            Some(list) => {
                let rows = list.iter().enumerate().map(|(i, orphan)| {
                    let picked = orphan.clone();
                    let sel = format!("move-pick-{i}");
                    let last = fmt_age(orphan.last_modified, now);
                    // Right below its row, where it was asked for.
                    let pending = self.pending.as_ref().filter(|p| p.is_for(&orphan.old_path));
                    let card = pending.map(|p| self.pending_card(p, &t, cx).my(px(8.)));
                    let row = settings::list_row(cx)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .id(SharedString::from(format!("move-orphan-{i}")))
                                        .text_color(t.text)
                                        .truncate()
                                        .tooltip(tip(orphan.old_path.clone()))
                                        .child(orphan.old_path.clone()),
                                )
                                .child(settings::note(
                                    format!("Claude 기록 {}개 · 마지막 사용 {last}", orphan.claude_sessions),
                                    cx,
                                )),
                        )
                        .child(
                            Button::new(SharedString::from(format!("move-pick-{i}")))
                                .debug_selector(move || sel.clone())
                                .small()
                                .label("새 폴더 고르기")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.pick_folder(Some(picked.clone()), window, cx);
                                })),
                        );
                    div().child(row).children(card)
                });
                div().flex().flex_col().children(rows).into_any_element()
            }
        };

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(self.can_import, |d| d.child(self.import_section(cx)))
            .child(move_header)
            .child(settings::note(
                "운영체제를 다시 설치하고 파일을 복원했는데 프로젝트 폴더 위치가 달라졌다면, 예전 위치의 Claude 기록을 새 폴더로 옮겨서 이어서 대화할 수 있어요. 폴더 안 .baton 대화와 ~/.claude 등은 미리 복원해 두세요.",
                cx,
            ))
            .children(self.load_error.clone().map(|msg| settings::note(msg, cx)))
            .children(self.error.clone().map(|msg| div().text_size(text(12.5)).text_color(t.danger).child(msg)))
            .children(self.last_summary.clone().map(|msg| {
                div()
                    .debug_selector(|| "move-summary".into())
                    .text_size(text(12.5))
                    .text_color(t.text_2)
                    .child(msg)
            }))
            .children(scanned.map(|p| self.pending_card(p, &t, cx)))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, prelude::v1::test};

    use gpui_component::Root;

    use super::*;
    use crate::{
        settings::{self, SettingsTab},
        shell_menu,
        shell_saved::Saved,
        store::tests::{FakeApi, Later, fake, open as open_store},
    };

    /// Calls with their arguments, and the answers still to be given.
    type Calls<A, T> = RefCell<Vec<(A, Later<Result<T, String>>)>>;

    #[derive(Default)]
    struct FakeMoveApi {
        orphans: Calls<(), Vec<MigrateOrphan>>,
        scans: Calls<String, MigrateScan>,
        applies: Calls<(String, String, Option<String>), MigrateSummary>,
    }

    impl MoveApi for FakeMoveApi {
        fn migrate_orphans(&self) -> Reply<Result<Vec<MigrateOrphan>, String>> {
            let r = Later::new();
            self.orphans.borrow_mut().push(((), r.clone()));
            Box::pin(r)
        }

        fn migrate_scan(&self, workspace: String) -> Reply<Result<MigrateScan, String>> {
            let r = Later::new();
            self.scans.borrow_mut().push((workspace, r.clone()));
            Box::pin(r)
        }

        fn migrate_apply(
            &self,
            old_path: String,
            new_path: String,
            workspace: Option<String>,
        ) -> Reply<Result<MigrateSummary, String>> {
            let r = Later::new();
            self.applies.borrow_mut().push(((old_path, new_path, workspace), r.clone()));
            Box::pin(r)
        }
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
        cx.simulate_click(place, Modifiers::default());
        cx.run_until_parked();
    }

    fn open_panel(
        can_import: bool,
        cx: &mut TestAppContext,
    ) -> (Rc<FakeApi>, Rc<FakeMoveApi>, Entity<Frame>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store_api = fake();
        store_api.source.set(can_import);
        let store = open_store(&store_api, None, cx);
        let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
        let api = Rc::new(FakeMoveApi::default());
        let (panel_frame, panel_api) = (frame.clone(), api.clone());
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx.update(|window, cx| {
            shell_menu::install(&frame, cx);
            let view = cx.new(|cx| MovePanel::new(panel_frame, Some(panel_api), window, cx));
            window.open_dialog(cx, move |dialog, _, _| dialog.w(px(640.)).title("설정").child(view.clone()));
        });
        cx.run_until_parked();
        (store_api, api, frame, cx)
    }

    #[test]
    fn summary_formats_counts_backup_and_notes() {
        let summary = MigrateSummary {
            baton_chats: 2,
            claude_sessions: 3,
            claude_settings: 1,
            codex_sessions: 1,
            backup_dir: "/backup/1".into(),
            notes: vec!["참고".into()],
        };
        assert_eq!(
            format_summary(&summary),
            "대화 2개와 Claude 기록 3개를 옮겼어요 · Codex 기록 1개 · 백업: /backup/1 · 참고"
        );
    }

    #[gpui::test]
    fn import_section_hidden_when_unavailable(cx: &mut TestAppContext) {
        let (_, _, _, cx) = open_panel(false, cx);
        assert!(cx.debug_bounds("move-open-import").is_none());
    }

    #[gpui::test]
    fn import_section_closes_settings_and_opens_import_dialog(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let store_api = fake();
        store_api.source.set(true);
        let store = open_store(&store_api, None, cx);
        let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx.update(|window, cx| {
            shell_menu::install(&frame, cx);
            settings::open(&frame, SettingsTab::Move, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("move-open-import").is_some());
        click("move-open-import", cx);
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(cx.debug_bounds("import-searching").is_some(), "import dialog opened after closing settings");
    }

    #[gpui::test]
    fn orphan_pick_scan_apply_summary_and_reload(cx: &mut TestAppContext) {
        let (_store_api, api, frame, cx) = open_panel(false, cx);
        assert!(cx.debug_bounds("move-loading").is_some());
        api.orphans.borrow()[0].1.give(Ok(vec![MigrateOrphan {
            old_path: "/old/proj".into(),
            claude_sessions: 4,
            last_modified: now_ms(),
        }]));
        cx.run_until_parked();
        assert!(cx.debug_bounds("move-pick-0").is_some());

        click("move-pick-0", cx);
        cx.simulate_path_prompt_response(|opts| {
            assert!(opts.directories && !opts.files);
            Some(vec!["/new/proj".into()])
        });
        cx.run_until_parked();
        assert_eq!(api.scans.borrow()[0].0, "/new/proj");
        api.scans.borrow()[0].1.give(Ok(MigrateScan {
            candidates: vec![MigrateCandidate {
                old_path: "/old/proj".into(),
                baton_chats: 2,
                claude_sessions: 4,
                codex_sessions: 0,
            }],
        }));
        cx.run_until_parked();
        assert!(cx.debug_bounds("move-scan-card").is_some());

        // A failure is shown in the card, which stays for another try.
        click("move-apply", cx);
        api.applies.borrow()[0].1.give(Err("디스크가 꽉 찼어요".into()));
        cx.run_until_parked();
        assert!(cx.debug_bounds("move-error").is_some());
        api.applies.borrow_mut().clear();

        click("move-apply", cx);
        assert!(cx.debug_bounds("move-error").is_none());
        assert_eq!(api.applies.borrow()[0].0.0, "/old/proj");
        assert_eq!(api.applies.borrow()[0].0.1, "/new/proj");
        assert_eq!(api.applies.borrow()[0].0.2.as_deref(), Some("/new/proj"));
        api.applies.borrow()[0].1.give(Ok(MigrateSummary {
            baton_chats: 2,
            claude_sessions: 4,
            claude_settings: 0,
            codex_sessions: 0,
            backup_dir: "/backup".into(),
            notes: vec![],
        }));
        cx.run_until_parked();

        assert!(cx.debug_bounds("move-summary").is_some());
        assert!(cx.debug_bounds("move-scan-card").is_none());
        assert_eq!(api.orphans.borrow().len(), 2, "orphans refreshed after apply");
        let store = frame.read_with(cx, |f, _| f.store.clone());
        assert!(store.read_with(cx, |s, _| s.state.workspaces.iter().any(|w| w == "/new/proj")));

        // Scan directly via folder button.
        click("move-scan-folder", cx);
        cx.simulate_path_prompt_response(|_| Some(vec!["/another".into()]));
        cx.run_until_parked();
        assert_eq!(api.scans.borrow().len(), 2);
        api.scans.borrow()[1].1.give(Ok(MigrateScan { candidates: vec![] }));
        cx.run_until_parked();
        assert!(cx.debug_bounds("move-scan-card").is_some());

        // Close dialog before second orphan reply resolves: must be ignored cleanly.
        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        api.orphans.borrow()[1].1.give(Ok(vec![]));
        cx.run_until_parked();
    }
}
