//! Files, search and Git of a folder. Everything blocks, so it runs on the backend's blocking threads.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use baton_core::attachments;
use baton_core::edit_history::{self, EditEntry, LoadedHistory};
use baton_core::files::{self, FileContent, FsEntry, FsError};
use baton_core::git::{self, Branch, Commit, CommitFile, GitStatus};
use baton_core::gitblame::{self, BlameHunk};
use baton_core::gitdiff::{self, GitDiffTexts};
use baton_core::search::{
    self, ReplacePreviewCount, ReplaceRequest, ReplaceResult, SearchOptions, SearchResult, SingleMatchTarget,
    UndoEntry, UndoResult,
};
use tokio::runtime::Handle;

use crate::SHUTDOWN_MESSAGE;
use crate::watch::FolderWatch;

type WatchFn = Arc<dyn Fn(&str) -> Option<FolderWatch> + Send + Sync>;

/// Commands on folders; from [`crate::Backend::work`]. Paths are relative to `root`, `/` separated.
/// The futures can be awaited from any executor and fail once the backend has shut down.
#[derive(Clone, Default)]
pub struct Work {
    handle: Option<Handle>,
    watch_override: Option<WatchFn>,
}

impl Work {
    pub(crate) fn new(handle: Handle) -> Self {
        Self { handle: Some(handle), watch_override: None }
    }

    /// Runs every command right where it is called. For tests on temporary folders, and the demo.
    pub fn inline() -> Self {
        Self::default()
    }

    /// Like [`Work::inline`], with a custom watcher factory for tests.
    pub fn with_watch(watch: impl Fn(&str) -> Option<FolderWatch> + Send + Sync + 'static) -> Self {
        Self { handle: None, watch_override: Some(Arc::new(watch)) }
    }

    /// Watches `root` for outside file and Git changes, or `None` for [`Work::inline`].
    pub fn watch(&self, root: &str) -> Option<FolderWatch> {
        if let Some(watch) = &self.watch_override {
            return watch(root);
        }
        self.handle.as_ref()?;
        Some(FolderWatch::start(PathBuf::from(root)))
    }

    fn run<T, E, F>(
        &self,
        stopped: fn(String) -> E,
        work: F,
    ) -> impl Future<Output = Result<T, E>> + Send + use<T, E, F>
    where
        T: Send + 'static,
        E: Send + 'static,
        F: FnOnce() -> Result<T, E> + Send + 'static,
    {
        let (tx, rx) = async_channel::bounded(1);
        let work = move || {
            let _ = tx.try_send(work());
        };
        match &self.handle {
            Some(handle) => drop(handle.spawn_blocking(work)),
            None => work(),
        }
        async move { rx.recv().await.unwrap_or_else(|_| Err(stopped(SHUTDOWN_MESSAGE.into()))) }
    }

    fn fs<T, F>(&self, work: F) -> impl Future<Output = Result<T, FsError>> + Send + use<T, F>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, FsError> + Send + 'static,
    {
        self.run(|message| FsError { kind: "io", message }, work)
    }

    fn git<T, F>(&self, work: F) -> impl Future<Output = Result<T, String>> + Send + use<T, F>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, String> + Send + 'static,
    {
        self.run(|message| message, work)
    }
}

