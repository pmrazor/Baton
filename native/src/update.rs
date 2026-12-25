//! A newer version of the app: [`Updates`] looks for one and installs it, [`card`] offers it above the
//! content like the React app's `UpdateBanner`.

use std::{collections::HashSet, path::PathBuf, rc::Rc, time::Duration};

use baton_bridge::{Download, InstallKind, Release, Updater};
use baton_model::Session;
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    notification::Notification,
    spinner::Spinner,
};

use crate::{
    edition::RELEASES_URL,
    shell_frame::Frame,
    shell_menu::unsaved_note,
    shell_tabs::parent_key,
    store_api::Reply,
    theme::{text, tokens},
    toast,
};

const FIRST_CHECK: Duration = Duration::from_secs(5);
const NEXT_CHECK: Duration = Duration::from_secs(6 * 60 * 60);

/// Gives the next step of a running download with each call.
pub type NextDownload = Box<dyn Fn() -> Reply<Download>>;

/// What [`Updates`] needs from the bridge's [`Updater`], so tests can stand in for it.
pub trait UpdateApi {
    fn kind(&self) -> InstallKind;
    /// Installing ends the process, so everything has to be saved and stopped before.
    fn exits_to_install(&self) -> bool;
    fn restart_path(&self) -> Option<PathBuf>;
    fn check(&self) -> Reply<Result<Option<Release>, String>>;
    fn download(&self) -> NextDownload;
    fn install(&self) -> Reply<Result<(), String>>;
}

impl UpdateApi for Updater {
    fn kind(&self) -> InstallKind {
        Updater::kind(self)
    }

    fn exits_to_install(&self) -> bool {
        Updater::exits_to_install(self)
    }

    fn restart_path(&self) -> Option<PathBuf> {
        Updater::restart_path(self)
    }

    fn check(&self) -> Reply<Result<Option<Release>, String>> {
        Box::pin(Updater::check(self))
    }

    fn download(&self) -> NextDownload {
        let download = Updater::download(self);
        Box::new(move || {
            let download = download.clone();
            Box::pin(async move { download.next().await })
        })
    }

    fn install(&self) -> Reply<Result<(), String>> {
        Box::pin(Updater::install(self))
    }
}

/// How far the update to the version found has come.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Available,
    /// Percent; `None` while the size is unknown.
    Downloading(Option<u8>),
    /// Waits for the user to let the app restart.
    Ready,
    Installing,
    Failed(String),
}

pub enum UpdateEvent {
    /// The answers to a check the user asked for, when there is nothing to offer.
    Latest,
    CheckFailed(String),
    Downloaded,
}

#[derive(Default)]
pub struct Updates {
    /// `None` in tests and in the demo.
    api: Option<Rc<dyn UpdateApi>>,
    found: Option<(Release, Step)>,
    /// A check is running; true if the user asked for it.
    checking: Option<bool>,
    /// The version put off until the next start.
    later: Option<String>,
}

impl EventEmitter<UpdateEvent> for Updates {}

impl Updates {
    /// Starts looking for newer versions, soon and then every few hours.
    pub fn connect(&mut self, api: Rc<dyn UpdateApi>, cx: &mut Context<Self>) {
        let automatic = api.kind() != InstallKind::Dev;
        self.api = Some(api);
        if !automatic {
            return;
        }
        cx.spawn(async move |this, cx| {
            let mut pause = FIRST_CHECK;
            loop {
                cx.background_executor().timer(pause).await;
                if this.update(cx, |this, cx| this.check(false, cx)).is_err() {
                    return;
                }
                pause = NEXT_CHECK;
            }
        })
        .detach();
    }

