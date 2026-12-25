//! What takes the place of the list of MCP servers: the form for one server, and the import of pasted
//! JSON or TOML.

use baton_core::mcp::{McpCheckResult, McpEnvVar};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Icon, Sizable as _,
    button::ButtonVariants as _,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
};
use gpui_kit_assets::IconName;

use crate::{
    mcp_edit::{self, Draft, Errors, Format, Import},
    settings,
    settings_mcp::{McpPanel, View, button, check_banner, failed_check, failure, segments, title},
    theme::{MONO_FONT, text, tokens},
};

const JSON_EXAMPLE: &str = r#"{
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/path"]
    }
  }
}"#;

const TOML_EXAMPLE: &str = r#"[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
env = { GITHUB_TOKEN = "…" }"#;

/// A variable or a header.
struct Pair {
    name: Entity<InputState>,
    value: Entity<InputState>,
    /// Whether the value can be read; it is a secret.
    shown: bool,
    _changes: [Subscription; 2],
}

impl Pair {
    fn new(headers: bool, pair: McpEnvVar, window: &mut Window, cx: &mut Context<McpPanel>) -> Self {
        let hint = if headers { "헤더 이름 (예: Authorization)" } else { "변수 이름" };
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(pair.name));
        let value = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("값").default_value(pair.value));
        let changes = [&name, &value].map(|input| on_edit(input, |errors| errors.pairs = None, window, cx));
        Self { name, value, shown: false, _changes: changes }
    }

    fn read(&self, cx: &App) -> McpEnvVar {
        McpEnvVar { name: self.name.read(cx).value().to_string(), value: self.value.read(cx).value().to_string() }
    }
}

/// Typing takes back the field's error, Enter saves.
fn on_edit(input: &Entity<InputState>, clear: fn(&mut Errors), window: &mut Window, cx: &mut Context<McpPanel>) -> Subscription {
    cx.subscribe_in(input, window, move |this, input, event: &InputEvent, window, cx| match event {
        InputEvent::Change => {
            if let View::Form(form) = &mut this.view {
                clear(&mut form.errors);
                cx.notify();
            }
        }
        InputEvent::PressEnter { .. } if !input.read(cx).is_composing() => this.submit(window, cx),
        _ => {}
    })
}

pub(crate) struct Form {
    /// The name of the server that is edited; `None` for a new one.
    editing: Option<String>,
    http: bool,
    enabled: bool,
    pub(crate) name: Entity<InputState>,
    pub(crate) command: Entity<InputState>,
    args: Entity<TextareaState>,
    pub(crate) url: Entity<InputState>,
    env: Vec<Pair>,
    headers: Vec<Pair>,
    /// What the form began with: it is unsaved once the draft differs from this.
    start: Draft,
    errors: Errors,
    /// Waits for the check; dropping it forgets the answer.
    checking: Option<Task<()>>,
    result: Option<McpCheckResult>,
    expanded: bool,
    _changes: [Subscription; 3],
}

impl Form {
    pub(crate) fn new(editing: Option<String>, draft: Draft, window: &mut Window, cx: &mut Context<McpPanel>) -> Self {
        let start = draft.clone();
        let mut field = |hint: &'static str, value: String, clear: fn(&mut Errors)| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(value));
            let changes = on_edit(&input, clear, window, cx);
            (input, changes)
        };
        let (name, name_changes) = field("예: filesystem", draft.name, |errors| errors.name = None);
        let (command, command_changes) = field("예: npx", draft.command, |errors| errors.command = None);
        let (url, url_changes) = field("https://example.com/mcp", draft.url, |errors| errors.url = None);
        let args = cx.new(|cx| {
            let hint = "-y\n@modelcontextprotocol/server-filesystem\n/path/to/dir";
            TextareaState::new(window, cx).auto_grow(3, 8).placeholder(hint).default_value(draft.args)
        });
        let mut pairs = |headers, pairs: Vec<McpEnvVar>| pairs.into_iter().map(|pair| Pair::new(headers, pair, window, cx)).collect();
        let (env, headers) = (pairs(false, draft.env), pairs(true, draft.headers));
        name.update(cx, |name, cx| name.focus(window, cx));
        Self {
            editing,
            http: draft.http,
            enabled: draft.enabled,
            name,
            command,
            args,
            url,
            env,
            headers,
            start,
            errors: Errors::default(),
            checking: None,
            result: None,
            expanded: false,
            _changes: [name_changes, command_changes, url_changes],
        }
    }

    /// Whether something was typed that is not saved: the draft differs from the one the form began with.
    pub(crate) fn unsaved(&self, cx: &App) -> bool {
        self.draft(cx) != self.start
    }

    fn draft(&self, cx: &App) -> Draft {
        let read = |pairs: &[Pair]| pairs.iter().map(|pair| pair.read(cx)).collect();
        Draft {
            name: self.name.read(cx).value().to_string(),
            enabled: self.enabled,
            http: self.http,
            command: self.command.read(cx).value().to_string(),
            args: self.args.read(cx).value().to_string(),
            env: read(&self.env),
            url: self.url.read(cx).value().to_string(),
            headers: read(&self.headers),
        }
    }

    #[cfg(test)]
    pub(crate) fn masked(&self, cx: &App) -> Vec<bool> {
        let pairs = if self.http { &self.headers } else { &self.env };
        pairs.iter().map(|pair| pair.value.read(cx).presentation().is_masked()).collect()
    }

    fn pairs(&mut self) -> &mut Vec<Pair> {
        if self.http { &mut self.headers } else { &mut self.env }
    }
}

