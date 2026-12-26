//! What the editor makes of the language servers' answers: edits, the completion list, hover texts,
//! symbols. Pure; `code_view_lsp.rs` ties it to the editors, [`crate::lsp`] to the servers.

use std::{ops::Range, rc::Rc};

use baton_bridge::lsp::{
    DocumentSymbol,
    types::{
        CompletionItem, CompletionItemTag, CompletionTextEdit, Diagnostic, DiagnosticSeverity, Documentation, Hover,
        HoverContents, InsertTextFormat, MarkedString, MarkupContent, MarkupKind, Position, SymbolKind, TextEdit,
    },
};
use gpui_component::input::{Rope, RopeExt as _};

use crate::{code::Place, fuzzy, lsp::severity};

/// More rows than this nobody looks through.
pub const MAX_ITEMS: usize = 200;
/// How far from the cursor a [`ticket`](tickets) reaches where there is text on both sides, in characters.
const TICKET_REACH: usize = 24;

/// A command about the code, for the document in front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LanguageCommand {
    NextProblem,
    PrevProblem,
    Definition,
    References,
    Rename,
    Format,
    Complete,
    Restart,
}

/// Places to choose from: references, or several definitions.
#[derive(Clone, Debug, PartialEq)]
pub struct PlaceList {
    pub title: String,
    pub places: Vec<FoundPlace>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FoundPlace {
    pub path: String,
    pub place: Place,
    /// The line it is in, trimmed.
    pub text: String,
}

pub fn place(at: Position) -> Place {
    Place { line: at.line as usize + 1, column: at.character as usize + 1 }
}

/// The bytes a range of a server means in the text, whatever its size.
pub fn bytes(text: &Rope, range: &baton_bridge::lsp::types::Range) -> Range<usize> {
    let start = text.position_to_offset(&range.start).min(text.len());
    start..text.position_to_offset(&range.end).clamp(start, text.len())
}

// ---- edits ----

/// Replacements in one text, in order and without overlaps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edits(Vec<(Range<usize>, String)>);

impl Edits {
    /// `None` if two of them overlap, which no server may send.
    pub fn new(mut edits: Vec<(Range<usize>, String)>) -> Option<Self> {
        // Insertions at one place stay in the order they came in, before a replacement that starts there.
        edits.sort_by_key(|(range, _)| (range.start, range.end));
        let apart = edits.windows(2).all(|two| two[0].0.end <= two[1].0.start);
        apart.then_some(Self(edits))
    }

