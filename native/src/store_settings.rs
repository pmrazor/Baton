//! Reloading what the settings change: accounts, agents and the chats of a moved folder. Also what
//! the banners about a folder ask the backend (`folder_banners`).

use std::path::Path;

use baton_bridge::{GuideStatus, MigrateScan, MigrateSummary};
use baton_model::Action;
use gpui::Context;

use super::Store;
use crate::store_api::Reply;

impl Store {
    /// The mode new chats open in.
    pub fn agent_mode(&self) -> bool {
        self.ui.agent_mode
    }

    // About a folder. `None` without a backend.

    pub fn guide_status(&self, folder: &str) -> Option<Reply<Result<GuideStatus, String>>> {
        Some(self.api.as_ref()?.guide_status(folder))
    }

    pub fn set_guide_mode(&self, folder: &str, mode: &str) -> Option<Reply<Result<(), String>>> {
        Some(self.api.as_ref()?.set_guide_mode(folder, mode))
    }

    pub fn migrate_scan(&self, folder: &str) -> Option<Reply<Result<MigrateScan, String>>> {
        Some(self.api.as_ref()?.migrate_scan(folder))
    }

    /// Moves what was made at `old_path` to `folder`.
    pub fn migrate_apply(&self, old_path: &str, folder: &str) -> Option<Reply<Result<MigrateSummary, String>>> {
        Some(self.api.as_ref()?.migrate_apply(old_path, folder))
    }

    /// Re-reads named accounts from the backend and notifies views when they changed.
    pub fn reload_profiles(&mut self, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        let profiles = api.list_profiles();
        if profiles == self.state.profiles {
            return;
        }
        let changes = self.state.apply(Action::Profiles { profiles });
        self.emit(changes, cx);
    }

    /// Re-reads the agent list asynchronously (after install, refresh, or stop).
    pub fn reload_agents(&mut self, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        let agents = api.list_agents();
        cx.spawn(async move |this, cx| {
            let agents = agents.await;
            this.update(cx, |this, cx| {
                let changes = this.set_agents(agents);
                if !changes.is_empty() {
                    this.emit(changes, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens the folder whose old records were moved to it. Chats that were open already take their new
    /// place from the files, unless they are working.
    pub fn reload_moved(&mut self, folder: &str, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        // Without a separator at the end, except for a root.
        let path = Path::new(folder).components().as_path().to_string_lossy().into_owned();
        let raw = api.load_sessions(vec![path.clone()]);
        self.apply(Action::WorkspaceAdd { path }, cx);
        cx.spawn(async move |this, cx| {
            let Some((mut sessions, paths)) = Self::read_chats(&this, raw, cx).await else { return };
            this.update(cx, |this, cx| {
                sessions.retain(|s| !this.saver.is_deleted(&s.key));
                let mut changes = this.state.apply(Action::ReloadSessions { sessions });
                changes.merge(this.state.apply(Action::Missing { paths }));
                this.commit(changes, cx);
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::v1::test;
    use std::rc::Rc;

    use baton_model::{AgentInfo, Profile};
    use gpui::TestAppContext;
    use serde_json::json;

    use crate::store::{
        StoreEvent,
        tests::{fake, open, put},
    };

    #[gpui::test]
    fn moved_chats_take_their_new_folder(cx: &mut TestAppContext) {
        let api = fake();
        put(&api, "a", json!({ "cwd": "/old/proj" }));
        let store = open(&api, None, cx);
        let cwd = |key: &str, cx: &mut TestAppContext| store.read_with(cx, |s, _| s.state.session(key).map(|s| s.cwd.clone()));
        assert_eq!(cwd("claude:a", cx).as_deref(), Some("/old/proj"));

        // The move rewrote the open chat's file and brought another one.
        let folder = std::env::temp_dir().to_string_lossy().trim_end_matches(['/', '\\']).to_owned();
        api.files.borrow_mut().get_mut("claude:a").unwrap()["cwd"] = json!(folder);
        put(&api, "b", json!({ "cwd": folder }));
        store.update(cx, |store, cx| store.reload_moved(&format!("{folder}/"), cx));
        cx.run_until_parked();
        assert_eq!(cwd("claude:a", cx).as_ref(), Some(&folder));
        assert_eq!(cwd("claude:b", cx).as_ref(), Some(&folder));
        assert_eq!(store.read_with(cx, |s, _| s.state.workspace.clone()), Some(folder));
    }

    #[gpui::test]
    fn reload_profiles_and_agents_emit_only_on_change(cx: &mut TestAppContext) {
        let api = fake();
        let store = open(&api, None, cx);
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = events.clone();
        let _sub = cx.update(|cx| {
            cx.subscribe(&store, move |_, event: &StoreEvent, _| {
                let StoreEvent::Changed(changes) = event;
                seen.borrow_mut().push(changes.agents_changed);
            })
        });

        // No change: nothing emitted.
        store.update(cx, |store, cx| store.reload_profiles(cx));
        cx.run_until_parked();
        assert!(events.borrow().is_empty());

        // Profile added: updates state and emits agents_changed.
        api.profiles.borrow_mut().push(Profile {
            id: "p1".into(),
            agent_id: "claude".into(),
            name: "회사".into(),
            home: None,
        });
        store.update(cx, |store, cx| store.reload_profiles(cx));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.state.profiles.len()), 1);
        assert_eq!(*events.borrow(), [true]);

        // Unchanged profile reload: nothing extra emitted.
        store.update(cx, |store, cx| store.reload_profiles(cx));
        cx.run_until_parked();
        assert_eq!(*events.borrow(), [true]);

        // Agent list updated asynchronously.
        let added: AgentInfo =
            serde_json::from_value(json!({ "id": "dsh", "name": "DeepSeek", "installed": true })).unwrap();
        api.agents.borrow_mut().push(added);
        store.update(cx, |store, cx| store.reload_agents(cx));
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.state.agents[0].id.clone()), "dsh");
        assert_eq!(*events.borrow(), [true, true]);

        // Same agent list: nothing extra emitted.
        store.update(cx, |store, cx| store.reload_agents(cx));
        cx.run_until_parked();
        assert_eq!(*events.borrow(), [true, true]);
    }
}
