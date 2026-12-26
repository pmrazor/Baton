//! What is below a transcript: the mode switch, waiting messages, the message box with its attachments and the
//! row of options. Follows `Composer.tsx`.

use std::path::PathBuf;

use baton_model::{AgentCommand, Attachment, QueuedMessage, Session, attachment_of};
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable as _,
    input::{self, Enter, IndentInline, InputEvent, MoveDown, MoveUp, Textarea, TextareaState},
    spinner::Spinner,
};
use gpui_kit_assets::IconName;

use crate::{
    chat_banners::OtherWork,
    composer_menu::icon,
    pickers::ComposerPickers,
    shell_menu::{Trigger, tip},
    store::{Store, StoreEvent},
    team_picker::mode_switch,
    theme::{Tokens, text, tokens},
};

/// The width of the text column with the space beside it, and that space; less in a narrow window.
const WIDTH: f32 = 820.;
const SIDE: f32 = 28.;
const NARROW_SIDE: f32 = 16.;
/// Beside a document, like `.pro-chat-panel .composer-wrap`.
const DOCKED_SIDE: f32 = 12.;
const NARROW_WINDOW: f32 = 900.;
const LINE: f32 = 24.;
/// The text grows to 260 px, then it scrolls.
const MAX_LINES: usize = 10;
const MAX_COMMANDS: usize = 8;

/// The area files can be dropped on; the message box shows it.
pub const DROP_AREA: &str = "chat-drop";

/// A message was sent or queued.
pub struct Sent;

impl EventEmitter<Sent> for Composer {}

pub struct Composer {
    store: Entity<Store>,
    key: String,
    pub input: Entity<TextareaState>,
    placeholder: String,
    attachments: Vec<Attachment>,
    attach_error: Option<String>,
    /// The highlighted command of the `/` menu, and whether it was closed for the text as it is.
    command: usize,
    commands_closed: bool,
    docked: bool,
    other_work: Entity<OtherWork>,
    pickers: Entity<ComposerPickers>,
    _subscriptions: [Subscription; 3],
}

/// The buttons at the end of the message box.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Buttons {
    /// `None`: not shown. Otherwise whether it can be pressed.
    send: Option<bool>,
    spinner: bool,
    stop: bool,
}

fn buttons(busy: bool, connecting: bool, has_draft: bool, can_send: bool) -> Buttons {
    let enabled = has_draft && can_send && !connecting;
    let send = (!busy || enabled).then_some(enabled);
    Buttons { send, spinner: connecting && !busy, stop: busy }
}

/// `connecting`: the name of the agent the conversation waits for.
fn placeholder(session: &Session, connecting: Option<&str>) -> String {
    if let Some(agent) = connecting {
        return format!("{agent} 연결 중…");
    }
    let text = if Store::is_read_only(session) {
        "끝난 작업은 이어서 대화할 수 없어요"
    } else if session.attach_error.is_some() {
        "연결되지 않은 대화예요 · 위의 [다시 시도]를 눌러 주세요"
    } else if session.busy {
        "응답 중에도 추가 메시지를 입력할 수 있어요"
    } else if session.parent.is_some() {
        "이 작업에 직접 지시하기 (총괄도 내용을 받아요)"
    } else if session.lead.is_some() {
        "총괄에게 지시하기"
    } else {
        "에이전트에게 메시지 보내기"
    };
    text.into()
}

/// Whether a message can be written for this conversation; it waits while the agent connects.
fn is_ready(session: &Session) -> bool {
    session.attach_error.is_none() && !Store::is_read_only(session)
}

/// The commands that complete `text`, which is "/word" so far.
fn matching<'a>(commands: &'a [AgentCommand], text: &str) -> Vec<&'a AgentCommand> {
    let Some(word) = text.strip_prefix('/').filter(|word| !word.contains(char::is_whitespace)) else { return Vec::new() };
    let word = word.to_lowercase();
    commands.iter().filter(|c| c.name.to_lowercase().starts_with(&word)).take(MAX_COMMANDS).collect()
}