    pub fn from_server(text: &Rope, edits: &[TextEdit]) -> Option<Self> {
        let crlf = text.chars().any(|c| c == '\r');
        Self::new(
            edits
                .iter()
                .map(|edit| {
                    let new = if crlf { edit.new_text.clone() } else { edit.new_text.replace("\r\n", "\n") };
                    (bytes(text, &edit.range), new)
                })
                .collect(),
        )
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &(Range<usize>, String)> {
        self.0.iter()
    }

    /// Where the last one ends.
    pub fn end(&self) -> usize {
        self.0.last().map_or(0, |(range, _)| range.end)
    }

    /// All of them as one replacement, which is one step of an undo history.
    pub fn joined(&self, text: &Rope) -> Option<(Range<usize>, String)> {
        let span = self.0.first()?.0.start..self.0.last()?.0.end;
        let (mut new, mut at) = (String::new(), span.start);
        for (range, replacement) in &self.0 {
            new.extend(text.slice(at..range.start).chunks());
            new.push_str(replacement);
            at = range.end;
        }
        Some((span, new))
    }

    pub fn applied(&self, text: &Rope) -> String {
        let Some((span, new)) = self.joined(text) else { return text.to_string() };
        let mut all = String::with_capacity(text.len() + new.len() - span.len());
        all.extend(text.slice(..span.start).chunks());
        all.push_str(&new);
        all.extend(text.slice(span.end..).chunks());
        all
    }

    /// Where something at this offset is afterwards. Inside replaced text it stays as far from its
    /// start as the new text allows.
    pub fn moved(&self, offset: usize) -> usize {
        let mut delta = 0isize;
        for (range, new) in &self.0 {
            if range.end <= offset && !(range.start == offset && range.is_empty()) {
                delta += new.len() as isize - range.len() as isize;
            } else if range.start < offset {
                let mut inside = (offset - range.start).min(new.len());
                while !new.is_char_boundary(inside) {
                    inside -= 1;
                }
                return (range.start as isize + delta) as usize + inside;
            } else {
                break;
            }
        }
        (offset as isize + delta) as usize
    }
}

// ---- problems ----

/// A problem at its place in the text of an open editor.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub range: Range<usize>,
    pub diagnostic: Rc<Diagnostic>,
}

/// The problems at their places, by place. Whatever the servers say, the ranges are within the text.
pub fn problems(text: &Rope, diagnostics: &[Diagnostic]) -> Vec<Problem> {
    let mut problems: Vec<Problem> = diagnostics
        .iter()
        .map(|diagnostic| Problem { range: bytes(text, &diagnostic.range), diagnostic: Rc::new(diagnostic.clone()) })
        .collect();
    problems.sort_by_key(|problem| (problem.range.start, severity_order(&problem.diagnostic)));
    problems
}

/// Moves the problems with an edit until the servers have looked again. Those in replaced text go.
pub fn shift(problems: &mut Vec<Problem>, start: usize, old_end: usize, new_end: usize) {
    let after = |at: usize| at - old_end + new_end;
    problems.retain_mut(|problem| {
        let Range { start: from, end: to } = problem.range;
        if to < start || (to == start && from < start) {
            // Before it. What is typed at the end of a word isn't part of its problem.
        } else if from >= old_end {
            problem.range = after(from)..after(to);
        } else if from <= start && to >= old_end {
            problem.range.end = after(to);
        } else if from >= start && to <= old_end {
            return false;
        } else if from < start {
            problem.range.end = start;
        } else {
            problem.range = new_end..after(to);
        }
        true
    });
}

/// What is underlined for a problem: at least one character, even where the server names only a place.
pub fn visible_range(text: &Rope, range: &Range<usize>) -> Range<usize> {
    let end = range.end.min(text.len());
    let start = range.start.min(end);
    if start < end {
        return start..end;
    }
    let next = text.chars_at(start).next().filter(|c| !matches!(c, '\n' | '\r'));
    if let Some(next) = next {
        return start..start + next.len_utf8();
    }
    let before = text.chars_at(start).reversed().next().filter(|c| !matches!(c, '\n' | '\r'));
    before.map_or(start..start, |before| start - before.len_utf8()..start)
}

/// The next problem after the cursor, or the last one before it; goes around at the ends. Hints don't count.
pub fn next_problem(problems: &[Problem], cursor: usize, next: bool) -> Option<&Problem> {
    let mut found = problems.iter().filter(|problem| severity(&problem.diagnostic) != DiagnosticSeverity::HINT);
    let mut all = found.clone();
    if next {
        all.find(|problem| problem.range.start > cursor).or_else(|| found.next())
    } else {
        all.rfind(|problem| problem.range.start < cursor).or_else(|| found.next_back())
    }
}

pub fn severity_order(problem: &Diagnostic) -> u8 {
    match severity(problem) {
        DiagnosticSeverity::ERROR => 0,
        DiagnosticSeverity::WARNING => 1,
        DiagnosticSeverity::INFORMATION => 2,
        _ => 3,
    }
}

pub fn severity_name(problem: &Diagnostic) -> &'static str {
    ["오류", "경고", "정보", "힌트"][severity_order(problem) as usize]
}

