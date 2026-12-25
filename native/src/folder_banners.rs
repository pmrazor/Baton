//! Banners about the folder of a conversation: chats left at its old place (`MigrateBanner.tsx`) and
//! the offer to make a project guide (`GuideBanner.tsx`). What was looked up about a folder is kept for
//! the run of the app and shared by every conversation, so a folder is asked about once.

use std::{collections::HashMap, time::Duration};

use baton_bridge::{GuideStatus, MigrateCandidate, MigrateSummary};
use baton_model::AppState;
use gpui::{prelude::*, *};
use gpui_component::{Disableable as _, Icon, IconName, button::ButtonVariants as _, h_flex, v_flex};

use crate::{
    chat_banners::{banner, banner_button, banner_row, banner_text, should_redraw},
    shell_menu::Trigger,
    store::{Store, StoreEvent},
    theme::{text, tokens},
};

/// How long the note stays after 만들기.
const NOTE: Duration = Duration::from_secs(4);

/// A folder's project guide.
#[derive(Default)]
struct Guide {
    /// `None` while it is looked up.
    status: Option<GuideStatus>,
    closed: bool,
    saving: bool,
    /// While the note after 만들기 is up: what takes it down.
    note: Option<Task<()>>,
}

impl Guide {
    fn offered(&self, agent_mode: bool) -> bool {
        let missing = self.status.as_ref().is_some_and(|status| !status.exists && status.mode == "ask");
        agent_mode && !self.closed && missing
    }
}

/// Chats made at an old place of a folder.
#[derive(Default)]
struct Moves {
    candidates: Vec<MigrateCandidate>,
    moving: bool,
    result: Option<String>,
}

/// Has an entry for a folder once it was asked about.
#[derive(Default)]
struct Folders {
    guides: HashMap<String, Guide>,
    moves: HashMap<String, Moves>,
}

struct SharedFolders(Entity<Folders>);

impl Global for SharedFolders {}

impl Folders {
    fn shared(cx: &mut App) -> Entity<Self> {
        if let Some(shared) = cx.try_global::<SharedFolders>() {
            return shared.0.clone();
        }
        let folders = cx.new(|_| Self::default());
        cx.set_global(SharedFolders(folders.clone()));
        folders
    }

    /// A lookup that failed is forgotten, so a later conversation asks again.
    fn look_for_guide(&mut self, store: &Entity<Store>, folder: String, cx: &mut Context<Self>) {
        if self.guides.contains_key(&folder) {
            return;
        }
        let Some(reply) = store.read(cx).guide_status(&folder) else { return };
        self.guides.insert(folder.clone(), Guide::default());
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(status) => this.guides.entry(folder).or_default().status = Some(status),
                    Err(_) => drop(this.guides.remove(&folder)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_guide_mode(&mut self, store: &Entity<Store>, folder: String, mode: &'static str, cx: &mut Context<Self>) {
        let Some(guide) = self.guides.get_mut(&folder).filter(|guide| !guide.saving) else { return };
        let Some(reply) = store.read(cx).set_guide_mode(&folder, mode) else { return };
        guide.saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| {
                let note = (result.is_ok() && mode == "auto").then(|| Self::end_note_later(folder.clone(), cx));
                let Some(guide) = this.guides.get_mut(&folder) else { return };
                guide.saving = false;
                // A failed save keeps the banner, to try again.
                if result.is_ok() && let Some(status) = &mut guide.status {
                    status.mode = mode.into();
                    guide.note = note;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn end_note_later(folder: String, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTE).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(guide) = this.guides.get_mut(&folder) {
                    guide.note = None;
                    cx.notify();
                }
            });
        })
    }

    fn close_guide(&mut self, folder: &str, cx: &mut Context<Self>) {
        if let Some(guide) = self.guides.get_mut(folder) {
            guide.closed = true;
            cx.notify();
        }
    }

