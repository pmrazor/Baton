//! When conversations are written to disk, like `src/sessionSaver.ts`: a save writes the whole
//! transcript, so a running conversation is saved every few seconds and an idle one shortly after it
//! changed, with one disk operation at a time per conversation. Bookkeeping only; `store.rs` does the work.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use baton_model::{ChatItem, Session};

/// Delay after the last change of an idle conversation, or the end of its turn.
pub const IDLE_SAVE: Duration = Duration::from_millis(800);
/// Least time between two saves of a running conversation.
pub const BUSY_SAVE: Duration = Duration::from_secs(5);
/// Main-thread time one step of copying a conversation may take.
const COPY_BUDGET: Duration = Duration::from_millis(1);
/// After this many steps the rest is copied at once, in case changes keep undoing the copy.
const MAX_COPY_STEPS: usize = 200;

#[derive(Default)]
enum Op {
    #[default]
    None,
    /// Being copied or serialised; nothing was handed to the disk yet.
    Copying { items: Vec<ChatItem>, steps: usize },
    Disk,
}

#[derive(Default)]
struct Entry {
    /// First and latest change not saved yet.
    dirty: Option<(Instant, Instant)>,
    busy: bool,
    /// To be saved without the usual delay.
    hurried: bool,
    last_start: Option<Instant>,
    op: Op,
    failed: bool,
    /// Folder to delete the file from once the running operation is done.
    delete_from: Option<String>,
    /// `(folder, key)` of the file this conversation had under its old key, deleted after the first save.
    replaces: Option<(String, String)>,
}

impl Entry {
    fn due(&self) -> Option<Instant> {
        let (first, last) = self.dirty.filter(|_| matches!(self.op, Op::None))?;
        Some(match self.last_start {
            _ if self.hurried => first,
            _ if !self.busy => (last + IDLE_SAVE).min(first + BUSY_SAVE),
            Some(start) => (first + IDLE_SAVE).max(start + BUSY_SAVE),
            None => first + IDLE_SAVE,
        })
    }
}

pub enum CopyStep {
    More,
    Done(Box<Session>),
}

fn may_save(only: &Option<HashSet<String>>, key: &str) -> bool {
    only.as_ref().is_none_or(|only| only.contains(key))
}

#[derive(Default)]
pub struct Saver {
    entries: HashMap<String, Entry>,
    deleted: HashSet<String>,
    /// While an import writes files: only these conversations are saved.
    only: Option<HashSet<String>>,
}

impl Saver {
    /// The conversation changed; `items_from` is the first changed item, if any did.
    pub fn changed(&mut self, session: &Session, items_from: Option<usize>, now: Instant) {
        let entry = self.entries.entry(session.key.clone()).or_default();
        let first = entry.dirty.map_or(now, |(first, _)| first);
        entry.dirty = Some((first, now));
        entry.busy = session.busy;
        if let (Op::Copying { items, .. }, Some(from)) = (&mut entry.op, items_from) {
            items.truncate(from);
        }
    }

    pub fn next_due(&self) -> Option<Instant> {
        self.entries.iter().filter(|(key, _)| may_save(&self.only, key)).filter_map(|(_, e)| e.due()).min()
    }

    /// Conversations to save now; each must be copied with [`Self::copy_step`] and end in [`Self::finished`].
    pub fn start_due(&mut self, now: Instant) -> Vec<String> {
        let only = &self.only;
        let due = self.entries.iter_mut().filter(|(key, e)| may_save(only, key) && e.due().is_some_and(|due| due <= now));
        due.map(|(key, entry)| {
            entry.op = Op::Copying { items: Vec::new(), steps: 0 };
            entry.hurried = false;
            entry.last_start = Some(now);
            key.clone()
        })
        .collect()
    }

    /// Copies a bit more. Cloning is as costly as serialising, so a long conversation takes several frames.
    pub fn copy_step(&mut self, session: &mut Session) -> Option<CopyStep> {
        let entry = self.entries.get_mut(&session.key)?;
        let Op::Copying { items, steps } = &mut entry.op else { return None };
        *steps += 1;
        let started = Instant::now();
        while let Some(item) = session.items.get(items.len()) {
            if *steps < MAX_COPY_STEPS && started.elapsed() > COPY_BUDGET {
                return Some(CopyStep::More);
            }
            items.push(item.clone());
        }
        let copied = std::mem::take(items);
        entry.dirty = None;
        let live = std::mem::take(&mut session.items);
        let copy = Session { items: copied, ..session.clone() };
        session.items = live;
        Some(CopyStep::Done(Box::new(copy)))
    }

