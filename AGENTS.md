# Baton — project guide for coding agents

## What Baton is
Tauri 2 + Rust + React/TypeScript desktop app (macOS/Windows/Linux) that runs several coding agents
(Claude Code, Codex, Antigravity, DeepSeek `dsh`) as ACP (Agent Client Protocol) child processes and gives
them one workspace UI: chat, file tree + CodeMirror editor, git panel, search, terminals.
"Agent mode": a lead agent delegates tasks to team members through Baton's own MCP server; each
file-writing task runs in its own git worktree and is merged back by Baton.

## Layout
Backend `src-tauri/` is a cargo workspace (`Cargo.lock` and `target` live there) of two crates:
- `baton` (lib `baton_lib`, `src-tauri/src/`) — the Tauri front end, and only it: everything that touches tauri or its plugins.
  - `lib.rs` — `run()`: plugins, `setup` (calls `baton_core::start`, manages the `Core`), `TauriSink` (backend events →
    `app.emit`), exit handler, and the `generate_handler![…]` list (every command must be registered there). `main.rs` only calls into it.
  - `commands/` — all `#[tauri::command]` wrappers, one file per area (`agents`, `chat`, `tasks`, `teams`, `accounts`, `mcp`,
    `files`, `git`, …). No logic: they pass their arguments to core. `commands/agents.rs` also has `app_install_kind`
    (`appimage` / `package` (deb/rpm/pacman) / `bundle` (macOS/Windows) for the updater); `commands/attachments.rs` owns the
    asset-protocol preview scope and opening files.
  - `external_links.rs` — creates the main window (config has `create: false`, also in `tauri.windows.conf.json`) with navigation/new-window guards: app content loads, web/mailto/tel links open in the system browser, everything else is blocked.
  - `app_menu.rs` — macOS-only (`#[cfg(target_os = "macos")]`) menu bar built from `tauri::menu::Menu::default`; prepends "새 대화", "폴더 열기…" (`Cmd+O`), the "최근 폴더 열기" submenu + separator to the `File` submenu and emits `app-menu` with frontend command ids (`chat.new`, `workspace.add`, `workspace.recent:<path>`, `workspace.clearRecent`). The submenu is kept in managed state; command `set_recent_folders` (`commands/window.rs`) replaces its items.
  - `traffic_lights.rs` — macOS-only: places the traffic lights per UI mode (simple: `trafficLightPosition` from the config, pro: `PRO`) and again whenever AppKit lays the title bar out; the window is built without a position because tao/wry would keep re-applying it. Command `set_pro_title_bar` (`commands/window.rs`), called from `App.tsx`.
  - `examples/` — `acp_smoke`, `usage_probe` (terminal probes, built on core).
- `baton-core` (lib `baton_core`, `src-tauri/crates/core/src/`) — the backend, shared with a future native front end.
  **It must not depend on tauri** (or a UI toolkit).
  - `lib.rs` — `start(dirs, version, sink, handle, options) -> Core`: `Options { migrate_legacy, sessions_dir }` (default `true`, `"sessions"`), optional legacy migration, agents, profiles, MCP store, `Hub`, `Teams`,
    `Orchestra`, `Terminals`, `BATON_DEBUG_LEAD`. A front end first calls `shell_env::inherit_login_shell_path`, and
    `Terminals::kill_all` on exit.
  - `context.rs` — `Core`, the cheap handle used where tauri's `AppHandle` would be: `emit` (to the `EventSink`),
    `manage`/`state`/`try_state`, `config_dir`/`data_dir`, `version` (the app's; never `env!("CARGO_PKG_VERSION")` in core),
    `spawn`/`spawn_blocking` on the app's tokio runtime. Code reachable from outside the runtime (tauri's `setup` and sync
    commands run on the main thread) must use these, not `tokio::spawn`; core's async fns expect to run on that runtime.
  - `ops.rs` — user actions spanning modules or validating input (sessions, leads, merges, teams files, accounts, logins).

Core modules:
- `hub.rs` — owns agent processes ("runtimes") and ACP sessions; turns agent traffic into events; usage/limits plumbing. Form questions (`elicitation/create`; `url` mode not declared) are held until `respond_elicitation`, session cancel, process exit or the agent's `$/cancel_request` (which also covers permission prompts).
- `acp.rs` — ACP JSON-RPC 2.0 transport over a child's stdin/stdout (requests, responses, agent-initiated calls).
- `mcp.rs` — shared MCP servers (`mcp.json`) merged into every ACP session's `mcpServers`; connection check over stdio/http;
  TOML parse for import.
- `orchestra.rs` (largest) — agent mode: axum MCP server on 127.0.0.1 with per-lead bearer tokens; tools
  `list_agents, delegate, wait, get_result, send_followup, merge_task, discard_task, cancel`; task state machine,
  `run_turn` (one task turn; `delegate`'s `continue_from` reuses a finished task's ACP session, recreating its worktree at the same path via `worktree::create_at`; refused when the session holds >40k tokens of context (from `usage_update`), and `list_agents` lists only known-small ones), `wait` (per-lead max: claude 240s (Baton starts Claude with `MCP_TOOL_TIMEOUT=330000` and auto-background off via `hub::agent_default_env`; without it Claude Code fails MCP calls at 60s), codex 50s, else 40s; `return_when` `all`/`any`; returns early when the lead's inbox gets a message; running tasks get compact reports; reports carry `changed_files` lines with `(+A -D)` counts, `diff_stat`, and a `warning` — `progress_warning` for no file changes after long/heavy reading or `delegate`'s `max_tokens` exceeded, checked by the 15s ticker via `check_progress`), per-workspace write lock, inbox, limits (backoff only when reset is unknown; blocked accounts re-read on `list_agents`/`delegate`), permission auto-handling for Baton tools.
- `worktree.rs` — per-task git worktrees from a snapshot incl. uncommitted files; linked dirs (`node_modules`,
  `target`, `.venv`, `venv`); three-way per-file merge back; `native_path` for git's `C:/…` output.
