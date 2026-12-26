//! Sidebar view showing which files of the open folder were modified, by whom and when.

use std::{
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

use baton_bridge::{EditEntry, EditKind};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, Theme, VirtualListScrollHandle,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    v_virtual_list,
};

use crate::{
    code::{Code, Doc, Place},
    file_icons::{self, FileIcons},
    file_tree::file_icon,
    file_tree_rows::join_native_path,
    git_model::split_path,
    history::{History, LocalDate, day_heading, format_time, local_datetime},
    shell_menu::tip,
    theme::{MONO_FONT, font_scale, text, tokens},
};

const HEADING_HEIGHT: f32 = 26.;
const ENTRY_HEIGHT: f32 = 44.;

#[derive(Clone, Debug, PartialEq, Eq)]
enum HistoryRow {
    Day(String),
    Entry(usize),
}

fn flatten_rows(entries: &[EditEntry], today: LocalDate) -> Vec<HistoryRow> {
    let mut rows = Vec::with_capacity(entries.len() + 4);
    let mut last_day: Option<LocalDate> = None;
    for (index, entry) in entries.iter().enumerate() {
        let day = local_datetime(entry.time).date;
        if last_day != Some(day) {
            rows.push(HistoryRow::Day(day_heading(day, today)));
            last_day = Some(day);
        }
        rows.push(HistoryRow::Entry(index));
    }
    rows
}

fn today_local() -> LocalDate {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    local_datetime(now).date
}

pub struct HistoryPanel {
    history: Entity<History>,
    code: Entity<Code>,
    focus: FocusHandle,
    folder: Option<String>,
    version: u64,
    entries: Vec<EditEntry>,
    rows: Vec<HistoryRow>,
    /// The day the headings were made on.
    today: LocalDate,
    sizes: Rc<Vec<Size<Pixels>>>,
    scroll: VirtualListScrollHandle,
    font_sizes: (Pixels, Pixels),
    _subscriptions: [Subscription; 3],
}

