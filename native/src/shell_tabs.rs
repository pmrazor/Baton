//! Which conversations are open as tabs in each folder, and the back/forward history. No GPUI here.
//!
//! The store decides which conversation is active; [`Tabs::sync`] follows it and says when another
//! one should be activated instead (a folder's last tab after switching folders, for example).

use std::collections::{BTreeMap, HashMap, HashSet};

use baton_model::{AppState, Session, session_key};

use crate::terminal_panel::{Close, closing};

const MAX_HISTORY: usize = 50;

/// Tab menu entry and palette command that close the tabs of task conversations that are over.
pub const FINISHED_TASKS: &str = "지난 하위 채팅 닫기";

/// The lead conversation a task conversation belongs to.
pub fn parent_key(session: &Session) -> Option<&str> {
    session.parent.as_ref().map(|parent| parent.key.as_str())
}

/// The folder a conversation is listed under: a task runs in its own copy of the lead's folder.
pub fn home<'a>(session: &'a Session, state: &'a AppState) -> &'a str {
    parent_key(session).and_then(|key| state.session(key)).map_or(&session.cwd, |lead| &lead.cwd)
}

/// Conversations waiting for the user's answer.
pub fn waiting_keys(state: &AppState) -> HashSet<String> {
    let permissions = state.permissions.iter().map(|r| session_key(&r.agent_id, &r.session_id));
    let questions = state.elicitations.iter().filter(|e| !e.late).map(|e| session_key(&e.agent_id, &e.session_id));
    permissions.chain(questions).collect()
}

/// The last part of a path, `/` or `\` separated.
pub fn base_name(path: &str) -> &str {
    path.split(['/', '\\']).rfind(|part| !part.is_empty()).unwrap_or(path)
}

/// What stays the same when a conversation gets a new key.
#[derive(Clone, PartialEq, Eq)]
struct Identity {
    agent_id: String,
    cwd: String,
    created_at: u64,
}

#[derive(Default)]
pub struct Tabs {
    /// Open tabs per folder. A folder without an entry hasn't been shown yet; an empty entry means
    /// that the user closed them all. May hold conversations that aren't loaded yet.
    open: BTreeMap<String, Vec<String>>,
    /// The tab shown last in each folder.
    last_shown: BTreeMap<String, String>,
    history: Vec<String>,
    /// Index of the current entry; meaningless while `history` is empty.
    at: usize,
    /// Conversations and folders seen in the state, to tell a deleted one from one not loaded yet.
    known: HashMap<String, Identity>,
    known_folders: Vec<String>,
    seen_active: Option<String>,
    seen_folder: Option<String>,
    /// The conversation `sync` asked for last, so that it asks once.
    asked: Option<String>,
    /// `(old_key, new_key)` renames noticed by `forget_deleted`, waiting for `Frame` to mirror into layouts.
    renames: Vec<(String, String)>,
}

impl Tabs {
    pub fn new(open: BTreeMap<String, Vec<String>>, last_shown: BTreeMap<String, String>) -> Self {
        Self { open, last_shown, ..Default::default() }
    }

    /// Follows a change of the state. Returns a conversation to activate, if any.
    pub fn sync(&mut self, state: &AppState, connecting: bool) -> Option<String> {
        self.forget_deleted(state);
        let folder = state.workspace.clone();
        let active = state.active_key.as_deref().and_then(|key| state.session(key));
        let folder_changed = self.seen_folder != folder;
        let active_changed = self.seen_active.as_deref() != active.map(|s| s.key.as_str());
        // Not a switch the user made here: those open the tab first.
        let chosen_by_store = folder_changed || self.seen_active.is_none();
        self.seen_folder = folder.clone();
        self.seen_active = active.map(|s| s.key.clone());
        if self.asked == self.seen_active {
            self.asked = None;
        }
        let folder = folder?;

        let mut next = None;
        match active.filter(|s| home(s, state) == folder) {
            Some(session) => {
                let is_open = self.is_open(&folder, &session.key);
                if active_changed && !is_open {
                    if !session.draft && chosen_by_store && self.open.contains_key(&folder) {
                        next = self.first_choice(&folder, state);
                    } else {
                        self.add(&folder, &session.key);
                    }
                }
            }
            None if connecting => {}
            None => next = self.first_choice(&folder, state),
        }
        if let Some(key) = &next {
            self.add(&folder, key);
            if self.asked == next {
                return None;
            }
            self.asked = next.clone();
        } else if let Some(key) = self.shown(state).map(str::to_owned) {
            self.push_history(&key);
            self.last_shown.insert(folder, key);
        }
        next
    }

