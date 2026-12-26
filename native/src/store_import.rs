//! Importing the shipping app's chats, accounts and teams (`baton_core::import` does the copying).
//!
//! Files of conversations in use are left alone. Until the import is over, no other conversation is
//! reconnected or saved, so that the files it writes can replace what is in memory.

use std::{collections::HashSet, time::Duration};

use baton_bridge::{Imported, Preview};
use baton_model::{Action, Changes, Session};
use gpui::{Context, Task};

use super::Store;
use crate::{import_offer, store_api::Reply};

/// How often to look whether everything is saved, and for how long before going on without.
const SETTLE_STEP: Duration = Duration::from_millis(20);
const SETTLE_STEPS: usize = 500;

#[derive(Default)]
pub(super) struct Importing {
    /// Deleted by the user since it started, as `(folder, key)`: the import may write the file again.
    pub deleted: Vec<(String, String)>,
    /// Becomes the active conversation once it is there.
    pub activate: Option<String>,
}

impl Store {
    /// What could be imported; `None` without the other app. `also` are folders the user picked.
    pub fn import_preview(&self, also: &[String]) -> Reply<Result<Option<Preview>, String>> {
        let Some(api) = self.api.clone() else { return Box::pin(std::future::ready(Ok(None))) };
        let cwds = self.state.sessions.iter().filter(|s| s.parent.is_none()).map(|s| &s.cwd);
        let mut seen = HashSet::new();
        // The first spelling of a folder wins, and the open folders know theirs.
        let known = self.state.workspaces.iter().chain(also).chain(cwds).filter(|path| seen.insert(*path));
        let (source, preview) = (api.has_import_source(), api.import_preview(known.cloned().collect()));
        Box::pin(async move { if source.await { preview.await.map(Some) } else { Ok(None) } })
    }

    /// How many chats of this folder were never imported. `None` without a backend.
    pub fn import_count_new(&self, folder: &str) -> Option<Reply<Result<usize, String>>> {
        Some(self.api.as_ref()?.import_count_new(folder))
    }

    pub fn is_importing(&self) -> bool {
        self.importing.is_some()
    }

    /// Imports the chats of these folders, and all accounts and teams. `shown` conversations stay as they are.
    /// The task must not be dropped before it ends.
    pub fn import_chats(
        &mut self,
        folders: Vec<String>,
        shown: HashSet<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Imported, String>> {
        if self.api.is_none() || self.importing.is_some() {
            return Task::ready(Err("지금은 가져올 수 없어요.".into()));
        }
        self.importing = Some(Importing::default());
        cx.notify();
        let mut open = shown;
        open.extend(self.state.sessions.iter().filter(|s| s.in_use()).map(|s| s.key.clone()));
        open.extend(self.state.active_key.iter().chain(&self.visible_chats).chain(&self.attaching).cloned());
        // These go on here under another key; a second copy under the old one couldn't be opened.
        open.extend(self.renamed.keys().cloned());
        // The import compares files, so they must be up to date.
        self.saver.hurry();
        self.schedule_save(cx);

        cx.spawn(async move |this, cx| {
            for _ in 0..SETTLE_STEPS {
                if this.read_with(cx, |this, _| this.saver.is_settled(&open)).unwrap_or(true) {
                    break;
                }
                cx.background_executor().timer(SETTLE_STEP).await;
            }
            let started = this.update(cx, |this, _| {
                open.extend(this.saver.unsettled().cloned());
                this.saver.hold_others(open.clone());
                Some(this.api.as_ref()?.import_apply(folders, open.into_iter().collect()))
            });
            let Some(reply) = started.ok().flatten() else { return Err("앱이 종료되고 있어요.".into()) };
            let result = reply.await;

            // Some of it may be done even after an error.
            let folders = result.iter().flat_map(|done| &done.folders);
            let got: Vec<String> = folders.filter(|f| f.new + f.updated > 0).map(|f| f.path.clone()).collect();
            let loading = this.update(cx, |this, cx| {
                if let Ok(done) = &result {
                    import_offer::mark_imported(done, cx);
                }
                let api = this.api.clone()?;
                let mut changes = this.state.apply(Action::Profiles { profiles: api.list_profiles() });
                changes.merge(this.state.apply(Action::Teams { teams: api.list_teams() }));
                this.emit(changes, cx);
                Some(api.load_sessions(got.clone()))
            });
            let read = match loading.ok().flatten() {
                Some(raw) => Self::read_chats(&this, raw, cx).await,
                None => None,
            };
            let changed: HashSet<String> = result.iter().flat_map(|done| done.changed_keys.iter().cloned()).collect();
            this.update(cx, |this, cx| this.finish_import(got, read, changed, cx)).ok();
            result
        })
    }

    /// Goes to this conversation when the import that is under way has brought it.
    pub fn activate_after_import(&mut self, key: Option<String>) {
        if let Some(importing) = &mut self.importing {
            importing.activate = key;
        }
    }

    /// `read` is what the folders hold now, and which folders are gone. `changed` are the keys whose
    /// files were written.
    fn finish_import(
        &mut self,
        folders: Vec<String>,
        read: Option<(Vec<Session>, Vec<String>)>,
        changed: HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        let Importing { deleted, activate } = self.importing.take().unwrap_or_default();
        for file in deleted.iter().filter(|(_, key)| changed.contains(key)) {
            self.delete_file(file.clone(), cx);
        }
        let (sessions, missing) = match read {
            Some((sessions, missing)) => (sessions, Some(missing)),
            None => (Vec::new(), None),
        };
        let gone: HashSet<_> = deleted.into_iter().map(|(_, key)| key).collect();
        let (written, others): (Vec<_>, Vec<_>) =
            sessions.into_iter().filter(|s| !gone.contains(&s.key)).partition(|s| changed.contains(&s.key));
        let others = others.into_iter().filter(|s| !self.saver.is_deleted(&s.key)).collect();
        for session in &written {
            if !self.state.session(&session.key).is_some_and(Session::in_use) {
                self.saver.rewritten(&session.key);
            }
        }

        let selected = self.state.workspace.clone().or_else(|| folders.first().cloned());
        let mut changes = Changes::default();
        for path in folders {
            changes.merge(self.state.apply(Action::WorkspaceAdd { path }));
        }
        if let Some(path) = selected {
            changes.merge(self.state.apply(Action::WorkspaceSelect { path }));
        }
        changes.merge(self.state.apply(Action::Restore { sessions: others, active_key: None }));
        changes.merge(self.state.apply(Action::Imported { sessions: written }));
        if let Some(paths) = missing {
            changes.merge(self.state.apply(Action::Missing { paths }));
        }
        if let Some(key) = activate.filter(|key| self.state.session(key).is_some() && !self.is_composing()) {
            changes.merge(self.state.apply(Action::Activate { key: Some(key) }));
        }
        self.saver.release();
        self.schedule_save(cx);
        // Not `commit`: the files are what was just read.
        self.save_ui(cx);
        self.emit(changes, cx);
        self.attach_active(cx);
    }
}
