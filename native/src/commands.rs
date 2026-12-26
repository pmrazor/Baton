//! The commands of the palette (`>` in the quick-open box), like those `App.tsx` registers.

use std::rc::Rc;

use baton_model::Session;
use gpui::{App, Context, Entity, SharedString, Window};
use serde_json::Value;

use crate::{
    about::REPO_URL,
    code::CodeEvent,
    code_edit::EditCommand,
    code_lsp::LanguageCommand,
    extension_dev, fuzzy,
    import_dialog,
    panes::Zone,
    prefs::Prefs,
    quick_open,
    run_commands,
    settings::{self, SettingsTab},
    shell_frame::{Frame, PanelTab, RunAction, SideView},
    shell_menu::Quit,
    shell_tabs::{FINISHED_TASKS, base_name},
    themes::{self, Mode},
};

const MAC: bool = cfg!(target_os = "macos");
/// The key in [`Prefs`] of the ids run last, the latest first.
pub const RECENT: &str = "recentCommands";
pub const MAX_RECENT: usize = 50;
const LIMIT: usize = 50;

type Run = Rc<dyn Fn(&Entity<Frame>, &mut Window, &mut App)>;

#[derive(Clone)]
pub struct Command {
    pub id: String,
    pub category: SharedString,
    pub title: String,
    /// Further words that find it.
    keywords: String,
    /// The label of its shortcut, or nothing.
    pub shortcut: &'static str,
    enabled: fn(&Frame, &App) -> bool,
    run: Run,
}

impl Command {
    fn new(
        id: impl Into<String>,
        category: impl Into<SharedString>,
        title: impl Into<String>,
        run: impl Fn(&Entity<Frame>, &mut Window, &mut App) + 'static,
    ) -> Self {
        let (id, category, title) = (id.into(), category.into(), title.into());
        Self { id, category, title, keywords: String::new(), shortcut: "", enabled: |_, _| true, run: Rc::new(run) }
    }

    fn words(self, keywords: impl Into<String>) -> Self {
        Self { keywords: keywords.into(), ..self }
    }

    fn keys(self, mac: &'static str, other: &'static str) -> Self {
        Self { shortcut: if MAC { mac } else { other }, ..self }
    }

    fn when(self, enabled: fn(&Frame, &App) -> bool) -> Self {
        Self { enabled, ..self }
    }

    /// Runs it, unless that became impossible since it was listed, and remembers it.
    pub fn execute(&self, frame: &Entity<Frame>, window: &mut Window, cx: &mut App) {
        if !(self.enabled)(frame.read(cx), cx) {
            return;
        }
        let mut ids = recent(cx);
        ids.retain(|id| *id != self.id);
        ids.insert(0, self.id.clone());
        ids.truncate(MAX_RECENT);
        Prefs::set(RECENT, ids.into(), cx);
        (self.run)(frame, window, cx);
    }
}

fn recent(cx: &App) -> Vec<String> {
    let ids = Prefs::get(RECENT, cx);
    ids.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn active<'a>(frame: &Frame, cx: &'a App) -> Option<&'a Session> {
    let state = &frame.store.read(cx).state;
    state.session(state.active_key.as_ref()?)
}

fn has_folder(frame: &Frame, cx: &App) -> bool {
    frame.store.read(cx).state.workspace.is_some()
}

/// A conversation is open that something was said in.
fn has_chat(frame: &Frame, cx: &App) -> bool {
    has_folder(frame, cx) && active(frame, cx).is_some_and(|session| !session.draft)
}

fn has_file(frame: &Frame, cx: &App) -> bool {
    frame.code.read(cx).front().is_some_and(|doc| doc.is_file())
}

fn has_doc(frame: &Frame, cx: &App) -> bool {
    frame.code.read(cx).front().is_some_and(|doc| !doc.is_virtual())
}

fn has_extensions(frame: &Frame, cx: &App) -> bool {
    frame.extensions.read(cx).connected()
}

fn can_run(frame: &Frame, cx: &App) -> bool {
    if has_file(frame, cx) {
        return true;
    }
    let Some(folder) = frame.store.read(cx).state.workspace.as_deref() else { return false };
    run_commands::load_folder(folder, cx).selected_command().is_some()
}

