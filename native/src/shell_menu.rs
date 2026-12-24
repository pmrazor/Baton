//! Menus, dialogs, keyboard shortcuts and the small controls the parts of the window share.

use std::borrow::Cow;

use baton_model::{AppState, installed_agents};
use gpui::{prelude::*, *};
use gpui_component::{
    Icon, Selectable, WindowExt as _,
    button::ButtonVariant,
    input,
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
};
use gpui_kit_assets::{Assets, IconName, icon_assets};

use crate::{
    shell_frame::Frame,
    shell_tabs::{base_name, home, parent_key, waiting_keys},
    theme::tokens,
};

actions!(baton_shell, [NewChat, OpenFolder, CloseTab, GoBack, GoForward, TogglePanel, Quit]);

icon_assets!(
    ExtraIcons,
    [FolderPlus, Lock, MessageCircleQuestionMark, MessageSquare, PanelBottom, ShieldCheck, Square, SquarePen, Workflow]
);

/// gpui-component's icons plus the ones only the window frame uses.
pub struct ShellAssets;

impl AssetSource for ShellAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        Ok(paths)
    }
}

const MAC: bool = cfg!(target_os = "macos");

pub fn back_label() -> &'static str {
    if MAC { "뒤로 (⌃-)" } else { "뒤로 (Alt+←)" }
}

pub fn forward_label() -> &'static str {
    if MAC { "앞으로 (⌃⇧-)" } else { "앞으로 (Alt+→)" }
}

pub fn panel_label() -> &'static str {
    if MAC { "하단 패널 토글 (⌘J)" } else { "하단 패널 토글 (Ctrl+J)" }
}

