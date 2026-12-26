//! The settings dialog (`SettingsModal.tsx`): its tabs, and what their panels share. Each panel is a
//! view of its own in `settings_*.rs`, made when its tab is first shown.

use std::{collections::HashMap, rc::Rc};

use baton_bridge::Admin;
use gpui::{prelude::*, *};
use gpui_component::WindowExt as _;

use crate::{
    about::About,
    settings_accounts::AccountsPanel,
    settings_agents::AgentsPanel,
    settings_extensions::{ExtensionsPanel, OpenExtensionsView},
    settings_look::LookPanel,
    settings_mcp::McpPanel,
    settings_move::MovePanel,
    settings_notify::NotifyPanel,
    settings_teams::TeamsPanel,
    shell_frame::{Frame, SideView},
    theme::{text, tokens},
};

actions!(baton_settings, [OpenSettings]);

const WIDTH: Pixels = px(680.);
/// What the window leaves above and below the panel: the dialog's title, the tabs and margins.
const AROUND: Pixels = px(190.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsTab {
    #[default]
    Accounts,
    Teams,
    Agents,
    Mcp,
    Extensions,
    Look,
    Notify,
    Move,
    About,
}

impl SettingsTab {
    const ALL: [Self; 9] = [
        Self::Accounts,
        Self::Teams,
        Self::Agents,
        Self::Mcp,
        Self::Extensions,
        Self::Look,
        Self::Notify,
        Self::Move,
        Self::About,
    ];

    /// For element ids and scripts.
    pub fn id(self) -> &'static str {
        match self {
            Self::Accounts => "accounts",
            Self::Teams => "teams",
            Self::Agents => "agents",
            Self::Mcp => "mcp",
            Self::Extensions => "extensions",
            Self::Look => "appearance",
            Self::Notify => "notifications",
            Self::Move => "migrate",
            Self::About => "about",
        }
    }

    #[cfg(feature = "snapshot")]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tab| tab.id() == id)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Accounts => "계정",
            Self::Teams => "팀",
            Self::Agents => "에이전트",
            Self::Mcp => "MCP",
            Self::Extensions => "확장",
            Self::Look => "화면",
            Self::Notify => "알림",
            Self::Move => "대화 이전",
            Self::About => "정보",
        }
    }
}

struct Settings {
    frame: Entity<Frame>,
    tab: SettingsTab,
    panels: HashMap<SettingsTab, AnyView>,
    /// Asked before the settings close.
    teams: Option<Entity<TeamsPanel>>,
    mcp: Option<Entity<McpPanel>>,
    scroll: ScrollHandle,
}

/// Opens the dialog on this tab, unless a dialog is open already.
pub fn open(frame: &Entity<Frame>, tab: SettingsTab, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let view = cx.new(|_| Settings { frame: frame.clone(), tab, panels: HashMap::new(), teams: None, mcp: None, scroll: ScrollHandle::new() });
    view.update(cx, |view, cx| view.show(tab, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let closing = view.clone();
        dialog
            .w(WIDTH)
            .title("설정")
            .child(view.clone())
            // Enter does nothing by itself: by default it would close the dialog.
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, window, cx| closing.update(cx, |view, cx| view.may_close(window, cx)))
    });
}

