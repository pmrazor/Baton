//! The settings' tab of extensions: only the address of the registry. Installing and managing them is
//! the extensions view's (`extensions_panel`).

use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};

use crate::{
    extensions_store::{DEFAULT_REGISTRY, ExtensionsStore, registry_url},
    settings,
    theme::{text, tokens},
};

/// The user asked for the extensions view; the dialog closes for it.
pub struct OpenExtensionsView;

pub struct ExtensionsPanel {
    store: Entity<ExtensionsStore>,
    address: Entity<InputState>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<OpenExtensionsView> for ExtensionsPanel {}

impl ExtensionsPanel {
    pub fn new(store: Entity<ExtensionsStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = registry_url(cx);
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_REGISTRY).default_value(url));
        let subscriptions = [
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe_in(&address, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.apply(window, cx);
                }
            }),
        ];
        store.update(cx, |store, cx| store.ensure_catalog(cx));
        Self { store, address, _subscriptions: subscriptions }
    }

    /// Takes the address that was entered and reads everything again.
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entered = self.address.read(cx).value().to_string();
        self.store.update(cx, |store, cx| store.set_registry(&entered, cx));
        let url = registry_url(cx);
        self.address.update(cx, |address, cx| address.set_value(url, window, cx));
    }

    /// How reading the list went.
    fn status(&self, cx: &App) -> Div {
        let store = self.store.read(cx);
        let named = |name: &'static str, words: Div| words.debug_selector(move || name.into());
        if !store.connected() {
            return settings::note("데모에서는 확장을 설치할 수 없어요.", cx);
        }
        if store.loading() {
            return named("list-loading", settings::note("확장 목록을 불러오는 중이에요…", cx));
        }
        if let Some(error) = store.load_error() {
            let words = div().text_size(text(12.5)).text_color(tokens(cx).danger).child(error.to_owned());
            return named("load-error", words);
        }
        match store.entries(cx) {
            Some(entries) => named("list-loaded", settings::note(format!("확장 {}개를 불러왔어요.", entries.len()), cx)),
            None => div(),
        }
    }
}

impl Render for ExtensionsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let off = !store.connected() || store.loading();
        let button = |id: &'static str, label: &'static str| {
            Button::new(id).debug_selector(move || id.into()).small().label(label)
        };
        let default = button("extensions-default", "기본값으로").disabled(off).on_click(cx.listener(|this, _, window, cx| {
            this.address.update(cx, |address, cx| address.set_value("", window, cx));
            this.apply(window, cx);
        }));
        let apply = button("extensions-apply", "적용")
            .primary()
            .disabled(off)
            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx)));
        let open = button("extensions-open", "확장 탭 열기")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenExtensionsView)));
        div()
            .child(settings::heading("확장", cx).mt_0())
            .child(settings::note("레지스트리 URL", cx).mb(px(4.)).text_size(text(12.)))
            .child(Input::new(&self.address).small())
            // Room for the buttons' focus rings.
            .child(div().mt(px(8.)).px(px(3.)).flex().justify_end().gap(px(8.)).child(default).child(apply))
            .child(div().mt(px(6.)).child(self.status(cx)))
            .child(
                div()
                    .mt(px(14.))
                    .px(px(3.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(settings::note("확장은 왼쪽 확장 탭에서 설치하고 관리해요.", cx))
                    .child(open),
            )
    }
}
