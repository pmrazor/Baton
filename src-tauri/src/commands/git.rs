//! Source control: the git panel, diff tabs and blame.

use baton_core::files::FsError;
use baton_core::git::{self, Branch, Commit, CommitFile, GitStatus};
use baton_core::gitblame::{self, BlameHunk};
use baton_core::gitdiff::{self, GitDiffTexts};

#[tauri::command]
pub async fn git_status(root: String) -> Result<GitStatus, String> {
    git::git_status(root).await
}

#[tauri::command]
pub async fn git_stage(root: String, paths: Vec<String>) -> Result<(), String> {
    git::git_stage(root, paths).await
}

#[tauri::command]
pub async fn git_unstage(root: String, paths: Vec<String>) -> Result<(), String> {
    git::git_unstage(root, paths).await
}

#[tauri::command]
pub async fn git_discard(root: String, paths: Vec<String>) -> Result<(), String> {
    git::git_discard(root, paths).await
}

#[tauri::command]
pub async fn git_commit(root: String, message: String, amend: bool) -> Result<String, String> {
    git::git_commit(root, message, amend).await
}

#[tauri::command]
pub async fn git_branches(root: String) -> Result<Vec<Branch>, String> {
    git::git_branches(root).await
}

#[tauri::command]
pub async fn git_checkout(root: String, branch: String, create: bool) -> Result<(), String> {
    git::git_checkout(root, branch, create).await
}

#[tauri::command]
pub async fn git_fetch(root: String) -> Result<(), String> {
    git::git_fetch(root).await
}

#[tauri::command]
pub async fn git_pull(root: String) -> Result<(), String> {
    git::git_pull(root).await
}

#[tauri::command]
pub async fn git_push(root: String) -> Result<(), String> {
    git::git_push(root).await
}

#[tauri::command]
pub async fn git_init(root: String) -> Result<(), String> {
    git::git_init(root).await
}

#[tauri::command]
pub async fn git_log(root: String, skip: Option<u32>, limit: Option<u32>) -> Result<Vec<Commit>, String> {
    git::git_log(root, skip, limit).await
}

#[tauri::command]
pub async fn git_commit_files(root: String, hash: String) -> Result<Vec<CommitFile>, String> {
    git::git_commit_files(root, hash).await
}

#[tauri::command]
pub async fn git_diff_commit_texts(
    root: String,
    hash: String,
    path: String,
    orig_path: Option<String>,
) -> Result<GitDiffTexts, String> {
    git::git_diff_commit_texts(root, hash, path, orig_path).await
}

#[tauri::command]
pub async fn git_branch_at(root: String, name: String, hash: String) -> Result<(), String> {
    git::git_branch_at(root, name, hash).await
}

#[tauri::command]
pub async fn git_refs_stamp(root: String) -> Result<String, String> {
    git::git_refs_stamp(root).await
}

#[tauri::command]
pub async fn git_diff_texts(root: String, path: String, staged: bool) -> Result<GitDiffTexts, FsError> {
    gitdiff::git_diff_texts(root, path, staged).await
}

#[tauri::command]
pub async fn git_blame(root: String, path: String) -> Result<Vec<BlameHunk>, FsError> {
    gitblame::git_blame(root, path).await
}
