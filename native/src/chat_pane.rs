//! One conversation: transcript, pending cards, composer.

use std::{
    collections::HashMap,
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use baton_model::{
    Attachment, Changes, ChatItem, ItemChange, NoticeTone, PlanEntry, Session, TaskInfo, Turn, group_turns,
    regroup_from,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    h_flex,
    input::{Escape, InputEvent, Textarea, TextareaState},
    message_scroller::{MessageScroller, MessageScrollerState},
    text::{TextView, TextViewState},
    v_flex,
};

use crate::{
    chat_banners::ChatBanners,
    chat_rows::{Row, difference, tasks_by_turn, turn_rows},
    code::Doc,
    chat_tool::{Block, Details, Mark, details, duration_label, has_details, is_last_level, status_label},
    pending::PendingCards,
    pickers::ComposerPickers,
    store::{Store, StoreEvent},
    task_card::{CardEvent, TaskCard},
    team_picker::TeamPicker,
};

/// Width of the text column, as in the desktop app.
const COLUMN: f32 = 820.;

/// Parsed markdown of one item. Kept once made: a text view parses more than 4 KB in the background, so
/// building it on scroll would show an empty row first.
struct Markdown {
    state: Entity<TextViewState>,
    /// How much of the item's text it holds.
    len: usize,
}

/// A changed file of a task was clicked.
pub struct OpenDiff(pub Doc);

impl EventEmitter<OpenDiff> for ChatPane {}

pub struct ChatPane {
    store: Entity<Store>,
    key: String,
    turns: Vec<Turn>,
    rows: Vec<Row>,
    /// How many items `turns` covers.
    items: usize,
    running: bool,
    /// Answers, and process notes that were on screen, by item.
    texts: HashMap<usize, Markdown>,
    /// What the user opened or closed: processes by turn key; steps, thoughts and summaries by item.
    open_turns: HashMap<String, bool>,
    open_items: HashMap<usize, bool>,
    /// Contents of expanded tool calls by item, and how often "더 보기" was pressed.
    details: HashMap<usize, Rc<Details>>,
    levels: HashMap<usize, usize>,
    /// The ids of the tasks under each turn, and the cards showing them by turn key. A card is kept
    /// so what the user opened in it survives scrolling.
    turn_tasks: Vec<Vec<String>>,
    cards: HashMap<String, (Entity<TaskCard>, Subscription)>,
    scroller: Entity<MessageScrollerState>,
    composer: Entity<TextareaState>,
    /// The Escape being handled belongs to the input method.
    escape_composing: bool,
    pending: Entity<PendingCards>,
    banners: Entity<ChatBanners>,
    team_picker: Entity<TeamPicker>,
    pickers: Entity<ComposerPickers>,
    /// Redraws the elapsed time while the agent works.
    clock: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl ChatPane {
    pub fn new(store: Entity<Store>, key: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder("에이전트에게 메시지 보내기")
        });
        let typed = cx.subscribe_in(&composer, window, |this, _, event, window, cx| match event {
            // With `submit_on_enter`, Shift+Enter has already inserted its newline.
            InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        let changed = cx.subscribe_in(&store, window, |this, _, event, window, cx| {
            let StoreEvent::Changed(changes) = event;
            this.follow_key(window, cx);
            let items = changes.sessions.get(&this.key).map_or(ItemChange::None, |change| change.items);
            this.update_items(items, cx);
            if this.touches_tasks(changes, cx) {
                this.update_tasks(cx);
            }
            cx.notify();
        });
        let mut this = Self {
            pending: cx.new(|cx| PendingCards::new(store.clone(), key.clone(), window, cx)),
            banners: cx.new(|cx| ChatBanners::new(store.clone(), key.clone(), window, cx)),
            team_picker: cx.new(|cx| TeamPicker::new(store.clone(), key.clone(), window, cx)),
            pickers: cx.new(|cx| ComposerPickers::new(store.clone(), key.clone(), window, cx)),
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            store,
            key,
            turns: Vec::new(),
            rows: Vec::new(),
            items: 0,
            running: false,
            texts: HashMap::new(),
            open_turns: HashMap::new(),
            open_items: HashMap::new(),
            details: HashMap::new(),
            levels: HashMap::new(),
            turn_tasks: Vec::new(),
            cards: HashMap::new(),
            composer,
            escape_composing: false,
            clock: None,
            _subscriptions: [typed, changed],
        };
        this.update_items(ItemChange::None, cx);
        this
    }

    fn session<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        self.store.read(cx).state.session(&self.key)
    }

    // ---- following the store ----

    /// The conversation may go on under a new key; what was typed stays.
    fn follow_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.store.read(cx).current_key(&self.key);
        if key != self.key {
            let key = key.to_owned();
            self.pending = cx.new(|cx| PendingCards::new(self.store.clone(), key.clone(), window, cx));
            self.banners = cx.new(|cx| ChatBanners::new(self.store.clone(), key.clone(), window, cx));
            self.team_picker = cx.new(|cx| TeamPicker::new(self.store.clone(), key.clone(), window, cx));
            self.pickers = cx.new(|cx| ComposerPickers::new(self.store.clone(), key.clone(), window, cx));
            self.key = key;
            // The cards act for the conversation they were made for.
            self.cards.clear();
            self.turn_tasks.clear();
            self.update_tasks(cx);
        }
    }

    /// Brings turns, texts and rows up to date after `change`.
    fn update_items(&mut self, change: ItemChange, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let Some(session) = store.read(cx).state.session(&self.key) else { return };
        let running = session.busy;
        let count = session.items.len();
        let from = match change {
            // The common case while streaming: one item grew, the rows stay as they are.
            ItemChange::One(ix) if count == self.items && running == self.running => {
                self.details.remove(&ix);
                return self.sync_text(ix, cx);
            }
            ItemChange::None if count == self.items && running == self.running => return,
            ItemChange::One(ix) | ItemChange::From(ix) => ix.min(self.items),
            ItemChange::None => self.items.min(count),
        };

        let last = self.turns.len().saturating_sub(1);
        let first_turn = self.turns.partition_point(|turn| turn.end <= from).min(last);
        if self.items == 0 {
            self.turns = group_turns(&session.items);
        } else {
            regroup_from(&session.items, &mut self.turns, from);
        }
        self.items = count;
        self.details.retain(|&ix, _| ix < from);
        for ix in self.texts.keys().copied().filter(|&ix| ix >= from).collect::<Vec<_>>() {
            self.sync_text(ix, cx);
        }
        for ix in self.turns[first_turn..].iter().filter_map(|turn| turn.answer).collect::<Vec<_>>() {
            self.text(ix, cx);
        }
        if running != self.running {
            self.running = running;
            self.clock = running.then(|| {
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                })
            });
        }
        let regrouped = self.group_tasks(cx).unwrap_or(first_turn);
        self.sync_rows(first_turn.min(regrouped), cx);
    }

    // ---- task cards ----

    /// Whether `changes` can move or resize a task card.
    fn touches_tasks(&self, changes: &Changes, cx: &App) -> bool {
        let Some(session) = self.session(cx) else { return false };
        if session.tasks.is_empty() && self.cards.is_empty() {
            return false;
        }
        let meta = |key: &str| changes.sessions.get(key).is_some_and(|change| change.meta);
        changes.permissions_changed
            || changes.elicitations_changed
            || meta(&self.key)
            || session.tasks.iter().filter_map(TaskInfo::chat_key).any(|key| meta(&key))
    }

    fn update_tasks(&mut self, cx: &mut Context<Self>) {
        if let Some(first_turn) = self.group_tasks(cx) {
            self.sync_rows(first_turn, cx);
        }
        for row in 0..self.rows.len() {
            if matches!(self.rows[row], Row::Tasks(_)) {
                self.remeasure(row, cx);
            }
        }
    }

    /// Hands every turn's card its tasks. Returns the first turn whose tasks changed.
    fn group_tasks(&mut self, cx: &mut Context<Self>) -> Option<usize> {
        let session = self.session(cx)?;
        let grouped = tasks_by_turn(&self.turns, &session.items, &session.tasks);
        let turns = grouped.len().max(self.turn_tasks.len());
        let tasks_of = |list: &[Vec<String>], ix: usize| list.get(ix).filter(|ids| !ids.is_empty()).cloned();
        let first = (0..turns).find(|&ix| tasks_of(&grouped, ix) != tasks_of(&self.turn_tasks, ix));

        let shown = |key: &str| self.turns.iter().zip(&grouped).any(|(turn, ids)| turn.key == key && !ids.is_empty());
        let gone: Vec<String> = self.cards.keys().filter(|key| !shown(key)).cloned().collect();
        for key in gone {
            self.cards.remove(&key);
        }
        for (turn, ids) in self.turns.iter().zip(&grouped).filter(|(_, ids)| !ids.is_empty()) {
            if let Some((card, _)) = self.cards.get(&turn.key) {
                card.update(cx, |card, cx| card.set_tasks(ids.clone(), cx));
                continue;
            }
            let (store, key, ids) = (self.store.clone(), self.key.clone(), ids.clone());
            let card = cx.new(|cx| TaskCard::new(store, key, ids, cx));
            let turn_key = turn.key.clone();
            let resized = cx.subscribe(&card, move |this, _, event, cx| {
                if let CardEvent::OpenDiff(doc) = event {
                    return cx.emit(OpenDiff(doc.clone()));
                }
                let turn = this.turns.iter().position(|turn| turn.key == turn_key);
                let row = turn.and_then(|turn| this.rows.iter().position(|&row| row == Row::Tasks(turn)));
                if let Some(row) = row {
                    this.remeasure(row, cx);
                }
            });
            self.cards.insert(turn.key.clone(), (card, resized));
        }
        self.turn_tasks = grouped;
        first
    }

    /// Hands what an item's text gained to its parsed markdown.
    fn sync_text(&mut self, ix: usize, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let text = store.read(cx).state.session(&self.key).and_then(|s| s.items.get(ix)?.text());
        let (Some(text), Some(parsed)) = (text, self.texts.get_mut(&ix)) else { return };
        // Agents only ever append to a text.
        let added = text.get(parsed.len..).unwrap_or_default().to_owned();
        parsed.len += added.len();
        if !added.is_empty() {
            parsed.state.update(cx, |state, cx| state.push_str(&added, cx));
        }
    }

    /// The parsed markdown of an item, made the first time.
    fn text(&mut self, ix: usize, cx: &mut Context<Self>) -> Option<Entity<TextViewState>> {
        if !self.texts.contains_key(&ix) {
            let text = self.session(cx)?.items.get(ix)?.text()?.to_owned();
            let state = cx.new(|cx| TextViewState::markdown(&text, cx));
            self.texts.insert(ix, Markdown { state, len: text.len() });
        }
        self.texts.get(&ix).map(|parsed| parsed.state.clone())
    }

    fn is_running(&self, turn: usize) -> bool {
        self.running && turn + 1 == self.turns.len()
    }

    /// A process follows its turn (open while running) until the user toggles it.
    fn is_open(&self, turn: usize) -> bool {
        self.open_turns.get(&self.turns[turn].key).copied().unwrap_or(self.is_running(turn))
    }

    /// Replaces the rows that changed from this turn on.
    fn sync_rows(&mut self, first_turn: usize, cx: &mut Context<Self>) {
        let start = self.rows.partition_point(|row| row.turn() < first_turn);
        let turns = self.turns.iter().enumerate().skip(first_turn);
        let has_tasks = |ix: usize| self.turn_tasks.get(ix).is_some_and(|ids| !ids.is_empty());
        let new: Vec<Row> = turns
            .flat_map(|(ix, turn)| turn_rows(ix, turn, self.is_running(ix), self.is_open(ix), has_tasks(ix)))
            .collect();
        let Some((old, new_part)) = difference(&self.rows[start..], &new) else { return };
        let (old, count) = (start + old.start..start + old.end, new_part.len());
        self.rows.splice(old.clone(), new[new_part].iter().copied());
        self.scroller.update(cx, |scroller, cx| scroller.splice(old, count, cx));
        cx.notify();
    }

    fn toggle_process(&mut self, turn: usize, cx: &mut Context<Self>) {
        let open = !self.is_open(turn);
        self.open_turns.insert(self.turns[turn].key.clone(), open);
        self.sync_rows(turn, cx);
    }

    fn toggle_item(&mut self, row: usize, item: usize, open: bool, cx: &mut Context<Self>) {
        self.open_items.insert(item, open);
        if !open {
            self.details.remove(&item);
            self.levels.remove(&item);
        }
        self.remeasure(row, cx);
    }

    fn show_more(&mut self, row: usize, item: usize, cx: &mut Context<Self>) {
        *self.levels.entry(item).or_default() += 1;
        self.details.remove(&item);
        self.remeasure(row, cx);
    }

    fn remeasure(&mut self, row: usize, cx: &mut Context<Self>) {
        self.scroller.update(cx, |scroller, cx| scroller.remeasure_items(row..row + 1, cx));
        cx.notify();
    }

    // ---- composer ----

    /// Whether a message would go anywhere. While the agent connects it is queued.
    fn can_send(&self, cx: &App) -> bool {
        let ready = |s: &Session| s.attach_error.is_none() && !Store::is_read_only(s);
        self.store.read(cx).is_online() && self.session(cx).is_some_and(ready)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The input method gets Enter first; if it still holds marked text, Enter belongs to it.
        let text = self.composer.update(cx, |composer, cx| {
            let composing = composer.marked_text_range(window, cx).is_some();
            (!composing).then(|| composer.value().trim().to_owned())
        });
        let Some(text) = text.filter(|t| !t.is_empty() && self.can_send(cx)) else { return };
        self.composer.update(cx, |composer, cx| composer.set_value("", window, cx));
        self.scroller.update(cx, |scroller, cx| scroller.scroll_to_end(cx));
        self.store.update(cx, |store, cx| store.send(&self.key, text, vec![], cx));
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.cancel(&self.key, cx));
    }

    /// Runs before the input, which commits marked text on Escape.
    fn before_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        self.escape_composing = self.composer.update(cx, |c, cx| c.marked_text_range(window, cx).is_some());
    }

    fn on_escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if self.running && !self.escape_composing {
            self.cancel(cx);
        } else {
            cx.propagate();
        }
    }

    // ---- for the benchmarks ----

    /// The last turn's answer as currently parsed, i.e. what the next frame paints.
    pub fn painted_answer_len(&self, cx: &App) -> usize {
        let answer = self.turns.last().and_then(|turn| self.texts.get(&turn.answer?));
        answer.map_or(0, |text| text.state.read(cx).rendered_text().source().len())
    }

    /// The row at the top of the viewport.
    pub fn top_row(&self, cx: &App) -> usize {
        self.scroller.read(cx).logical_scroll_top().item_ix
    }

    // ---- rows ----

    fn render_row(&mut self, row_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(&row) = self.rows.get(row_ix) else { return Empty.into_any_element() };
        let store = self.store.clone();
        let element = {
            // Markdown is made before the session is borrowed for the rest of the row.
            let text = match row {
                Row::Answer(t) => self.turns[t].answer.and_then(|ix| self.text(ix, cx)),
                Row::Step(_, ix) if self.is_note(ix, cx) => self.text(ix, cx),
                _ => None,
            };
            let Some(session) = store.read(cx).state.session(&self.key) else { return Empty.into_any_element() };
            match row {
                Row::User(t) => session.items.get(self.turns[t].start).map(|item| self.render_user(item, cx)),
                Row::Marker(_, ix) => session.items.get(ix).map(|item| self.render_marker(row_ix, ix, item, cx)),
                Row::ProcessHead(t) => Some(self.render_process_head(t, session, cx)),
                Row::Step(t, ix) => session.items.get(ix).map(|item| {
                    let live = self.is_running(t) && self.turns[t].answer.is_none() && self.turns[t].process.last() == Some(&ix);
                    let step = match text {
                        Some(text) => markdown(TextView::new(&text)).text_size(px(13.5)).into_any_element(),
                        None => self.render_step(row_ix, ix, item, live, cx),
                    };
                    let line = div().ml_2().pl_4().border_l_2().border_color(cx.theme().border);
                    line.child(step).into_any_element()
                }),
                Row::Tasks(t) => {
                    let card = self.cards.get(&self.turns[t].key);
                    card.map(|(card, _)| div().py_2().child(card.clone()).into_any_element())
                }
                Row::Answer(t) => text.map(|text| self.render_answer(t, &text, session, cx)),
                Row::Notice(_, ix) => session.items.get(ix).map(|item| self.render_notice(ix, item, cx)),
            }
        };
        let column = div().w_full().max_w(px(COLUMN)).children(element);
        h_flex().w_full().justify_center().child(column).into_any_element()
    }

    /// An interim message of the agent among the steps.
    fn is_note(&self, ix: usize, cx: &App) -> bool {
        self.session(cx).is_some_and(|s| matches!(s.items.get(ix), Some(ChatItem::Assistant { .. })))
    }

    fn render_user(&self, item: &ChatItem, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (label, text, files): (_, _, &[Attachment]) = match item {
            ChatItem::User { text, tag, attachments, .. } => (tag.as_ref(), text, attachments),
            ChatItem::Brief { text, label, attachments, .. } => (Some(label), text, attachments),
            _ => return Empty.into_any_element(),
        };
        let small = |text: String| div().text_size(px(12.)).text_color(theme.muted_foreground).child(text);
        let bubble = div()
            .max_w(relative(0.78))
            .px_4()
            .py(px(10.))
            .rounded(px(20.))
            .bg(theme.secondary)
            .text_size(px(15.))
            .child(text.clone());
        let file = |a: &Attachment| {
            h_flex()
                .max_w_full()
                .gap_1()
                .px_2()
                .py_1()
                .rounded(px(8.))
                .bg(theme.muted)
                .text_size(px(12.))
                .text_color(theme.muted_foreground)
                .child(Icon::new(IconName::File).size(px(13.)))
                .child(div().min_w_0().truncate().child(a.name.clone()))
        };
        v_flex()
            .items_end()
            .gap_1()
            .pt_6()
            .pb_3()
            .children(label.map(|l| small(l.clone())))
            .when(!text.is_empty(), |d| d.child(bubble))
            .when(!files.is_empty(), |d| d.child(h_flex().flex_wrap().justify_end().gap_1().children(files.iter().map(file))))
            .into_any_element()
    }

    fn render_marker(&self, row: usize, ix: usize, item: &ChatItem, cx: &Context<Self>) -> AnyElement {
        let ChatItem::Compaction { status, summary, error, .. } = item else { return Empty.into_any_element() };
        let label = match (status.as_str(), error) {
            ("in_progress", _) => "대화가 길어져서 앞부분을 요약하고 있어요".into(),
            ("completed", _) => "대화가 길어져서 앞부분을 요약했어요".into(),
            ("cancelled", _) => "요약을 중단했어요".into(),
            (_, Some(error)) => format!("앞부분을 요약하지 못했어요: {error}"),
            _ => "앞부분을 요약하지 못했어요".into(),
        };
        let open = self.open_items.get(&ix) == Some(&true);
        let muted = cx.theme().muted_foreground;
        let head = h_flex().id(("marker", ix)).gap_1().py_1().text_size(px(13.)).text_color(muted).child(label);
        let head = match summary.trim() {
            "" => head,
            _ => head
                .cursor_pointer()
                .child(chevron(open))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_item(row, ix, !open, cx))),
        };
        v_flex()
            .child(head)
            .when(open, |d| d.child(markdown(TextView::markdown(("summary", ix), summary.clone())).text_size(px(13.5))))
            .into_any_element()
    }

    fn render_process_head(&self, t: usize, session: &Session, cx: &Context<Self>) -> AnyElement {
        let turn = &self.turns[t];
        let (running, open) = (self.is_running(t), self.is_open(t));
        let (started, took) = match turn.user_item(&session.items) {
            Some(ChatItem::User { started_at, duration_ms, .. } | ChatItem::Brief { started_at, duration_ms, .. }) => {
                (*started_at, *duration_ms)
            }
            _ => (None, None),
        };
        let label = if running {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
            match started.map(|started| now.saturating_sub(started) / 1000) {
                Some(seconds @ 0..60) => format!("작업 중 · {seconds}초"),
                Some(seconds) => format!("작업 중 · {}분 {}초", seconds / 60, seconds % 60),
                None => "작업 중".into(),
            }
        } else {
            // The duration is under the answer, if there is one.
            let took = took.filter(|_| turn.answer.is_none()).map(|ms| format!(" · {}", duration_label(ms)));
            format!("작업 과정 · {}단계{}", turn.process.len(), took.unwrap_or_default())
        };
        // Closed while running: still tell what the agent is doing.
        let current = turn.process.last().filter(|_| running && !open && turn.answer.is_none());
        let current = current.and_then(|&ix| session.items.get(ix)).map(step_title);
        let theme = cx.theme();
        let head = h_flex()
            .id(("process", t))
            .gap_2()
            .py_1()
            .text_color(theme.muted_foreground)
            .child(div().flex_none().child(label))
            .children(current.map(|title| div().min_w_0().truncate().child(title)));
        if turn.process.is_empty() {
            return head.into_any_element();
        }
        head.hover(|s| s.text_color(theme.foreground))
            .cursor_pointer()
            .child(chevron(open))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_process(t, cx)))
            .into_any_element()
    }

    /// `live`: the agent is on this step right now.
    fn render_step(&mut self, row: usize, ix: usize, item: &ChatItem, live: bool, cx: &Context<Self>) -> AnyElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let open = self.open_items.get(&ix).copied();
        let line = || h_flex().id(("step", ix)).gap_2().py_1().text_size(px(13.)).text_color(muted);
        match item {
            ChatItem::Tool { title, status, .. } => {
                let (open, more) = (open == Some(true), has_details(item));
                let failed = status == "failed";
                let head = line()
                    .child(div().flex_1().min_w_0().truncate().child(first_line(title)))
                    .child(div().flex_none().when(failed, |d| d.text_color(danger)).child(status_label(status)));
                if !more {
                    return head.into_any_element();
                }
                let head = head
                    .cursor_pointer()
                    .child(chevron(open))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_item(row, ix, !open, cx)));
                if !open {
                    return head.into_any_element();
                }
                let level = self.levels.get(&ix).copied().unwrap_or_default();
                let shown = self.details.entry(ix).or_insert_with(|| Rc::new(details(item, level))).clone();
                v_flex().child(head).child(self.render_details(row, ix, level, &shown, cx)).into_any_element()
            }
            ChatItem::Thought { text, .. } => {
                let open = open.unwrap_or(live);
                let text = text.trim();
                let label = if live { "생각하고 있어요" } else { "생각" };
                let head = line()
                    .cursor_pointer()
                    .child(div().flex_none().child(label))
                    .when(!open, |d| d.child(div().flex_1().min_w_0().truncate().child(first_line(text))))
                    .child(chevron(open))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_item(row, ix, !open, cx)));
                let body = || div().pb_1().text_size(px(13.)).text_color(muted).child(text.to_owned());
                v_flex().child(head).when(open, |d| d.child(body())).into_any_element()
            }
            ChatItem::Plan { entries, .. } => {
                let done = entries.iter().filter(|e| e.status == "completed").count();
                let entry = |e: &PlanEntry| {
                    let mark = match e.status.as_str() {
                        "completed" => "✓",
                        "in_progress" => "›",
                        _ => "·",
                    };
                    let text = div().flex_1().min_w_0().child(e.content.clone());
                    h_flex().items_start().gap_2().child(div().w(px(10.)).child(mark)).child(text)
                };
                v_flex()
                    .py_1()
                    .text_size(px(13.))
                    .text_color(muted)
                    .child(format!("계획 {done}/{}", entries.len()))
                    .children(entries.iter().map(entry))
                    .into_any_element()
            }
            _ => Empty.into_any_element(),
        }
    }

    fn render_details(&self, row: usize, ix: usize, level: usize, shown: &Details, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let block = |block: &Block| {
            let code = |text: &SharedString| div().px_2().w_full().child(text.clone());
            match block {
                Block::Label(text) => div().pt_1().text_color(theme.muted_foreground).child(text.clone()),
                Block::Text(text) => code(text).py_1().rounded(px(6.)).bg(theme.muted),
                Block::Lines(Mark::Same, text) => code(text).bg(theme.muted),
                Block::Lines(Mark::Removed, text) => code(text).bg(theme.danger.opacity(0.12)),
                Block::Lines(Mark::Added, text) => code(text).bg(theme.success.opacity(0.12)),
            }
        };
        let body = v_flex()
            .pb_2()
            .font_family(theme.mono_font_family.clone())
            .text_size(theme.mono_font_size)
            .children(shown.blocks.iter().map(block));
        match (shown.cut, is_last_level(level)) {
            (false, _) => body,
            (true, true) => {
                body.child(div().pt_1().text_color(theme.muted_foreground).child("너무 길어서 여기까지만 보여 줘요"))
            }
            (true, false) => body.child(
                h_flex().pt_1().child(
                    Button::new(("more", ix))
                        .ghost()
                        .xsmall()
                        .label("더 보기")
                        .on_click(cx.listener(move |this, _, _, cx| this.show_more(row, ix, cx))),
                ),
            ),
        }
    }

    fn render_answer(&self, t: usize, text: &Entity<TextViewState>, session: &Session, cx: &App) -> AnyElement {
        let turn = &self.turns[t];
        let took = match turn.user_item(&session.items) {
            Some(ChatItem::User { duration_ms, .. } | ChatItem::Brief { duration_ms, .. }) => *duration_ms,
            _ => None,
        };
        let (store, key, ix) = (self.store.clone(), self.key.clone(), turn.answer.unwrap_or_default());
        let source = move |_: &mut Window, cx: &mut App| {
            let session = store.read(cx).state.session(&key);
            session.and_then(|s| s.items.get(ix)?.text()).unwrap_or_default().to_owned().into()
        };
        let footer = h_flex()
            .gap_1()
            .text_size(px(12.))
            .text_color(cx.theme().muted_foreground)
            .child(Clipboard::new(("copy", ix)).tooltip("복사").value_fn(source))
            .children(took.map(duration_label));
        v_flex()
            .py_2()
            .gap_1()
            .child(markdown(TextView::new(text)).text_size(px(15.)))
            .when(!self.is_running(t), |d| d.child(footer))
            .into_any_element()
    }

    /// A notice may lead to another conversation.
    fn render_notice(&self, ix: usize, item: &ChatItem, cx: &Context<Self>) -> AnyElement {
        let ChatItem::Notice { text, tone, link, .. } = item else { return Empty.into_any_element() };
        let theme = cx.theme();
        let color = if *tone == NoticeTone::Error { theme.danger } else { theme.muted_foreground };
        let link = link.clone().map(|link| {
            Button::new(("notice-link", ix)).link().small().label(link.label).on_click(cx.listener(
                move |this, _, _, cx| this.store.update(cx, |store, cx| store.activate(link.key.clone(), cx)),
            ))
        });
        h_flex()
            .flex_wrap()
            .gap_2()
            .py_1()
            .text_size(px(13.))
            .text_color(color)
            .child(div().min_w_0().child(text.clone()))
            .children(link)
            .into_any_element()
    }

    // ---- around the transcript ----

    fn render_empty(&self, session: &Session, cx: &App) -> Div {
        let folder = session.cwd.rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
        let agent = self.store.read(cx).state.agents.iter().find(|a| a.id == session.agent_id);
        let agent = agent.map_or(session.agent_id.clone(), |a| a.name.clone());
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(div().text_size(px(20.)).child("무엇을 도와드릴까요?"))
            .child(div().text_color(cx.theme().muted_foreground).child(format!("{agent} · {folder}")))
    }

    fn render_queue(&self, session: &Session, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let row = |(n, message): (usize, &baton_model::QueuedMessage)| {
            let id = message.id.clone();
            let names = || message.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
            let text = if message.text.is_empty() { names() } else { first_line(&message.text) };
            h_flex()
                .gap_2()
                .px_3()
                .py_1()
                .rounded(px(10.))
                .bg(theme.muted)
                .text_size(px(13.))
                .child(div().flex_none().text_color(theme.muted_foreground).child("대기 중"))
                .child(div().flex_1().min_w_0().truncate().child(text))
                .child(
                    Button::new(("unqueue", n))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("대기열에서 빼기")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |store, cx| store.unqueue(&this.key, &id, cx));
                        })),
                )
        };
        v_flex().gap_1().children(session.queued.iter().enumerate().map(row))
    }

    fn render_composer(&self, session: &Session, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let is_empty = self.composer.read(cx).value().trim().is_empty();
        let button = Button::new("send").small().rounded(px(999.));
        let button = if session.busy && is_empty {
            let stop = button.icon(IconName::Square).tooltip("중단 (Esc)");
            stop.on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        } else {
            button
                .primary()
                .icon(IconName::ArrowUp)
                .tooltip(if session.busy { "대기열에 추가 (Enter)" } else { "전송 (Enter)" })
                .disabled(is_empty || !self.can_send(cx))
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
        };
        v_flex()
            .gap_1()
            .p_2()
            .rounded(px(18.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .child(Textarea::new(&self.composer).appearance(false).bordered(false).text_size(px(15.)))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1()
                            .when(session.parent.is_none(), |d| d.child(self.team_picker.clone()))
                            .child(div().flex_1().min_w_0().child(self.pickers.clone())),
                    )
                    .child(button),
            )
    }

    /// Everything below the transcript.
    fn render_bottom(&self, session: &Session, cx: &Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let line = |text: &'static str| div().px_2().text_size(px(13.)).text_color(muted).child(text);
        let area = v_flex().w_full().max_w(px(COLUMN)).gap_2().child(self.banners.clone());
        if session.archived || Store::is_read_only(session) {
            return area.child(line("끝난 작업이에요. 기록만 볼 수 있어요"));
        }
        let failed = session.attach_error.as_ref().map(|error| {
            let text = v_flex()
                .flex_1()
                .min_w_0()
                .child("대화를 다시 연결하지 못했어요")
                .child(div().text_color(muted).child(error.clone()));
            let retry = Button::new("retry").small().label("다시 시도").on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |store, cx| store.retry_attach(&this.key, cx));
            }));
            h_flex().gap_3().px_3().py_2().rounded(px(10.)).bg(cx.theme().muted).text_size(px(13.)).child(text).child(retry)
        });
        let connecting = self.store.read(cx).is_attaching(&self.key);
        area.children(failed)
            .when(connecting, |d| d.child(line("연결하고 있어요")))
            .child(self.pending.clone())
            .when(!session.queued.is_empty(), |d| d.child(self.render_queue(session, cx)))
            .when(session.parent.is_some(), |d| {
                d.child(div().px_2().text_size(px(12.)).text_color(muted).child("여기에 쓴 내용은 총괄에게도 전달돼요"))
            })
            .child(self.render_composer(session, cx))
    }
}

