//! The cases of `conversationSearch.test.ts`, and reading the conversations bit by bit.

use std::{cell::Cell, prelude::v1::test};

use baton_model::{NoticeTone, PlanEntry, TaskParent};
use serde_json::Map;

use super::*;
use crate::shell_demo::{chunk, session};

fn user(id: &str, text: &str) -> ChatItem {
    ChatItem::User {
        id: id.into(),
        text: text.into(),
        started_at: None,
        duration_ms: None,
        attachments: vec![],
        tag: None,
        extra: Map::new(),
    }
}

fn assistant(id: &str, text: &str) -> ChatItem {
    ChatItem::Assistant { id: id.into(), text: text.into(), extra: Map::new() }
}

fn brief(id: &str, text: &str) -> ChatItem {
    ChatItem::Brief {
        id: id.into(),
        text: text.into(),
        label: "지시".into(),
        started_at: None,
        duration_ms: None,
        attachments: vec![],
        extra: Map::new(),
    }
}

fn chat(key: &str, updated_at: u64, items: Vec<ChatItem>) -> Session {
    Session { title: "테스트 대화".into(), items, ..session(key, "/Users/dev/projects/baton", updated_at) }
}

fn state(sessions: Vec<Session>) -> AppState {
    let mut state = AppState::new();
    state.sessions = sessions;
    state
}

/// Reads whatever `index` lacks. Returns how many steps that took.
fn read(index: &mut Index, state: &AppState, budget: Duration) -> usize {
    let Some(mut reading) = index.read(state) else { return 0 };
    let mut steps = 1;
    while !reading.step(state, index, budget) {
        steps += 1;
    }
    index.add(prepare(reading.finish()));
    steps
}

fn find_up_to(sessions: Vec<Session>, query: &str, limit: usize) -> Found {
    let state = state(sessions);
    let mut index = Index::default();
    read(&mut index, &state, Duration::MAX);
    search(&index.list(&state), query, limit, PER_CHAT, || true).unwrap()
}

fn find(sessions: Vec<Session>, query: &str) -> Found {
    find_up_to(sessions, query, LIMIT)
}

/// The ids of the listed hits; the title is `-`.
fn ids(group: &Group, all: bool) -> Vec<&str> {
    group.hits(all).into_iter().map(|hit| hit.map_or("-", |at| group.chat.item_id(at))).collect()
}

fn snippets(found: &Found) -> Vec<Snippet> {
    let hits = found.groups.iter().flat_map(|group| group.hits(false).into_iter().map(move |hit| (group, hit)));
    hits.map(|(group, hit)| group.chat.snippet(hit, &found.terms).unwrap()).collect()
}

fn marked(snippet: &Snippet) -> Vec<&str> {
    snippet.matched.iter().map(|range| &snippet.text[range.clone()]).collect()
}

#[test]
fn a_blank_query_finds_nothing() {
    for query in ["", "   \t\n "] {
        assert!(find(vec![chat("s1", 1, vec![user("u1", "hello world")])], query).groups.is_empty());
    }
}

#[test]
fn every_word_must_be_in_the_same_message() {
    let items = vec![
        user("u1", "alpha only here"),
        assistant("a1", "beta only here"),
        assistant("a2", "both beta and alpha appear together"),
    ];
    let found = find(vec![chat("s1", 1, items)], "alpha beta");
    assert_eq!(ids(&found.groups[0], true), ["a2"]);
    assert_eq!(marked(&snippets(&found)[0]), ["beta", "alpha"]);
}

#[test]
fn case_does_not_matter_and_is_kept_in_the_snippet() {
    let found = find(vec![chat("s1", 1, vec![brief("b1", "Update CodeMirror Gutter for GitBlame")])], "codemirror GITBLAME");
    let snippet = &snippets(&found)[0];
    assert_eq!(snippet.text, "Update CodeMirror Gutter for GitBlame");
    assert_eq!(marked(snippet), ["CodeMirror", "GitBlame"]);
    // The Kelvin sign takes three bytes, its small letter one.
    let found = find(vec![chat("s1", 1, vec![user("u1", "300 \u{212a} 온도 Needle 다음")])], "needle k");
    assert_eq!(marked(&snippets(&found)[0]), ["\u{212a}", "Needle"]);
}

#[test]
fn only_messages_and_briefs_are_searched() {
    let items = vec![
        ChatItem::Thought { id: "th1".into(), text: "needle inside thought".into(), extra: Map::new() },
        ChatItem::Tool {
            id: "to1".into(),
            tool_call_id: "tc1".into(),
            title: "needle tool".into(),
            tool_kind: "read".into(),
            status: "completed".into(),
            content: vec![],
            locations: vec![],
            raw_input: Some(serde_json::json!({ "q": "needle" })),
            extra: Map::new(),
        },
        ChatItem::Notice {
            id: "no1".into(),
            text: "needle inside notice".into(),
            tone: NoticeTone::Info,
            link: None,
            extra: Map::new(),
        },
        ChatItem::Plan {
            id: "pl1".into(),
            entries: vec![PlanEntry { content: "needle plan".into(), status: "pending".into(), ..PlanEntry::default() }],
            extra: Map::new(),
        },
        ChatItem::Compaction {
            id: "co1".into(),
            compaction_id: "c1".into(),
            status: "completed".into(),
            summary: "needle summary".into(),
            error: None,
            extra: Map::new(),
        },
        user("u1", "needle in user"),
        brief("b1", "needle in brief"),
        assistant("a1", "needle in assistant"),
    ];
    let found = find(vec![chat("s1", 1, items)], "needle");
    assert_eq!(ids(&found.groups[0], true), ["u1", "b1", "a1"]);
}