/// What a paste attaches: images, or files copied elsewhere. Nothing if it also holds text, as from a web page.
enum Pasted {
    Files(Vec<PathBuf>),
    Images(Vec<Image>),
}

fn pasted(item: &ClipboardItem) -> Option<Pasted> {
    let (mut files, mut images) = (Vec::new(), Vec::new());
    for entry in item.entries() {
        match entry {
            ClipboardEntry::String(text) if !text.text().is_empty() => return None,
            ClipboardEntry::String(_) => {}
            ClipboardEntry::ExternalPaths(paths) => files.extend(paths.paths().iter().cloned()),
            ClipboardEntry::Image(image) => images.push(image.clone()),
        }
    }
    if !files.is_empty() {
        return Some(Pasted::Files(files));
    }
    (!images.is_empty()).then_some(Pasted::Images(images))
}

/// Files or snippets another view asked to send to the message box (`composerBus.ts`);
/// they wait for the conversation on screen.
#[derive(Default)]
struct AttachRequests {
    paths: Vec<PathBuf>,
    texts: Vec<String>,
}

impl Global for AttachRequests {}

/// Attaches files to the message being written in the conversation on screen.
pub fn attach_to_chat(paths: Vec<PathBuf>, cx: &mut App) {
    cx.default_global::<AttachRequests>().paths.extend(paths);
}

/// Appends a text snippet at the end of the message box of the conversation on screen.
pub fn insert_in_chat(text: String, cx: &mut App) {
    cx.default_global::<AttachRequests>().texts.push(text);
}