/// Who reports it, such as `rustc E0308`.
pub fn problem_source(problem: &Diagnostic) -> Option<String> {
    use baton_bridge::lsp::types::NumberOrString;
    let code = problem.code.as_ref().map(|code| match code {
        NumberOrString::Number(number) => number.to_string(),
        NumberOrString::String(code) => code.clone(),
    });
    let parts: Vec<String> = problem.source.clone().into_iter().chain(code).filter(|part| !part.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

// ---- hover ----

/// Plain text as Markdown that shows just that.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (at, line) in text.trim().lines().enumerate() {
        if at > 0 {
            out.push_str("  \n");
        }
        for c in line.chars() {
            if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' | '~') {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out
}

fn fenced(language: &str, code: &str) -> String {
    let fence = if code.contains("```") { "````" } else { "```" };
    format!("{fence}{language}\n{}\n{fence}", code.trim_end())
}

fn marked(text: &MarkedString) -> String {
    match text {
        MarkedString::String(text) => text.clone(),
        MarkedString::LanguageString(code) => fenced(&code.language, &code.value),
    }
}

fn hover_markdown(hover: &Hover) -> String {
    match &hover.contents {
        HoverContents::Scalar(text) => marked(text),
        HoverContents::Array(texts) => texts.iter().map(marked).collect::<Vec<_>>().join("\n\n"),
        HoverContents::Markup(MarkupContent { kind: MarkupKind::PlainText, value }) => plain(value),
        HoverContents::Markup(MarkupContent { value, .. }) => value.clone(),
    }
}

/// What the popover at a place says: its problems, then what the server knows about it.
pub fn hover_text(problems: &[Problem], hover: Option<&Hover>) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut problems: Vec<&Problem> = problems.iter().collect();
    problems.sort_by_key(|problem| severity_order(&problem.diagnostic));
    for problem in problems {
        let source = problem_source(&problem.diagnostic).map(|source| format!(" _{}_", plain(&source)));
        let (name, message) = (severity_name(&problem.diagnostic), plain(&problem.diagnostic.message));
        let part = format!("**{name}** {message}{}", source.unwrap_or_default());
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    let told = hover.map(hover_markdown).filter(|text| !text.trim().is_empty());
    if let Some(told) = told {
        if !parts.is_empty() {
            parts.push("---".into());
        }
        parts.push(told);
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

pub fn markdown(value: String) -> HoverContents {
    HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value })
}

// ---- completion ----

/// Part of a name in the languages there are servers for. Hangul and other scripts are put together by
/// an input method and mostly belong to comments and texts.
pub fn is_word_char(c: char) -> bool {
    c == '_' || c == '$' || c.is_ascii_alphanumeric() || (c.is_alphabetic() && ('\u{c0}'..'\u{250}').contains(&c))
}

/// Where the word before the cursor starts.
pub fn word_start(text: &Rope, cursor: usize) -> usize {
    let word = text.chars_at(cursor).reversed().take_while(|c| is_word_char(*c));
    cursor - word.map(char::len_utf8).sum::<usize>()
}

/// Whether what was just typed asks for completions by itself.
pub fn asks(typed: &str, triggers: &[char]) -> bool {
    let mut chars = typed.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return false };
    is_word_char(c) || triggers.contains(&c)
}

/// An item of the menu, with what choosing it does.
#[derive(Clone, Debug)]
pub struct Choice {
    /// As the server sent it, for `completionItem/resolve`.
    pub item: CompletionItem,
    pub range: Range<usize>,
    pub text: String,
    /// The edit the menu makes instead, see [`tickets`].
    pub ticket: Option<Range<usize>>,
    /// The item has everything the server knows about it.
    pub resolved: bool,
}

/// The items for a word, the best first.
pub struct Menu {
    /// For the library's menu, in the order of `choices`.
    pub shown: Vec<CompletionItem>,
    pub choices: Vec<Choice>,
}

/// Servers are told that we don't know snippets; some send them anyway.
fn without_placeholders(snippet: &str) -> String {
    let mut out = String::with_capacity(snippet.len());
    let mut chars = snippet.chars().peekable();
    let mut depth = 0;
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            '$' if chars.peek().is_some_and(char::is_ascii_digit) => while chars.next_if(char::is_ascii_digit).is_some() {},
            '$' if chars.peek() == Some(&'{') => {
                chars.next();
                while chars.next_if(char::is_ascii_digit).is_some() {}
                chars.next_if_eq(&':');
                depth += 1;
            }
            '}' if depth > 0 => depth -= 1,
            c => out.push(c),
        }
    }
    out
}

