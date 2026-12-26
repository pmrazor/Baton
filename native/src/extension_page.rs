//! The page of one extension, in a tab beside the conversations (`DocKind::Extension`). It shows and
//! does the same as the extensions view, through [`ExtensionsStore`].

use baton_core::lang_servers::{ServerSource, ServerStatus};
use baton_ext::{
    manifest::{Contributions, Place},
    protocol::Level,
};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
};
use serde_json::Value;

use crate::{
    ext_host::{ExtState, LogEntry},
    ext_view::icon_by_name,
    extension_dev::short_path,
    extensions_panel::{UNLIST, dev_pill, install_button, problem, progress, tile},
    extensions_store::{Extension, ExtensionsStore, FILE_ICONS, THEMES, server_specs, size_text, source_text},
    file_icons::{self, FileIconManifest, FileIcons},
    recent_folders::same_folder,
    settings::{self, SettingsTab},
    shell_frame::Frame,
    shell_menu::tip,
    theme::{MONO_FONT, text, tokens},
    themes::{self, ThemeData},
};

/// Only web addresses are opened, as in the React app.
fn web_address(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn state_text(server: &ServerStatus) -> String {
    match &server.source {
        ServerSource::Installed { version, outdated: false } => format!("Baton이 설치함 · {version}"),
        ServerSource::Installed { version, outdated: true } => format!("새 버전 있음 · 지금 {version}"),
        ServerSource::System { path } => format!("이 컴퓨터에 설치된 것을 사용 · {}", path.display()),
        ServerSource::Missing => "설치되지 않음".to_owned(),
    }
}

/// The endings and names of the files that its language servers are for.
fn supported_files(one: &Extension, cx: &App) -> Vec<String> {
    let installed = themes::installed(cx).iter().find(|installed| installed.manifest.id == one.id);
    let mut files: Vec<String> = match installed {
        Some(installed) => server_specs(installed)
            .into_iter()
            .flat_map(|spec| spec.languages)
            .flat_map(|language| language.extensions.into_iter().chain(language.filenames))
            .collect(),
        None => one.keywords.iter().filter(|keyword| keyword.starts_with('.')).cloned().collect(),
    };
    let mut seen = std::collections::HashSet::new();
    files.retain(|file| seen.insert(file.clone()));
    files
}

pub struct ExtensionPage {
    frame: Entity<Frame>,
    store: Entity<ExtensionsStore>,
    id: String,
    focus: FocusHandle,
    scroll: ScrollHandle,
    log_scroll: ScrollHandle,
    /// The last log entry that was drawn.
    last_log: Option<u64>,
    asked: bool,
    _subscriptions: [Subscription; 3],
}

impl ExtensionPage {
    pub fn new(frame: Entity<Frame>, id: String, cx: &mut Context<Self>) -> Self {
        let store = frame.read(cx).extensions.clone();
        let ext_host = frame.read(cx).ext_host.clone();
        let subscriptions = [
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.observe(&ext_host, |_, _, cx| cx.notify()),
            cx.observe_global::<FileIcons>(|_, cx| cx.notify()),
        ];
        Self {
            frame,
            store,
            id,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            log_scroll: ScrollHandle::new(),
            last_log: None,
            asked: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_id(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.id != id {
            self.id = id.to_owned();
            self.scroll.set_offset(Point::default());
            self.last_log = None;
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// Install, update, turn on or off, remove.
    fn actions(&self, one: &Extension, cx: &App) -> Div {
        let state = self.store.read(cx);
        let row = div().flex().flex_wrap().items_center().gap(px(6.)).min_h(px(24.));
        if let Some(busy) = state.busy(&one.id) {
            return row.child(progress(busy, cx));
        }
        let button = |action: &str, label: &'static str| {
            let name = format!("page-{action}-{}", one.id);
            let selector = name.clone();
            Button::new(SharedString::from(name)).debug_selector(move || selector.clone()).xsmall().label(label)
        };
        let (toggle, remove) = (self.store.clone(), self.store.clone());
        let (toggled, removed) = (one.id.clone(), one.id.clone());
        row.children((!one.installed() || one.update.is_some()).then(|| install_button(&self.store, "page-", one, cx)))
            .when_some(one.enabled, |row, enabled| {
                row.child(
                    button("toggle", if enabled { "사용 안 함" } else { "사용" })
                        .on_click(move |_, _, cx| toggle.update(cx, |store, cx| store.toggle(&toggled, cx))),
                )
                .when(one.is_dev(), |row| {
                    let (store, id) = (self.store.clone(), one.id.clone());
                    let reload = button("reload", "다시 불러오기");
                    row.child(reload.on_click(move |_, _, cx| store.update(cx, |store, cx| store.reload_dev(&id, cx))))
                })
                .child(button("delete", if one.is_dev() { UNLIST } else { "삭제" }).on_click(move |_, _, cx| remove.update(cx, |store, cx| store.uninstall(&removed, cx))))
            })
    }

    /// Where an extension that is being made comes from, and why its last save isn't in use.
    fn dev_folder(&self, one: &Extension, cx: &App) -> Option<Div> {
        let folder = one.dev_folder.clone()?;
        let t = tokens(cx);
        let store = self.frame.read(cx).store.clone();
        let is_open = store.read(cx).state.workspace.as_deref().is_some_and(|open| same_folder(open, &folder));
        let (frame, target) = (self.frame.clone(), folder.clone());
        let open = Button::new("page-open-folder")
            .debug_selector(|| "page-open-folder".into())
            .xsmall()
            .label("폴더 열기")
            .disabled(is_open)
            .on_click(move |_, _, cx| frame.update(cx, |frame, cx| frame.open_recent_folder(target.clone(), cx)));
        let error = self.store.read(cx).dev_error(&one.id).map(|error| {
            div()
                .debug_selector(|| "page-dev-error".into())
                .flex()
                .flex_col()
                .gap(px(2.))
                .text_size(text(12.))
                .child(div().text_color(t.danger).child(format!("폴더의 내용을 불러오지 못했어요: {error}")))
                .child(div().text_color(t.muted).child("고쳐서 저장할 때까지 마지막으로 불러온 내용을 써요."))
        });
        let path = div()
            .id("page-dev-path")
            .debug_selector(|| "page-dev-path".into())
            .flex_1()
            .min_w_0()
            .truncate()
            .font_family(MONO_FONT)
            .text_size(text(12.))
            .child(short_path(&folder))
            .tooltip(tip(folder));
        let card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .border_1()
            .border_color(t.border)
            .rounded(px(8.))
            .child(div().flex().items_center().gap(px(8.)).child(path).child(open))
            .children(error)
            .child(
                div()
                    .text_size(text(12.))
                    .text_color(t.muted)
                    .child(match one.enabled {
                        Some(true) => "파일을 저장하면 바로 반영돼요. 목록에서 빼도 이 폴더는 지워지지 않아요.",
                        _ => "사용하지 않는 동안에는 저장해도 반영되지 않아요. 목록에서 빼도 이 폴더는 지워지지 않아요.",
                    }),
            );
        Some(section("개발 폴더", cx).child(card))
    }

    fn server(&self, server: &ServerStatus, cx: &App) -> Div {
        let t = tokens(cx);
        let id = &server.spec.id;
        let busy = self.store.read(cx).busy(&self.id).is_some();
        let button = |action: &str, label: &'static str| {
            let name = format!("server-{action}-{id}");
            let selector = name.clone();
            Button::new(SharedString::from(name)).debug_selector(move || selector.clone()).xsmall().label(label).disabled(busy)
        };
        let download = |button: Button| {
            let (store, extension, server) = (self.store.clone(), self.id.clone(), id.clone());
            button.on_click(move |_, window, cx| {
                store.update(cx, |store, cx| store.download(&extension, vec![server.clone()], window, cx))
            })
        };
        let can = server.can_install && server.blocked.is_none();
        let buttons = match &server.source {
            ServerSource::Missing => vec![can.then(|| download(button("install", "설치").primary()))],
            ServerSource::Installed { outdated, .. } => {
                let (store, extension, server_id) = (self.store.clone(), self.id.clone(), id.clone());
                vec![
                    (*outdated && can).then(|| download(button("update", "업데이트").primary())),
                    Some(button("remove", "삭제").on_click(move |_, _, cx| {
                        store.update(cx, |store, cx| store.remove_servers(&extension, vec![server_id.clone()], cx))
                    })),
                ]
            }
            ServerSource::System { .. } => Vec::new(),
        };
        let size = server.size.map(size_text);
        let selector = format!("server-{id}");
        let muted = |words: String| div().text_size(text(12.)).text_color(t.muted).child(words);
        div()
            .debug_selector(move || selector.clone())
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(10.))
            .border_1()
            .border_color(t.border)
            .rounded(px(8.))
            .child(div().font_weight(FontWeight::MEDIUM).child(server.spec.name.clone()))
            .child(div().text_size(text(12.5)).child(state_text(server)))
            .child(muted(source_text(&server.spec)))
            .children(size.map(muted))
            .child(div().flex().flex_wrap().gap(px(6.)).children(buttons.into_iter().flatten()))
    }

    fn servers(&self, one: &Extension, cx: &App) -> Option<Div> {
        if !one.servers {
            return None;
        }
        let section = section("언어 서버", cx);
        if !one.installed() {
            return Some(section.child(note("설치하면 언어 서버의 상태를 볼 수 있어요.", cx)));
        }
        let rows: Vec<_> = self.store.read(cx).servers_of(&one.id).map(|server| self.server(server, cx)).collect();
        if rows.is_empty() {
            return Some(section.child(note("언어 서버 정보를 읽지 못했어요.", cx)));
        }
        Some(section.children(rows))
    }

    /// The themes of an installed extension with their colours.
    fn themes(&self, one: &Extension, cx: &App) -> Option<Div> {
        let installed = themes::installed(cx).iter().find(|installed| installed.manifest.id == one.id)?;
        let raw = installed.manifest.contributes.get(THEMES).and_then(Value::as_array)?;
        let t = tokens(cx);
        let rows = raw.iter().filter_map(ThemeData::parse).map(|theme| {
            let swatches = theme.swatches().map(|colour| {
                let swatch = div().size(px(14.)).rounded(px(4.)).border_1().border_color(t.border);
                swatch.bg(colour.unwrap_or(t.surface_3))
            });
            let selector = format!("page-theme-{}", theme.id);
            div()
                .debug_selector(move || selector.clone())
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(theme.name.clone())
                .child(div().flex().flex_none().gap(px(3.)).children(swatches))
        });
        let frame = self.frame.clone();
        let choose = Button::new("page-choose-theme")
            .debug_selector(|| "page-choose-theme".into())
            .xsmall()
            .label("테마 고르기")
            .on_click(move |_, window, cx| settings::open(&frame, SettingsTab::Look, window, cx));
        Some(section("테마", cx).children(rows).child(div().flex().child(choose)))
    }

    /// The file icon themes of an installed extension with a preview row and a "사용하기" button.
    fn file_icons(&self, one: &Extension, cx: &App) -> Option<Div> {
        let installed = themes::installed(cx).iter().find(|installed| installed.manifest.id == one.id)?;
        let raw = installed.manifest.contributes.get(FILE_ICONS).and_then(Value::as_array)?;
        let items: Vec<FileIconManifest> = raw.iter().filter_map(FileIconManifest::parse).collect();
        if items.is_empty() {
            return None;
        }
        let t = tokens(cx);
        let active_key = file_icons::chosen(cx).map(|entry| entry.key.as_str());
        let enabled = installed.enabled;
        let rows = items.into_iter().map(|item| {
            let key = format!("{}/{}", installed.manifest.id, item.id);
            let is_chosen = enabled && active_key == Some(key.as_str());
            let preview = file_icons::preview_images(&key, cx);
            let error = file_icons::preview_error(&key, cx).map(str::to_owned);
            let select_key = key.clone();
            let selector = format!("page-file-icons-{}", item.id);
            let button_id = format!("page-use-file-icons-{}", item.id);
            let button_selector = button_id.clone();
            let use_btn = Button::new(SharedString::from(button_id))
                .debug_selector(move || button_selector.clone())
                .xsmall()
                .when(!is_chosen, |btn| btn.primary())
                .label(if is_chosen { "사용 중" } else { "사용하기" })
                .disabled(!enabled || is_chosen)
                .on_click(move |_, _, cx| file_icons::choose(Some(&select_key), cx));
            div()
                .debug_selector(move || selector.clone())
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(item.name.clone())
                        .child(use_btn),
                )
                .children(preview.filter(|images| !images.is_empty()).map(|images| {
                    let row_selector = format!("page-file-icons-preview-{}", item.id);
                    div()
                        .debug_selector(move || row_selector.clone())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .p(px(10.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(t.border)
                        .bg(t.surface)
                        .children(images.into_iter().map(|image| {
                            img(image).size(px(20.)).flex_none().object_fit(ObjectFit::Contain)
                        }))
                }))
                .children(error.map(|err| div().text_size(text(12.)).text_color(t.danger).child(err)))
        });
        Some(section("파일 아이콘", cx).children(rows))
    }

    /// Code extension status, contributed views/commands, and manifest errors.
    fn code_section(&self, one: &Extension, cx: &App) -> Option<Div> {
        let ext_host = self.frame.read(cx).ext_host.clone();
        let host = ext_host.read(cx);
        let manifest_error = host.manifest_error(&one.id).map(str::to_owned);
        if !one.code && manifest_error.is_none() {
            return None;
        }
        let t = tokens(cx);
        let mut out = section("확장 기능", cx);

        if let Some(err) = manifest_error {
            return Some(
                out.child(
                    div()
                        .debug_selector(|| "page-manifest-error".into())
                        .text_size(text(12.5))
                        .text_color(t.danger)
                        .child(err),
                ),
            );
        }

        if !one.installed() {
            return Some(out.child(note("설치하면 이 확장이 추가하는 화면과 명령을 볼 수 있어요.", cx)));
        }

        let enabled = one.enabled == Some(true);
        let state = host.state(&one.id);
        let blocked = host.auto_start_blocked(&one.id);
        let (state_label, state_color, state_error) = if !enabled {
            ("사용 안 함", t.muted, None)
        } else {
            match &state {
                ExtState::Running => ("실행 중", t.ok, None),
                ExtState::Starting => ("시작 중…", t.muted, None),
                ExtState::Idle => ("멈춤", t.muted, None),
                ExtState::Failed(err) => ("멈춤", t.danger, Some(err.clone())),
            }
        };
        let restart_btn = enabled.then(|| {
            let ext_host = ext_host.clone();
            let id = one.id.clone();
            Button::new("page-ext-restart")
                .debug_selector(|| "page-ext-restart".into())
                .xsmall()
                .label("다시 시작")
                .on_click(move |_, _, cx| ext_host.update(cx, |host, cx| host.restart(&id, cx)))
        });
        let status_card = div()
            .debug_selector(|| "page-ext-state".into())
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .border_1()
            .border_color(t.border)
            .rounded(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().text_size(text(12.5)).font_weight(FontWeight::MEDIUM).text_color(state_color).child(state_label))
                    .children(restart_btn),
            )
            .children(state_error.map(|err| div().text_size(text(12.)).text_color(t.danger).child(err)))
            .when(blocked, |card| {
                card.child(div().text_size(text(11.5)).text_color(t.muted).child("반복해서 중지되어 자동 시작을 멈췄어요."))
            });
        out = out.child(status_card);

        let contrib = host.contributions(&one.id).cloned().or_else(|| {
            let installed = themes::installed(cx).iter().find(|item| item.manifest.id == one.id)?;
            Contributions::read(&installed.manifest.contributes).ok().flatten()
        });
        if let Some(contrib) = contrib {
            if !contrib.views.is_empty() {
                let rows = contrib.views.iter().map(|view| {
                    let place = match view.place {
                        Place::Side => "사이드바",
                        Place::Tab => "탭",
                    };
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .py(px(3.))
                        .text_size(text(12.5))
                        .child(Icon::new(icon_by_name(view.icon.as_deref())).size(px(14.)).text_color(t.muted))
                        .child(div().flex_1().min_w_0().truncate().child(view.title.clone()))
                        .child(div().flex_none().text_size(text(11.5)).text_color(t.muted).child(place))
                });
                out = out.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(text(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text_2).child("화면"))
                        .children(rows),
                );
            }
            if !contrib.commands.is_empty() {
                let rows = contrib.commands.iter().map(|cmd| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .py(px(3.))
                        .text_size(text(12.5))
                        .child(div().min_w_0().truncate().child(cmd.title.clone()))
                        .child(div().flex_none().font_family(MONO_FONT).text_size(text(11.5)).text_color(t.muted).child(cmd.id.clone()))
                });
                out = out.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(text(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text_2).child("명령"))
                        .children(rows),
                );
            }
        }
        Some(out)
    }

    /// Recent logs emitted by a code extension (last 200 entries), the newest at the bottom.
    fn logs_section(&self, one: &Extension, cx: &App) -> Option<Div> {
        let ext_host = self.frame.read(cx).ext_host.clone();
        let logs = ext_host.read(cx).logs(&one.id);
        if logs.is_empty() && !(one.code && one.installed()) {
            return None;
        }
        if logs.is_empty() {
            return Some(section("기록", cx).child(note("아직 기록이 없어요.", cx)));
        }
        let t = tokens(cx);
        let button = |name: &'static str, label: &'static str| Button::new(name).debug_selector(move || name.into()).xsmall().label(label);
        let (host, id) = (ext_host.clone(), one.id.clone());
        let copy = button("page-logs-copy", "복사").on_click(move |_, _, cx| {
            let words = logs_text(&host.read(cx).logs(&id));
            cx.write_to_clipboard(ClipboardItem::new_string(words));
        });
        let id = one.id.clone();
        let clear = button("page-logs-clear", "지우기")
            .on_click(move |_, _, cx| ext_host.update(cx, |host, cx| host.clear_logs(&id, cx)));
        let head = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(section_title("기록", cx).flex_1())
            .child(copy)
            .child(clear);
        let lines = logs.into_iter().map(|entry| {
            let (tag, color) = if entry.divider { ("", t.muted) } else { level_look(entry.level, cx) };
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .text_color(color)
                .child(div().flex_none().text_color(t.muted).child(entry.time))
                .when(!entry.divider, |line| line.child(div().flex_none().w(px(32.)).child(tag)))
                .child(div().flex_1().min_w_0().child(entry.text))
        });
        let content = div()
            .id("page-ext-logs")
            .debug_selector(|| "page-ext-logs".into())
            .flex()
            .flex_col()
            .gap(px(2.))
            .max_h(px(240.))
            .track_scroll(&self.log_scroll)
            .overflow_y_scroll()
            .p(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(t.border)
            .bg(t.code_bg)
            .font_family(MONO_FONT)
            .text_size(text(11.5))
            .line_height(text(16.))
            .children(lines);
        Some(div().flex().flex_col().gap(px(8.)).child(head).child(content))
    }

    /// Follows the newest log entry, unless the user has scrolled up to read.
    fn follow_logs(&mut self, cx: &App) {
        let last = self.frame.read(cx).ext_host.read(cx).last_log(&self.id);
        if last == self.last_log {
            return;
        }
        let below = self.log_scroll.max_offset().y + self.log_scroll.offset().y;
        if self.last_log.is_none() || below < px(8.) {
            self.log_scroll.scroll_to_bottom();
        }
        self.last_log = last;
    }

    fn details(&self, one: &Extension, cx: &App) -> Div {
        let t = tokens(cx);
        let row = |name: &'static str, value: AnyElement| {
            div()
                .flex()
                .items_start()
                .gap(px(12.))
                .py(px(5.))
                .border_b_1()
                .border_color(t.border)
                .child(div().flex_none().w(px(72.)).text_color(t.muted).child(name))
                .child(div().flex_1().min_w_0().child(value))
        };
        let words = |words: &str| div().child(words.to_owned()).into_any_element();
        let homepage = one.homepage.clone().map(|url| {
            if !web_address(&url) {
                return words(&url);
            }
            let open = url.clone();
            div()
                .id("page-homepage")
                .debug_selector(|| "page-homepage".into())
                .role(Role::Link)
                .tab_index(0)
                .w_full()
                .truncate()
                .text_color(t.accent)
                .border_1()
                .border_color(transparent_black())
                .focus_visible(|link| link.border_color(t.accent))
                .cursor_pointer()
                .on_click(move |_, _, cx| cx.open_url(&open))
                .child(url)
                .into_any_element()
        });
        let files = supported_files(one, cx);
        // One just made says nothing of itself yet.
        if one.author.is_none() && one.license.is_none() && homepage.is_none() && files.is_empty() {
            return div();
        }
        section("정보", cx)
            .gap(px(0.))
            .text_size(text(12.5))
            .children(one.author.as_deref().map(|author| row("만든 사람", words(author))))
            .children(one.license.as_deref().map(|license| row("라이선스", words(license))))
            .children(homepage.map(|homepage| row("홈페이지", homepage)))
            .children((!files.is_empty()).then(|| {
                let list = div().font_family(MONO_FONT).child(files.join(", ")).into_any_element();
                row("지원 파일", list)
            }))
    }
}

