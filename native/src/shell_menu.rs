//! Menus, dialogs, keyboard shortcuts and the small controls the parts of the window share.

use std::borrow::Cow;

use baton_model::{AppState, installed_agents};
use gpui::{prelude::*, *};
use gpui_component::{
    Icon, Selectable, WindowExt as _,
    button::ButtonVariant,
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
};
use gpui_kit_assets::{Assets, IconName, icon_assets};

use crate::{
    about::OpenAbout,
    code::Doc,
    dialog_keys,
    import_dialog::{self, OpenImport},
    panes::GroupId,
    quick_open,
    recent_folders::{self, RecentFolder},
    settings::{self, OpenSettings, SettingsTab},
    shell_frame::{Frame, PanelTab, RunAction, SideView},
    shell_tabs::{base_name, home, parent_key, waiting_keys},
    terminal_panel::Close,
    theme::tokens,
};

actions!(baton_shell, [
    NewChat, OpenFolder, ClearRecentFolders, CloseTab, GoBack, GoForward, TogglePanel, ToggleSide,
    ShowFiles, ShowSearch, ShowGit, ShowExtensions, QuickOpen, OpenCommands, SearchChats, OpenAppearance, OpenTerminal,
    OpenGitHub, CheckUpdate, ShowProblems, GoToSymbol, SearchSymbols, ManageRunCommands, Quit
]);

#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = baton_shell, no_json)]
pub struct OpenRecentFolder {
    pub path: String,
}

icon_assets!(
    ExtraIcons,
    [
        ArrowDownToLine,
        ArrowLeftRight,
        ArrowUpFromLine,
        Atom,
        Blocks,
        Bot,
        Braces,
        ChevronsDownUp,
        Clock,
        CloudDownload,
        Columns2,
        Download,
        FileBraces,
        FileCodeCorner,
        FileDiff,
        FilePen,
        FilePlus,
        Files,
        Film,
        FolderPlus,
        GitBranch,
        GitCommitHorizontal,
        Image,
        Layers,
        ListChecks,
        LoaderCircle,
        Lock,
        LogIn,
        MessageCircleQuestionMark,
        MessageSquare,
        PanelBottom,
        PanelRight,
        Paperclip,
        Pencil,
        Plug,
        RefreshCw,
        Regex,
        Replace,
        ReplaceAll,
        Rows2,
        ShieldCheck,
        SlidersHorizontal,
        Tally1,
        Terminal,
        TextWrap,
        Trash,
        Upload,
        Users,
        WholeWord,
        Workflow,
        Wrench
    ]
);

/// The app's logo, one colour (tinted by `text_color`), shown where no document is open.
pub const LOGO: &str = "baton/logo.svg";

/// gpui-component's icons plus the ones only the window frame uses, and the logo.
pub struct ShellAssets;

impl AssetSource for ShellAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/logo.svg"))));
        }
        match ExtraIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        if LOGO.starts_with(path) {
            paths.push(LOGO.into());
        }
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

pub fn side_toggle_label() -> &'static str {
    if MAC { "사이드바 토글 (⌘B)" } else { "사이드바 토글 (Ctrl+B)" }
}

pub fn quick_open_label() -> &'static str {
    if MAC { "파일과 대화 찾기 (⌘P)" } else { "파일과 대화 찾기 (Ctrl+P)" }
}

pub fn side_label(view: &SideView) -> &'static str {
    match view {
        SideView::Files if MAC => "익스플로러 (⇧⌘E)",
        SideView::Files => "익스플로러 (Ctrl+Shift+E)",
        SideView::Search if MAC => "찾기 (⇧⌘F)",
        SideView::Search => "찾기 (Ctrl+Shift+F)",
        SideView::Git if MAC => "깃 (⇧⌘G)",
        SideView::Git => "깃 (Ctrl+Shift+G)",
        SideView::History => "히스토리",
        SideView::Extensions if MAC => "확장 (⇧⌘X)",
        SideView::Extensions => "확장 (Ctrl+Shift+X)",
        SideView::Extension(_) => "확장",
    }
}

/// Runs something on the window once the key press or menu that asked for it is done with it.
fn in_window(cx: &mut App, run: impl FnOnce(&mut Window, &mut App) + 'static) {
    let Some(window) = cx.windows().first().copied() else { return };
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| run(window, cx));
    });
}