/// Every command, in the order of the React app; those it has only for its menu bar come last.
fn all(frame: &Frame, cx: &App) -> Vec<Command> {
    /// A command that is one of the window's actions.
    fn on_frame(
        id: &'static str,
        category: &'static str,
        title: &'static str,
        run: fn(&mut Frame, &mut Context<Frame>),
    ) -> Command {
        Command::new(id, category, title, move |frame, _, cx| frame.update(cx, run))
    }
    let in_editor = |id: &'static str, title: &'static str, event: CodeEvent| {
        let run = move |frame: &Entity<Frame>, _: &mut Window, cx: &mut App| {
            let code = frame.read(cx).code.clone();
            code.update(cx, |_, cx| cx.emit(event.clone()));
        };
        Command::new(id, "편집기", title, run).when(has_file)
    };
    let setting = |id: &'static str, title: &'static str, tab: SettingsTab| {
        Command::new(id, "설정", title, move |frame, window, cx| settings::open(frame, tab, window, cx))
    };
    let appearance = |id: &'static str, title: &'static str, mode: Mode| {
        Command::new(id, "화면", title, move |_, _, cx| themes::set_mode(mode, cx))
            .words("theme dark light mode system appearance 다크 라이트 모드 테마")
    };
    let box_with = |id: &'static str, category: &'static str, title: &'static str, start: &'static str| {
        Command::new(id, category, title, move |frame, window, cx| quick_open::open(frame, start, window, cx))
    };

    let mut commands = vec![
        on_frame("chat.new", "대화", "새 대화", |frame, cx| frame.new_chat(None, cx))
            .words("new chat conversation")
            .keys("⌘N", "Ctrl+N"),
        box_with("chat.search", "대화", "지난 대화 검색", "#")
            .words("search history conversation chat find #")
            .keys("⌘⇧H", "Ctrl+Shift+H"),
        on_frame("mode.agent", "모드", "에이전트 모드로 전환", |frame, cx| switch_mode(frame, true, cx))
            .words("agent lead orchestra")
            .when(|frame, cx| frame.store.read(cx).other_mode() == Some(true)),
        on_frame("mode.chat", "모드", "채팅 모드로 전환", |frame, cx| switch_mode(frame, false, cx))
            .words("chat normal")
            .when(|frame, cx| frame.store.read(cx).other_mode() == Some(false)),
        setting("settings.open", "설정 열기", SettingsTab::Accounts).words("settings preferences").keys("⌘,", "Ctrl+,"),
        setting("settings.accounts", "계정 설정", SettingsTab::Accounts).words("accounts login profile"),
        setting("settings.teams", "팀 설정", SettingsTab::Teams).words("teams roster"),
        setting("settings.agents", "에이전트 설정", SettingsTab::Agents).words("agents install cli"),
        setting("settings.notifications", "알림 설정", SettingsTab::Notify).words("notifications alert"),
        setting("settings.extensions", "확장 설정", SettingsTab::Extensions).words("extensions plugins languages"),
        setting("settings.appearance", "테마 고르기…", SettingsTab::Look).words("theme appearance color 테마 화면"),
        setting("settings.mcp", "MCP 설정", SettingsTab::Mcp).words("mcp servers tools"),
        setting("settings.migrate", "대화 이전하기", SettingsTab::Move).words("migrate move path restore 대화 이전 경로 복원"),
        setting("settings.about", "정보", SettingsTab::About).words("about version licenses"),
        Command::new("import.open", "설정", "기존 Baton에서 가져오기…", import_dialog::open)
            .words("import chats accounts teams 대화 계정 팀"),
        on_frame("tab.closeFinishedTasks", "탭", FINISHED_TASKS, Frame::close_finished_tasks)
            .words("close finished task subchat tabs 하위 채팅 탭 닫기")
            .when(|frame, cx| {
                let state = &frame.store.read(cx).state;
                state.workspace.as_deref().is_some_and(|folder| frame.tabs.has_finished_tasks(folder, state))
            }),
        on_frame("tab.chat", "탭", "대화 탭으로 이동", Frame::show_chat).words("chat tab").when(has_folder),
        on_frame("tab.code", "탭", "코드 탭으로 이동", Frame::focus_doc)
            .words("code editor tab")
            .when(|frame, cx| !frame.code.read(cx).docs().is_empty()),
        on_frame("tab.splitRight", "탭", "오른쪽으로 나누기", |frame, cx| {
            frame.split_active(Zone::Right, cx);
        })
        .words("split right pane 오른쪽 나누기 분할")
        .when(|frame, _| frame.can_split_active(Zone::Right)),
        on_frame("tab.splitDown", "탭", "아래로 나누기", |frame, cx| {
            frame.split_active(Zone::Bottom, cx);
        })
        .words("split down bottom pane 아래 나누기 분할")
        .when(|frame, _| frame.can_split_active(Zone::Bottom)),
        on_frame("tab.terminal", "탭", "터미널 탭으로 이동", |frame, cx| frame.open_panel(PanelTab::Terminal, cx))
            .words("terminal shell tab")
            .when(has_folder),
        on_frame("tab.activity", "탭", "활동 탭으로 이동", |frame, cx| frame.open_panel(PanelTab::Activity, cx))
            .words("activity tools tab")
            .when(has_chat),
        on_frame("tab.logs", "탭", "로그 탭으로 이동", |frame, cx| frame.open_panel(PanelTab::Logs, cx))
            .words("logs output tab")
            .when(has_chat),
        on_frame("view.problems", "보기", "문제 보기", |frame, cx| frame.open_panel(PanelTab::Problems, cx))
            .words("problems errors warnings diagnostics 문제 오류 경고 탭")
            .keys("⌘⇧M", "Ctrl+Shift+M")
            .when(has_folder),
        on_frame("view.files", "보기", "익스플로러 보기", |frame, cx| frame.go_to_side(SideView::Files, cx))
            .words("files explorer tree sidebar")
            .keys("⌘⇧E", "Ctrl+Shift+E")
            .when(has_folder),
        on_frame("view.search", "보기", "찾기 보기", |frame, cx| frame.go_to_side(SideView::Search, cx))
            .words("search find grep")
            .keys("⌘⇧F", "Ctrl+Shift+F")
            .when(has_folder),
        on_frame("view.git", "보기", "깃 보기", |frame, cx| frame.go_to_side(SideView::Git, cx))
            .words("git source control scm diff")
            .keys("⌘⇧G", "Ctrl+Shift+G")
            .when(has_folder),
        on_frame("view.history", "보기", "히스토리 보기", |frame, cx| frame.go_to_side(SideView::History, cx))
            .words("history modified recent edits 히스토리 수정 기록")
            .when(has_folder),
        on_frame("view.extensions", "보기", "확장 보기", |frame, cx| frame.go_to_side(SideView::Extensions, cx))
            .words("extensions plugins themes language server 확장 테마 언어 서버")
            .keys("⌘⇧X", "Ctrl+Shift+X"),
        Command::new("extensions.create", "확장", extension_dev::CREATE, extension_dev::open_create)
            .words("new extension create make plugin develop 확장 개발 만들기")
            .when(has_extensions),
        Command::new("extensions.loadFolder", "확장", extension_dev::LOAD, extension_dev::pick_and_load)
            .words("load unpacked extension folder develop plugin 확장 개발 불러오기")
            .when(has_extensions),
        on_frame("view.toggleSidebar", "보기", "사이드바 토글", Frame::toggle_side)
            .words("sidebar toggle 사이드바")
            .keys("⌘B", "Ctrl+B")
            .when(has_folder),
        on_frame("view.togglePanel", "보기", "하단 패널 토글", Frame::toggle_panel)
            .words("panel bottom terminal 패널")
            .keys("⌘J", "Ctrl+J")
            .when(has_folder),
        on_frame("view.toggleChatBeside", "보기", "대화 옆에 보기", Frame::toggle_chat_beside)
            .words("chat beside dock split 대화 옆에 보기")
            .when(has_folder),
        on_frame("nav.back", "이동", "뒤로 이동", |frame, cx| frame.step(true, cx))
            .words("back history 뒤로")
            .keys("⌃-", "Alt+←")
            .when(|frame, cx| frame.tabs.can_step(true, &frame.store.read(cx).state)),
        on_frame("nav.forward", "이동", "앞으로 이동", |frame, cx| frame.step(false, cx))
            .words("forward history 앞으로")
            .keys("⌃⇧-", "Alt+→")
            .when(|frame, cx| frame.tabs.can_step(false, &frame.store.read(cx).state)),
        box_with("center.files", "이동", "파일로 이동…", "").words("file quick open").keys("⌘P", "Ctrl+P").when(has_folder),
        box_with("center.line", "이동", "줄로 이동…", ":").words("line goto").when(has_file),
        box_with("center.symbol", "이동", "파일의 함수·심볼로 이동…", "@")
            .words("symbol function outline goto 함수 심볼 개요 @")
            .keys("⌘⇧O", "Ctrl+Shift+O")
            .when(has_file),
        box_with("center.folderSymbol", "이동", "프로젝트 심볼 검색…", "%")
            .words("workspace symbol search function class 심볼 함수 찾기 %")
            .keys("⌘T", "Ctrl+T")
            .when(has_folder),
        on_frame("workspace.add", "워크스페이스", "폴더 열기…", Frame::pick_folder)
            .words("folder workspace open")
            .keys("⌘O", "Ctrl+O"),
    ];
    let state = &frame.store.read(cx).state;
    let folders = state.workspaces.iter().filter(|path| state.workspace.as_ref() != Some(path));
    commands.extend(folders.map(|path| {
        let title = format!("폴더 전환: {}", base_name(path));
        let folder = path.clone();
        Command::new(format!("workspace.open:{path}"), "워크스페이스", title, move |frame, _, cx| {
            frame.update(cx, |frame, cx| frame.select_folder(folder.clone(), cx));
        })
        .words(format!("folder workspace switch open {path}"))
    }));
    commands.extend([
        on_frame("session.cancel", "대화", "현재 응답 중단", |frame, cx| {
            if let Some(key) = active(frame, cx).map(|session| session.key.clone()) {
                frame.store.update(cx, |store, cx| store.cancel(&key, cx));
            }
        })
        .words("stop cancel abort")
        .when(|frame, cx| active(frame, cx).is_some_and(|session| session.busy)),
        in_editor("editor.toggleBlame", "Blame 보기 토글", CodeEvent::ToggleBlame).words("git blame blame gutter"),
        in_editor("editor.toggleWrap", "자동 줄바꿈 켜기/끄기", CodeEvent::ToggleWrap)
            .words("soft word wrap line 자동 줄바꿈")
            .keys("⌥Z", "Alt+Z"),
        in_editor("editor.save", "저장", CodeEvent::Save).words("save file").keys("⌘S", "Ctrl+S"),
        in_editor("editor.toggleComment", "줄 주석 토글", CodeEvent::Edit(EditCommand::ToggleComment))
            .words("comment toggle line 주석")
            .keys("⌘/", "Ctrl+/"),
        in_editor("editor.selectNextOccurrence", "같은 단어 다음 것 선택", CodeEvent::Edit(EditCommand::SelectNextOccurrence))
            .words("select next occurrence word match 선택 단어")
            .keys("⌘D", "Ctrl+D"),
        in_editor("editor.moveLinesUp", "줄 위로 옮기기", CodeEvent::Edit(EditCommand::MoveLinesUp))
            .words("move line up 줄 이동 위로")
            .keys("⌥↑", "Alt+↑"),
        in_editor("editor.moveLinesDown", "줄 아래로 옮기기", CodeEvent::Edit(EditCommand::MoveLinesDown))
            .words("move line down 줄 이동 아래로")
            .keys("⌥↓", "Alt+↓"),
        in_editor("editor.copyLinesUp", "줄 위로 복사", CodeEvent::Edit(EditCommand::CopyLinesUp))
            .words("copy duplicate line up 줄 복사 위로")
            .keys("⇧⌥↑", "Shift+Alt+↑"),
        in_editor("editor.copyLinesDown", "줄 아래로 복사", CodeEvent::Edit(EditCommand::CopyLinesDown))
            .words("copy duplicate line down 줄 복사 아래로")
            .keys("⇧⌥↓", "Shift+Alt+↓"),
        in_editor("editor.nextChange", "다음 변경으로 이동", CodeEvent::NextChange)
            .words("next change diff hunk git 다음 변경")
            .keys("⌥F5", "Alt+F5")
            .when(has_doc),
        in_editor("editor.prevChange", "이전 변경으로 이동", CodeEvent::PrevChange)
            .words("prev previous change diff hunk git 이전 변경")
            .keys("⇧⌥F5", "Shift+Alt+F5")
            .when(has_doc),
        in_editor("editor.revertChange", "이 변경 되돌리기", CodeEvent::RevertChange)
            .words("revert undo change hunk git 되돌리기"),
        in_editor("editor.nextProblem", "다음 문제로 이동", CodeEvent::Language(LanguageCommand::NextProblem))
            .words("next problem error warning diagnostic 문제 오류")
            .keys("F8", "F8"),
        in_editor("editor.prevProblem", "이전 문제로 이동", CodeEvent::Language(LanguageCommand::PrevProblem))
            .words("prev previous problem error warning diagnostic 문제 오류")
            .keys("⇧F8", "Shift+F8"),
        in_editor("editor.definition", "정의로 이동", CodeEvent::Language(LanguageCommand::Definition))
            .words("go to definition declaration 정의 선언")
            .keys("F12", "F12"),
        in_editor("editor.references", "참조 찾기", CodeEvent::Language(LanguageCommand::References))
            .words("find references usages 참조 사용")
            .keys("⇧F12", "Shift+F12"),
        in_editor("editor.rename", "이름 바꾸기…", CodeEvent::Language(LanguageCommand::Rename))
            .words("rename symbol refactor 이름 변경")
            .keys("F2", "F2"),
        in_editor("editor.format", "문서 서식 맞추기", CodeEvent::Language(LanguageCommand::Format))
            .words("format document prettier rustfmt 서식 정렬")
            .keys("⇧⌥F", "Shift+Alt+F"),
        in_editor("editor.complete", "자동 완성 열기", CodeEvent::Language(LanguageCommand::Complete))
            .words("suggest completion autocomplete intellisense 자동 완성 제안")
            .keys("⌃Space", "Ctrl+Space"),
        in_editor("editor.restartServers", "언어 서버 다시 시작", CodeEvent::Language(LanguageCommand::Restart))
            .words("restart language server lsp 언어 서버"),
        in_editor("editor.sendToChat", "선택한 코드를 채팅으로 보내기", CodeEvent::SendSelectionToChat)
            .words("send selection chat composer code 채팅 보내기")
            .keys("⌘L", "Ctrl+L"),
        Command::new("run.execute", "실행", "실행", |frame, _, cx| {
            frame.update(cx, |_, cx| cx.emit(RunAction::Run));
        })
        .words("run execute start play file command 실행")
        .keys("⌃F5", "Ctrl+F5")
        .when(can_run),
        Command::new("run.manage", "실행", "실행 명령 관리…", |frame, _, cx| {
            frame.update(cx, |_, cx| cx.emit(RunAction::Manage));
        })
        .words("run command manage edit configure 실행 명령 관리")
        .when(has_folder),
        appearance("appearance.light", "화면 모드: 라이트", Mode::Light),
        appearance("appearance.dark", "화면 모드: 다크", Mode::Dark),
        appearance("appearance.system", "화면 모드: 자동(시스템)", Mode::System),
        Command::new("window.close", "화면", "창 닫기", |_, _, cx| cx.dispatch_action(&Quit))
            .words("close window quit")
            .keys("", "Alt+F4")
            // Like the React app, which has it for the menu bar in the window.
            .when(|_, _| !MAC),
        on_frame("help.checkUpdate", "도움말", "업데이트 확인", |frame, cx| {
            frame.updates.update(cx, |updates, cx| updates.check(true, cx));
        })
        .words("update version"),
        Command::new("help.github", "도움말", "GitHub 페이지", |_, _, cx| cx.open_url(REPO_URL)).words("github repository help"),
    ]);
    for entry in frame.ext_host.read(cx).commands() {
        let ext_id = entry.ext_id.clone();
        let cmd_id = entry.spec.id.clone();
        let id = format!("ext:{ext_id}/{cmd_id}");
        let keywords = format!("{} {} {}", entry.ext_name, ext_id, cmd_id);
        commands.push(
            Command::new(id, entry.ext_name, entry.spec.title, move |frame, _, cx| {
                let host = frame.read(cx).ext_host.clone();
                let (ext_id, cmd_id) = (ext_id.clone(), cmd_id.clone());
                host.update(cx, |host, cx| {
                    host.run_command(&ext_id, &cmd_id, Value::Null, true, cx).detach();
                });
            })
            .words(keywords),
        );
    }
    commands
}

fn switch_mode(frame: &mut Frame, lead: bool, cx: &mut Context<Frame>) {
    frame.store.update(cx, |store, cx| {
        let key = store.state.active_key.clone();
        store.change_mode(key.as_deref(), Some(lead), None, cx);
    });
}

/// The commands that can run now and match the query, with the matched characters of their titles.
/// Of equally good ones, those used last come first.
pub fn find(frame: &Entity<Frame>, query: &str, cx: &App) -> Vec<(Command, Vec<usize>)> {
    let frame = frame.read(cx);
    let mut commands = all(frame, cx);
    commands.retain(|command| (command.enabled)(frame, cx));
    let recent = recent(cx);
    commands.sort_by_key(|command| recent.iter().position(|id| *id == command.id).unwrap_or(usize::MAX));
    let more: Vec<_> = commands.iter().map(|c| format!("{} {} {}", c.category, c.title, c.keywords)).collect();
    let texts = commands.iter().zip(&more).map(|(command, more)| (command.title.as_str(), more.as_str()));
    let ranked = fuzzy::rank_with(query, texts, LIMIT);
    ranked.into_iter().map(|ranked| (commands[ranked.index].clone(), ranked.indices)).collect()
}
