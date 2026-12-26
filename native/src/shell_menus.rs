//! Application menu definition shared by `cx.set_menus` (all platforms) and the in-window
//! menu bar shown on Windows and Linux.
//!
//! Uses a custom [`MenuBar`] instead of `gpui_component::menu::AppMenuBar`: that widget reads
//! `GlobalState::app_menus()` rather than `cx.get_menus()`, styles buttons with `Button::ghost()`
//! instead of `theme::tokens`, and ignores `OwnedMenu::disabled` on submenus.

use gpui::{prelude::*, *};
use gpui_component::{
    input,
    menu::{PopupMenu, PopupMenuItem},
};

use crate::{
    about::OpenAbout,
    code_view,
    edition::APP_NAME,
    import_dialog::OpenImport,
    prefs::Prefs,
    recent_folders::{self, RecentFolder},
    settings::OpenSettings,
    shell_frame::Frame,
    shell_menu::{
        CheckUpdate, ClearRecentFolders, CloseTab, GoBack, GoForward, ManageRunCommands, NewChat, OpenAppearance,
        OpenCommands, OpenFolder, OpenGitHub, OpenRecentFolder, OpenTerminal, QuickOpen, Quit, SearchChats,
        ShowExtensions, ShowFiles, ShowGit, ShowSearch, TogglePanel, ToggleSide,
    },
    theme::{text, tokens},
};

const MENU_BAR_CONTEXT: &str = "BatonMenuBar";

actions!(baton_menu_bar, [MenuLeft, MenuRight, MenuCancel]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("left", MenuLeft, Some(MENU_BAR_CONTEXT)),
        KeyBinding::new("right", MenuRight, Some(MENU_BAR_CONTEXT)),
        KeyBinding::new("escape", MenuCancel, Some(MENU_BAR_CONTEXT)),
    ]);
}

/// Whether the window draws its own menu bar in the title bar.
/// Never shown on macOS unless forced via `BATON_NATIVE_MENU_BAR=1` with the `snapshot` feature.
pub fn has_menu_bar() -> bool {
    #[cfg(feature = "snapshot")]
    {
        cfg!(not(target_os = "macos")) || std::env::var_os("BATON_NATIVE_MENU_BAR").is_some_and(|value| value == "1")
    }
    #[cfg(not(feature = "snapshot"))]
    {
        cfg!(not(target_os = "macos"))
    }
}

/// Dynamic state reflected in the application menus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuState {
    pub recent: Vec<RecentFolder>,
    pub has_folder: bool,
    pub can_back: bool,
    pub can_forward: bool,
}

impl MenuState {
    pub fn from_frame(frame: &Entity<Frame>, cx: &App) -> Self {
        let frame = frame.read(cx);
        let state = &frame.store.read(cx).state;
        Self {
            recent: recent_folders::items(state.workspace.as_deref(), cx),
            has_folder: state.workspace.is_some(),
            can_back: frame.tabs.can_step(true, state),
            can_forward: frame.tabs.can_step(false, state),
        }
    }
}

fn recent_menu(recent: &[RecentFolder]) -> MenuItem {
    if recent.is_empty() {
        return MenuItem::submenu(Menu::new("최근 폴더 열기").disabled(true));
    }
    let mut items: Vec<MenuItem> = recent
        .iter()
        .map(|folder| MenuItem::action(folder.label.clone(), OpenRecentFolder { path: folder.path.clone() }))
        .collect();
    items.push(MenuItem::separator());
    items.push(MenuItem::action("최근 기록 지우기", ClearRecentFolders));
    MenuItem::submenu(Menu::new("최근 폴더 열기").items(items))
}

fn app_menu() -> Menu {
    Menu::new(APP_NAME).items([
        MenuItem::action(format!("{APP_NAME} 정보"), OpenAbout),
        MenuItem::action("업데이트 확인…", CheckUpdate),
        MenuItem::separator(),
        MenuItem::action("설정…", OpenSettings),
        MenuItem::action("기존 Baton에서 가져오기…", OpenImport),
        MenuItem::separator(),
        MenuItem::action("종료", Quit),
    ])
}