- `agents.rs` — agent definitions (`agents.json` in config dir, defaults for claude/codex/antigravity/dsh), install/launch. `upgrade_builtins` also raises older `pkg@x.y.z` pins in `args`/`login_args`/`usage_args` to the built-in's (`upgrade_pin`; never downgrades). `use_system_cli` (claude, default true) + `find_system_claude` + `set_use_system_cli` (Settings → 에이전트 toggle, applies after restart); `hub.rs` then sets `CLAUDE_CODE_EXECUTABLE` to the installed `claude` (Windows: `claude.exe` only) unless env already sets it; `agent_cli_info` reports path/version. `adapter_pin` (pure: the `pkg@x.y.z` in `args`), commands `adapter_info`/`adapter_check` (npm registry `latest`, offline → `latest: None`)/`adapter_update` (rewrites the pin in `args`/`login_args`/`usage_args` of agents.json; the hub's defs are immutable, so it applies after a restart; `upgrade_builtins` keeps newer pins). UI: `AdapterSettings` in `SettingsModal.tsx`, text helpers in `components/adapterUpdate.ts`.
- `teams.rs` — team rosters the lead may delegate to (agent + profile + settings + role line; "auto" built in); `teams_export`/`teams_import_read` read and write `.baton-team.json` team files (format/version checks, 1 MB limit). `Team.rules` is the user's optional one-line 팀 사용 수칙 (`clean_rules`, ≤ 300 chars); the lead gets it ahead of each message (`wrap_lead_text`) and in `list_agents`.
- `profiles.rs` — named accounts per agent (own home dir via `profileEnv`, optional `home` for accounts adopted from another app); `login.rs` — terminal-based ACP auth.
- `usage.rs` — plan limits read outside ACP (same `groups/buckets` shape for UI and `list_agents`).
- `history.rs` — chat transcripts as JSON in `<workspace>/.baton/<options.sessions_dir>/` (async commands, one lock; skips `<data>/sessions` when `options.migrate_legacy` is `false`); `legacy.rs` — migration from "Agent Hub".
- `edit_history.rs` — per-workspace edit history in `<workspace>/.baton/edit-history.json` (up to 200 entries, atomic writes, ignores missing/broken files and refuses to overwrite newer-version files).
- `guide.rs` — project-guide presence + staleness signals from git; per-workspace mode in `.baton/settings.json`; note
  injected into a lead's first prompt.
- `attachments.rs` — attached files → ACP prompt content (image / embedded resource / resource_link).
- `extensions.rs` — downloadable extensions: registry fetch over https/local path, sha256-checked install into
  app data, `state.json`. `extensions_dev.rs` (its child module `dev`) — extensions being made: `ext_dev_load` installs a copy of the author's folder
  (`source = "dev:<path>"`, `installed_at` always new), `ext_dev_sync` copies it again when something changed (cheap; called every second). The folder is never written to.
