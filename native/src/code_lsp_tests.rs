use std::prelude::v1::test;

use baton_bridge::lsp::types::{self, CompletionItemLabelDetails, NumberOrString};

use super::*;
use crate::lsp::tests::{problem, range};

fn edit(from: (u32, u32), to: (u32, u32), text: &str) -> TextEdit {
    TextEdit { range: range(from, to), new_text: text.into() }
}

#[test]
fn edits_become_one_replacement() {
    let text = Rope::from("use a;\n\nfn 가() {}\n");
    let edits = [edit((2, 3), (2, 4), "나"), edit((0, 0), (0, 0), "use b;\r\n"), edit((9, 0), (9, 0), "끝")];
    let edits = Edits::from_server(&text, &edits).unwrap();
    assert_eq!(edits.applied(&text), "use b;\nuse a;\n\nfn 나() {}\n끝");
    let (span, new) = edits.joined(&text).unwrap();
    assert_eq!((span, new.as_str()), (0..text.len(), "use b;\nuse a;\n\nfn 나() {}\n끝"));
    assert_eq!(Edits::default().applied(&text), text.to_string());

    // After the name, in it, and before everything.
    let name = text.to_string().find('가').unwrap();
    assert_eq!(edits.moved(name + 3), name + 3 + 7);
    assert_eq!(edits.moved(name), name + 7);
    assert_eq!(edits.moved(0), 0);

    assert_eq!(Edits::new(vec![(0..3, "x".into()), (2..4, "y".into())]), None);
    let twice = Edits::new(vec![(1..1, "b".into()), (1..1, "c".into()), (1..2, "d".into())]).unwrap();
    assert_eq!(twice.applied(&Rope::from("a-e")), "abcde");
}

#[test]
fn a_shorter_name_keeps_the_cursor_inside() {
    let edits = Edits::new(vec![(2..8, "가".into())]).unwrap();
    assert_eq!([1, 2, 4, 6, 8, 9].map(|at| edits.moved(at)), [1, 2, 2, 5, 5, 6]);
}

#[test]
fn problems_follow_edits_and_never_leave_the_text() {
    let text = Rope::from("abc def\n");
    let wild = [
        problem((0, 4), (0, 7), DiagnosticSeverity::WARNING, "in"),
        problem((7, 9), (90, 1), DiagnosticSeverity::ERROR, "out"),
        problem((0, 6), (0, 2), DiagnosticSeverity::ERROR, "reversed"),
    ];
    let found = problems(&text, &wild);
    assert!(found.iter().all(|p| p.range.start <= p.range.end && p.range.end <= text.len()), "{found:?}");

    let at = |range: Range<usize>| Problem { range, diagnostic: Rc::new(Diagnostic::default()) };
    let shifted = |range: Range<usize>, start, old_end, new_end| {
        let mut all = vec![at(range)];
        shift(&mut all, start, old_end, new_end);
        all.pop().map(|problem| problem.range)
    };
    assert_eq!(shifted(4..7, 0, 0, 2), Some(6..9), "before");
    assert_eq!(shifted(4..7, 5, 5, 6), Some(4..8), "inside");
    assert_eq!(shifted(4..7, 7, 7, 8), Some(4..7), "right after");
    assert_eq!(shifted(4..7, 4, 7, 4), None.or(Some(4..4)), "its own text");
    assert_eq!(shifted(4..7, 2, 8, 2), None, "more than its text");
    assert_eq!(shifted(4..7, 6, 9, 6), Some(4..6), "its end");
    assert_eq!(shifted(4..7, 2, 5, 2), Some(2..4), "its start");
}

#[test]
fn something_is_always_underlined() {
    let text = Rope::from("ab가\n\nc");
    assert_eq!(visible_range(&text, &(1..2)), 1..2);
    assert_eq!(visible_range(&text, &(2..2)), 2..5);
    assert_eq!(visible_range(&text, &(5..5)), 2..5, "the end of a line");
    assert_eq!(visible_range(&text, &(6..6)), 6..6, "an empty line has nothing");
    assert_eq!(visible_range(&text, &(50..90)), 7..8);
}