fn file_menu(macos: bool, state: &MenuState) -> Menu {
    let mut items = vec![
        MenuItem::action("새 대화", NewChat),
        MenuItem::action("폴더 열기…", OpenFolder),
        recent_menu(&state.recent),
        MenuItem::action("저장", code_view::Save),
        MenuItem::action("탭 닫기", CloseTab),
    ];
    if !macos {
        items.extend([
            MenuItem::separator(),
            MenuItem::action("설정…", OpenSettings),
            MenuItem::action("기존 Baton에서 가져오기…", OpenImport),
            MenuItem::separator(),
            MenuItem::action("종료", Quit),
        ]);
    }
    Menu::new("파일").items(items)
}

fn edit_menu() -> Menu {
    Menu::new("편집").items([
        MenuItem::os_action("실행 취소", input::Undo, OsAction::Undo),
        MenuItem::os_action("다시 실행", input::Redo, OsAction::Redo),
        MenuItem::separator(),
        MenuItem::os_action("잘라내기", input::Cut, OsAction::Cut),
        MenuItem::os_action("복사", input::Copy, OsAction::Copy),
        MenuItem::os_action("붙여넣기", input::Paste, OsAction::Paste),
        MenuItem::separator(),
        MenuItem::os_action("모두 선택", input::SelectAll, OsAction::SelectAll),
        MenuItem::separator(),
        MenuItem::action("파일에서 찾기", ShowSearch),
    ])
}

fn view_menu(state: &MenuState) -> Menu {
    let no_folder = !state.has_folder;
    Menu::new("보기").items([
        MenuItem::action("명령 팔레트…", OpenCommands),
        MenuItem::separator(),
        MenuItem::action("익스플로러", ShowFiles).disabled(no_folder),
        MenuItem::action("찾기", ShowSearch).disabled(no_folder),
        MenuItem::action("깃", ShowGit).disabled(no_folder),
        MenuItem::action("확장", ShowExtensions),
        MenuItem::separator(),
        MenuItem::action("사이드바 토글", ToggleSide).disabled(no_folder),
        MenuItem::action("하단 패널 토글", TogglePanel).disabled(no_folder),
        MenuItem::separator(),
        MenuItem::action("테마 고르기…", OpenAppearance),
    ])
}

fn go_menu(state: &MenuState) -> Menu {
    Menu::new("이동").items([
        MenuItem::action("뒤로", GoBack).disabled(!state.can_back),
        MenuItem::action("앞으로", GoForward).disabled(!state.can_forward),
        MenuItem::separator(),
        MenuItem::action("파일과 대화 찾기…", QuickOpen).disabled(!state.has_folder),
        MenuItem::action("지난 대화 검색…", SearchChats),
    ])
}

fn terminal_menu(state: &MenuState) -> Menu {
    Menu::new("터미널").items([
        MenuItem::action("터미널 열기", OpenTerminal).disabled(!state.has_folder),
        MenuItem::separator(),
        MenuItem::action("실행", code_view::Run).disabled(!state.has_folder),
        MenuItem::action("실행 명령 관리…", ManageRunCommands).disabled(!state.has_folder),
    ])
}

fn help_menu(macos: bool) -> Menu {
    let items = if macos {
        vec![MenuItem::action("GitHub 페이지", OpenGitHub)]
    } else {
        vec![
            MenuItem::action("업데이트 확인…", CheckUpdate),
            MenuItem::action("GitHub 페이지", OpenGitHub),
            MenuItem::separator(),
            MenuItem::action("정보", OpenAbout),
        ]
    };
    Menu::new("도움말").items(items)
}

/// Builds the application menus once for both `cx.set_menus` and the in-window menu bar.
pub fn build_menus(macos: bool, state: &MenuState) -> Vec<Menu> {
    let mut menus = Vec::with_capacity(if macos { 7 } else { 6 });
    if macos {
        menus.push(app_menu());
    }
    menus.extend([
        file_menu(macos, state),
        edit_menu(),
        view_menu(state),
        go_menu(state),
        terminal_menu(state),
        help_menu(macos),
    ]);
    menus
}

struct AppMenus {
    macos: bool,
    state: MenuState,
    _subscriptions: [Subscription; 2],
}

impl Global for AppMenus {}