#[test]
fn long_texts_are_cut_between_words_around_the_first_match() {
    let before = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen";
    let after = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa";
    let text = format!("{before}\n\n   TARGET\t\tmatch   \n{after}");
    let found = find(vec![chat("s1", 1, vec![assistant("a1", &text)])], "target");
    let snippet = &snippets(&found)[0];
    let inner = snippet.text.strip_prefix('…').and_then(|text| text.strip_suffix('…')).expect("cut on both sides");
    assert!(!inner.contains("  ") && !inner.contains(['\n', '\t']));
    let (head, tail) = inner.split_once(" TARGET match ").unwrap();
    assert!(before.ends_with(head) && before[..before.len() - head.len()].ends_with(' '), "{head}");
    assert!(after.starts_with(tail) && after[tail.len()..].starts_with(' '), "{tail}");
    assert_eq!(marked(snippet), ["TARGET"]);
}

#[test]
fn nothing_marks_a_side_that_is_not_cut() {
    let words = "word ".repeat(30);
    let words = words.trim();
    let start = chat("start", 2000, vec![user("u1", &format!("Needle starts here {words}"))]);
    let end = chat("end", 1000, vec![user("u2", &format!("{words} ends with Needle"))]);
    let sides: Vec<_> = snippets(&find(vec![start, end], "needle"))
        .iter()
        .map(|snippet| (snippet.text.starts_with('…'), snippet.text.ends_with('…')))
        .collect();
    assert_eq!(sides, [(false, true), (true, false)]);
}

#[test]
fn the_latest_conversation_comes_first_and_lists_five_hits() {
    let many = (1..=8).map(|i| user(&format!("m{i}"), &format!("keyword message #{i}"))).collect();
    let draft = Session { draft: true, ..chat("draft", 999, vec![user("d1", "keyword draft")]) };
    let found = find(vec![chat("old", 100, vec![user("o1", "keyword older")]), draft, chat("new", 500, many)], "keyword");
    let keys: Vec<_> = found.groups.iter().map(|group| group.chat.key.as_str()).collect();
    assert_eq!(keys, ["new", "old"]);
    let new = &found.groups[0];
    assert_eq!((ids(new, false), new.more()), (vec!["m1", "m2", "m3", "m4", "m5"], 3));
    assert_eq!(ids(new, true)[5..], ["m6", "m7", "m8"]);
    assert_eq!((ids(&found.groups[1], false), found.groups[1].more()), (vec!["o1"], 0));
}

#[test]
fn the_limit_counts_the_hits_of_all_conversations() {
    let hits = |ids: &[&str]| ids.iter().map(|id| user(id, "hit")).collect::<Vec<_>>();
    let sessions =
        || vec![chat("s1", 300, hits(&["a", "b", "c"])), chat("s2", 200, hits(&["d", "e"])), chat("s3", 100, hits(&["f"]))];
    let found = find_up_to(sessions(), "hit", 4);
    assert_eq!(found.groups.len(), 2);
    assert_eq!(ids(&found.groups[0], false), ["a", "b", "c"]);
    assert_eq!((ids(&found.groups[1], false), found.groups[1].more()), (vec!["d"], 1));
    assert!(find_up_to(sessions(), "hit", 0).groups.is_empty());
}

#[test]
fn the_title_is_a_hit_only_without_a_message() {
    let titled = |key: &str, at: u64, text: &str| Session { title: "OAuth 로그인 리팩토링".into(), ..chat(key, at, vec![user("u", text)]) };
    let sessions = vec![titled("t1", 200, "토큰 저장소 위치를 옮겨 주세요"), titled("t2", 100, "OAuth 로그인 버그를 고쳐 주세요")];
    let found = find(sessions, "oauth 로그인");
    assert_eq!(ids(&found.groups[0], false), ["-"]);
    assert_eq!(found.groups[0].more(), 0);
    let snippet = &snippets(&found)[0];
    assert_eq!((snippet.text.as_str(), marked(snippet)), ("OAuth 로그인 리팩토링", vec!["OAuth", "로그인"]));
    assert_eq!(ids(&found.groups[1], false), ["u"]);
}