    /// Looks for a newer version. Only a check the user asked for says that there is none or that it failed.
    pub fn check(&mut self, by_user: bool, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        if by_user {
            // What was put off shows again.
            self.later = None;
            cx.notify();
        }
        match self.step() {
            Some(Step::Downloading(_) | Step::Ready | Step::Installing) => return,
            Some(Step::Failed(_)) if !by_user => return,
            _ => {}
        }
        if let Some(asked) = &mut self.checking {
            *asked |= by_user;
            return;
        }
        self.checking = Some(by_user);
        let reply = api.check();
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            let _ = this.update(cx, |this, cx| this.checked(result, cx));
        })
        .detach();
    }

    fn checked(&mut self, result: Result<Option<Release>, String>, cx: &mut Context<Self>) {
        let by_user = self.checking.take().unwrap_or_default();
        cx.notify();
        if matches!(self.step(), Some(Step::Downloading(_) | Step::Ready | Step::Installing)) {
            return;
        }
        match result {
            Ok(Some(release)) => self.found = Some((release, Step::Available)),
            Ok(None) => {
                self.found = None;
                if by_user {
                    cx.emit(UpdateEvent::Latest);
                }
            }
            Err(error) if by_user => cx.emit(UpdateEvent::CheckFailed(error)),
            // Offline, most likely: it is tried again.
            Err(error) => eprintln!("업데이트 확인 건너뜀: {error}"),
        }
    }

    fn step(&self) -> Option<&Step> {
        self.found.as_ref().map(|(_, step)| step)
    }

    fn set_step(&mut self, step: Step, cx: &mut Context<Self>) {
        if let Some((_, old)) = &mut self.found {
            *old = step;
            cx.notify();
        }
    }

    /// Hides this version until the next start or until the user looks for updates.
    pub fn put_off(&mut self, cx: &mut Context<Self>) {
        self.later = self.found.as_ref().map(|(release, _)| release.version.clone());
        cx.notify();
    }

    /// Whether the app may replace itself.
    fn can_install(&self) -> bool {
        self.api.as_ref().is_some_and(|api| api.kind() == InstallKind::Installed)
    }

    /// Emits [`UpdateEvent::Downloaded`] at the end; [`restart`] goes on from there.
    pub fn download(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone().filter(|_| self.can_install()) else { return };
        if !matches!(self.step(), Some(Step::Available | Step::Failed(_))) {
            return;
        }
        self.set_step(Step::Downloading(None), cx);
        let next = api.download();
        cx.spawn(async move |this, cx| {
            loop {
                let download = next().await;
                let done = matches!(download, Download::Done(_));
                let update = this.update(cx, |this, cx| match download {
                    Download::Progress(percent) => this.set_step(Step::Downloading(percent), cx),
                    Download::Done(Ok(())) => {
                        this.set_step(Step::Ready, cx);
                        cx.emit(UpdateEvent::Downloaded);
                    }
                    Download::Done(Err(error)) => this.set_step(Step::Failed(error), cx),
                });
                if done || update.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Installs what was downloaded and opens the new version. The user has agreed to what that ends.
    fn install(&mut self, frame: &Entity<Frame>, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone().filter(|_| self.step() == Some(&Step::Ready)) else { return };
        self.set_step(Step::Installing, cx);
        // The installer replaces files in use and ends this process, without the usual way to quit.
        let exits = api.exits_to_install();
        let saved = exits.then(|| frame.update(cx, Frame::shutdown));
        cx.spawn(async move |this, cx| {
            if let Some(saved) = saved {
                saved.await;
            }
            let result = api.install().await;
            let _ = this.update(cx, |this, cx| match result {
                // Quitting for a restart saves and stops everything, as any other time.
                Ok(()) => {
                    if let Some(path) = api.restart_path() {
                        cx.set_restart_path(path);
                    }
                    cx.restart();
                }
                // Nothing works any more after the shutdown, so the old version starts again.
                Err(error) if exits => {
                    eprintln!("{error}");
                    cx.restart();
                }
                Err(error) => this.set_step(Step::Failed(error), cx),
            });
        })
        .detach();
    }
}

/// What a restart would end or lose, if anything.
fn at_stake(frame: &Entity<Frame>, cx: &App) -> Option<String> {
    let sessions = &frame.read(cx).store.read(cx).state.sessions;
    let works = |s: &&Session| s.busy || s.tasks.iter().any(|task| task.status.is_active());
    let working = sessions.iter().filter(works);
    let chats: HashSet<_> = working.map(|session| parent_key(session).unwrap_or(&session.key)).collect();
    let working = (!chats.is_empty())
        .then(|| format!("대화 {}개에서 에이전트가 일하고 있어요. 다시 시작하면 하던 일이 중단돼요.", chats.len()));
    let notes: Vec<_> = working.into_iter().chain(unsaved_note(frame, None, cx)).collect();
    (!notes.is_empty()).then(|| notes.join(" "))
}

/// Installs the downloaded version, after a question if that interrupts agents or loses changes.
pub fn restart(frame: &Entity<Frame>, window: &mut Window, cx: &mut App) {
    let install = |frame: &Entity<Frame>, cx: &mut App| {
        frame.read(cx).updates.clone().update(cx, |updates, cx| updates.install(frame, cx));
    };
    let Some(message) = at_stake(frame, cx) else { return install(frame, cx) };
    if frame.read(cx).asking {
        // The card stays, with a button for later.
        return;
    }
    frame.update(cx, |frame, _| frame.asking = true);
    let frame = frame.clone();
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let (agreed, closed) = (frame.clone(), frame.clone());
        dialog
            .centered()
            .title("지금 업데이트하고 다시 시작할까요?")
            .description(message.clone())
            .confirm()
            .ok_text("다시 시작")
            .cancel_text("취소")
            .on_ok(move |_, _, cx| {
                install(&agreed, cx);
                true
            })
            .on_close(move |_, _, cx| closed.update(cx, |frame, _| frame.asking = false))
    });
}

/// Follows [`Updates`] for the window.
pub fn on_event(frame: &Entity<Frame>, event: &UpdateEvent, window: &mut Window, cx: &mut App) {
    match event {
        UpdateEvent::Latest => toast::push(window, Notification::success("최신 버전이에요"), cx),
        UpdateEvent::CheckFailed(error) => toast::push(window, Notification::error(error.clone()), cx),
        UpdateEvent::Downloaded => restart(frame, window, cx),
    }
}

/// "0.1.3" as it is; a pre-release keeps every number: "0.1.0-alpha.2" → "0.1.0 Alpha 2".
pub fn format_version(version: &str) -> String {
    let Some((number, rest)) = version.split_once('-') else { return version.to_owned() };
    let letters = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
    let (stage, rest) = rest.split_at(letters);
    let Some(first) = stage.get(..1) else { return version.to_owned() };
    let rest = rest.strip_prefix('.').unwrap_or(rest);
    let count = &rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())];
    let space = if count.is_empty() { "" } else { " " };
    format!("{number} {}{}{space}{count}", first.to_ascii_uppercase(), &stage[1..])
}