pub(crate) struct Importer {
    format: Format,
    pub(crate) input: Entity<TextareaState>,
    preview: Option<Result<Import, String>>,
    /// Reads the text; dropping it forgets the answer, so a slow one can't replace that for newer text.
    reading: Option<Task<()>>,
    examples: bool,
    _changes: Subscription,
}

impl Importer {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<McpPanel>) -> Self {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(8, 16).placeholder(TOML_EXAMPLE));
        let changes = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.preview(window, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        Self { format: Format::Auto, input, preview: None, reading: None, examples: false, _changes: changes }
    }

    /// Pasted text that is not imported yet.
    pub(crate) fn unsaved(&self, cx: &App) -> bool {
        !self.input.read(cx).value().trim().is_empty()
    }
}

impl McpPanel {
    fn form(&mut self) -> Option<&mut Form> {
        match &mut self.view {
            View::Form(form) => Some(form),
            _ => None,
        }
    }

    /// The draft, if nothing is wrong with it; otherwise the form says what is.
    fn valid_draft(&mut self, cx: &mut Context<Self>) -> Option<Draft> {
        let View::Form(form) = &mut self.view else { return None };
        let others = self.servers.iter().filter(|server| Some(&server.name) != form.editing.as_ref());
        let others: Vec<_> = others.map(|server| server.name.clone()).collect();
        let draft = form.draft(cx);
        form.errors = draft.errors(&others);
        cx.notify();
        (!form.errors.any()).then_some(draft)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(draft) = self.valid_draft(cx) else { return };
        let (server, editing) = (draft.server(), self.form().and_then(|form| form.editing.clone()));
        let mut next = self.servers.clone();
        match editing.and_then(|name| next.iter_mut().find(|server| server.name == name)) {
            Some(old) => *old = server,
            None => next.push(server),
        }
        self.save(next, "MCP 서버를 저장하지 못했어요", window, cx);
    }

    fn check_draft(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        let Some(draft) = self.valid_draft(cx) else { return };
        let work = api.check(draft.server());
        let task = cx.spawn(async move |this, cx| {
            let result = work.await.unwrap_or_else(failed_check);
            let _ = this.update(cx, |this, cx| {
                if let Some(form) = this.form() {
                    form.checking = None;
                    form.result = Some(result);
                    cx.notify();
                }
            });
        });
        if let Some(form) = self.form() {
            form.result = None;
            form.expanded = false;
            form.checking = Some(task);
        }
    }

    fn set_http(&mut self, http: bool, _: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form() else { return };
        if form.http == http {
            return;
        }
        form.http = http;
        form.errors = Errors::default();
        form.checking = None;
        form.result = None;
        cx.notify();
    }

