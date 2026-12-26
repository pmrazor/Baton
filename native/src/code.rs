//! Which files and diffs are open in each folder, and what the side views and the editor tell each
//! other. The texts being edited belong to [`crate::code_view::CodeView`].

use std::{collections::BTreeMap, rc::Rc};

use baton_bridge::Work;
use gpui::{Context, EventEmitter};

use crate::{
    code_lsp::{LanguageCommand, PlaceList},
    terminal_panel::{Close, closing},
};

/// What a tab next to the conversations shows. `path` is relative to the folder, `/` separated.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Doc {
    pub path: String,
    pub kind: DocKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DocKind {
    File,
    /// `staged`: HEAD against the index; otherwise the index against the file on disk.
    Diff { staged: bool },
    /// What a commit did to the file.
    Commit { hash: String, orig_path: Option<String> },
    /// The page of an extension; `path` is its id, not a file.
    Extension,
    /// A tab view provided by a code extension; `path` is `<ext>/<view>/<key>`, not a file.
    ExtView { ext: String, view: String, key: String },
}

impl Doc {
    pub fn file(path: impl Into<String>) -> Self {
        Self { path: path.into(), kind: DocKind::File }
    }

    pub fn diff(path: impl Into<String>, staged: bool) -> Self {
        Self { path: path.into(), kind: DocKind::Diff { staged } }
    }

    pub fn commit(path: impl Into<String>, hash: impl Into<String>, orig_path: Option<String>) -> Self {
        Self { path: path.into(), kind: DocKind::Commit { hash: hash.into(), orig_path } }
    }

    pub fn extension(id: impl Into<String>) -> Self {
        Self { path: id.into(), kind: DocKind::Extension }
    }

    pub fn ext_view(ext: impl Into<String>, view: impl Into<String>, key: impl Into<String>) -> Self {
        let (ext, view, key) = (ext.into(), view.into(), key.into());
        let path = format!("{ext}/{view}/{key}");
        Self { path, kind: DocKind::ExtView { ext, view, key } }
    }

    pub fn is_file(&self) -> bool {
        self.kind == DocKind::File
    }

    /// Tabs that are not backed by a file or Git diff (extension pages and extension views).
    pub fn is_virtual(&self) -> bool {
        matches!(self.kind, DocKind::Extension | DocKind::ExtView { .. })
    }
}

/// A place in a file, counted from 1; `column` in characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenDoc {
    pub doc: Doc,
    pub dirty: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CodeEvent {
    /// Put the cursor here; the document is already the shown one.
    Goto { folder: String, doc: Doc, place: Place },
    /// The user wants to close a tab with unsaved changes. The editor asks and then calls [`Code::close_now`].
    AskClose { folder: String, doc: Doc },
    /// Show this path in the file tree. The window opens the tree first.
    RevealInTree { folder: String, path: String },
    /// Files or Git state of the folder may have changed: an agent worked, a file was saved, a Git
    /// command ran, or the window became active again. Views reload what they show.
    DiskChanged { folder: String },
    /// Files moved from one path to another, or a folder with everything below it.
    Moved { folder: String, from: String, to: String },
    /// The user saved a file in the editor.
    Saved { folder: String, path: String, added: u32, removed: u32 },
    /// Save the file in front.
    Save,
    /// Show or hide who wrote the cursor's line.
    ToggleBlame,
    /// Run a line or selection editing command on the file in front.
    Edit(crate::code_edit::EditCommand),
    /// Toggle soft wrap for the shown file's kind.
    ToggleWrap,
    /// Jump to the next or previous Git change in the shown file or diff.
    NextChange,
    PrevChange,
    /// Revert the Git change(s) under the cursor or selection in the shown file.
    RevertChange,
    /// Format the current selection or line in the shown file and send it to the active chat composer.
    SendSelectionToChat,
    /// Formatted code snippet ready to be inserted into the active chat composer.
    SendToChat(String),
    /// Something went wrong that the user should read; the window shows it.
    Problem(String),
    /// The same for something that is no error.
    Note(String),
    /// Run a command of the language servers on the shown file.
    Language(LanguageCommand),
    /// Places in the folder to choose from.
    Places(Rc<PlaceList>),
}

#[derive(Default)]
struct Folder {
    open: Vec<OpenDoc>,
    /// Shown instead of the conversation.
    front: Option<Doc>,
    /// What was, before the conversation was shown again.
    behind: Option<Doc>,
}

