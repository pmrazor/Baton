//! What the Tauri app's window kept in localStorage, in the shapes of `ui.json` and `prefs.json`.
//! Only fills in what is missing; the lists of folders are joined.

use std::collections::BTreeMap;

use baton_core::move_in::Opened;
use serde_json::{Map, Value, json};

use crate::{
    commands, notify,
    recent_folders::{self, MAX_RECENT_FOLDERS, same_folder},
    settings_extensions, themes,
};

/// Raw localStorage strings by key.
pub type Values = BTreeMap<String, String>;
type Object = Map<String, Value>;

/// Each agent's launch options have a key of their own: `baton.launch.<agent>`.
const LAUNCH: &str = "baton.launch";

/// The value, which that app stored as JSON; `Null` without a usable one.
fn json_of(values: &Values, key: &str) -> Value {
    values.get(key).and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_default()
}

fn text_of(values: &Values, key: &str) -> Option<String> {
    json_of(values, key).as_str().filter(|text| !text.is_empty()).map(str::to_owned)
}

fn texts(value: &Value) -> Vec<String> {
    let texts = value.as_array().into_iter().flatten().filter_map(Value::as_str);
    texts.filter(|text| !text.is_empty()).map(str::to_owned).collect()
}

fn fill(object: &mut Object, key: &str, value: Option<Value>) {
    if let Some(value) = value
        && object.get(key).is_none_or(Value::is_null)
    {
        object.insert(key.to_owned(), value);
    }
}

/// `list` and the folders of `more` it doesn't have.
fn join_folders(mut list: Vec<String>, more: Vec<String>) -> Vec<String> {
    for folder in more {
        if !list.iter().any(|known| same_folder(known, &folder)) {
            list.push(folder);
        }
    }
    list
}

/// What was open there. Like that app, takes the first folder if the selected one isn't in its list.
pub fn opened(values: &Values) -> Opened {
    let folders = texts(&json_of(values, "baton.workspaces"));
    let folder = text_of(values, "baton.workspace").filter(|folder| folders.contains(folder));
    Opened { folder: folder.or_else(|| folders.into_iter().next()), active: text_of(values, "baton.activeSession") }
}

/// Launch options by agent. Values that aren't strings are left out.
fn launch(values: &Values) -> Object {
    let whole = json_of(values, LAUNCH);
    let whole = whole.as_object().into_iter().flatten().map(|(agent, options)| (agent.clone(), options.clone()));
    let single = values.keys().filter_map(|key| {
        let agent = key.strip_prefix(LAUNCH)?.strip_prefix('.')?;
        Some((agent.to_owned(), json_of(values, key)))
    });
    let mut launch = Object::new();
    for (agent, options) in whole.chain(single) {
        let options = options.as_object().into_iter().flatten().filter(|(_, value)| value.is_string());
        let options: Object = options.map(|(key, value)| (key.clone(), value.clone())).collect();
        if !agent.is_empty() && !options.is_empty() {
            launch.insert(agent, options.into());
        }
    }
    launch
}

/// Into the content of `ui.json` (see `store_ui.rs`).
pub fn merge_ui(ui: &mut Object, values: &Values) {
    let theirs = texts(&json_of(values, "baton.workspaces"));
    if !theirs.is_empty() {
        let folders = join_folders(texts(&ui.get("folders").cloned().unwrap_or_default()), theirs);
        // In the spelling of the list, which is where the folder is looked up.
        let folder = opened(values).folder;
        let folder = folder.and_then(|folder| folders.iter().find(|known| same_folder(known, &folder)));
        fill(ui, "folder", folder.map(|folder| json!(folder)));
        ui.insert("folders".into(), json!(folders));
    }
    fill(ui, "active", text_of(values, "baton.activeSession").map(Value::from));
    fill(ui, "lastAgent", text_of(values, "baton.lastAgent").map(Value::from));
    fill(ui, "agentMode", json_of(values, "baton.agentMode").as_bool().map(Value::from));
    fill(ui, "team", text_of(values, "baton.team").map(Value::from));
    let theirs = launch(values);
    if !theirs.is_empty() {
        fill(ui, "launch", Some(json!({})));
        if let Some(Value::Object(launch)) = ui.get_mut("launch") {
            for (agent, options) in theirs {
                fill(launch, &agent, Some(options));
            }
        }
    }
}

