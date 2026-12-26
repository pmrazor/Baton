//! Split-pane UI: renders the folder's [`Layout`] tree as rounded cards with per-group tab strips,
//! drag-and-drop split zones, and draggable dividers, collapsing to one card when space is tight.

use std::collections::HashSet;

use gpui::{prelude::*, *};
use gpui_component::{Sizable as _, WindowExt as _, spinner::Spinner};

use super::{ResizeDrag, Shell, empty_logo, no_chat_view};
use crate::{
    chat_pane::{ChatPane, OpenDiff},
    code::{Doc, DocKind},
    code_view::DocPane,
    ext_view::ExtView,
    extension_page::ExtensionPage,
    file_tree::DragEntry,
    panes::{Axis, Divider, GroupId, Item, Kind, Layout, Rect, Sizes, SplitPath, Zone},
    shell_frame::{PANE_MIN_H, PANE_MIN_W},
    shell_strip::{self, DragTab, TabStrip},
    store::Store,
    terminal_panel::GAP,
    theme::{Tokens, tokens},
};

/// What one group's body (or the collapsed single card) currently displays.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum PaneBody {
    Chat(String),
    Doc(Doc),
    /// Connecting a new conversation; `compact` uses a small spinner inside a split pane.
    Connecting { agent: SharedString, compact: bool },
    NoDoc,
    NoChat,
}

fn zone_name(zone: Zone) -> &'static str {
    match zone {
        Zone::Left => "left",
        Zone::Right => "right",
        Zone::Top => "top",
        Zone::Bottom => "bottom",
        Zone::Center => "center",
    }
}

fn divider_selector(split: &SplitPath, index: usize) -> String {
    if split.indices().is_empty() {
        format!("pane-divider-{index}")
    } else {
        let path: Vec<String> = split.indices().iter().map(ToString::to_string).collect();
        format!("pane-divider-{}-{index}", path.join("-"))
    }
}

impl Shell {
    /// Makes the conversation's pane if it wasn't shown yet and fits it to its place.
    pub(super) fn prepare_pane(
        &mut self,
        key: &str,
        docked: bool,
        store: &Entity<Store>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panes.contains_key(key) {
            let pane = cx.new(|cx| ChatPane::new(store.clone(), key.to_owned(), window, cx));
            // Ends with the pane.
            cx.subscribe(&pane, |this, _, OpenDiff(doc), cx| {
                let code = this.frame.read(cx).code.clone();
                code.update(cx, |code, cx| code.open(doc.clone(), None, cx));
            })
            .detach();
            self.panes.insert(key.to_owned(), pane);
        }
        self.panes[key].update(cx, |pane, cx| pane.set_docked(docked, cx));
    }

    /// Makes or updates the light [`DocPane`] for `slot` (`Some(gid)` or `None` when collapsed).
    pub(super) fn prepare_doc_pane(
        &mut self,
        slot: Option<GroupId>,
        folder: &str,
        doc: &Doc,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if doc.kind == DocKind::Extension {
            self.doc_panes.remove(&slot);
            self.ext_views.remove(&slot);
            match self.extension_pages.get(&slot) {
                Some(page) => page.update(cx, |page, cx| page.set_id(&doc.path, cx)),
                None => {
                    let (frame, id) = (self.frame.clone(), doc.path.clone());
                    self.extension_pages.insert(slot, cx.new(|cx| ExtensionPage::new(frame, id, cx)));
                }
            }
            return;
        }
        if let DocKind::ExtView { ext, view, key } = &doc.kind {
            self.doc_panes.remove(&slot);
            self.extension_pages.remove(&slot);
            match self.ext_views.get(&slot) {
                Some(pane) => pane.update(cx, |pane, cx| pane.set_target(ext.clone(), view.clone(), key.clone(), cx)),
                None => {
                    let frame = self.frame.clone();
                    let (ext, view, key) = (ext.clone(), view.clone(), key.clone());
                    self.ext_views.insert(slot, cx.new(|cx| ExtView::new(frame, ext, view, key, true, cx)));
                }
            }
            return;
        }
        self.extension_pages.remove(&slot);
        self.ext_views.remove(&slot);
        if let Some(pane) = self.doc_panes.get(&slot) {
            pane.update(cx, |pane, cx| pane.set_doc(folder.to_owned(), doc.clone(), cx));
        } else {
            let view = self.code.clone();
            let pane = cx.new(|cx| DocPane::new(view, folder.to_owned(), doc.clone(), window, cx));
            self.doc_panes.insert(slot, pane);
        }
    }

