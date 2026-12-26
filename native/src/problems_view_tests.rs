use std::prelude::v1::test;

use gpui::{Modifiers, TestAppContext};

use super::*;
use crate::{
    code::tests::{TempFolder, code_on},
    code_lsp::severity_name,
    lsp::tests::{install, problem, tell},
};

fn label(row: &Row) -> String {
    match row {
        Row::File { path, errors, warnings } => format!("{path} {errors}/{warnings}"),
        Row::Problem { place, severity, message, .. } => {
            let problem = Diagnostic { severity: Some(*severity), ..Diagnostic::default() };
            format!("  {} {}:{} {message}", severity_name(&problem), place.line, place.column)
        }
    }
}

#[test]
fn files_with_errors_come_first() {
    let warning = |line| problem((line, 2), (line, 3), DiagnosticSeverity::WARNING, "w");
    let error = |line| problem((line, 0), (line, 1), DiagnosticSeverity::ERROR, "e\n  more");
    let hint = problem((0, 0), (0, 1), DiagnosticSeverity::HINT, "h");
    let files = [
        ("a.rs".to_owned(), vec![warning(4), hint.clone()]),
        ("b.rs".to_owned(), vec![warning(0), error(7), error(3)]),
        ("c.rs".to_owned(), vec![hint]),
    ];
    let rows = rows(files.iter().map(|(path, found)| (path, found.as_slice())));
    let expected = ["b.rs 2/1", "  오류 4:1 e more", "  오류 8:1 e more", "  경고 1:3 w", "a.rs 0/1", "  경고 5:3 w"];
    assert_eq!(rows.iter().map(label).collect::<Vec<_>>(), expected);
}

#[gpui::test]
fn the_tab_lists_the_problems_of_the_folder_and_opens_them(cx: &mut TestAppContext) {
    let folder = TempFolder::new("problems-tab", &[("src/a.rs", "one\ntwo\n")]);
    cx.update(gpui_component::init);
    let (lsp, _) = install(cx);
    let code = code_on(&folder, cx);
    let (view, cx) = cx.add_window_view(|_, cx| ProblemsView::new(code.clone(), cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("no-problems").is_some());

    let error = problem((1, 1), (1, 2), DiagnosticSeverity::ERROR, "bad");
    tell(&lsp, folder.path(), "src/a.rs", vec![error.clone()], cx);
    tell(&lsp, "/elsewhere", "b.rs", vec![error], cx);
    assert_eq!(view.read_with(cx, |view, _| view.rows.iter().map(label).collect::<Vec<_>>()), ["src/a.rs 1/0", "  오류 2:2 bad"]);
    assert_eq!(cx.update(|_, cx| count(Some(folder.path()), cx)), 1);

    let row = cx.debug_bounds("problem-1").unwrap();
    cx.simulate_click(row.center(), Modifiers::default());
    assert_eq!(code.read_with(cx, |code, _| code.front().cloned()), Some(Doc::file("src/a.rs")));

    tell(&lsp, folder.path(), "src/a.rs", Vec::new(), cx);
    assert!(cx.debug_bounds("no-problems").is_some());
}
