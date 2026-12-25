//! Search in the texts of past conversations, a port of `src/commands/conversationSearch.ts`. No GPUI here.
//!
//! The conversations are read once into an [`Index`]: a [`Reading`] copies the texts on the main
//! thread in short steps, [`prepare`] does the rest elsewhere. After that every search shares the
//! same [`Conversation`]s, and only those that changed are read again.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use baton_model::{AppState, Changes, ChatItem, Session};

use crate::{fuzzy::lower, shell_tabs::base_name};

/// How many hits are listed at first, in all conversations and in one.
pub const LIMIT: usize = 200;
pub const PER_CHAT: usize = 5;
/// Characters shown before and after the first match.
const CONTEXT: usize = 60;

/// A text on one line, and the same in lower case, character for character.
#[derive(Debug, Default)]
struct Text {
    shown: String,
    lower: String,
}

impl Text {
    fn new(raw: &str) -> Self {
        let mut shown = String::with_capacity(raw.len());
        for word in raw.split_whitespace() {
            if !shown.is_empty() {
                shown.push(' ');
            }
            shown.push_str(word);
        }
        let lower = if shown.is_ascii() { shown.to_ascii_lowercase() } else { shown.chars().map(lower).collect() };
        Self { shown, lower }
    }

    fn has_all(&self, terms: &[String]) -> bool {
        terms.iter().all(|term| self.lower.contains(term.as_str()))
    }

    /// The part around the first match. `None` unless every term is in the text.
    fn snippet(&self, terms: &[String]) -> Option<Snippet> {
        // The earliest match, the longest of those that start there.
        let mut first: Option<(usize, &String)> = None;
        for term in terms {
            let at = self.lower.find(term.as_str())?;
            if first.is_none_or(|(best, of)| at < best || (at == best && term.len() > of.len())) {
                first = Some((at, term));
            }
        }
        let (at, term) = first?;
        let text = self.shown.as_str();
        // A letter can take more bytes in one case than in the other, so places are converted by characters.
        let forward = |from: usize, chars: usize| text[from..].char_indices().nth(chars).map_or(text.len(), |(at, _)| from + at);
        let first_start = forward(0, self.lower[..at].chars().count());
        let first_end = forward(first_start, term.chars().count());
        let mut start = text[..first_start].char_indices().rev().nth(CONTEXT - 1).map_or(0, |(at, _)| at);
        let mut end = forward(first_end, CONTEXT);

        // Whole words only, without cutting into the match.
        if start > 0 {
            if !text[..start].ends_with(' ')
                && let Some(space) = text[start..first_start].find(' ')
            {
                start += space;
            }
            start = first_start - text[start..first_start].trim_start_matches(' ').len();
        }
        if end < text.len() {
            if !text[end..].starts_with(' ')
                && let Some(space) = text[first_end..end].rfind(' ').filter(|&space| space > 0)
            {
                end = first_end + space;
            }
            end = first_end + text[first_end..end].trim_end_matches(' ').len();
        }

        let prefix = if start > 0 { "…" } else { "" };
        let suffix = if end < text.len() { "…" } else { "" };
        let body = &text[start..end];
        let matched = matches_in(body, terms).into_iter().map(|range| range.start + prefix.len()..range.end + prefix.len());
        Some(Snippet { matched: matched.collect(), text: format!("{prefix}{body}{suffix}") })
    }
}

/// Where the terms are in `body`, as sorted byte ranges; touching ones are joined.
fn matches_in(body: &str, terms: &[String]) -> Vec<Range<usize>> {
    let chars: Vec<(usize, char)> = body.char_indices().map(|(at, c)| (at, lower(c))).collect();
    let byte = |index: usize| chars.get(index).map_or(body.len(), |(at, _)| *at);
    let mut found: Vec<Range<usize>> = Vec::new();
    for term in terms {
        let term: Vec<char> = term.chars().collect();
        let mut at = 0;
        while at + term.len() <= chars.len() {
            if chars[at..at + term.len()].iter().map(|(_, c)| c).eq(&term) {
                found.push(byte(at)..byte(at + term.len()));
                at += term.len();
            } else {
                at += 1;
            }
        }
    }
    found.sort_by_key(|range| (range.start, range.end));
    let mut joined: Vec<Range<usize>> = Vec::new();
    for range in found {
        match joined.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => joined.push(range),
        }
    }
    joined
}

#[derive(Debug, PartialEq)]
pub struct Snippet {
    pub text: String,
    /// The matches, as byte ranges of `text`.
    pub matched: Vec<Range<usize>>,
}

#[derive(Debug)]
struct Message {
    id: String,
    text: Text,
}

/// What is searched of one conversation. Shared by the searches and their results.
#[derive(Debug)]
pub struct Conversation {
    pub key: String,
    pub title: String,
    /// The last part of its folder's path.
    pub workspace: String,
    pub updated_at: u64,
    /// A lead handed it out.
    pub is_task: bool,
    title_text: Text,
    messages: Vec<Message>,
}

impl Conversation {
    /// The transcript item of a message.
    pub fn item_id(&self, message: usize) -> &str {
        &self.messages[message].id
    }

    /// A hit as it is listed; `None` is the title.
    pub fn snippet(&self, message: Option<usize>, terms: &[String]) -> Option<Snippet> {
        message.map_or(&self.title_text, |at| &self.messages[at].text).snippet(terms)
    }
}

/// The hits of one conversation.
#[derive(Debug)]
pub struct Group {
    pub chat: Arc<Conversation>,
    /// The messages that match, in their order. Empty: only the title does.
    pub messages: Vec<usize>,
    /// How many hits are listed at first.
    shown: usize,
}