    /// The copy goes to the disk now. False when the conversation was deleted meanwhile.
    pub fn writing(&mut self, key: &str) -> bool {
        let Some(entry) = self.entries.get_mut(key).filter(|e| e.delete_from.is_none()) else { return false };
        entry.op = Op::Disk;
        true
    }

    /// The operation is over. Returns a file to delete next, as `(folder, key)`.
    /// A failed save is retried with the next change, or when the app quits.
    pub fn finished(&mut self, key: &str, ok: bool) -> Option<(String, String)> {
        let entry = self.entries.get_mut(key)?;
        entry.op = Op::None;
        entry.failed = !ok;
        if let Some(folder) = entry.delete_from.take() {
            entry.op = Op::Disk;
            return Some((folder, key.to_owned()));
        }
        if ok { entry.replaces.take() } else { None }
    }

    /// Forgets a deleted conversation. Returns the files that can be deleted right away; the one
    /// being written follows from [`Self::finished`].
    pub fn remove(&mut self, folder: String, key: &str) -> Vec<(String, String)> {
        self.deleted.insert(key.to_owned());
        let entry = self.entries.entry(key.to_owned()).or_default();
        entry.dirty = None;
        entry.failed = false;
        let mut files: Vec<_> = entry.replaces.take().into_iter().collect();
        if matches!(entry.op, Op::None) {
            entry.op = Op::Disk;
            files.push((folder, key.to_owned()));
        } else {
            entry.delete_from = Some(folder);
        }
        files
    }

    /// The conversation goes on under a new key; its old file stays until the new one is written.
    pub fn renamed(&mut self, folder: String, old: &str, new: &str) {
        self.deleted.insert(old.to_owned());
        if let Some(entry) = self.entries.get_mut(old) {
            entry.dirty = None;
            entry.failed = false;
        }
        self.entries.entry(new.to_owned()).or_default().replaces = Some((folder, old.to_owned()));
    }

    /// Whether the user deleted this conversation (its file may still be around for a moment).
    pub fn is_deleted(&self, key: &str) -> bool {
        self.deleted.contains(key)
    }

    /// Whether the disk lacks the latest version.
    pub fn is_unsaved(&self, key: &str) -> bool {
        let unsaved = |e: &Entry| e.dirty.is_some() || e.failed || matches!(e.op, Op::Copying { .. });
        self.entries.get(key).is_some_and(unsaved)
    }

    // ---- imports, which write the files of conversations ----

    /// Everything unsaved is due now.
    pub fn hurry(&mut self) {
        for entry in self.entries.values_mut().filter(|entry| entry.dirty.is_some()) {
            entry.hurried = true;
        }
    }

    /// Whether the files of all but these conversations are as they will be: saved, deleted, or given up.
    pub fn is_settled(&self, except: &HashSet<String>) -> bool {
        let settled = |e: &Entry| e.dirty.is_none() && matches!(e.op, Op::None);
        self.entries.iter().all(|(key, entry)| settled(entry) || except.contains(key))
    }

    /// Conversations whose file isn't as it will be.
    pub fn unsettled(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().filter(|(_, e)| e.dirty.is_some() || e.failed || !matches!(e.op, Op::None)).map(|(key, _)| key)
    }

    /// Until [`Self::release`], only these conversations are saved.
    pub fn hold_others(&mut self, only: HashSet<String>) {
        self.only = Some(only);
    }

    pub fn release(&mut self) {
        self.only = None;
    }

    /// Something else wrote the conversation's file, which counts now, also if it was deleted before.
    pub fn rewritten(&mut self, key: &str) {
        self.deleted.remove(key);
        self.entries.remove(key);
    }

    /// The file of a deleted conversation is gone.
    pub fn file_deleted(&mut self, key: &str) {
        if self.deleted.contains(key) {
            self.entries.remove(key);
        }
    }

    /// Deletions that were still waiting for something.
    pub fn waiting_deletions(&mut self) -> Vec<(String, String)> {
        let waiting = |(key, entry): (&String, &mut Entry)| {
            let own = entry.delete_from.take().map(|folder| (folder, key.clone()));
            own.into_iter().chain(entry.replaces.take())
        };
        self.entries.iter_mut().flat_map(waiting).collect()
    }
}
