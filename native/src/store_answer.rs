//! What an answered question leaves in the conversation, like `src/components/questionForm.ts`.

use baton_model::ElicitationRequest;
use serde_json::{Map, Value};

const CODEX_MESSAGE: &str = "Codex needs your input to continue.";
/// Adapter boilerplate that says nothing about the question itself.
const BOILERPLATE: [&str; 3] = [
    CODEX_MESSAGE,
    "Codex keeps working while you answer. An answer sent after it finishes is not delivered.",
    "Please answer the following questions.",
];
/// The choice that stands for the note typed along with it.
const CODEX_OTHER: &str = "None of the above";

struct Answered {
    question: String,
    /// `None` for a secret.
    answer: Option<String>,
}

fn codex(prop: &Value) -> &Value {
    &prop["_meta"]["codex"]
}

/// The free-text field that goes with a question, by the question's name.
fn note_field(props: &Map<String, Value>, field: &str) -> Option<String> {
    let custom = format!("{field}_custom");
    if field.starts_with("question_") && props.contains_key(&custom) {
        return Some(custom);
    }
    let is_note = |raw: &Value| codex(raw)["role"] == "user_note" && codex(raw)["questionId"] == field;
    props.iter().find(|(_, raw)| is_note(raw)).map(|(name, _)| name.clone())
}

/// The title of a choice, or the value itself.
fn choice_label(prop: &Value, value: &str) -> String {
    let titled = prop["oneOf"].as_array().or(prop["anyOf"].as_array()).into_iter().flatten();
    let title = titled.filter(|c| c["const"] == value).find_map(|c| c["title"].as_str());
    let plain = prop["enum"].as_array().into_iter().flatten().position(|v| v == value);
    let name = title.or_else(|| prop["enumNames"][plain?].as_str());
    name.filter(|name| !name.is_empty()).unwrap_or(value).to_owned()
}

fn answered(request: &ElicitationRequest, content: &Value) -> Vec<Answered> {
    let props = &request.requested_schema.properties;
    let notes: Vec<_> = props.keys().filter_map(|field| note_field(props, field)).collect();
    let from_codex =
        request.message == CODEX_MESSAGE || request.meta.as_ref().is_some_and(|meta| meta.contains_key("codex"));
    let message = request.message.trim();
    let shown = if BOILERPLATE.contains(&message) { "" } else { message };

    let one = |(field, prop): (&String, &Value)| {
        let note = note_field(props, field);
        let typed = note.as_ref().and_then(|note| content[note].as_str()).unwrap_or_default().trim();
        let picked = match &content[field] {
            Value::Bool(yes) => vec![if *yes { "예" } else { "아니요" }.to_owned()],
            Value::Number(n) => vec![n.to_string()],
            Value::String(value) => vec![value.clone()],
            Value::Array(all) => all.iter().filter_map(|v| Some(v.as_str()?.to_owned())).collect(),
            _ => vec![],
        };
        let choices = if prop["type"] == "array" { &prop["items"] } else { prop };
        let mut parts: Vec<_> = picked
            .iter()
            .filter(|value| typed.is_empty() || *value != CODEX_OTHER)
            .map(|value| choice_label(choices, value))
            .collect();
        parts.extend((!typed.is_empty()).then(|| typed.to_owned()));
        let answer = parts.join(", ").trim().to_owned();
        if answer.is_empty() {
            return None;
        }
        let secret = |prop: &Value| codex(prop)["isSecret"] == true;
        let is_secret = secret(prop) || note.is_some_and(|note| secret(&props[&note]));

        // Codex puts the question in `title` and a header in `description`; others do the opposite.
        let (title, description) = (prop["title"].as_str(), prop["description"].as_str());
        let is_codex = from_codex || !codex(prop).is_null();
        let (header, text) = if is_codex { (description, title) } else { (title, description) };
        let named = [text, Some(shown), header, Some(field.as_str())];
        let question = named.into_iter().flatten().find(|s| !s.is_empty()).unwrap_or_default().to_owned();
        Some(Answered { question, answer: (!is_secret).then_some(answer) })
    };
    props.iter().filter(|(field, _)| !notes.contains(field)).filter_map(one).collect()
}

/// A chat message with the answers, for a question the agent no longer waits for. Without secrets;
/// `None` when nothing is left to say.
pub fn as_message(request: &ElicitationRequest, content: &Value) -> Option<String> {
    let quote = |text: &str| text.lines().map(|line| format!("> {line}")).collect::<Vec<_>>().join("\n");
    let parts: Vec<_> = answered(request, content)
        .iter()
        .filter_map(|a| Some(format!("{}\n\n{}", quote(&a.question), a.answer.as_ref()?)))
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

pub fn has_secret(request: &ElicitationRequest, content: &Value) -> bool {
    answered(request, content).iter().any(|a| a.answer.is_none())
}

/// The record left in the conversation after answering.
pub fn notice(request: &ElicitationRequest, content: &Value) -> String {
    let answers = answered(request, content);
    let shown: Vec<_> = answers.iter().filter_map(|a| a.answer.as_deref()).collect();
    if !shown.is_empty() {
        format!("답변했어요: {}", shown.join(" · "))
    } else if !answers.is_empty() {
        "답변했어요 (비밀 값은 기록하지 않아요)".into()
    } else {
        "답변했어요".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(message: &str, properties: Value) -> ElicitationRequest {
        serde_json::from_value(json!({
            "key": "k", "agentId": "a", "sessionId": "1", "message": message,
            "requestedSchema": { "type": "object", "properties": properties },
        }))
        .unwrap()
    }

    #[test]
    fn choices_show_their_titles_and_a_typed_answer_replaces_the_placeholder() {
        let asked = request(CODEX_MESSAGE, json!({
            "color": { "title": "무슨 색?", "description": "색", "enum": ["r", CODEX_OTHER], "enumNames": ["빨강", "기타"] },
            "color_note": { "type": "string", "_meta": { "codex": { "role": "user_note", "questionId": "color" } } },
        }));
        assert_eq!(as_message(&asked, &json!({ "color": "r" })).unwrap(), "> 무슨 색?\n\n빨강");
        let typed = json!({ "color": CODEX_OTHER, "color_note": "보라" });
        assert_eq!(as_message(&asked, &typed).unwrap(), "> 무슨 색?\n\n보라");
        assert_eq!(notice(&asked, &typed), "답변했어요: 보라");
        assert_eq!(as_message(&asked, &json!({})), None);
    }

    #[test]
    fn claude_questions_and_several_picks() {
        let asked = request("", json!({
            "question_0": { "title": "언어", "description": "무엇을 쓸까요?", "type": "array",
                "items": { "anyOf": [{ "const": "rs", "title": "Rust" }, { "const": "ts", "title": "TypeScript" }] } },
            "question_0_custom": { "type": "string" },
        }));
        let content = json!({ "question_0": ["rs", "ts"], "question_0_custom": "Go" });
        assert_eq!(as_message(&asked, &content).unwrap(), "> 무엇을 쓸까요?\n\nRust, TypeScript, Go");
    }

    #[test]
    fn secrets_are_never_written_down() {
        let asked = request("토큰", json!({ "t": { "type": "string", "_meta": { "codex": { "isSecret": true } } } }));
        let content = json!({ "t": "s3cret" });
        assert!(has_secret(&asked, &content));
        assert_eq!(as_message(&asked, &content), None);
        assert_eq!(notice(&asked, &content), "답변했어요 (비밀 값은 기록하지 않아요)");
    }
}
