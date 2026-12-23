//! `#[tauri::command]` wrappers, one file per area. They only hand their
//! arguments to `baton_core`; logic belongs there.

pub mod accounts;
pub mod agents;
pub mod attachments;
pub mod chat;
pub mod extensions;
pub mod files;
pub mod git;
pub mod guide;
pub mod history;
pub mod mcp;
pub mod migrate;
pub mod search;
pub mod tasks;
pub mod teams;
pub mod terminal;
pub mod window;