/// `None` while there is nothing to say.
pub fn card(frame: &Entity<Frame>, cx: &App) -> Option<impl IntoElement + use<>> {
    let t = tokens(cx);
    let entity = frame.read(cx).updates.clone();
    let updates = entity.read(cx);
    let found = updates.found.as_ref().filter(|(release, _)| updates.later.as_ref() != Some(&release.version));
    let shell = div()
        .debug_selector(|| "update-card".into())
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(8.))
        .rounded(px(10.))
        .border_1()
        .border_color(t.accent)
        .bg(t.accent_soft)
        .text_size(text(13.));
    let Some((release, step)) = found else {
        let asked = updates.checking == Some(true);
        return asked.then(|| shell.child(Spinner::new().small()).child("업데이트를 확인하고 있어요…"));
    };

    let version = format_version(&release.version);
    let title = match step {
        Step::Available | Step::Failed(_) => format!("새 버전 {version}이 있어요"),
        Step::Downloading(_) => format!("새 버전 {version}"),
        Step::Ready => format!("새 버전 {version} 설치 준비가 끝났어요"),
        Step::Installing => format!("새 버전 {version} 설치 중…"),
    };
    let note = |text: String| div().text_size(crate::theme::text(12.)).text_color(t.muted).line_clamp(2).child(text);
    let texts = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(180.))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
        .map(|texts| match step {
            Step::Available if updates.api.as_ref().is_some_and(|api| api.kind() == InstallKind::Package) => {
                texts.child(note("설치한 패키지로 업데이트해 주세요.".into()))
            }
            Step::Available => texts.children(release.notes.clone().map(note)),
            Step::Ready => texts.child(note("설치하면 앱이 다시 시작돼요.".into())),
            Step::Failed(error) => texts.child(div().text_size(text(12.)).text_color(t.danger).child(error.clone())),
            Step::Downloading(_) | Step::Installing => texts,
        });

    let later = || {
        let entity = entity.clone();
        Button::new("update-later")
            .debug_selector(|| "update-later".into())
            .small()
            .label("나중에")
            .on_click(move |_, _, cx| entity.update(cx, Updates::put_off))
    };
    let go = |label: &'static str| Button::new("update-go").debug_selector(|| "update-go".into()).small().primary().label(label);
    let download = |label| {
        let entity = entity.clone();
        go(label).on_click(move |_, _, cx| entity.update(cx, Updates::download))
    };
    let actions = div().flex().flex_none().items_center().gap(px(6.));
    let actions = match step {
        Step::Available if !updates.can_install() => {
            actions.child(later()).child(go("받으러 가기").on_click(|_, _, cx| cx.open_url(RELEASES_URL)))
        }
        Step::Available => actions.child(later()).child(download("업데이트")),
        Step::Failed(_) => actions.child(later()).child(download("다시 시도")),
        Step::Ready => {
            let frame = frame.clone();
            actions.child(later()).child(go("다시 시작").on_click(move |_, window, cx| restart(&frame, window, cx)))
        }
        Step::Downloading(percent) => {
            let label = percent.map_or("내려받는 중…".to_owned(), |percent| format!("내려받는 중 {percent}%"));
            let done = percent.map(|percent| {
                let bar = div().w(px(120.)).h(px(4.)).rounded_full().overflow_hidden().bg(t.surface_3);
                bar.child(div().h_full().rounded_full().bg(t.accent).w(relative(f32::from(percent) / 100.)))
            });
            actions.gap(px(10.)).text_color(t.muted).child(label).children(done)
        }
        Step::Installing => actions.child(Spinner::new().small()),
    };
    Some(shell.child(texts).child(actions))
}

#[cfg(test)]
#[path = "update_tests.rs"]
mod tests;
