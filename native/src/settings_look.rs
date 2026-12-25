//! Themes for light and dark: a tab of the settings (`AppearancePanel.tsx`; this app has no second
//! layout to choose). What is chosen and what comes of it is in [`crate::themes`].

use gpui::{prelude::*, *};

use crate::{
    settings,
    theme::tokens,
    themes::{self, Scheme, Themes},
};

pub struct LookPanel {
    _subscription: Subscription,
}

impl LookPanel {
    pub fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self { _subscription: cx.observe_global::<Themes>(|_, cx| cx.notify()) }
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
            .child(div().mb(px(6.)).text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.muted).child(label))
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
            .when(themes::entries(cx).is_empty(), |panel| {
                let hint = settings::note("설정 → 확장에서 테마를 설치할 수 있어요", cx);
                panel.child(hint.debug_selector(|| "theme-hint".into()))
            })
            .child(self.picker(Scheme::Light, "밝은 화면일 때", cx))
            .child(self.picker(Scheme::Dark, "어두운 화면일 때", cx))
    }
}