#[test]
fn problems_are_gone_through_in_a_circle() {
    let text = Rope::from("0123456789");
    let hint = problem((0, 5), (0, 6), DiagnosticSeverity::HINT, "hint");
    let found = problems(&text, &[problem((0, 8), (0, 9), DiagnosticSeverity::WARNING, "b"), hint,
        problem((0, 2), (0, 3), DiagnosticSeverity::ERROR, "a")]);
    let go = |cursor, next| next_problem(&found, cursor, next).unwrap().range.start;
    assert_eq!([go(0, true), go(2, true), go(8, true)], [2, 8, 2]);
    assert_eq!([go(0, false), go(2, false), go(8, false), go(9, false)], [8, 8, 2, 8]);
    assert!(next_problem(&[], 0, true).is_none());
}

#[test]
fn a_popover_tells_the_problems_and_then_the_docs() {
    let text = Rope::from("x");
    let mut error = problem((0, 0), (0, 1), DiagnosticSeverity::ERROR, "expected `u8`, found <T>\nhere");
    error.source = Some("rustc".into());
    error.code = Some(NumberOrString::String("E0308".into()));
    let found = problems(&text, &[problem((0, 0), (0, 1), DiagnosticSeverity::WARNING, "w"), error]);
    let hover = Hover { contents: markdown("docs".into()), range: None };
    let told = hover_text(&found, Some(&hover)).unwrap();
    assert_eq!(told, "**오류** expected \\`u8\\`, found \\<T\\>  \nhere _rustc E0308_\n\n**경고** w\n\n---\n\ndocs");
    assert_eq!(hover_text(&[], None), None);
    let code = MarkedString::LanguageString(types::LanguageString { language: "rust".into(), value: "fn a()".into() });
    let hover = Hover { contents: HoverContents::Scalar(code), range: None };
    assert_eq!(hover_text(&[], Some(&hover)).unwrap(), "```rust\nfn a()\n```");
}

#[test]
fn only_names_and_trigger_characters_ask() {
    assert!(asks("a", &[]) && asks("_", &[]) && asks("é", &[]) && asks(".", &['.']));
    assert!(!asks(".", &[]) && !asks("가", &[]) && !asks("ab", &[]) && !asks("", &[]) && !asks(" ", &['.']));
    let text = Rope::from("가.foo_1 b");
    assert_eq!(word_start(&text, 9), 4);
    assert_eq!(word_start(&text, 4), 4);
}

fn item(label: &str, sort: &str) -> CompletionItem {
    CompletionItem { label: label.into(), sort_text: Some(sort.into()), ..CompletionItem::default() }
}

fn labels(menu: &Menu) -> Vec<&str> {
    menu.shown.iter().map(|item| item.label.as_str()).collect()
}

#[test]
fn items_that_start_with_the_word_come_first() {
    let text = Rope::from("let value = pri");
    let items = [item("sprint", "0"), item("Private", "1"), item("println", "3"), item("print", "2"), item("other", "0"),
        item("parse_int", "0")];
    let menu = menu(&items, &text, 12, 3, text.len());
    assert_eq!(labels(&menu), ["print", "println", "Private", "sprint", "parse_int"]);
    assert!(menu.choices.iter().all(|choice| choice.range == (12..15)));
}

#[test]
fn without_a_word_the_servers_order_and_choice_count() {
    let text = Rope::from("some_value.");
    let items = [item("b", "2"), item("a", "1"), CompletionItem { preselect: Some(true), ..item("c", "3") }];
    assert_eq!(labels(&menu(&items, &text, text.len(), 0, text.len())), ["c", "a", "b"]);
}

#[test]
fn an_items_own_range_grows_with_the_word() {
    // Asked for after `fo`; the edit also replaces `.` before it and `x` after the cursor.
    let text = Rope::from("a.foox;");
    let wide = CompletionItem {
        filter_text: Some(".foo_bar".into()),
        text_edit: Some(CompletionTextEdit::Edit(edit((0, 1), (0, 5), "?.foo_bar"))),
        ..item("foo_bar", "1")
    };
    let found = menu(&[wide], &text, 2, 2, 5);
    assert_eq!((found.choices[0].range.clone(), found.choices[0].text.as_str()), (1..6, "?.foo_bar"));
    let insert = CompletionItem {
        text_edit: Some(CompletionTextEdit::InsertAndReplace(types::InsertReplaceEdit {
            new_text: "foo_bar".into(),
            insert: range((0, 2), (0, 4)),
            replace: range((0, 2), (0, 5)),
        })),
        ..item("foo_bar", "1")
    };
    assert_eq!(menu(&[insert], &text, 2, 2, 5).choices[0].range, 2..5);
}