/// Installs the menus via `cx.set_menus` and keeps them synced with `frame` and `Prefs`.
pub fn install(frame: &Entity<Frame>, in_window_menu_bar: bool, cx: &mut App) {
    let macos = !in_window_menu_bar;
    let state = MenuState::from_frame(frame, cx);
    cx.set_menus(build_menus(macos, &state));
    let sub_frame = cx.observe(frame, |frame, cx| sync(&frame, cx));
    let weak = frame.downgrade();
    let sub_prefs = cx.observe_global::<Prefs>(move |cx| {
        if let Some(frame) = weak.upgrade() {
            sync(&frame, cx);
        }
    });
    cx.set_global(AppMenus { macos, state, _subscriptions: [sub_frame, sub_prefs] });
}

fn sync(frame: &Entity<Frame>, cx: &mut App) {
    let next = MenuState::from_frame(frame, cx);
    // Avoid calling `global_mut` when nothing changed so unrelated updates don't notify observers.
    let Some((macos, changed)) = cx.try_global::<AppMenus>().map(|menus| (menus.macos, menus.state != next)) else {
        return;
    };
    if !changed {
        return;
    }
    cx.set_menus(build_menus(macos, &next));
    cx.global_mut::<AppMenus>().state = next;
}

struct OpenPopup {
    index: usize,
    popup: Entity<PopupMenu>,
    _dismiss: Subscription,
}

fn populate_popup(
    menu: PopupMenu,
    items: &[OwnedMenuItem],
    action_context: Option<&FocusHandle>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    items.iter().fold(menu, |menu, item| match item {
        OwnedMenuItem::Separator => menu.separator(),
        OwnedMenuItem::Action { name, action, checked, disabled, .. } => {
            let available = action_context.is_some_and(|handle| window.is_action_available_in(action.as_ref(), handle, cx))
                || window.is_action_available(action.as_ref(), cx);
            menu.item(
                PopupMenuItem::new(name.clone())
                    .action(action.boxed_clone())
                    .checked(*checked)
                    .disabled(*disabled || !available),
            )
        }
        OwnedMenuItem::Submenu(sub) if sub.disabled || sub.items.is_empty() => {
            // Plain disabled item: gpui-component 0.13.0 opens disabled submenus on hover.
            menu.item(PopupMenuItem::new(sub.name.clone()).disabled(true))
        }
        OwnedMenuItem::Submenu(sub) => {
            let sub_items = sub.items.clone();
            let sub_ctx = action_context.cloned();
            menu.submenu(sub.name.clone(), window, cx, move |menu, window, cx| {
                populate_popup(menu.max_w(px(480.)), &sub_items, sub_ctx.as_ref(), window, cx)
            })
        }
        OwnedMenuItem::SystemMenu(_) => menu,
    })
}

/// The title-bar menu bar drawn on Windows and Linux.
pub struct MenuBar {
    menus: Vec<OwnedMenu>,
    open: Option<OpenPopup>,
    action_context: Option<FocusHandle>,
    /// Prevents a click on the open menu's trigger button from reopening it right after
    /// `PopupMenu::on_mouse_down_out` dismissed it during the capture phase.
    just_dismissed: Option<usize>,
    _subscription: Subscription,
}

