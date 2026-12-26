//! About the app: name, version, source and the licences of what the app bundles
//! (`assets/licenses.json`, written by `npm run licenses`). The list is read when the tab is shown.

use std::ops::Range;

use gpui::{prelude::*, *};
use gpui_component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};
use serde::Deserialize;

use crate::{shell_menu::CheckUpdate, theme::{text, tokens}};

actions!(baton_about, [OpenAbout]);

pub const REPO_URL: &str = "https://github.com/Baton-IDE/Baton";
const LICENSES: &str = include_str!("../assets/licenses.json");
const ROW_HEIGHT: Pixels = px(28.);

#[derive(Deserialize)]
struct Licenses {
    fonts: Vec<Notice>,
    icons: Vec<Notice>,
    packages: Vec<Package>,
}

/// Something bundled whose licence text travels with the app.
#[derive(Deserialize)]
struct Notice {
    name: SharedString,
    license: SharedString,
    text: SharedString,
}

#[derive(Deserialize)]
struct Package {
    name: SharedString,
    version: SharedString,
    license: SharedString,
    url: SharedString,
}

struct Row {
    name: SharedString,
    version: Option<SharedString>,
    license: SharedString,
    target: Target,
}

/// What clicking a row shows.
enum Target {
    /// The licence text, in the dialog.
    Text(SharedString),
    /// The package's page, in the browser.
    Link(SharedString),
}

/// Fonts and icons first, then the packages.
fn rows(json: &str) -> Result<Vec<Row>, serde_json::Error> {
    let Licenses { fonts, icons, packages } = serde_json::from_str(json)?;
    let notices = fonts.into_iter().chain(icons).map(|notice| Row {
        name: notice.name,
        version: None,
        license: notice.license,
        target: Target::Text(notice.text),
    });
    let packages = packages.into_iter().map(|package| Row {
        name: package.name,
        version: Some(package.version),
        license: package.license,
        target: Target::Link(package.url),
    });
    Ok(notices.chain(packages).collect())
}

/// The rows whose name or licence contains the query, in any case.
fn matching(rows: &[Row], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let holds = |text: &str| text.to_lowercase().contains(&query);
    (0..rows.len()).filter(|&at| holds(&rows[at].name) || holds(&rows[at].license)).collect()
}

/// The last tab of the settings.
pub struct About {
    rows: Vec<Row>,
    /// The rows the search leaves.
    shown: Vec<usize>,
    /// The row whose licence text is open.
    reading: Option<usize>,
    search: Entity<InputState>,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl About {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // A broken file is caught by the tests; the dialog then has an empty list.
        let rows = rows(LICENSES).unwrap_or_default();
        let shown = (0..rows.len()).collect();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("이름이나 라이선스로 찾기"));
        let subscription = cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.shown = matching(&this.rows, &search.read(cx).value());
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
        });
        // Later: a dialog that opens takes the focus first.
        let focused = search.clone();
        window.defer(cx, move |window, cx| focused.update(cx, |search, cx| search.focus(window, cx)));
        Self { rows, shown, reading: None, search, scroll: UniformListScrollHandle::new(), _subscription: subscription }
    }

    fn choose(&mut self, at: usize, cx: &mut Context<Self>) {
        match &self.rows[at].target {
            Target::Text(_) => {
                self.reading = Some(at);
                cx.notify();
            }
            Target::Link(url) => {
                if ["https://", "http://"].iter().any(|scheme| url.starts_with(scheme)) {
                    cx.open_url(url);
                }
            }
        }
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (t, index) = (tokens(cx), *self.shown.get(at)?);
        let row = &self.rows[index];
        let name_colour = match row.target {
            Target::Text(_) => t.text,
            Target::Link(_) => t.accent,
        };
        Some(
            div()
                .id(("license", at))
                .debug_selector(move || format!("license-row-{at}"))
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .h(ROW_HEIGHT)
                .px(px(8.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|style| style.bg(t.hover))
                .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
                .child(div().min_w_0().truncate().text_color(name_colour).child(row.name.clone()))
                .children(row.version.clone().map(|version| div().flex_none().text_color(t.muted).child(version)))
                .child(div().flex_1().min_w(px(120.)).truncate().text_right().text_color(t.muted).child(row.license.clone())),
        )
    }

    fn list(&self, height: Pixels, cx: &mut Context<Self>) -> Div {
        let list = uniform_list(
            "license-rows",
            self.shown.len(),
            cx.processor(|this, range: Range<usize>, _, cx| range.filter_map(|at| this.row(at, cx)).collect::<Vec<_>>()),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let body = div().h(height).map(|body| match self.shown.is_empty() {
            true => body.px(px(8.)).text_color(tokens(cx).muted).child("찾는 항목이 없어요."),
            false => body.child(list),
        });
        div().flex().flex_col().gap(px(6.)).child(Input::new(&self.search).focus_bordered(false)).child(body)
    }

    /// One licence text with the way back to the list; as tall as the list and its search.
    fn text(&self, at: usize, height: Pixels, cx: &mut Context<Self>) -> Div {
        let (t, row) = (tokens(cx), &self.rows[at]);
        let text = match &row.target {
            Target::Text(text) => text.clone(),
            Target::Link(_) => SharedString::default(),
        };
        let back = Button::new("license-back").ghost().label("← 목록").on_click(cx.listener(|this, _, _, cx| {
            this.reading = None;
            cx.notify();
        }));
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(32.))
            .child(back)
            .child(div().min_w_0().truncate().child(row.name.clone()))
            .child(div().flex_none().text_color(t.muted).child(row.license.clone()));
        let body = div()
            .id(("license-text", at))
            .debug_selector(|| "license-text".into())
            .h(height)
            .overflow_y_scroll()
            .p(px(10.))
            .border_1()
            .border_color(t.border)
            .rounded(px(8.))
            .bg(t.code_bg)
            .text_size(crate::theme::text(12.))
            .line_height(relative(1.5))
            .child(text);
        div().flex().flex_col().gap(px(6.)).child(head).child(body)
    }
}