    /// Ensures `strips` and `group_focus` exist for every active slot and prunes removed groups.
    /// Keeps group strips and focus handles alive across temporary collapse while `layout_groups` holds them.
    pub(super) fn sync_group_entities(
        &mut self,
        slots: &[Option<GroupId>],
        layout_groups: &[GroupId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visible: HashSet<Option<GroupId>> = slots.iter().copied().collect();
        let mut keep: HashSet<Option<GroupId>> = visible.clone();
        keep.extend(layout_groups.iter().copied().map(Some));
        self.strips.retain(|slot, _| slot.is_none() || keep.contains(slot));
        self.doc_panes.retain(|slot, _| visible.contains(slot));
        self.extension_pages.retain(|slot, _| visible.contains(slot));
        self.ext_views.retain(|slot, _| visible.contains(slot));
        self.group_focus.retain(|slot, _| slot.is_none() || keep.contains(slot));
        for &slot in slots {
            self.strips
                .entry(slot)
                .or_insert_with(|| cx.new(|cx| TabStrip::new(self.frame.clone(), slot, cx)));
            self.group_focus.entry(slot).or_insert_with(|| {
                let handle = cx.focus_handle();
                let sub = match slot {
                    Some(gid) => cx.on_focus_in(&handle, window, move |this, _, cx| {
                        this.activate_group(gid, cx);
                    }),
                    None => Subscription::new(|| {}),
                };
                (handle, sub)
            });
        }
    }

    pub(super) fn activate_group(&mut self, id: GroupId, cx: &mut Context<Self>) {
        self.frame.update(cx, |frame, cx| frame.activate_group(id, cx));
    }

    /// Whether `slot` currently contains keyboard focus.
    pub(super) fn slot_has_focus(&self, slot: Option<GroupId>, window: &Window, cx: &App) -> bool {
        self.group_focus.get(&slot).is_some_and(|(handle, _)| handle.contains_focused(window, cx))
    }

    /// The slot that currently holds the active group (`None` when collapsed).
    pub(super) fn active_slot(&self) -> Option<GroupId> {
        if self.collapsed { None } else { self.active_group }
    }

    pub(super) fn active_slot_body(&self) -> Option<&PaneBody> {
        self.pane_bodies.get(&self.active_slot())
    }

    /// Gives keyboard focus to the active group's front item (or its empty group focus handle).
    pub(super) fn focus_active_group(&self, window: &mut Window, cx: &mut Context<Self>) {
        let slot = self.active_slot();
        let Some(body) = self.pane_bodies.get(&slot) else { return };
        match body {
            PaneBody::Doc(doc) if doc.kind == DocKind::Extension => {
                if let Some(page) = self.extension_pages.get(&slot).cloned() {
                    window.defer(cx, move |window, cx| {
                        if !window.has_active_dialog(cx) {
                            page.update(cx, |page, cx| page.focus(window, cx));
                        }
                    });
                }
            }
            PaneBody::Doc(doc) if matches!(doc.kind, DocKind::ExtView { .. }) => {
                if let Some(view) = self.ext_views.get(&slot).cloned() {
                    window.defer(cx, move |window, cx| {
                        if !window.has_active_dialog(cx) {
                            view.update(cx, |view, cx| view.focus(window, cx));
                        }
                    });
                }
            }
            PaneBody::Doc(_) => {
                if let Some(doc_pane) = self.doc_panes.get(&slot).cloned() {
                    window.defer(cx, move |window, cx| {
                        if !window.has_active_dialog(cx) {
                            doc_pane.update(cx, |pane, cx| pane.focus(window, cx));
                        }
                    });
                }
            }
            PaneBody::Chat(key) => {
                if let Some(pane) = self.panes.get(key) {
                    let focus = pane.focus_handle(cx);
                    window.defer(cx, move |window, cx| {
                        if !window.has_active_dialog(cx) {
                            focus.focus(window, cx);
                        }
                    });
                }
            }
            PaneBody::Connecting { .. } | PaneBody::NoDoc | PaneBody::NoChat => {
                if let Some((handle, _)) = self.group_focus.get(&slot) {
                    let focus = handle.clone();
                    window.defer(cx, move |window, cx| {
                        if !window.has_active_dialog(cx) {
                            focus.focus(window, cx);
                        }
                    });
                }
            }
        }
    }

    /// Estimates the panes area size before the first layout pass measures `panes_bounds`.
    pub(super) fn estimate_panes_size(&self, window: &Window, cx: &App) -> Size<Pixels> {
        let viewport = window.viewport_size();
        let frame = self.frame.read(cx);
        let side = if self.side.is_some() { frame.side_width + GAP } else { px(0.) };
        let panel = if self.panel_open { frame.panel_height + GAP } else { px(0.) };
        let width = (viewport.width - crate::shell_rail::WIDTH - px(4.) - side).max(px(0.));
        let height = (viewport.height - px(38.) - px(5.) - panel).max(px(0.));
        size(width, height)
    }

    /// Called after layout measures a new size for the panes area.
    pub(super) fn on_panes_resized(&mut self, next: Size<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.frame.update(cx, |frame, cx| frame.set_pane_size(next, cx));
        // If `Frame` did not notify (collapse state unchanged), still redraw at the exact measured size.
        self.refresh(window, cx);
        cx.notify();
    }

    /// Updates `drop_preview` during a `DragTab` drag move over the panes area.
    fn on_tab_drag_move(&mut self, event: &DragMoveEvent<DragTab>, _: &mut Window, cx: &mut Context<Self>) {
        let drag = event.drag(cx).clone();
        let folder = self.frame.read(cx).store.read(cx).state.workspace.clone();
        let next = if folder.as_deref() == Some(drag.folder.as_str()) {
            self.zone_under_point(event.event.position).filter(|&(gid, zone)| {
                self.frame.read(cx).can_drop_tab(&drag.item, gid, zone)
            })
        } else {
            None
        };
        if next != self.drop_preview {
            self.drop_preview = next;
            cx.notify();
        }
    }

    /// Updates `drop_preview` during a file-tree `DragEntry` drag move over the panes area.
    fn on_file_drag_move(&mut self, event: &DragMoveEvent<DragEntry>, _: &mut Window, cx: &mut Context<Self>) {
        let drag = event.drag(cx).clone();
        let folder = self.frame.read(cx).store.read(cx).state.workspace.clone();
        let next = if !drag.dir && folder.as_deref() == Some(drag.folder.as_str()) {
            self.zone_under_point(event.event.position).filter(|&(gid, zone)| {
                self.frame.read(cx).can_open_file_at(&drag.path, gid, zone)
            })
        } else {
            None
        };
        if next != self.drop_preview {
            self.drop_preview = next;
            cx.notify();
        }
    }

    fn zone_under_point(&self, pos: Point<Pixels>) -> Option<(GroupId, Zone)> {
        let base = self.panes_bounds.get().origin;
        let bodies = self.group_body_rects.borrow();
        for (&gid, r) in bodies.iter() {
            let bounds = Bounds::new(
                point(base.x + px(r.x), base.y + px(r.y)),
                size(px(r.width), px(r.height)),
            );
            if bounds.contains(&pos) {
                let lx = f32::from(pos.x - bounds.origin.x);
                let ly = f32::from(pos.y - bounds.origin.y);
                return Some((gid, Layout::zone_at(lx, ly, r.width, r.height)));
            }
        }
        None
    }

    fn zone_in_group(&self, gid: GroupId, pos: Point<Pixels>) -> Zone {
        let base = self.panes_bounds.get().origin;
        if let Some(r) = self.group_body_rects.borrow().get(&gid) {
            let lx = f32::from(pos.x - (base.x + px(r.x)));
            let ly = f32::from(pos.y - (base.y + px(r.y)));
            Layout::zone_at(lx, ly, r.width, r.height)
        } else if let Some((preview_gid, zone)) = self.drop_preview
            && preview_gid == gid
        {
            zone
        } else {
            Zone::Center
        }
    }

    fn grab_pane_divider(
        &mut self,
        split: SplitPath,
        index: usize,
        axis: Axis,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if event.click_count == 2 {
            self.resizing = None;
            self.frame.update(cx, |frame, cx| frame.equalize_split(&split, cx));
            cx.notify();
            return;
        }
        let limits = {
            let frame = self.frame.read(cx);
            let sizes = frame.sizes();
            frame.layout().and_then(|l| l.divider_drag_info(&split, index, sizes))
        };
        if let Some(limits) = limits {
            self.resizing = Some(ResizeDrag::Pane { split, index, axis, start: event.position, limits });
            cx.notify();
        }
    }

    fn body_element(&self, slot: Option<GroupId>, body: &PaneBody, t: Tokens, cx: &App) -> AnyElement {
        let middle = || {
            div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(4.))
                .p(px(24.))
                .text_center()
                .line_height(relative(1.6))
        };
        match body {
            PaneBody::Chat(key) => match self.panes.get(key) {
                Some(pane) => pane.clone().cached(StyleRefinement::default().size_full()).into_any_element(),
                None => div().into_any_element(),
            },
            PaneBody::Doc(doc) if doc.kind == DocKind::Extension => match self.extension_pages.get(&slot) {
                Some(page) => page.clone().cached(StyleRefinement::default().size_full()).into_any_element(),
                None => div().into_any_element(),
            },
            PaneBody::Doc(doc) if matches!(doc.kind, DocKind::ExtView { .. }) => match self.ext_views.get(&slot) {
                Some(view) => view.clone().cached(StyleRefinement::default().size_full()).into_any_element(),
                None => div().into_any_element(),
            },
            PaneBody::Doc(_) => match self.doc_panes.get(&slot) {
                Some(pane) => pane.clone().cached(StyleRefinement::default().size_full()).into_any_element(),
                None => div().into_any_element(),
            },
            PaneBody::Connecting { compact: true, .. } => {
                div().flex().size_full().items_center().justify_center().child(Spinner::new()).into_any_element()
            }
            PaneBody::Connecting { agent, compact: false } => middle()
                .gap(px(12.))
                .text_color(t.muted)
                .child(Spinner::new().large())
                .child(format!("{agent}에 연결하고 있어요…"))
                .into_any_element(),
            PaneBody::NoDoc => middle().debug_selector(|| "no-doc".into()).child(empty_logo(cx)).into_any_element(),
            PaneBody::NoChat => no_chat_view(self.frame.clone(), cx),
        }
    }

