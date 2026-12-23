//! Pure logic for agent form-elicitation questions.
//!
//! Mirrors `src/components/questionForm.ts`: turns an ACP `ElicitationRequest`
//! schema into questions, validates answers, builds `accept` content, and
//! formats late answers as chat messages.

use std::collections::{BTreeMap, HashSet};

use baton_model::ElicitationRequest;
use serde_json::{Map, Number, Value};

pub use baton_model::is_async_question;

pub const CODEX_GENERIC_MESSAGE: &str = "Codex needs your input to continue.";
/// Adapter boilerplate that says nothing about the question itself.
const BOILERPLATE: &[&str] = &[
    CODEX_GENERIC_MESSAGE,
    "Codex keeps working while you answer. An answer sent after it finishes is not delivered.",
    "Please answer the following questions.",
];
const CODEX_OTHER: &str = "None of the above";
pub const OTHER_LABEL: &str = "직접 입력";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionKind {
    Single,
    Multi,
    Text,
    Number,
    Integer,
    Boolean,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
    pub preview: Option<String>,
}

/// Companion free-text field ("직접 입력"). A `replaces` one stands in for the
/// choice (Claude); otherwise it is a note sent along with it (Codex).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomField {
    pub field: String,
    pub required: bool,
    pub replaces: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    /// Property name in the schema.
    pub field: String,
    pub header: String,
    pub text: String,
    pub kind: QuestionKind,
    pub choices: Vec<Choice>,
    pub required: bool,
    pub secret: bool,
    pub custom: Option<CustomField>,
    /// The choice a typed note selects when none was picked (Codex).
    pub other_value: Option<String>,
    pub format: Option<String>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub default_value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Answer {
    pub selected: Vec<String>,
    pub text: String,
}

pub type Answers = BTreeMap<String, Answer>;
pub type Content = Map<String, Value>;

fn as_obj(v: Option<&Value>) -> Option<&Map<String, Value>> {
    v.and_then(Value::as_object)
}

