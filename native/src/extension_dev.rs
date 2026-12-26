//! Making extensions: the dialog that writes a new one from the example, and loading one from its
//! folder. Installing, live reload and errors are [`ExtensionsStore`]'s.

use std::path::Path;

use gpui::{prelude::*, *};
use gpui_component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogId,
    input::{Input, InputEvent, InputState},
    notification::Notification,
};
use serde_json::Value;

use crate::{
    ext_host::valid_ext_id,
    prefs::Prefs,
    recent_folders::same_folder,
    shell_frame::Frame,
    shell_menu::tip,
    theme::{MONO_FONT, text, tokens},
    themes, toast,
};

pub const CREATE: &str = "새 확장 만들기…";
pub const LOAD: &str = "폴더에서 불러오기…";
/// The key in [`Prefs`] that says the user was told what loading a folder means.
pub const TOLD: &str = "devExtensionNotice";
const RUNS_CODE: &str = "확장 코드가 실행돼요. 직접 만들었거나 믿을 수 있는 폴더만 불러와 주세요.";
const DEFAULT_ID: &str = "my-extension";
const MAX_ID: usize = 64;
/// The script of the example, which is opened to go on with.
pub const MAIN: &str = "main.js";
/// A manifest is far smaller; a larger file isn't read just for its id.
const MAX_MANIFEST: u64 = 1024 * 1024;

/// What a name gives as an id: its ASCII letters and digits, joined by `-`.
fn id_from_name(name: &str) -> String {
    let mut id = String::new();
    for letter in name.chars().map(|letter| letter.to_ascii_lowercase()) {
        if letter.is_ascii_alphanumeric() {
            id.push(letter);
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    id.truncate(MAX_ID);
    let id = id.trim_end_matches('-');
    // "내 확장 2" should not become "2".
    if id.contains(|letter: char| letter.is_ascii_lowercase()) { id.to_owned() } else { DEFAULT_ID.to_owned() }
}

/// What is wrong with an id; `taken` tells whether an installed extension has it.
fn id_problem(id: &str, taken: bool) -> Option<&'static str> {
    if id.is_empty() {
        Some("아이디를 입력해 주세요.")
    } else if id.len() > MAX_ID {
        Some("아이디는 64자까지 쓸 수 있어요.")
    } else if !valid_ext_id(id) {
        Some("영어 소문자와 숫자, -만 쓸 수 있어요.")
    } else if taken {
        Some("이미 설치된 확장의 아이디예요. 다른 아이디를 써 주세요.")
    } else {
        None
    }
}

fn home() -> Option<String> {
    std::env::home_dir()?.into_os_string().into_string().ok().filter(|home| !home.is_empty())
}

/// A path as it is shown: `~` for the home folder.
pub fn short_path(path: &str) -> String {
    shorten(path, home().as_deref())
}

fn shorten(path: &str, home: Option<&str>) -> String {
    let rest = home.and_then(|home| path.strip_prefix(home.trim_end_matches(['/', '\\'])));
    match rest {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => format!("~{rest}"),
        _ => path.to_owned(),
    }
}

/// Where a new extension goes unless the user says otherwise: beside the open folder.
fn default_parent(open: Option<&str>) -> String {
    let beside = open.and_then(|folder| Path::new(folder).parent()).and_then(Path::to_str);
    beside.filter(|parent| !parent.is_empty()).map(str::to_owned).or_else(home).unwrap_or_else(|| "/".to_owned())
}

/// Opens the dialog for a new extension, unless a dialog is open already. Only the command palette offers it:
/// most people only install extensions.
pub fn open_create(frame: &Entity<Frame>, window: &mut Window, cx: &mut App) {
    let frame = frame.clone();
    // The menu it is chosen from is closed first, which gives the focus back.
    window.defer(cx, move |window, cx| {
        if window.has_active_dialog(cx) {
            return;
        }
        let view = cx.new(|cx| CreateDialog::new(frame, window, cx));
        let shown = view.clone();
        let dialog = window.open_dialog(cx, move |dialog, _, _| {
            let confirmed = shown.clone();
            dialog.w(px(460.)).title("새 확장 만들기").child(shown.clone()).on_ok(move |_, window, cx| {
                confirmed.update(cx, |view, cx| view.on_enter(window, cx));
                false
            })
        });
        view.update(cx, |view, _| view.dialog = Some(dialog));
    });
}

struct CreateDialog {
    frame: Entity<Frame>,
    name: Entity<InputState>,
    id: Entity<InputState>,
    /// The id made from the name. As long as the field has it, it follows the name.
    made_id: String,
    parent: String,
    /// Whether a name is missed, once "만들기" was pressed without one.
    tried: bool,
    error: Option<String>,
    working: bool,
    dialog: Option<DialogId>,
    _changes: [Subscription; 2],
}

impl CreateDialog {
    fn new(frame: Entity<Frame>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let made_id = id_from_name("");
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("내 확장"));
        let id = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_ID).default_value(made_id.clone()));
        let changes = [
            cx.subscribe_in(&name, window, |this, name, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let made = id_from_name(&name.read(cx).value());
                    if this.id.read(cx).value() == this.made_id {
                        this.id.update(cx, |id, cx| id.set_value(made.clone(), window, cx));
                        this.made_id = made;
                    }
                    this.error = None;
                    cx.notify();
                }
            }),
            cx.subscribe_in(&id, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.error = None;
                    cx.notify();
                }
            }),
        ];
        let focused = name.clone();
        window.defer(cx, move |window, cx| focused.update(cx, |name, cx| name.focus(window, cx)));
        let parent = default_parent(frame.read(cx).store.read(cx).state.workspace.as_deref());
        Self { frame, name, id, made_id, parent, tried: false, error: None, working: false, dialog: None, _changes: changes }
    }

    fn on_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.name.read(cx).is_composing() && !self.id.read(cx).is_composing() {
            self.submit(window, cx);
        }
    }

    fn id_problem(&self, cx: &App) -> Option<&'static str> {
        let id = self.id.read(cx).value();
        id_problem(&id, themes::installed(cx).iter().any(|one| one.manifest.id == *id))
    }

    fn name_problem(&self, cx: &App) -> Option<&'static str> {
        (self.tried && self.name.read(cx).value().trim().is_empty()).then_some("이름을 입력해 주세요.")
    }

    fn choose_parent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = pick("이 폴더에 만들기", cx);
        cx.spawn_in(window, async move |this, cx| {
            let picked = picked.await;
            let _ = this.update(cx, |this, cx| {
                match picked {
                    Ok(Some(folder)) => (this.parent, this.error) = (folder, None),
                    Ok(None) => {}
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        self.tried = true;
        cx.notify();
        let wrong = match (self.name_problem(cx), self.id_problem(cx)) {
            (Some(_), _) => Some(&self.name),
            (None, Some(_)) => Some(&self.id),
            (None, None) => None,
        };
        if let Some(field) = wrong.cloned() {
            return field.update(cx, |field, cx| field.focus(window, cx));
        }
        (self.working, self.error) = (true, None);
        let (name, id) = (self.name.read(cx).value().trim().to_owned(), self.id.read(cx).value().to_string());
        let frame = self.frame.clone();
        let store = frame.read(cx).extensions.clone();
        let create = store.update(cx, |store, cx| store.create(self.parent.clone(), id.clone(), name, cx));
        cx.spawn_in(window, async move |this, cx| {
            let folder = match create.await {
                Ok(folder) => folder,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        (this.working, this.error) = (false, Some(error));
                        cx.notify();
                    });
                    return;
                }
            };
            // From here on it goes to the end, also if the dialog was closed meanwhile.
            let Ok(load) = cx.update(|_, cx| store.update(cx, |store, cx| store.load_dev(folder.clone(), cx))) else { return };
            let loaded = load.await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |this, cx| this.close(window, cx));
                let page = loaded.as_ref().ok().cloned();
                frame.update(cx, |frame, cx| frame.open_new_extension(folder, page.as_deref(), cx));
                let note = match loaded {
                    Ok(_) => Notification::success("확장을 만들었어요. 저장하면 바로 반영돼요."),
                    Err(error) => Notification::error(format!("확장을 만들었지만 불러오지 못했어요: {error}")),
                };
                toast::push(window, note, cx);
            });
        })
        .detach();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
    }
}

