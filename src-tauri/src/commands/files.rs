//! The workspace file tree and editor.

use baton_core::files::{self, FileContent, FsEntry, FsError};

#[tauri::command]
pub async fn fs_list(root: String, dir: String) -> Result<Vec<FsEntry>, FsError> {
    files::fs_list(root, dir).await
}

#[tauri::command]
pub async fn fs_read(root: String, path: String) -> Result<FileContent, FsError> {
    files::fs_read(root, path).await
}

#[tauri::command]
pub async fn fs_write(root: String, path: String, text: String, expected_mtime: Option<u64>) -> Result<u64, FsError> {
    files::fs_write(root, path, text, expected_mtime).await
}

#[tauri::command]
pub async fn fs_stat(root: String, paths: Vec<String>) -> Result<Vec<Option<u64>>, FsError> {
    files::fs_stat(root, paths).await
}

#[tauri::command]
pub async fn fs_create_file(root: String, path: String) -> Result<(), FsError> {
    files::fs_create_file(root, path).await
}

#[tauri::command]
pub async fn fs_create_dir(root: String, path: String) -> Result<(), FsError> {
    files::fs_create_dir(root, path).await
}

#[tauri::command]
pub async fn fs_rename(root: String, from: String, to: String) -> Result<(), FsError> {
    files::fs_rename(root, from, to).await
}

#[tauri::command]
pub async fn fs_copy(root: String, from: String, to_dir: String) -> Result<String, FsError> {
    files::fs_copy(root, from, to_dir).await
}

#[tauri::command]
pub async fn fs_trash(root: String, path: String) -> Result<(), FsError> {
    files::fs_trash(root, path).await
}