fn section_title(title: &'static str, cx: &App) -> Div {
    div().text_size(text(13.)).font_weight(FontWeight::MEDIUM).text_color(tokens(cx).muted).child(title)
}

fn section(title: &'static str, cx: &App) -> Div {
    div().flex().flex_col().gap(px(8.)).child(section_title(title, cx))
}

fn level_look(level: Level, cx: &App) -> (&'static str, Rgba) {
    let t = tokens(cx);
    match level {
        Level::Info => ("INFO", t.text_2),
        Level::Warn => ("WARN", t.warn),
        Level::Error => ("ERR", t.danger),
    }
}

/// The logs as they are copied.
fn logs_text(logs: &[LogEntry]) -> String {
    let lines = logs.iter().map(|entry| match (entry.divider, entry.level) {
        (true, _) => format!("{} {}\n", entry.time, entry.text),
        (false, Level::Info) => format!("{} INFO {}\n", entry.time, entry.text),
        (false, Level::Warn) => format!("{} WARN {}\n", entry.time, entry.text),
        (false, Level::Error) => format!("{} ERROR {}\n", entry.time, entry.text),
    });
    lines.collect()
}

fn note(words: &'static str, cx: &App) -> Div {
    div().text_size(text(12.5)).text_color(tokens(cx).muted).child(words)
}