#[test]
fn every_item_can_be_told_from_the_others() {
    let text = Rope::from(format!("{}가나다 word", "앞의 글 ".repeat(9)));
    let found = tickets(&text, text.len() - 4, MAX_ITEMS).unwrap();
    let distinct: std::collections::HashSet<_> = found.iter().map(|range| (range.start, range.end)).collect();
    assert_eq!(distinct.len(), MAX_ITEMS);
    assert!(found.iter().all(|range| !range.is_empty() && text.is_char_boundary(range.start) && text.is_char_boundary(range.end)));
    assert_eq!(tickets(&Rope::from("ab"), 2, 3), None);
    assert_eq!(tickets(&Rope::from("ab"), 2, 2), Some(vec![1..2, 0..2]));

    // Two that insert the same differ only by their tickets, which change nothing.
    let items = [item("HashMap", "1"), item("HashMap", "2")];
    let menu = menu(&items, &text, text.len(), 0, text.len());
    let edits: Vec<_> = menu.shown.iter().map(|item| item.text_edit.clone().unwrap()).collect();
    assert_ne!(edits[0], edits[1]);
    for (choice, edit) in menu.choices.iter().zip(edits) {
        let CompletionTextEdit::Edit(edit) = edit else { panic!() };
        let range = bytes(&text, &edit.range);
        assert_eq!((Some(&range), text.slice(range.clone()).to_string()), (choice.ticket.as_ref(), edit.new_text));
    }
}

#[test]
fn snippets_become_plain_text() {
    let snippet = |text: &str| {
        inserted(&CompletionItem {
            insert_text: Some(text.into()),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            ..item("x", "")
        })
    };
    assert_eq!(snippet("push(${1:value})$0"), "push(value)");
    assert_eq!(snippet("a\\$b { $1 }"), "a$b {  }");
}

#[test]
fn a_row_tells_where_an_item_is_from() {
    let details = CompletionItemLabelDetails { detail: Some("(use std::fs)".into()), description: Some("fn()\nmore".into()) };
    let item = CompletionItem {
        label_details: Some(details),
        detail: Some("fn read()".into()),
        documentation: Some(Documentation::String("Reads *all*.".into())),
        ..item("read", "")
    };
    let text = Rope::from("re");
    let menu = menu(&[item], &text, 0, 2, 2);
    let row = &menu.shown[0];
    assert_eq!((row.label.as_str(), row.detail.as_deref()), ("read(use std::fs)", Some("fn()")));
    let Some(Documentation::MarkupContent(docs)) = &row.documentation else { panic!() };
    assert_eq!(docs.value, "Reads \\*all\\*.\n\n```\nfn read()\n```");
    assert_eq!(highlight("value.rd", row), [0..1, 3..4]);
    assert!(highlight("value.", row).is_empty());
}

#[test]
fn a_found_symbol_keeps_its_parents() {
    let symbol = |name: &str, line, children| DocumentSymbol {
        name: name.into(),
        detail: None,
        kind: SymbolKind::FUNCTION,
        deprecated: false,
        range: range((line, 0), (line, 1)),
        selection_range: range((line, 3), (line, 4)),
        children,
    };
    let rows = symbol_rows(&[
        symbol("Alpha", 0, vec![symbol("one", 1, vec![symbol("deep", 2, vec![])]), symbol("two", 3, vec![])]),
        symbol("Beta", 4, vec![symbol("one", 5, vec![])]),
    ]);
    assert_eq!(rows.iter().map(|row| row.depth).collect::<Vec<_>>(), [0, 1, 2, 1, 0, 1]);
    assert_eq!(rows[1].place, Place { line: 2, column: 4 });
    let names = |query: &str| {
        let found = find_symbols(query, &rows);
        let best = best_symbol(query, &rows, &found);
        (found.iter().map(|(at, _)| rows[*at].name.as_str()).collect::<Vec<_>>(), best)
    };
    assert_eq!(names("deep"), (vec!["Alpha", "one", "deep"], 2));
    assert_eq!(names("two"), (vec!["Alpha", "two"], 1));
    assert_eq!(names("beta"), (vec!["Beta"], 0));
    assert_eq!(names("").0.len(), 6);
    assert!(names("zzz").0.is_empty());
}
