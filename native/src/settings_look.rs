//! Themes for light and dark and text size: a tab of the settings (`AppearancePanel.tsx`; this app
//! has no second layout to choose). What is chosen and what comes of it is in [`crate::themes`] and
//! [`crate::theme`].

use gpui::{prelude::*, *};

use crate::{
    prefs::Prefs,
    settings,
    theme::{self, FontSize, text, tokens},
    themes::{self, Scheme, Themes},
};

pub struct LookPanel {
    size_focus: [FocusHandle; 3],
    _subscriptions: [Subscription; 2],
}

impl LookPanel {
    pub fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            size_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true).tab_index(0)),
            _subscriptions: [
                cx.observe_global::<Themes>(|_, cx| cx.notify()),
                cx.observe_global::<Prefs>(|_, cx| cx.notify()),
            ],
        }
    }

    fn font_size_picker(&self, cx: &App) -> impl IntoElement {
        let t = tokens(cx);
        let chosen = theme::font_size(cx);
        let options = FontSize::ALL.into_iter().enumerate().map(|(ix, size)| {
            let selected = chosen == size;
            let id = format!("font-size-{}", size.id());
            let selector = id.clone();
            let focus = self.size_focus[ix].clone();
            let handles = self.size_focus.clone();
            div()
                .id(SharedString::from(id))
                .debug_selector(move || selector.clone())
                .role(Role::RadioButton)
                .aria_selected(selected)
                .track_focus(&self.size_focus[ix])
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .px(px(10.))
                .py(px(6.))
                .border_1()
                .rounded(px(8.))
                .border_color(if selected { t.accent } else { t.border })
                .bg(if selected { t.accent_soft } else { t.surface })
                .text_color(if selected { t.accent } else { t.text })
                .when(selected, |row| row.font_weight(FontWeight::MEDIUM))
                .when(!selected, |row| row.hover(|row| row.bg(t.hover)))
                .focus_visible(move |row| row.border_color(t.accent))
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    focus.focus(window, cx);
                    theme::set_font_size(size, cx);
                })
                .on_key_down(move |event, window, cx| {
                    let count = FontSize::ALL.len();
                    let next_ix = match event.keystroke.key.as_str() {
                        "enter" | "space" => ix,
                        "left" | "up" => (ix + count - 1) % count,
                        "right" | "down" => (ix + 1) % count,
                        _ => return,
                    };
                    handles[next_ix].focus(window, cx);
                    theme::set_font_size(FontSize::ALL[next_ix], cx);
                    cx.stop_propagation();
                })
                .child(size.label())
        });
        div()
            .child(div().mb(px(6.)).text_size(text(13.)).font_weight(FontWeight::MEDIUM).text_color(t.muted).child("글자 크기"))
            .child(div().flex().gap(px(6.)).children(options))
    }

    fn picker(&self, scheme: Scheme, label: &'static str, cx: &App) -> impl IntoElement {
        let t = tokens(cx);
        let chosen = themes::chosen(scheme, cx);
        let option = |key: Option<&str>, name: SharedString| {
            let selected = chosen.map(|entry| entry.key.as_str()) == key;
            let id = format!("theme-{}-{}", scheme.id(), key.unwrap_or("default"));
            let (selector, key) = (id.clone(), key.map(str::to_owned));
            div()
                .id(SharedString::from(id))
                .debug_selector(move || selector.clone())
                .role(Role::RadioButton)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .px(px(10.))
                .py(px(6.))
                .border_1()
                .rounded(px(8.))
                .border_color(if selected { t.accent } else { t.border })
                .bg(if selected { t.accent_soft } else { t.surface })
                .when(!selected, |row| row.hover(|row| row.bg(t.hover)))
                .cursor_pointer()
                .on_click(move |_, _, cx| themes::choose(scheme, key.as_deref(), cx))
                .child(name)
        };
        // Those made for this appearance come first.
        let mut entries: Vec<_> = themes::entries(cx).iter().collect();
        entries.sort_by_key(|entry| (entry.theme.dark != (scheme == Scheme::Dark), entry.theme.name.to_lowercase()));
        let themes = entries.into_iter().map(|entry| {
            let swatches = entry.theme.swatches().map(|colour| {
                let swatch = div().size(px(14.)).rounded(px(4.)).border_1().border_color(t.border);
                swatch.bg(colour.unwrap_or(t.surface_3))
            });
            option(Some(&entry.key), entry.theme.name.clone()).child(div().flex().flex_none().gap(px(3.)).children(swatches))
        });
        div()
            .child(div().mb(px(6.)).text_size(text(13.)).font_weight(FontWeight::MEDIUM).text_color(t.muted).child(label))
            // As long as it is: the dialog scrolls, and a list that scrolls inside it would move both.
            .child(div().flex().flex_col().gap(px(4.)).child(option(None, "Baton 기본".into())).children(themes))
            .children(chosen.filter(|entry| !entry.credit.is_empty()).map(|entry| {
                settings::note(entry.credit.clone(), cx).mt(px(6.)).debug_selector(move || format!("theme-{}-credit", scheme.id()))
            }))
    }
}