    fn add_pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(http) = self.form().map(|form| form.http) else { return };
        let pair = Pair::new(http, McpEnvVar { name: String::new(), value: String::new() }, window, cx);
        pair.name.update(cx, |name, cx| name.focus(window, cx));
        if let Some(form) = self.form() {
            form.pairs().push(pair);
            form.errors.pairs = None;
        }
        cx.notify();
    }

    fn remove_pair(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form() else { return };
        if at >= form.pairs().len() {
            return;
        }
        form.pairs().remove(at);
        form.errors.pairs = None;
        // What had the focus may be gone.
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn show_value(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pair) = self.form().and_then(|form| form.pairs().get_mut(at)) else { return };
        pair.shown = !pair.shown;
        let (value, masked) = (pair.value.clone(), !pair.shown);
        value.update(cx, |value, cx| value.set_masked(masked, window, cx));
        cx.notify();
    }

    fn set_format(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        if let View::Import(import) = &mut self.view {
            import.format = format;
            let example = if format == Format::Json { JSON_EXAMPLE } else { TOML_EXAMPLE };
            import.input.update(cx, |input, cx| input.set_placeholder(example, window, cx));
            self.preview(window, cx);
        }
    }

    /// Reads the text again, away from the main thread: it may be long.
    fn preview(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let taken: Vec<_> = self.servers.iter().map(|server| server.name.clone()).collect();
        let View::Import(import) = &mut self.view else { return };
        let (text, format) = (import.input.read(cx).value().to_string(), import.format);
        cx.notify();
        if text.trim().is_empty() {
            import.preview = None;
            import.reading = None;
            return;
        }
        let work = cx.background_spawn(async move { mcp_edit::import_text(&text, format, &taken) });
        import.reading = Some(cx.spawn(async move |this, cx| {
            let preview = work.await;
            let _ = this.update(cx, |this, cx| {
                if let View::Import(import) = &mut this.view {
                    import.preview = Some(preview);
                    import.reading = None;
                    cx.notify();
                }
            });
        }));
    }

    fn add_imported(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let View::Import(Importer { preview: Some(Ok(found)), reading: None, .. }) = &self.view else { return };
        if !found.servers.is_empty() {
            let next = self.servers.iter().chain(&found.servers).cloned().collect();
            self.save(next, "MCP 서버를 가져오지 못했어요", window, cx);
        }
    }

    // ---- drawing ----

    /// The way back to the list and the title.
    fn head(&self, text: &'static str, cx: &Context<Self>) -> Div {
        let back = button("mcp-back".into())
            .ghost()
            .icon(Icon::new(IconName::ArrowLeft))
            .label("MCP 서버 목록")
            .disabled(self.saving)
            .on_click(cx.listener(|this, _, window, cx| this.show_list(window, cx)));
        div().child(div().flex().child(back)).child(settings::heading(text, cx).mt(px(8.)))
    }

    fn cancel(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let cancel = button("mcp-cancel".into()).label("취소").disabled(self.saving);
        cancel.on_click(cx.listener(|this, _, window, cx| this.show_list(window, cx)))
    }

    pub(crate) fn render_form(&self, form: &Form, _: &Window, cx: &Context<Self>) -> Div {
        let input = |state: &Entity<InputState>, label: &'static str| Input::new(state).small().aria_label(label);
        let kinds = segments("mcp-type", &[(false, "stdio"), (true, "http")], form.http, Self::set_http, cx);
        let first = div()
            .flex()
            .gap(px(10.))
            .child(field("이름", input(&form.name, "이름"), form.errors.name, "mcp-error-name", cx).flex_1().min_w_0())
            .child(field("전송 방식", div().flex().child(kinds), None, "", cx).flex_none());
        let checking = form.checking.is_some();
        let check = button("mcp-check-draft".into())
            .icon(Icon::new(IconName::Plug))
            .loading(checking)
            .label(if checking { "확인 중…" } else { "저장 전 연결 확인" })
            .disabled(checking || self.saving || self.api.is_none())
            .on_click(cx.listener(|this, _, _, cx| this.check_draft(cx)));
        let save = button("mcp-save".into())
            .primary()
            .label(if self.saving { "저장 중…" } else { "저장" })
            .disabled(self.saving)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        let title = if form.editing.is_none() { "MCP 서버 추가" } else { "MCP 서버 편집" };
        let page = div().debug_selector(|| "mcp-form".into()).child(self.head(title, cx)).child(first);
        let page = if form.http {
            let hint = "https:// 주소를 입력해 주세요. localhost는 http://도 사용할 수 있어요.";
            let url = div().child(input(&form.url, "URL").font_family(MONO_FONT)).child(settings::note(hint, cx).mt(px(4.)));
            page.child(field("URL", url, form.errors.url, "mcp-error-url", cx))
        } else {
            let args = Textarea::new(&form.args).small().font_family(MONO_FONT).aria_label("인자 (한 줄에 하나씩)");
            let command = input(&form.command, "명령").font_family(MONO_FONT);
            page.child(field("명령", command, form.errors.command, "mcp-error-command", cx))
                .child(field("인자 (한 줄에 하나씩)", args, None, "", cx))
        };
        page.child(self.render_pairs(form, cx))
            .child(
                div().my(px(10.)).flex().debug_selector(|| "mcp-form-enabled".into()).child(
                    Checkbox::new("mcp-form-enabled").text_size(text(12.5)).checked(form.enabled).label("이 서버 사용").on_change(
                        cx.listener(|this, on: &bool, _, cx| {
                            if let Some(form) = this.form() {
                                form.enabled = *on;
                                cx.notify();
                            }
                        }),
                    ),
                ),
            )
            .children(form.result.as_ref().map(|result| {
                let toggle = cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(form) = this.form() {
                        form.expanded = !form.expanded;
                        cx.notify();
                    }
                });
                check_banner("draft", result, form.expanded, toggle, cx)
            }))
            .children(self.action_error.as_ref().map(|error| failure(error, cx).debug_selector(|| "mcp-action-error".into())))
            .child(
                div().mt(px(10.)).flex().gap(px(8.)).child(check).child(div().flex_1()).child(self.cancel(cx)).child(save),
            )
    }

    fn render_pairs(&self, form: &Form, cx: &Context<Self>) -> Div {
        let (label, add) = if form.http { ("헤더", "헤더 추가") } else { ("환경 변수", "환경 변수 추가") };
        let pairs = if form.http { &form.headers } else { &form.env };
        let rows = pairs.iter().enumerate().map(|(at, pair)| {
            let (icon, tip) = if pair.shown { (IconName::EyeOff, "값 숨기기") } else { (IconName::Eye, "값 보기") };
            let input = |state, what: &str| {
                Input::new(state).small().font_family(MONO_FONT).aria_label(format!("{label} {what} {}", at + 1))
            };
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().w(px(180.)).flex_none().child(input(&pair.name, "이름")))
                .child(div().flex_1().min_w_0().child(input(&pair.value, "값")))
                .child(
                    button(format!("mcp-pair-show-{at}"))
                        .ghost()
                        .icon(Icon::new(icon))
                        .tooltip(tip)
                        .accessibility_label(tip)
                        .on_click(cx.listener(move |this, _, window, cx| this.show_value(at, window, cx))),
                )
                .child(
                    button(format!("mcp-pair-remove-{at}"))
                        .ghost()
                        .icon(Icon::new(IconName::Close))
                        .tooltip("삭제")
                        .accessibility_label(format!("{label} {} 삭제", at + 1))
                        .on_click(cx.listener(move |this, _, window, cx| this.remove_pair(at, window, cx))),
                )
        });
        let add = button("mcp-pair-add".into())
            .icon(Icon::new(IconName::Plus))
            .label(add)
            .on_click(cx.listener(|this, _, window, cx| this.add_pair(window, cx)));
        let head = div().flex().items_center().justify_between().child(settings::note(label, cx)).child(add);
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(head)
            .children(rows)
            .children(form.errors.pairs.map(|error| failure(error, cx).debug_selector(|| "mcp-error-pairs".into())))
    }

    pub(crate) fn render_import(&self, import: &Importer, cx: &Context<Self>) -> Div {
        let t = tokens(cx);
        let text = import.input.read(cx).value();
        let blank = text.trim().is_empty();
        let kind = if import.format.resolve(&text) == Format::Json { "MCP 설정 (JSON)" } else { "MCP 설정 (TOML)" };
        let formats = [(Format::Auto, "자동"), (Format::Json, "JSON"), (Format::Toml, "TOML")];
        let intro = "Claude·Cursor 형식의 JSON, VS Code의 servers JSON, Codex의 TOML([mcp_servers.이름])을 붙여 넣어 주세요. 형식은 자동으로 알아봐요.";
        let found = import.preview.as_ref().and_then(|preview| preview.as_ref().ok()).map_or(0, |found| found.servers.len());
        let example = |name: &'static str, text: &'static str| {
            let code = div().px(px(10.)).py(px(8.)).rounded(px(8.)).bg(t.code_bg).font_family(MONO_FONT).text_size(crate::theme::text(12.));
            div().mt(px(6.)).child(settings::note(name, cx).mb(px(4.))).child(code.child(text))
        };
        let examples = button("mcp-examples".into())
            .ghost()
            .icon(Icon::new(if import.examples { IconName::ChevronDown } else { IconName::ChevronRight }))
            .label("입력 예시 보기")
            .aria_expanded(import.examples)
            .on_click(cx.listener(|this, _, _, cx| {
                if let View::Import(import) = &mut this.view {
                    import.examples = !import.examples;
                    cx.notify();
                }
            }));
        let add = button("mcp-import-add".into())
            .primary()
            .label(match found {
                _ if self.saving => "가져오는 중…".to_owned(),
                0 => "가져오기".to_owned(),
                found => format!("{found}개 추가"),
            })
            .disabled(self.saving || import.reading.is_some() || found == 0)
            .on_click(cx.listener(|this, _, window, cx| this.add_imported(window, cx)));
        div()
            .debug_selector(|| "mcp-import-page".into())
            .child(self.head("JSON·TOML로 가져오기", cx))
            .child(settings::note(intro, cx).mb(px(10.)))
            .child(div().flex().mb(px(10.)).child(segments("mcp-format", &formats, import.format, Self::set_format, cx)))
            .child(field(kind, Textarea::new(&import.input).small().font_family(MONO_FONT).aria_label(kind), None, "", cx))
            .child(div().flex().child(examples))
            .when(import.examples, |page| {
                page.child(example("JSON", JSON_EXAMPLE)).child(example("TOML (Codex config.toml)", TOML_EXAMPLE))
            })
            .when(!blank, |page| page.child(preview(import.preview.as_ref(), cx)))
            .children(self.action_error.as_ref().map(|error| failure(error, cx).debug_selector(|| "mcp-action-error".into())))
            .child(div().mt(px(10.)).flex().justify_end().gap(px(8.)).child(self.cancel(cx)).child(add))
    }
}