    /// Once per folder, whether it works or not.
    fn scan(&mut self, store: &Entity<Store>, folder: String, cx: &mut Context<Self>) {
        if self.moves.contains_key(&folder) {
            return;
        }
        let Some(reply) = store.read(cx).migrate_scan(&folder) else { return };
        self.moves.insert(folder.clone(), Moves::default());
        cx.spawn(async move |this, cx| {
            let Ok(scan) = reply.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.moves.entry(folder).or_default().candidates = scan.candidates;
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_move(&mut self, store: &Entity<Store>, folder: String, old_path: String, cx: &mut Context<Self>) {
        let Some(moves) = self.moves.get_mut(&folder).filter(|moves| !moves.moving) else { return };
        let Some(reply) = store.read(cx).migrate_apply(&old_path, &folder) else { return };
        moves.moving = true;
        cx.notify();
        let store = store.downgrade();
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            if result.is_ok() {
                store.update(cx, |store, cx| store.reload_moved(&folder, cx)).ok();
            }
            let _ = this.update(cx, |this, cx| {
                let Some(moves) = this.moves.get_mut(&folder) else { return };
                moves.moving = false;
                moves.result = Some(match result {
                    Ok(summary) => {
                        moves.candidates.retain(|c| c.old_path != old_path);
                        moved_text(&summary)
                    }
                    Err(error) => format!("옮기지 못했어요. {error}"),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn dismiss_move(&mut self, folder: &str, old_path: &str, cx: &mut Context<Self>) {
        if let Some(moves) = self.moves.get_mut(folder) {
            moves.candidates.retain(|c| c.old_path != old_path);
            cx.notify();
        }
    }

    fn close_result(&mut self, folder: &str, cx: &mut Context<Self>) {
        if let Some(moves) = self.moves.get_mut(folder) {
            moves.result = None;
            cx.notify();
        }
    }
}

fn moved_text(summary: &MigrateSummary) -> String {
    let mut text = format!("대화 {}개와 Claude 기록 {}개를 옮겼어요", summary.baton_chats, summary.claude_sessions);
    if !summary.backup_dir.is_empty() {
        text += &format!(" · 백업: {}", summary.backup_dir);
    }
    if !summary.notes.is_empty() {
        text += &format!(" · {}", summary.notes.join(" "));
    }
    text
}

/// The folder whose guide matters to this conversation, and the folder that is open. A task works in a
/// copy of its own and is never in agent mode, so its folder isn't asked about.
fn places(state: &AppState, key: &str) -> (Option<String>, Option<String>) {
    let guide = match state.session(key) {
        Some(session) => session.parent.is_none().then(|| session.cwd.clone()),
        None => state.workspace.clone(),
    };
    (guide, state.workspace.clone())
}

pub struct FolderBanners {
    store: Entity<Store>,
    folders: Entity<Folders>,
    key: String,
    guide_folder: Option<String>,
    workspace: Option<String>,
    _subscriptions: [Subscription; 2],
}

impl FolderBanners {
    pub fn new(store: Entity<Store>, key: String, cx: &mut Context<Self>) -> Self {
        let folders = Folders::shared(cx);
        let store_sub = cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
            let StoreEvent::Changed(changes) = event;
            // The mode of new chats is reported as a change of the teams.
            if should_redraw(changes) || changes.teams_changed {
                this.follow(cx);
                cx.notify();
            }
        });
        let folders_sub = cx.observe(&folders, |_, _, cx| cx.notify());
        let mut this =
            Self { store, folders, key, guide_folder: None, workspace: None, _subscriptions: [store_sub, folders_sub] };
        this.follow(cx);
        this
    }

    /// Asks about folders that are new to this conversation.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let (guide, workspace) = places(&self.store.read(cx).state, &self.key);
        if guide != self.guide_folder {
            self.guide_folder = guide.clone();
            if let Some(folder) = guide {
                self.folders.update(cx, |folders, cx| folders.look_for_guide(&self.store, folder, cx));
            }
        }
        if workspace != self.workspace {
            self.workspace = workspace.clone();
            if let Some(folder) = workspace {
                self.folders.update(cx, |folders, cx| folders.scan(&self.store, folder, cx));
            }
        }
    }

    fn agent_mode(&self, cx: &App) -> bool {
        let store = self.store.read(cx);
        match store.state.session(&self.key) {
            Some(session) if !session.draft => session.lead.is_some(),
            _ => store.agent_mode(),
        }
    }

    fn choose(&mut self, folder: String, mode: &'static str, cx: &mut Context<Self>) {
        self.folders.update(cx, |folders, cx| folders.set_guide_mode(&self.store, folder, mode, cx));
    }

    fn move_banners(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let Some(folder) = self.workspace.clone() else { return Vec::new() };
        let Some(moves) = self.folders.read(cx).moves.get(&folder) else { return Vec::new() };
        let (candidates, moving, result) = (moves.candidates.clone(), moves.moving, moves.result.clone());
        let mut banners = Vec::new();
        for (i, candidate) in candidates.into_iter().enumerate() {
            let title = format!(
                "이 폴더의 대화 {}개는 예전 위치({})에서 만들어졌어요. 새 위치로 옮기면 이어서 대화할 수 있어요.",
                candidate.baton_chats, candidate.old_path
            );
            let found = format!(
                "Claude 기록 {}개 · Codex 기록 {}개를 찾았어요",
                candidate.claude_sessions, candidate.codex_sessions
            );
            let (apply, later) = ((folder.clone(), candidate.old_path.clone()), (folder.clone(), candidate.old_path));
            let actions = h_flex()
                .flex_wrap()
                .gap(px(6.))
                .child(
                    banner_button(("move-apply", i))
                        .debug_selector(move || format!("folder-move-apply-{i}"))
                        .primary()
                        .disabled(moving)
                        .label("옮기기")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let (folder, old_path) = apply.clone();
                            this.folders.update(cx, |folders, cx| folders.apply_move(&this.store, folder, old_path, cx));
                        })),
                )
                .child(
                    banner_button(("move-later", i))
                        .debug_selector(move || format!("folder-move-later-{i}"))
                        .disabled(moving)
                        .label("나중에")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let (folder, old_path) = &later;
                            this.folders.update(cx, |folders, cx| folders.dismiss_move(folder, old_path, cx));
                        })),
                );
            let frame = banner(cx).debug_selector(move || format!("folder-move-{i}"));
            banners.push(frame.child(banner_text(title, found, cx)).child(actions));
        }
        if let Some(result) = result {
            let text = v_flex().flex_1().min_w_0().text_size(text(12.)).text_color(tokens(cx).muted).child(result);
            let close = banner_button("move-result-close")
                .debug_selector(|| "folder-move-result-close".into())
                .label("닫기")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.folders.update(cx, |folders, cx| folders.close_result(&folder, cx));
                }));
            banners.push(banner(cx).debug_selector(|| "folder-move-result".into()).child(text).child(close));
        }
        banners
    }

    fn guide_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let folder = self.guide_folder.clone()?;
        let agent_mode = self.agent_mode(cx);
        let guide = self.folders.read(cx).guides.get(&folder)?;
        if guide.note.is_some() {
            let text = div().text_size(text(12.)).text_color(tokens(cx).muted);
            let text = text.child("다음에 총괄에게 보내는 메시지와 함께 만들어요");
            return Some(banner(cx).debug_selector(|| "guide-note".into()).child(text));
        }
        if !guide.offered(agent_mode) {
            return None;
        }
        let saving = guide.saving;
        let make = banner_button("guide-make")
            .debug_selector(|| "guide-make".into())
            .primary()
            .disabled(saving)
            .label("만들기")
            .on_click(cx.listener({
                let folder = folder.clone();
                move |this, _, _, cx| this.choose(folder.clone(), "auto", cx)
            }));
        let off = banner_button("guide-off")
            .debug_selector(|| "guide-off".into())
            .disabled(saving)
            .label("이 폴더는 안 함")
            .on_click(cx.listener({
                let folder = folder.clone();
                move |this, _, _, cx| this.choose(folder.clone(), "off", cx)
            }));
        let t = tokens(cx);
        let mut close = Trigger::new("guide-close").p(px(5.)).text_color(t.muted).named("닫기");
        close.hovered = Some((transparent_black(), t.text_2.into()));
        let close = close.child(Icon::new(IconName::Close).size(px(14.)));
        let close = close.on_click(cx.listener(move |this, _, _, cx| {
            this.folders.update(cx, |folders, cx| folders.close_guide(&folder, cx));
        }));
        let close = div().debug_selector(|| "guide-close".into()).child(close);
        let title = "이 폴더에는 프로젝트 안내서(AGENTS.md)가 없어요. 만들어 두면 팀원이 매번 프로젝트를 다시 살펴보지 않아서 토큰이 줄어요.";
        let title = div().flex_1().min_w_0().font_weight(FontWeight::BOLD).child(title);
        let actions = h_flex().flex_wrap().items_center().gap(px(6.)).child(make).child(off).child(close);
        Some(banner(cx).debug_selector(|| "guide-offer".into()).child(title).child(actions))
    }
}

impl Render for FolderBanners {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut stack = self.move_banners(cx);
        stack.extend(self.guide_banner(cx));
        if stack.is_empty() {
            return Empty.into_any_element();
        }
        v_flex().w_full().children(stack.into_iter().map(banner_row)).into_any_element()
    }
}

#[cfg(test)]
#[path = "folder_banners_tests.rs"]
mod tests;
