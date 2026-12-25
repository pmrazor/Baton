//! Offers to import the chats the old app left in the open folder, once per window above the content.
//!
//! The move-in (`move_in.rs`) finds a folder of an older version only through Claude's and Codex's records,
//! so chats with other agents stay behind. Only this one folder is looked at, once per run. A folder that
//! was imported or whose offer was closed is never offered again: the user may have deleted its chats since.

use std::collections::HashMap;

use baton_bridge::Imported;
use gpui::{prelude::*, *};
use gpui_component::{Disableable as _, button::ButtonVariants as _, h_flex};
use serde_json::Value;

use crate::{
    chat_banners::{banner, banner_button, banner_text},
    import_dialog,
    prefs::Prefs,
    recent_folders::same_folder,
    shell_frame::Frame,
    store::Store,
    toast,
};

/// The folders that are never offered again.
const PREF_KEY: &str = "importedFolders";

fn is_handled(folder: &str, cx: &App) -> bool {
    let handled = Prefs::get(PREF_KEY, cx);
    handled.as_array().into_iter().flatten().filter_map(Value::as_str).any(|known| same_folder(known, folder))
}

pub fn mark_handled(folders: &[String], cx: &mut App) {
    for folder in folders {
        if !is_handled(folder, cx) {
            let mut handled = Prefs::get(PREF_KEY, cx).as_array().cloned().unwrap_or_default();
            handled.push(folder.as_str().into());
            Prefs::set(PREF_KEY, handled.into(), cx);
        }
    }
}

/// After an import. Folders it couldn't read or finish stay open to another try.
pub fn mark_imported(done: &Imported, cx: &mut App) {
    let folders = done.folders.iter().map(|folder| folder.path.clone());
    mark_handled(&folders.filter(|path| !done.incomplete.contains(path)).collect::<Vec<_>>(), cx);
}

pub struct ImportOffer {
    store: Entity<Store>,
    started: bool,
    /// The open folder.
    folder: Option<String>,
    /// How many chats were never imported, by folder. Has an entry once a folder was looked at.
    counts: HashMap<String, usize>,
    /// The folder being imported from here.
    running: Option<String>,
    /// Whether any import is under way.
    importing: bool,
    _subscription: Subscription,
}

impl ImportOffer {
    /// Does nothing until [`start`].
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&store, |this, _, cx| this.follow(cx));
        Self {
            store,
            started: false,
            folder: None,
            counts: HashMap::new(),
            running: None,
            importing: false,
            _subscription: subscription,
        }
    }

    /// Runs with every change of the store, also streamed text.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if !self.started {
            return;
        }
        let store = self.store.read(cx);
        let (importing, moved) = (store.is_importing(), store.state.workspace != self.folder);
        if moved {
            self.folder.clone_from(&store.state.workspace);
        }
        if moved || importing != self.importing {
            self.importing = importing;
            cx.notify();
        }
        let Some(folder) = self.folder.clone().filter(|_| moved) else { return };
        if self.counts.contains_key(&folder) || is_handled(&folder, cx) {
            return;
        }
        let Some(reply) = self.store.read(cx).import_count_new(&folder) else { return };
        self.counts.insert(folder.clone(), 0);
        cx.spawn(async move |this, cx| {
            let Ok(count) = reply.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.counts.insert(folder, count);
                cx.notify();
            });
        })
        .detach();
    }

    /// The folder to offer, its number of chats, and whether they are being imported.
    fn offered(&self, cx: &App) -> Option<(String, usize, bool)> {
        let folder = self.folder.clone()?;
        let count = self.counts.get(&folder).copied().filter(|count| *count > 0)?;
        let running = self.running.as_ref() == Some(&folder);
        (running || !self.importing && !is_handled(&folder, cx)).then_some((folder, count, running))
    }
}

/// Call it when the move-in is over.
pub fn start(frame: &Entity<Frame>, cx: &mut App) {
    frame.read(cx).import_offer.clone().update(cx, |offer, cx| {
        offer.started = true;
        offer.follow(cx);
    });
}

fn import(frame: &Entity<Frame>, folder: String, window: &mut Window, cx: &mut App) {
    let frame = frame.read(cx);
    let (offer, store) = (frame.import_offer.clone(), frame.store.clone());
    let shown = frame.tabs.open_keys().cloned().collect();
    offer.update(cx, |offer, cx| {
        offer.running = Some(folder.clone());
        cx.notify();
    });
    let work = store.update(cx, |store, cx| store.import_chats(vec![folder], shown, cx));
    window
        .spawn(cx, async move |cx| {
            let result = work.await;
            let _ = cx.update(|window, cx| {
                offer.update(cx, |offer, cx| {
                    offer.running = None;
                    cx.notify();
                });
                toast::push(window, import_dialog::note(&result), cx);
            });
        })
        .detach();
}

/// `None` while there is nothing to offer.
pub fn card(frame: &Entity<Frame>, cx: &App) -> Option<impl IntoElement + use<>> {
    let offer = frame.read(cx).import_offer.clone();
    let (folder, count, running) = offer.read(cx).offered(cx)?;
    let title = format!("기존 Baton에서 쓰던 대화 {count}개가 이 폴더에 있어요.");
    let (frame, closed) = (frame.clone(), folder.clone());
    let go = banner_button("import-offer-go")
        .debug_selector(|| "import-offer-go".into())
        .primary()
        .disabled(running)
        .label(if running { "가져오는 중…" } else { "가져오기" })
        .on_click(move |_, window, cx| import(&frame, folder.clone(), window, cx));
    let close = banner_button("import-offer-close")
        .debug_selector(|| "import-offer-close".into())
        .disabled(running)
        .label("닫기")
        .on_click(move |_, _, cx| {
            mark_handled(std::slice::from_ref(&closed), cx);
            offer.update(cx, |_, cx| cx.notify());
        });
    let actions = h_flex().flex_wrap().gap(px(6.)).child(go).child(close);
    let text = banner_text(title, "원본은 그대로 두고 복사해요.", cx).min_w(px(180.));
    Some(banner(cx).debug_selector(|| "import-offer".into()).flex_none().child(text).child(actions))
}

#[cfg(test)]
#[path = "import_offer_tests.rs"]
mod tests;