#[test]
fn tasks_are_marked_and_the_folder_is_named() {
    let task = Session {
        cwd: "C:\\Users\\dev\\worktrees\\my-app\\".into(),
        parent: Some(TaskParent { key: "lead1".into(), task_id: "t-1".into() }),
        ..chat("task1", 200, vec![brief("b1", "implement feature X")])
    };
    let normal = Session { cwd: "/Users/dev/repos/baton/".into(), ..chat("norm1", 100, vec![user("u1", "implement feature X")]) };
    let found = find(vec![normal, task], "feature");
    let chats: Vec<_> = found.groups.iter().map(|g| (g.chat.key.as_str(), g.chat.is_task, g.chat.workspace.as_str())).collect();
    assert_eq!(chats, [("task1", true, "my-app"), ("norm1", false, "baton")]);
}

#[test]
fn overlapping_matches_are_joined() {
    let found = find(vec![chat("s1", 1, vec![assistant("a1", "testing test cases")])], "test testing");
    assert_eq!(snippets(&found)[0].matched, [0..7, 8..12]);
}

#[test]
fn a_search_nobody_waits_for_stops() {
    let state = state(vec![chat("s1", 1, (0..10).map(|i| user(&format!("u{i}"), "word")).collect())]);
    let mut index = Index::default();
    read(&mut index, &state, Duration::MAX);
    let looked = Cell::new(0);
    let wanted = || {
        looked.set(looked.get() + 1);
        looked.get() < 4
    };
    assert!(search(&index.list(&state), "word", LIMIT, PER_CHAT, wanted).is_none());
    assert_eq!(looked.get(), 4);
}

#[test]
fn only_what_changed_is_read_again() {
    let mut state = state(vec![chat("claude:1", 2, vec![user("a", "하나")]), chat("claude:2", 1, vec![user("b", "둘"), user("c", "셋")])]);
    let mut index = Index::default();
    assert!(read(&mut index, &state, Duration::ZERO) > 3, "one item at a time");
    assert!(index.read(&state).is_none());
    let before = index.list(&state);

    let changes = state.apply(chunk(&state.sessions[1].clone(), "넷"));
    index.changed(&changes);
    let mut reading = index.read(&state).unwrap();
    assert_eq!(reading.left, ["claude:2"]);
    while !reading.step(&state, &mut index, Duration::ZERO) {}
    // Changes after the copy was made.
    let changes = state.apply(chunk(&state.sessions[1].clone(), " 다섯"));
    index.changed(&changes);
    index.add(prepare(reading.finish()));
    let count = |index: &Index, query| search(&index.list(&state), query, LIMIT, PER_CHAT, || true).unwrap().groups.len();
    assert_eq!((count(&index, "넷"), count(&index, "다섯")), (1, 0));
    read(&mut index, &state, Duration::MAX);
    assert_eq!(count(&index, "다섯"), 1);
    assert!(index.list(&state).iter().any(|chat| Arc::ptr_eq(chat, &before[0])), "the other one is shared");

    state.sessions.remove(0);
    assert_eq!(index.list(&state).len(), 1);
}

/// `cargo test --release measure_ -- --ignored --nocapture`
#[test]
#[ignore = "prints times for a large state"]
fn measure_a_large_state() {
    let words = ["렌더링", "worktree", "세션", "merge", "Codex", "테스트를", "scroll", "고쳐", "commit", "파일"];
    let text = |seed: usize| (0..150).map(|i| words[(seed * 7 + i * i) % words.len()]).collect::<Vec<_>>().join(" ");
    let make = |s: usize| {
        let items = (0..100).map(|i| assistant(&format!("{s}-{i}"), &text(s * 100 + i))).collect();
        chat(&format!("claude:{s}"), s as u64, items)
    };
    let state = state((0..300).map(make).collect());
    let bytes: usize = state.sessions.iter().flat_map(|s| &s.items).filter_map(ChatItem::text).map(str::len).sum();
    println!("300 chats, 30000 messages, {:.1} MB", bytes as f64 / 1e6);

    let mut index = Index::default();
    let mut reading = index.read(&state).unwrap();
    let (mut steps, mut done) = (Vec::new(), false);
    while !done {
        let started = Instant::now();
        done = reading.step(&state, &mut index, Duration::from_millis(1));
        steps.push(started.elapsed());
    }
    steps.sort();
    let total: Duration = steps.iter().sum();
    println!("main thread, once: {} steps, {total:?}, longest {:?}", steps.len(), &steps[steps.len().saturating_sub(3)..]);
    let started = Instant::now();
    index.add(prepare(reading.finish()));
    println!("background, once: {:?}", started.elapsed());

    let started = Instant::now();
    let chats = index.list(&state);
    println!("main thread, per key: {:?}", started.elapsed());
    for query in ["w", "worktree", "merge scroll", "없는말"] {
        let started = Instant::now();
        let found = search(&chats, query, LIMIT, PER_CHAT, || true).unwrap();
        let took = started.elapsed();
        let started = Instant::now();
        let rows = snippets(&found).into_iter().take(12).count();
        println!("background, {query:?}: {took:?}, {} chats; {rows} and more snippets {:?}", found.groups.len(), started.elapsed());
    }
}