impl Focusable for HistoryPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl HistoryPanel {
    pub fn new(history: Entity<History>, code: Entity<Code>, cx: &mut Context<Self>) -> Self {
        let subscriptions = [
            cx.observe(&history, |this, _, cx| this.refresh(cx)),
            cx.observe_global::<FileIcons>(|_, cx| cx.notify()),
            cx.observe_global::<Theme>(|this, cx| {
                let now = (cx.theme().font_size, cx.theme().mono_font_size);
                if now != this.font_sizes {
                    this.font_sizes = now;
                    this.rebuild_sizes(cx);
                    cx.notify();
                }
            }),
        ];
        let mut this = Self {
            history,
            code,
            focus: cx.focus_handle(),
            folder: None,
            version: u64::MAX,
            entries: Vec::new(),
            rows: Vec::new(),
            today: today_local(),
            sizes: Rc::default(),
            scroll: VirtualListScrollHandle::new(),
            font_sizes: (cx.theme().font_size, cx.theme().mono_font_size),
            _subscriptions: subscriptions,
        };
        this.refresh(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let history = self.history.read(cx);
        let folder = history.folder().map(str::to_owned);
        let version = history.current_version();
        if folder == self.folder && version == self.version {
            return;
        }
        self.folder = folder;
        self.version = version;
        self.entries = history.entries().to_vec();
        self.rebuild_rows(cx);
        cx.notify();
    }

    fn rebuild_rows(&mut self, cx: &App) {
        self.today = today_local();
        self.rows = flatten_rows(&self.entries, self.today);
        self.rebuild_sizes(cx);
    }

    fn rebuild_sizes(&mut self, cx: &App) {
        let scale = font_scale(cx);
        let heading = px((HEADING_HEIGHT * scale).ceil());
        let entry = px((ENTRY_HEIGHT * scale).ceil());
        self.sizes = Rc::new(
            self.rows
                .iter()
                .map(|row| size(px(0.), match row { HistoryRow::Day(_) => heading, HistoryRow::Entry(_) => entry }))
                .collect(),
        );
    }

    fn open_entry(&mut self, path: String, line: Option<u32>, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let work = self.code.read(cx).work.clone();
        let code = self.code.clone();
        cx.spawn(async move |_, cx| {
            let exists = work
                .stat_files(&folder, std::slice::from_ref(&path))
                .await
                .ok()
                .and_then(|list| list.into_iter().next())
                .flatten()
                .is_some();
            code.update(cx, |code, cx| {
                if exists {
                    let place = line.map(|l| Place { line: l.max(1) as usize, column: 1 });
                    code.open(Doc::file(path), place, cx);
                } else {
                    code.problem("파일을 찾을 수 없어요", cx);
                }
            });
        })
        .detach();
    }

    fn row_menu(&self, menu: PopupMenu, path: String) -> PopupMenu {
        let Some(folder) = self.folder.clone() else { return menu };
        let abs_text = join_native_path(&folder, &path).display().to_string();
        let (diff_code, diff_path) = (self.code.clone(), path.clone());
        let (reveal_code, reveal_path) = (self.code.clone(), path);
        menu.min_w(px(210.))
            .item(PopupMenuItem::new("변경 내용 보기").on_click(move |_, _, cx| {
                diff_code.update(cx, |code, cx| code.open(Doc::diff(diff_path.clone(), false), None, cx));
            }))
            .item(PopupMenuItem::new("익스플로러에서 보기").on_click(move |_, _, cx| {
                reveal_code.update(cx, |code, cx| code.reveal_in_tree(&reveal_path, cx));
            }))
            .separator()
            .item(PopupMenuItem::new("경로 복사").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(abs_text.clone()));
            }))
    }

    fn render_row(&self, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let scale = font_scale(cx);
        match self.rows.get(at)? {
            HistoryRow::Day(label) => Some(
                div()
                    .id(("history-day", at))
                    .flex()
                    .items_center()
                    .w_full()
                    .h(px((HEADING_HEIGHT * scale).ceil()))
                    .px(px(12.))
                    .when(at > 0, |d| d.border_t_1().border_color(t.border))
                    .text_size(text(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.muted)
                    .child(label.clone())
                    .into_any_element(),
            ),
            &HistoryRow::Entry(index) => {
                let entry = self.entries.get(index)?;
                let (name, dir) = split_path(&entry.path);
                let deleted = entry.kind == EditKind::Deleted;
                let dt = local_datetime(entry.time);
                let meta = format!("{} · {}", entry.who, format_time(dt.hour, dt.minute));
                let added = entry.added.filter(|&n| n > 0);
                let removed = entry.removed.filter(|&n| n > 0);

                let counts = (added.is_some() || removed.is_some()).then(|| {
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(4.))
                        .font_family(MONO_FONT)
                        .text_size(text(11.))
                        .children(added.map(|n| div().text_color(t.ok).child(format!("+{n}"))))
                        .children(removed.map(|n| div().text_color(t.danger).child(format!("−{n}"))))
                });

                let name_color = if deleted { t.muted } else { t.text };
                let name_el = div()
                    .min_w_0()
                    .truncate()
                    .text_size(text(12.5))
                    .text_color(name_color)
                    .when(deleted, |d| d.line_through())
                    .child(name.to_owned());
                let title_group = if dir.is_empty() {
                    div().flex().flex_1().min_w_0().items_baseline().overflow_hidden().child(name_el.flex_1())
                } else {
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_baseline()
                        .gap(px(5.))
                        .overflow_hidden()
                        .child(name_el.flex_initial().max_w(relative(0.7)))
                        .child(div().flex_1().min_w_0().truncate().text_size(text(11.5)).text_color(t.muted).child(dir.to_owned()))
                };

                let fallback = file_icon(&entry.path);
                let muted = t.muted;
                let icon_el = file_icons::element(
                    &entry.path,
                    false,
                    false,
                    px(14.),
                    1.0,
                    move || Icon::new(fallback).flex_none().size(px(14.)).text_color(muted).into_any_element(),
                    cx,
                );
                let top_line = div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(px(5.))
                    .child(icon_el)
                    .child(title_group)
                    .children(counts);

                let bottom_line = div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .pl(px(19.))
                    .text_size(text(11.))
                    .text_color(t.muted)
                    .child(div().min_w_0().truncate().child(meta));

                let (open_path, open_line) = (entry.path.clone(), entry.line);
                let (menu_path, panel) = (entry.path.clone(), cx.weak_entity());
                let tip_text = format!("{} · {}", entry.path, entry.who);

                Some(
                    div()
                        .id(("history-entry", at))
                        .debug_selector(move || format!("history-entry-{index}"))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .w_full()
                        .h(px((ENTRY_HEIGHT * scale).ceil()))
                        .px(px(10.))
                        .gap(px(2.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.hover))
                        .tooltip(tip(tip_text))
                        .on_click(cx.listener(move |this, _, _, cx| this.open_entry(open_path.clone(), open_line, cx)))
                        .context_menu(move |menu, _, cx| match panel.upgrade() {
                            Some(view) => view.read(cx).row_menu(menu, menu_path.clone()),
                            None => menu,
                        })
                        .child(top_line)
                        .child(bottom_line)
                        .into_any_element(),
                )
            }
        }
    }
}