impl Render for CreateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let error = |selector: &'static str, words: SharedString| {
            div().debug_selector(move || selector.into()).text_size(text(11.5)).text_color(t.danger).child(words)
        };
        let field = |label: &'static str, body: AnyElement| {
            let label = div().text_size(text(12.5)).font_weight(FontWeight::MEDIUM).child(label);
            div().flex().flex_col().gap(px(4.)).child(label).child(body)
        };
        let full = self.parent.clone();
        let parent = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .id("create-parent-path")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(MONO_FONT)
                    .text_size(text(12.))
                    .text_color(t.text_2)
                    .tooltip(tip(full.clone()))
                    .child(short_path(&full)),
            )
            .child(
                Button::new("create-parent")
                    .debug_selector(|| "create-parent".into())
                    .small()
                    .label("폴더 고르기")
                    .disabled(self.working)
                    .on_click(cx.listener(|this, _, window, cx| this.choose_parent(window, cx))),
            );
        let id = Input::new(&self.id).small().font_family(MONO_FONT).aria_label("아이디").disabled(self.working);
        let name = Input::new(&self.name).small().aria_label("이름").disabled(self.working);
        div()
            .debug_selector(|| "create-extension".into())
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_color(t.text)
            .child(
                field("이름", name.into_any_element())
                    .children(self.name_problem(cx).map(|words| error("create-error-name", words.into()))),
            )
            .child(
                field("아이디", id.into_any_element()).child(match self.id_problem(cx) {
                    Some(words) => error("create-error-id", words.into()),
                    None => div().text_size(text(11.5)).text_color(t.muted).child("이 이름으로 새 폴더를 만들어요."),
                }),
            )
            .child(field("만들 위치", parent.into_any_element()))
            .children(self.error.clone().map(|words| error("create-error", words.into())))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("create-cancel")
                            .debug_selector(|| "create-cancel".into())
                            .small()
                            .label("취소")
                            .disabled(self.working)
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .child(
                        Button::new("create-submit")
                            .debug_selector(|| "create-submit".into())
                            .primary()
                            .small()
                            .label(if self.working { "만드는 중…" } else { "만들기" })
                            .loading(self.working)
                            .disabled(self.working)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

/// Asks for one folder; `None` if the user chose none.
fn pick(prompt: &'static str, cx: &App) -> impl Future<Output = Result<Option<String>, String>> + use<> {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(prompt.into()),
    });
    async move {
        let path = match picked.await {
            Ok(Ok(paths)) => paths.and_then(|paths| paths.into_iter().next()),
            Ok(Err(error)) => return Err(format!("폴더 선택 창을 열 수 없어요: {error}")),
            Err(_) => None,
        };
        let unreadable = |_| "폴더 이름에 읽을 수 없는 글자가 있어서 쓸 수 없어요.".to_owned();
        path.map(|path| path.into_os_string().into_string().map_err(unreadable)).transpose()
    }
}