fn opt_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn str_or_empty(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn opt_num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

fn claude_custom_base(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("question_")?.strip_suffix("_custom")?;
    (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        .then_some(&name[..name.len() - "_custom".len()])
}

fn is_bare_question_field(name: &str) -> bool {
    name.strip_prefix("question_")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn codex_meta(prop: Option<&Map<String, Value>>) -> Option<&Map<String, Value>> {
    prop?.get("_meta")?.as_object()?.get("codex")?.as_object()
}

fn choices_of(prop: &Map<String, Value>) -> Vec<Choice> {
    let titled = prop
        .get("oneOf")
        .or_else(|| prop.get("anyOf"))
        .and_then(Value::as_array);
    if let Some(items) = titled {
        return items
            .iter()
            .filter_map(Value::as_object)
            .filter_map(|o| {
                let value = o.get("const")?.as_str()?.to_owned();
                let label = opt_str(o.get("title")).unwrap_or_else(|| value.clone());
                let description = opt_str(o.get("description"));
                let preview = o
                    .get("_meta")
                    .and_then(Value::as_object)
                    .and_then(|m| m.get("_claude/askUserQuestionOption"))
                    .and_then(Value::as_object)
                    .and_then(|m| opt_str(m.get("preview")));
                Some(Choice {
                    value,
                    label,
                    description,
                    preview,
                })
            })
            .collect();
    }
    let Some(values) = prop.get("enum").and_then(Value::as_array) else {
        return Vec::new();
    };
    let enum_names = prop.get("enumNames").and_then(Value::as_array);
    values
        .iter()
        .enumerate()
        .filter_map(|(i, raw)| {
            let value = raw.as_str()?.to_owned();
            let label = enum_names
                .and_then(|names| names.get(i))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or_else(|| value.clone(), ToOwned::to_owned);
            Some(Choice {
                value,
                label,
                description: None,
                preview: None,
            })
        })
        .collect()
}

/// The message worth showing above the questions, if any.
pub fn shown_message(request: &ElicitationRequest) -> String {
    let message = request.message.trim();
    if BOILERPLATE.contains(&message) {
        String::new()
    } else {
        message.to_owned()
    }
}

pub fn parse_questions(request: &ElicitationRequest) -> Vec<Question> {
    let props = &request.requested_schema.properties;
    let required: HashSet<&str> = request
        .requested_schema
        .required
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(String::as_str)
        .collect();
    let codex_request = request
        .meta
        .as_ref()
        .and_then(|m| m.get("codex"))
        .and_then(Value::as_object)
        .is_some()
        || request.message == CODEX_GENERIC_MESSAGE;

    let mut companions: BTreeMap<String, (String, bool)> = BTreeMap::new();
    for (name, raw) in props {
        if let Some(meta) = codex_meta(raw.as_object())
            && meta.get("role").and_then(Value::as_str) == Some("user_note")
            && let Some(qid) = meta.get("questionId").and_then(Value::as_str)
            && props.contains_key(qid)
        {
            companions.insert(qid.to_owned(), (name.clone(), false));
            continue;
        }
        if let Some(base) = claude_custom_base(name)
            && props.contains_key(base)
        {
            companions.insert(base.to_owned(), (name.clone(), true));
        }
    }
    let merged: HashSet<&str> = companions.values().map(|(f, _)| f.as_str()).collect();

    props
        .iter()
        .filter(|(name, _)| !merged.contains(name.as_str()))
        .map(|(field, raw)| {
            let prop = as_obj(Some(raw));
            let c_meta = codex_meta(prop);
            let codex = codex_request || c_meta.is_some();
            let companion = companions.get(field);
            let companion_meta = companion.and_then(|(cf, _)| codex_meta(props.get(cf).and_then(Value::as_object)));

            let mut kind = QuestionKind::Text;
            let mut choices = prop.map(choices_of).unwrap_or_default();
            match prop.and_then(|p| p.get("type")).and_then(Value::as_str) {
                Some("array") => {
                    kind = QuestionKind::Multi;
                    choices = prop
                        .and_then(|p| p.get("items"))
                        .and_then(Value::as_object)
                        .map(choices_of)
                        .unwrap_or_default();
                }
                Some("boolean") => {
                    kind = QuestionKind::Boolean;
                    choices = vec![
                        Choice {
                            value: "true".to_owned(),
                            label: "예".to_owned(),
                            description: None,
                            preview: None,
                        },
                        Choice {
                            value: "false".to_owned(),
                            label: "아니요".to_owned(),
                            description: None,
                            preview: None,
                        },
                    ];
                }
                Some("number") => kind = QuestionKind::Number,
                Some("integer") => kind = QuestionKind::Integer,
                _ if !choices.is_empty() => kind = QuestionKind::Single,
                _ => {}
            }

            let mut other_value = None;
            if codex && matches!(kind, QuestionKind::Single | QuestionKind::Multi)
                && let Some(other) = choices.iter_mut().find(|c| c.value == CODEX_OTHER)
            {
                other_value = Some(other.value.clone());
                other.label = OTHER_LABEL.to_owned();
                other.description = None;
            }

            // Codex: `title` is the question, `description` a short header. Others
            // (Claude, MCP forms) use them the other way round.
            let title = str_or_empty(prop.and_then(|p| p.get("title")));
            let description = str_or_empty(prop.and_then(|p| p.get("description")));
            let raw_header = if codex {
                description.clone()
            } else if !title.is_empty() {
                title.clone()
            } else if is_bare_question_field(field) {
                String::new()
            } else {
                field.clone()
            };
            let text = if codex { title } else { description };
            let header = if raw_header == text { String::new() } else { raw_header };
            let picks = matches!(kind, QuestionKind::Single | QuestionKind::Multi);

            let (min_key, max_key) = match kind {
                QuestionKind::Multi => ("minItems", "maxItems"),
                QuestionKind::Text => ("minLength", "maxLength"),
                _ => ("minimum", "maximum"),
            };

            let secret = c_meta
                .and_then(|m| m.get("isSecret"))
                .and_then(Value::as_bool)
                == Some(true)
                || companion_meta
                    .and_then(|m| m.get("isSecret"))
                    .and_then(Value::as_bool)
                    == Some(true);

            Question {
                field: field.clone(),
                header,
                text,
                kind,
                choices,
                required: required.contains(field.as_str()),
                secret,
                custom: companion.filter(|_| picks).map(|(cf, replaces)| CustomField {
                    field: cf.clone(),
                    required: required.contains(cf.as_str()),
                    replaces: *replaces,
                }),
                other_value,
                format: opt_str(prop.and_then(|p| p.get("format"))),
                min: opt_num(prop.and_then(|p| p.get(min_key))),
                max: opt_num(prop.and_then(|p| p.get(max_key))),
                default_value: prop.and_then(|p| p.get("default")).cloned(),
            }
        })
        .collect()
}

/// Questions that can still be answered with a chat message once the request is gone.
pub fn late_questions(request: &ElicitationRequest) -> Vec<Question> {
    parse_questions(request)
        .into_iter()
        .filter(|q| !q.secret)
        .collect()
}

fn default_item_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => "null".to_owned(),
        other => other.to_string(),
    }
}

pub fn initial_answers(questions: &[Question]) -> Answers {
    questions
        .iter()
        .map(|q| {
            let mut answer = Answer::default();
            if let Some(d) = &q.default_value {
                match q.kind {
                    QuestionKind::Single | QuestionKind::Multi | QuestionKind::Boolean => {
                        let wanted: Vec<String> = match d {
                            Value::Array(items) => items.iter().map(default_item_string).collect(),
                            other => vec![default_item_string(other)],
                        };
                        answer.selected = wanted
                            .into_iter()
                            .filter(|v| q.choices.iter().any(|c| c.value == *v))
                            .collect();
                    }
                    _ => match d {
                        Value::String(s) => answer.text = s.clone(),
                        Value::Number(n) => answer.text = n.to_string(),
                        _ => {}
                    },
                }
            }
            (q.field.clone(), answer)
        })
        .collect()
}

/// Pick or unpick a choice.
pub fn choose(q: &Question, answer: &Answer, value: &str, checked: bool) -> Answer {
    if q.kind == QuestionKind::Multi {
        let mut selected: Vec<String> = answer
            .selected
            .iter()
            .filter(|v| v.as_str() != value)
            .cloned()
            .collect();
        if checked {
            selected.push(value.to_owned());
        }
        return Answer {
            selected,
            text: answer.text.clone(),
        };
    }
    let replaces = q.custom.as_ref().is_some_and(|c| c.replaces);
    Answer {
        selected: if checked { vec![value.to_owned()] } else { Vec::new() },
        text: if replaces { String::new() } else { answer.text.clone() },
    }
}

/// Type into a question's text field.
pub fn type_text(q: &Question, answer: &Answer, text: impl Into<String>) -> Answer {
    let text = text.into();
    let replaces = q.custom.as_ref().is_some_and(|c| c.replaces);
    // A replacing "other" answer and a single choice exclude each other.
    let selected = if replaces && q.kind == QuestionKind::Single && !text.is_empty() {
        Vec::new()
    } else {
        answer.selected.clone()
    };
    Answer { selected, text }
}

fn text_of<'a>(q: &Question, a: &'a Answer) -> &'a str {
    if q.secret {
        a.text.as_str()
    } else {
        a.text.trim()
    }
}