impl Render for HistoryPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.today != today_local() {
            self.rebuild_rows(cx);
        }
        let t = tokens(cx);
        let root = div()
            .id("history-panel")
            .debug_selector(|| "history-panel".into())
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .bg(t.sidebar)
            .text_color(t.text);
        if self.rows.is_empty() {
            return root.child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .px(px(16.))
                    .text_center()
                    .text_size(text(12.5))
                    .text_color(t.muted)
                    .child("아직 수정한 파일이 없어요"),
            );
        }
        let list = v_virtual_list(cx.entity(), "history-rows", self.sizes.clone(), |this, range, _, cx| {
            range.filter_map(|at| this.render_row(at, cx)).collect::<Vec<_>>()
        })
        .track_scroll(&self.scroll)
        .size_full()
        .pt(px(2.))
        .pb(px(4.));
        root.child(div().flex_1().min_h_0().child(list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        code::{CodeEvent, tests::TempFolder},
        store::Store,
    };
    use baton_bridge::Work;
    use baton_model::AppState;
    use gpui::TestAppContext;
    use std::{cell::RefCell, prelude::v1::test, rc::Rc};

    #[test]
    fn groups_entries_under_day_headings() {
        // Around noon wherever this runs, so that a minute earlier is the same day.
        let some_time = 1_766_707_200_000;
        let same_day = some_time + 12 * 3_600_000 - u64::from(local_datetime(some_time).hour) * 3_600_000;
        let today = local_datetime(same_day).date;
        let day_before = same_day - 86_400_000;
        let entries = vec![
            EditEntry {
                path: "a.rs".into(),
                who: "나".into(),
                session_key: None,
                kind: EditKind::Modified,
                added: Some(1),
                removed: Some(0),
                line: None,
                time: same_day,
            },
            EditEntry {
                path: "b.rs".into(),
                who: "나".into(),
                session_key: None,
                kind: EditKind::Modified,
                added: Some(2),
                removed: Some(1),
                line: None,
                time: same_day - 60_000,
            },
            EditEntry {
                path: "c.rs".into(),
                who: "Codex".into(),
                session_key: None,
                kind: EditKind::Deleted,
                added: None,
                removed: None,
                line: None,
                time: day_before,
            },
        ];
        let rows = flatten_rows(&entries, today);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0], HistoryRow::Day("오늘".into()));
        assert_eq!(rows[1], HistoryRow::Entry(0));
        assert_eq!(rows[2], HistoryRow::Entry(1));
        assert_eq!(rows[3], HistoryRow::Day("어제".into()));
        assert_eq!(rows[4], HistoryRow::Entry(2));
    }

    #[gpui::test]
    fn opening_existing_file_opens_editor_and_missing_file_reports_problem(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let folder = TempFolder::new("history-panel-open", &[("alive.rs", "fn main() {}\n")]);
        let store = cx.new(|_| Store::offline(AppState::new()));
        let code = cx.new(|cx| {
            let mut c = Code::new(Work::inline());
            c.set_folder(Some(folder.path().to_owned()), cx);
            c
        });
        let history = cx.new(|cx| {
            let mut h = History::new(store.clone(), code.clone(), false, cx);
            h.set_folder(Some(folder.path().to_owned()), cx);
            h
        });
        let panel = cx.new(|cx| HistoryPanel::new(history, code.clone(), cx));
        let problems = Rc::new(RefCell::new(Vec::<String>::new()));
        let problems_sub = problems.clone();
        let _sub = cx.update(|cx| {
            cx.subscribe(&code, move |_, event: &CodeEvent, _| {
                if let CodeEvent::Problem(msg) = event {
                    problems_sub.borrow_mut().push(msg.clone());
                }
            })
        });

        panel.update(cx, |p, cx| p.open_entry("alive.rs".into(), Some(1), cx));
        cx.run_until_parked();
        assert_eq!(code.read_with(cx, |c, _| c.front().cloned()), Some(Doc::file("alive.rs")));
        assert!(problems.borrow().is_empty());

        panel.update(cx, |p, cx| p.open_entry("gone.rs".into(), None, cx));
        cx.run_until_parked();
        assert_eq!(problems.borrow().as_slice(), ["파일을 찾을 수 없어요"]);
    }
}
