//! Reads a Baton transcript (`<workspace>/.baton/sessions/*.json`) and groups it into turns.
//! Pure logic, no GPUI. Mirrors `ChatItem` in `src/types.ts` and `groupTurns` in `src/components/Turn.tsx`.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User { text: String },
    /// An instruction from a lead agent; starts a turn like a user message.
    Brief { label: String, text: String },
    Assistant { text: String },
    Thought { text: String },
    Tool { title: String, status: String },
    /// `(content, status)` per entry.
    Plan { entries: Vec<(String, String)> },
    Notice { text: String, error: bool },
    Compaction { status: String },
}

#[derive(Debug, Default, PartialEq)]
pub struct Transcript {
    pub title: String,
    pub items: Vec<Item>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Turn {
    pub user: Option<Item>,
    /// Context compactions, shown right under the message that triggered them.
    pub markers: Vec<Item>,
    /// Everything before the final answer; collapsed by default.
    pub process: Vec<Item>,
    pub answer: Option<String>,
    pub notices: Vec<Item>,
}

/// Lenient: missing or odd fields become empty, items of an unknown kind are skipped.
/// Only a file that isn't JSON at all is an error.
pub fn parse(json: &str) -> serde_json::Result<Transcript> {
    let root: Value = serde_json::from_str(json)?;
    let items = root["items"].as_array().map(Vec::as_slice).unwrap_or_default();
    Ok(Transcript {
        title: string(&root["title"]),
        items: items.iter().filter_map(parse_item).collect(),
    })
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn parse_item(item: &Value) -> Option<Item> {
    let text = || string(&item["text"]);
    Some(match item["kind"].as_str()? {
        "user" => Item::User { text: text() },
        "brief" => Item::Brief { label: string(&item["label"]), text: text() },
        "assistant" => Item::Assistant { text: text() },
        "thought" => Item::Thought { text: text() },
        "tool" => Item::Tool { title: string(&item["title"]), status: string(&item["status"]) },
        "plan" => Item::Plan {
            entries: item["entries"]
                .as_array()
                .map(|all| all.iter().map(|e| (string(&e["content"]), string(&e["status"]))).collect())
                .unwrap_or_default(),
        },
        "notice" => Item::Notice { text: text(), error: item["tone"] == "error" },
        "compaction" => Item::Compaction { status: string(&item["status"]) },
        _ => return None,
    })
}

/// Splits a transcript into turns, each starting at a user message or a brief.
/// A turn's answer is its last item, if that is an assistant message.
pub fn group_turns(items: Vec<Item>) -> Vec<Turn> {
    let mut turns = Vec::new();
    let mut turn = Turn::default();
    for item in items {
        match item {
            Item::User { .. } | Item::Brief { .. } => {
                finish(&mut turns, std::mem::take(&mut turn));
                turn.user = Some(item);
            }
            Item::Notice { .. } => turn.notices.push(item),
            Item::Compaction { .. } => turn.markers.push(item),
            _ => turn.process.push(item),
        }
    }
    finish(&mut turns, turn);
    turns
}

fn finish(turns: &mut Vec<Turn>, mut turn: Turn) {
    if turn == Turn::default() {
        return;
    }
    if let Some(Item::Assistant { text }) = turn.process.pop_if(|i| matches!(i, Item::Assistant { .. })) {
        turn.answer = Some(text);
    }
    turns.push(turn);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> Item {
        Item::User { text: text.into() }
    }
    fn assistant(text: &str) -> Item {
        Item::Assistant { text: text.into() }
    }
    fn tool(title: &str) -> Item {
        Item::Tool { title: title.into(), status: "completed".into() }
    }
    fn notice(text: &str) -> Item {
        Item::Notice { text: text.into(), error: false }
    }

    #[test]
    fn parses_every_kind() {
        let parsed = parse(
            r#"{"key":"a:1","title":"예시","items":[
                {"kind":"user","id":"1","text":"안녕"},
                {"kind":"brief","id":"2","text":"해 주세요","label":"리드"},
                {"kind":"thought","id":"3","text":"음"},
                {"kind":"tool","id":"4","title":"Read a.rs","status":"completed","rawOutput":[1,{"x":2}]},
                {"kind":"plan","id":"5","entries":[{"content":"하나","status":"pending"}]},
                {"kind":"notice","id":"6","text":"끊겼어요","tone":"error"},
                {"kind":"compaction","id":"7","status":"completed","summary":"…"},
                {"kind":"assistant","id":"8","text":"네"}]}"#,
        )
        .unwrap();
        assert_eq!(parsed.title, "예시");
        assert_eq!(
            parsed.items,
            vec![
                user("안녕"),
                Item::Brief { label: "리드".into(), text: "해 주세요".into() },
                Item::Thought { text: "음".into() },
                tool("Read a.rs"),
                Item::Plan { entries: vec![("하나".into(), "pending".into())] },
                Item::Notice { text: "끊겼어요".into(), error: true },
                Item::Compaction { status: "completed".into() },
                assistant("네"),
            ]
        );
    }

    #[test]
    fn tolerates_missing_and_unknown_fields() {
        let parsed = parse(r#"{"items":[{"kind":"tool"},{"kind":"future"},{"id":"x"},7,{"kind":"user","text":3}]}"#);
        assert_eq!(
            parsed.unwrap().items,
            vec![Item::Tool { title: String::new(), status: String::new() }, user("")]
        );
        assert_eq!(parse("{}").unwrap(), Transcript::default());
        assert!(parse("not json").is_err());
    }

    #[test]
    fn groups_process_answer_and_notices() {
        let turns = group_turns(vec![
            user("q"),
            assistant("먼저 볼게요"),
            tool("Read"),
            notice("n"),
            Item::Compaction { status: "completed".into() },
            assistant("답"),
        ]);
        assert_eq!(
            turns,
            vec![Turn {
                user: Some(user("q")),
                markers: vec![Item::Compaction { status: "completed".into() }],
                process: vec![assistant("먼저 볼게요"), tool("Read")],
                answer: Some("답".into()),
                notices: vec![notice("n")],
            }]
        );
    }

    #[test]
    fn a_turn_ending_in_a_tool_has_no_answer() {
        let turns = group_turns(vec![user("q"), assistant("a"), tool("t")]);
        assert_eq!(turns[0].answer, None);
        assert_eq!(turns[0].process.len(), 2);
    }

    #[test]
    fn items_before_the_first_message_form_their_own_turn() {
        let turns = group_turns(vec![assistant("인사"), user("q"), user("q2")]);
        assert_eq!(turns.len(), 3);
        assert_eq!((turns[0].user.as_ref(), turns[0].answer.as_deref()), (None, Some("인사")));
        assert_eq!(turns[2].user, Some(user("q2")));
        assert!(group_turns(vec![]).is_empty());
    }
}