impl MenuBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe_global::<AppMenus>(Self::reload);
        Self {
            menus: cx.get_menus().unwrap_or_default(),
            open: None,
            action_context: None,
            just_dismissed: None,
            _subscription: subscription,
        }
    }

    /// Re-reads the menus registered via `cx.set_menus`.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.menus = cx.get_menus().unwrap_or_default();
        self.open = None;
        self.action_context = None;
        self.just_dismissed = None;
        cx.notify();
    }

    #[cfg(test)]
    pub fn open_index(&self) -> Option<usize> {
        self.open.as_ref().map(|open| open.index)
    }

    #[cfg(test)]
    pub fn menu_names(&self) -> Vec<SharedString> {
        self.menus.iter().map(|menu| menu.name.clone()).collect()
    }

    fn open_menu(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.menus.get(index) else { return };
        if self.open.is_none() {
            self.action_context = window.focused(cx);
        }
        let items = menu.items.clone();
        let name = menu.name.clone();
        let action_context = self.action_context.clone();
        let popup = PopupMenu::build(window, cx, move |menu, window, cx| {
            let menu = match action_context.clone() {
                Some(handle) => menu.action_context(handle),
                None => menu,
            };
            populate_popup(menu.accessibility_label(name), &items, action_context.as_ref(), window, cx)
        });
        let dismiss = cx.subscribe_in(&popup, window, Self::on_dismiss);
        popup.read(cx).focus_handle(cx).focus(window, cx);
        self.open = Some(OpenPopup { index, popup, _dismiss: dismiss });
        cx.notify();
    }

    fn on_dismiss(
        &mut self,
        popup: &Entity<PopupMenu>,
        _: &DismissEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.open.as_ref().filter(|open| open.popup == *popup).map(|open| open.index) else {
            return;
        };
        self.just_dismissed = Some(index);
        let entity = cx.weak_entity();
        window.defer(cx, move |_, cx| {
            let _ = entity.update(cx, |this, _| this.just_dismissed = None);
        });
        self.close(true, window, cx);
    }

    fn close(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.take() else { return };
        let action_context = self.action_context.take();
        if restore_focus
            && let Some(handle) = action_context
        {
            let popup_focus = open.popup.read(cx).focus_handle(cx);
            if window.focused(cx).is_none() || popup_focus.contains_focused(window, cx) {
                handle.focus(window, cx);
            }
        }
        cx.notify();
    }

    fn on_move(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.open.as_ref().map(|open| open.index) else { return };
        if self.menus.is_empty() {
            return;
        }
        let len = self.menus.len() as isize;
        let next = (index as isize + step).rem_euclid(len) as usize;
        self.open_menu(next, window, cx);
    }
}