fn inserted(item: &CompletionItem) -> String {
    let text = match &item.text_edit {
        Some(CompletionTextEdit::Edit(edit)) => &edit.new_text,
        Some(CompletionTextEdit::InsertAndReplace(edit)) => &edit.new_text,
        None => item.insert_text.as_ref().unwrap_or(&item.label),
    };
    if item.insert_text_format == Some(InsertTextFormat::SNIPPET) { without_placeholders(text) } else { text.clone() }
}

/// What an item replaces. The list was asked for when `asked` characters of the word were typed; by now it
/// reaches to `cursor`.
fn replaced(item: &CompletionItem, text: &Rope, start: usize, asked: usize, cursor: usize) -> Range<usize> {
    let range = match &item.text_edit {
        Some(CompletionTextEdit::Edit(edit)) => &edit.range,
        Some(CompletionTextEdit::InsertAndReplace(edit)) => &edit.insert,
        None => return start..cursor,
    };
    let from = bytes(text, range).start.min(start);
    // Its end is counted in the text of then, on the cursor's line.
    let row = text.offset_to_point(cursor).row;
    let asked_column = text.slice(text.line_start_offset(row)..start).chars().count() + asked;
    let end = if range.end.line as usize == row { range.end.character as usize } else { 0 };
    let rest = text.chars_at(cursor).take(end.saturating_sub(asked_column)).take_while(|c| *c != '\n');
    from..cursor + rest.map(char::len_utf8).sum::<usize>()
}

/// Ranges around the cursor that differ from each other.
///
/// The library's menu makes the edit of the chosen item without saying which one that was, and knows no
/// further edits such as imports. So every item gets one of these to replace by the same text, which
/// changes nothing and isn't a step of the undo history, and the editor makes the real edits when it sees
/// which range that was. `None` if the text around the cursor is too short for so many.
pub fn tickets(text: &Rope, cursor: usize, count: usize) -> Option<Vec<Range<usize>>> {
    let steps = |forward: bool, reach: usize| -> Vec<usize> {
        let mut at = cursor;
        let mut ends = vec![cursor];
        let chars: Box<dyn Iterator<Item = char>> =
            if forward { Box::new(text.chars_at(cursor)) } else { Box::new(text.chars_at(cursor).reversed()) };
        for c in chars.take_while(|c| *c != '\r').take(reach) {
            at = if forward { at + c.len_utf8() } else { at - c.len_utf8() };
            ends.push(at);
        }
        ends
    };
    // At the end of a text there is only one side to reach to.
    let mut after = steps(true, TICKET_REACH);
    let before = steps(false, TICKET_REACH.max(count / after.len() + 1));
    if before.len() <= TICKET_REACH {
        after = steps(true, TICKET_REACH.max(count / before.len() + 1));
    }
    if before.len() * after.len() <= count {
        return None;
    }
    let ranges = before.iter().flat_map(|&start| after.iter().map(move |&end| start..end));
    Some(ranges.filter(|range| !range.is_empty()).take(count).collect())
}

