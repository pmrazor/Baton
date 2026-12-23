//! macOS application menu bar: keeps Tauri's default menu and prepends
//! Baton's File menu actions, emitting `app-menu` with frontend command ids.

use baton_core::ops::RecentFolder;
use tauri::menu::{Menu, MenuEvent, MenuItem, MenuItemKind, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Manager, Runtime};

const EVENT_NAME: &str = "app-menu";
const NEW_CHAT_ID: &str = "chat.new";
const OPEN_FOLDER_ID: &str = "workspace.add";
/// Followed by the folder's path.
const RECENT_PREFIX: &str = "workspace.recent:";
const CLEAR_RECENT_ID: &str = "workspace.clearRecent";

/// The "최근 폴더 열기" submenu, kept to replace its items.
struct RecentMenu<R: Runtime>(Submenu<R>);

fn find_file_submenu<R: Runtime>(menu: &Menu<R>) -> tauri::Result<Option<Submenu<R>>> {
    for item in menu.items()? {
        let MenuItemKind::Submenu(sub) = item else { continue };
        if sub.text()? == "File" {
            return Ok(Some(sub));
        }
    }
    Ok(None)
}

pub fn build<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let menu = Menu::default(app)?;
    let new_chat = MenuItem::with_id(app, NEW_CHAT_ID, "새 대화", true, None::<&str>)?;
    let open_folder = MenuItem::with_id(app, OPEN_FOLDER_ID, "폴더 열기…", true, Some("Cmd+O"))?;
    // Disabled until the front end fills it.
    let recent = Submenu::new(app, "최근 폴더 열기", false)?;
    let separator = PredefinedMenuItem::separator(app)?;

    if let Some(file) = find_file_submenu(&menu)? {
        file.prepend_items(&[&new_chat, &open_folder, &recent, &separator])?;
    } else {
        let close = PredefinedMenuItem::close_window(app, None)?;
        let file = Submenu::with_items(app, "File", true, &[&new_chat, &open_folder, &recent, &separator, &close])?;
        menu.insert(&file, 1)?;
    }
    app.manage(RecentMenu(recent));

    Ok(menu)
}

/// Replaces the items of "최근 폴더 열기". Call on the main thread.
pub fn set_recent_folders<R: Runtime>(app: &AppHandle<R>, folders: &[RecentFolder]) -> tauri::Result<()> {
    let Some(menu) = app.try_state::<RecentMenu<R>>() else { return Ok(()) };
    let submenu = &menu.0;
    for item in submenu.items()? {
        submenu.remove(&item)?;
    }
    for folder in folders {
        let id = format!("{RECENT_PREFIX}{}", folder.path);
        submenu.append(&MenuItem::with_id(app, id, menu_text(&folder.label), folder.enabled, None::<&str>)?)?;
    }
    if !folders.is_empty() {
        submenu.append(&PredefinedMenuItem::separator(app)?)?;
        submenu.append(&MenuItem::with_id(app, CLEAR_RECENT_ID, "최근 기록 지우기", true, None::<&str>)?)?;
    }
    submenu.set_enabled(!folders.is_empty())
}

/// A single `&` marks a mnemonic and is dropped from menu text.
fn menu_text(label: &str) -> String {
    label.replace('&', "&&")
}

fn command_id(menu_id: &str) -> Option<&str> {
    let known = matches!(menu_id, NEW_CHAT_ID | OPEN_FOLDER_ID | CLEAR_RECENT_ID)
        || menu_id.strip_prefix(RECENT_PREFIX).is_some_and(|path| !path.is_empty());
    known.then_some(menu_id)
}

pub fn handle_event<R: Runtime>(app: &AppHandle<R>, event: MenuEvent) {
    if let Some(cmd) = command_id(event.id().as_ref()) {
        let _ = app.emit(EVENT_NAME, cmd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_menu_ids_to_commands() {
        assert_eq!(command_id("chat.new"), Some("chat.new"));
        assert_eq!(command_id("workspace.add"), Some("workspace.add"));
        assert_eq!(command_id("workspace.clearRecent"), Some("workspace.clearRecent"));
    }

    #[test]
    fn passes_recent_folder_ids_through_with_any_path() {
        for id in ["workspace.recent:/Users/a b/R&D: 새 폴더", r"workspace.recent:C:\work\app"] {
            assert_eq!(command_id(id), Some(id));
        }
        assert_eq!(command_id("workspace.recent:"), None);
    }

    #[test]
    fn keeps_ampersands_in_menu_text() {
        assert_eq!(menu_text("R&D"), "R&&D");
    }

    #[test]
    fn ignores_unknown_and_predefined_menu_ids() {
        assert_eq!(command_id(""), None);
        assert_eq!(command_id("1"), None);
        assert_eq!(command_id("other"), None);
    }
}
