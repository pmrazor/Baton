//! What an extension with code says about itself: `contributes.code`, `.views` and `.commands`.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Map, Value};

/// The version of the interface this Baton offers.
pub const API: u32 = 1;

const MAX_VIEWS: usize = 16;
const MAX_COMMANDS: usize = 100;

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct CodeSpec {
    pub api: u32,
    /// The script's path in the extension's folder.
    pub main: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Place {
    /// In the side bar, with an icon of its own.
    #[default]
    Side,
    /// A tab beside files and conversations; there can be several of one view.
    Tab,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ViewSpec {
    pub id: String,
    pub title: String,
    /// One of Baton's icon names, such as `list-checks`.
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub place: Place,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct CommandSpec {
    pub id: String,
    pub title: String,
}

/// All of it, checked. An extension starts when one of its views is shown or one of its commands is run.
#[derive(Clone, Debug, PartialEq)]
pub struct Contributions {
    pub code: CodeSpec,
    pub views: Vec<ViewSpec>,
    /// Those the command palette lists; buttons and rows may use others.
    pub commands: Vec<CommandSpec>,
}

impl Contributions {
    /// `None` for an extension without code. The error is for the user.
    pub fn read(contributes: &Map<String, Value>) -> Result<Option<Self>, String> {
        let Some(code) = contributes.get("code") else { return Ok(None) };
        let code: CodeSpec = serde_json::from_value(code.clone()).map_err(|e| format!("contributes.code를 읽을 수 없어요: {e}"))?;
        if code.api == 0 || code.api > API {
            return Err("이 확장은 더 새로운 Baton이 필요해요.".into());
        }
        let list = |key: &str| contributes.get(key).cloned().unwrap_or_else(|| Value::Array(Vec::new()));
        let views: Vec<ViewSpec> =
            serde_json::from_value(list("views")).map_err(|e| format!("contributes.views를 읽을 수 없어요: {e}"))?;
        let commands: Vec<CommandSpec> =
            serde_json::from_value(list("commands")).map_err(|e| format!("contributes.commands를 읽을 수 없어요: {e}"))?;
        if views.len() > MAX_VIEWS || commands.len() > MAX_COMMANDS {
            return Err("확장이 추가하는 화면이나 명령이 너무 많아요.".into());
        }
        let unique = |ids: Vec<&str>| ids.iter().all(|id| valid_id(id)) && ids.iter().collect::<HashSet<_>>().len() == ids.len();
        if !unique(views.iter().map(|view| view.id.as_str()).collect())
            || !unique(commands.iter().map(|command| command.id.as_str()).collect())
        {
            return Err("확장의 화면이나 명령 id가 올바르지 않아요.".into());
        }
        Ok(Some(Self { code, views, commands }))
    }
}

/// Letters, digits, `.`, `-` and `_`; not a path and without `/`, which separates it from the extension's id.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(value: Value) -> Result<Option<Contributions>, String> {
        Contributions::read(value.as_object().unwrap())
    }

    #[test]
    fn reads_code_views_and_commands() {
        assert_eq!(read(json!({ "themes": [] })), Ok(None));
        let read_one = read(json!({
            "code": { "api": 1, "main": "main.js", "later": true },
            "views": [{ "id": "todos", "title": "TODO", "icon": "list-checks" }, { "id": "one", "title": "하나", "place": "tab" }],
            "commands": [{ "id": "todos.refresh", "title": "새로고침" }],
        }));
        let found = read_one.unwrap().unwrap();
        assert_eq!((found.views[0].place, found.views[1].place), (Place::Side, Place::Tab));
        assert_eq!(found.commands[0].id, "todos.refresh");
    }

    #[test]
    fn refuses_a_newer_interface_and_bad_ids() {
        assert!(read(json!({ "code": { "api": 2, "main": "main.js" } })).is_err());
        assert!(read(json!({ "code": { "api": 1 } })).is_err());
        for id in ["", "a/b", "한글", "a b"] {
            let views = json!([{ "id": id, "title": "x" }]);
            assert!(read(json!({ "code": { "api": 1, "main": "main.js" }, "views": views })).is_err(), "{id}");
        }
        let twice = json!([{ "id": "a", "title": "x" }, { "id": "a", "title": "y" }]);
        assert!(read(json!({ "code": { "api": 1, "main": "main.js" }, "commands": twice })).is_err());
    }
}