- `lang_servers.rs` (+`lang_servers_tests.rs`) — language servers from extensions (`contributes.languageServers`): validates specs, detects own copy vs PATH (handling rustup proxies and macOS `/usr/bin` stubs), installs into `<data>/language-servers/<ext>/<server>` via verified downloads (none/gz/tarGz/zip; optional `args` with `{dir}`/`{cache}` placeholders), npm (`--ignore-scripts`), or `go install` with atomic swap and `.trash-*` removal (also cleaned on `ext_uninstall`), manages per-project cache under `<data>/language-server-cache/<ext>/<server>`, and resolves `launch` commands.
- `migrate.rs` — "대화 이전하기": rewrites an old project path to the new one in `.baton/sessions`, Claude `projects/*` (+`.claude.json`) and Codex sessions (only `cwd` keys), backups first to `<app data>/migrate-backups/<ms>/`; verifies Claude's folder-name encoding at runtime; never offers worktrees of any Baton app (`Roots::worktrees`: this data dir and its sibling app dirs) or task chats (non-null `parent`); commands `migrate_scan/migrate_orphans/migrate_apply`.
- `import.rs` — read-only import from another Baton app (e.g. `app.baton.desktop` into `app.baton.native`): previews/copies chats with `importedAt` tracking, adopts accounts by referencing existing homes, and merges missing user teams (`import_preview`/`import_apply`).
- `ui_settings.rs` — `ui-settings.json` in the config dir: the React app's localStorage choices as raw strings (`{version, savedAt, values}`, `baton.` keys, ≤ 1 MB, written only on change), for the native app to read.
- `move_in.rs` — first start of the app that replaces another Baton app: `copy_config` (agents, options, MCP, extensions; only what the target lacks; before `start`),
  `ui_settings` (reads the source's `ui-settings.json`, raw localStorage strings by key) and `Marker` (`move-in.json` in the config dir: which of the two steps are done, and what was open).
- `atomic.rs` — `write_atomic_bytes`: power-loss-safe replace (unique tmp, fsync, rename, fsync parent dir); use it for every config/state write instead of `fs::write`.
- `files.rs` — sandboxed workspace fs (list/read/atomic write/stat/rename/trash); defines `FsError`; rejects `..`/escaping symlinks.
- `git.rs` — Source-control commands (status, stage, commit, branches, push/pull, log); `gitdiff.rs` — original/modified
  texts for diff tabs; `gitblame.rs` — blame hunks for the editor gutter; `search.rs` — text search (`ignore` + `regex`), `list_files`, and verified replace/dry-run/undo sharing the same walker and `SearchMatcher`.
- `terminal.rs` — PTY terminals (`terminal-output` / `terminal-exit` events; `terminal_open_command` runs a `TermCommand` — program, args, env — instead of the shell, used for logins built by `ops::login_command`; its env may hold account paths, so it never leaves the backend; `terminal_open_run` validates a relative cwd inside the workspace via `files::resolve_existing_dir` and runs a user shell command via `shell_run_command` — Unix `<shell> -l -i -c` or `/bin/sh -c`, Windows PowerShell `-NoLogo -Command` preserving `$LASTEXITCODE` or `cmd /D /S /C`); `shell_env.rs` — login-shell PATH for GUI launches (read via a POSIX `sh` so fish works) and AppImage child-env cleanup (`clean_command`/`clean_pty_command` strip `LD_LIBRARY_PATH`, GTK/GIO/`APPDIR` entries etc. from every spawned program).

Frontend `src/`:
- `main.tsx` wraps `<App />` in `AppErrorBoundary` (`components/ErrorScreen.tsx`, helpers in `errorReport.ts`) and shows the same screen for uncaught errors if the window stays blank; its reset button clears `baton.*` localStorage keys.
- `App.tsx` — shell, wires `subscribe()` events into the reducer, simple/pro layouts. `main.tsx` — entry.
- `store.ts` — the reducer (`reducer`, `initialState`, `Action`): sessions, messages, tasks, permissions, queues. It must keep the references of untouched sessions/items.
- `updateQueue.ts` — batches `acp-update` events into one `updates` action per frame (timer fallback while the window is hidden); App's `dispatch` flushes it before any other action, so order is kept.
- `sessionSaver.ts` — `SessionSaver`: when transcripts are saved (busy: at most every 5 s, idle/turn end: ~800 ms), one disk operation at a time per conversation; delete through `remove`, reload moved chats inside `whilePaused`.
- `stable.ts` — reference-stability helpers: `useStableCallback`, `useReused`, `reuseArray`, `pickStable`, and the session fields the sidebar (`ListedSession`) and composer (`ComposerSession`) may read.
- `api.ts` — ALL `invoke` wrappers (one function per command) and event subscriptions (`subscribe`, `subscribeTerminals`, `onAppMenu`).
- `types.ts` — shapes shared with Rust (keep in sync with serde structs, which use camelCase).
- `extensions/` — downloadable data-only extensions: `api.ts` (contract), `registry.ts` (contribution kinds),
  `languages.ts` (legacy/simple-mode grammars), `themes.ts` ("themes" kind: theme index, `isSafeColor`/`themeCssText`, applies the active theme as one `<style id="baton-theme">` + `baton.themeCache`, `onThemeChanged`), `catalog.ts` (registry cache/filtering).
- `mcp/` — shared MCP servers UI: `api.ts` (invoke wrappers), `helpers.ts` (validation, JSON/TOML import, checks).
- `commands/` — command center helpers: `registry.ts` (command registry + recent ordering), `fuzzy.ts` (fuzzy scoring/ranking), `conversationSearch.ts` (past conversation content search).
- `openExternal.ts` — `openExternal(url)`: http/https check + system browser, logs failures.
- `uiSettingsExport.ts` — exports the listed `baton.*` localStorage keys and every `baton.launch.<agent>` to `ui-settings.json` (after start, every 30 s, on hide; only changes); add a key to its list when the native app needs another choice.
- Small modules: `recentFolders.ts` ("최근 폴더 열기": list, labels, `baton.recentFolders`), `composerBus.ts` (attach/insert into composer), `notify.ts` (desktop notifications, coalescing queue),
  `concurrency.ts` (other conversations working in the same folder), `handoff.ts` (lead handoff memo), `usage.ts` (quota extraction per agent
  family), `codeNav.ts`, `chatNav.ts`, `platform.ts`, `update.ts` (updater; `updateMode`: package installs only notify and link the release); `styles.css` (tokens) and `scrollbars.css`.
- `components/` — `ChatView`, `Composer`, `Messages`, `Turn`, `TaskCard`, `Sidebar`, `SettingsModal`, `TeamsPanel`,
  `UsagePanel`, `QuestionCard` (agent questions; pure schema/answer helpers in `questionForm.ts`; a withdrawn async Codex question stays as a "late" card answered by a chat message), `ExtensionsPanel`, `AppearancePanel` (Settings → 화면 UI mode & theme pickers), `McpPanel`, `MigratePanel` (Settings → 대화 이전, orphan list + `RELOAD_SESSIONS_EVENT`), `MigrateBanner` (chat banner offering the move), `NotificationsPanel`, `GuideBanner`, `TerminalView` (+`terminalLinks.ts`, link modifier/URL helpers), `MenuBar` (+`menuBarItems.ts`: the Windows Pro title bar menu), `ProLayout`
  (+`proLayoutState.ts`, +`proHistory.ts`: VS Code-style rounded cards, activity bar with views + current folder's conversations, unified pinned chat tabs +
  portaled `CodeEditor` file tabs, resizable bottom panel, right chat dock, back/forward tab history), `PermissionCard`, `ContextMenu`, `Popover`, banners…
  - `CommandCenter.tsx` — title-bar quick open (files + conversations), command palette (`>`), and go-to-line (`:`).
  - `teamTransfer.ts` — pure helpers for team export/import: file names, import warnings (`importIssues`), fixes, overwrite/copy planning.
- `components/code/` — CodeMirror 6 editor: `CodeEditor.tsx`, `FileTree.tsx`, `editorStore.ts` (open tabs per root),
  `cmEngine.ts`/`cmDiffEngine.ts` (lazy-loaded), `codeHelpers.ts` (pure), `ExtensionHintBar.tsx`, `gitGutter.ts`, `blameGutter.ts`.
- `components/git/` — `GitPanel.tsx`, `gitHelpers.ts`, `gitGraph.ts` (commit graph lanes).
- `components/search/` — `SearchPanel.tsx`, `searchStore.ts`, `searchHelpers.ts`.
- `extensions/` — frozen copy of the registry for Baton ≤ 0.3.4 and the tests; the live one is the repository `Baton-IDE/extensions` (add or change extensions only there). Content: `index.json` + `<id>/extension.json` per extension (see `extensions/README.md`; `extensions/DESIGN.md` = design and steps of extensions with code);
  `lang-*` grammar, `theme-*` color-theme, `icons-*` file-icon-theme, and `lsp-*` language-server extensions. `scripts/build-extension-index.mjs` regenerates the index with sha256; `scripts/build-material-icons.mjs` generates `extensions/icons-material/icons.json` from an unpacked `material-icon-theme` package.

Native front end (in progress; shipped as "Baton Preview", and from 0.3.0 as "Baton" itself, see Packaging): `native/` — GPUI app that will replace the Tauri UI; a separate cargo workspace (binary `baton-native`,
own `Cargo.lock`, `baton-core` by path). Its data is apart from the shipping app's: identifier `app.baton.native`, chats in `.baton/native-sessions`,
no legacy migration; set `BATON_NATIVE_HOME=<temp dir>` for every test run. Commands, numbers and dependency rules are in `native/README.md`.
- `crates/bridge` (`baton-bridge`, no GPUI) — `Backend`: tokio runtime, events as a channel, async commands awaitable from any executor, `shutdown`.
  `terminals.rs`: `TerminalBackend` (from `Backend::terminals`), `LoginRequest`, `RunRequest`, and `TermKind` (`Shell`/`Login`/`Run`); `terminal-*` events arrive on their own stream (`TermEvent`), so output never delays a chat.
  `lsp/`: `LspBackend` and `LspReceiver` (from `Backend::lsp`, re-exporting `lsp-types` as `lsp::types`); multi-server LSP client over stdio (`transport.rs`, `client.rs`, `manager.rs`, `text.rs`, `uri.rs`), 0-based char columns converted transparently to/from UTF-16/UTF-32, incremental `didChange`, diagnostic merging/pull, watched files, crash backoff, idle shutdown, and `$/cancelRequest` on future drop.
  `team.rs`: agent-mode commands (teams, leads, task merge/discard, inbox, handoff).
  `ext.rs` (+`ext_storage.rs`): `ExtBackend` and `ExtReceiver` (from `Backend::extensions`); lazily spawns `current_exe() --extension-host` with a cleared minimal env and `cwd = temp_dir`, validates installed/enabled extensions and `Contributions::read`, routes `views.*`/`ui.*`/`editor.open` requests, handles `storage.*` locally (`<data>/extension-storage/<ext>/global.json` and `<16-hex-sha256(folder)>.json`, ≤ 5 MB, atomic writes off async threads, broken files kept as `.broken`), enforces 10 s start / 30 s call timeouts, and emits `ExtEvent::Stopped` on process death.
  `watch.rs`: `FolderWatch` (non-blocking setup on its own thread, recursive on macOS/Windows and capped non-ignored per-dir on Linux, `.gitignore`/Git-dir filtering, debounced bounded(1) signal channel; created via `Work::watch`, `None` for `Work::inline`).
- `crates/ext` (`baton-ext`, no GPUI) — sandboxed JavaScript extensions with code: `manifest.rs` (`Contributions`), `page.rs` (`Page`/`Body`), `protocol.rs` (`ToHost`/`ToApp`, `MAX_LINE`), `host.rs` (+`prelude.js`, `bin/baton-ext-host.rs`, invoked via `--extension-host` at the very start of `native/src/main.rs`) running one `rquickjs` runtime per extension on its own thread with 64 MB memory, 1 MB stack, uncatchable 2 s turn limit, and 1000 events/s flood limit.
  For authors: `types/baton.d.ts` (the only source of the interface's types; update it with `prelude.js`, `page.rs` and `ICONS`), `template/` (starter example; `template.rs` gives its files, `Admin::create_extension` writes them)
  and `GUIDE.md` (Korean guide; its examples are type-checked). `tests/authoring.rs`, `scripts/extension-template.test.ts` and the icon test in `src/ext_view.rs` keep them true.
- `crates/model` (`baton-model`, no GPUI, no I/O) — Rust port of `store.ts`: `AppState::apply(Action) -> Changes` (what to redraw), `BackendEvent::parse`, saved
  chat files compatible with the React app (unknown fields kept), `group_turns`. `team.rs` = leads, tasks and teams (types + their part of the reducer),
  `task_labels.rs`/`handoff.rs` = ports of `taskLabels.ts`/`handoff.ts`.
- `crates/term` (`baton-term`, no GPUI, no PTY) — terminal emulator on `alacritty_terminal`: grid frames, key/mouse encoding, selection, links.
- `src/terminals.rs` — `Terminals` (tabs per folder) and `Terminal` (one emulator + `TermKind` shell/login/run; `Terminals::run` reuses a command's tab, killing and clearing the prior run with a fresh backend id; `Terminals::stop_run`/`is_run_active`; `TermApi` trait, faked in its tests). `terminal_view.rs` draws one and
  takes keys/mouse. `terminal_panel.rs` — 터미널 tab of the bottom panel: `TerminalTabs` (tab pills with running dot for run tabs, menu, rename) and `TerminalPanel` (body, login bar), cached side by side by the shell
  (a cached view inside another is redrawn whenever the outer one is). `panel_views.rs` — the panel's own tabs (`PanelHead`) and `PanelPage`: 활동 (tool calls of the shown chat,
  rows from `chat_tool::tool_row`), 로그 (agent log) and 문제 (`problems_view.rs`: what the language servers found in the folder, by file; needs no chat), made only while shown. Panel open/tab/height are in `shell.json`; login starts from the dialog in `shell.rs`.
- `src/store.rs` — `Store`: owns `AppState`, the only caller of the backend (`store_api.rs` = `Api` trait, faked in `store_tests.rs`; `store_saver.rs` = when chats
  are saved, copied in 1 ms steps; `store_ui.rs` = `ui.json`; `store_answer.rs` = texts of answered questions; `store_team.rs` = agent mode: teams, mode switch, merge, handoff;
  `store_import.rs` = importing the shipping app's chats, accounts and teams: saves first, then holds saving and reconnecting of chats not in use until the files are read again). Views read it and redraw on `StoreEvent::Changed`.
- `src/chat_pane.rs` — one conversation (`chat_rows.rs` turns → rows, `chat_heights.rs` estimated and real row heights and the
  transcript's own scrollbar that goes by them — keep it in step with the sizes in `render_row` and `markdown` —, `chat_tool.rs` tool details and the row of a tool call,
  `task_card.rs` = the tasks a lead handed out in a turn), `pending.rs` (permission/question cards, `question_form.rs` =
  port of `questionForm.ts`), `composer.rs` (message box below the transcript: mode switch, queue, attachments, `/` menu; `composer_tests.rs`),
  `composer_menu.rs` (shared chip/popover/item helpers), `pickers.rs` (control row below the box: agent, team, launch/mode/model/effort options),
  `usage_ring.rs` (context ring and usage popover), `team_picker.rs` (chat/agent segmented switch, team menu, team file import),
  `chat_banners.rs` (banners above the conversation and `OtherWork` warning above the composer).
- `src/folder_banners.rs` — banners about the chat's folder, below `ChatBanners`: chats left at its old place (`MigrateBanner.tsx`) and the project guide offer (`GuideBanner.tsx`); lookups are kept per folder for the run, shared by all panes (tests: `folder_banners_tests.rs`).
- `src/dialog_keys.rs` — Enter in any dialog presses the focused control (gpui-base binds it to the dialog's OK, even with the focus on "취소"); text inputs and an unfocused dialog still confirm. Turned on by `shell_menu::install`; tests that press Enter on a focused button use its `press_enter` (a button clicks on key up).
- `src/korean.rs` — Korean translations for `gpui-component` (`rust_i18n::Backend` registered once via `_rust_i18n_extend` + `set_locale("ko")` in `shell::run` and `viewer::run`).
- `src/code.rs` — `Code`: open files/diffs per folder (plus virtual tabs: `DocKind::Extension` for an extension's page and `DocKind::ExtView { ext, view, key }` for a code extension's tab view — never read, saved, diffed, or sent to a chat; `ExtView` tabs restore with params up to 64 KB), which one is in front of the chat, and the events (`CodeEvent`) between the side views, the editor and the window.
  `code_view.rs` (`CodeView` owns all open buffers/diffs and refreshes all visible docs; `DocPane` is the light per-group cached view redrawing only on its own doc's `CodeViewEvent`; change jump `NextChange`/`PrevChange`, gutter-mark preview/revert popover, `RevertChange`, `SendToChat`, context menu; `code_view_run.rs` = child module `run` for the header ▶/chevron/■ run controls, `Ctrl+F5`, and save-before-run; `code_text.rs` line ends/places/languages/hunks/marks/chat snippets, `code_brackets.rs` matching bracket pairs for the cursor, `code_edit.rs` toggle comment, select next occurrence, move/copy lines, revert change, `code_indent.rs` per-file indentation detection, `code_words.rs` same-word/selection occurrence search, `code_diff.rs` patches), `run_commands.rs` (+`run_commands_tests.rs`: pure default commands per language, POSIX/PowerShell/Cmd quoting, `{file}`/`{name}` placeholders, and device-only `Prefs` key `runCommands`), `run_dialog.rs` (add/edit/manage dialogs for saved run commands), `file_tree.rs` (+`file_tree_rows.rs`, pure rows/icons),
  `git_panel.rs` (+`git_model.rs` pure groups/labels, `git_graph.rs` commit lanes), `search_panel.rs` (folder text search + inline replace preview, single/file/all replace with confirm, and one-step undo), `history.rs`/`history_panel.rs` (히스토리 side view: per-folder edit history from editor saves, agent diffs, merged tasks, and turn-end git status, persisted to `.baton/edit-history.json`; emits `Recorded` for every file written), `side_ui.rs` (shared head bar, row buttons/actions, chevrons, section titles, count pills, notes, empty states, file labels/icons and context-menu items across side views; guidelines in `native/UI.md`); their file, search and Git commands are in `crates/bridge/src/work.rs` (`Work`).
- `src/lsp.rs` — `Lsp` (global entity; `LspApi` trait over `LspBackend`, faked in `lsp_tests.rs`): open files and their debounced changes (flushed before every question), problems per (folder, path), server states.
  `lsp::start` subscribes to `ExtensionsStore`'s `ServersChanged`, which tells which servers are installed. `code_lsp.rs` — pure helpers (edits, problems, completion menu, symbols).
  `code_view_lsp.rs` — child module `servers` of `code_view.rs`: completion, hover, definition, references, rename, formatting, problems and the header's server state. Problems are drawn as our own decorations, since the
  library drops its diagnostics on every edit; completion items carry a "ticket" range that tells which one was chosen, so that imports come in the same undo step. Files over 1 MB and diffs aren't told to servers.
  Keys: F12 definition, ⇧F12 references, F2 rename, ⇧⌥F format, F8/⇧F8 problems, ⌃Space (macOS also ⌥Esc) completion, ⌘⇧M problems tab, ⌘⇧O symbols of the file, ⌘T of the folder (Ctrl elsewhere).
- `src/quick_open.rs` (`CommandCenter.tsx`; drawn by `quick_open_rows.rs`, +`fuzzy.rs`) — the box of `QuickOpen`/`OpenCommands`/`SearchChats`: files and conversations by name, `:` line, `>` commands, `#` past messages, `@` symbols of the file, `%` symbols of the folder.
  `quick_open_places.rs` (its child module) — the symbol modes and the list of places (`CodeEvent::Places`: references, several definitions).
  `commands.rs` — the palette's commands (add new ones to `all`; recently used ids in `Prefs` key `recentCommands`). `chat_search.rs` — port of `conversationSearch.ts` (pure): conversations are copied
  in 1 ms steps, prepared and searched on the background executor, and shared by later searches. A chosen hit goes `Frame::open_at` → `Shell::refresh` → `ChatPane::reveal`.
- `src/shell.rs` — window, side bar and splitters; `shell_frame.rs` (`Frame`: tabs, `SideView`s including `SideView::Extension(ExtViewId)` with `Vec<SideView>` order keeping uninstalled extension ids in `shell.json`, the shared `ExtensionsStore` (`Frame::extensions`) and `ExtHost` (`Frame::ext_host`), per-folder `Layout`s, lazy open-file and extension-tab restore, side bar state + user actions, `wide`/`collapsed`, holds the active folder's `FolderWatch` task that emits `CodeEvent::DiskChanged`), `shell_tabs.rs` (pure tab/history logic), `shell_title.rs` (the shell draws the `TitleBar` itself, uncached; only its contents are a cached view)/`shell_rail.rs` (scrollable side-view icon list, drag to reorder among built-in and extension views, includes the always-present `+` `new-chat` button below the conversation list)/`shell_strip.rs` (per-group `TabStrip`, faint vertical divider whenever chats and docs share a group, muted front tab in inactive groups, `close-chat-beside` in beside mode's chat home, drag to reorder/move, split menu entries)
  (cached views that redraw only when what they show changes), `shell_menu.rs`, `shell_menus.rs` (shared menu builder for `cx.set_menus` + Windows/Linux title-bar `MenuBar`), `recent_folders.rs` (port of `recentFolders.ts`, stored in `Prefs` key `recentFolders`), `shell_saved.rs` (`shell.json`: tabs, open file docs, non-default per-folder layouts, window/panel/side/beside defaults), `shell_demo.rs` (`--demo`), `theme.rs` (tokens from `styles.css`, bundled fonts, `FontSize` presets and `theme::text` helper — text sizes only through `theme::text`, never `text_size(px(..))`).
  `shell_panes.rs` (child module of `shell.rs`, replacing `shell_dock.rs`) — split-pane UI: renders the active folder's `Layout` tree as rounded cards (`ChatPane`/`DocPane`/`NoDoc`/`NoChat`/`Connecting`) with per-group strips, drag-and-drop split zones (`DragTab` and file-tree `DragEntry`), draggable dividers (min 280×160, double click `equalize`), and automatic collapse to a single card when narrow (`< 1100 px`) or too small (`!fits`).
- `src/panes.rs` — pure split-pane layout tree (splits, tabbed groups, beside homes, drop zones, `rename_chat`, `open_at`, single-pass `geometry`, `divider_drag_info`, tolerant JSON; no GPUI).
- Fonts: `native/assets/fonts/` (static Pretendard 400/500/600/700 = UI, Baton Mono 400/700 = code and terminals: JetBrains Mono plus D2Coding's Hangul, made by `scripts/build-mono-font.py`; with their OFL texts), embedded and registered by
  `theme::register_fonts` before the first window; no variable fonts (slow to shape).
  `native/assets/logo.svg` — the app logo as one evenodd path (vectorized from the logo PNG with Vision contours), served by `ShellAssets` as `shell_menu::LOGO` and drawn faintly in `PaneBody::NoDoc` and `no_chat_view`.
- `vendor/gpui-pre-macos/` — copy of the crates.io crate with one line changed (`src/window.rs`, `Changed for Baton`; `[patch.crates-io]` in `native/Cargo.toml`) against main-thread freezes;
  don't edit or format it otherwise, and redo or drop it when `gpui-pre` is upgraded (`native/README.md`).
- `src/about.rs` — the settings' last tab 정보 (version, update check, repository, licence list from `native/assets/licenses.json`, parsed when it opens; every row opens its full licence text(s), and packages also offer a website link button); `OpenAbout` in the
  macOS app menu goes straight to it. `npm run licenses` writes that file too (deduplicated `texts` array + per-package indexes, with canonical fallback templates in `scripts/license-texts/`).
- `src/settings.rs` — the settings dialog (`OpenSettings`: gear, `cmd-,`, app menu): tabs, each with its panel in `settings_*.rs`, made when first shown; unsaved team edits are asked about before it closes.
  A panel's backend is its own `…Api` trait, implemented for `baton_bridge::Admin` in `crates/bridge/src/admin/` and faked in its tests. `src/prefs.rs` — `Prefs` global: choices of this device (`prefs.json` in the config folder).
- `src/themes.rs` — themes from extensions: colour parser, choice for light and for dark (pref `theme`, cached in `themeCache` for the first frame), which of the two shown as the system says or forced by `Mode` (`Prefs` key `appearance`: `light`/`dark`/`system`) → `theme::Look` (tokens, code and terminal colours; a global that `theme::tokens` copies from); tab `settings_look.rs` (also hosts the "글자 크기" preset, `Prefs` key `fontSize`, and the "파일 아이콘" picker).
- `src/file_icons.rs` (tests: `file_icons_tests.rs`) — file icon themes from extensions (`contributes.fileIcons`, inline-SVG `icons.json` parsed on the background executor with SVG safety checks and 2×-crisp normalization): `FileIcons` global, `Prefs` key `fileIcons` (`"<extension id>/<theme id>"` or `null`), auto-select on first install, and the shared `file_icons::element` helper used by `file_tree.rs`, `shell_strip.rs`, `quick_open_rows.rs`, `search_panel.rs`, `history_panel.rs`, and `problems_view.rs`.
- `src/extensions_store.rs` — `ExtensionsStore`: one per window, the catalog, installed extensions, language server statuses, running actions and failures, shared by the side view, the extension pages and the settings
  (`ExtensionsApi` trait; backend in `crates/bridge/src/admin/extensions.rs`). `connect` reads what is installed at start; the catalog is fetched when first shown. Emits `ServersChanged` after that first read and after each change.
  Themes, file icon themes (`fileIcons`), language server, and code (`code`/`views`/`commands`) extensions are listed; entries requiring a newer Baton version show `"Baton x.y.z 이상 필요해요"` with install disabled. A server download is asked about once per extension (`Prefs` key `languageServerDownloads`); one found on PATH is not downloaded.
  Extensions being made (`InstalledExtension::dev_folder`, `Extension::is_dev`) get no update offers; while the window is visible and an enabled one is installed, `sync_dev` runs for each every second (never two at once for one), the last error is kept in `dev_error`, and a change reloads the list.
- `src/extension_dev.rs` (tests: `extension_dev_tests.rs`) — making extensions: the "새 확장 만들기" dialog (only in the command palette; create → load → `Frame::open_new_extension`), and "폴더에서 불러오기" (palette and the `+` button of the 확장 side view; asks before the first folder, `Prefs` key `devExtensionNotice`, and before replacing an installed extension).
- `src/ext_host.rs` (tests: `ext_host_tests.rs`) — `ExtHost` (one per window, on `Frame`; `ExtHostApi` trait over `ExtBackend`): follows `ExtensionsStore` for enabled code extensions (`baton_ext::manifest::Contributions`), lazy-starts on first view shown or command run, caches `Page`s (parsed on the background executor, 1 in-flight + 1 waiting, 100 ms throttle, drops stale folder responses), blocks auto-start after 3 stops in 5 minutes until manual restart, handles `views.refresh`/`views.open`/`ui.toast`/`ui.confirm`/`ui.input`/`editor.open` requests (each answered once, queued dialogs max 5 waiting), and keeps the last 200 log entries per extension (time, level, up to 4,000 characters with line breaks). A saved dev extension restarts, also when it had failed or was blocked, with a divider in its log; after any update the old pages stay until the new ones arrive, and a dev manifest that became invalid leaves the running copy alone.
- `src/ext_view.rs` — `ExtView` (renders a code extension's `Page` in the side bar or a tab: toolbar `head_button`s, virtualized `uniform_list` for `Body::List` with collapsible sections/children preserved by `id`, `row_actions`, context menus, keyboard navigation, `Body::Message`, `Body::Unknown`) and the shipped lucide-style icon lookup table (`ICONS`/`icon_by_name`).
- `src/extensions_panel.rs` (tests and the faked API: `extensions_panel_tests.rs`) — 확장 side view (`cmd/ctrl-shift-x`; search, 설치됨/추천/둘러보기); `src/extension_page.rs` — the page of one extension (including code extension state/views/commands, manifest errors, the folder of one being made, and "기록" logs with copy/clear), opened as a document tab.
  `src/settings_extensions.rs` — settings tab 확장: only the registry address (`Prefs` key `extensionRegistry`) and a button to the side view.
- `src/settings_teams.rs` — the settings' 팀 tab (`TeamsPanel.tsx`: list, editor, export/import; `TeamsApi` trait, faked in `settings_teams_tests.rs`; commands in `crates/bridge/src/admin/teams.rs`); `team_edit.rs` = its pure helpers (member names/ids, validation, copies, team-file warnings and plan).
- `src/settings_mcp.rs` — settings tab MCP: list, checks and saving (`McpApi` trait, faked in `settings_mcp_tests.rs`); `settings_mcp_form.rs` — the form and the JSON/TOML import that replace the list; `mcp_edit.rs` — port of `mcp/helpers.ts` (pure); backend in `crates/bridge/src/admin/mcp.rs`.
- `src/import_dialog.rs` — "기존 Baton에서 가져오기" dialog (`OpenImport`: gear menu, macOS app menu, and the empty window when `Store::can_import`): search, folder list, result.
  The copying is `baton_core::import`. An imported chat has `importedAt` in `Session::extra`; deleting it keeps the agent's record, which the other app shares.
- `src/edition.rs` — `SHIPPING`, the cargo feature `shipping` (off: Baton Preview): the build that replaces the Tauri app. What differs between the two lives there: `APP_NAME` ("Baton" / "Baton Preview"), `APP_ID` (bundle id, Windows AppUserModelID, Wayland app id: `app.baton.desktop` / `app.baton.native`), `RELEASES_URL` and `UPDATES` (the `baton_bridge::Channel`: manifest address and user agent; shipping reads the Tauri updater's `releases/latest/download/latest.json`). The data folder is `app.baton.native` in both. Never spell the app's name or identifier elsewhere; compile and test the logic in both.
- `src/move_in.rs` (tests: `move_in_tests.rs`) — first start of the shipping build, once: `before_backend` copies settings (`baton_core::move_in`; `move_in_ui.rs` = pure mapping of
  the Tauri app's localStorage to `ui.json`/`prefs.json`), `with_window` imports all chats, accounts and teams behind a dialog that can't be closed, then opens the chat that was open there.
- `src/import_offer.rs` (tests: `import_offer_tests.rs`) — card above the content offering the old app's chats that the move-in missed in the open folder; started by `move_in.rs` once that is over. Folders never offered again (imported anyhow, or closed): `Prefs` key `importedFolders`.
- `src/toast.rs` — all in-app toasts go through `toast::push`, which lines the icon up with the first line.
- `src/notify.rs` — desktop notifications via GPUI `SystemNotification` (pure text/settings helpers ported from `src/notify.ts`, `Notifier` listening to `StoreNotice`, 1.5 s coalescing, click-to-open); settings tab in `src/settings_notify.rs` (`Prefs` key `notifications`).
- `src/settings_{accounts,agents,move}.rs` — settings tabs for 계정, 에이전트 and 대화 이전 (`store_settings.rs` reloads accounts, agents and the chats of a moved folder; commands in `crates/bridge/src/admin/{accounts,agents}.rs`).
- `src/terminal_view.rs` — one terminal: keys, IME, mouse, focus, blinking; `terminal_paint.rs` — its drawing (cells shaped one by one, box/block characters drawn by us).
- `src/update.rs` — `Updates` (on `Frame`; `UpdateApi` trait, faked in `update_tests.rs`) and the card above the content: checks 5 s after start and every 6 h, asks before a restart
  ends work. `crates/bridge/src/updater.rs` — `Updater`/`InstallKind` on `cargo-packager-updater` (own threads; endpoint: the `Channel` from `edition::UPDATES`); its test package in `crates/bridge/fixtures/` is signed with a throwaway key.
- `src/viewer.rs`/`bench.rs` — `--session <file>` read-only viewer and `--bench*`. `src/dev_script.rs` (feature `snapshot`) — drives the window from a script and saves PNGs.
- `.github/workflows/native-test-build.yml` — manual Windows/Linux builds as artifacts.

Packaging: `packaging/arch/` — templates that repackage a release's `.deb`, filled with version/sha256 by the release workflows and uploaded as `PKGBUILD`:
`PKGBUILD.in` (`baton-bin`, native), `PKGBUILD-0.2.in` (`baton-bin`, Tauri app), `PKGBUILD-preview.in` (`baton-preview-bin`); and a Korean `README.md`.
Tauri app (0.2.x only): `.github/workflows/release.yml`, tags `v0.2.*`. Bundle targets (`src-tauri/tauri.conf.json`): app, dmg, nsis, deb, rpm, appimage.
Native app: one code base, two editions, version in `native/Cargo.toml`, packaged by `cargo-packager` 0.11.8 (app/dmg, nsis, deb/appimage). Steps: `native/README.md` 배포.
- **preview** = "Baton Preview" (`app.baton.native`, installs next to Baton; tags `native-v*`, draft pre-release). Configured in `native/Cargo.toml` `[package.metadata.packager]`,
  the one source for both. On publish `native-latest.yml` copies its `latest.json` to the `native-latest` release. It must never become "latest".
- **shipping** = "Baton" (feature `shipping`; tags `v*` except `v0.2.*`, draft normal release). Has the Tauri app's identity (`app.baton.desktop`, executable and deb package `baton`) and
  replaces 0.2.x through that app's own updater, which reads `releases/latest`. `scripts/native-packager-config.mjs` derives its config; `native/packaging/shipping.nsh` = NSIS hook that keeps existing shortcuts.
- `.github/workflows/native-release.yml` builds either one. `scripts/`: `native-collect.sh <edition> …` names the files, `native-sign.sh` signs them with the Tauri CLI, `native-manifest.mjs --edition` writes
  `latest.json` (shipping: `darwin-aarch64` and `macos-aarch64`, for both updaters), `native-upgrade-test.{sh,ps1}` put a shipping build over 0.2.21 (`native-upgrade.yml`, called by the release and also runnable by hand on an earlier run's files; no manifest if it fails).
  `scripts/fixtures/native-shipping-latest.json` is checked by the vitest test and by `src-tauri/src/lib.rs` with the Tauri updater's own type.
- Also: `native/build.rs` (Windows icon/version; GPUI embeds the manifest), `native/packaging/main.desktop` (`StartupWMClass` = the window's `app_id`), `native/packaging/notes-{preview,shipping}.md` (release notes;
  the part before the first `##` is shown in the app). Don't name a file `packager.json`/`packager.toml`: `cargo-packager` picks those up by itself.

## How a request flows
1. UI action → `api.ts` wrapper → `invoke("cmd", args)` → wrapper in `src-tauri/src/commands/` → `baton_core` (`ops::` or a module) → hub/module logic.
2. Async results come back as events (`Core::emit` → `TauriSink` → Tauri events): `acp-update`, `acp-permission`, `acp-elicitation`, `acp-elicitation-closed`, `agent-status`, `agent-log`,
   `agent-auth`, `account-usage`, `task-update`, `task-session`, `task-brief`, `inbox-delivered`, `terminal-output`,
   `terminal-exit` → `listen` in `api.ts` (`subscribe`) → handlers in `App.tsx` (`acp-update` via `updateQueue.ts`) → `store.ts` reducer. On macOS, native menu bar actions in `app_menu.rs` emit `app-menu` (`chat.new`/`workspace.add`) → `onAppMenu` → `runCommand`.
3. Agent mode: lead calls an MCP tool (`delegate` …) → `orchestra.rs` tool handler → task created as a hub session →
   `run_turn` (acquires workspace write lock if the task writes, creates a worktree) → events stream to the UI →
   `wait`/`get_result` return the answer → `merge_task` (or `discard_task`) merges worktree changes into the workspace.
New command checklist: plain fn in `baton-core` (takes `&Core` or the state it needs) → `#[tauri::command]` wrapper in
`src-tauri/src/commands/` → register in `generate_handler!` (`lib.rs`) → wrapper in `api.ts` → types in `types.ts` → tests.

## Commands
- Dev: `npm run tauri dev` (runs vite via `beforeDevCommand`). Frontend only: `npm run dev`.
- Before reporting, run what applies to your change:
  - `npx tsc --noEmit -p .`
  - `npx vitest run`
  - `npm run build`
  - `cd native && cargo test --locked --workspace && cargo clippy --locked --workspace --all-targets` (when `native/` or `baton-core` changed)
  - `cd src-tauri && cargo test --locked --workspace && cargo clippy --locked --workspace` (one pre-existing `single_match` clippy warning is expected)
- `npm run extensions:index` if `extensions/` must be edited after all (regenerates `extensions/index.json` with sha256).
- `npm run licenses` after dependency changes (regenerates `src/assets/licenses.json` and `native/assets/licenses.json`, including deduplicated full licence texts for native crates using `scripts/license-texts/` when a crate omits them). CI runs typecheck, tests, build, `cargo test --locked --workspace`.

## Conventions
- Open links only via `openExternal` (`src/openExternal.ts`), never `openUrl`/`window.open` directly.
- UI strings are Korean polite 해요체 (e.g. "찾을 수 없어요."). Code, comments, identifiers are English.
- Colors only via CSS custom properties from `src/styles.css` (`--bg`, `--surface`, `--text`, `--accent`, …); the file defines
  light values in `:root` and dark ones under `@media (prefers-color-scheme: dark)`. No hard-coded colors in components.
- Chat components (`TurnView`, `ChatItemView`, `Md`, `ToolRow`, `TaskCard`, …) and the panels around them (`Sidebar`, `Rail`, `Composer`, `FileTree`,
  `SearchPanel`, `GitPanel`, `CodeEditor`) are wrapped in `memo` so a streamed chunk renders only its own message. Props passed to them must be
  stable: no inline objects, arrays or callbacks (use `useStableCallback`/`useMemo`), and never the whole streaming `Session`. To show another
  session field in the sidebar or composer, add it to the key list in `stable.ts`.
- Tests live next to sources: `*.test.ts` (vitest) and Rust `#[cfg(test)] mod tests` in the same file.
  Extract pure helpers (no Tauri/CodeMirror imports, e.g. `codeHelpers.ts`, `gitHelpers.ts`, `taskLabels.ts`) so they are unit-testable.
- Tauri commands return user-facing Korean errors; fs/git/search use `FsError` (`files.rs`) with kinds like `invalid_path`, `io`, `not_found`.
- Paths: workspace-relative `/`-separated paths validated against the root (no `..`, no escaping symlinks); handle Windows
  (`native_path`, case-insensitive compare in `concurrency.ts`) and preserve CRLF when reading/writing files.
- Blocking work (git, fs, pty) runs off the async runtime (`spawn_blocking` / plain threads); git is run with prompts disabled and timeouts.
- Heavy editor code is lazy-loaded (`cmEngine.ts`, `cmDiffEngine.ts`) to keep the main bundle small.
- Dependencies: pin new npm/Cargo deps to exact versions (no `^`) at least 2 weeks old; update `package-lock.json`/`Cargo.lock`.
- Per-workspace data lives in `<workspace>/.baton/` (sessions, unmerged work); it git-ignores itself.

## Working as a delegated task
- You are in a git worktree copy of the repo, not the user's checkout. Stay inside it; don't `cd` elsewhere.
- Read only the files your task names plus what they import. Use ripgrep-style search (`rg`, `grep -rn`) rather than listing directories or reading whole large files (`orchestra.rs`, `CodeEditor.tsx`, `GitPanel.tsx`, `FileTree.tsx` are 1000+ lines — read ranges).
- Don't run `npm install`/`npm ci`: `node_modules` (and `target`) are linked from the workspace. Don't edit lockfiles unless the task is a dependency change.
- Make the smallest change that solves the task; don't reformat or refactor unrelated code.
- Run the relevant checks above; if one fails for a pre-existing reason, say so.
- Finish with a short report: what you did, files changed, anything undone or uncertain. Don't commit unless asked.