/// The id in the manifest of a folder. What is wrong with one that has none is said when it is loaded.
fn read_id(folder: &str) -> Option<String> {
    let path = Path::new(folder).join("extension.json");
    if std::fs::metadata(&path).ok()?.len() > MAX_MANIFEST {
        return None;
    }
    let manifest: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    manifest["id"].as_str().map(str::to_owned)
}

/// Asks for the folder of an extension and loads it.
pub fn pick_and_load(frame: &Entity<Frame>, window: &mut Window, cx: &mut App) {
    let frame = frame.clone();
    let picked = pick("확장 불러오기", cx);
    window
        .spawn(cx, async move |cx| {
            let folder = match picked.await {
                Ok(Some(folder)) => folder,
                Ok(None) => return,
                Err(error) => {
                    let _ = cx.update(|window, cx| toast::push(window, Notification::error(error), cx));
                    return;
                }
            };
            let read = folder.clone();
            let id = cx.background_spawn(async move { read_id(&read) }).await;
            let _ = cx.update(|window, cx| ask_and_load(&frame, folder, id, window, cx));
        })
        .detach();
}

/// Before the first folder it is said that its code runs, and always if an extension is replaced.
fn ask_and_load(frame: &Entity<Frame>, folder: String, id: Option<String>, window: &mut Window, cx: &mut App) {
    let replaced = id.and_then(|id| {
        let one = themes::installed(cx).iter().find(|one| one.manifest.id == id)?;
        let same = one.dev_folder().is_some_and(|from| same_folder(from, &folder));
        (!same).then(|| format!("이미 설치된 ‘{}’ 확장을 이 폴더의 확장으로 바꿔요.", one.manifest.name))
    });
    let first = Prefs::get(TOLD, cx) != Value::Bool(true);
    let words: Vec<String> = first.then(|| RUNS_CODE.to_owned()).into_iter().chain(replaced).collect();
    if words.is_empty() {
        return load(frame, folder, window, cx);
    }
    let (frame, words) = (frame.clone(), SharedString::from(words.join("\n")));
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let (frame, folder) = (frame.clone(), folder.clone());
        dialog
            .centered()
            .title("이 폴더의 확장을 불러올까요?")
            .description(words.clone())
            .confirm()
            .ok_text("불러오기")
            .cancel_text("취소")
            .on_ok(move |_, window, cx| {
                Prefs::set(TOLD, Value::Bool(true), cx);
                load(&frame, folder.clone(), window, cx);
                true
            })
    });
}

fn load(frame: &Entity<Frame>, folder: String, window: &mut Window, cx: &mut App) {
    let (store, frame) = (frame.read(cx).extensions.clone(), frame.clone());
    let load = store.update(cx, |store, cx| store.load_dev(folder, cx));
    window
        .spawn(cx, async move |cx| {
            let loaded = load.await;
            let _ = cx.update(|window, cx| match loaded {
                Ok(id) => {
                    if !frame.update(cx, |frame, cx| frame.open_extension_page(&id, cx)) {
                        toast::push(window, Notification::success("확장을 불러왔어요. 저장하면 바로 반영돼요."), cx);
                    }
                }
                Err(error) => toast::push(window, Notification::error(format!("확장을 불러오지 못했어요: {error}")), cx),
            });
        })
        .detach();
}

#[cfg(test)]
#[path = "extension_dev_tests.rs"]
mod tests;
