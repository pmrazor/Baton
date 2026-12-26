//! The Tauri front end: hosts `baton_core` and exposes it to the webview.

mod commands;
mod external_links;
#[cfg(target_os = "macos")]
mod app_menu;
#[cfg(target_os = "macos")]
mod traffic_lights;

use std::sync::Arc;

use baton_core::terminal::Terminals;
use baton_core::{Core, Dirs, EventSink};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager};

/// Backend events become Tauri events with the same name and payload.
struct TauriSink(AppHandle);

impl EventSink for TauriSink {
    fn emit(&self, event: &str, payload: Value) {
        let _ = self.0.emit(event, payload);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    baton_core::shell_env::inherit_login_shell_path();

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_notification::init());
    #[cfg(target_os = "macos")]
    let builder = builder.menu(app_menu::build).on_menu_event(app_menu::handle_event);
    builder
        .setup(|app| {
            let dirs = Dirs { config: app.path().app_config_dir()?, data: app.path().app_data_dir()? };
            let core = baton_core::start(
                dirs,
                env!("CARGO_PKG_VERSION"),
                Arc::new(TauriSink(app.handle().clone())),
                tauri::async_runtime::handle().inner().clone(),
                baton_core::Options::default(),
            )?;
            app.manage(core);
            // Last: the page may invoke commands as soon as the window exists.
            external_links::create_main_window(app.handle())?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::guide::guide_status,
            commands::migrate::migrate_scan,
            commands::migrate::migrate_orphans,
            commands::migrate::migrate_apply,
            commands::guide::set_guide_mode,
            commands::window::set_pro_title_bar,
            commands::window::set_recent_folders,
            commands::window::save_ui_settings,
            commands::agents::list_agents,
            commands::agents::app_install_kind,
            commands::agents::agents_config_path,
            commands::agents::agent_cli_info,
            commands::agents::set_agent_use_system_cli,
            commands::agents::adapter_info,
            commands::agents::adapter_check,
            commands::agents::adapter_update,
            commands::mcp::mcp_list,
            commands::mcp::mcp_save,
            commands::mcp::mcp_check,
            commands::mcp::mcp_agent_support,
            commands::mcp::mcp_agent_own_servers,
            commands::mcp::mcp_parse_toml,
            commands::chat::new_session,
            commands::chat::resume_session,
            commands::tasks::new_lead_session,
            commands::tasks::resume_lead_session,
            commands::tasks::task_note,
            commands::tasks::inbox_push,
            commands::tasks::inbox_remove,
            commands::tasks::inbox_take,
            commands::tasks::set_lead_team,
            commands::tasks::handoff_lead,
            commands::chat::list_agent_sessions,
            commands::chat::import_session,
            commands::chat::switch_mode,
            commands::tasks::merge_task,
            commands::tasks::task_changes,
            commands::chat::missing_paths,
            commands::chat::delete_agent_session,
            commands::tasks::discard_task,
            commands::tasks::list_unmerged,
            commands::tasks::apply_unmerged,
            commands::tasks::delete_unmerged,
            commands::agents::agent_options,
            commands::teams::list_teams,
            commands::teams::save_team,
            commands::teams::delete_team,
            commands::teams::teams_export,
            commands::teams::teams_import_read,
            commands::chat::send_prompt,
            commands::chat::cancel_prompt,
            commands::tasks::reassign_task,
            commands::chat::respond_permission,
            commands::chat::respond_elicitation,
            commands::chat::set_config_option,
            commands::chat::set_mode,
            commands::agents::stop_agent,
            commands::accounts::open_login_terminal,
            commands::agents::refresh_agents,
            commands::attachments::save_attachment,
            commands::attachments::allow_previews,
            commands::attachments::open_attachment,
            commands::agents::install_agent,
            commands::accounts::login_profile,
            commands::accounts::list_profiles,
            commands::accounts::create_profile,
            commands::accounts::rename_profile,
            commands::accounts::delete_profile,
            commands::history::save_session,
            commands::history::load_sessions,
            commands::history::delete_session,
            commands::terminal::terminal_open,
            commands::terminal::terminal_write,
            commands::terminal::terminal_resize,
            commands::terminal::terminal_close,
            commands::terminal::terminal_list,
            commands::files::fs_list,
            commands::extensions::ext_fetch_registry,
            commands::extensions::ext_install,
            commands::extensions::ext_uninstall,
            commands::extensions::ext_set_enabled,
            commands::extensions::ext_list_installed,
            commands::extensions::ext_read_file,
            commands::files::fs_read,
            commands::files::fs_write,
            commands::files::fs_stat,
            commands::files::fs_create_file,
            commands::files::fs_create_dir,
            commands::files::fs_rename,
            commands::files::fs_copy,
            commands::files::fs_trash,
            commands::search::search_text,
            commands::search::list_files,
            commands::git::git_status,
            commands::git::git_stage,
            commands::git::git_unstage,
            commands::git::git_discard,
            commands::git::git_commit,
            commands::git::git_branches,
            commands::git::git_checkout,
            commands::git::git_fetch,
            commands::git::git_pull,
            commands::git::git_push,
            commands::git::git_init,
            commands::git::git_log,
            commands::git::git_commit_files,
            commands::git::git_diff_commit_texts,
            commands::git::git_branch_at,
            commands::git::git_refs_stamp,
            commands::git::git_diff_texts,
            commands::git::git_blame,
        ])
        .build(tauri::generate_context!())
        .expect("error while running Baton")
        .run(|app, event| {
            // Shells in the terminal tab end with the app.
            if let tauri::RunEvent::Exit = event {
                app.state::<Core>().state::<Terminals>().kill_all();
            }
        });
}

#[cfg(test)]
mod tests {
    use tauri_plugin_updater::RemoteRelease;

    /// Baton 0.3 (`native/`) is installed by this app's updater, so its manifest must be readable here. The file is
    /// also what `scripts/native-manifest.test.ts` expects `scripts/native-manifest.mjs` to write.
    #[test]
    fn updater_accepts_the_native_release_manifest() {
        let json = include_str!("../../scripts/fixtures/native-shipping-latest.json");
        let release: RemoteRelease = serde_json::from_str(json).unwrap();
        assert!(release.version > env!("CARGO_PKG_VERSION").parse().unwrap());

        for (target, file) in [
            ("darwin-aarch64", "Baton_aarch64.app.tar.gz"),
            ("windows-x86_64", "Baton_0.3.0_x64-setup.exe"),
            ("linux-x86_64", "Baton_0.3.0_amd64.AppImage"),
        ] {
            let url = format!("https://github.com/Baton-IDE/Baton/releases/download/v0.3.0/{file}");
            assert_eq!(release.download_url(target).unwrap().as_str(), url);
            assert!(!release.signature(target).unwrap().is_empty());
        }
        // Installs from a .deb or .rpm must not find a package here: the updater would try to install it.
        assert!(release.download_url("linux-x86_64-deb").is_err());
        assert!(release.download_url("linux-x86_64-rpm").is_err());
    }
}
