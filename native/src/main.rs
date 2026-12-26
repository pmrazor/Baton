//! Baton's native (GPUI) front end. See README.md.

// No console window next to the app on Windows; debug builds keep it for their output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod about;
mod bench;
mod chat_banners;
mod chat_heights;
mod chat_pane;
mod chat_rows;
mod chat_search;
mod chat_tool;
mod code;
mod code_brackets;
mod code_diff;
mod code_edit;
mod code_indent;
mod code_lsp;
mod code_text;
mod code_view;
mod code_words;
mod commands;
mod composer;
mod composer_menu;
#[cfg(feature = "snapshot")]
mod dev_script;
mod dialog_keys;
mod edition;
mod ext_host;
mod ext_view;
mod extension_page;
mod extension_dev;
mod extensions_panel;
mod extensions_store;
mod file_icons;
mod file_tree;
mod file_tree_rows;
mod folder_banners;
mod fuzzy;
mod git_graph;
mod git_model;
mod git_panel;
mod history;
mod history_panel;
mod import_dialog;
mod import_offer;
mod korean;
mod lsp;
mod mcp_edit;
mod move_in;
mod move_in_ui;
mod notify;
mod panel_views;
mod panes;
mod pending;
mod pickers;
mod prefs;
mod problems_view;
mod question_form;
mod quick_open;
mod quick_open_rows;
mod recent_folders;
mod run_commands;
mod run_dialog;
mod search_panel;
mod settings;
mod settings_accounts;
mod settings_agents;
mod settings_extensions;
mod settings_look;
mod settings_mcp;
mod settings_mcp_form;
mod settings_move;
mod settings_notify;
mod settings_teams;
mod shell;
mod shell_demo;
mod shell_frame;
mod shell_menu;
mod shell_menus;
mod shell_rail;
mod shell_saved;
mod shell_strip;
mod shell_tabs;
mod shell_title;
mod side_ui;
mod store;
mod store_answer;
mod store_api;
mod store_saver;
mod store_ui;
mod task_card;
mod team_edit;
mod team_picker;
mod terminal_paint;
mod terminal_panel;
mod terminal_view;
mod terminals;
mod theme;
mod themes;
mod toast;
mod update;
mod usage_ring;
mod viewer;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--extension-host") {
        baton_ext::host::run();
    }
    #[cfg(target_os = "macos")]
    theme::antialias_text();
    if std::env::args().any(|arg| arg == "--session") {
        return viewer::run();
    }
    // Changes the environment, so it must run before any thread starts.
    baton_core::shell_env::inherit_login_shell_path();
    shell::run();
}