impl Settings {
    /// Asks the panels with unsaved changes, one after the other: the first one that says no shows its tab,
    /// and the next one is only asked once that one has nothing to ask.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(teams) = self.teams.clone() {
            let may = teams.update(cx, |teams, cx| teams.may_close(window, cx));
            if !may {
                self.show(SettingsTab::Teams, window, cx);
                return false;
            }
        }
        if let Some(mcp) = self.mcp.clone() {
            let may = mcp.update(cx, |mcp, cx| mcp.may_close(window, cx));
            if !may {
                self.show(SettingsTab::Mcp, window, cx);
            }
            return may;
        }
        true
    }

    /// Closes the dialog for the extensions view, if nothing unsaved is in the way.
    fn open_extensions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_close(window, cx) {
            window.close_dialog(cx);
            self.frame.update(cx, |frame, cx| frame.go_to_side(SideView::Extensions, cx));
        }
    }

    fn show(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.scroll.set_offset(Point::default());
        if !self.panels.contains_key(&tab) {
            let panel = self.panel(tab, window, cx);
            self.panels.insert(tab, panel);
        }
        cx.notify();
    }

    fn panel(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>) -> AnyView {
        let frame = self.frame.clone();
        let admin: Option<Rc<Admin>> = frame.read(cx).admin.clone().map(Rc::new);
        match tab {
            SettingsTab::Accounts => cx.new(|cx| AccountsPanel::new(frame, admin.map(|a| a as _), window, cx)).into(),
            SettingsTab::Teams => {
                let teams = cx.new(|cx| TeamsPanel::new(frame, admin.map(|a| a as _), window, cx));
                self.teams = Some(teams.clone());
                teams.into()
            }
            SettingsTab::Agents => cx.new(|cx| AgentsPanel::new(frame, admin.map(|a| a as _), window, cx)).into(),
            SettingsTab::Mcp => {
                let mcp = cx.new(|cx| McpPanel::new(frame, admin.map(|a| a as _), window, cx));
                self.mcp = Some(mcp.clone());
                mcp.into()
            }
            SettingsTab::Extensions => {
                let store = frame.read(cx).extensions.clone();
                let extensions = cx.new(|cx| ExtensionsPanel::new(store, window, cx));
                cx.subscribe_in(&extensions, window, |this, _, _: &OpenExtensionsView, window, cx| {
                    this.open_extensions(window, cx);
                })
                .detach();
                extensions.into()
            }
            SettingsTab::Look => cx.new(|cx| LookPanel::new(window, cx)).into(),
            SettingsTab::Notify => cx.new(|cx| NotifyPanel::new(window, cx)).into(),
            SettingsTab::Move => cx.new(|cx| MovePanel::new(frame, admin.map(|a| a as _), window, cx)).into(),
            SettingsTab::About => cx.new(|cx| About::new(window, cx)).into(),
        }
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let tabs = SettingsTab::ALL.map(|tab| {
            let selected = tab == self.tab;
            div()
                .id(tab.id())
                .debug_selector(move || format!("settings-tab-{}", tab.id()))
                .flex_none()
                .pt(px(6.))
                .pb(px(9.))
                .px(px(1.))
                .border_b_2()
                .border_color(if selected { t.accent.into() } else { transparent_black() })
                .text_color(if selected { t.accent } else { t.muted })
                .when(selected, |d| d.font_weight(FontWeight::MEDIUM))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| this.show(tab, window, cx)))
                .child(tab.label())
        });
        let body = div()
            .id("settings-body")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            // Room for focus rings, which would be cut off at the edge.
            .mx(px(-4.))
            .px(px(4.))
            .pb(px(4.))
            .max_h((window.viewport_size().height - AROUND).max(px(160.)))
            .children(self.panels.get(&self.tab).cloned());
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .text_size(text(14.))
            .text_color(t.text)
            .child(div().flex().flex_wrap().gap_x(px(20.)).border_b_1().border_color(t.border).children(tabs))
            .child(body)
    }
}

/// The title of a section, like `.modal h3`.
pub fn heading(text: impl Into<SharedString>, cx: &App) -> Div {
    let head = div().mt(px(18.)).mb(px(8.)).text_size(crate::theme::text(13.)).font_weight(FontWeight::MEDIUM);
    head.text_color(tokens(cx).muted).child(text.into())
}

/// Small muted text that explains something.
pub fn note(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_size(crate::theme::text(12.5)).text_color(tokens(cx).muted).child(text.into())
}

/// One entry of a list, like `.settings-agents li`.
pub fn list_row(cx: &App) -> Div {
    div().flex().items_center().gap(px(10.)).py(px(8.)).border_b_1().border_color(tokens(cx).border)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{shell_menu, shell_saved::Saved, store::Store};
    use baton_model::AppState;
    use gpui_component::Root;
    use std::prelude::v1::test;

    #[gpui::test]
    fn every_tab_shows_its_panel(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(AppState::new()));
        let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
        cx.update(|_, cx| shell_menu::install(&frame, cx));
        cx.run_until_parked();
        cx.dispatch_action(OpenSettings);
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        for tab in SettingsTab::ALL {
            let selector: &'static str = format!("settings-tab-{}", tab.id()).leak();
            let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("no tab {tab:?}")).center();
            cx.simulate_click(place, Modifiers::default());
            cx.run_until_parked();
        }
        assert!(cx.debug_bounds("license-row-0").is_some(), "the last tab is about the app");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }
}
