//! The banners about a folder, against a pretend backend: no real folder is scanned or moved.

use std::rc::Rc;
// `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
use std::prelude::v1::test;

use baton_bridge::{GuideStatus, MigrateCandidate};
use baton_model::{Changes, ItemChange, SessionChange};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::Root;
use serde_json::json;

use super::*;
use crate::store::tests::{FakeApi, fake, open, put};

struct Host(Entity<FolderBanners>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(900.)).h(px(600.)).child(self.0.clone())
    }
}

fn status(exists: bool, mode: &str) -> GuideStatus {
    GuideStatus { exists, file: None, mode: mode.into(), stale: Vec::new() }
}

/// A folder without a guide, holding a lead's chat (`claude:lead`) and a plain one (`claude:plain`).
fn folder() -> Rc<FakeApi> {
    let api = fake();
    *api.guide.borrow_mut() = Some(status(false, "ask"));
    put(&api, "lead", json!({ "lead": { "teamId": "auto" } }));
    put(&api, "plain", json!({}));
    api
}

fn show<'a>(store: &Entity<Store>, key: &str, cx: &'a mut TestAppContext) -> &'a mut VisualTestContext {
    cx.update(gpui_component::init);
    let (store, key) = (store.clone(), key.to_owned());
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| FolderBanners::new(store, key, cx));
        Root::new(cx.new(|_| Host(view)), window, cx)
    });
    cx.run_until_parked();
    cx
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds(selector).is_some()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
    cx.simulate_click(place, Modifiers::default());
    cx.run_until_parked();
}

fn calls(api: &FakeApi, start: &str) -> usize {
    api.folder_calls.borrow().iter().filter(|call| call.starts_with(start)).count()
}

fn old_place(path: &str) -> MigrateCandidate {
    MigrateCandidate { old_path: path.into(), baton_chats: 2, claude_sessions: 3, codex_sessions: 1 }
}

#[gpui::test]
fn the_guide_is_offered_to_a_lead_of_a_folder_without_one(cx: &mut TestAppContext) {
    let api = folder();
    let store = open(&api, None, cx);
    let cx = show(&store, "claude:lead", cx);
    assert!(drawn("guide-offer", cx));
}

#[gpui::test]
fn a_plain_chat_is_not_offered_a_guide_even_in_agent_mode(cx: &mut TestAppContext) {
    let api = folder();
    let store = open(&api, None, cx);
    store.update(cx, |store, cx| store.change_mode(None, Some(true), None, cx));
    let cx = show(&store, "claude:plain", cx);
    assert!(!drawn("guide-offer", cx));
}

#[gpui::test]
fn an_unused_chat_goes_by_the_mode_of_new_chats(cx: &mut TestAppContext) {
    let api = folder();
    let store = open(&api, None, cx);
    store.update(cx, |store, _| {
        let plain = store.state.sessions.iter_mut().find(|s| s.key == "claude:plain").unwrap();
        plain.draft = true;
    });
    let cx = show(&store, "claude:plain", cx);
    assert!(!drawn("guide-offer", cx));
    store.update(cx, |store, cx| store.change_mode(None, Some(true), None, cx));
    cx.run_until_parked();
    assert!(drawn("guide-offer", cx));
}

#[gpui::test]
fn nothing_is_offered_once_there_is_a_guide(cx: &mut TestAppContext) {
    let api = folder();
    *api.guide.borrow_mut() = Some(status(true, "ask"));
    let store = open(&api, None, cx);
    let cx = show(&store, "claude:lead", cx);
    assert!(!drawn("guide-offer", cx));
}

#[gpui::test]
fn nothing_is_offered_for_a_folder_that_said_no(cx: &mut TestAppContext) {
    let api = folder();
    *api.guide.borrow_mut() = Some(status(false, "off"));
    let store = open(&api, None, cx);
    let cx = show(&store, "claude:lead", cx);
    assert!(!drawn("guide-offer", cx));
}

#[gpui::test]
fn making_the_guide_leaves_a_note_for_a_while(cx: &mut TestAppContext) {
    let api = folder();
    let store = open(&api, None, cx);
    let cx = show(&store, "claude:lead", cx);
    click("guide-make", cx);
    assert_eq!(calls(&api, "mode auto"), 1);
    assert!(drawn("guide-note", cx) && !drawn("guide-offer", cx));
    cx.executor().advance_clock(NOTE);
    cx.run_until_parked();
    assert!(!drawn("guide-note", cx) && !drawn("guide-offer", cx));
}

#[gpui::test]
fn saying_no_takes_the_offer_away(cx: &mut TestAppContext) {
    let api = folder();
    let store = open(&api, None, cx);
    let cx = show(&store, "claude:lead", cx);
    click("guide-off", cx);
    assert_eq!(calls(&api, "mode off"), 1);
    assert!(!drawn("guide-offer", cx) && !drawn("guide-note", cx));
}