impl Render for MenuBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let open_index = self.open.as_ref().map(|open| open.index);
        let items = self.menus.iter().enumerate().map(|(ix, menu)| {
            let is_open = open_index == Some(ix);
            let popup = is_open.then(|| self.open.as_ref().map(|open| open.popup.clone())).flatten();
            let name = menu.name.clone();
            let button = div()
                .id(("menu-btn", ix))
                .debug_selector(move || format!("menu-{ix}"))
                .role(Role::MenuItem)
                .aria_label(name.clone())
                .aria_expanded(is_open)
                .flex()
                .flex_none()
                .items_center()
                .h(px(26.))
                .px(px(8.))
                .rounded(px(6.))
                .text_size(text(13.))
                .text_color(if is_open { t.text } else { t.text_2 })
                .when(is_open, |d| d.bg(t.hover))
                .hover(move |style| style.bg(t.hover).text_color(t.text))
                .cursor_pointer()
                .whitespace_nowrap()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        if this.just_dismissed.take() == Some(ix) {
                            return;
                        }
                        if this.open.as_ref().is_some_and(|open| open.index == ix) {
                            this.close(true, window, cx);
                        } else {
                            this.open_menu(ix, window, cx);
                        }
                    }),
                )
                .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                    if *hovered && this.open.as_ref().is_some_and(|open| open.index != ix) {
                        this.open_menu(ix, window, cx);
                    }
                }))
                .child(name);
            div()
                .id(("menu-wrap", ix))
                .relative()
                .flex_none()
                .child(button)
                .when_some(popup, |wrap, popup| {
                    wrap.child(
                        deferred(
                            anchored()
                                .anchor(Anchor::TopLeft)
                                .snap_to_window_with_margin(px(8.))
                                .child(div().pt(px(2.)).occlude().child(popup)),
                        ),
                    )
                })
        });
        div()
            .id("menu-bar")
            .debug_selector(|| "menu-bar".into())
            .role(Role::MenuBar)
            .aria_label("메뉴 모음")
            .key_context(MENU_BAR_CONTEXT)
            .on_action(cx.listener(|this, _: &MenuLeft, window, cx| this.on_move(-1, window, cx)))
            .on_action(cx.listener(|this, _: &MenuRight, window, cx| this.on_move(1, window, cx)))
            .on_action(cx.listener(|this, _: &MenuCancel, window, cx| this.close(true, window, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.open.is_none() || event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "left" => this.on_move(-1, window, cx),
                    "right" => this.on_move(1, window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .occlude()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(1.))
            .children(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;

    fn top_names(menus: &[Menu]) -> Vec<&str> {
        menus.iter().map(|menu| menu.name.as_ref()).collect()
    }

    fn item_names(menu: &Menu) -> Vec<Option<&str>> {
        menu.items
            .iter()
            .map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.as_ref()),
                MenuItem::Submenu(sub) => Some(sub.name.as_ref()),
                MenuItem::SystemMenu(sys) => Some(sys.name.as_ref()),
                MenuItem::Separator => None,
            })
            .collect()
    }

    fn find_menu<'a>(menus: &'a [Menu], name: &str) -> &'a Menu {
        menus.iter().find(|menu| menu.name.as_ref() == name).unwrap_or_else(|| panic!("missing menu {name}"))
    }

    #[test]
    fn menu_layout_differs_between_macos_and_windows_linux() {
        let state = MenuState {
            recent: vec![RecentFolder { path: "/a".into(), label: "a".into() }],
            has_folder: true,
            can_back: true,
            can_forward: false,
        };

        let mac = build_menus(true, &state);
        assert_eq!(top_names(&mac), [APP_NAME, "파일", "편집", "보기", "이동", "터미널", "도움말"]);
        assert_eq!(
            item_names(find_menu(&mac, APP_NAME)),
            [
                Some(format!("{APP_NAME} 정보").as_str()),
                Some("업데이트 확인…"),
                None,
                Some("설정…"),
                Some("기존 Baton에서 가져오기…"),
                None,
                Some("종료"),
            ]
        );
        assert_eq!(
            item_names(find_menu(&mac, "파일")),
            [Some("새 대화"), Some("폴더 열기…"), Some("최근 폴더 열기"), Some("저장"), Some("탭 닫기")]
        );
        assert_eq!(item_names(find_menu(&mac, "도움말")), [Some("GitHub 페이지")]);

        let other = build_menus(false, &state);
        assert_eq!(top_names(&other), ["파일", "편집", "보기", "이동", "터미널", "도움말"]);
        assert_eq!(
            item_names(find_menu(&other, "파일")),
            [
                Some("새 대화"),
                Some("폴더 열기…"),
                Some("최근 폴더 열기"),
                Some("저장"),
                Some("탭 닫기"),
                None,
                Some("설정…"),
                Some("기존 Baton에서 가져오기…"),
                None,
                Some("종료"),
            ]
        );
        assert_eq!(
            item_names(find_menu(&other, "도움말")),
            [Some("업데이트 확인…"), Some("GitHub 페이지"), None, Some("정보")]
        );
    }

    #[test]
    fn recent_and_folder_dependent_items_follow_state() {
        let empty = build_menus(false, &MenuState::default());
        let file = find_menu(&empty, "파일");
        let recent = file.items.iter().find_map(|item| match item {
            MenuItem::Submenu(sub) if sub.name.as_ref() == "최근 폴더 열기" => Some(sub),
            _ => None,
        });
        let recent = recent.expect("recent submenu");
        assert!(recent.disabled && recent.items.is_empty());
        // The palette needs no folder; the explorer after it does.
        assert!(!find_menu(&empty, "보기").items[0].is_disabled());
        assert!(find_menu(&empty, "보기").items[2].is_disabled());
        assert!(find_menu(&empty, "이동").items[0].is_disabled());
        assert!(find_menu(&empty, "터미널").items[0].is_disabled());

        let populated = build_menus(
            false,
            &MenuState {
                recent: vec![
                    RecentFolder { path: "/one".into(), label: "one".into() },
                    RecentFolder { path: "/two".into(), label: "two".into() },
                ],
                has_folder: true,
                can_back: true,
                can_forward: false,
            },
        );
        let file = find_menu(&populated, "파일");
        let recent = file.items.iter().find_map(|item| match item {
            MenuItem::Submenu(sub) if sub.name.as_ref() == "최근 폴더 열기" => Some(sub),
            _ => None,
        });
        let recent = recent.expect("recent submenu");
        assert!(!recent.disabled);
        assert_eq!(item_names(recent), [Some("one"), Some("two"), None, Some("최근 기록 지우기")]);
        assert!(!find_menu(&populated, "보기").items[2].is_disabled());
        assert!(!find_menu(&populated, "이동").items[0].is_disabled());
        assert!(find_menu(&populated, "이동").items[1].is_disabled());
        assert!(!find_menu(&populated, "터미널").items[0].is_disabled());
    }
}
