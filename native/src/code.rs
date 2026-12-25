//! Which files and diffs are open in each folder, and what the side views and the editor tell each
//! other. The texts being edited belong to [`crate::code_view::CodeView`].

use std::collections::BTreeMap;

use baton_bridge::Work;
use gpui::{Context, EventEmitter};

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

    pub fn is_file(&self) -> bool {
        self.kind == DocKind::File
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
    /// Save the file in front.
    Save,
    /// Show or hide who wrote the cursor's line.
    ToggleBlame,
    /// Something went wrong that the user should read; the window shows it.
    Problem(String),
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

    /// Opens the document in the selected folder, or goes to its tab.
    pub fn open(&mut self, doc: Doc, place: Option<Place>, cx: &mut Context<Self>) {
        let Some(path) = self.folder.clone() else { return };
        let folder = self.folders.entry(path.clone()).or_default();
        if !folder.open.iter().any(|open| open.doc == doc) {
            let at = folder.front.as_ref().and_then(|front| folder.open.iter().position(|open| open.doc == *front));
            folder.open.insert(at.map_or(folder.open.len(), |at| at + 1), OpenDoc { doc: doc.clone(), dirty: false });
        }
        folder.front = Some(doc.clone());
        cx.notify();
        if let Some(place) = place {
            cx.emit(CodeEvent::Goto { folder: path, doc, place });
        }
    }

    /// Shows the conversation again; the tabs stay.
    pub fn show_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(folder) = self.folder.as_ref().and_then(|path| self.folders.get_mut(path))
            && let Some(front) = folder.front.take()
        {
            folder.behind = Some(front);
            cx.notify();
        }
    }

    /// Shows the document that was in front last, or else the last tab.
    pub fn show_doc(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.as_ref().and_then(|path| self.folders.get_mut(path)) else { return };
        if folder.front.is_none() {
            let behind = folder.behind.take().filter(|doc| folder.open.iter().any(|open| open.doc == *doc));
            folder.front = behind.or_else(|| Some(folder.open.last()?.doc.clone()));
            cx.notify();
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

    /// Closes the tab whatever its state and shows a neighbour if it was on screen.
    pub fn close_now(&mut self, folder: &str, doc: &Doc, cx: &mut Context<Self>) {
        let Some(folder) = self.folders.get_mut(folder) else { return };
        let Some(at) = folder.open.iter().position(|open| open.doc == *doc) else { return };
        folder.open.remove(at);
        if folder.front.as_ref() == Some(doc) {
            folder.front = folder.open.get(at).or(folder.open.last()).map(|open| open.doc.clone());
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

    pub fn reveal_in_tree(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(folder) = self.folder.clone() {
            cx.emit(CodeEvent::RevealInTree { folder, path: path.to_owned() });
        }
    }

    pub fn problem(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(CodeEvent::Problem(message.into()));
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
    use std::{path::PathBuf, prelude::v1::test};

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
            std::fs::write(path, text).unwrap();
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
}