    fn drop_overlay(gid: GroupId, zone: Zone, t: Tokens) -> Div {
        let zone_label = zone_name(zone);
        let base = div()
            .debug_selector(move || format!("drop-zone-{gid}-{zone_label}"))
            .absolute()
            .bg(Hsla::from(t.accent).opacity(0.18))
            .border_2()
            .border_color(Hsla::from(t.accent).opacity(0.65))
            .rounded(px(6.));
        match zone {
            Zone::Left => base.top_0().bottom_0().left_0().w(relative(0.5)),
            Zone::Right => base.top_0().bottom_0().right_0().w(relative(0.5)),
            Zone::Top => base.left_0().right_0().top_0().h(relative(0.5)),
            Zone::Bottom => base.left_0().right_0().bottom_0().h(relative(0.5)),
            Zone::Center => base.inset_0(),
        }
    }

    fn render_group_card(
        &self,
        gid: GroupId,
        rect: Rect,
        body: &PaneBody,
        folder: Option<&str>,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut head_style = StyleRefinement::default().flex_none();
        (head_style.size.width, head_style.size.height) = (Some(relative(1.).into()), Some(shell_strip::HEIGHT.into()));
        let head = self.strips.get(&Some(gid)).map(|strip| strip.clone().cached(head_style));
        let focus = self.group_focus.get(&Some(gid)).map(|(h, _)| h.clone());
        let shown = self.body_element(Some(gid), body, t, cx);
        let preview = self.drop_preview.filter(|&(preview_gid, _)| preview_gid == gid).map(|(_, z)| z);

        let check_folder = folder.map(str::to_owned);
        let drop_folder_tab = check_folder.clone();
        let drop_folder_file = check_folder.clone();
        let body_el = div()
            .id(("pane-body", gid.raw()))
            .debug_selector(move || format!("pane-body-{gid}"))
            .relative()
            .flex_1()
            .min_h_0()
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .capture_any_mouse_down(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if event.button == MouseButton::Left {
                    this.activate_group(gid, cx);
                }
            }))
            .can_drop(move |value, _, _| {
                if let Some(drag) = value.downcast_ref::<DragTab>() {
                    return check_folder.as_deref() == Some(drag.folder.as_str());
                }
                if let Some(drag) = value.downcast_ref::<DragEntry>() {
                    return !drag.dir && check_folder.as_deref() == Some(drag.folder.as_str());
                }
                false
            })
            .on_drop(cx.listener(move |this, drag: &DragTab, window, cx| {
                this.drop_preview = None;
                if drop_folder_tab.as_deref() != Some(drag.folder.as_str()) {
                    return;
                }
                let zone = this.zone_in_group(gid, window.mouse_position());
                cx.stop_propagation();
                this.frame.update(cx, |frame, cx| {
                    frame.drop_tab(&drag.item, gid, zone, cx);
                });
            }))
            .on_drop(cx.listener(move |this, drag: &DragEntry, window, cx| {
                this.drop_preview = None;
                if drag.dir || drop_folder_file.as_deref() != Some(drag.folder.as_str()) {
                    return;
                }
                let zone = this.zone_in_group(gid, window.mouse_position());
                cx.stop_propagation();
                this.frame.update(cx, |frame, cx| {
                    frame.open_file_at(&drag.path, gid, zone, cx);
                });
            }))
            .child(shown)
            .children(preview.map(|zone| Self::drop_overlay(gid, zone, t)));

        div()
            .debug_selector(move || format!("pane-group-{gid}"))
            .absolute()
            .left(px(rect.x))
            .top(px(rect.y))
            .w(px(rect.width))
            .h(px(rect.height))
            .flex()
            .flex_col()
            .border_1()
            .border_color(t.border)
            .rounded(px(10.))
            .bg(t.bg)
            .overflow_hidden()
            .when_some(focus, |d, handle| d.track_focus(&handle))
            // Pressing beside text fields or in the empty strip leaves keyboard focus where it is.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .children(head)
            .child(body_el)
            .into_any_element()
    }

    fn render_divider(&self, divider: &Divider, cx: &mut Context<Self>) -> AnyElement {
        let selector = divider_selector(&divider.split, divider.index);
        let id = SharedString::from(selector.clone());
        let (split, index, axis) = (divider.split.clone(), divider.index, divider.axis);
        let handle = div()
            .id(id)
            .debug_selector(move || selector.clone())
            .absolute()
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, event, _, cx| {
                this.grab_pane_divider(split.clone(), index, axis, event, cx);
            }));
        match axis {
            Axis::Row => {
                let cx_pos = divider.rect.x + divider.rect.width * 0.5;
                handle
                    .left(px(cx_pos - 3.0))
                    .top(px(divider.rect.y))
                    .w(px(6.))
                    .h(px(divider.rect.height))
                    .cursor_col_resize()
            }
            Axis::Column => {
                let cy_pos = divider.rect.y + divider.rect.height * 0.5;
                handle
                    .left(px(divider.rect.x))
                    .top(px(cy_pos - 3.0))
                    .w(px(divider.rect.width))
                    .h(px(6.))
                    .cursor_row_resize()
            }
        }
        .into_any_element()
    }

    /// Renders the split-pane area (either all groups + dividers, or the collapsed single card).
    pub(super) fn render_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        if !cx.has_active_drag() && self.drop_preview.is_some() {
            self.drop_preview = None;
        }
        let t = tokens(cx);
        let measured = self.panes_bounds.get();
        let area_size = if measured.size.width > px(0.) && measured.size.height > px(0.) {
            measured.size
        } else {
            self.estimate_panes_size(window, cx)
        };
        self.last_rendered_panes.set(area_size);

        let folder = self.frame.read(cx).store.read(cx).state.workspace.clone();
        let panes_bounds = self.panes_bounds.clone();
        let last_rendered = self.last_rendered_panes.clone();
        let shell_for_resize = cx.entity().downgrade();
        let measure_canvas = canvas(
            move |bounds, window, cx| {
                let prev = panes_bounds.get();
                panes_bounds.set(bounds);
                let rendered = last_rendered.get();
                let first = prev.size.width <= px(0.) && bounds.size.width > px(0.);
                let resized = (bounds.size.width - rendered.width).abs() > px(0.5)
                    || (bounds.size.height - rendered.height).abs() > px(0.5);
                if first || resized {
                    let shell = shell_for_resize.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| shell.on_panes_resized(bounds.size, window, cx));
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();

        if self.collapsed {
            self.group_body_rects.borrow_mut().clear();
            let mut head_style = StyleRefinement::default().flex_none();
            (head_style.size.width, head_style.size.height) = (Some(relative(1.).into()), Some(shell_strip::HEIGHT.into()));
            let head = self.strips.get(&None).map(|strip| strip.clone().cached(head_style));
            let focus = self.group_focus.get(&None).map(|(h, _)| h.clone());
            let body = self.pane_bodies.get(&None).cloned().unwrap_or(PaneBody::NoChat);
            let shown = self.body_element(None, &body, t, cx);
            let card = div()
                .debug_selector(|| "pane-collapsed".into())
                .flex()
                .flex_col()
                .size_full()
                .border_1()
                .border_color(t.border)
                .rounded(px(10.))
                .bg(t.bg)
                .overflow_hidden()
                .when_some(focus, |d, handle| d.track_focus(&handle))
                .children(head)
                .child(div().flex_1().min_h_0().child(shown));
            return div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(measure_canvas)
                .child(card);
        }

        let sizes = Sizes::new(
            f32::from(area_size.width),
            f32::from(area_size.height),
            PANE_MIN_W,
            PANE_MIN_H,
            f32::from(GAP),
        );
        // Single geometry calculation per frame for both group rects and dividers.
        let (rects, dividers) = self
            .frame
            .read(cx)
            .layout()
            .map(|layout| layout.geometry(sizes))
            .unwrap_or_default();

        // Update cached body rects (local to `panes_bounds.origin`) for drag-move / drop zone calculation.
        {
            let mut bodies = self.group_body_rects.borrow_mut();
            bodies.clear();
            let strip_h = f32::from(shell_strip::HEIGHT);
            for &(gid, r) in &rects {
                bodies.insert(
                    gid,
                    Rect { x: r.x, y: r.y + strip_h, width: r.width, height: (r.height - strip_h).max(0.0) },
                );
            }
        }

        let cards: Vec<AnyElement> = rects
            .iter()
            .map(|&(gid, rect)| {
                let body = self.pane_bodies.get(&Some(gid)).cloned().unwrap_or(PaneBody::NoChat);
                self.render_group_card(gid, rect, &body, folder.as_deref(), t, cx)
            })
            .collect();
        let handles: Vec<AnyElement> = dividers.iter().map(|d| self.render_divider(d, cx)).collect();

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .on_drag_move::<DragTab>(cx.listener(Self::on_tab_drag_move))
            .on_drag_move::<DragEntry>(cx.listener(Self::on_file_drag_move))
            .child(measure_canvas)
            .children(cards)
            .children(handles)
    }

    /// Computes what each pane slot should display from the current `Frame` and `Store` state.
    pub(super) fn compute_pane_bodies(
        &self,
        cx: &App,
    ) -> (bool, Option<GroupId>, Vec<GroupId>, std::collections::HashMap<Option<GroupId>, PaneBody>) {
        let frame = self.frame.read(cx);
        let store = frame.store.read(cx);
        let state = &store.state;
        let agent_name = |id: &str| state.agents.iter().find(|a| a.id == id).map_or(id, |a| &a.name).to_owned();
        let collapsed = frame.collapsed();
        let Some(layout) = frame.layout() else {
            return (false, None, Vec::new(), std::collections::HashMap::new());
        };
        let active_group = Some(layout.active());
        let groups: Vec<GroupId> = layout.groups().into_iter().map(|g| g.id).collect();
        let mut bodies = std::collections::HashMap::new();
        if collapsed {
            let body = if let Some(agent) = &store.connecting {
                PaneBody::Connecting { agent: agent_name(agent).into(), compact: false }
            } else {
                match layout.active_item() {
                    Some(Item::Chat(key)) if state.session(key).is_some() => PaneBody::Chat(key.clone()),
                    Some(Item::Doc(doc)) => PaneBody::Doc(doc.clone()),
                    // `Some`: a saved conversation that isn't read from disk yet.
                    Some(Item::Chat(_)) | None => PaneBody::NoChat,
                }
            };
            bodies.insert(None, body);
            return (true, active_group, groups, bodies);
        }
        let compact = !layout.is_single();
        let connecting_group = store.connecting.as_ref().map(|_| {
            layout
                .last_holding(Kind::Chat)
                .or_else(|| layout.home(Kind::Chat))
                .unwrap_or(layout.active())
        });
        for group in layout.groups() {
            let body = if let Some(agent) = &store.connecting
                && connecting_group == Some(group.id)
            {
                PaneBody::Connecting { agent: agent_name(agent).into(), compact }
            } else {
                match &group.front {
                    Some(Item::Chat(key)) if state.session(key).is_some() => PaneBody::Chat(key.clone()),
                    Some(Item::Doc(doc)) => PaneBody::Doc(doc.clone()),
                    None if layout.home(Kind::Doc) == Some(group.id) => PaneBody::NoDoc,
                    Some(Item::Chat(_)) | None => PaneBody::NoChat,
                }
            };
            bodies.insert(Some(group.id), body);
        }
        (false, active_group, groups, bodies)
    }
}

#[cfg(test)]
#[path = "shell_panes_tests.rs"]
mod tests;