#[gpui::test]
fn a_closed_offer_stays_closed_without_saving_anything(cx: &mut TestAppContext) {
    let api = folder();
    let store = open(&api, None, cx);
    {
        let cx = show(&store, "claude:lead", cx);
        click("guide-close", cx);
        assert!(!drawn("guide-offer", cx));
        assert_eq!(calls(&api, "mode"), 0);
    }
    let cx = show(&store, "claude:lead", cx);
    assert!(!drawn("guide-offer", cx));
}

#[gpui::test]
fn a_choice_that_was_not_saved_keeps_the_offer(cx: &mut TestAppContext) {
    let api = folder();
    api.guide_locked.set(true);
    let store = open(&api, None, cx);
    let cx = show(&store, "claude:lead", cx);
    click("guide-make", cx);
    assert!(drawn("guide-offer", cx) && !drawn("guide-note", cx));
    // And it can be tried again.
    api.guide_locked.set(false);
    click("guide-off", cx);
    assert!(!drawn("guide-offer", cx));
}

#[gpui::test]
fn a_folder_is_asked_about_once(cx: &mut TestAppContext) {
    let api = folder();
    let store = open(&api, None, cx);
    show(&store, "claude:lead", cx);
    let cx = show(&store, "claude:plain", cx);
    for meta in [false, true] {
        store.update(cx, |_, cx| {
            let change = SessionChange { meta, items: ItemChange::One(0) };
            let sessions = [("claude:lead".to_owned(), change)].into();
            cx.emit(StoreEvent::Changed(Changes { sessions, ..Changes::default() }));
        });
        cx.run_until_parked();
    }
    assert_eq!((calls(&api, "guide"), calls(&api, "scan")), (1, 1));
}

#[gpui::test]
fn a_failed_lookup_shows_nothing_and_is_not_kept(cx: &mut TestAppContext) {
    let api = folder();
    *api.guide.borrow_mut() = None;
    let store = open(&api, None, cx);
    {
        let cx = show(&store, "claude:lead", cx);
        assert!(!drawn("guide-offer", cx));
    }
    *api.guide.borrow_mut() = Some(status(false, "ask"));
    let cx = show(&store, "claude:lead", cx);
    assert!(drawn("guide-offer", cx));
    assert_eq!(calls(&api, "guide"), 2);
}

#[gpui::test]
fn chats_of_an_old_place_are_moved_and_read_again(cx: &mut TestAppContext) {
    let api = folder();
    *api.old_places.borrow_mut() = vec![old_place("/old/proj")];
    let store = open(&api, None, cx);
    let cx = show(&store, "claude:plain", cx);
    assert!(drawn("folder-move-0", cx));
    // Read again after the move, this one shows up.
    put(&api, "moved", json!({}));
    click("folder-move-apply-0", cx);
    assert_eq!(calls(&api, "move /old/proj"), 1);
    assert!(!drawn("folder-move-0", cx) && drawn("folder-move-result", cx));
    assert!(store.read_with(cx, |s, _| s.state.session("claude:moved").is_some()));
    click("folder-move-result-close", cx);
    assert!(!drawn("folder-move-result", cx));
}

#[gpui::test]
fn a_move_that_failed_can_be_tried_again(cx: &mut TestAppContext) {
    let api = folder();
    *api.old_places.borrow_mut() = vec![old_place("/old/proj")];
    api.move_fails.set(true);
    let store = open(&api, None, cx);
    let cx = show(&store, "claude:plain", cx);
    put(&api, "moved", json!({}));
    click("folder-move-apply-0", cx);
    assert!(drawn("folder-move-0", cx) && drawn("folder-move-result", cx));
    assert!(store.read_with(cx, |s, _| s.state.session("claude:moved").is_none()));
    click("folder-move-apply-0", cx);
    assert_eq!(calls(&api, "move"), 2);
}

#[gpui::test]
fn later_puts_one_old_place_aside(cx: &mut TestAppContext) {
    let api = folder();
    *api.old_places.borrow_mut() = vec![old_place("/old/a"), old_place("/old/b")];
    let store = open(&api, None, cx);
    let cx = show(&store, "claude:plain", cx);
    assert!(drawn("folder-move-1", cx));
    click("folder-move-later-0", cx);
    assert!(drawn("folder-move-0", cx) && !drawn("folder-move-1", cx));
    assert_eq!(calls(&api, "move"), 0);
}

#[gpui::test]
fn a_store_without_a_backend_shows_nothing(cx: &mut TestAppContext) {
    let mut state = baton_model::AppState::new();
    state.workspace = Some("/work".into());
    let store = cx.new(|_| Store::offline(state));
    let cx = show(&store, "claude:none", cx);
    assert!(!drawn("guide-offer", cx) && !drawn("folder-move-0", cx));
}