/// `name(&self, root, …)`: clones the arguments and runs the function of the same shape in core.
macro_rules! commands {
    ($via:ident, $error:ty: $($(#[$doc:meta])* $name:ident($($arg:ident: $kind:ident),*) -> $out:ty = $call:expr;)*) => {
        impl Work {$(
            $(#[$doc])*
            pub fn $name(&self, root: &str, $($arg: arg!($kind)),*) -> impl Future<Output = Result<$out, $error>> + Send + use<> {
                let root = root.to_owned();
                $(let $arg = own!($kind, $arg);)*
                self.$via(move || $call(&root, $(pass!($kind, $arg)),*))
            }
        )*}
    };
}
macro_rules! arg {
    (text) => { &str };
    (texts) => { &[String] };
    (maybe) => { Option<&str> };
    (flag) => { bool };
    (count) => { u32 };
    (time) => { Option<u64> };
}
macro_rules! own {
    (text, $v:ident) => { $v.to_owned() };
    (texts, $v:ident) => { $v.to_vec() };
    (maybe, $v:ident) => { $v.map(str::to_owned) };
    ($kind:ident, $v:ident) => { $v };
}
macro_rules! pass {
    (text, $v:ident) => { &$v };
    (texts, $v:ident) => { &$v };
    (maybe, $v:ident) => { $v.as_deref() };
    ($kind:ident, $v:ident) => { $v };
}

commands! { fs, FsError:
    /// One level, folders first. `dir` is empty for the root.
    list_dir(dir: text) -> Vec<FsEntry> = files::list_dir;
    read_file(path: text) -> FileContent = files::read_file;
    /// Returns the new modification time. Fails with kind `conflict` if the file isn't as old as `expected_mtime`.
    write_file(path: text, text: text, expected_mtime: time) -> u64 = files::write_file;
    /// The modification time of each path, `None` for one that is gone.
    stat_files(paths: texts) -> Vec<Option<u64>> = files::stat_files;
    /// Validates that `dir` (empty = root) stays inside `root` and is an existing directory.
    validate_dir(dir: text) -> () = |root: &str, dir: &str| files::resolve_existing_dir(root, dir).map(|_| ());
    create_file(path: text) -> () = files::create_file;
    create_dir(path: text) -> () = files::create_dir;
    rename(from: text, to: text) -> () = files::rename_entry;
    /// Copies into the folder `to_dir` and returns the new path.
    copy(from: text, to_dir: text) -> String = files::copy_entry;
    trash(path: text) -> () = files::trash_entry;
    /// HEAD against the index (`staged`), or the index against the file on disk.
    git_diff_texts(path: text, staged: flag) -> GitDiffTexts = gitdiff::diff_texts;
    git_blame(path: text) -> Vec<BlameHunk> = gitblame::blame;
}

commands! { git, String:
    git_status() -> GitStatus = git::status;
    git_stage(paths: texts) -> () = git::stage;
    git_unstage(paths: texts) -> () = git::unstage;
    git_discard(paths: texts) -> () = git::discard;
    git_commit(message: text, amend: flag) -> String = git::commit;
    git_branches() -> Vec<Branch> = git::branches;
    git_checkout(branch: text, create: flag) -> () = git::checkout;
    git_branch_at(name: text, hash: text) -> () = git::branch_at;
    git_fetch() -> () = git::fetch;
    git_pull() -> () = git::pull;
    git_push() -> () = git::push;
    git_init() -> () = git::init;
    git_log(skip: count, limit: count) -> Vec<Commit> = git::log;
    git_commit_files(hash: text) -> Vec<CommitFile> = git::commit_files;
    /// A file in `hash`'s first parent and in `hash`.
    git_diff_commit_texts(hash: text, path: text, orig_path: maybe) -> GitDiffTexts = git::diff_commit_texts;
    /// Changes whenever a branch, tag or HEAD moves.
    git_refs_stamp() -> String = git::refs_stamp;
}

impl Work {
    /// Stops the search that is still running.
    pub fn search(
        &self,
        root: &str,
        query: &str,
        options: SearchOptions,
    ) -> impl Future<Output = Result<SearchResult, FsError>> + Send + use<> {
        let (root, query) = (root.to_owned(), query.to_owned());
        self.fs(move || search::search_text_blocking(&root, &query, &options))
    }

    /// Counts every match in `root` without the display limit, skipping excluded dirty files.
    pub fn count_replace(
        &self,
        root: &str,
        req: ReplaceRequest,
    ) -> impl Future<Output = Result<ReplacePreviewCount, FsError>> + Send + use<> {
        let root = root.to_owned();
        self.fs(move || search::count_replace_blocking(&root, &req))
    }

    /// Replaces every match across `root` without the display limit, skipping excluded dirty files.
    pub fn replace_all(
        &self,
        root: &str,
        req: ReplaceRequest,
    ) -> impl Future<Output = Result<ReplaceResult, FsError>> + Send + use<> {
        let root = root.to_owned();
        self.fs(move || search::replace_all_blocking(&root, &req))
    }

    /// Replaces every match in one file, skipping it when in `req.excluded_paths`.
    pub fn replace_in_file(
        &self,
        root: &str,
        path: &str,
        req: ReplaceRequest,
    ) -> impl Future<Output = Result<ReplaceResult, FsError>> + Send + use<> {
        let (root, path) = (root.to_owned(), path.to_owned());
        self.fs(move || search::replace_in_file_blocking(&root, &path, &req))
    }

    /// Replaces a single verified match in one file.
    pub fn replace_match(
        &self,
        root: &str,
        path: &str,
        req: ReplaceRequest,
        target: SingleMatchTarget,
    ) -> impl Future<Output = Result<ReplaceResult, FsError>> + Send + use<> {
        let (root, path) = (root.to_owned(), path.to_owned());
        self.fs(move || search::replace_match_blocking(&root, &path, &req, &target))
    }

    /// Restores the files of the last replacement when their disk contents still match.
    pub fn undo_replace(
        &self,
        root: &str,
        entries: Vec<UndoEntry>,
        excluded_paths: Vec<String>,
    ) -> impl Future<Output = Result<UndoResult, FsError>> + Send + use<> {
        let root = root.to_owned();
        self.fs(move || search::undo_replace_blocking(&root, &entries, &excluded_paths))
    }

    /// Every file that isn't ignored, sorted by name.
    pub fn list_files(&self, root: &str) -> impl Future<Output = Result<Vec<String>, FsError>> + Send + use<> {
        let root = root.to_owned();
        self.fs(move || search::list_files_in(&root, None))
    }

    /// Keeps a pasted image, which has no file of its own, in the folder's `.baton/attachments`. Returns its path.
    pub fn save_attachment(
        &self,
        root: &str,
        name: &str,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<String, String>> + Send + use<> {
        let (root, name) = (root.to_owned(), name.to_owned());
        self.run(|message| message, move || attachments::save_attachment_bytes(&root, &name, &bytes))
    }

    /// Reads `<root>/.baton/edit-history.json`. Missing or malformed files yield an empty list.
    pub fn load_edit_history(
        &self,
        root: &str,
    ) -> impl Future<Output = Result<LoadedHistory, String>> + Send + use<> {
        let root = root.to_owned();
        self.run(|message| message, move || edit_history::load(&root))
    }

    /// Atomically writes `<root>/.baton/edit-history.json` unless a newer-version file exists.
    pub fn save_edit_history(
        &self,
        root: &str,
        entries: Vec<EditEntry>,
    ) -> impl Future<Output = Result<(), String>> + Send + use<> {
        let root = root.to_owned();
        self.run(|message| message, move || edit_history::save(&root, &entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_run_inline_and_on_the_backend() {
        let dir = std::env::temp_dir().join(format!("baton-work-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.to_str().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        for work in [Work::inline(), Work::new(runtime.handle().clone())] {
            let name = if work.handle.is_some() { "b.txt" } else { "a.txt" };
            runtime.block_on(async {
                work.create_file(root, name).await.unwrap();
                let mtime = work.read_file(root, name).await.unwrap().mtime;
                work.write_file(root, name, "hello", Some(mtime)).await.unwrap();
                assert_eq!(work.write_file(root, name, "x", Some(1)).await.unwrap_err().kind, "conflict");
                assert_eq!(work.list_files(root).await.unwrap().last().unwrap(), name);
                let found = work.search(root, "hello", SearchOptions::default()).await.unwrap();
                assert_eq!(found.files.last().unwrap().path, name);
                let image = work.save_attachment(root, "그림 1.png", vec![1, 2]).await.unwrap();
                assert_eq!(std::fs::read(image).unwrap(), [1, 2]);
            });
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
