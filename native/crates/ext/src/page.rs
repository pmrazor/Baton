//! What a view of an extension shows, as data. Unknown fields are ignored and an unknown kind of body is
//! [`Body::Unknown`], so extensions for a newer Baton still show what this one knows.

use serde::Deserialize;
use serde_json::Value;

pub const MAX_ROWS: usize = 20_000;
pub const MAX_TEXT: usize = 1_000;
pub const MAX_ACTIONS: usize = 3;
pub const MAX_MENU: usize = 30;
pub const MAX_TOOLBAR: usize = 6;
pub const MAX_DEPTH: usize = 16;

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Page {
    /// Instead of the tab's name; not used in the side bar.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub toolbar: Vec<Button>,
    pub body: Body,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Body {
    /// Rows, or sections of rows, or both: first the rows without a section.
    List {
        #[serde(default)]
        rows: Vec<Row>,
        #[serde(default)]
        sections: Vec<Section>,
    },
    /// Nothing to show, and why; `button` offers a way on.
    Message {
        text: String,
        #[serde(default)]
        tone: Tone,
        #[serde(default)]
        button: Option<Button>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Section {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Row {
    /// Unique in the page: keeps the selection and what is open when the page is sent again.
    pub id: String,
    pub title: String,
    /// Muted, after the title.
    pub subtitle: Option<String>,
    /// Muted, at the right end.
    pub detail: Option<String>,
    /// One of Baton's icon names.
    pub icon: Option<String>,
    /// A path in the folder: shown with that file's icon.
    pub file: Option<String>,
    pub tone: Tone,
    pub tooltip: Option<String>,
    /// Buttons that appear under the pointer.
    pub actions: Vec<Button>,
    /// What a right click offers.
    pub menu: Vec<Button>,
    /// What a click does. With `children` and none of the two, it opens and closes the row.
    pub open: Option<Target>,
    pub command: Option<Invoke>,
    pub children: Vec<Row>,
    /// Whether the children are hidden at first.
    pub collapsed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    #[default]
    Normal,
    Muted,
    Accent,
    Ok,
    Warn,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Button {
    pub label: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(flatten)]
    pub invoke: Invoke,
    #[serde(default)]
    pub danger: bool,
    #[serde(default)]
    pub disabled: bool,
}

/// A command of the same extension.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Invoke {
    pub command: String,
    #[serde(default)]
    pub args: Value,
}

/// Something of Baton to show.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Target {
    /// A file of the open folder; `line` from 1.
    File {
        path: String,
        #[serde(default)]
        line: Option<u32>,
    },
    /// One of the extension's own tab views.
    View(OpenView),
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct OpenView {
    pub view: String,
    /// Tells several tabs of the view apart; the same key comes back to the same tab.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub title: Option<String>,
    /// Given to the view's function.
    #[serde(default)]
    pub params: Value,
}

impl Page {
    /// Reads what a view's function returned and cuts what is too long. The error is for the extension's author.
    pub fn read(value: Value) -> Result<Self, String> {
        let mut page: Page = serde_json::from_value(value).map_err(|e| e.to_string())?;
        page.title = page.title.take().map(cut);
        page.toolbar.truncate(MAX_TOOLBAR);
        page.toolbar.iter_mut().for_each(cut_button);
        match &mut page.body {
            Body::List { rows, sections } => {
                let mut left = MAX_ROWS;
                cut_rows(rows, &mut left, 0);
                for section in sections {
                    section.title = cut(std::mem::take(&mut section.title));
                    cut_rows(&mut section.rows, &mut left, 0);
                }
            }
            Body::Message { text, button, .. } => {
                *text = cut(std::mem::take(text));
                button.iter_mut().for_each(cut_button);
            }
            Body::Unknown => {}
        }
        Ok(page)
    }
}

fn cut_rows(rows: &mut Vec<Row>, left: &mut usize, depth: usize) {
    rows.truncate(*left);
    *left -= rows.len();
    for row in rows {
        row.title = cut(std::mem::take(&mut row.title));
        for text in [&mut row.subtitle, &mut row.detail, &mut row.tooltip] {
            *text = text.take().map(cut);
        }
        row.actions.truncate(MAX_ACTIONS);
        row.menu.truncate(MAX_MENU);
        row.actions.iter_mut().chain(&mut row.menu).for_each(cut_button);
        if depth + 1 < MAX_DEPTH {
            cut_rows(&mut row.children, left, depth + 1);
        } else {
            row.children.clear();
        }
    }
}

fn cut_button(button: &mut Button) {
    button.label = cut(std::mem::take(&mut button.label));
}

/// One line of at most [`MAX_TEXT`] characters.
fn cut(text: String) -> String {
    if text.len() <= MAX_TEXT && !text.contains(['\n', '\r']) {
        return text;
    }
    text.chars().take(MAX_TEXT).map(|c| if matches!(c, '\n' | '\r') { ' ' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_lists_messages_and_what_it_does_not_know() {
        let page = Page::read(json!({
            "toolbar": [{ "label": "새로고침", "icon": "refresh-cw", "command": "todos.refresh" }],
            "body": { "type": "list", "rows": [
                { "id": "1", "title": "할 일", "open": { "path": "src/a.rs", "line": 3 }, "tone": "warn", "later": 1 },
                { "id": "2", "title": "탭", "open": { "view": "one", "key": "2" }, "children": [{ "id": "3", "title": "아래" }] },
            ] },
        }))
        .unwrap();
        let Body::List { rows, .. } = page.body else { panic!() };
        assert_eq!(rows[0].open, Some(Target::File { path: "src/a.rs".into(), line: Some(3) }));
        assert!(matches!(&rows[1].open, Some(Target::View(open)) if open.key == "2" && open.params.is_null()));
        assert_eq!(page.toolbar[0].invoke.command, "todos.refresh");
        let unknown = Page::read(json!({ "body": { "type": "chart", "points": [1] } })).unwrap();
        assert_eq!(unknown.body, Body::Unknown);
        assert!(Page::read(json!({ "rows": [] })).is_err());
    }

    #[test]
    fn cuts_what_is_too_much() {
        let row = |n: usize| json!({ "id": n.to_string(), "title": "가\n".repeat(MAX_TEXT) });
        let rows: Vec<_> = (0..MAX_ROWS).map(row).collect();
        let more = json!([{ "id": "s", "title": "s", "rows": [row(1)] }]);
        let page = Page::read(json!({ "body": { "type": "list", "rows": rows, "sections": more } })).unwrap();
        let Body::List { rows, sections } = page.body else { panic!() };
        assert_eq!((rows.len(), sections[0].rows.len()), (MAX_ROWS, 0));
        assert_eq!(rows[0].title.chars().count(), MAX_TEXT);
        assert!(!rows[0].title.contains('\n'));
    }
}