/// A labelled field with its error.
fn field(label: &'static str, input: impl IntoElement, error: Option<&'static str>, selector: &'static str, cx: &App) -> Div {
    div()
        .mb(px(10.))
        .child(settings::note(label, cx).mb(px(4.)))
        .child(input)
        .children(error.map(|error| failure(error, cx).debug_selector(move || selector.into())))
}

/// What will be added, and what won't and why.
fn preview(preview: Option<&Result<Import, String>>, cx: &App) -> Div {
    let page = div().mt(px(10.));
    let found = match preview {
        None => return page.child(settings::note("확인하는 중이에요…", cx)),
        Some(Err(error)) => return page.child(failure(error, cx).debug_selector(|| "mcp-import-error".into())),
        Some(Ok(found)) => found,
    };
    if found.servers.is_empty() && found.skipped.is_empty() {
        return page.child(settings::note("가져올 서버가 없어요.", cx).debug_selector(|| "mcp-import-none".into()));
    }
    let servers = found.servers.iter().map(|server| {
        let selector = format!("mcp-found-{}", server.name);
        let text = title(&server.name, mcp_edit::type_name(server), &mcp_edit::summary(server), cx);
        settings::list_row(cx).debug_selector(move || selector.clone()).child(text)
    });
    let skipped = found.skipped.iter().map(|(name, reason)| {
        let selector = format!("mcp-skipped-{name}");
        let name = div().font_weight(FontWeight::MEDIUM).child(name.clone());
        let text = div().flex_1().min_w_0().child(name).child(settings::note(reason.clone(), cx));
        settings::list_row(cx).debug_selector(move || selector.clone()).opacity(0.8).child(text)
    });
    let count = |label: &str, n: usize| (n > 0).then(|| settings::note(format!("{label} ({n}개)"), cx).mt(px(8.)));
    page.children(count("추가할 서버", found.servers.len()))
        .children(servers)
        .children(count("건너뛴 항목", found.skipped.len()))
        .children(skipped)
}