/// Sorts what the server sent for the word as it is now.
pub fn menu(items: &[CompletionItem], text: &Rope, start: usize, asked: usize, cursor: usize) -> Menu {
    /// Lower is better: starts with the word, does so in another case, has its letters.
    struct Rank {
        tier: u8,
        score: f64,
        at: usize,
        range: Range<usize>,
    }
    let word_of = |from: usize| text.slice(from.min(cursor)..cursor).to_string();
    let (word, mut last) = (word_of(start), (start, word_of(start)));
    let mut ranks: Vec<Rank> = Vec::new();
    for (at, item) in items.iter().enumerate() {
        let range = replaced(item, text, start, asked, cursor);
        if last.0 != range.start {
            last = (range.start, word_of(range.start));
        }
        let name = item.filter_text.as_deref().unwrap_or(&item.label);
        let typed = last.1.as_str();
        // Compared from the word on if the name doesn't have what is before it.
        let Some(found) = fuzzy::score(typed, name).or_else(|| fuzzy::score(&word, name)) else { continue };
        let typed = if name.get(..typed.len()).is_some_and(|head| head.eq_ignore_ascii_case(typed)) { typed } else { &word };
        let head = name.get(..typed.len());
        let tier = match head {
            Some(head) if head == typed => 0,
            Some(head) if head.eq_ignore_ascii_case(typed) => 1,
            _ => 2,
        };
        ranks.push(Rank { tier, score: if tier < 2 { 0. } else { found.score }, at, range });
    }
    let key = |at: usize| (items[at].sort_text.as_deref().unwrap_or(&items[at].label), items[at].label.as_str());
    let wanted = |at: usize| word.is_empty() && items[at].preselect == Some(true);
    ranks.sort_by(|a, b| {
        wanted(b.at)
            .cmp(&wanted(a.at))
            .then(a.tier.cmp(&b.tier))
            .then(b.score.total_cmp(&a.score))
            .then_with(|| key(a.at).cmp(&key(b.at)))
    });
    ranks.truncate(MAX_ITEMS);

    let mut tickets = tickets(text, cursor, ranks.len()).map(Vec::into_iter);
    let mut menu = Menu { shown: Vec::with_capacity(ranks.len()), choices: Vec::with_capacity(ranks.len()) };
    for rank in ranks {
        let item = items[rank.at].clone();
        let ticket = tickets.as_mut().and_then(Iterator::next);
        let choice = Choice { text: inserted(&item), range: rank.range, ticket, resolved: false, item };
        menu.shown.push(shown(&choice, text));
        menu.choices.push(choice);
    }
    menu
}

/// The first line, not too long.
fn short(text: &str, limit: usize) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

/// The item as the library's menu gets it.
pub fn shown(choice: &Choice, text: &Rope) -> CompletionItem {
    let item = &choice.item;
    let more = item.label_details.as_ref();
    let label = format!("{}{}", item.label, more.and_then(|more| more.detail.as_deref()).unwrap_or_default());
    let detail = more.and_then(|more| more.description.as_deref()).or(item.detail.as_deref());
    let (range, new_text) = match &choice.ticket {
        Some(ticket) => (ticket, text.slice(ticket.clone()).to_string()),
        None => (&choice.range, choice.text.clone()),
    };
    let range = baton_bridge::lsp::types::Range {
        start: text.offset_to_position(range.start),
        end: text.offset_to_position(range.end),
    };
    let old = item.deprecated == Some(true)
        || item.tags.as_ref().is_some_and(|tags| tags.contains(&CompletionItemTag::DEPRECATED));
    CompletionItem {
        label: short(&label, 80),
        detail: detail.map(|detail| short(detail, 60)).filter(|detail| !detail.is_empty()),
        documentation: documentation(item),
        deprecated: Some(old),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
        ..CompletionItem::default()
    }
}

/// The text about an item and its signature; none if there is only what the row says. The text comes
/// first: where there is little room, the library shows the first line only.
fn documentation(item: &CompletionItem) -> Option<Documentation> {
    let text = match item.documentation.as_ref()? {
        Documentation::String(text) => plain(text),
        Documentation::MarkupContent(MarkupContent { kind: MarkupKind::PlainText, value }) => plain(value),
        Documentation::MarkupContent(MarkupContent { value, .. }) => value.clone(),
    };
    if text.trim().is_empty() {
        return None;
    }
    let signature = item.detail.as_deref().filter(|detail| !detail.trim().is_empty());
    let value = match signature {
        Some(signature) => format!("{}\n\n{}", text.trim(), fenced("", signature)),
        None => text.trim().to_owned(),
    };
    Some(Documentation::MarkupContent(MarkupContent { kind: MarkupKind::Markdown, value }))
}

