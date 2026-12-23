//! macOS application menu bar: keeps Tauri's default menu and prepends
//! Baton's File menu actions, emitting `app-menu` with frontend command ids.

use tauri::menu::{Menu, MenuEvent, MenuItem, MenuItemKind, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Runtime};

const EVENT_NAME: &str = "app-menu";
const NEW_CHAT_ID: &str = "chat.new";
const OPEN_FOLDER_ID: &str = "workspace.add";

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
    let separator = PredefinedMenuItem::separator(app)?;

    if let Some(file) = find_file_submenu(&menu)? {
        file.prepend_items(&[&new_chat, &open_folder, &separator])?;
    } else {
        let close = PredefinedMenuItem::close_window(app, None)?;
        let file = Submenu::with_items(app, "File", true, &[&new_chat, &open_folder, &separator, &close])?;
        menu.insert(&file, 1)?;
    }

    Ok(menu)
}

fn command_id(menu_id: &str) -> Option<&'static str> {
    match menu_id {
        NEW_CHAT_ID => Some(NEW_CHAT_ID),
        OPEN_FOLDER_ID => Some(OPEN_FOLDER_ID),
        _ => None,
    }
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
    }

    #[test]
    fn ignores_unknown_and_predefined_menu_ids() {
        assert_eq!(command_id(""), None);
        assert_eq!(command_id("1"), None);
        assert_eq!(command_id("other"), None);
    }
}