/// Registers the shortcuts, what they do, and the macOS menu bar.
pub fn install(frame: &Entity<Frame>, cx: &mut App) {
    fn on<A: Action>(frame: &Entity<Frame>, cx: &mut App, run: fn(&mut Frame, &mut Context<Frame>)) {
        let frame = frame.downgrade();
        cx.on_action(move |_: &A, cx| {
            let _ = frame.update(cx, run);
        });
    }
    on::<NewChat>(frame, cx, |frame, cx| frame.new_chat(None, cx));
    on::<OpenFolder>(frame, cx, Frame::pick_folder);
    on::<CloseTab>(frame, cx, Frame::close_shown);
    on::<GoBack>(frame, cx, |frame, cx| frame.step(true, cx));
    on::<TogglePanel>(frame, cx, Frame::toggle_panel);
    on::<GoForward>(frame, cx, |frame, cx| frame.step(false, cx));
    cx.on_action(|_: &Quit, cx| cx.quit());

    // `KeyBinding::new` doesn't know `secondary-`, so the modifier is chosen here.
    let [new, open, close, panel, quit] =
        if MAC { ["cmd-n", "cmd-o", "cmd-w", "cmd-j", "cmd-q"] } else { ["ctrl-n", "ctrl-o", "ctrl-w", "ctrl-j", "ctrl-q"] };
    cx.bind_keys([
        KeyBinding::new(new, NewChat, None),
        KeyBinding::new(open, OpenFolder, None),
        KeyBinding::new(close, CloseTab, None),
        KeyBinding::new(panel, TogglePanel, None),
        KeyBinding::new(quit, Quit, None),
    ]);
    if MAC {
        // With shift, some keyboards report `_` instead of `-`.
        cx.bind_keys([
            KeyBinding::new("ctrl--", GoBack, None),
            KeyBinding::new("ctrl-shift--", GoForward, None),
            KeyBinding::new("ctrl-_", GoForward, None),
        ]);
    } else {
        cx.bind_keys([KeyBinding::new("alt-left", GoBack, None), KeyBinding::new("alt-right", GoForward, None)]);
    }
    crate::terminal_view::bind_keys(cx);
    cx.set_menus([
        Menu::new("Baton Native").items([MenuItem::action("종료", Quit)]),
        Menu::new("파일").items([
            MenuItem::action("새 대화", NewChat),
            MenuItem::action("폴더 열기…", OpenFolder),
            MenuItem::separator(),
            MenuItem::action("탭 닫기", CloseTab),
        ]),
        Menu::new("편집").items([
            MenuItem::os_action("실행 취소", input::Undo, OsAction::Undo),
            MenuItem::os_action("다시 실행", input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("잘라내기", input::Cut, OsAction::Cut),
            MenuItem::os_action("복사하기", input::Copy, OsAction::Copy),
            MenuItem::os_action("붙여넣기", input::Paste, OsAction::Paste),
            MenuItem::os_action("모두 선택", input::SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("보기").items([MenuItem::action("터미널 보기/숨기기", TogglePanel)]),
    ]);
}

/// A folder's name, with its parent if another folder has the same name.
fn folder_label(path: &str, state: &AppState) -> String {
    let name = base_name(path);
    let twin = state.workspaces.iter().any(|other| other != path && base_name(other) == name);
    let parent = path.trim_end_matches(['/', '\\']).strip_suffix(name).map(base_name).filter(|p| twin && !p.is_empty());
    let mut label = parent.map_or(name.to_owned(), |parent| format!("{name} — {parent}"));
    if state.missing.iter().any(|missing| missing == path) {
        label += " · 폴더를 찾을 수 없어요";
    } else if folder_waits(path, state) {
        label += " · 응답 대기";
    }
    label
}

/// Whether a conversation in the folder waits for an answer.
pub fn folder_waits(path: &str, state: &AppState) -> bool {
    waiting_keys(state).iter().filter_map(|key| state.session(key)).any(|session| home(session, state) == path)
}

/// Switch, open or remove folders.
pub fn folder_menu(frame: &Entity<Frame>, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let state = &frame.read(cx).store.read(cx).state;
    let current = state.workspace.clone();
    let folders: Vec<_> = state.workspaces.iter().map(|path| (path.clone(), folder_label(path, state))).collect();
    let menu = folders.iter().fold(menu.max_w(px(480.)).scrollable(folders.len() > 12), |menu, (path, label)| {
        let (frame, path) = (frame.clone(), path.clone());
        let checked = current.as_ref() == Some(&path);
        menu.item(PopupMenuItem::new(label.clone()).checked(checked).on_click(move |_, _, cx| {
            frame.update(cx, |frame, cx| frame.select_folder(path.clone(), cx));
        }))
    });
    let opening = frame.clone();
    let open = PopupMenuItem::new("폴더 열기…")
        .icon(IconName::FolderPlus)
        .on_click(move |_, _, cx| opening.update(cx, Frame::pick_folder));
    if folders.is_empty() {
        return menu.item(open);
    }
    let frame = frame.clone();
    menu.separator().item(open).submenu("목록에서 빼기", window, cx, move |menu, _, _| {
        let note = "대화 기록은 폴더의 .baton에 남아요";
        folders.iter().fold(menu.label(note), |menu, (path, label)| {
            let (frame, path) = (frame.clone(), path.clone());
            menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx| {
                frame.update(cx, |frame, cx| frame.remove_folder(path.clone(), cx));
            }))
        })
    })
}

/// Starts a conversation with a chosen agent.
pub fn agent_menu(frame: &Entity<Frame>, menu: PopupMenu, cx: &App) -> PopupMenu {
    let agents = installed_agents(&frame.read(cx).store.read(cx).state.agents);
    if agents.is_empty() {
        return menu.label("설치된 에이전트가 없어요");
    }
    agents.into_iter().fold(menu.label("새 대화"), |menu, agent| {
        let (frame, id) = (frame.clone(), agent.id.clone());
        menu.item(PopupMenuItem::new(agent.name.clone()).on_click(move |_, _, cx| {
            frame.update(cx, |frame, cx| frame.new_chat(Some(id.clone()), cx));
        }))
    })
}

/// Asks before deleting a conversation.
pub fn confirm_delete(frame: &Entity<Frame>, key: String, window: &mut Window, cx: &mut App) {
    let state = &frame.read(cx).store.read(cx).state;
    let tasks = state.sessions.iter().filter(|s| parent_key(s) == Some(&key)).count();
    let question = match tasks {
        0 => "이 대화를 삭제할까요?".to_owned(),
        n => format!("이 대화와 하위 작업 {n}개를 삭제할까요?"),
    };
    let message = format!("{question} Baton과 에이전트 쪽 기록이 모두 지워지고 되돌릴 수 없어요.");
    let frame = frame.clone();
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let (frame, key) = (frame.clone(), key.clone());
        dialog
            .centered()
            .title("대화 삭제")
            .description(message.clone())
            .confirm()
            .ok_text("삭제")
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("취소")
            .on_ok(move |_, _, cx| {
                frame.update(cx, |frame, cx| frame.delete(&key, cx));
                true
            })
    });
}

pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

/// A square button with one icon, like `.icon-btn`.
pub fn icon_button(id: &'static str, icon: impl Into<Icon>, icon_size: f32, side: f32, cx: &App) -> Trigger {
    let t = tokens(cx);
    let mut button = Trigger::new(id).size(px(side)).rounded(px(8.)).justify_center().text_color(t.muted);
    button.hovered = Some((t.hover.into(), t.text.into()));
    button.child(icon.into().size(px(icon_size)))
}

/// A plain clickable box that can also open a menu; gpui-component's `Button` brings its own look.
#[derive(IntoElement)]
pub struct Trigger {
    id: &'static str,
    base: Stateful<Div>,
    /// Background and text colour under the pointer and while its menu is open.
    pub hovered: Option<(Hsla, Hsla)>,
    tip: Option<SharedString>,
    selected: bool,
}

impl Trigger {
    pub fn new(id: &'static str) -> Self {
        Self { id, base: div().id(id).debug_selector(|| id.into()).flex().flex_none().items_center(), hovered: None, tip: None, selected: false }
    }

    /// Names the button for the pointer and for screen readers.
    pub fn named(mut self, name: impl Into<SharedString>) -> Self {
        let name = name.into();
        self.tip = Some(name.clone());
        self.aria_label(name)
    }
}

impl Styled for Trigger {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for Trigger {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for Trigger {}

impl ParentElement for Trigger {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.base.extend(elements);
    }
}

impl Selectable for Trigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl DropdownMenu for Trigger {}

impl RenderOnce for Trigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let base = self.base.when_some(self.hovered, |base, (background, text)| {
            base.when(self.selected, |base| base.bg(background).text_color(text))
                .hover(move |style| style.bg(background).text_color(text))
        });
        let Some(name) = self.tip else { return base };
        // A press may open a menu, which the name would cover; it comes back when the pointer does.
        let pressed = window.use_keyed_state(self.id, cx, |_, _| false);
        let set = |value: bool| {
            let pressed = pressed.clone();
            move |cx: &mut App| {
                if *pressed.read(cx) != value {
                    pressed.write(cx, value);
                }
            }
        };
        let (press, enter) = (set(true), set(false));
        base.capture_any_mouse_down(move |_, _, cx| press(cx))
            .on_hover(move |over, _, cx| {
                if *over {
                    enter(cx);
                }
            })
            .when(!*pressed.read(cx), |base| base.tooltip(tip(name)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell_demo::sample;
    use std::prelude::v1::test;

    #[test]
    fn folders_with_the_same_name_show_their_parent() {
        let mut state = sample();
        assert_eq!(folder_label("/예시/baton", &state), "baton · 응답 대기");
        state.permissions.clear();
        state.workspaces.push("/다른 곳/baton".into());
        assert_eq!(folder_label("/예시/baton", &state), "baton — 예시");
        assert_eq!(folder_label("/다른 곳/baton", &state), "baton — 다른 곳");
        state.missing.push("/예시/website".into());
        assert_eq!(folder_label("/예시/website", &state), "website · 폴더를 찾을 수 없어요");
    }

    #[test]
    fn every_icon_of_the_frame_is_bundled() {
        let panel = IconName::PanelBottom;
        for icon in [IconName::FolderPlus, IconName::Lock, IconName::Workflow, IconName::Search, IconName::Close, panel] {
            assert!(ShellAssets.load(&icon.path()).unwrap().is_some());
        }
    }
}