/// The characters of a label the menu paints. `query` is all that was typed since the menu opened.
pub fn highlight(query: &str, item: &CompletionItem) -> Vec<Range<usize>> {
    let start = query.char_indices().rev().take_while(|(_, c)| is_word_char(*c)).last().map_or(query.len(), |(at, _)| at);
    let word = &query[start..];
    match fuzzy::score(word, &item.label) {
        Some(found) if !word.is_empty() => fuzzy::byte_ranges(&item.label, &found.indices),
        _ => Vec::new(),
    }
}

// ---- symbols ----

/// A symbol of a file as a row; its parents come before it.
#[derive(Clone, Debug, PartialEq)]
pub struct SymbolRow {
    pub name: String,
    pub detail: String,
    pub kind: SymbolKind,
    pub depth: usize,
    pub place: Place,
}

pub fn symbol_rows(symbols: &[DocumentSymbol]) -> Vec<SymbolRow> {
    fn add(symbols: &[DocumentSymbol], depth: usize, rows: &mut Vec<SymbolRow>) {
        for symbol in symbols {
            rows.push(SymbolRow {
                name: symbol.name.clone(),
                detail: symbol.detail.as_deref().map(|detail| short(detail, 60)).unwrap_or_default(),
                kind: symbol.kind,
                depth,
                place: place(symbol.selection_range.start),
            });
            add(&symbol.children, depth + 1, rows);
        }
    }
    let mut rows = Vec::new();
    add(symbols, 0, &mut rows);
    rows
}

/// The rows that match, each with its matched characters, and their parents without any.
pub fn find_symbols(query: &str, rows: &[SymbolRow]) -> Vec<(usize, Vec<usize>)> {
    let query = query.trim();
    if query.is_empty() {
        return (0..rows.len()).map(|at| (at, Vec::new())).collect();
    }
    let mut found: Vec<Option<Vec<usize>>> =
        rows.iter().map(|row| fuzzy::score(query, &row.name).map(|found| found.indices)).collect();
    // From the end, so that a parent is known to be needed when it is reached.
    let mut needed = 0;
    for at in (0..rows.len()).rev() {
        let depth = rows[at].depth;
        if found[at].is_none() && needed > depth {
            found[at] = Some(Vec::new());
        }
        if found[at].is_some() {
            needed = depth;
        } else {
            needed = needed.min(depth);
        }
    }
    found.into_iter().enumerate().filter_map(|(at, found)| Some((at, found?))).collect()
}

/// The best match among found rows, to be selected first.
pub fn best_symbol(query: &str, rows: &[SymbolRow], found: &[(usize, Vec<usize>)]) -> usize {
    let score = |at: usize| fuzzy::score(query.trim(), &rows[at].name).map(|found| found.score);
    let mut best = (0, f64::MIN);
    for (row, (at, matched)) in found.iter().enumerate() {
        let score = score(*at).filter(|_| !matched.is_empty()).unwrap_or(f64::MIN);
        if score > best.1 {
            best = (row, score);
        }
    }
    best.0
}

pub fn kind_name(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::FILE => "파일",
        SymbolKind::MODULE | SymbolKind::NAMESPACE | SymbolKind::PACKAGE => "모듈",
        SymbolKind::CLASS => "클래스",
        SymbolKind::METHOD => "메서드",
        SymbolKind::PROPERTY => "속성",
        SymbolKind::FIELD => "필드",
        SymbolKind::CONSTRUCTOR => "생성자",
        SymbolKind::ENUM => "열거형",
        SymbolKind::ENUM_MEMBER => "열거 값",
        SymbolKind::INTERFACE => "인터페이스",
        SymbolKind::FUNCTION => "함수",
        SymbolKind::VARIABLE => "변수",
        SymbolKind::CONSTANT => "상수",
        SymbolKind::STRUCT => "구조체",
        SymbolKind::TYPE_PARAMETER => "타입",
        SymbolKind::OBJECT => "객체",
        SymbolKind::EVENT => "이벤트",
        SymbolKind::OPERATOR => "연산자",
        _ => "값",
    }
}

#[cfg(test)]
#[path = "code_lsp_tests.rs"]
mod tests;
