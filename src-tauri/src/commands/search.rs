//! Text search and the file list.

use baton_core::files::FsError;
use baton_core::search::{self, SearchOptions, SearchResult};

#[tauri::command]
pub async fn search_text(root: String, query: String, opts: SearchOptions) -> Result<SearchResult, FsError> {
    search::search_text(root, query, opts).await
}

#[tauri::command]
pub async fn list_files(root: String, limit: Option<usize>) -> Result<Vec<String>, FsError> {
    search::list_files(root, limit).await
}