impl Focusable for ChatPane {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl Render for ChatPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = v_flex()
            .size_full()
            .bg(cx.theme().background)
            .capture_action(cx.listener(Self::before_escape))
            .on_action(cx.listener(Self::on_escape));
        let (this, store) = (cx.entity(), self.store.clone());
        let Some(session) = store.read(cx).state.session(&self.key) else { return pane };
        let transcript = if self.rows.is_empty() {
            self.render_empty(session, cx).into_any_element()
        } else {
            MessageScroller::new("chat", self.scroller.clone(), move |ix, _, cx| {
                this.update(cx, |this, cx| this.render_row(ix, cx))
            })
            .with_row_style(StyleRefinement::default().px(px(24.)).pb(px(0.)))
            .with_jump_button_label("맨 아래로")
            .into_any_element()
        };
        let bottom = self.render_bottom(session, cx);
        pane.child(div().flex_1().min_h_0().child(transcript))
            .child(h_flex().w_full().justify_center().px_6().pt_2().pb_3().child(bottom))
    }
}

/// Selectable markdown whose links open in the system browser; other schemes are ignored.
fn markdown(view: TextView) -> TextView {
    view.selectable(true).line_height(relative(1.7)).on_link_click(|url, _, _, cx| {
        if ["https://", "http://", "mailto:"].iter().any(|scheme| url.starts_with(scheme)) {
            cx.open_url(url);
        }
    })
}

fn chevron(open: bool) -> Icon {
    Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(14.))
}

/// What a step is about, in one line.
fn step_title(item: &ChatItem) -> String {
    match item {
        ChatItem::Tool { title, .. } => first_line(title),
        ChatItem::Plan { .. } => "계획".into(),
        ChatItem::Thought { .. } => "생각하고 있어요".into(),
        other => first_line(other.text().unwrap_or_default().trim()),
    }
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().to_owned()
}

#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;