impl Render for ExtensionPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if !std::mem::replace(&mut self.asked, true) {
            let store = self.store.clone();
            cx.defer(move |cx| store.update(cx, |store, cx| store.ensure_catalog(cx)));
        }
        let to_preview: Vec<_> =
            file_icons::entries(cx).iter().filter(|entry| entry.extension_id == self.id).cloned().collect();
        if !to_preview.is_empty() {
            cx.defer(move |cx| {
                for entry in &to_preview {
                    file_icons::ensure_preview(entry, cx);
                }
            });
        }
        self.follow_logs(cx);
        let state = self.store.read(cx);
        let page = div()
            .id("extension-page")
            .track_focus(&self.focus)
            .size_full()
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .bg(t.bg)
            .text_color(t.text);
        let Some(one) = state.extension(&self.id, cx) else {
            let words = match (state.loading(), state.load_error()) {
                (true, _) => "확장 목록을 불러오는 중이에요…".to_owned(),
                (false, Some(error)) => error.to_owned(),
                (false, None) => "이 확장을 찾을 수 없어요.".to_owned(),
            };
            let words = div().p(px(24.)).text_size(text(13.)).text_color(t.muted).child(words);
            return page.child(words.debug_selector(|| "page-missing".into()));
        };
        let publisher = one.publisher.as_ref().map(|publisher| format!("{publisher} · "));
        let version = match &one.update {
            Some(next) => format!("v{} → v{next}", one.version),
            None => format!("v{}", one.version),
        };
        let head = div()
            .flex()
            .items_start()
            .gap(px(14.))
            .child(tile(&one, 56., cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().min_w_0().text_size(text(20.)).font_weight(FontWeight::SEMIBOLD).child(one.name.clone()))
                            .children(one.is_dev().then(|| dev_pill(cx).debug_selector(|| "page-dev".into()))),
                    )
                    .child(
                        div()
                            .text_size(text(12.5))
                            .text_color(t.muted)
                            .child(format!("{}{version}", publisher.unwrap_or_default())),
                    )
                    .child(self.actions(&one, cx)),
            );
        let selector = format!("page-{}", one.id);
        let version_notice = (!one.installed() || one.update.is_some()).then(|| one.baton_notice()).flatten();
        let body = div()
            .debug_selector(move || selector.clone())
            .flex()
            .flex_col()
            .gap(px(20.))
            .w_full()
            .max_w(px(760.))
            .p(px(20.))
            .child(head)
            .children(version_notice.map(|notice| {
                div()
                    .debug_selector(|| "page-version-notice".into())
                    .text_size(text(12.5))
                    .text_color(t.warn)
                    .child(notice)
            }))
            .children(problem(&self.store, "page-", &one.id, cx))
            .children(one.description.clone().map(|words| div().text_size(text(13.5)).child(words)))
            .children(self.dev_folder(&one, cx))
            .children(self.code_section(&one, cx))
            .children(self.themes(&one, cx))
            .children(self.file_icons(&one, cx))
            .children(self.servers(&one, cx))
            .children(self.logs_section(&one, cx))
            .child(self.details(&one, cx));
        page.child(body)
    }
}