/// Into the content of `prefs.json`.
pub fn merge_prefs(prefs: &mut Object, values: &Values) {
    let notifications = json_of(values, "baton.notifications");
    let notifications = notifications.is_object().then(|| json!(notify::parse_settings(&notifications)));
    fill(prefs, notify::PREF_KEY, notifications);

    let theme = json_of(values, "baton.theme");
    let theme = ["light", "dark"].map(|scheme| theme[scheme].as_str().filter(|key| !key.is_empty()));
    let theme = theme.iter().any(Option::is_some).then(|| json!({ "light": theme[0], "dark": theme[1] }));
    fill(prefs, themes::CHOICE, theme);

    if let Some(theirs) = recent_folders::parse_recent(&json_of(values, "baton.recentFolders")) {
        let own = prefs.get(recent_folders::PREF_KEY).and_then(recent_folders::parse_recent);
        // An empty list was cleared by the user.
        if own.as_ref().is_none_or(|own| !own.is_empty()) {
            let mut list = join_folders(own.unwrap_or_default(), theirs);
            list.truncate(MAX_RECENT_FOLDERS);
            prefs.insert(recent_folders::PREF_KEY.into(), json!(list));
        }
    }

    // Ids only that app knows do nothing: the list just orders the palette.
    let mut recent = texts(&json_of(values, "baton.recentCommands"));
    recent.truncate(commands::MAX_RECENT);
    fill(prefs, commands::RECENT, (!recent.is_empty()).then(|| json!(recent)));

    // Stored as it is, not as JSON. The default isn't stored here, so that it can change.
    let registry = values.get("baton.extensionRegistry").map(|url| url.trim());
    let registry = registry.filter(|url| !url.is_empty() && *url != settings_extensions::DEFAULT_REGISTRY);
    fill(prefs, settings_extensions::REGISTRY, registry.map(Value::from));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store_ui::UiState;

    fn values(pairs: &[(&str, &str)]) -> Values {
        pairs.iter().map(|(key, value)| (format!("baton.{key}"), (*value).to_owned())).collect()
    }

    fn object(value: Value) -> Object {
        value.as_object().unwrap().clone()
    }

    /// What `App.tsx` and its modules write.
    fn sample() -> Values {
        values(&[
            ("workspaces", r#"["/work/a","/work/b"]"#),
            ("workspace", r#""/work/b""#),
            ("activeSession", r#""claude:1""#),
            ("lastAgent", r#""codex""#),
            ("launch.claude", r#"{"profile":"work","mode":"plan"}"#),
            ("launch.codex", "{}"),
            ("agentMode", "true"),
            ("team", r#""mine""#),
            ("notifications", r#"{"enabled":true,"turn":false}"#),
            ("theme", r#"{"light":null,"dark":"theme-nord:nord"}"#),
            ("recentFolders", r#"["/work/b","/old"]"#),
            ("recentCommands", r#"["ui.pro","chat.new"]"#),
            ("extensionRegistry", " https://example.com/index.json "),
            ("uiMode", r#""pro""#),
        ])
    }

    #[test]
    fn a_fresh_app_takes_over_everything() {
        let mut ui = Object::new();
        merge_ui(&mut ui, &sample());
        let state = UiState::parse(&Value::Object(ui));
        assert_eq!(state.folders, ["/work/a", "/work/b"]);
        assert_eq!((state.folder.as_deref(), state.active.as_deref()), (Some("/work/b"), Some("claude:1")));
        assert_eq!((state.last_agent.as_deref(), state.agent_mode, &*state.team), (Some("codex"), true, "mine"));
        assert_eq!(state.launch.len(), 1, "nothing was chosen for codex");
        assert_eq!(state.launch["claude"]["profile"], "work");

        let mut prefs = Object::new();
        merge_prefs(&mut prefs, &sample());
        let expected = json!({
            "notifications": { "enabled": true, "turn": false, "permission": true, "task": true, "limit": true },
            "theme": { "light": null, "dark": "theme-nord:nord" },
            "recentFolders": ["/work/b", "/old"],
            "recentCommands": ["ui.pro", "chat.new"],
            "extensionRegistry": "https://example.com/index.json",
        });
        assert_eq!(Value::Object(prefs), expected);
        assert_eq!(opened(&sample()), Opened { folder: Some("/work/b".into()), active: Some("claude:1".into()) });
    }

    #[test]
    fn a_former_preview_user_keeps_their_own_choices() {
        let own = json!({
            "folders": ["/work/b/", "/mine"], "folder": "/mine", "active": null, "lastAgent": "claude",
            "launch": { "claude": { "mode": "default" } }, "agentMode": false, "team": "auto",
        });
        let mut ui = object(own);
        let mut theirs = sample();
        theirs.insert("baton.launch.codex".into(), r#"{"model":"x"}"#.into());
        merge_ui(&mut ui, &theirs);
        let expected = json!({
            "folders": ["/work/b/", "/mine", "/work/a"], "folder": "/mine", "active": "claude:1", "lastAgent": "claude",
            "launch": { "claude": { "mode": "default" }, "codex": { "model": "x" } }, "agentMode": false, "team": "auto",
        });
        assert_eq!(Value::Object(ui), expected);

        let own = json!({
            "notifications": { "enabled": false }, "theme": { "light": "a:b", "dark": null }, "recentFolders": ["/mine", "/old/"],
            "recentCommands": ["chat.search"], "extensionRegistry": "https://mine", "fontSize": "large",
        });
        let mut prefs = object(own.clone());
        merge_prefs(&mut prefs, &sample());
        assert_eq!(prefs.remove("recentFolders"), Some(json!(["/mine", "/old/", "/work/b"])));
        let mut own = object(own);
        own.remove("recentFolders");
        assert_eq!(prefs, own);

        let mut cleared = object(json!({ "recentFolders": [] }));
        merge_prefs(&mut cleared, &values(&[("recentFolders", r#"["/old"]"#)]));
        assert_eq!(cleared["recentFolders"], json!([]));
    }

    #[test]
    fn the_selected_folder_is_spelled_like_in_the_list() {
        let mut ui = object(json!({ "folders": ["/work/b/"] }));
        merge_ui(&mut ui, &sample());
        assert_eq!(ui["folder"], "/work/b/");
        // Like the React app, which starts in its first folder then.
        let gone = values(&[("workspaces", r#"["/a","/b"]"#), ("workspace", r#""/gone""#)]);
        assert_eq!(opened(&gone).folder.as_deref(), Some("/a"));
    }

    #[test]
    fn broken_values_change_nothing() {
        let broken = values(&[
            ("workspaces", r#"{"a":1}"#), ("workspace", "/not/json"), ("activeSession", "null"), ("lastAgent", "3"),
            ("launch.claude", r#"["x"]"#), ("launch.codex", r#"{"mode":3}"#), ("launch", "3"), ("agentMode", r#""yes""#),
            ("team", r#""""#), ("notifications", "[]"), ("theme", r#"{"light":3}"#), ("recentFolders", "{"),
            ("recentCommands", r#"[3,""]"#), ("extensionRegistry", settings_extensions::DEFAULT_REGISTRY),
        ]);
        for values in [broken, Values::new()] {
            let (mut ui, mut prefs) = (Object::new(), Object::new());
            merge_ui(&mut ui, &values);
            merge_prefs(&mut prefs, &values);
            assert_eq!((ui, prefs), (Object::new(), Object::new()));
            assert_eq!(opened(&values), Opened::default());
        }
    }
}
