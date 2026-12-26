//! The messages between Baton and the helper process, one JSON object per line.
//!
//! The helper only runs scripts. Whether an extension may do something is decided by Baton, for each
//! [`ToApp::Request`]: the helper is not trusted.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A longer line ends the connection.
pub const MAX_LINE: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ToHost {
    /// Runs the script in an engine of its own. Starting one that runs restarts it.
    Start { ext: String, script: String, folder: Option<Folder> },
    Stop { ext: String },
    /// Another folder was opened, or none.
    Folder { ext: String, folder: Option<Folder> },
    /// Answered by [`ToApp::Reply`] with the same id.
    Call { id: u64, ext: String, call: Call },
    /// The answer to a [`ToApp::Request`].
    Reply { id: u64, result: Result<Value, String> },
}

/// All that an extension without permissions learns about the folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Call {
    /// What the view shows now; the reply is a [`crate::page::Page`]. `key` and `params`: see [`crate::page::OpenView`].
    View { view: String, key: String, params: Value },
    Command { command: String, args: Value },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ToApp {
    /// The script ran to its end; calls are answered from now on.
    Started { ext: String },
    /// It ended without being asked to; `error` is for the user and the log.
    Stopped { ext: String, error: String },
    Reply { id: u64, result: Result<Value, String> },
    /// The script asks Baton for something, e.g. `ui.toast`; answered by [`ToHost::Reply`].
    Request { id: u64, ext: String, method: String, params: Value },
    Log { ext: String, level: Level, text: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Level {
    Info,
    Warn,
    Error,
}