impl Composer {
    pub fn new(store: Entity<Store>, key: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, MAX_LINES).submit_on_enter(true));
        let typed = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            // With `submit_on_enter`, Shift+Enter has already inserted its newline.
            InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
            InputEvent::Change => {
                (this.command, this.commands_closed) = (0, false);
                cx.notify();
            }
            InputEvent::Focus | InputEvent::Blur => cx.notify(),
            _ => {}
        });
        let changed = cx.subscribe_in(&store, window, |this, _, event: &StoreEvent, window, cx| {
            let StoreEvent::Changed(changes) = event;
            if !changes.beyond_logs() {
                return;
            }
            let renamed = this.store.read(cx).current_key(&this.key) != this.key;
            let own_meta = changes.sessions.get(&this.key).is_some_and(|change| change.meta);
            let global = changes.session_list_changed
                || changes.agents_changed
                || changes.workspaces_changed
                || changes.teams_changed
                || changes.permissions_changed
                || changes.elicitations_changed
                || changes.active_changed;
            if !renamed && !own_meta && !global {
                return;
            }
            this.follow_store(window, cx);
            cx.notify();
        });
        let asked = cx.observe_global_in::<AttachRequests>(window, Self::take_requests);
        let mut this = Self {
            other_work: cx.new(|cx| OtherWork::new(store.clone(), key.clone(), cx)),
            pickers: cx.new(|cx| ComposerPickers::new(store.clone(), key.clone(), window, cx)),
            store,
            key,
            input,
            placeholder: String::new(),
            attachments: Vec::new(),
            attach_error: None,
            command: 0,
            commands_closed: false,
            docked: false,
            _subscriptions: [typed, changed, asked],
        };
        if this.session(cx).is_some_and(|s| s.draft)
            && let Some((text, attachments)) = this.store.update(cx, |store, _| store.take_unsent())
        {
            // Unlike `set_value` this leaves the cursor at the end.
            this.input.update(cx, |input, cx| input.insert(text, window, cx));
            this.attachments = attachments;
        }
        this.update_placeholder(window, cx);
        this.take_requests(window, cx);
        this
    }

    /// Whether it is shown in the narrow card beside a document.
    pub fn set_docked(&mut self, docked: bool, cx: &mut Context<Self>) {
        if docked != self.docked {
            self.docked = docked;
            cx.notify();
        }
    }

    fn take_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let waiting = cx
            .try_global::<AttachRequests>()
            .is_some_and(|requests| !requests.paths.is_empty() || !requests.texts.is_empty());
        if waiting && self.store.read(cx).state.active_key.as_deref() == Some(self.key.as_str()) {
            let (paths, texts) = {
                let requests = cx.default_global::<AttachRequests>();
                (std::mem::take(&mut requests.paths), std::mem::take(&mut requests.texts))
            };
            if !paths.is_empty() {
                self.attach(paths, cx);
            }
            for text in texts {
                self.insert_snippet(&text, window, cx);
            }
        }
    }

    fn insert_snippet(&mut self, snippet: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_attach(cx) || self.is_composing(window, cx) {
            return;
        }
        self.input.update(cx, |input, cx| {
            let existing = input.value().to_string();
            let addition = crate::code_text::append_chat_text(&existing, snippet);
            let end_utf16 = existing.encode_utf16().count();
            input.replace_text_in_range(Some(end_utf16..end_utf16), &addition, window, cx);
            let end = input.text().len();
            input.set_selected_range(end..end, cx);
        });
        cx.notify();
    }

    fn session<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        self.store.read(cx).state.session(&self.key)
    }

    /// The conversation may go on under a new key, or an unused one may be replaced; what was written stays.
    fn follow_store(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.store.read(cx).current_key(&self.key);
        if key != self.key {
            let key = key.to_owned();
            self.other_work = cx.new(|cx| OtherWork::new(self.store.clone(), key.clone(), cx));
            self.pickers = cx.new(|cx| ComposerPickers::new(self.store.clone(), key.clone(), window, cx));
            self.key = key;
        }
        if self.session(cx).is_none() && self.store.read(cx).connecting.is_some() && self.has_draft(cx) {
            let text = self.input.read(cx).value().to_string();
            let attachments = std::mem::take(&mut self.attachments);
            self.input.update(cx, |input, cx| input.set_value("", window, cx));
            self.store.update(cx, |store, _| store.keep_unsent(text, attachments));
        }
        self.update_placeholder(window, cx);
    }

    fn update_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else { return };
        let text = placeholder(session, self.connecting(cx).as_deref());
        if self.placeholder != text {
            self.placeholder.clone_from(&text);
            self.input.update(cx, |input, cx| input.set_placeholder(text, window, cx));
        }
    }

    /// The agent this conversation is being connected to.
    fn connecting(&self, cx: &App) -> Option<String> {
        let store = self.store.read(cx);
        let session = store.state.session(&self.key).filter(|_| store.is_attaching(&self.key))?;
        let agent = store.state.agents.iter().find(|a| a.id == session.agent_id);
        Some(agent.map_or(&session.agent_id, |a| &a.name).clone())
    }

    fn has_draft(&self, cx: &App) -> bool {
        !self.attachments.is_empty() || !self.input.read(cx).value().trim().is_empty()
    }

    pub(crate) fn can_send(&self, cx: &App) -> bool {
        self.store.read(cx).is_online() && self.can_attach(cx)
    }

    /// Whether files can be attached now.
    pub fn can_attach(&self, cx: &App) -> bool {
        self.session(cx).is_some_and(is_ready) && self.connecting(cx).is_none()
    }

    /// The input method still holds marked text, so Enter and Escape belong to it.
    pub fn is_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.input.update(cx, |input, cx| input.marked_text_range(window, cx).is_some())
    }

    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing(window, cx) || !self.has_draft(cx) || !self.can_send(cx) {
            return;
        }
        let text = self.input.read(cx).value().trim().to_owned();
        let attachments = std::mem::take(&mut self.attachments);
        self.attach_error = None;
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(Sent);
        self.store.update(cx, |store, cx| store.send(&self.key, text, attachments, cx));
        cx.notify();
    }

    // ---- attachments ----

    pub fn attach(&mut self, paths: impl IntoIterator<Item = PathBuf>, cx: &mut Context<Self>) {
        if !self.can_attach(cx) {
            return;
        }
        self.attach_error = None;
        for path in paths {
            let path = path.to_string_lossy();
            if self.attachments.iter().all(|a| a.path != path) {
                self.attachments.push(attachment_of(&path));
            }
        }
        cx.notify();
    }

    fn detach(&mut self, path: &str, cx: &mut Context<Self>) {
        self.attachments.retain(|a| a.path != path);
        cx.notify();
    }

    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options =
            PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some("첨부할 파일".into()) };
        let picked = cx.prompt_for_paths(options);
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            this.update_in(cx, |this, window, cx| {
                match picked {
                    Ok(Ok(paths)) => this.attach(paths.unwrap_or_default(), cx),
                    Ok(Err(error)) => {
                        this.attach_error = Some(format!("파일 선택 창을 열 수 없어요: {error}"));
                        cx.notify();
                    }
                    Err(_) => {}
                }
                this.input.update(cx, |input, cx| input.focus(window, cx));
            })
            .ok();
        })
        .detach();
    }

    /// Whether the paste was taken, so that nothing is inserted as text.
    fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        match pasted(item) {
            None => return false,
            Some(_) if !self.can_attach(cx) => {}
            Some(Pasted::Files(paths)) => self.attach(paths, cx),
            Some(Pasted::Images(images)) => images.into_iter().for_each(|image| self.paste_image(image, cx)),
        }
        true
    }

    /// A pasted picture has no file yet: it is kept in the folder's `.baton` first.
    fn paste_image(&mut self, image: Image, cx: &mut Context<Self>) {
        let name = format!("pasted.{}", image.format.extension());
        let Some(saved) = self.store.read(cx).save_attachment(&self.key, &name, image.bytes) else { return };
        cx.spawn(async move |this, cx| {
            let saved = saved.await;
            this.update(cx, |this, cx| match saved {
                Ok(path) => this.attach([path.into()], cx),
                Err(error) => {
                    this.attach_error = Some(format!("붙여넣은 이미지를 저장하지 못했어요: {error}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    // ---- the "/" menu ----

    fn commands(&self, cx: &App) -> Vec<AgentCommand> {
        if self.commands_closed {
            return Vec::new();
        }
        let all = self.session(cx).and_then(|s| s.commands.as_deref()).unwrap_or_default();
        matching(all, &self.input.read(cx).value()).into_iter().cloned().collect()
    }

    fn pick_command(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = format!("/{name} ");
        self.input.update(cx, |input, cx| {
            let end = 0..input.value().encode_utf16().count();
            input.replace_text_in_range(Some(end), &text, window, cx);
            input.focus(window, cx);
        });
        self.commands_closed = true;
        cx.notify();
    }

    fn move_command(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.commands(cx).len();
        if count == 0 || self.is_composing(window, cx) {
            return;
        }
        cx.stop_propagation();
        self.command = (self.command.min(count - 1) + if down { 1 } else { count - 1 }) % count;
        cx.notify();
    }

    /// Enter or Tab.
    fn accept_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands(cx);
        let Some(command) = commands.get(self.command.min(commands.len().saturating_sub(1))) else { return };
        if !self.is_composing(window, cx) {
            cx.stop_propagation();
            self.pick_command(&command.name, window, cx);
        }
    }

    fn close_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.commands(cx).is_empty() && !self.is_composing(window, cx) {
            cx.stop_propagation();
            self.commands_closed = true;
            cx.notify();
        }
    }

    // ---- drawing ----

    fn render_queue(&self, session: &Session, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let row = |(n, message): (usize, &QueuedMessage)| {
            let id = message.id.clone();
            let names = message.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
            let text = message.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let files = (!text.is_empty() && !names.is_empty()).then(|| {
                div()
                    .id(("queued-files", n))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .text_size(crate::theme::text(11.5))
                    .text_color(t.muted)
                    .tooltip(tip(names.clone()))
                    .child(icon(IconName::Paperclip, 11.))
                    .child(message.attachments.len().to_string())
            });
            let full = if text.is_empty() { names.clone() } else { message.text.clone() };
            let mut remove = Trigger::new(("unqueue", n)).size(px(22.)).justify_center().rounded(px(6.)).named("대기열에서 삭제");
            remove.hovered = Some((t.hover.into(), t.text.into()));
            let remove = remove.text_color(t.muted).child(icon(IconName::Close, 13.)).on_click(cx.listener(
                move |this, _, _, cx| this.store.update(cx, |store, cx| store.unqueue(&this.key, &id, cx)),
            ));
            div()
                .id(("queued", n))
                .flex()
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .pl(px(10.))
                .pr(px(6.))
                .py(px(5.))
                .rounded(px(10.))
                .border_1()
                .border_color(t.border)
                .bg(t.surface)
                .child(
                    div()
                        .id("text")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(crate::theme::text(13.))
                        .text_color(t.text_2)
                        .tooltip(tip(full))
                        .child(if text.is_empty() { names } else { text }),
                )
                .children(files)
                .child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(10.))
                        .bg(t.surface_2)
                        .text_size(crate::theme::text(11.))
                        .line_height(relative(1.5))
                        .text_color(t.muted)
                        .child("대기 중"),
                )
                .child(remove)
        };
        let title = if session.lead.is_some() {
            "응답이 끝나면 이어서 보내요 · 총괄이 도구를 쓸 때 먼저 전달될 수 있어요"
        } else {
            "응답이 끝나면 이어서 보내요"
        };
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .mb(px(8.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(14.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface_2)
            .line_height(relative(1.4))
            .child(div().px(px(2.)).pb(px(2.)).text_size(text(12.)).text_color(t.muted).child(title))
            .children(session.queued.iter().enumerate().map(row))
    }

    fn render_attachment(&self, n: usize, a: &Attachment, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let (path, name) = (a.path.clone(), format!("{} 빼기", a.name));
        let remove = move |button: Trigger| {
            button.aria_label(name).on_click(cx.listener(move |this, _, _, cx| this.detach(&path, cx)))
        };
        let open = {
            let path = PathBuf::from(&a.path);
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| cx.open_with_system(&path)
        };
        let frame = div().id(("attachment", n)).debug_selector(move || format!("attachment-{n}")).flex_none();
        let frame = frame.tooltip(tip(a.path.clone()));
        if a.image {
            let muted = t.muted;
            let broken = move || {
                let middle = div().flex().size_full().items_center().justify_center().text_color(muted);
                middle.child(icon(IconName::Image, 18.)).into_any_element()
            };
            let picture = img(PathBuf::from(&a.path)).size_full().rounded(px(9.)).object_fit(ObjectFit::Cover);
            let shadow = BoxShadow {
                color: black().opacity(0.15),
                offset: point(px(0.), px(1.)),
                blur_radius: px(4.),
                spread_radius: px(0.),
                inset: false,
            };
            let mut button = Trigger::new(("detach", n)).absolute().top(px(-6.)).right(px(-6.)).p(px(3.)).rounded(px(10.)).border_1();
            button.hovered = Some((t.surface.into(), t.text.into()));
            let button = button
                .border_color(t.border)
                .bg(t.surface)
                .shadow(vec![shadow])
                .text_color(t.text_2)
                .child(icon(IconName::Close, 12.));
            let tile = div()
                .id("open")
                .size(px(56.))
                .rounded(px(10.))
                .border_1()
                .border_color(t.border)
                .bg(t.surface_2)
                .overflow_hidden()
                .hover(|d| d.border_color(t.accent))
                .child(picture.with_fallback(broken))
                .on_click(open);
            return frame.relative().child(tile).child(remove(button)).into_any_element();
        }
        let kind = if a.video == Some(true) { IconName::Film } else { IconName::FileText };
        let mut button = Trigger::new(("detach", n)).p(px(1.)).rounded(px(4.)).text_color(t.muted);
        button.hovered = Some((t.hover.into(), t.text.into()));
        frame
            .flex()
            .items_center()
            .gap(px(5.))
            .max_w(px(240.))
            .pl(px(8.))
            .pr(px(6.))
            .py(px(3.))
            .rounded(px(8.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface_2)
            .text_size(text(12.5))
            .text_color(t.text_2)
            .child(icon(kind, 13.))
            .child(div().min_w_0().truncate().child(a.name.clone()))
            .child(remove(button.child(icon(IconName::Close, 12.))))
            .into_any_element()
    }

    fn render_buttons(&self, session: &Session, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let Buttons { send, spinner, stop } =
            buttons(session.busy, self.connecting(cx).is_some(), self.has_draft(cx), self.can_send(cx));
        let square = |id| Trigger::new(id).size(px(34.)).justify_center().rounded(px(10.));
        let send = send.map(|enabled| {
            let name = if session.busy { "대기열에 추가 (Enter)" } else { "전송 (Enter)" };
            let button = square("send").named(name);
            let button = match spinner {
                true => button.child(Spinner::new().small().color(t.muted.into())),
                false => button.child(icon(IconName::ArrowUp, 17.)),
            };
            if !enabled {
                return button.bg(t.surface_3).text_color(t.muted);
            }
            button.bg(t.accent).text_color(t.on_accent).on_click(cx.listener(|this, _, window, cx| {
                this.submit(window, cx);
                this.input.update(cx, |input, cx| input.focus(window, cx));
            }))
        });
        let stop = stop.then(|| {
            let mut button = square("stop").named("중단 (Esc)").border_1().border_color(t.border).text_color(t.text_2);
            button.hovered = Some((t.hover.into(), t.text_2.into()));
            // The icon set has no filled square.
            button.child(div().size(px(10.)).rounded(px(1.5)).bg(t.text_2)).on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |store, cx| store.cancel(&this.key, cx));
            }))
        });
        div().flex().flex_none().gap(px(6.)).mr(px(4.)).mb(px(4.)).children(send).children(stop)
    }

    fn render_commands(&self, commands: Vec<AgentCommand>, cx: &Context<Self>) -> Option<Deferred> {
        let t = tokens(cx);
        let selected = self.command.min(commands.len().checked_sub(1)?);
        let rows = commands.into_iter().enumerate().map(|(i, command)| {
            let name = command.name.clone();
            let small = |text: String| div().text_size(crate::theme::text(12.5)).text_color(t.muted).child(text);
            div()
                .id(("command", i))
                .debug_selector(move || format!("command-{i}"))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .py(px(7.))
                .rounded(px(8.))
                .when(i == selected, |d| d.bg(t.hover))
                .child(div().flex_none().font_family(crate::theme::MONO_FONT).text_size(text(13.)).child(format!("/{name}")))
                .children(command.hint.map(|hint| small(hint).flex_none().text_size(text(12.)).text_color(t.accent)))
                .child(small(command.description).flex_1().min_w_0().truncate())
                .on_hover(cx.listener(move |this, over, _, cx| {
                    if *over && this.command != i {
                        this.command = i;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| this.pick_command(&name, window, cx)))
        });
        let menu = div()
            .id("commands")
            .absolute()
            .bottom(relative(1.))
            .left_0()
            .right_0()
            .mb(px(6.))
            .max_h(px(300.))
            .overflow_y_scroll()
            .occlude()
            .p(px(6.))
            .rounded(px(12.))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .shadow(crate::composer_menu::shadow(cx))
            .children(rows);
        Some(deferred(menu))
    }

    fn render_box(&self, session: &Session, focused: bool, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let ready = self.can_attach(cx);
        let mut add = Trigger::new("attach").size(px(34.)).justify_center().rounded(px(10.)).ml(px(4.)).mb(px(4.));
        add = add.text_color(t.muted).named("파일·이미지 첨부").child(icon(IconName::Plus, 18.));
        if ready {
            add.hovered = Some((t.hover.into(), t.text.into()));
            add = add.on_click(cx.listener(|this, _, window, cx| this.pick_files(window, cx)));
        } else {
            add = add.opacity(0.45);
        }
        let this = cx.weak_entity();
        let text = Textarea::new(&self.input)
            .appearance(false)
            .bordered(false)
            .text_size(text(15.))
            .line_height(text(LINE))
            .on_paste(move |item, _, cx| this.update(cx, |this, cx| this.paste(item, cx)).unwrap_or(false));
        // The field itself has 10 and 8 px of the 12 and 9.
        let text = div().flex_1().min_w_0().px(px(2.)).py(px(1.)).child(text);
        let row = div().flex().items_end().child(add).child(text).child(div().w(px(8.))).child(self.render_buttons(session, cx));

        let files = self.attachments.iter().enumerate().map(|(n, a)| self.render_attachment(n, a, cx));
        let error = self.attach_error.clone().map(|text| div().text_size(crate::theme::text(12.)).text_color(t.danger).child(text));
        let shown = !self.attachments.is_empty() || error.is_some();
        let list = div().flex().flex_wrap().items_end().gap(px(6.)).pt(px(8.)).pr(px(4.)).pl(px(6.)).mb(px(8.));
        let shadow = BoxShadow {
            color: black().opacity(0.06),
            offset: point(px(0.), px(2.)),
            blur_radius: px(10.),
            spread_radius: px(0.),
            inset: false,
        };
        let commands = self.render_commands(self.commands(cx), cx);
        div()
            .relative()
            .flex()
            .flex_col()
            .p(px(4.))
            .rounded(px(18.))
            .border_1()
            .border_color(if focused { focus_border(t) } else { t.border })
            .bg(t.surface)
            .shadow(vec![shadow])
            .when(ready, |d| d.group_drag_over::<ExternalPaths>(DROP_AREA, |d| d.border_color(t.accent).border_dashed()))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| this.move_command(false, window, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| this.move_command(true, window, cx)))
            .capture_action(cx.listener(|this, enter: &Enter, window, cx| {
                if !enter.shift {
                    this.accept_command(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| this.accept_command(window, cx)))
            .capture_action(cx.listener(|this, _: &input::Escape, window, cx| this.close_commands(window, cx)))
            .when(shown, |d| d.child(list.children(files).children(error)))
            .child(row)
            .children(commands)
    }
}

/// `color-mix(in srgb, var(--accent) 55%, var(--border))`
fn focus_border(t: Tokens) -> Rgba {
    let mix = |a: f32, b: f32| a * 0.55 + b * 0.45;
    let (a, b) = (t.accent, t.border);
    Rgba { r: mix(a.r, b.r), g: mix(a.g, b.g), b: mix(a.b, b.b), a: 1. }
}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.clone();
        let Some(session) = store.read(cx).state.session(&self.key) else { return Empty.into_any_element() };
        let side = match window.viewport_size().width <= px(NARROW_WINDOW) {
            _ if self.docked => DOCKED_SIDE,
            true => NARROW_SIDE,
            false => SIDE,
        };
        let focused = self.input.focus_handle(cx).is_focused(window);
        div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(WIDTH))
            .mx_auto()
            .px(px(side))
            .pb(px(if self.docked { 10. } else { 12. }))
            .text_size(text(14.))
            .line_height(relative(1.6))
            .children(mode_switch(&self.store, &self.key, cx))
            .child(self.other_work.clone())
            .when(!session.queued.is_empty(), |d| d.child(self.render_queue(session, cx)))
            .child(self.render_box(session, focused, cx))
            .child(self.pickers.clone())
            .into_any_element()
    }
}

#[cfg(test)]
#[path = "composer_tests.rs"]
mod tests;