/// Observers are notified when the selected folder, the tabs, or the shown document change.
#[derive(Default)]
pub struct Code {
    pub work: Work,
    folder: Option<String>,
    folders: BTreeMap<String, Folder>,
    /// Set by user actions that open or focus a document so the shell moves focus to the editor.
    focus_doc: bool,
    /// Document opened most recently via [`Self::open`], consumed by `Frame` to show in the layout.
    opened: Option<Doc>,
    /// Set by [`Self::show_chat`], consumed by `Frame` so tests/callers using `code.show_chat` work.
    show_chat_requested: bool,
}

impl EventEmitter<CodeEvent> for Code {}

/// Whether `path` is `at` or below it.
pub fn is_within(path: &str, at: &str) -> bool {
    path.strip_prefix(at).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl Code {
    #[cfg(test)]
    pub fn new(work: Work) -> Self {
        Self { work, ..Self::default() }
    }

    /// The selected folder.
    pub fn folder(&self) -> Option<&str> {
        self.folder.as_deref()
    }

    pub fn set_folder(&mut self, folder: Option<String>, cx: &mut Context<Self>) {
        if folder != self.folder {
            self.folder = folder;
            cx.notify();
        }
    }

    /// The selected folder's tabs.
    pub fn docs(&self) -> &[OpenDoc] {
        self.current().map_or(&[], |folder| &folder.open)
    }

    /// The document on screen, unless the conversation is.
    pub fn front(&self) -> Option<&Doc> {
        self.current()?.front.as_ref()
    }

    /// Every open document of every folder.
    pub fn all(&self) -> impl Iterator<Item = (&str, &OpenDoc)> {
        self.folders.iter().flat_map(|(path, folder)| folder.open.iter().map(move |doc| (path.as_str(), doc)))
    }

    /// Open file paths (excluding diffs and commits) for `folder`, in tab order.
    pub fn folder_files(&self, folder: &str) -> Vec<String> {
        self.folders
            .get(folder)
            .map(|f| f.open.iter().filter(|o| o.doc.is_file()).map(|o| o.doc.path.clone()).collect())
            .unwrap_or_default()
    }

    /// Looks up the `OpenDoc` entries (with dirty flags) for `docs` in `folder`.
    pub(crate) fn open_entries(&self, folder: &str, docs: &[Doc]) -> Vec<OpenDoc> {
        let Some(open) = self.folders.get(folder).map(|f| &f.open) else {
            return Vec::new();
        };
        docs.iter()
            .filter_map(|doc| open.iter().find(|entry| entry.doc == *doc).cloned())
            .collect()
    }

    /// Restores saved file documents into `folder` without stealing focus or overwriting `front`.
    pub fn restore_files(&mut self, folder: &str, paths: Vec<String>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let entry = self.folders.entry(folder.to_owned()).or_default();
        let mut added = false;
        for path in paths {
            let doc = Doc::file(path);
            if !entry.open.iter().any(|open| open.doc == doc) {
                entry.open.push(OpenDoc { doc, dirty: false });
                added = true;
            }
        }
        if added {
            cx.notify();
        }
    }

    /// Restores saved extension view tabs into `folder` without stealing focus or overwriting `front`.
    pub fn restore_docs(&mut self, folder: &str, docs: Vec<Doc>, cx: &mut Context<Self>) {
        if docs.is_empty() {
            return;
        }
        let entry = self.folders.entry(folder.to_owned()).or_default();
        let mut added = false;
        for doc in docs {
            if !entry.open.iter().any(|open| open.doc == doc) {
                entry.open.push(OpenDoc { doc, dirty: false });
                added = true;
            }
        }
        if added {
            cx.notify();
        }
    }

    /// Open extension view tabs for `folder`, in tab order.
    pub fn folder_ext_views(&self, folder: &str) -> Vec<(String, String, String)> {
        self.folders
            .get(folder)
            .map(|f| {
                f.open
                    .iter()
                    .filter_map(|o| match &o.doc.kind {
                        DocKind::ExtView { ext, view, key } => Some((ext.clone(), view.clone(), key.clone())),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Closes every open `DocKind::ExtView` tab matching `predicate` across all folders.
    pub fn close_ext_views_where(&mut self, mut predicate: impl FnMut(&str, &str) -> bool, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        for folder in self.folders.values_mut() {
            let doomed: Vec<Doc> = folder
                .open
                .iter()
                .filter(|open| matches!(&open.doc.kind, DocKind::ExtView { ext, view, .. } if predicate(ext, view)))
                .map(|open| open.doc.clone())
                .collect();
            if doomed.is_empty() {
                continue;
            }
            let closed_front = folder.front.as_ref().is_some_and(|front| doomed.contains(front));
            let front_at = folder.front.as_ref().and_then(|front| folder.open.iter().position(|open| open.doc == *front));
            let removed_before = front_at.map_or(0, |at| folder.open[..at].iter().filter(|open| doomed.contains(&open.doc)).count());
            folder.open.retain(|open| !doomed.contains(&open.doc));
            if closed_front {
                let next_at = front_at.unwrap_or(0) - removed_before;
                folder.front = folder.open.get(next_at).or(folder.open.last()).map(|open| open.doc.clone());
            }
            if folder.behind.as_ref().is_some_and(|doc| doomed.contains(doc)) {
                folder.behind = None;
            }
            changed = true;
        }
        if changed {
            cx.notify();
        }
        changed
    }

    /// Updates `front` for the selected folder from the pane layout, without requesting focus.
    pub fn set_front(&mut self, front: Option<Doc>, cx: &mut Context<Self>) {
        let Some(path) = self.folder.clone() else { return };
        let folder = self.folders.entry(path).or_default();
        if folder.front != front {
            if let Some(prev) = folder.front.take()
                && front.is_none()
            {
                folder.behind = Some(prev);
            }
            folder.front = front;
            cx.notify();
        }
    }

    /// Returns the document most recently opened via [`Self::open`] and clears it.
    pub fn take_opened(&mut self) -> Option<Doc> {
        self.opened.take()
    }

    /// Returns whether [`Self::show_chat`] was called since last check and clears it.
    pub fn take_show_chat(&mut self) -> bool {
        std::mem::take(&mut self.show_chat_requested)
    }

    /// Opens the document in the selected folder, or goes to its tab.
    pub fn open(&mut self, doc: Doc, place: Option<Place>, cx: &mut Context<Self>) {
        let Some(path) = self.folder.clone() else { return };
        let folder = self.folders.entry(path.clone()).or_default();
        if !folder.open.iter().any(|open| open.doc == doc) {
            let at = folder.front.as_ref().and_then(|front| folder.open.iter().position(|open| open.doc == *front));
            folder.open.insert(at.map_or(folder.open.len(), |at| at + 1), OpenDoc { doc: doc.clone(), dirty: false });
        }
        folder.front = Some(doc.clone());
        self.opened = Some(doc.clone());
        self.focus_doc = true;
        cx.notify();
        if let Some(place) = place {
            cx.emit(CodeEvent::Goto { folder: path, doc, place });
        }
    }

    /// Moves an open document tab to another document's place in the selected folder.
    pub fn move_doc(&mut self, doc: &Doc, to_doc: &Doc, cx: &mut Context<Self>) -> bool {
        if doc == to_doc {
            return false;
        }
        let Some(folder) = self.folder.as_ref().and_then(|path| self.folders.get_mut(path)) else {
            return false;
        };
        let (Some(from), Some(to)) = (
            folder.open.iter().position(|open| open.doc == *doc),
            folder.open.iter().position(|open| open.doc == *to_doc),
        ) else {
            return false;
        };
        let entry = folder.open.remove(from);
        folder.open.insert(to, entry);
        cx.notify();
        true
    }

    /// Returns whether a document should receive keyboard focus and clears the request.
    pub fn take_focus(&mut self) -> bool {
        std::mem::take(&mut self.focus_doc)
    }

    /// Shows the conversation again; the tabs stay.
    #[cfg(test)]
    pub fn show_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(folder) = self.folder.as_ref().and_then(|path| self.folders.get_mut(path))
            && let Some(front) = folder.front.take()
        {
            folder.behind = Some(front);
            self.show_chat_requested = true;
            cx.notify();
        }
    }

    /// Shows the document that was in front last, or else the last tab.
    #[cfg(test)]
    pub fn show_doc(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.as_ref().and_then(|path| self.folders.get_mut(path)) else { return };
        if folder.front.is_none() {
            let behind = folder.behind.take().filter(|doc| folder.open.iter().any(|open| open.doc == *doc));
            folder.front = behind.or_else(|| Some(folder.open.last()?.doc.clone()));
            if folder.front.is_some() {
                cx.notify();
            }
        }
    }

    /// Closes the tab, after asking if it has unsaved changes.
    pub fn close(&mut self, doc: &Doc, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        if self.docs().iter().any(|open| open.doc == *doc && open.dirty) {
            cx.emit(CodeEvent::AskClose { folder, doc: doc.clone() });
        } else {
            self.close_now(&folder, doc, cx);
        }
    }

    /// The folder and open documents that `what` closes around `doc`, in tab order.
    pub(crate) fn closing_docs(&self, doc: &Doc, what: Close) -> Option<(String, Vec<OpenDoc>)> {
        let folder = self.folder.clone()?;
        let open = &self.folders.get(&folder)?.open;
        let at = open.iter().position(|entry| entry.doc == *doc)?;
        let docs = closing(open.len(), at, what).into_iter().map(|i| open[i].clone()).collect();
        Some((folder, docs))
    }

    /// Closes the tab whatever its state and shows a neighbour if it was on screen.
    pub fn close_now(&mut self, folder: &str, doc: &Doc, cx: &mut Context<Self>) {
        self.close_now_many(folder, std::slice::from_ref(doc), None, cx);
    }

    /// Closes `docs` in one step. When the front document closes, `prefer` wins if it stayed.
    pub fn close_now_many(&mut self, folder: &str, docs: &[Doc], prefer: Option<&Doc>, cx: &mut Context<Self>) {
        if docs.is_empty() {
            return;
        }
        let Some(folder) = self.folders.get_mut(folder) else { return };
        let front_at = folder.front.as_ref().and_then(|front| folder.open.iter().position(|open| open.doc == *front));
        let closed_front = folder.front.as_ref().is_some_and(|front| docs.contains(front));
        let removed_before = front_at.map_or(0, |at| folder.open[..at].iter().filter(|open| docs.contains(&open.doc)).count());
        let before = folder.open.len();
        folder.open.retain(|open| !docs.contains(&open.doc));
        if folder.open.len() == before {
            return;
        }
        if closed_front {
            let preferred = prefer.filter(|doc| folder.open.iter().any(|open| open.doc == **doc)).cloned();
            folder.front = preferred.or_else(|| {
                let next_at = front_at.unwrap_or(0) - removed_before;
                folder.open.get(next_at).or(folder.open.last()).map(|open| open.doc.clone())
            });
        }
        cx.notify();
    }

    pub fn set_dirty(&mut self, folder: &str, doc: &Doc, dirty: bool, cx: &mut Context<Self>) {
        let open = self.folders.get_mut(folder).and_then(|f| f.open.iter_mut().find(|open| open.doc == *doc));
        if let Some(open) = open.filter(|open| open.dirty != dirty) {
            open.dirty = dirty;
            cx.notify();
        }
    }

    /// Say this after renaming or moving something on disk: open tabs follow.
    pub fn moved(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let Some(path) = self.folder.clone() else { return };
        if let Some(folder) = self.folders.get_mut(&path) {
            let docs = folder.open.iter_mut().map(|open| &mut open.doc).chain(&mut folder.front);
            for doc in docs.filter(|doc| doc.is_file() && is_within(&doc.path, from)) {
                doc.path = format!("{to}{}", &doc.path[from.len()..]);
            }
        }
        cx.emit(CodeEvent::Moved { folder: path.clone(), from: from.to_owned(), to: to.to_owned() });
        cx.emit(CodeEvent::DiskChanged { folder: path });
        cx.notify();
    }

    /// Tells the views to look at the disk again.
    pub fn disk_changed(&mut self, folder: &str, cx: &mut Context<Self>) {
        cx.emit(CodeEvent::DiskChanged { folder: folder.to_owned() });
    }

    /// Announces that the user saved a file in the editor.
    pub fn saved(&mut self, folder: &str, path: &str, added: u32, removed: u32, cx: &mut Context<Self>) {
        cx.emit(CodeEvent::Saved { folder: folder.to_owned(), path: path.to_owned(), added, removed });
    }

    pub fn reveal_in_tree(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(folder) = self.folder.clone() {
            cx.emit(CodeEvent::RevealInTree { folder, path: path.to_owned() });
        }
    }

    pub fn problem(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(CodeEvent::Problem(message.into()));
    }

    pub fn note(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(CodeEvent::Note(message.into()));
    }

    /// Sends a formatted snippet from the editor to the shown conversation's composer.
    pub fn send_to_chat(&mut self, snippet: String, cx: &mut Context<Self>) {
        cx.emit(CodeEvent::SendToChat(snippet));
    }

    /// Forgets a folder that was removed from the list.
    pub fn forget(&mut self, folder: &str, cx: &mut Context<Self>) {
        if self.folders.remove(folder).is_some() {
            cx.notify();
        }
    }

    fn current(&self) -> Option<&Folder> {
        self.folders.get(self.folder.as_ref()?)
    }
}

/// For the tests of the views: a folder on disk that is gone afterwards, and a [`Code`] on it whose
/// commands finish at once.
#[cfg(test)]
pub mod tests {
    use super::*;
    use gpui::{AppContext as _, Entity, TestAppContext};
    use std::{path::PathBuf, prelude::v1::test, time::Duration};

    pub struct TempFolder(pub PathBuf);

    impl TempFolder {
        /// `files`: path and text.
        pub fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let dir = std::env::temp_dir().join(format!("baton-native-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let this = Self(dir.canonicalize().unwrap());
            files.iter().for_each(|(path, text)| this.write(path, text));
            this
        }

        pub fn path(&self) -> &str {
            self.0.to_str().unwrap()
        }

        pub fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let modified = |path: &PathBuf| std::fs::metadata(path).and_then(|meta| meta.modified()).ok();
            let before = modified(&path);
            std::fs::write(&path, text).unwrap();
            // The clock of Windows' files moves in steps of up to 16 ms; the app goes by the time.
            if let Some(before) = before.filter(|before| modified(&path).is_some_and(|now| now < *before + Duration::from_millis(20))) {
                let file = std::fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(before + Duration::from_secs(1)).unwrap();
            }
        }

        pub fn read(&self, path: &str) -> String {
            std::fs::read_to_string(self.0.join(path)).unwrap()
        }

        /// Runs git in the folder, with a name and without the user's settings.
        pub fn git(&self, args: &[&str]) {
            let mut git = std::process::Command::new("git");
            git.arg("-C").arg(&self.0).args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
            let done = git.args(["-c", "commit.gpgsign=false"]).args(args).output().unwrap();
            assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn code_on(folder: &TempFolder, cx: &mut TestAppContext) -> Entity<Code> {
        let path = folder.path().to_owned();
        cx.new(|cx| {
            let mut code = Code::new(Work::inline());
            code.set_folder(Some(path), cx);
            code
        })
    }

    #[gpui::test]
    fn tabs_open_next_to_the_shown_one_and_close_to_a_neighbour(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tabs", &[]);
        let code = code_on(&folder, cx);
        let paths = |code: &Code| code.docs().iter().map(|open| open.doc.path.clone()).collect::<Vec<_>>();
        code.update(cx, |code, cx| {
            for path in ["a", "b", "src/c"] {
                code.open(Doc::file(path), None, cx);
            }
            code.open(Doc::file("a"), None, cx);
            code.open(Doc::diff("a", true), None, cx);
            assert_eq!(paths(code), ["a", "a", "b", "src/c"]);
            code.close(&Doc::diff("a", true), cx);
            assert_eq!(code.front(), Some(&Doc::file("b")));

            code.moved("src", "lib", cx);
            assert_eq!(paths(code), ["a", "b", "lib/c"]);

            code.set_dirty(folder.path(), &Doc::file("b"), true, cx);
            code.close(&Doc::file("b"), cx);
            assert_eq!(code.docs().len(), 3, "asks first");
            code.close_now(folder.path(), &Doc::file("b"), cx);
            assert_eq!(code.front(), Some(&Doc::file("lib/c")));

            code.show_chat(cx);
            assert_eq!((code.front(), code.docs().len()), (None, 2));
        });
    }

    #[gpui::test]
    fn closing_many_docs_picks_prefer_or_neighbour(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tabs-many", &[]);
        let code = code_on(&folder, cx);
        let docs = [Doc::file("a"), Doc::diff("b", false), Doc::file("c"), Doc::file("d")];
        let remaining = |code: &Code| code.docs().iter().map(|open| open.doc.clone()).collect::<Vec<_>>();
        code.update(cx, |code, cx| {
            for doc in &docs {
                code.open(doc.clone(), None, cx);
            }
            let picked = |doc: &Doc, what| code.closing_docs(doc, what).unwrap().1.into_iter().map(|o| o.doc).collect::<Vec<_>>();
            assert_eq!(picked(&docs[1], Close::One), [docs[1].clone()]);
            assert_eq!(picked(&docs[1], Close::Left), [docs[0].clone()]);
            assert_eq!(picked(&docs[1], Close::Right), [docs[2].clone(), docs[3].clone()]);
            assert_eq!(picked(&docs[1], Close::Others), [docs[0].clone(), docs[2].clone(), docs[3].clone()]);
            assert_eq!(picked(&docs[1], Close::All), docs);
            assert!(code.closing_docs(&Doc::file("missing"), Close::One).is_none());

            // Prefer wins when front closes and preferred tab stayed.
            code.open(docs[0].clone(), None, cx);
            code.close_now_many(folder.path(), &[docs[0].clone(), docs[2].clone()], Some(&docs[3]), cx);
            assert_eq!(remaining(code), [docs[1].clone(), docs[3].clone()]);
            assert_eq!(code.front(), Some(&docs[3]));

            // Closing a non-front doc keeps front untouched.
            code.close_now_many(folder.path(), &[docs[1].clone()], None, cx);
            assert_eq!(remaining(code), [docs[3].clone()]);
            assert_eq!(code.front(), Some(&docs[3]));

            // Neighbour fallback after accounting for removed_before.
            code.open(docs[0].clone(), None, cx);
            code.open(docs[1].clone(), None, cx);
            code.open(docs[2].clone(), None, cx);
            code.close_now_many(folder.path(), &[docs[0].clone(), docs[2].clone()], Some(&docs[0]), cx);
            assert_eq!(remaining(code), [docs[3].clone(), docs[1].clone()]);
            assert_eq!(code.front(), Some(&docs[1]));

            // Stale doc list is a no-op.
            code.close_now_many(folder.path(), &[Doc::file("missing")], None, cx);
            assert_eq!(remaining(code), [docs[3].clone(), docs[1].clone()]);
        });
    }

    #[gpui::test]
    fn moving_docs_reorders_and_keeps_front_behind_and_dirty(cx: &mut TestAppContext) {
        let folder = TempFolder::new("tabs-move", &[]);
        let code = code_on(&folder, cx);
        let docs = [Doc::file("a"), Doc::diff("b", false), Doc::file("c")];
        let remaining = |code: &Code| code.docs().iter().map(|open| (open.doc.clone(), open.dirty)).collect::<Vec<_>>();
        code.update(cx, |code, cx| {
            for doc in &docs {
                code.open(doc.clone(), None, cx);
            }
            code.set_dirty(folder.path(), &docs[0], true, cx);
            code.open(docs[1].clone(), None, cx);
            assert_eq!(code.front(), Some(&docs[1]));

            // Move right: a -> c.
            assert!(code.move_doc(&docs[0], &docs[2], cx));
            assert_eq!(remaining(code), [(docs[1].clone(), false), (docs[2].clone(), false), (docs[0].clone(), true)]);
            assert_eq!(code.front(), Some(&docs[1]));

            // Move left: a -> b.
            assert!(code.move_doc(&docs[0], &docs[1], cx));
            assert_eq!(remaining(code), [(docs[0].clone(), true), (docs[1].clone(), false), (docs[2].clone(), false)]);
            assert_eq!(code.front(), Some(&docs[1]));

            // Moving while chat is in front preserves `behind`.
            code.show_chat(cx);
            assert_eq!(code.front(), None);
            assert!(code.move_doc(&docs[2], &docs[0], cx));
            assert_eq!(remaining(code), [(docs[2].clone(), false), (docs[0].clone(), true), (docs[1].clone(), false)]);
            code.show_doc(cx);
            assert_eq!(code.front(), Some(&docs[1]));

            // Onto itself or unknown doc: no-op.
            assert!(!code.move_doc(&docs[1], &docs[1], cx));
            assert!(!code.move_doc(&Doc::file("missing"), &docs[1], cx));
            assert!(!code.move_doc(&docs[1], &Doc::file("missing"), cx));
        });
    }
}