impl Render for LookPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(self.font_size_picker(cx))
            .when(themes::entries(cx).is_empty(), |panel| {
                let hint = settings::note("왼쪽 확장 탭에서 테마를 설치할 수 있어요", cx);
                panel.child(hint.debug_selector(|| "theme-hint".into()))
            })
            .child(self.picker(Scheme::Light, "밝은 화면일 때", cx))
            .child(self.picker(Scheme::Dark, "어두운 화면일 때", cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{extensions_store::ExtensionsStore, extensions_panel::tests::FakeApi, themes::tests::extension};
    use gpui_component::{ActiveTheme as _, Root};
    use serde_json::json;
    use std::{prelude::v1::test, rc::Rc};

    #[gpui::test]
    fn the_look_tab_offers_the_installed_themes(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            theme::apply(window, cx);
            Root::new(cx.new(|cx| LookPanel::new(window, cx)), window, cx)
        });
        cx.run_until_parked();
        let shown = |selector: &'static str, cx: &mut VisualTestContext| cx.debug_bounds(selector).is_some();
        let click = |selector: &'static str, cx: &mut VisualTestContext| {
            let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} not drawn")).center();
            cx.simulate_click(place, Modifiers::default());
            cx.run_until_parked();
        };
        assert!(shown("theme-hint", cx) && shown("theme-light-default", cx) && shown("theme-dark-default", cx));

        let api = Rc::new(FakeApi::default());
        *api.installed.borrow_mut() = vec![extension("theme-nord")];
        let store = cx.update(|_, cx| cx.new(|_| ExtensionsStore::default()));
        store.update(cx, |store, cx| store.connect(api, cx));
        cx.run_until_parked();
        assert!(!shown("theme-hint", cx) && !shown("theme-light-credit", cx));
        click("theme-light-theme-nord:nord", cx);
        assert!(shown("theme-light-credit", cx) && !shown("theme-dark-credit", cx));
        assert!(cx.update(|_, cx| tokens(cx).bg == gpui::rgb(0x2e3440)));
        click("theme-light-default", cx);
        assert!(cx.update(|_, cx| tokens(cx).bg == gpui::rgb(0xffffff)));
    }

    #[gpui::test]
    fn font_size_buttons_and_keys_update_theme_and_prefs(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            theme::apply(window, cx);
            let panel = cx.new(|cx| LookPanel::new(window, cx));
            Root::new(panel, window, cx)
        });
        cx.run_until_parked();

        let click = |selector: &'static str, cx: &mut VisualTestContext| {
            let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} not drawn")).center();
            cx.simulate_click(place, Modifiers::default());
            cx.run_until_parked();
        };

        click("font-size-large", cx);
        cx.update(|window, cx| {
            assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("large"));
            assert_eq!(window.rem_size(), px(theme::BASE_FONT_SIZE * theme::FONT_SCALE_LARGE));
            assert_eq!(cx.theme().mono_font_size, px(theme::BASE_MONO_SIZE * theme::FONT_SCALE_LARGE));
        });

        click("font-size-small", cx);
        cx.update(|window, cx| {
            assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("small"));
            assert_eq!(window.rem_size(), px(theme::BASE_FONT_SIZE * theme::FONT_SCALE_SMALL));
            assert_eq!(cx.theme().mono_font_size, px(theme::BASE_MONO_SIZE * theme::FONT_SCALE_SMALL));
        });

        // Focus moved to small on click; arrow keys move focus and wrap around.
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("medium"));
            assert_eq!(window.rem_size(), px(theme::BASE_FONT_SIZE));
            assert_eq!(cx.theme().mono_font_size, px(theme::BASE_MONO_SIZE));
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("large"));
            assert_eq!(window.rem_size(), px(theme::BASE_FONT_SIZE * theme::FONT_SCALE_LARGE));
            assert_eq!(cx.theme().mono_font_size, px(theme::BASE_MONO_SIZE * theme::FONT_SCALE_LARGE));
        });
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("medium"));
            assert_eq!(window.rem_size(), px(theme::BASE_FONT_SIZE));
            assert_eq!(cx.theme().mono_font_size, px(theme::BASE_MONO_SIZE));
        });
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("small"));
            assert_eq!(window.rem_size(), px(theme::BASE_FONT_SIZE * theme::FONT_SCALE_SMALL));
            assert_eq!(cx.theme().mono_font_size, px(theme::BASE_MONO_SIZE * theme::FONT_SCALE_SMALL));
        });
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("large"));
            assert_eq!(window.rem_size(), px(theme::BASE_FONT_SIZE * theme::FONT_SCALE_LARGE));
            assert_eq!(cx.theme().mono_font_size, px(theme::BASE_MONO_SIZE * theme::FONT_SCALE_LARGE));
        });
        click("font-size-small", cx);
        cx.simulate_keystrokes("tab enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert_eq!(Prefs::get(theme::FONT_SIZE_KEY, cx), json!("medium"));
            assert_eq!(window.rem_size(), px(theme::BASE_FONT_SIZE));
            assert_eq!(cx.theme().mono_font_size, px(theme::BASE_MONO_SIZE));
        });
    }
}