impl Render for About {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // What the rest of the dialog takes is left out, down to a few rows in a low window.
        let height = (window.viewport_size().height - px(390.)).clamp(ROW_HEIGHT * 4., ROW_HEIGHT * 11.);
        let repo = Button::new("repository")
            .link()
            .label("github.com/Baton-IDE/Baton")
            .on_click(|_, _, cx| cx.open_url(REPO_URL));
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(10.))
            .text_size(text(13.))
            .text_color(t.text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().text_color(t.muted).child(concat!(
                                "버전 ",
                                env!("CARGO_PKG_VERSION"),
                                " · 여러 코딩 에이전트를 한곳에서"
                            )))
                            .child(repo),
                    )
                    .child(
                        Button::new("check-update")
                            .small()
                            .label("업데이트 확인")
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(CheckUpdate), cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("오픈소스 라이선스"))
                    .child(div().text_color(t.muted).child("Baton은 아래 오픈소스 소프트웨어와 폰트를 사용해요.")),
            )
            .child(match self.reading {
                Some(at) => self.text(at, height, cx),
                None => self.list(height, cx),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{shell_frame::Frame, shell_menu, shell_saved::Saved, store::Store};
    use baton_model::AppState;
    use gpui_component::{Root, WindowExt as _};
    use std::prelude::v1::test;

    #[test]
    fn the_bundled_licences_can_be_read() {
        let rows = rows(LICENSES).unwrap();
        let notices: Vec<_> = rows.iter().filter(|row| matches!(row.target, Target::Text(_))).collect();
        let names: Vec<_> = notices.iter().map(|row| row.name.as_ref()).collect();
        assert_eq!(names, ["Pretendard", "JetBrains Mono", "D2Coding", "Lucide"]);
        for row in notices {
            let Target::Text(text) = &row.target else { unreachable!() };
            assert!(text.contains("Copyright"), "{}", row.name);
        }
        let packages: Vec<_> = rows.iter().filter(|row| matches!(row.target, Target::Link(_))).collect();
        assert!(packages.iter().any(|row| row.name == "gpui-component"));
        // Neither the app's own crates nor the Tauri app's.
        assert!(packages.iter().all(|row| !row.name.starts_with("baton") && row.name != "tauri"));
        assert!(packages.iter().all(|row| row.version.is_some() && !row.license.is_empty()));
    }

    #[test]
    fn the_search_looks_at_names_and_licences() {
        let json = r#"{"fonts":[{"name":"D2Coding","license":"OFL","text":"t"}],"icons":[],"packages":[
            {"name":"serde","version":"1.0.0","license":"MIT OR Apache-2.0","url":"https://example.com"},
            {"name":"ring","version":"0.17.0","license":"ISC","url":"https://example.com"}]}"#;
        let rows = rows(json).unwrap();
        assert_eq!(matching(&rows, ""), [0, 1, 2]);
        assert_eq!(matching(&rows, " d2 "), [0]);
        assert_eq!(matching(&rows, "apache"), [1]);
        assert_eq!(matching(&rows, "RING"), [2]);
        assert!(matching(&rows, "없음").is_empty());
    }

    #[gpui::test]
    fn the_menu_action_opens_it(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(AppState::new()));
        let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx.update(|_, cx| shell_menu::install(&frame, cx));
        cx.run_until_parked();

        cx.dispatch_action(OpenAbout);
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(cx.debug_bounds("license-row-0").is_some(), "the list is drawn");

        // Searching narrows the list; a font's row shows its text.
        cx.simulate_input("d2coding");
        cx.run_until_parked();
        assert!(cx.debug_bounds("license-row-1").is_none());
        let row = cx.debug_bounds("license-row-0").expect("D2Coding").center();
        cx.simulate_click(row, Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("license-text").is_some());

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }
}