    /// Opens a tab for the conversation, which the caller then activates.
    pub fn open(&mut self, key: &str, state: &AppState) {
        if let Some(session) = state.session(key) {
            self.add(home(session, state), key);
        }
    }

    /// Moves `key` to `to_key`'s place in the same folder's tab list.
    /// Hidden (unloaded) keys keep their places relative to neighbours.
    pub fn move_tab(&mut self, key: &str, to_key: &str, state: &AppState) -> bool {
        if key == to_key {
            return false;
        }
        let (Some(session), Some(target)) = (state.session(key), state.session(to_key)) else {
            return false;
        };
        let folder = home(session, state);
        if home(target, state) != folder {
            return false;
        }
        let Some(keys) = self.open.get_mut(folder) else { return false };
        let (Some(from), Some(to)) = (keys.iter().position(|k| k == key), keys.iter().position(|k| k == to_key)) else {
            return false;
        };
        let item = keys.remove(from);
        keys.insert(to, item);
        true
    }

    /// Closes a tab, keeping the conversation. Returns the neighbour to show if it was the shown one.
    #[cfg(test)]
    pub fn close(&mut self, key: &str, state: &AppState) -> Option<String> {
        self.close_many(key, Close::One, state).flatten()
    }

    /// Returns `(old_key, new_key)` pairs noticed during [`Self::sync`].
    pub fn take_renames(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.renames)
    }

    /// Closes the specified keys in `folder`, keeping the conversations.
    /// Returns `None` if nothing closed, else the conversation to activate if the shown tab closed.
    pub fn close_keys(&mut self, folder: &str, doomed: &HashSet<String>, state: &AppState) -> Option<Option<String>> {
        if doomed.is_empty() {
            return None;
        }
        let present = self.present(folder, state);
        if !present.iter().any(|s| doomed.contains(&s.key)) {
            return None;
        }
        let shown = self.shown(state).filter(|_| state.workspace.as_deref() == Some(folder));
        let shown_at = shown.and_then(|s| present.iter().position(|t| t.key == s));
        let closed_shown = shown.is_some_and(|s| doomed.contains(s));
        let removed_before = shown_at.map_or(0, |i| present[..i].iter().filter(|s| doomed.contains(&s.key)).count());
        self.open.get_mut(folder)?.retain(|k| !doomed.contains(k));
        let next = closed_shown
            .then(|| {
                let rest = self.present(folder, state);
                let next_at = shown_at.unwrap_or(0) - removed_before;
                rest.get(next_at).or(rest.last()).map(|s| s.key.clone())
            })
            .flatten();
        Some(next)
    }

    /// Closes the tabs `what` selects around `key` in its folder, keeping the conversations.
    /// Returns `None` if nothing closed, else the conversation to activate (if the shown tab closed).
    pub fn close_many(&mut self, key: &str, what: Close, state: &AppState) -> Option<Option<String>> {
        let folder = home(state.session(key)?, state).to_owned();
        let present = self.present(&folder, state);
        let at = present.iter().position(|s| s.key == key)?;
        let indices = closing(present.len(), at, what);
        if indices.is_empty() {
            return None;
        }
        let doomed: HashSet<String> = indices.into_iter().map(|i| present[i].key.clone()).collect();
        let shown = self.shown(state);
        let shown_at = shown.and_then(|s| present.iter().position(|t| t.key == s));
        let closed_shown = shown.is_some_and(|s| doomed.contains(s));
        let removed_before = shown_at.map_or(0, |i| present[..i].iter().filter(|s| doomed.contains(&s.key)).count());
        self.open.get_mut(&folder)?.retain(|k| !doomed.contains(k));
        let next = if !closed_shown {
            None
        } else {
            let rest = self.present(&folder, state);
            if rest.iter().any(|s| s.key == key) {
                Some(key.to_owned())
            } else {
                let next_at = shown_at.unwrap_or(at) - removed_before;
                rest.get(next_at).or(rest.last()).map(|s| s.key.clone())
            }
        };
        Some(next)
    }

    /// Closes the tabs of task conversations that are over (not busy, not waiting for the user) in
    /// the folder, keeping the conversations. Same return contract as [`Tabs::close_many`].
    pub fn close_finished_tasks(&mut self, folder: &str, state: &AppState) -> Option<Option<String>> {
        let doomed = self.finished_tasks(folder, state);
        if doomed.is_empty() {
            return None;
        }
        let present = self.present(folder, state);
        let shown = self.shown(state).filter(|_| state.workspace.as_deref() == Some(folder));
        let shown_at = shown.and_then(|s| present.iter().position(|t| t.key == s));
        let closed_shown = shown.is_some_and(|s| doomed.contains(s));
        let removed_before = shown_at.map_or(0, |i| present[..i].iter().filter(|s| doomed.contains(&s.key)).count());
        self.open.get_mut(folder)?.retain(|k| !doomed.contains(k));
        let next = closed_shown
            .then(|| {
                let rest = self.present(folder, state);
                let next_at = shown_at.unwrap_or(0) - removed_before;
                rest.get(next_at).or(rest.last()).map(|s| s.key.clone())
            })
            .flatten();
        Some(next)
    }

    /// Whether the folder has task tabs that [`Tabs::close_finished_tasks`] would close.
    pub fn has_finished_tasks(&self, folder: &str, state: &AppState) -> bool {
        !self.finished_tasks(folder, state).is_empty()
    }

    /// Keys of the folder's open task conversations that are neither working nor waiting for the user.
    fn finished_tasks(&self, folder: &str, state: &AppState) -> HashSet<String> {
        let waiting = waiting_keys(state);
        let over = |s: &&Session| s.parent.is_some() && !s.busy && !waiting.contains(&s.key);
        self.present(folder, state).into_iter().filter(over).map(|s| s.key.clone()).collect()
    }

    /// The selected folder's tabs.
    pub fn list<'a>(&self, state: &'a AppState) -> Vec<&'a Session> {
        state.workspace.as_deref().map(|folder| self.present(folder, state)).unwrap_or_default()
    }

    /// The conversation on screen: the active one, unless its tab was closed.
    pub fn shown<'a>(&self, state: &'a AppState) -> Option<&'a str> {
        let folder = state.workspace.as_deref()?;
        let session = state.session(state.active_key.as_deref()?)?;
        (home(session, state) == folder && self.is_open(folder, &session.key)).then_some(session.key.as_str())
    }

    /// Whether the conversation has a tab, in any folder.
    pub fn has(&self, key: &str) -> bool {
        self.open.values().flatten().any(|k| k == key)
    }

    /// The open tabs of every folder.
    pub fn open_keys(&self) -> impl Iterator<Item = &String> {
        self.open.values().flatten()
    }

    pub fn can_step(&self, back: bool, state: &AppState) -> bool {
        self.step_target(back, state).is_some()
    }

    /// Moves back or forward to the nearest conversation that is still open.
    pub fn step(&mut self, back: bool, state: &AppState) -> Option<String> {
        self.at = self.step_target(back, state)?;
        Some(self.history[self.at].clone())
    }

    /// `(open tabs, last shown tab)` per folder, without drafts: those don't survive a restart.
    pub fn to_save(&self, state: &AppState) -> (BTreeMap<String, Vec<String>>, BTreeMap<String, String>) {
        let keep = |key: &String| !state.session(key).is_some_and(|s| s.draft);
        let open = self.open.iter().map(|(f, keys)| (f.clone(), keys.iter().filter(|k| keep(k)).cloned().collect()));
        let shown = self.last_shown.iter().filter(|(_, key)| keep(key)).map(|(f, key)| (f.clone(), key.clone()));
        (open.collect(), shown.collect())
    }

    fn step_target(&self, back: bool, state: &AppState) -> Option<usize> {
        let valid = |i: &usize| {
            let key = &self.history[*i];
            state.session(key).is_some_and(|s| self.is_open(home(s, state), key))
        };
        if back {
            (0..self.at.min(self.history.len())).rev().find(valid)
        } else {
            (self.at + 1..self.history.len()).find(valid)
        }
    }

    fn push_history(&mut self, key: &str) {
        if self.history.get(self.at).is_some_and(|k| k == key) {
            return;
        }
        self.history.truncate(self.at + 1);
        self.history.push(key.to_owned());
        if self.history.len() > MAX_HISTORY {
            self.history.remove(0);
        }
        self.at = self.history.len() - 1;
    }

    /// Whether the folder has a tab for `key`, also while its conversation isn't loaded yet.
    pub fn is_open(&self, folder: &str, key: &str) -> bool {
        self.open.get(folder).is_some_and(|keys| keys.iter().any(|k| k == key))
    }

    fn add(&mut self, folder: &str, key: &str) {
        if !self.is_open(folder, key) {
            self.open.entry(folder.to_owned()).or_default().push(key.to_owned());
        }
    }

    /// The folder's tabs whose conversations are loaded.
    fn present<'a>(&self, folder: &str, state: &'a AppState) -> Vec<&'a Session> {
        let keys = self.open.get(folder).into_iter().flatten();
        keys.filter_map(|key| state.session(key)).filter(|s| home(s, state) == folder).collect()
    }

    /// What to show in a folder: its last tab, any tab, or on the first visit the newest conversation.
    fn first_choice(&self, folder: &str, state: &AppState) -> Option<String> {
        if self.open.contains_key(folder) {
            let tabs = self.present(folder, state);
            let last = self.last_shown.get(folder);
            return tabs.iter().find(|s| Some(&s.key) == last).or(tabs.first()).map(|s| s.key.clone());
        }
        let top_level = |s: &&Session| !s.draft && s.cwd == folder && !parent_key(s).is_some_and(|k| state.session(k).is_some());
        state.sessions.iter().filter(top_level).max_by_key(|s| s.updated_at).map(|s| s.key.clone())
    }

    /// Drops deleted conversations and removed folders, and follows conversations that got a new key.
    fn forget_deleted(&mut self, state: &AppState) {
        let now: HashMap<String, Identity> = state
            .sessions
            .iter()
            .map(|s| (s.key.clone(), Identity { agent_id: s.agent_id.clone(), cwd: s.cwd.clone(), created_at: s.created_at }))
            .collect();
        for (old, identity) in self.known.iter().filter(|(key, _)| !now.contains_key(*key)) {
            let renamed = now.iter().find(|(key, new)| *new == identity && !self.known.contains_key(*key));
            match renamed {
                Some((new, _)) => {
                    self.renames.push((old.clone(), new.clone()));
                    let keys = self.open.values_mut().flatten().chain(self.last_shown.values_mut());
                    keys.chain(&mut self.history).filter(|key| *key == old).for_each(|key| key.clone_from(new));
                }
                None => {
                    self.open.values_mut().for_each(|keys| keys.retain(|key| key != old));
                    self.last_shown.retain(|_, key| key != old);
                }
            }
        }
        self.known = now;

        for folder in self.known_folders.iter().filter(|f| !state.workspaces.contains(f)) {
            self.open.remove(folder);
            self.last_shown.remove(folder);
        }
        self.known_folders.clone_from(&state.workspaces);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell_demo::{agent, session};
    use baton_model::Action;

    fn state(sessions: Vec<Session>) -> AppState {
        let mut state = AppState::new();
        state.apply(Action::Agents { agents: vec![agent("claude", "Claude Code", true)] });
        state.apply(Action::WorkspaceAdd { path: "/b".into() });
        state.apply(Action::WorkspaceAdd { path: "/a".into() });
        state.sessions = sessions;
        state
    }

    fn keys(tabs: &Tabs, state: &AppState) -> Vec<String> {
        tabs.list(state).iter().map(|s| s.key.clone()).collect()
    }

    fn activate(state: &mut AppState, key: &str) {
        state.apply(Action::Activate { key: Some(key.into()) });
    }

    /// The user picks a conversation in the left bar.
    fn open(tabs: &mut Tabs, state: &mut AppState, key: &str) {
        tabs.open(key, state);
        activate(state, key);
        assert_eq!(tabs.sync(state, false), None);
    }

    #[test]
    fn the_first_visit_opens_the_newest_conversation() {
        let mut state = state(vec![session("c:1", "/a", 10), session("c:2", "/a", 20), session("c:3", "/b", 30)]);
        let mut tabs = Tabs::default();
        assert_eq!(tabs.sync(&state, false).as_deref(), Some("c:2"));
        assert_eq!(tabs.sync(&state, false), None, "asks once");
        activate(&mut state, "c:2");
        assert_eq!(tabs.sync(&state, false), None);
        assert_eq!(keys(&tabs, &state), ["c:2"]);
        assert_eq!(tabs.shown(&state), Some("c:2"));
    }

    #[test]
    fn saved_tabs_wait_for_their_conversations() {
        let saved = BTreeMap::from([("/a".to_owned(), vec!["c:1".to_owned(), "c:2".to_owned()])]);
        let mut tabs = Tabs::new(saved, BTreeMap::from([("/a".to_owned(), "c:2".to_owned())]));
        let mut state = state(vec![]);
        assert_eq!(tabs.sync(&state, false), None);
        state.sessions = vec![session("c:1", "/a", 10), session("c:2", "/a", 5), session("c:9", "/a", 99)];
        // The store opens the newest conversation by itself; the saved tab wins.
        activate(&mut state, "c:9");
        assert_eq!(tabs.sync(&state, false).as_deref(), Some("c:2"));
        activate(&mut state, "c:2");
        assert_eq!(tabs.sync(&state, false), None);
        assert_eq!(keys(&tabs, &state), ["c:1", "c:2"]);
    }

    #[test]
    fn closing_moves_to_a_neighbour_and_keeps_the_conversation() {
        let mut state = state(vec![session("c:1", "/a", 1), session("c:2", "/a", 2), session("c:3", "/a", 3)]);
        let mut tabs = Tabs::default();
        for key in ["c:1", "c:2", "c:3"] {
            open(&mut tabs, &mut state, key);
        }
        open(&mut tabs, &mut state, "c:2");
        assert_eq!(keys(&tabs, &state), ["c:1", "c:2", "c:3"], "an open tab is reused");
        assert_eq!(tabs.close("c:1", &state), None, "the shown tab stays");
        assert_eq!(tabs.close("c:2", &state).as_deref(), Some("c:3"));
        activate(&mut state, "c:3");
        tabs.sync(&state, false);
        assert_eq!(tabs.close("c:3", &state), None);
        assert_eq!(tabs.sync(&state, false), None, "nothing reopens by itself");
        assert_eq!(tabs.shown(&state), None);
        assert_eq!(state.sessions.len(), 3);

        open(&mut tabs, &mut state, "c:3");
        assert_eq!(tabs.shown(&state), Some("c:3"));
    }

    #[test]
    fn closing_many_picks_the_right_next_tab_and_keeps_conversations() {
        let setup = |shown: &str| {
            let mut state = state((1..=4).map(|i| session(&format!("c:{i}"), "/a", i)).collect());
            let mut tabs = Tabs::default();
            for key in ["c:1", "c:2", "c:3", "c:4"] {
                open(&mut tabs, &mut state, key);
            }
            open(&mut tabs, &mut state, shown);
            (state, tabs)
        };

        // Close::One on non-shown and shown tabs.
        let (state, mut tabs) = setup("c:2");
        assert_eq!(tabs.close_many("c:1", Close::One, &state), Some(None));
        assert_eq!(keys(&tabs, &state), ["c:2", "c:3", "c:4"]);
        assert_eq!(tabs.close_many("c:2", Close::One, &state), Some(Some("c:3".into())));
        assert_eq!(keys(&tabs, &state), ["c:3", "c:4"]);

        // Close::Others keeps right-clicked tab and switches to it if shown was closed.
        let (state, mut tabs) = setup("c:1");
        assert_eq!(tabs.close_many("c:3", Close::Others, &state), Some(Some("c:3".into())));
        assert_eq!(keys(&tabs, &state), ["c:3"]);
        let (state, mut tabs) = setup("c:3");
        assert_eq!(tabs.close_many("c:3", Close::Others, &state), Some(None));
        assert_eq!(keys(&tabs, &state), ["c:3"]);

        // Close::Left closes tabs before target and activates target when shown was closed.
        let (state, mut tabs) = setup("c:1");
        assert_eq!(tabs.close_many("c:3", Close::Left, &state), Some(Some("c:3".into())));
        assert_eq!(keys(&tabs, &state), ["c:3", "c:4"]);
        assert_eq!(tabs.close_many("c:3", Close::Left, &state), None);
        let (state, mut tabs) = setup("c:4");
        assert_eq!(tabs.close_many("c:3", Close::Left, &state), Some(None));
        assert_eq!(keys(&tabs, &state), ["c:3", "c:4"]);

        // Close::Right closes tabs after target.
        let (state, mut tabs) = setup("c:4");
        assert_eq!(tabs.close_many("c:2", Close::Right, &state), Some(Some("c:2".into())));
        assert_eq!(keys(&tabs, &state), ["c:1", "c:2"]);
        assert_eq!(tabs.close_many("c:2", Close::Right, &state), None);

        // Close::All empties tabs while keeping every session.
        let (state, mut tabs) = setup("c:2");
        assert_eq!(tabs.close_many("c:2", Close::All, &state), Some(None));
        assert!(keys(&tabs, &state).is_empty());
        assert_eq!(state.sessions.len(), 4);

        // Unknown / stale key returns None.
        assert_eq!(tabs.close_many("c:missing", Close::One, &state), None);
    }

    fn task(key: &str, busy: bool) -> Session {
        let mut s = session(key, "/a", 5);
        s.busy = busy;
        s.parent = Some(baton_model::TaskParent { key: "claude:1".into(), task_id: String::new() });
        s
    }

    fn waiting_for(session_id: &str) -> baton_model::PermissionRequest {
        baton_model::PermissionRequest {
            key: "p".into(),
            agent_id: "claude".into(),
            session_id: session_id.into(),
            tool_call: None,
            options: vec![],
        }
    }

    #[test]
    fn closing_finished_tasks_keeps_working_waiting_leads_and_plain_chats() {
        let all = ["claude:1", "claude:2", "claude:3", "claude:4", "claude:5", "claude:6"];
        let setup = |shown: &str| {
            let sessions = vec![
                session("claude:1", "/a", 1),
                task("claude:2", false),
                task("claude:3", true),
                session("claude:4", "/a", 4),
                task("claude:5", false),
                task("claude:6", false),
            ];
            let mut state = state(sessions);
            state.permissions.push(waiting_for("6"));
            let mut tabs = Tabs::default();
            for key in all {
                open(&mut tabs, &mut state, key);
            }
            open(&mut tabs, &mut state, shown);
            (state, tabs)
        };

        // A plain chat is shown: it stays; busy and waiting tasks stay too.
        let (state, mut tabs) = setup("claude:4");
        assert!(tabs.has_finished_tasks("/a", &state));
        assert_eq!(tabs.close_finished_tasks("/a", &state), Some(None));
        assert_eq!(keys(&tabs, &state), ["claude:1", "claude:3", "claude:4", "claude:6"]);
        assert_eq!(state.sessions.len(), 6, "conversations stay");
        assert!(!tabs.has_finished_tasks("/a", &state));
        assert_eq!(tabs.close_finished_tasks("/a", &state), None, "nothing left to close");

        // The shown tab is over: the nearest remaining tab takes its place.
        let (state, mut tabs) = setup("claude:5");
        assert_eq!(tabs.close_finished_tasks("/a", &state), Some(Some("claude:6".into())));
        assert_eq!(keys(&tabs, &state), ["claude:1", "claude:3", "claude:4", "claude:6"]);
        let (state, mut tabs) = setup("claude:2");
        assert_eq!(tabs.close_finished_tasks("/a", &state), Some(Some("claude:3".into())));

        // The last tab is over and nothing follows it: the one before is shown.
        let (mut state, mut tabs) = setup("claude:5");
        state.permissions.clear();
        state.sessions.retain(|s| s.key != "claude:6");
        assert_eq!(tabs.close_finished_tasks("/a", &state), Some(Some("claude:4".into())));

        // Another folder is untouched, and a lead with only live work has nothing to close.
        let (state, mut tabs) = setup("claude:4");
        assert_eq!(tabs.close_finished_tasks("/b", &state), None);
        let mut busy = state.clone();
        busy.sessions.iter_mut().for_each(|s| s.busy = true);
        assert_eq!(tabs.close_finished_tasks("/a", &busy), None);
    }

    #[test]
    fn a_new_draft_opens_a_tab_and_replaces_the_old_draft() {
        let mut state = state(vec![session("c:1", "/a", 1)]);
        let mut tabs = Tabs::default();
        open(&mut tabs, &mut state, "c:1");
        for id in ["d1", "d2"] {
            state.apply(Action::DropDrafts);
            assert_eq!(tabs.sync(&state, true), None, "stays put while connecting");
            state.apply(Action::SessionCreated {
                lead: None,
                agent_id: "claude".into(),
                session_id: id.into(),
                cwd: "/a".into(),
                title: "새 대화".into(),
                launch: Default::default(),
                config_options: vec![],
                modes: None,
            });
            assert_eq!(tabs.sync(&state, false), None);
        }
        assert_eq!(keys(&tabs, &state), ["c:1", "claude:d2"]);
        assert_eq!(tabs.to_save(&state).0["/a"], ["c:1"]);
        assert!(tabs.to_save(&state).1.is_empty());
    }

    #[test]
    fn every_folder_keeps_its_tabs() {
        let mut state = state(vec![session("c:1", "/a", 1), session("c:2", "/a", 2), session("c:3", "/b", 3)]);
        let mut tabs = Tabs::default();
        open(&mut tabs, &mut state, "c:2");
        open(&mut tabs, &mut state, "c:1");
        state.apply(Action::WorkspaceSelect { path: "/b".into() });
        assert_eq!(tabs.sync(&state, false).as_deref(), Some("c:3"));
        activate(&mut state, "c:3");
        tabs.sync(&state, false);
        assert_eq!(keys(&tabs, &state), ["c:3"]);
        state.apply(Action::WorkspaceSelect { path: "/a".into() });
        assert_eq!(tabs.sync(&state, false).as_deref(), Some("c:1"));

        state.apply(Action::WorkspaceRemove { path: "/b".into() });
        tabs.sync(&state, false);
        assert!(!tabs.has("c:3"));
    }

    #[test]
    fn a_deleted_conversation_loses_its_tab_and_a_renamed_one_keeps_it() {
        let mut state = state(vec![session("c:1", "/a", 1), session("c:2", "/a", 2)]);
        let mut tabs = Tabs::default();
        open(&mut tabs, &mut state, "c:1");
        open(&mut tabs, &mut state, "c:2");
        state.apply(Action::Rekey { key: "c:2".into(), session_id: "new".into(), config_options: vec![], modes: None });
        assert_eq!(tabs.sync(&state, false), None);
        assert_eq!(keys(&tabs, &state), ["c:1", "claude:new"]);
        state.apply(Action::CloseSession { key: "claude:new".into() });
        assert_eq!(tabs.sync(&state, false).as_deref(), Some("c:1"));
        assert_eq!(keys(&tabs, &state), ["c:1"]);
    }

    #[test]
    fn history_steps_through_open_conversations() {
        let mut state = state((1..=4).map(|i| session(&format!("c:{i}"), "/a", i)).collect());
        let mut tabs = Tabs::default();
        for key in ["c:1", "c:2", "c:3"] {
            open(&mut tabs, &mut state, key);
        }
        assert!(!tabs.can_step(false, &state));
        tabs.close("c:2", &state);
        let mut step = |tabs: &mut Tabs, back| {
            let key = tabs.step(back, &state).unwrap();
            activate(&mut state, &key);
            assert_eq!(tabs.sync(&state, false), None);
            (key, tabs.can_step(true, &state), tabs.can_step(false, &state))
        };
        assert_eq!(step(&mut tabs, true), ("c:1".into(), false, true), "skips the closed tab");
        assert_eq!(step(&mut tabs, false), ("c:3".into(), true, false));
        step(&mut tabs, true);
        open(&mut tabs, &mut state, "c:4");
        assert!(!tabs.can_step(false, &state), "a new visit drops what was ahead");
        assert_eq!(tabs.step(true, &state).as_deref(), Some("c:1"));
    }

    #[test]
    fn history_is_capped() {
        let mut tabs = Tabs::default();
        (0..60).for_each(|i| tabs.push_history(&i.to_string()));
        assert_eq!((tabs.history.len(), tabs.at, tabs.history[0].as_str()), (50, 49, "10"));
    }

    #[test]
    fn moving_tabs_reorders_within_folder_and_preserves_hidden_and_saved_order() {
        let mut state = state(vec![
            session("c:1", "/a", 1),
            session("c:2", "/a", 2),
            session("c:3", "/a", 3),
            session("c:4", "/b", 4),
        ]);
        let saved = BTreeMap::from([
            ("/a".to_owned(), vec!["c:1".to_owned(), "c:hidden".to_owned(), "c:2".to_owned(), "c:3".to_owned()]),
            ("/b".to_owned(), vec!["c:4".to_owned()]),
        ]);
        let mut tabs = Tabs::new(saved, BTreeMap::new());
        assert_eq!(keys(&tabs, &state), ["c:1", "c:2", "c:3"]);

        // Move right: c:1 lands at c:2's place, keeping c:hidden before c:2.
        assert!(tabs.move_tab("c:1", "c:2", &state));
        assert_eq!(keys(&tabs, &state), ["c:2", "c:1", "c:3"]);
        assert_eq!(tabs.open["/a"], ["c:hidden", "c:2", "c:1", "c:3"]);

        // Move left: c:3 lands at c:2's place, keeping c:hidden ahead of c:3 and c:2.
        assert!(tabs.move_tab("c:3", "c:2", &state));
        assert_eq!(keys(&tabs, &state), ["c:3", "c:2", "c:1"]);
        assert_eq!(tabs.open["/a"], ["c:hidden", "c:3", "c:2", "c:1"]);

        // Onto itself, unknown key, or another folder: no change.
        assert!(!tabs.move_tab("c:2", "c:2", &state));
        assert!(!tabs.move_tab("c:missing", "c:2", &state));
        assert!(!tabs.move_tab("c:2", "c:missing", &state));
        assert!(!tabs.move_tab("c:hidden", "c:2", &state));
        assert!(!tabs.move_tab("c:1", "c:4", &state));
        assert!(!tabs.move_tab("c:4", "c:1", &state));
        assert_eq!(tabs.open["/a"], ["c:hidden", "c:3", "c:2", "c:1"]);

        // Order survives to_save -> new.
        let (saved_open, saved_last) = tabs.to_save(&state);
        assert_eq!(saved_open["/a"], ["c:hidden", "c:3", "c:2", "c:1"]);
        let restored = Tabs::new(saved_open, saved_last);
        assert_eq!(keys(&restored, &state), ["c:3", "c:2", "c:1"]);

        // Loading the hidden conversation reveals it in its preserved place.
        state.sessions.push(session("c:hidden", "/a", 0));
        assert_eq!(keys(&restored, &state), ["c:hidden", "c:3", "c:2", "c:1"]);
    }

    #[test]
    fn folder_names_come_from_either_separator() {
        assert_eq!(base_name("/Users/a/앱/"), "앱");
        assert_eq!(base_name(r"C:\work\app"), "app");
        assert_eq!(base_name("/"), "/");
    }
}
