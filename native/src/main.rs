//! Baton's native (GPUI) front end. See README.md.

mod bench;
mod chat_banners;
mod chat_pane;
mod chat_rows;
mod chat_tool;
#[cfg(feature = "snapshot")]
mod dev_script;
mod pending;
mod pickers;
mod question_form;
mod shell;
mod shell_demo;
mod shell_frame;
mod shell_menu;
mod shell_rail;
mod shell_saved;
mod shell_strip;
mod shell_tabs;
mod shell_title;
mod store;
mod store_answer;
mod store_api;
mod store_saver;
mod store_ui;
mod task_card;
mod team_picker;
mod terminal_paint;
mod terminal_panel;
mod terminal_view;
mod terminals;
mod theme;
mod viewer;

fn main() {
    if std::env::args().any(|arg| arg == "--session") {
        return viewer::run();
    }
    // Changes the environment, so it must run before any thread starts.
    baton_core::shell_env::inherit_login_shell_path();
    shell::run();
}