/// Registers the shortcuts, what they do, and the application menus.
pub fn install(frame: &Entity<Frame>, cx: &mut App) {
    install_with(frame, crate::shell_menus::has_menu_bar(), cx);
}

pub fn install_with(frame: &Entity<Frame>, in_window_menu_bar: bool, cx: &mut App) {
    dialog_keys::install(cx);
    fn on<A: Action>(frame: &Entity<Frame>, cx: &mut App, run: fn(&mut Frame, &mut Context<Frame>)) {
        let frame = frame.downgrade();
        cx.on_action(move |_: &A, cx| {
            let _ = frame.update(cx, run);
        });
    }
    on::<NewChat>(frame, cx, |frame, cx| frame.new_chat(None, cx));
    on::<OpenFolder>(frame, cx, Frame::pick_folder);
    on::<ClearRecentFolders>(frame, cx, Frame::clear_recent_folders);
    on::<CloseTab>(frame, cx, Frame::close_shown);
    on::<GoBack>(frame, cx, |frame, cx| frame.step(true, cx));
    on::<TogglePanel>(frame, cx, Frame::toggle_panel);
    on::<GoForward>(frame, cx, |frame, cx| frame.step(false, cx));
    on::<ToggleSide>(frame, cx, Frame::toggle_side);
    on::<ShowFiles>(frame, cx, |frame, cx| frame.go_to_side(SideView::Files, cx));
    on::<ShowSearch>(frame, cx, |frame, cx| frame.go_to_side(SideView::Search, cx));
    on::<ShowGit>(frame, cx, |frame, cx| frame.go_to_side(SideView::Git, cx));
    on::<ShowExtensions>(frame, cx, |frame, cx| frame.go_to_side(SideView::Extensions, cx));
    on::<OpenTerminal>(frame, cx, |frame, cx| frame.open_panel(PanelTab::Terminal, cx));
    on::<ShowProblems>(frame, cx, |frame, cx| frame.open_panel(PanelTab::Problems, cx));
    on::<ManageRunCommands>(frame, cx, |_, cx| cx.emit(RunAction::Manage));
    on::<CheckUpdate>(frame, cx, |frame, cx| frame.updates.update(cx, |updates, cx| updates.check(true, cx)));
    let recent_frame = frame.downgrade();
    cx.on_action(move |action: &OpenRecentFolder, cx| {
        let _ = recent_frame.update(cx, |frame, cx| frame.open_recent_folder(action.path.clone(), cx));
    });
    cx.on_action(|_: &OpenGitHub, cx| cx.open_url(crate::about::REPO_URL));
    fn on_settings<A: Action>(frame: &Entity<Frame>, tab: SettingsTab, cx: &mut App) {
        let frame = frame.downgrade();
        cx.on_action(move |_: &A, cx| {
            let Some(frame) = frame.upgrade() else { return };
            in_window(cx, move |window, cx| settings::open(&frame, tab, window, cx));
        });
    }
    on_settings::<OpenSettings>(frame, SettingsTab::default(), cx);
    on_settings::<OpenAppearance>(frame, SettingsTab::Look, cx);
    on_settings::<OpenAbout>(frame, SettingsTab::About, cx);
    let importing = frame.downgrade();
    cx.on_action(move |_: &OpenImport, cx| {
        let Some(frame) = importing.upgrade() else { return };
        in_window(cx, move |window, cx| import_dialog::open(&frame, window, cx));
    });
    /// Opens the quick-open box with this typed.
    fn on_box<A: Action>(frame: &Entity<Frame>, start: &'static str, cx: &mut App) {
        let frame = frame.downgrade();
        cx.on_action(move |_: &A, cx| {
            let Some(frame) = frame.upgrade() else { return };
            in_window(cx, move |window, cx| quick_open::open(&frame, start, window, cx));
        });
    }
    on_box::<QuickOpen>(frame, "", cx);
    on_box::<OpenCommands>(frame, ">", cx);
    on_box::<SearchChats>(frame, "#", cx);
    on_box::<GoToSymbol>(frame, "@", cx);
    on_box::<SearchSymbols>(frame, "%", cx);
    let quitting = frame.downgrade();
    cx.on_action(move |_: &Quit, cx| match quitting.upgrade() {
        Some(frame) if !unsaved(&frame, None, cx).is_empty() => in_window(cx, move |window, cx| {
            window.activate_window();
            may_discard(&frame, None, window, cx, |cx| cx.quit());
        }),
        _ => cx.quit(),
    });

    // `KeyBinding::new` doesn't know `secondary-`, so the modifier is chosen here.
    let [new, open, close, panel, quit] =
        if MAC { ["cmd-n", "cmd-o", "cmd-w", "cmd-j", "cmd-q"] } else { ["ctrl-n", "ctrl-o", "ctrl-w", "ctrl-j", "ctrl-q"] };
    cx.bind_keys([
        KeyBinding::new(new, NewChat, None),
        KeyBinding::new(open, OpenFolder, None),
        KeyBinding::new(close, CloseTab, None),
        KeyBinding::new(panel, TogglePanel, None),
        KeyBinding::new(quit, Quit, None),
        KeyBinding::new(if MAC { "cmd-," } else { "ctrl-," }, OpenSettings, None),
    ]);
    let [side, files, search, git, find] = if MAC {
        ["cmd-b", "cmd-shift-e", "cmd-shift-f", "cmd-shift-g", "cmd-p"]
    } else {
        ["ctrl-b", "ctrl-shift-e", "ctrl-shift-f", "ctrl-shift-g", "ctrl-p"]
    };
    cx.bind_keys([
        KeyBinding::new(side, ToggleSide, None),
        KeyBinding::new(files, ShowFiles, None),
        KeyBinding::new(search, ShowSearch, None),
        KeyBinding::new(git, ShowGit, None),
        KeyBinding::new(if MAC { "cmd-shift-x" } else { "ctrl-shift-x" }, ShowExtensions, None),
        KeyBinding::new(find, QuickOpen, None),
        KeyBinding::new(if MAC { "cmd-shift-p" } else { "ctrl-shift-p" }, OpenCommands, None),
        KeyBinding::new(if MAC { "cmd-shift-h" } else { "ctrl-shift-h" }, SearchChats, None),
        KeyBinding::new(if MAC { "cmd-shift-m" } else { "ctrl-shift-m" }, ShowProblems, None),
        KeyBinding::new(if MAC { "cmd-shift-o" } else { "ctrl-shift-o" }, GoToSymbol, None),
        KeyBinding::new(if MAC { "cmd-t" } else { "ctrl-t" }, SearchSymbols, None),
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
    crate::file_tree::bind_keys(cx);
    crate::ext_view::bind_keys(cx);
    crate::code_view::bind_keys(cx);
    crate::shell_menus::bind_keys(cx);
    crate::shell_menus::install(frame, in_window_menu_bar, cx);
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

fn recent_submenu(
    frame: &Entity<Frame>,
    recent: Vec<RecentFolder>,
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    if recent.is_empty() {
        // Plain disabled item: gpui-component 0.13.0 opens disabled submenus on hover.
        return menu.item(PopupMenuItem::new("최근 폴더 열기").disabled(true));
    }
    let frame = frame.clone();
    menu.submenu("최근 폴더 열기", window, cx, move |menu, _, _| {
        let menu = recent.iter().fold(menu.max_w(px(480.)), |menu, entry| {
            let (frame, path) = (frame.clone(), entry.path.clone());
            menu.item(PopupMenuItem::new(entry.label.clone()).on_click(move |_, _, cx| {
                frame.update(cx, |frame, cx| frame.open_recent_folder(path.clone(), cx));
            }))
        });
        let clearing = frame.clone();
        menu.separator().item(PopupMenuItem::new("최근 기록 지우기").on_click(move |_, _, cx| {
            clearing.update(cx, Frame::clear_recent_folders);
        }))
    })
}

/// Switch, open or remove folders.
pub fn folder_menu(frame: &Entity<Frame>, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let state = &frame.read(cx).store.read(cx).state;
    let current = state.workspace.clone();
    let folders: Vec<_> = state.workspaces.iter().map(|path| (path.clone(), folder_label(path, state))).collect();
    let recent = recent_folders::items(current.as_deref(), cx);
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
        return recent_submenu(frame, recent, menu.item(open), window, cx);
    }
    let menu = recent_submenu(frame, recent, menu.separator().item(open), window, cx);
    let frame = frame.clone();
    menu.submenu("목록에서 빼기", window, cx, move |menu, _, _| {
        let note = "대화 기록은 폴더의 .baton에 남아요";
        folders.iter().fold(menu.label(note), |menu, (path, label)| {
            let (frame, path) = (frame.clone(), path.clone());
            menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, window, cx| {
                let (removing, removed) = (frame.clone(), path.clone());
                let remove = move |cx: &mut App| removing.update(cx, |frame, cx| frame.remove_folder(removed.clone(), cx));
                if may_discard(&frame, Some(&path), window, cx, remove.clone()) {
                    remove(cx);
                }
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

/// The names of the files with unsaved changes, in one folder or in all.
fn unsaved(frame: &Entity<Frame>, folder: Option<&str>, cx: &App) -> Vec<String> {
    let code = frame.read(cx).code.read(cx);
    let lost = code.all().filter(|(path, open)| open.dirty && folder.is_none_or(|folder| folder == *path));
    lost.map(|(_, open)| base_name(&open.doc.path).to_owned()).collect()
}

fn unsaved_message(names: &[String]) -> Option<String> {
    let more = names.len().saturating_sub(3);
    let mut note = names[..names.len() - more].join(", ");
    if more > 0 {
        note += &format!(" 외 {more}개");
    }
    (!names.is_empty()).then(|| note + " 파일에서 고친 내용이 사라져요.")
}

/// What closing would lose, if anything.
pub fn unsaved_note(frame: &Entity<Frame>, folder: Option<&str>, cx: &App) -> Option<String> {
    unsaved_message(&unsaved(frame, folder, cx))
}

/// Asks before discarding `names`, unless none are unsaved or another dialog is already open.
pub fn confirm_discard(
    frame: &Entity<Frame>,
    names: &[String],
    window: &mut Window,
    cx: &mut App,
    then: impl Fn(&mut App) + 'static,
) -> bool {
    let Some(message) = unsaved_message(names) else { return true };
    if frame.read(cx).asking {
        return false;
    }
    frame.update(cx, |frame, _| frame.asking = true);
    let (frame, then) = (frame.clone(), std::rc::Rc::new(then));
    window.defer(cx, move |window, cx| {
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (closed, then) = (frame.clone(), then.clone());
            dialog
                .centered()
                .title("저장하지 않은 파일이 있어요")
                .description(message.clone())
                .confirm()
                .ok_text("저장하지 않고 닫기")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("취소")
                .on_ok(move |_, _, cx| {
                    then(cx);
                    true
                })
                .on_close(move |_, _, cx| closed.update(cx, |frame, _| frame.asking = false))
        });
    });
    false
}

/// Whether nothing unsaved would be lost, in one folder or in all. Otherwise asks, and runs `then`
/// if the user agrees.
pub fn may_discard(
    frame: &Entity<Frame>,
    folder: Option<&str>,
    window: &mut Window,
    cx: &mut App,
    then: impl Fn(&mut App) + 'static,
) -> bool {
    confirm_discard(frame, &unsaved(frame, folder, cx), window, cx, then)
}

/// Closes the documents `what` selects around `doc` (within `group` if given, else the whole folder).
/// One dirty file uses `CodeEvent::AskClose`; several close the clean ones at once and ask once for the unsaved ones.
pub fn close_docs_in(frame: &Entity<Frame>, group: Option<GroupId>, doc: &Doc, what: Close, window: &mut Window, cx: &mut App) {
    let Some((folder, targets)) = frame.read(cx).closing_docs_in(group, doc, what, cx) else { return };
    if targets.is_empty() {
        return;
    }
    let code = frame.read(cx).code.clone();
    if targets.len() == 1 {
        if targets[0].dirty && frame.read(cx).asking {
            return;
        }
        let target = targets[0].doc.clone();
        code.update(cx, |code, cx| code.close(&target, cx));
        return;
    }
    let (mut clean, mut dirty) = (Vec::new(), Vec::new());
    for open in targets {
        if open.dirty { dirty.push(open.doc) } else { clean.push(open.doc) }
    }
    if !dirty.is_empty() && frame.read(cx).asking {
        return;
    }
    let prefer = (!matches!(what, Close::One | Close::All)).then(|| doc.clone());
    if !clean.is_empty() {
        frame.update(cx, |frame, cx| frame.close_docs_now(&folder, group, &clean, prefer.as_ref(), cx));
    }
    if dirty.is_empty() {
        return;
    }
    let names: Vec<String> = dirty.iter().map(|doc| base_name(&doc.path).to_owned()).collect();
    let closing_frame = frame.clone();
    confirm_discard(frame, &names, window, cx, move |cx| {
        closing_frame.update(cx, |frame, cx| frame.close_docs_now(&folder, group, &dirty, prefer.as_ref(), cx));
    });
}

/// Closes the documents `what` selects around `doc` in the whole folder.
#[cfg(test)]
pub fn close_docs(frame: &Entity<Frame>, doc: &Doc, what: Close, window: &mut Window, cx: &mut App) {
    close_docs_in(frame, None, doc, what, window, cx);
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
pub fn icon_button(id: impl Into<ElementId>, icon: impl Into<Icon>, icon_size: f32, side: f32, cx: &App) -> Trigger {
    let t = tokens(cx);
    let mut button = Trigger::new(id).size(px(side)).rounded(px(8.)).justify_center().text_color(t.muted);
    button.hovered = Some((t.hover.into(), t.text.into()));
    button.child(icon.into().size(px(icon_size)))
}

/// A plain clickable box that can also open a menu; gpui-component's `Button` brings its own look.
#[derive(IntoElement)]
pub struct Trigger {
    id: ElementId,
    base: Stateful<Div>,
    /// Background and text colour under the pointer and while its menu is open.
    pub hovered: Option<(Hsla, Hsla)>,
    tip: Option<SharedString>,
    selected: bool,
}

impl Trigger {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        let selector = id.to_string();
        Self {
            id: id.clone(),
            base: div().id(id).debug_selector(move || selector.clone()).flex().flex_none().items_center(),
            hovered: None,
            tip: None,
            selected: false,
        }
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
    fn unsaved_message_summarises_names() {
        let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(unsaved_message(&names(&[])), None);
        assert_eq!(unsaved_message(&names(&["a.rs"])).as_deref(), Some("a.rs 파일에서 고친 내용이 사라져요."));
        assert_eq!(unsaved_message(&names(&["a.rs", "b.rs"])).as_deref(), Some("a.rs, b.rs 파일에서 고친 내용이 사라져요."));
        assert_eq!(
            unsaved_message(&names(&["a.rs", "b.rs", "c.rs"])).as_deref(),
            Some("a.rs, b.rs, c.rs 파일에서 고친 내용이 사라져요.")
        );
        assert_eq!(
            unsaved_message(&names(&["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"])).as_deref(),
            Some("a.rs, b.rs, c.rs 외 2개 파일에서 고친 내용이 사라져요.")
        );
    }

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
    fn the_logo_is_bundled() {
        let logo = ShellAssets.load(LOGO).unwrap().expect("logo missing");
        assert!(logo.starts_with(b"<svg"));
        assert!(ShellAssets.list("baton/").unwrap().iter().any(|path| path.as_ref() == LOGO));
    }

    #[test]
    fn every_icon_of_the_frame_is_bundled() {
        for icon in [
            IconName::ArrowDown,
            IconName::ArrowDownToLine,
            IconName::ArrowLeft,
            IconName::Pencil,
            IconName::Upload,
            IconName::ArrowLeftRight,
            IconName::ArrowUp,
            IconName::ArrowUpFromLine,
            IconName::Atom,
            IconName::Bot,
            IconName::Check,
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::ChevronUp,
            IconName::Clock,
            IconName::Close,
            IconName::Copy,
            IconName::Download,
            IconName::ExternalLink,
            IconName::File,
            IconName::FileBraces,
            IconName::FileCodeCorner,
            IconName::FileDiff,
            IconName::FilePen,
            IconName::FileText,
            IconName::Files,
            IconName::Film,
            IconName::FolderPlus,
            IconName::GitBranch,
            IconName::GitCommitHorizontal,
            IconName::Globe,
            IconName::Image,
            IconName::Layers,
            IconName::ListChecks,
            IconName::LoaderCircle,
            IconName::Lock,
            IconName::LogIn,
            IconName::MessageCircleQuestionMark,
            IconName::MessageSquare,
            IconName::PanelBottom,
            IconName::PanelLeft,
            IconName::PanelRight,
            IconName::Settings,
            IconName::Folder,
            IconName::Paperclip,
            IconName::Play,
            IconName::Plug,
            IconName::Plus,
            IconName::RefreshCw,
            IconName::Regex,
            IconName::Search,
            IconName::ShieldCheck,
            IconName::SlidersHorizontal,
            IconName::Square,
            IconName::Terminal,
            IconName::TextWrap,
            IconName::Trash,
            IconName::TriangleAlert,
            IconName::Users,
            IconName::WholeWord,
            IconName::Workflow,
            IconName::Wrench,
        ] {
            assert!(ShellAssets.load(&icon.path()).unwrap().is_some(), "{icon:?} missing");
        }
    }
}
