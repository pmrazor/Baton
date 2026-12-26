//! The 문제 tab of the bottom panel: what the language servers found in the folder, by file.

use std::ops::Range;

use baton_bridge::lsp::types::{Diagnostic, DiagnosticSeverity};
use gpui::{prelude::*, *};
use gpui_component::Icon;
use gpui_kit_assets::IconName;

use crate::{
    code::{Code, Doc, Place},
    code_lsp::{place, problem_source, severity_order},
    file_icons::{self, FileIcons},
    fuzzy,
    lsp::{Lsp, LspUpdate, counts, severity},
    theme::{Tokens, text, tokens},
};

const ROW_HEIGHT: Pixels = px(24.);

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    File { path: String, errors: usize, warnings: usize },
    Problem { path: String, place: Place, severity: DiagnosticSeverity, message: String, source: Option<String> },
}

/// Whether the tab lists it; hints are only marked in the text.
fn is_listed(problem: &Diagnostic) -> bool {
    severity(problem) != DiagnosticSeverity::HINT
}

/// Files with errors first, then by path; in a file errors first, then by line.
pub fn rows<'a>(files: impl IntoIterator<Item = (&'a String, &'a [Diagnostic])>) -> Vec<Row> {
    let mut files: Vec<(&String, Vec<&Diagnostic>)> = files
        .into_iter()
        .map(|(path, problems)| (path, problems.iter().filter(|problem| is_listed(problem)).collect::<Vec<_>>()))
        .filter(|(_, problems)| !problems.is_empty())
        .collect();
    files.sort_by_key(|(path, problems)| (problems.iter().map(|p| severity_order(p)).min(), *path));
    let mut rows = Vec::new();
    for (path, mut problems) in files {
        problems.sort_by_key(|problem| (severity_order(problem), problem.range.start));
        let (errors, warnings) = counts(problems.iter().copied());
        rows.push(Row::File { path: path.clone(), errors, warnings });
        rows.extend(problems.into_iter().map(|problem| Row::Problem {
            path: path.clone(),
            place: place(problem.range.start),
            severity: severity(problem),
            message: problem.message.split_whitespace().collect::<Vec<_>>().join(" "),
            source: problem_source(problem),
        }));
    }
    rows
}

/// The number in the tab: errors and warnings of the folder.
pub fn count(folder: Option<&str>, cx: &App) -> usize {
    let (Some(folder), Some(lsp)) = (folder, Lsp::global(cx)) else { return 0 };
    lsp.read(cx).problems_in(folder).map(|(_, problems)| counts(problems.iter())).map(|(e, w)| e + w).sum()
}

pub struct ProblemsView {
    code: Entity<Code>,
    folder: Option<String>,
    rows: Vec<Row>,
    /// The rows have to be made again. That waits for the next draw, as servers report file by file.
    stale: bool,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl ProblemsView {
    pub fn new(code: Entity<Code>, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![
            cx.observe(&code, |this, code, cx| {
                let folder = code.read(cx).folder().map(str::to_owned);
                if folder != this.folder {
                    (this.folder, this.stale) = (folder, true);
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
            }),
            cx.observe_global::<FileIcons>(|_, cx| cx.notify()),
        ];
        subscriptions.extend(Lsp::global(cx).map(|lsp| {
            cx.subscribe(&lsp, |this, _, update: &LspUpdate, cx| {
                let here = match update {
                    LspUpdate::Problems { folder, .. } => this.folder.as_ref() == Some(folder),
                    // Whether there are servers changes what an empty list says.
                    LspUpdate::Servers => this.rows.is_empty(),
                };
                if here {
                    this.stale = true;
                    cx.notify();
                }
            })
        }));
        let folder = code.read(cx).folder().map(str::to_owned);
        Self {
            code,
            folder,
            rows: Vec::new(),
            stale: true,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn refresh(&mut self, cx: &App) {
        if std::mem::take(&mut self.stale) {
            self.rows = match (&self.folder, Lsp::global(cx)) {
                (Some(folder), Some(lsp)) => rows(lsp.read(cx).problems_in(folder).map(|(path, found)| (path, &**found))),
                _ => Vec::new(),
            };
        }
    }

    fn open(&self, at: usize, cx: &mut Context<Self>) {
        let (path, place) = match self.rows.get(at) {
            Some(Row::File { path, .. }) => (path.clone(), None),
            Some(Row::Problem { path, place, .. }) => (path.clone(), Some(*place)),
            None => return,
        };
        self.code.update(cx, |code, cx| code.open(Doc::file(path), place, cx));
    }

    fn row(&self, at: usize, t: &Tokens, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let row = div()
            .id(("problem", at))
            .debug_selector(|| format!("problem-{at}"))
            .flex()
            .items_center()
            .gap(px(7.))
            .w_full()
            .h(ROW_HEIGHT)
            .px(px(12.))
            .overflow_hidden()
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(|d| d.bg(t.hover))
            .on_click(cx.listener(move |this, _, _, cx| this.open(at, cx)));
        let small = || div().flex_none().text_size(text(11.)).text_color(t.muted);
        let icon = |severity| {
            let (icon, color) = match severity {
                DiagnosticSeverity::ERROR => (IconName::CircleX, t.danger),
                DiagnosticSeverity::WARNING => (IconName::TriangleAlert, t.warn),
                _ => (IconName::Info, t.accent),
            };
            Icon::new(icon).size(px(12.)).flex_none().text_color(color)
        };
        Some(match self.rows.get(at)? {
            Row::File { path, errors, warnings } => {
                let (name, _, dir, _) = fuzzy::split_path(path, &[]);
                let counted = [("오류", errors), ("경고", warnings)];
                let counted = counted.iter().filter(|(_, count)| **count > 0).map(|(name, count)| format!("{name} {count}"));
                let muted = t.muted;
                let file_icon = file_icons::element(
                    path,
                    false,
                    false,
                    px(12.),
                    1.0,
                    move || Icon::new(IconName::File).size(px(12.)).flex_none().text_color(muted).into_any_element(),
                    cx,
                );
                row.child(file_icon)
                    .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(name.to_owned()))
                    .child(small().flex_shrink(1.).min_w_0().truncate().child(dir.to_owned()))
                    .child(small().child(counted.collect::<Vec<_>>().join(" · ")))
            }
            Row::Problem { place, severity, message, source, .. } => row
                .pl(px(30.))
                .child(icon(*severity))
                .child(div().min_w_0().truncate().text_color(t.text_2).child(message.clone()))
                .children(source.clone().map(|source| small().child(source)))
                .child(small().child(format!("{}:{}", place.line, place.column))),
        })
    }
}

impl Render for ProblemsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let t = tokens(cx);
        let page = div().size_full().text_size(text(12.5)).text_color(t.text);
        if self.rows.is_empty() {
            let has_servers = Lsp::global(cx).is_some_and(|lsp| lsp.read(cx).has_servers());
            let note = if has_servers {
                "찾은 문제가 없어요."
            } else {
                "언어 서버가 없어요. 확장 탭에서 설치하면 여기에서 문제를 볼 수 있어요."
            };
            return page
                .debug_selector(|| "no-problems".into())
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .text_color(t.muted)
                .child(note);
        }
        let list = uniform_list(
            "problems",
            self.rows.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range.filter_map(|at| this.row(at, &t, cx)).collect::<Vec<_>>()
            }),
        );
        page.py(px(4.)).child(list.track_scroll(&self.scroll).size_full())
    }
}

#[cfg(test)]
#[path = "problems_view_tests.rs"]
mod tests;