/// Selected values, in the order offered, including the one a note implies.
fn selection(q: &Question, a: &Answer) -> Vec<String> {
    let values: Vec<String> = q
        .choices
        .iter()
        .filter(|c| a.selected.iter().any(|s| s == &c.value))
        .map(|c| c.value.clone())
        .collect();
    if values.is_empty()
        && let Some(custom) = &q.custom
        && !custom.replaces
        && let Some(other) = &q.other_value
        && !text_of(q, a).is_empty()
    {
        return vec![other.clone()];
    }
    values
}

fn is_valid(q: &Question, a: &Answer) -> bool {
    let text = text_of(q, a);
    if let Some(custom) = &q.custom {
        if custom.required && text.is_empty() {
            return false;
        }
        if custom.replaces && !text.is_empty() {
            return true;
        }
    }
    match q.kind {
        QuestionKind::Single | QuestionKind::Boolean => {
            !q.required || !selection(q, a).is_empty()
        }
        QuestionKind::Multi => {
            let count = selection(q, a).len();
            if count == 0 {
                return !q.required;
            }
            let min = q.min.unwrap_or(0.0);
            let max = q.max.unwrap_or(f64::INFINITY);
            (count as f64) >= min && (count as f64) <= max
        }
        QuestionKind::Text => {
            if text.is_empty() {
                return !q.required;
            }
            let len = text.chars().count() as f64;
            len >= q.min.unwrap_or(0.0) && len <= q.max.unwrap_or(f64::INFINITY)
        }
        QuestionKind::Number | QuestionKind::Integer => {
            if text.is_empty() {
                return !q.required;
            }
            let Ok(n) = text.parse::<f64>() else {
                return false;
            };
            if !n.is_finite() || (q.kind == QuestionKind::Integer && n.fract() != 0.0) {
                return false;
            }
            n >= q.min.unwrap_or(f64::NEG_INFINITY) && n <= q.max.unwrap_or(f64::INFINITY)
        }
    }
}