impl Group {
    /// The hits to list; `None` is the title.
    pub fn hits(&self, all: bool) -> Vec<Option<usize>> {
        if self.messages.is_empty() {
            return vec![None];
        }
        let count = if all { self.messages.len() } else { self.shown };
        self.messages[..count].iter().copied().map(Some).collect()
    }

    /// How many hits aren't listed at first.
    pub fn more(&self) -> usize {
        self.messages.len().saturating_sub(self.shown)
    }
}

#[derive(Debug, Default)]
pub struct Found {
    pub terms: Vec<String>,
    pub groups: Vec<Group>,
}

/// The conversations with a message that has every word of the query, or else a title that has. They
/// come in the given order; at most `limit` hits are listed, `per_chat` of them in one conversation.
/// `None` as soon as the result isn't `wanted` any more.
pub fn search(
    chats: &[Arc<Conversation>],
    query: &str,
    limit: usize,
    per_chat: usize,
    wanted: impl Fn() -> bool,
) -> Option<Found> {
    let mut terms: Vec<String> = Vec::new();
    for word in query.split_whitespace() {
        let term: String = word.chars().map(lower).collect();
        if !terms.contains(&term) {
            terms.push(term);
        }
    }
    let mut found = Found { terms, groups: Vec::new() };
    if found.terms.is_empty() || per_chat == 0 {
        return Some(found);
    }
    let mut left = limit;
    for chat in chats {
        if left == 0 {
            break;
        }
        let mut messages = Vec::new();
        for (at, message) in chat.messages.iter().enumerate() {
            if !wanted() {
                return None;
            }
            if message.text.has_all(&found.terms) {
                messages.push(at);
            }
        }
        if messages.is_empty() && !chat.title_text.has_all(&found.terms) {
            continue;
        }
        let shown = messages.len().max(1).min(per_chat).min(left);
        left -= shown;
        found.groups.push(Group { chat: chat.clone(), messages, shown });
    }
    wanted().then_some(found)
}

/// The conversations read so far.
#[derive(Default)]
pub struct Index {
    chats: HashMap<String, Arc<Conversation>>,
    /// Changed since they were copied.
    stale: HashSet<String>,
}

impl Index {
    pub fn changed(&mut self, changes: &Changes) {
        self.stale.extend(changes.sessions.keys().cloned());
    }

    /// What has to be read before a search, if anything.
    pub fn read(&self, state: &AppState) -> Option<Reading> {
        let known = |key: &String| self.chats.contains_key(key) && !self.stale.contains(key);
        let left: Vec<String> =
            state.sessions.iter().filter(|s| !s.draft && !known(&s.key)).map(|s| s.key.clone()).collect();
        (!left.is_empty()).then_some(Reading { left, current: None, done: Vec::new() })
    }

    /// Takes in what was read. What changed after it was copied is still stale.
    pub fn add(&mut self, read: Vec<Conversation>) {
        for chat in read {
            self.chats.insert(chat.key.clone(), Arc::new(chat));
        }
    }

    /// Every conversation, the latest first.
    pub fn list(&self, state: &AppState) -> Vec<Arc<Conversation>> {
        let known = state.sessions.iter().filter(|s| !s.draft).filter_map(|s| self.chats.get(&s.key));
        let mut chats: Vec<_> = known.cloned().collect();
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.updated_at));
        chats
    }
}

/// The untouched texts of a conversation.
pub struct Copied {
    key: String,
    title: String,
    cwd: String,
    updated_at: u64,
    is_task: bool,
    /// How many items were looked at.
    items: usize,
    messages: Vec<(String, String)>,
}

impl Copied {
    fn new(session: &Session) -> Self {
        Self {
            key: session.key.clone(),
            title: session.title.clone(),
            cwd: session.cwd.clone(),
            updated_at: session.updated_at,
            is_task: session.parent.is_some(),
            items: 0,
            messages: Vec::new(),
        }
    }
}

/// Copies conversations bit by bit.
pub struct Reading {
    left: Vec<String>,
    current: Option<Copied>,
    done: Vec<Copied>,
}

impl Reading {
    /// Copies for about `budget`, and at least one item if any is left. True once everything is copied.
    pub fn step(&mut self, state: &AppState, index: &mut Index, budget: Duration) -> bool {
        let started = Instant::now();
        loop {
            if self.current.is_none() {
                let Some(key) = self.left.pop() else { return true };
                // Changes from now on count again.
                index.stale.remove(&key);
                self.current = state.session(&key).map(Copied::new);
            }
            let Some(copied) = &mut self.current else { continue };
            // Looked up once for all of its items.
            let items = state.session(&copied.key).map_or(&[][..], |session| &session.items);
            while let Some(item) = items.get(copied.items) {
                if let ChatItem::User { id, text, .. } | ChatItem::Assistant { id, text, .. } | ChatItem::Brief { id, text, .. } = item {
                    copied.messages.push((id.clone(), text.clone()));
                }
                copied.items += 1;
                if started.elapsed() >= budget {
                    return false;
                }
            }
            self.done.extend(self.current.take());
        }
    }

    pub fn finish(self) -> Vec<Copied> {
        self.done
    }
}

/// Makes copied texts searchable. Takes a while; not for the main thread.
pub fn prepare(copied: Vec<Copied>) -> Vec<Conversation> {
    let chat = |copied: Copied| Conversation {
        title_text: Text::new(&copied.title),
        workspace: base_name(&copied.cwd).to_owned(),
        messages: copied.messages.into_iter().map(|(id, text)| Message { id, text: Text::new(&text) }).collect(),
        key: copied.key,
        title: copied.title,
        updated_at: copied.updated_at,
        is_task: copied.is_task,
    };
    copied.into_iter().map(chat).collect()
}

#[cfg(test)]
#[path = "chat_search_tests.rs"]
mod tests;