pub fn is_complete(questions: &[Question], answers: &Answers) -> bool {
    let empty = Answer::default();
    questions
        .iter()
        .all(|q| is_valid(q, answers.get(&q.field).unwrap_or(&empty)))
}

/// Whether the answers can be sent. An agent's own question (as opposed to an
/// all-optional MCP form) needs at least one answer; leaving it is "건너뛰기".
pub fn can_submit(request: &ElicitationRequest, questions: &[Question], answers: &Answers) -> bool {
    if !is_complete(questions, answers) {
        return false;
    }
    let asked = is_async_question(request) || request.late || questions.iter().any(|q| q.custom.is_some());
    !asked || !build_content(questions, answers).is_empty()
}

fn json_number(text: &str) -> Option<Value> {
    if let Ok(i) = text.parse::<i64>() {
        return Some(Value::Number(i.into()));
    }
    let n = text.parse::<f64>().ok()?;
    Number::from_f64(n).map(Value::Number)
}

/// The `accept` content; empty fields are left out.
pub fn build_content(questions: &[Question], answers: &Answers) -> Content {
    let empty = Answer::default();
    let mut content = Content::new();
    for q in questions {
        let a = answers.get(&q.field).unwrap_or(&empty);
        let text = text_of(q, a);
        let values = selection(q, a);
        match q.kind {
            QuestionKind::Multi => {
                if !values.is_empty() {
                    content.insert(
                        q.field.clone(),
                        Value::Array(values.into_iter().map(Value::String).collect()),
                    );
                }
            }
            QuestionKind::Single => {
                if let Some(first) = values.into_iter().next() {
                    content.insert(q.field.clone(), Value::String(first));
                }
            }
            QuestionKind::Boolean => {
                if let Some(first) = values.first() {
                    content.insert(q.field.clone(), Value::Bool(first == "true"));
                }
            }
            QuestionKind::Text => {
                if !text.is_empty() {
                    content.insert(q.field.clone(), Value::String(text.to_owned()));
                }
            }
            QuestionKind::Number | QuestionKind::Integer => {
                if !text.is_empty()
                    && let Some(num) = json_number(text)
                {
                    content.insert(q.field.clone(), num);
                }
            }
        }
        if let Some(custom) = &q.custom
            && !text.is_empty()
        {
            content.insert(custom.field.clone(), Value::String(text.to_owned()));
        }
    }
    content
}

/// One question's answer as the user saw it; "" when unanswered or secret.
fn answer_label(q: &Question, a: Option<&Answer>) -> String {
    let Some(a) = a else { return String::new() };
    if q.secret {
        return String::new();
    }
    let text = text_of(q, a);
    if !matches!(
        q.kind,
        QuestionKind::Single | QuestionKind::Multi | QuestionKind::Boolean
    ) {
        return text.to_owned();
    }
    let mut parts: Vec<String> = selection(q, a)
        .into_iter()
        // The note says more than the "직접 입력" choice it came with.
        .filter(|v| !(!text.is_empty() && q.other_value.as_deref() == Some(v.as_str())))
        .filter_map(|v| q.choices.iter().find(|c| c.value == v).map(|c| c.label.clone()))
        .collect();
    if !text.is_empty() {
        parts.push(text.to_owned());
    }
    parts.join(", ")
}

/// A chat message answering a question whose request the agent already withdrew.
pub fn format_late_answer(request: &ElicitationRequest, answers: &Answers) -> String {
    let shown = shown_message(request);
    late_questions(request)
        .into_iter()
        .filter_map(|q| {
            let answer = answer_label(&q, answers.get(&q.field));
            if answer.is_empty() {
                return None;
            }
            let question = if !q.text.is_empty() {
                q.text.as_str()
            } else if !shown.is_empty() {
                shown.as_str()
            } else if !q.header.is_empty() {
                q.header.as_str()
            } else {
                q.field.as_str()
            };
            let quoted = question
                .split('\n')
                .map(|line| format!("> {line}"))
                .collect::<Vec<_>>()
                .join("\n");
            Some(format!("{quoted}\n\n{answer}"))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The record left in the conversation after answering. Secrets are never included.
#[allow(dead_code)]
pub fn answer_notice(questions: &[Question], answers: &Answers) -> String {
    let parts: Vec<String> = questions
        .iter()
        .map(|q| answer_label(q, answers.get(&q.field)))
        .filter(|s| !s.is_empty())
        .collect();
    if !parts.is_empty() {
        return format!("답변했어요: {}", parts.join(" · "));
    }
    if questions.iter().any(|q| q.secret) {
        "답변했어요 (비밀 값은 기록하지 않아요)".to_owned()
    } else {
        "답변했어요".to_owned()
    }
}

/// What a notification says the question is.
#[allow(dead_code)]
pub fn question_summary(request: &ElicitationRequest) -> String {
    let shown = shown_message(request);
    if !shown.is_empty() {
        return shown;
    }
    parse_questions(request)
        .into_iter()
        .next()
        .map(|first| {
            if !first.text.is_empty() {
                first.text
            } else {
                first.header
            }
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use baton_model::ElicitationSchema;
    use serde_json::json;

    fn request(
        properties: Value,
        message: &str,
        required: Option<Vec<&str>>,
        meta: Option<Value>,
    ) -> ElicitationRequest {
        let properties = properties.as_object().cloned().unwrap_or_default();
        ElicitationRequest {
            key: "elicit-1".to_owned(),
            agent_id: "claude".to_owned(),
            session_id: "s".to_owned(),
            tool_call_id: None,
            message: message.to_owned(),
            requested_schema: ElicitationSchema {
                schema_type: Some("object".to_owned()),
                properties,
                required: required.map(|r| r.into_iter().map(ToOwned::to_owned).collect()),
                extra: Map::new(),
            },
            meta: meta.and_then(|m| m.as_object().cloned()),
            late: false,
        }
    }

    fn options() -> Value {
        json!([
            {
                "const": "a",
                "title": "Alpha",
                "description": "first",
                "_meta": { "_claude/askUserQuestionOption": { "preview": "code" } }
            },
            { "const": "b", "title": "Beta" }
        ])
    }

    fn other() -> Value {
        json!({ "type": "string", "title": "Other" })
    }

    #[test]
    fn claude_merges_custom_field_and_reads_previews() {
        let single = request(
            json!({
                "question_0": { "type": "string", "title": "Pick", "oneOf": options() },
                "question_0_custom": other()
            }),
            "Which one?",
            Some(vec!["question_0"]),
            None,
        );
        let qs = parse_questions(&single);
        assert_eq!(qs.len(), 1);
        let q = &qs[0];
        assert_eq!(q.kind, QuestionKind::Single);
        assert_eq!(q.header, "Pick");
        assert_eq!(q.text, "");
        assert_eq!(
            q.custom,
            Some(CustomField {
                field: "question_0_custom".to_owned(),
                required: false,
                replaces: true,
            })
        );
        assert_eq!(
            q.choices[0],
            Choice {
                value: "a".to_owned(),
                label: "Alpha".to_owned(),
                description: Some("first".to_owned()),
                preview: Some("code".to_owned()),
            }
        );
    }

    #[test]
    fn claude_lets_custom_text_replace_choice() {
        let single = request(
            json!({
                "question_0": { "type": "string", "title": "Pick", "oneOf": options() },
                "question_0_custom": other()
            }),
            "Which one?",
            Some(vec!["question_0"]),
            None,
        );
        let qs = parse_questions(&single);
        let mut a = initial_answers(&qs)["question_0"].clone();
        assert!(!is_complete(&qs, &Answers::from([("question_0".to_owned(), a.clone())])));

        a = choose(&qs[0], &a, "b", true);
        let content = Value::Object(build_content(&qs, &Answers::from([("question_0".to_owned(), a.clone())])));
        assert_eq!(content, json!({ "question_0": "b" }));

        a = type_text(&qs[0], &a, "  내 답  ");
        assert!(is_complete(&qs, &Answers::from([("question_0".to_owned(), a.clone())])));
        let content = Value::Object(build_content(&qs, &Answers::from([("question_0".to_owned(), a.clone())])));
        assert_eq!(content, json!({ "question_0_custom": "내 답" }));

        assert_eq!(
            choose(&qs[0], &a, "a", true),
            Answer {
                selected: vec!["a".to_owned()],
                text: String::new(),
            }
        );
    }

    #[test]
    fn claude_handles_several_questions_with_multi_choice() {
        let req = request(
            json!({
                "question_0": { "type": "string", "title": "H1", "description": "First?", "oneOf": options() },
                "question_0_custom": other(),
                "question_1": { "type": "array", "title": "H2", "description": "Second?", "items": { "anyOf": options() } },
                "question_1_custom": other()
            }),
            "",
            None,
            None,
        );
        let qs = parse_questions(&req);
        let summary: Vec<_> = qs
            .iter()
            .map(|q| (q.kind, q.header.as_str(), q.text.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (QuestionKind::Single, "H1", "First?"),
                (QuestionKind::Multi, "H2", "Second?"),
            ]
        );
        let mut multi = initial_answers(&qs)["question_1"].clone();
        multi = choose(&qs[1], &multi, "b", true);
        multi = choose(&qs[1], &multi, "a", true);
        multi = type_text(&qs[1], &multi, "more");
        let content = Value::Object(build_content(&qs, &Answers::from([("question_1".to_owned(), multi)])));
        assert_eq!(content, json!({ "question_1": ["a", "b"], "question_1_custom": "more" }));
    }

    fn codex_request() -> ElicitationRequest {
        request(
            json!({
                "db": {
                    "type": "string",
                    "title": "Which database?",
                    "description": "Storage",
                    "oneOf": [
                        { "const": "pg", "title": "Postgres" },
                        { "const": "None of the above", "title": "None of the above" }
                    ]
                },
                "db_note": { "type": "string", "_meta": { "codex": { "role": "user_note", "questionId": "db" } } },
                "token": { "type": "string", "title": "API token?", "_meta": { "codex": { "isSecret": true } } }
            }),
            CODEX_GENERIC_MESSAGE,
            Some(vec!["db", "token"]),
            Some(json!({ "codex": { "delivery": "async" } })),
        )
    }

    #[test]
    fn codex_reads_question_from_title_and_hides_generic_message() {
        let codex = codex_request();
        let qs = parse_questions(&codex);
        assert_eq!(qs.len(), 2);
        let (db, token) = (&qs[0], &qs[1]);
        assert_eq!(db.text, "Which database?");
        assert_eq!(db.header, "Storage");
        assert_eq!(db.other_value.as_deref(), Some("None of the above"));
        assert_eq!(db.choices[1].value, "None of the above");
        assert_eq!(db.choices[1].label, OTHER_LABEL);
        assert_eq!(token.kind, QuestionKind::Text);
        assert!(token.secret);
        assert_eq!(shown_message(&codex), "");
        assert_eq!(question_summary(&codex), "Which database?");
    }

    #[test]
    fn codex_selects_other_option_for_note_typed_without_choice() {
        let codex = codex_request();
        let qs = parse_questions(&codex);
        let answers = Answers::from([
            (
                "db".to_owned(),
                Answer {
                    selected: Vec::new(),
                    text: "SQLite".to_owned(),
                },
            ),
            (
                "token".to_owned(),
                Answer {
                    selected: Vec::new(),
                    text: " s3cret ".to_owned(),
                },
            ),
        ]);
        assert!(is_complete(&qs, &answers));
        assert_eq!(
            Value::Object(build_content(&qs, &answers)),
            json!({ "db": "None of the above", "db_note": "SQLite", "token": " s3cret " })
        );
        let mut with_choice = answers;
        with_choice.insert(
            "db".to_owned(),
            Answer {
                selected: vec!["pg".to_owned()],
                text: "v16".to_owned(),
            },
        );
        assert_eq!(
            Value::Object(build_content(&qs, &with_choice)),
            json!({ "db": "pg", "db_note": "v16", "token": " s3cret " })
        );
    }

    #[test]
    fn codex_never_puts_secrets_into_chat_text() {
        let codex = codex_request();
        let qs = parse_questions(&codex);
        let answers = Answers::from([
            (
                "db".to_owned(),
                Answer {
                    selected: Vec::new(),
                    text: "SQLite".to_owned(),
                },
            ),
            (
                "token".to_owned(),
                Answer {
                    selected: Vec::new(),
                    text: "s3cret".to_owned(),
                },
            ),
        ]);
        assert!(is_async_question(&codex));
        let late_fields: Vec<_> = late_questions(&codex).into_iter().map(|q| q.field).collect();
        assert_eq!(late_fields, vec!["db"]);
        assert_eq!(format_late_answer(&codex, &answers), "> Which database?\n\nSQLite");
        assert_eq!(answer_notice(&qs, &answers), "답변했어요: SQLite");
    }

    #[test]
    fn codex_takes_question_without_options_as_free_text() {
        let req = request(
            json!({ "name": { "type": "string", "title": "Name?", "description": "N" } }),
            "",
            None,
            Some(json!({ "codex": {} })),
        );
        let qs = parse_questions(&req);
        assert_eq!(qs[0].kind, QuestionKind::Text);
        assert_eq!(qs[0].text, "Name?");
        assert_eq!(qs[0].header, "N");
        assert!(qs[0].choices.is_empty());
    }

    fn plain_mcp_form() -> ElicitationRequest {
        request(
            json!({
                "name": { "type": "string", "title": "Name", "minLength": 2 },
                "ratio": { "type": "number" },
                "count": { "type": "integer", "default": 3 },
                "ok": { "type": "boolean", "default": false },
                "color": { "type": "string", "enum": ["r", "g"], "enumNames": ["Red", "Green"] },
                "tags": { "type": "array", "items": { "type": "string", "enum": ["x", "y"] }, "maxItems": 1 }
            }),
            "",
            Some(vec!["name"]),
            None,
        )
    }

    #[test]
    fn plain_mcp_parses_types_and_defaults() {
        let form = plain_mcp_form();
        let qs = parse_questions(&form);
        let kinds: Vec<_> = qs.iter().map(|q| q.kind).collect();
        assert_eq!(
            kinds,
            vec![
                QuestionKind::Text,
                QuestionKind::Number,
                QuestionKind::Integer,
                QuestionKind::Boolean,
                QuestionKind::Single,
                QuestionKind::Multi,
            ]
        );
        let mut answers = initial_answers(&qs);
        assert!(!is_complete(&qs, &answers));
        answers.insert(
            "name".to_owned(),
            Answer {
                selected: Vec::new(),
                text: "Kim".to_owned(),
            },
        );
        assert_eq!(
            Value::Object(build_content(&qs, &answers)),
            json!({ "name": "Kim", "count": 3, "ok": false })
        );
        assert_eq!(
            format_late_answer(&form, &answers),
            "> Name\n\nKim\n\n> count\n\n3\n\n> ok\n\n아니요"
        );
    }

    #[test]
    fn plain_mcp_validates_numbers_and_limits() {
        let form = plain_mcp_form();
        let qs = parse_questions(&form);
        let mut base = initial_answers(&qs);
        let text = |v: &str| Answer {
            selected: Vec::new(),
            text: v.to_owned(),
        };
        base.insert("name".to_owned(), text("Kim"));

        let mut bad = base.clone();
        bad.insert("ratio".to_owned(), text("abc"));
        assert!(!is_complete(&qs, &bad));

        let mut bad = base.clone();
        bad.insert("count".to_owned(), text("1.5"));
        assert!(!is_complete(&qs, &bad));

        let mut bad = base.clone();
        bad.insert("name".to_owned(), text("K"));
        assert!(!is_complete(&qs, &bad));

        let mut bad = base.clone();
        bad.insert(
            "tags".to_owned(),
            Answer {
                selected: vec!["x".to_owned(), "y".to_owned()],
                text: String::new(),
            },
        );
        assert!(!is_complete(&qs, &bad));

        let mut ok = base;
        ok.insert("ratio".to_owned(), text("1.5"));
        assert_eq!(build_content(&qs, &ok).get("ratio"), Some(&json!(1.5)));
    }

    #[test]
    fn empty_form_is_a_confirmation() {
        let empty = request(json!({}), "Proceed?", None, None);
        assert!(parse_questions(&empty).is_empty());
        assert!(is_complete(&[], &Answers::new()));
        assert!(build_content(&[], &Answers::new()).is_empty());
        assert_eq!(question_summary(&empty), "Proceed?");
    }

    #[test]
    fn can_submit_rules_match_question_form_ts() {
        let asked = request(
            json!({
                "question_0": {
                    "type": "string",
                    "title": "색상 선택",
                    "_meta": { "codex": { "isOther": true, "isSecret": false } },
                    "oneOf": [
                        { "const": "빨강", "title": "빨강" },
                        {
                            "const": "None of the above",
                            "title": "None of the above",
                            "description": "Provide a different answer in the note field."
                        }
                    ]
                },
                "question_0_note": { "type": "string", "_meta": { "codex": { "questionId": "question_0", "role": "user_note" } } }
            }),
            "Codex keeps working while you answer. An answer sent after it finishes is not delivered.",
            None,
            Some(json!({ "codex": { "delivery": "async" } })),
        );
        let qs = parse_questions(&asked);
        let mut answers = initial_answers(&qs);
        assert!(!can_submit(&asked, &qs, &answers));
        assert_eq!(shown_message(&asked), "");
        assert_eq!(question_summary(&asked), "색상 선택");
        assert_eq!(qs[0].choices[1].label, OTHER_LABEL);
        assert_eq!(qs[0].choices[1].description, None);

        let chosen = choose(&qs[0], &answers["question_0"], "빨강", true);
        answers.insert("question_0".to_owned(), chosen);
        assert!(can_submit(&asked, &qs, &answers));
        assert_eq!(format_late_answer(&asked, &answers), "> 색상 선택\n\n빨강");

        let form = request(json!({ "name": { "type": "string" } }), "", None, None);
        let fqs = parse_questions(&form);
        assert!(can_submit(&form, &fqs, &initial_answers(&fqs)));

        let empty = request(json!({}), "", None, None);
        assert!(can_submit(&empty, &[], &Answers::new()));
    }
}
