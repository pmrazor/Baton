//! Pure split-pane layout model: a tree of splits and tabbed leaf groups, with geometry and
//! tolerant JSON persistence. No GPUI here.
//!
//! The app owns which tabs exist and tells the layout via [`Layout::sync`]. The layout decides
//! which group each tab lives in, which tab is in front of each group, how splits share space,
//! and where each group and divider sits.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
};

use serde_json::{Map, Value, json};

use crate::code::{Doc, DocKind, is_within};

const DEFAULT_CHAT_SHARE: f32 = 0.4;
const MIN_SHARE: f32 = 0.01;
const MIN_WEIGHT: f32 = 1e-4;
const WEIGHT_SUM_EPS: f32 = 1e-3;
const MAX_ZONE_BAND: f32 = 160.0;
const ZONE_FRACTION: f32 = 0.25;
const MAX_JSON_DEPTH: usize = 16;
const MAX_JSON_GROUPS: usize = 64;

/// Category of an [`Item`]. Within every group's tab strip, items are ordered by `Kind`
/// (`Chat` before `Doc`, with any future kinds following in declaration order).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Chat,
    Doc,
}

impl Kind {
    fn id(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Doc => "doc",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "chat" => Some(Self::Chat),
            "doc" => Some(Self::Doc),
            _ => None,
        }
    }
}

/// One tab inside a pane group.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Item {
    /// A conversation, identified by its session key.
    Chat(String),
    /// An open file, diff, or commit document.
    Doc(Doc),
}

impl Item {
    #[cfg(test)]
    pub fn chat(key: impl Into<String>) -> Self {
        Self::Chat(key.into())
    }

    #[cfg(test)]
    pub fn doc(doc: Doc) -> Self {
        Self::Doc(doc)
    }

    pub fn kind(&self) -> Kind {
        match self {
            Self::Chat(_) => Kind::Chat,
            Self::Doc(_) => Kind::Doc,
        }
    }

    fn to_json(&self) -> Option<Value> {
        match self {
            Self::Chat(key) if !key.is_empty() => Some(json!({ "chat": key })),
            Self::Doc(doc) if doc.is_file() && !doc.path.is_empty() => Some(json!({ "file": doc.path })),
            Self::Doc(Doc { kind: DocKind::ExtView { ext, view, key }, .. }) => {
                Some(json!({ "extView": { "ext": ext, "view": view, "key": key } }))
            }
            _ => None,
        }
    }

    fn from_json(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        if let Some(key) = obj.get("chat").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Some(Self::Chat(key.to_owned()));
        }
        if let Some(path) = obj.get("file").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Some(Self::Doc(Doc::file(path)));
        }
        if let Some(ext_view) = obj.get("extView").and_then(Value::as_object) {
            let ext = ext_view.get("ext").and_then(Value::as_str)?;
            let view = ext_view.get("view").and_then(Value::as_str)?;
            let key = ext_view.get("key").and_then(Value::as_str).unwrap_or("");
            if crate::ext_host::valid_ext_id(ext) && crate::ext_host::valid_view_id(view) && !key.contains('\0') {
                return Some(Self::Doc(Doc::ext_view(ext, view, key)));
            }
        }
        None
    }
}

/// Stable identifier of a leaf [`Group`] within a [`Layout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId(u64);

impl GroupId {
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for GroupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// One leaf pane with its own tab strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub id: GroupId,
    /// Open tabs in this group, ordered by [`Kind`] (chats before docs).
    pub items: Vec<Item>,
    /// The tab shown in this group; `None` only when `items` is empty.
    pub front: Option<Item>,
}

impl Group {
    fn empty(id: GroupId) -> Self {
        Self { id, items: Vec::new(), front: None }
    }

    fn has_kind(&self, kind: Kind) -> bool {
        self.items.iter().any(|item| item.kind() == kind)
    }

    /// Index immediately after the last item of `kind` (or where `kind`'s section begins if none).
    fn end_of_kind(&self, kind: Kind) -> usize {
        self.items.iter().position(|item| item.kind() > kind).unwrap_or(self.items.len())
    }

    fn insert_at_end_of_kind(&mut self, item: Item) {
        let at = self.end_of_kind(item.kind());
        self.items.insert(at, item);
        if self.front.is_none() {
            self.front = self.items.first().cloned();
        }
    }

    /// Removes every item for which `remove(item)` is true, moving `front` to the next neighbour,
    /// else the previous, else `None`. Returns the removed items in their original order.
    fn remove_where(&mut self, mut remove: impl FnMut(&Item) -> bool) -> Vec<Item> {
        let flags: Vec<bool> = self.items.iter().map(&mut remove).collect();
        if !flags.iter().any(|&drop| drop) {
            return Vec::new();
        }
        let front_at = self.front.as_ref().and_then(|front| self.items.iter().position(|item| item == front));
        let closed_front = front_at.is_some_and(|at| flags[at]);
        let removed_before = front_at.map_or(0, |at| flags[..at].iter().filter(|&&drop| drop).count());
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(self.items.len());
        for (item, drop) in self.items.drain(..).zip(flags) {
            if drop {
                removed.push(item);
            } else {
                kept.push(item);
            }
        }
        self.items = kept;
        if closed_front {
            let next_at = front_at.unwrap_or(0) - removed_before;
            self.front = self.items.get(next_at).or(self.items.last()).cloned();
        } else if self.items.is_empty() {
            self.front = None;
        }
        removed
    }

    fn remove_item(&mut self, target: &Item) -> bool {
        !self.remove_where(|item| item == target).is_empty()
    }
}

/// Direction along which a split arranges its children.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    /// Side by side (left to right).
    Row,
    /// Stacked (top to bottom).
    Column,
}

impl Axis {
    fn id(self) -> &'static str {
        match self {
            Self::Row => "row",
            Self::Column => "column",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "row" => Some(Self::Row),
            "column" => Some(Self::Column),
            _ => None,
        }
    }
}

/// Tree node: either a leaf [`Group`] or a split of two or more weighted children.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Group(Group),
    Split { axis: Axis, children: Vec<(f32, Node)> },
}

/// Drop target zone within a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Zone {
    Left,
    Right,
    Top,
    Bottom,
    Center,
}

/// Path of child indices from the root to a [`Node::Split`] (`[]` is the root split).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SplitPath(pub Vec<usize>);

impl SplitPath {
    pub fn root() -> Self {
        Self(Vec::new())
    }

    pub fn indices(&self) -> &[usize] {
        &self.0
    }
}

/// Axis-aligned rectangle in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Draggable gap between two adjacent children of a split.
#[derive(Clone, Debug, PartialEq)]
pub struct Divider {
    pub split: SplitPath,
    /// Index of the child before this divider (`0..children.len() - 1`).
    pub index: usize,
    pub axis: Axis,
    pub rect: Rect,
}

/// Viewport dimensions, minimum per-group size, and inter-pane gap for geometry and fit checks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    pub width: f32,
    pub height: f32,
    pub min_width: f32,
    pub min_height: f32,
    pub gap: f32,
}

impl Sizes {
    pub const fn new(width: f32, height: f32, min_width: f32, min_height: f32, gap: f32) -> Self {
        Self { width, height, min_width, min_height, gap }
    }
}

/// Precomputed geometry and limits for dragging one split divider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragLimits {
    pub px_per_weight: f32,
    pub start_left: f32,
    pub start_right: f32,
    pub min_left: f32,
    pub min_right: f32,
}

/// Pure split-pane layout tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    root: Node,
    active: GroupId,
    /// Every existing group id ordered from most recently used (`recent[0] == active`) to least.
    recent: Vec<GroupId>,
    /// Persistent home groups by kind (in beside mode: one for `Doc`, one for `Chat`).
    homes: BTreeMap<Kind, GroupId>,
    next_id: u64,
}

impl Default for Layout {
    fn default() -> Self {
        Self::single()
    }
}

impl Layout {
    /// One empty group.
    pub fn single() -> Self {
        let id = GroupId(1);
        Self {
            root: Node::Group(Group::empty(id)),
            active: id,
            recent: vec![id],
            homes: BTreeMap::new(),
            next_id: 2,
        }
    }

    /// Two side-by-side home groups: `[docs home, chats home]` with the given share for chats.
    pub fn beside(chat_share: f32) -> Self {
        let share = clamp_share(chat_share);
        let docs = GroupId(1);
        let chats = GroupId(2);
        let mut homes = BTreeMap::new();
        homes.insert(Kind::Doc, docs);
        homes.insert(Kind::Chat, chats);
        Self {
            root: Node::Split {
                axis: Axis::Row,
                children: vec![(1.0 - share, Node::Group(Group::empty(docs))), (share, Node::Group(Group::empty(chats)))],
            },
            active: docs,
            recent: vec![docs, chats],
            homes,
            next_id: 3,
        }
    }

    /// Verifies every structural and domain invariant of the layout.
    #[cfg(test)]
    pub fn check(&self) -> Result<(), String> {
        let mut group_ids = Vec::new();
        let mut seen_groups = HashSet::new();
        let mut seen_items = HashSet::new();
        check_node(&self.root, None, self.next_id, &mut group_ids, &mut seen_groups, &mut seen_items)?;

        if !seen_groups.contains(&self.active) {
            return Err(format!("active group {} does not exist", self.active));
        }
        if self.recent.len() != group_ids.len() {
            return Err(format!("recent has {} entries for {} groups", self.recent.len(), group_ids.len()));
        }
        if self.recent.first().copied() != Some(self.active) {
            return Err(format!("recent[0] {:?} does not match active {}", self.recent.first(), self.active));
        }
        let recent_set: HashSet<GroupId> = self.recent.iter().copied().collect();
        if recent_set != seen_groups {
            return Err("recent does not match the set of existing groups".into());
        }

        for (&kind, &home_id) in &self.homes {
            if !seen_groups.contains(&home_id) {
                return Err(format!("home for {kind:?} ({home_id}) does not exist"));
            }
        }
        if let (Some(c), Some(d)) = (self.homes.get(&Kind::Chat), self.homes.get(&Kind::Doc))
            && c == d
        {
            return Err(format!("chat and doc homes point to the same group {c}"));
        }

        let single = matches!(self.root, Node::Group(_));
        let groups = self.groups();
        for group in &groups {
            if group.items.is_empty() && !single && !self.is_home(group.id) {
                return Err(format!("empty non-home group {} in a split layout", group.id));
            }
        }
        for (&kind, &home_id) in &self.homes {
            let home = self.group(home_id).ok_or_else(|| format!("missing home {home_id}"))?;
            if home.items.is_empty() && groups.iter().any(|g| g.id != home_id && g.has_kind(kind)) {
                return Err(format!("empty {kind:?} home {home_id} while another group holds {kind:?}"));
            }
        }
        Ok(())
    }

    pub fn root(&self) -> &Node {
        &self.root
    }

    /// True when the tree has only a single leaf group (no splits).
    pub fn is_single(&self) -> bool {
        matches!(self.root, Node::Group(_))
    }

    pub fn active(&self) -> GroupId {
        self.active
    }

    pub fn active_item(&self) -> Option<&Item> {
        self.front_of(self.active)
    }

    pub fn group(&self, id: GroupId) -> Option<&Group> {
        find_group(&self.root, id)
    }

    pub fn group_of(&self, item: &Item) -> Option<GroupId> {
        self.groups().into_iter().find(|g| g.items.contains(item)).map(|g| g.id)
    }

    /// All leaf groups in visual (left-to-right, top-to-bottom) order.
    pub fn groups(&self) -> Vec<&Group> {
        let mut out = Vec::new();
        collect_groups(&self.root, &mut out);
        out
    }

    /// Most recently used group whose current front tab is of `kind`.
    pub fn last_used(&self, kind: Kind) -> Option<GroupId> {
        self.recent.iter().copied().find(|&id| self.front_of(id).is_some_and(|item| item.kind() == kind))
    }

    /// Most recently used group that holds at least one tab of `kind`.
    pub fn last_holding(&self, kind: Kind) -> Option<GroupId> {
        self.mru_holding(kind)
    }

    /// Tabs of `kind` inside group `id`, in strip order.
    pub fn group_items_of_kind(&self, id: GroupId, kind: Kind) -> Vec<&Item> {
        self.group(id)
            .map(|g| g.items.iter().filter(|item| item.kind() == kind).collect())
            .unwrap_or_default()
    }

    pub fn front_of(&self, id: GroupId) -> Option<&Item> {
        self.group(id)?.front.as_ref()
    }

    /// Every open tab in visual order, with chats before docs (ordered by [`Kind`]).
    pub fn all_items(&self) -> Vec<&Item> {
        let mut out: Vec<&Item> = self.groups().into_iter().flat_map(|g| g.items.iter()).collect();
        out.sort_by_key(|item| item.kind());
        out
    }

    pub fn home(&self, kind: Kind) -> Option<GroupId> {
        self.homes.get(&kind).copied()
    }

    pub fn is_home(&self, id: GroupId) -> bool {
        self.homes.values().any(|&home| home == id)
    }

    /// True when beside mode is active: distinct home groups exist for chats and documents.
    pub fn is_beside(&self) -> bool {
        matches!((self.home(Kind::Chat), self.home(Kind::Doc)), (Some(c), Some(d)) if c != d)
    }

    /// Reconciles open tabs with the app's authoritative lists: drops closed tabs, cleans up
    /// emptied groups, and inserts new tabs into the best matching group.
    pub fn sync(&mut self, chats: &[String], docs: &[Doc]) {
        let mut desired: Vec<Item> = Vec::with_capacity(chats.len() + docs.len());
        let mut desired_set: HashSet<Item> = HashSet::with_capacity(chats.len() + docs.len());
        for key in chats {
            let item = Item::Chat(key.clone());
            if desired_set.insert(item.clone()) {
                desired.push(item);
            }
        }
        for doc in docs {
            let item = Item::Doc(doc.clone());
            if desired_set.insert(item.clone()) {
                desired.push(item);
            }
        }

        visit_groups_mut(&mut self.root, &mut |group| {
            group.remove_where(|item| !desired_set.contains(item));
        });
        self.cleanup();

        let existing: HashSet<Item> = self.groups().into_iter().flat_map(|g| g.items.iter().cloned()).collect();
        // Keep batch-inserted items in input order when placing after the same-kind front.
        let mut batch_cursor: HashMap<(GroupId, Kind), usize> = HashMap::new();
        for item in desired {
            if existing.contains(&item) {
                continue;
            }
            let kind = item.kind();
            let target = self
                .mru_holding(kind)
                .or_else(|| self.home(kind))
                .unwrap_or(self.active);
            let group = find_group_mut(&mut self.root, target).expect("target group exists");
            let insert_at = if let Some(cursor) = batch_cursor.get_mut(&(target, kind)) {
                let at = *cursor;
                *cursor += 1;
                at
            } else if let Some(front_at) = group
                .front
                .as_ref()
                .filter(|front| front.kind() == kind)
                .and_then(|front| group.items.iter().position(|it| it == front))
            {
                let at = front_at + 1;
                batch_cursor.insert((target, kind), at + 1);
                at
            } else {
                group.end_of_kind(kind)
            };
            group.items.insert(insert_at, item);
            if group.front.is_none() {
                group.front = group.items.first().cloned();
            }
        }
        self.cleanup();
    }

    /// Shows `item` in front of its group and makes that group active.
    pub fn show(&mut self, item: &Item) -> bool {
        let Some(id) = self.group_of(item) else { return false };
        if let Some(group) = find_group_mut(&mut self.root, id) {
            group.front = Some(item.clone());
        }
        self.set_active(id);
        true
    }

    /// Makes `id` the active group and moves it to the front of recent-use order.
    pub fn activate(&mut self, id: GroupId) -> bool {
        if self.group(id).is_none() {
            return false;
        }
        self.set_active(id);
        true
    }

    /// Whether dropping `item` onto `zone` of `target` would change the layout and still fit `sizes`.
    pub fn can_drop(&self, item: &Item, target: GroupId, zone: Zone, sizes: Sizes) -> bool {
        let mut probe = self.clone();
        probe.drop_item(item, target, zone) && probe.fits(sizes)
    }

    /// Drops `item` onto `zone` of `target`.
    ///
    /// - [`Zone::Center`]: moves `item` to the end of its kind in `target` and shows it.
    ///   Dropping an item onto its own group's center is a no-op and returns `false`.
    /// - Edge zones: splits `target` (adding a sibling when `target`'s parent shares the split
    ///   axis, else nesting a split), giving the new group and `target` half of `target`'s space
    ///   each. Dropping a group's only item onto its own edge is a no-op and returns `false`.
    pub fn drop_item(&mut self, item: &Item, target: GroupId, zone: Zone) -> bool {
        let Some(source) = self.group_of(item) else { return false };
        if self.group(target).is_none() {
            return false;
        }
        if source == target {
            if zone == Zone::Center {
                return false;
            }
            if self.group(source).is_none_or(|g| g.items.len() <= 1) {
                return false;
            }
        }

        match zone {
            Zone::Center => {
                if let Some(src) = find_group_mut(&mut self.root, source) {
                    src.remove_item(item);
                }
                if let Some(dst) = find_group_mut(&mut self.root, target) {
                    dst.insert_at_end_of_kind(item.clone());
                    dst.front = Some(item.clone());
                }
                self.set_active(target);
                self.cleanup();
                true
            }
            Zone::Left | Zone::Right | Zone::Top | Zone::Bottom => {
                let axis = match zone {
                    Zone::Left | Zone::Right => Axis::Row,
                    Zone::Top | Zone::Bottom => Axis::Column,
                    Zone::Center => unreachable!(),
                };
                let before = matches!(zone, Zone::Left | Zone::Top);
                if let Some(src) = find_group_mut(&mut self.root, source) {
                    src.remove_item(item);
                }
                let new_id = self.alloc_id();
                let new_group = Group { id: new_id, items: vec![item.clone()], front: Some(item.clone()) };
                let mut slot = Some(new_group);
                let inserted = split_target(&mut self.root, target, axis, before, &mut slot);
                debug_assert!(inserted && slot.is_none());
                self.recent.insert(0, new_id);
                self.active = new_id;
                self.cleanup();
                true
            }
        }
    }

    /// Moves `item` to `to`'s place when both have the same [`Kind`]. Works both within one group
    /// and across groups (showing `item` and activating `to`'s group when moving across groups).
    pub fn reorder(&mut self, item: &Item, to: &Item) -> bool {
        if item == to || item.kind() != to.kind() {
            return false;
        }
        let (Some(src), Some(dst)) = (self.group_of(item), self.group_of(to)) else {
            return false;
        };
        if src == dst {
            let Some(group) = find_group_mut(&mut self.root, src) else { return false };
            let (Some(from_idx), Some(to_idx)) = (
                group.items.iter().position(|it| it == item),
                group.items.iter().position(|it| it == to),
            ) else {
                return false;
            };
            let moved = group.items.remove(from_idx);
            group.items.insert(to_idx, moved);
            return true;
        }

        if let Some(group) = find_group_mut(&mut self.root, src) {
            group.remove_item(item);
        }
        if let Some(group) = find_group_mut(&mut self.root, dst) {
            let at = group.items.iter().position(|it| it == to).unwrap_or_else(|| group.end_of_kind(item.kind()));
            group.items.insert(at, item.clone());
            group.front = Some(item.clone());
        }
        self.set_active(dst);
        self.cleanup();
        true
    }

    /// Turns beside mode on or off.
    ///
    /// - `on = true`: moves all chats into a new right-most full-height group (preserving existing
    ///   document splits) and marks the chat and document homes. No-op if already in beside mode.
    /// - `on = false`: moves all chats into the most recently used group with documents (or the
    ///   only remaining group), clears homes, and preserves other splits. No-op if already off.
    pub fn set_beside(&mut self, on: bool, chat_share: f32) {
        if on {
            if self.is_beside() {
                return;
            }
            let prev_active_item = self.active_item().cloned();
            let preferred_chat_front = self
                .last_used(Kind::Chat)
                .and_then(|id| self.front_of(id).cloned())
                .filter(|item| item.kind() == Kind::Chat);

            let mut chats = Vec::new();
            visit_groups_mut(&mut self.root, &mut |group| {
                chats.extend(group.remove_where(|item| item.kind() == Kind::Chat));
            });

            // Collapse groups emptied by moving chats out before attaching the new chat column.
            self.homes.clear();
            self.cleanup();

            let doc_home = self
                .last_used(Kind::Doc)
                .or_else(|| self.mru_holding(Kind::Doc))
                .unwrap_or(self.active);

            let chat_home = self.alloc_id();
            let chat_front = preferred_chat_front.filter(|f| chats.contains(f)).or_else(|| chats.first().cloned());
            let chat_group = Group { id: chat_home, items: chats, front: chat_front };

            let share = clamp_share(chat_share);
            let old_root = std::mem::replace(&mut self.root, Node::Group(Group::empty(GroupId(0))));
            self.root = match old_root {
                Node::Split { axis: Axis::Row, mut children } => {
                    let scale = 1.0 - share;
                    for (weight, _) in &mut children {
                        *weight *= scale;
                    }
                    children.push((share, Node::Group(chat_group)));
                    Node::Split { axis: Axis::Row, children }
                }
                other => Node::Split {
                    axis: Axis::Row,
                    children: vec![(1.0 - share, other), (share, Node::Group(chat_group))],
                },
            };

            self.homes.insert(Kind::Doc, doc_home);
            self.homes.insert(Kind::Chat, chat_home);
            self.recent.push(chat_home);
            if let Some(ref item) = prev_active_item
                && let Some(id) = self.group_of(item)
            {
                if let Some(group) = find_group_mut(&mut self.root, id) {
                    group.front = Some(item.clone());
                }
                self.set_active(id);
            }
            self.cleanup();
        } else {
            if !self.is_beside() && self.homes.is_empty() {
                return;
            }
            let prev_active_item = self.active_item().cloned();
            self.homes.clear();

            let target = self
                .mru_holding(Kind::Doc)
                .or_else(|| self.mru_holding(Kind::Chat))
                .unwrap_or(self.active);

            let mut moved_chats = Vec::new();
            visit_groups_mut(&mut self.root, &mut |group| {
                if group.id != target {
                    moved_chats.extend(group.remove_where(|item| item.kind() == Kind::Chat));
                }
            });

            if let Some(dst) = find_group_mut(&mut self.root, target) {
                for chat in moved_chats {
                    dst.insert_at_end_of_kind(chat);
                }
            }

            if let Some(ref item) = prev_active_item
                && let Some(id) = self.group_of(item)
            {
                if let Some(group) = find_group_mut(&mut self.root, id) {
                    group.front = Some(item.clone());
                }
                self.set_active(id);
            }
            self.cleanup();
        }
    }

    /// Whether opening `item` onto `zone` of `target` (moving it if already open, or inserting it
    /// if new) is valid and fits `sizes`.
    pub fn can_open_at(&self, item: &Item, target: GroupId, zone: Zone, sizes: Sizes) -> bool {
        if self.group_of(item).is_some() {
            return self.can_drop(item, target, zone, sizes);
        }
        let mut probe = self.clone();
        probe.open_at(item, target, zone) && probe.fits(sizes)
    }

    /// Opens `item` onto `zone` of `target`: if already open, delegates to [`Self::drop_item`]
    /// (showing it if dropped on its own center); if new, inserts it into `target` (for
    /// [`Zone::Center`]) or splits `target` along an edge when `target` is non-empty.
    pub fn open_at(&mut self, item: &Item, target: GroupId, zone: Zone) -> bool {
        if let Some(source) = self.group_of(item) {
            if source == target && zone == Zone::Center {
                return self.show(item);
            }
            return self.drop_item(item, target, zone);
        }
        let Some(target_empty) = self.group(target).map(|g| g.items.is_empty()) else {
            return false;
        };
        match zone {
            Zone::Center => {
                if let Some(dst) = find_group_mut(&mut self.root, target) {
                    dst.insert_at_end_of_kind(item.clone());
                    dst.front = Some(item.clone());
                }
                self.set_active(target);
                self.cleanup();
                true
            }
            Zone::Left | Zone::Right | Zone::Top | Zone::Bottom => {
                if target_empty {
                    return false;
                }
                let axis = match zone {
                    Zone::Left | Zone::Right => Axis::Row,
                    Zone::Top | Zone::Bottom => Axis::Column,
                    Zone::Center => unreachable!(),
                };
                let before = matches!(zone, Zone::Left | Zone::Top);
                let new_id = self.alloc_id();
                let new_group = Group { id: new_id, items: vec![item.clone()], front: Some(item.clone()) };
                let mut slot = Some(new_group);
                let inserted = split_target(&mut self.root, target, axis, before, &mut slot);
                debug_assert!(inserted && slot.is_none());
                self.recent.insert(0, new_id);
                self.active = new_id;
                self.cleanup();
                true
            }
        }
    }

    /// Follows a conversation getting a new session key, keeping its exact group, tab position, and front.
    pub fn rename_chat(&mut self, old: &str, new: &str) {
        if old.is_empty() || new.is_empty() || old == new {
            return;
        }
        let old_item = Item::Chat(old.to_owned());
        let new_item = Item::Chat(new.to_owned());
        let already_has_new = self.group_of(&new_item).is_some();
        let mut changed = false;
        visit_groups_mut(&mut self.root, &mut |group| {
            if !group.items.contains(&old_item) {
                return;
            }
            changed = true;
            if already_has_new {
                group.remove_item(&old_item);
            } else {
                for item in &mut group.items {
                    if *item == old_item {
                        *item = new_item.clone();
                    }
                }
                if group.front.as_ref() == Some(&old_item) {
                    group.front = Some(new_item.clone());
                }
            }
        });
        if changed {
            self.cleanup();
        }
    }

    /// Computes both group rectangles and split dividers in a single traversal of `sizes`.
    pub fn geometry(&self, sizes: Sizes) -> (Vec<(GroupId, Rect)>, Vec<Divider>) {
        let mut rects = Vec::new();
        let mut dividers = Vec::new();
        self.layout_geometry(sizes, &mut rects, &mut dividers);
        (rects, dividers)
    }

    /// Information needed to drag `divider` in `split` under `sizes`.
    pub fn divider_drag_info(&self, split: &SplitPath, divider: usize, sizes: Sizes) -> Option<DragLimits> {
        let root_rect = Rect {
            x: 0.0,
            y: 0.0,
            width: if sizes.width.is_finite() { sizes.width.max(0.0) } else { 0.0 },
            height: if sizes.height.is_finite() { sizes.height.max(0.0) } else { 0.0 },
        };
        let min_w = if sizes.min_width.is_finite() { sizes.min_width.max(0.0) } else { 0.0 };
        let min_h = if sizes.min_height.is_finite() { sizes.min_height.max(0.0) } else { 0.0 };
        let gap = if sizes.gap.is_finite() { sizes.gap.max(0.0) } else { 0.0 };
        find_divider_drag_info(&self.root, root_rect, split.indices(), divider, min_w, min_h, gap)
    }

    /// Sets the two neighbouring children of `divider` from `limits` plus `delta_share`,
    /// keeping their combined weight constant and respecting minimums.
    pub fn resize_from(&mut self, split: &SplitPath, divider: usize, limits: DragLimits, delta_share: f32) -> bool {
        if !delta_share.is_finite() || !limits.start_left.is_finite() || !limits.start_right.is_finite() {
            return false;
        }
        let Some(children) = find_split_children_mut(&mut self.root, split.indices()) else {
            return false;
        };
        if divider + 1 >= children.len() {
            return false;
        }
        let cur_left = children[divider].0;
        let pair = cur_left + children[divider + 1].0;
        if (pair - (limits.start_left + limits.start_right)).abs() > WEIGHT_SUM_EPS {
            return false;
        }
        let target_delta = (limits.start_left + delta_share) - cur_left;
        self.resize(split, divider, target_delta, limits.min_left, limits.min_right)
    }

    /// Moves `divider` in `split` by `delta_share` (positive moves toward the second neighbour).
    /// Only the two neighbouring children change; their combined weight stays constant.
    pub fn resize(
        &mut self,
        split: &SplitPath,
        divider: usize,
        delta_share: f32,
        min_left: f32,
        min_right: f32,
    ) -> bool {
        if !delta_share.is_finite() {
            return false;
        }
        let Some(children) = find_split_children_mut(&mut self.root, split.indices()) else {
            return false;
        };
        if divider + 1 >= children.len() {
            return false;
        }
        let left = children[divider].0;
        let right = children[divider + 1].0;
        let pair = left + right;
        let floor = MIN_WEIGHT.min(pair * 0.25);
        let min_l = if min_left.is_finite() { min_left.max(floor) } else { floor };
        let min_r = if min_right.is_finite() { min_right.max(floor) } else { floor };
        let lo = if min_l + min_r <= pair { min_l } else { min_l.min(left).max(floor) };
        let hi = if min_l + min_r <= pair { pair - min_r } else { (pair - min_r).max(left).min(pair - floor) };
        let new_left = (left + delta_share).clamp(lo, hi);
        let new_right = pair - new_left;
        if (new_left - left).abs() < 1e-7 {
            return false;
        }
        children[divider].0 = new_left;
        children[divider + 1].0 = new_right;
        true
    }

    /// Gives every child of `split` an equal share.
    pub fn equalize(&mut self, split: &SplitPath) -> bool {
        let Some(children) = find_split_children_mut(&mut self.root, split.indices()) else {
            return false;
        };
        if children.len() < 2 {
            return false;
        }
        let share = 1.0 / children.len() as f32;
        for (weight, _) in children.iter_mut() {
            *weight = share;
        }
        normalize_weights(children);
        true
    }

    /// Minimum `(width, height)` required for the entire tree to fit without collapsing.
    pub fn min_size(&self, min_width: f32, min_height: f32, gap: f32) -> (f32, f32) {
        node_min_size(&self.root, min_width.max(0.0), min_height.max(0.0), gap.max(0.0))
    }

    /// Whether the entire tree fits inside `sizes`.
    pub fn fits(&self, sizes: Sizes) -> bool {
        if !sizes.width.is_finite() || !sizes.height.is_finite() {
            return false;
        }
        let (mw, mh) = self.min_size(sizes.min_width, sizes.min_height, sizes.gap);
        sizes.width >= mw && sizes.height >= mh
    }

    /// Computes each group's rectangle inside `sizes`, respecting per-group minimums whenever the
    /// whole tree fits.
    #[cfg(test)]
    pub fn rects(&self, sizes: Sizes) -> Vec<(GroupId, Rect)> {
        let mut rects = Vec::new();
        let mut dividers = Vec::new();
        self.layout_geometry(sizes, &mut rects, &mut dividers);
        rects
    }

    /// Computes every split divider's rectangle inside `sizes`.
    #[cfg(test)]
    pub fn dividers(&self, sizes: Sizes) -> Vec<Divider> {
        let mut rects = Vec::new();
        let mut dividers = Vec::new();
        self.layout_geometry(sizes, &mut rects, &mut dividers);
        dividers
    }

    fn layout_geometry(&self, sizes: Sizes, rects: &mut Vec<(GroupId, Rect)>, dividers: &mut Vec<Divider>) {
        let root_rect = Rect {
            x: 0.0,
            y: 0.0,
            width: if sizes.width.is_finite() { sizes.width.max(0.0) } else { 0.0 },
            height: if sizes.height.is_finite() { sizes.height.max(0.0) } else { 0.0 },
        };
        let min_w = if sizes.min_width.is_finite() { sizes.min_width.max(0.0) } else { 0.0 };
        let min_h = if sizes.min_height.is_finite() { sizes.min_height.max(0.0) } else { 0.0 };
        let gap = if sizes.gap.is_finite() { sizes.gap.max(0.0) } else { 0.0 };
        let mut path = Vec::new();
        collect_geometry(&self.root, root_rect, min_w, min_h, gap, &mut path, rects, dividers);
    }

    /// Drop zone at local coordinates `(x, y)` inside a pane of size `(width, height)`:
    /// the outer 25% (capped at 160 px) of the nearest edge, else [`Zone::Center`].
    pub fn zone_at(x: f32, y: f32, width: f32, height: f32) -> Zone {
        if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Zone::Center;
        }
        let x = x.clamp(0.0, width);
        let y = y.clamp(0.0, height);
        let band_x = (width * ZONE_FRACTION).min(MAX_ZONE_BAND);
        let band_y = (height * ZONE_FRACTION).min(MAX_ZONE_BAND);
        let candidates = [
            (Zone::Left, x, band_x),
            (Zone::Right, width - x, band_x),
            (Zone::Top, y, band_y),
            (Zone::Bottom, height - y, band_y),
        ];
        candidates
            .into_iter()
            .filter(|&(_, dist, band)| dist <= band)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(Zone::Center, |(zone, _, _)| zone)
    }

    /// Follows a file or folder rename on disk for open file documents whose path is `from` or
    /// below it (matching `Code::moved`), merging any duplicates that result.
    pub fn moved(&mut self, from: &str, to: &str) {
        if from.is_empty() || from == to {
            return;
        }
        let mut untouched: HashSet<Item> = HashSet::new();
        let mut any_match = false;
        for group in self.groups() {
            for item in &group.items {
                if matches!(item, Item::Doc(doc) if doc.is_file() && is_within(&doc.path, from)) {
                    any_match = true;
                } else {
                    untouched.insert(item.clone());
                }
            }
        }
        if !any_match {
            return;
        }

        let rewrite = |item: &mut Item| {
            if let Item::Doc(doc) = item
                && doc.is_file()
                && is_within(&doc.path, from)
            {
                doc.path = format!("{to}{}", &doc.path[from.len()..]);
            }
        };

        // Track which items already have an owner so duplicates collapse deterministically:
        // untouched targets keep their existing group; renamed items keep the first group.
        let mut seen = untouched;
        visit_groups_mut(&mut self.root, &mut |group| {
            // Track which slots were renamed so an untouched target in this same group isn't dropped.
            let was_renamed: Vec<bool> = group
                .items
                .iter()
                .map(|item| matches!(item, Item::Doc(doc) if doc.is_file() && is_within(&doc.path, from)))
                .collect();
            for item in &mut group.items {
                rewrite(item);
            }
            if let Some(front) = &mut group.front {
                rewrite(front);
            }
            let renamed_front = group.front.clone();
            let mut idx = 0;
            group.remove_where(|item| {
                let renamed = was_renamed[idx];
                idx += 1;
                if renamed { !seen.insert(item.clone()) } else { false }
            });
            if let Some(front) = renamed_front
                && group.items.contains(&front)
            {
                group.front = Some(front);
            }
        });
        self.cleanup();
    }

    /// Serializes the layout to camelCase JSON. Diff and commit documents are omitted.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("root".into(), node_to_json(&self.root));
        out.insert("active".into(), json!(self.active.raw()));
        out.insert("recent".into(), json!(self.recent.iter().map(|id| id.raw()).collect::<Vec<_>>()));
        if !self.homes.is_empty() {
            let mut homes = Map::new();
            for (&kind, &id) in &self.homes {
                homes.insert(kind.id().into(), json!(id.raw()));
            }
            out.insert("homes".into(), Value::Object(homes));
        }
        Value::Object(out)
    }

    /// Parses a layout from JSON, tolerating missing/unknown/malformed fields, duplicate items,
    /// invalid weights, and excessive depth/size. Returns `None` if `value` is not a layout object
    /// with a parseable `root`; every `Some` layout satisfies [`Layout::check`].
    pub fn from_json(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let root_val = obj.get("root")?;
        if !root_val.is_object() {
            return None;
        }
        let mut parser = JsonParser::default();
        let root = parser.parse_node(root_val, 0)?;

        let active = obj
            .get("active")
            .and_then(Value::as_u64)
            .and_then(|raw| parser.id_map.get(&raw).copied())
            .unwrap_or_else(|| first_group_id(&root));

        let mut recent = Vec::new();
        if let Some(list) = obj.get("recent").and_then(Value::as_array) {
            for entry in list {
                if let Some(id) = entry.as_u64().and_then(|raw| parser.id_map.get(&raw).copied())
                    && !recent.contains(&id)
                {
                    recent.push(id);
                }
            }
        }

        let mut homes = BTreeMap::new();
        if let Some(map) = obj.get("homes").and_then(Value::as_object) {
            for (k, v) in map {
                if let (Some(kind), Some(raw)) = (Kind::from_id(k), v.as_u64())
                    && let Some(&id) = parser.id_map.get(&raw)
                {
                    homes.insert(kind, id);
                }
            }
        }

        let mut layout = Self { root, active, recent, homes, next_id: parser.next_id };
        layout.cleanup();
        Some(layout)
    }

    fn alloc_id(&mut self) -> GroupId {
        let id = GroupId(self.next_id);
        self.next_id += 1;
        id
    }

    fn set_active(&mut self, id: GroupId) {
        self.active = id;
        self.recent.retain(|&existing| existing != id);
        self.recent.insert(0, id);
    }

    fn mru_holding(&self, kind: Kind) -> Option<GroupId> {
        self.recent.iter().copied().find(|&id| self.group(id).is_some_and(|g| g.has_kind(kind)))
    }

    /// Restores every layout invariant after any mutation.
    fn cleanup(&mut self) {
        normalize_node(&mut self.root);
        visit_groups_mut(&mut self.root, &mut |group| {
            group.items.sort_by_key(Item::kind);
            if group.items.is_empty() {
                group.front = None;
            } else if group.front.as_ref().is_none_or(|front| !group.items.contains(front)) {
                group.front = group.items.first().cloned();
            }
        });

        self.sync_recent_and_active();
        self.prune_homes();

        loop {
            if matches!(self.root, Node::Group(_)) {
                break;
            }

            // If a home is empty and another group holds its kind, transfer the home so the empty
            // group can be removed.
            let mut transferred = false;
            let home_entries: Vec<(Kind, GroupId)> = self.homes.iter().map(|(&k, &id)| (k, id)).collect();
            for (kind, home_id) in home_entries {
                if self.group(home_id).is_some_and(|g| g.items.is_empty()) {
                    let replacement = self
                        .recent
                        .iter()
                        .copied()
                        .find(|&id| id != home_id && !self.is_home(id) && self.group(id).is_some_and(|g| g.has_kind(kind)))
                        .or_else(|| {
                            self.recent
                                .iter()
                                .copied()
                                .find(|&id| id != home_id && self.group(id).is_some_and(|g| g.has_kind(kind)))
                        });
                    if let Some(new_home) = replacement {
                        self.homes.insert(kind, new_home);
                        self.resolve_home_collisions();
                        transferred = true;
                        break;
                    }
                }
            }
            if transferred {
                continue;
            }

            let empty_non_home = self
                .groups()
                .into_iter()
                .find(|g| g.items.is_empty() && !self.is_home(g.id))
                .map(|g| g.id);
            let Some(doomed) = empty_non_home else { break };
            let remaining = remove_group(&mut self.root, doomed);
            debug_assert!(remaining);
            normalize_node(&mut self.root);
            self.sync_recent_and_active();
            self.prune_homes();
        }

        self.sync_recent_and_active();
        self.prune_homes();
    }

    fn prune_homes(&mut self) {
        let existing: HashSet<GroupId> = self.groups().into_iter().map(|g| g.id).collect();
        self.homes.retain(|_, id| existing.contains(id));
        self.resolve_home_collisions();
    }

    fn resolve_home_collisions(&mut self) {
        if let (Some(c), Some(d)) = (self.homes.get(&Kind::Chat), self.homes.get(&Kind::Doc))
            && c == d
        {
            self.homes.remove(&Kind::Chat);
            self.homes.remove(&Kind::Doc);
        }
    }

    fn sync_recent_and_active(&mut self) {
        let visual: Vec<GroupId> = self.groups().into_iter().map(|g| g.id).collect();
        let existing: HashSet<GroupId> = visual.iter().copied().collect();
        let mut next_recent = Vec::with_capacity(visual.len());
        for &id in &self.recent {
            if existing.contains(&id) && !next_recent.contains(&id) {
                next_recent.push(id);
            }
        }
        for id in visual {
            if !next_recent.contains(&id) {
                next_recent.push(id);
            }
        }
        self.recent = next_recent;
        if !existing.contains(&self.active) {
            self.active = self.recent[0];
        } else {
            self.set_active(self.active);
        }
    }
}

fn clamp_share(share: f32) -> f32 {
    if share.is_finite() { share.clamp(MIN_SHARE, 1.0 - MIN_SHARE) } else { DEFAULT_CHAT_SHARE }
}

fn round4(value: f32) -> f64 {
    ((f64::from(value) * 10_000.0).round() / 10_000.0).max(0.0001)
}

#[cfg(test)]
fn check_node(
    node: &Node,
    parent_axis: Option<Axis>,
    next_id: u64,
    group_ids: &mut Vec<GroupId>,
    seen_groups: &mut HashSet<GroupId>,
    seen_items: &mut HashSet<Item>,
) -> Result<(), String> {
    match node {
        Node::Group(group) => {
            if group.id.raw() == 0 || group.id.raw() >= next_id {
                return Err(format!("group id {} out of range 1..{next_id}", group.id));
            }
            if !seen_groups.insert(group.id) {
                return Err(format!("duplicate group id {}", group.id));
            }
            group_ids.push(group.id);
            for pair in group.items.windows(2) {
                if pair[0].kind() > pair[1].kind() {
                    return Err(format!("group {} items out of kind order", group.id));
                }
            }
            for item in &group.items {
                if !seen_items.insert(item.clone()) {
                    return Err(format!("duplicate item {item:?}"));
                }
            }
            match (&group.front, group.items.is_empty()) {
                (None, true) => {}
                (Some(front), false) if group.items.contains(front) => {}
                (None, false) => return Err(format!("non-empty group {} has no front", group.id)),
                (Some(_), true) => return Err(format!("empty group {} has a front", group.id)),
                (Some(front), false) => return Err(format!("group {} front {front:?} not in items", group.id)),
            }
            Ok(())
        }
        Node::Split { axis, children } => {
            if parent_axis == Some(*axis) {
                return Err(format!("nested split of same axis {axis:?}"));
            }
            if children.len() < 2 {
                return Err(format!("split has {} children (< 2)", children.len()));
            }
            let mut sum = 0.0_f64;
            for (weight, child) in children {
                if !weight.is_finite() || *weight <= 0.0 {
                    return Err(format!("invalid weight {weight}"));
                }
                sum += f64::from(*weight);
                check_node(child, Some(*axis), next_id, group_ids, seen_groups, seen_items)?;
            }
            if (sum - 1.0).abs() > f64::from(WEIGHT_SUM_EPS) {
                return Err(format!("split weights sum to {sum}, expected 1.0"));
            }
            Ok(())
        }
    }
}

fn find_group(node: &Node, id: GroupId) -> Option<&Group> {
    match node {
        Node::Group(g) => (g.id == id).then_some(g),
        Node::Split { children, .. } => children.iter().find_map(|(_, child)| find_group(child, id)),
    }
}

fn find_group_mut(node: &mut Node, id: GroupId) -> Option<&mut Group> {
    match node {
        Node::Group(g) => (g.id == id).then_some(g),
        Node::Split { children, .. } => children.iter_mut().find_map(|(_, child)| find_group_mut(child, id)),
    }
}

fn first_group_id(node: &Node) -> GroupId {
    match node {
        Node::Group(g) => g.id,
        Node::Split { children, .. } => first_group_id(&children[0].1),
    }
}

fn collect_groups<'a>(node: &'a Node, out: &mut Vec<&'a Group>) {
    match node {
        Node::Group(g) => out.push(g),
        Node::Split { children, .. } => {
            for (_, child) in children {
                collect_groups(child, out);
            }
        }
    }
}

fn visit_groups_mut(node: &mut Node, f: &mut impl FnMut(&mut Group)) {
    match node {
        Node::Group(g) => f(g),
        Node::Split { children, .. } => {
            for (_, child) in children {
                visit_groups_mut(child, f);
            }
        }
    }
}

fn find_split_children_mut<'a>(node: &'a mut Node, path: &[usize]) -> Option<&'a mut Vec<(f32, Node)>> {
    match (node, path) {
        (Node::Split { children, .. }, []) => Some(children),
        (Node::Split { children, .. }, [idx, rest @ ..]) => {
            find_split_children_mut(&mut children.get_mut(*idx)?.1, rest)
        }
        (Node::Group(_), _) => None,
    }
}

fn find_divider_drag_info(
    node: &Node,
    rect: Rect,
    path: &[usize],
    divider: usize,
    min_w: f32,
    min_h: f32,
    gap: f32,
) -> Option<DragLimits> {
    let Node::Split { axis, children } = node else { return None };
    let total_gap = gap * children.len().saturating_sub(1) as f32;
    let weights: Vec<f32> = children.iter().map(|(w, _)| *w).collect();
    let mins: Vec<f32> = children
        .iter()
        .map(|(_, child)| {
            let (cw, ch) = node_min_size(child, min_w, min_h, gap);
            match axis {
                Axis::Row => cw,
                Axis::Column => ch,
            }
        })
        .collect();
    let avail = match axis {
        Axis::Row => (rect.width - total_gap).max(0.0),
        Axis::Column => (rect.height - total_gap).max(0.0),
    };
    let spans = distribute(avail, &weights, &mins);
    if let Some((&idx, rest)) = path.split_first() {
        let (_, child) = children.get(idx)?;
        let span = *spans.get(idx)?;
        let offset: f32 = spans[..idx].iter().sum::<f32>() + gap * idx as f32;
        let child_rect = match axis {
            Axis::Row => Rect { x: rect.x + offset, y: rect.y, width: span, height: rect.height },
            Axis::Column => Rect { x: rect.x, y: rect.y + offset, width: rect.width, height: span },
        };
        return find_divider_drag_info(child, child_rect, rest, divider, min_w, min_h, gap);
    }
    if divider + 1 >= children.len() || avail <= 0.0 {
        return None;
    }
    let start_left = weights[divider];
    let start_right = weights[divider + 1];
    let pair_weight = start_left + start_right;
    let pair_span = spans[divider] + spans[divider + 1];
    if pair_weight <= 0.0 || pair_span <= 0.0 {
        return None;
    }
    let px_per_weight = pair_span / pair_weight;
    let min_left = mins[divider] / px_per_weight;
    let min_right = mins[divider + 1] / px_per_weight;
    Some(DragLimits { px_per_weight, start_left, start_right, min_left, min_right })
}

/// Inserts `new_group` next to `target` along `axis`: as a sibling if `target`'s parent has the
/// same axis, else by replacing `target` with a nested 50/50 split.
fn split_target(node: &mut Node, target: GroupId, axis: Axis, before: bool, new_group: &mut Option<Group>) -> bool {
    match node {
        Node::Group(g) if g.id == target => {
            let old = std::mem::replace(node, Node::Group(Group::empty(GroupId(0))));
            let new_node = Node::Group(new_group.take().expect("new_group present"));
            let children = if before { vec![(0.5, new_node), (0.5, old)] } else { vec![(0.5, old), (0.5, new_node)] };
            *node = Node::Split { axis, children };
            true
        }
        Node::Group(_) => false,
        Node::Split { axis: split_axis, children } => {
            if *split_axis == axis
                && let Some(idx) = children.iter().position(|(_, c)| matches!(c, Node::Group(g) if g.id == target))
            {
                let half = children[idx].0 * 0.5;
                children[idx].0 = half;
                let at = if before { idx } else { idx + 1 };
                let group = new_group.take().expect("new_group present");
                children.insert(at, (half, Node::Group(group)));
                return true;
            }
            for (_, child) in children {
                if split_target(child, target, axis, before, new_group) {
                    return true;
                }
            }
            false
        }
    }
}

/// Removes `target` from `node`. Returns `false` only if `node` itself was `target` (should never
/// be called on a single-group root).
fn remove_group(node: &mut Node, target: GroupId) -> bool {
    match node {
        Node::Group(g) => g.id != target,
        Node::Split { children, .. } => {
            let mut i = 0;
            while i < children.len() {
                if !remove_group(&mut children[i].1, target) {
                    children.remove(i);
                } else {
                    i += 1;
                }
            }
            if children.is_empty() {
                return false;
            }
            if children.len() == 1 {
                let (_, only) = children.pop().unwrap();
                *node = only;
            } else {
                normalize_weights(children);
            }
            true
        }
    }
}

/// Flattens same-axis nested splits, collapses single-child splits, and normalizes all weights.
fn normalize_node(node: &mut Node) {
    let Node::Split { axis, children } = node else { return };
    let my_axis = *axis;
    for (_, child) in children.iter_mut() {
        normalize_node(child);
    }
    normalize_weights(children);

    let mut flat = Vec::with_capacity(children.len());
    for (weight, child) in std::mem::take(children) {
        match child {
            Node::Split { axis: child_axis, children: sub } if child_axis == my_axis => {
                for (sub_w, sub_node) in sub {
                    flat.push((weight * sub_w, sub_node));
                }
            }
            other => flat.push((weight, other)),
        }
    }
    *children = flat;
    if children.len() == 1 {
        let (_, only) = children.pop().unwrap();
        *node = only;
    } else {
        normalize_weights(children);
    }
}

fn normalize_weights(children: &mut [(f32, Node)]) {
    if children.is_empty() {
        return;
    }
    let mut sanitized: Vec<f64> = children
        .iter()
        .map(|(w, _)| if w.is_finite() && *w > 0.0 { f64::from(*w) } else { 1.0 })
        .collect();
    let sum: f64 = sanitized.iter().sum();
    if sum <= 0.0 || !sum.is_finite() {
        let equal = 1.0 / children.len() as f64;
        sanitized.fill(equal);
    } else {
        for w in &mut sanitized {
            *w /= sum;
        }
    }
    // Guarantee every weight survives f32 conversion strictly > 0.
    let floor = f64::from(MIN_WEIGHT).min(0.5 / children.len() as f64);
    let mut floored = false;
    for w in &mut sanitized {
        if *w < floor {
            *w = floor;
            floored = true;
        }
    }
    if floored {
        let sum2: f64 = sanitized.iter().sum();
        for w in &mut sanitized {
            *w /= sum2;
        }
    }
    for ((dst, _), src) in children.iter_mut().zip(sanitized) {
        *dst = src as f32;
    }
}

fn node_min_size(node: &Node, min_w: f32, min_h: f32, gap: f32) -> (f32, f32) {
    match node {
        Node::Group(_) => (min_w, min_h),
        Node::Split { axis, children } => {
            let gaps = gap * children.len().saturating_sub(1) as f32;
            match axis {
                Axis::Row => {
                    let mut w = gaps;
                    let mut h = 0.0_f32;
                    for (_, child) in children {
                        let (cw, ch) = node_min_size(child, min_w, min_h, gap);
                        w += cw;
                        h = h.max(ch);
                    }
                    (w, h)
                }
                Axis::Column => {
                    let mut w = 0.0_f32;
                    let mut h = gaps;
                    for (_, child) in children {
                        let (cw, ch) = node_min_size(child, min_w, min_h, gap);
                        w = w.max(cw);
                        h += ch;
                    }
                    (w, h)
                }
            }
        }
    }
}

/// Allocates `available` space among weighted children, giving each at least `mins[i]` whenever
/// `sum(mins) <= available` and taking the difference proportionally from unconstrained siblings.
/// Always terminates in at most `weights.len()` steps and sums to `available`.
fn distribute(available: f32, weights: &[f32], mins: &[f32]) -> Vec<f32> {
    let n = weights.len();
    debug_assert_eq!(n, mins.len());
    if n == 0 {
        return Vec::new();
    }
    if available <= 0.0 || !available.is_finite() {
        return vec![0.0; n];
    }

    let min_sum: f64 = mins.iter().map(|&m| f64::from(m.max(0.0))).sum();
    let avail = f64::from(available);
    if min_sum >= avail {
        let mut out = if min_sum > 0.0 {
            mins.iter().map(|&m| (avail * f64::from(m.max(0.0)) / min_sum) as f32).collect::<Vec<_>>()
        } else {
            let w_sum: f64 = weights.iter().map(|&w| f64::from(w)).sum();
            weights.iter().map(|&w| (avail * f64::from(w) / w_sum) as f32).collect::<Vec<_>>()
        };
        adjust_sum(&mut out, available, &vec![false; n]);
        return out;
    }

    let mut locked = vec![false; n];
    let mut out = vec![0.0_f32; n];
    let mut remaining = avail;

    for _ in 0..n {
        let w_free: f64 = weights.iter().enumerate().filter(|&(i, _)| !locked[i]).map(|(_, &w)| f64::from(w)).sum();
        if w_free <= 0.0 {
            break;
        }
        let mut violated = Vec::new();
        for i in 0..n {
            if !locked[i] {
                let share = remaining * (f64::from(weights[i]) / w_free);
                if share < f64::from(mins[i]) {
                    violated.push(i);
                }
            }
        }
        if violated.is_empty() {
            for i in 0..n {
                if !locked[i] {
                    out[i] = (remaining * (f64::from(weights[i]) / w_free)) as f32;
                }
            }
            break;
        }
        for i in violated {
            let m = mins[i].max(0.0);
            out[i] = m;
            locked[i] = true;
            remaining = (remaining - f64::from(m)).max(0.0);
        }
    }

    adjust_sum(&mut out, available, &locked);
    out
}

fn adjust_sum(out: &mut [f32], available: f32, locked: &[bool]) {
    if out.is_empty() {
        return;
    }
    let sum: f32 = out.iter().sum();
    let diff = available - sum;
    if diff == 0.0 {
        return;
    }
    // Absorb floating-point rounding in the largest unlocked entry (or overall largest if all locked).
    let target = (0..out.len())
        .filter(|&i| !locked[i])
        .max_by(|&a, &b| out[a].total_cmp(&out[b]))
        .or_else(|| (0..out.len()).max_by(|&a, &b| out[a].total_cmp(&out[b])));
    if let Some(idx) = target {
        out[idx] = (out[idx] + diff).max(0.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_geometry(
    node: &Node,
    rect: Rect,
    min_w: f32,
    min_h: f32,
    gap: f32,
    path: &mut Vec<usize>,
    rects: &mut Vec<(GroupId, Rect)>,
    dividers: &mut Vec<Divider>,
) {
    match node {
        Node::Group(g) => rects.push((g.id, rect)),
        Node::Split { axis, children } => {
            let total_gap = gap * children.len().saturating_sub(1) as f32;
            let weights: Vec<f32> = children.iter().map(|(w, _)| *w).collect();
            let mins: Vec<f32> = children
                .iter()
                .map(|(_, child)| {
                    let (cw, ch) = node_min_size(child, min_w, min_h, gap);
                    match axis {
                        Axis::Row => cw,
                        Axis::Column => ch,
                    }
                })
                .collect();
            let avail = match axis {
                Axis::Row => (rect.width - total_gap).max(0.0),
                Axis::Column => (rect.height - total_gap).max(0.0),
            };
            let spans = distribute(avail, &weights, &mins);
            let split_path = SplitPath(path.clone());
            let mut cursor = match axis {
                Axis::Row => rect.x,
                Axis::Column => rect.y,
            };

            for (i, ((_, child), span)) in children.iter().zip(spans).enumerate() {
                let child_rect = match axis {
                    Axis::Row => Rect { x: cursor, y: rect.y, width: span, height: rect.height },
                    Axis::Column => Rect { x: rect.x, y: cursor, width: rect.width, height: span },
                };
                path.push(i);
                collect_geometry(child, child_rect, min_w, min_h, gap, path, rects, dividers);
                path.pop();

                cursor += span;
                if i + 1 < children.len() {
                    let div_rect = match axis {
                        Axis::Row => Rect { x: cursor, y: rect.y, width: gap, height: rect.height },
                        Axis::Column => Rect { x: rect.x, y: cursor, width: rect.width, height: gap },
                    };
                    dividers.push(Divider { split: split_path.clone(), index: i, axis: *axis, rect: div_rect });
                    cursor += gap;
                }
            }
        }
    }
}

fn node_to_json(node: &Node) -> Value {
    match node {
        Node::Group(group) => {
            let mut out = Map::new();
            out.insert("id".into(), json!(group.id.raw()));
            let items: Vec<Value> = group.items.iter().filter_map(Item::to_json).collect();
            out.insert("items".into(), Value::Array(items));
            if let Some(front) = group.front.as_ref().and_then(Item::to_json) {
                out.insert("front".into(), front);
            }
            Value::Object(out)
        }
        Node::Split { axis, children } => {
            let encoded: Vec<Value> = children
                .iter()
                .map(|(w, child)| json!({ "weight": round4(*w), "node": node_to_json(child) }))
                .collect();
            json!({ "axis": axis.id(), "children": encoded })
        }
    }
}

struct JsonParser {
    next_id: u64,
    groups: usize,
    id_map: HashMap<u64, GroupId>,
    used_ids: HashSet<u64>,
    seen_items: HashSet<Item>,
}

impl Default for JsonParser {
    fn default() -> Self {
        Self {
            next_id: 1,
            groups: 0,
            id_map: HashMap::new(),
            used_ids: HashSet::new(),
            seen_items: HashSet::new(),
        }
    }
}

impl JsonParser {
    fn alloc_group_id(&mut self, saved: Option<u64>) -> GroupId {
        if let Some(raw) = saved.filter(|&n| n > 0 && n < u64::MAX && self.used_ids.insert(n)) {
            self.next_id = self.next_id.max(raw + 1);
            let id = GroupId(raw);
            self.id_map.entry(raw).or_insert(id);
            return id;
        }
        while !self.used_ids.insert(self.next_id) {
            self.next_id += 1;
        }
        let id = GroupId(self.next_id);
        self.next_id += 1;
        if let Some(raw) = saved {
            self.id_map.entry(raw).or_insert(id);
        }
        id
    }

    fn parse_node(&mut self, value: &Value, depth: usize) -> Option<Node> {
        let obj = value.as_object()?;
        let is_split = obj.get("axis").and_then(Value::as_str).and_then(Axis::from_id).is_some()
            && obj.get("children").and_then(Value::as_array).is_some();

        if is_split && depth < MAX_JSON_DEPTH {
            let axis = Axis::from_id(obj.get("axis")?.as_str()?)?;
            let raw_children = obj.get("children")?.as_array()?;
            let mut children = Vec::new();
            for entry in raw_children {
                if self.groups >= MAX_JSON_GROUPS {
                    break;
                }
                let Some(entry_obj) = entry.as_object() else { continue };
                let Some(child_val) = entry_obj.get("node") else { continue };
                let raw_weight = entry_obj
                    .get("weight")
                    .and_then(Value::as_f64)
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .map_or(1.0, |w| w.clamp(1e-4, 1e6) as f32);
                if let Some(child_node) = self.parse_node(child_val, depth + 1) {
                    children.push((raw_weight, child_node));
                }
            }
            return match children.len() {
                0 => None,
                1 => Some(children.pop().unwrap().1),
                _ => {
                    normalize_weights(&mut children);
                    Some(Node::Split { axis, children })
                }
            };
        }

        if self.groups >= MAX_JSON_GROUPS {
            return None;
        }
        self.groups += 1;

        // Either a leaf group or a split capped at MAX_JSON_DEPTH (flattened into one leaf group).
        let id = self.alloc_group_id(obj.get("id").and_then(Value::as_u64));
        let mut items = Vec::new();
        let mut front = None;
        self.collect_leaf_items(value, &mut items, &mut front);
        items.sort_by_key(Item::kind);
        let front = front.filter(|f| items.contains(f)).or_else(|| items.first().cloned());
        Some(Node::Group(Group { id, items, front }))
    }

    fn collect_leaf_items(&mut self, value: &Value, items: &mut Vec<Item>, front: &mut Option<Item>) {
        let Some(obj) = value.as_object() else { return };
        if let Some(raw_children) = obj.get("children").and_then(Value::as_array) {
            for entry in raw_children {
                if let Some(child) = entry.as_object().and_then(|o| o.get("node")) {
                    self.collect_leaf_items(child, items, front);
                }
            }
            return;
        }
        if let Some(raw_items) = obj.get("items").and_then(Value::as_array) {
            for entry in raw_items {
                if let Some(item) = Item::from_json(entry)
                    && self.seen_items.insert(item.clone())
                {
                    items.push(item);
                }
            }
        }
        if front.is_none()
            && let Some(parsed) = obj.get("front").and_then(Item::from_json)
            && items.contains(&parsed)
        {
            *front = Some(parsed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(k: &str) -> Item {
        Item::chat(k)
    }

    fn file(p: &str) -> Item {
        Item::doc(Doc::file(p))
    }

    fn diff(p: &str) -> Item {
        Item::doc(Doc::diff(p, false))
    }

    fn default_sizes(width: f32, height: f32) -> Sizes {
        Sizes::new(width, height, 240.0, 180.0, 8.0)
    }

    #[test]
    fn constructors_and_beside_share_clamping() {
        let single = Layout::single();
        single.check().unwrap();
        assert!(!single.is_beside());
        assert_eq!(single.groups().len(), 1);
        assert!(single.active_item().is_none());

        for share in [-1.0, 0.0, 0.4, 1.0, 2.0, f32::NAN, f32::INFINITY] {
            let beside = Layout::beside(share);
            beside.check().unwrap();
            assert!(beside.is_beside(), "share {share}");
            assert_eq!(beside.groups().len(), 2);
            assert!(beside.home(Kind::Doc).is_some());
            assert!(beside.home(Kind::Chat).is_some());
            assert_ne!(beside.home(Kind::Doc), beside.home(Kind::Chat));
        }
    }

    #[test]
    fn sync_placement_ordering_and_close_neighbours() {
        let mut layout = Layout::single();
        layout.sync(&["c1".into(), "c2".into()], &[Doc::file("a.rs"), Doc::file("b.rs")]);
        layout.check().unwrap();

        let g = layout.active();
        assert_eq!(layout.group(g).unwrap().items, vec![chat("c1"), chat("c2"), file("a.rs"), file("b.rs")]);
        assert_eq!(layout.front_of(g), Some(&chat("c1")));

        // New chat goes after front (c1) because front is a chat; new doc goes at end of docs.
        layout.sync(&["c1".into(), "c2".into(), "c3".into()], &[Doc::file("a.rs"), Doc::file("b.rs"), Doc::file("c.rs")]);
        layout.check().unwrap();
        assert_eq!(
            layout.group(g).unwrap().items,
            vec![chat("c1"), chat("c3"), chat("c2"), file("a.rs"), file("b.rs"), file("c.rs")]
        );

        // Closing front moves to next neighbour; closing last moves to previous.
        assert!(layout.show(&file("b.rs")));
        layout.sync(&["c1".into(), "c3".into(), "c2".into()], &[Doc::file("a.rs"), Doc::file("c.rs")]);
        layout.check().unwrap();
        assert_eq!(layout.front_of(g), Some(&file("c.rs")));

        layout.sync(&["c1".into(), "c3".into(), "c2".into()], &[Doc::file("a.rs")]);
        layout.check().unwrap();
        assert_eq!(layout.front_of(g), Some(&file("a.rs")));
    }

    #[test]
    fn beside_flow_split_right_split_below_and_close_until_single() {
        let mut layout = Layout::beside(0.4);
        layout.sync(&["chat1".into()], &[Doc::file("file1"), Doc::file("file2")]);
        layout.check().unwrap();

        let docs_id = layout.home(Kind::Doc).unwrap();
        let chats_id = layout.home(Kind::Chat).unwrap();
        assert_eq!(layout.group_of(&file("file1")), Some(docs_id));
        assert_eq!(layout.group_of(&file("file2")), Some(docs_id));
        assert_eq!(layout.group_of(&chat("chat1")), Some(chats_id));

        // Drop file2 on the right edge of docs -> three columns under one Row.
        assert!(layout.drop_item(&file("file2"), docs_id, Zone::Right));
        layout.check().unwrap();
        match layout.root() {
            Node::Split { axis: Axis::Row, children } => {
                assert_eq!(children.len(), 3);
                assert!((children[0].0 - 0.3).abs() < 1e-4);
                assert!((children[1].0 - 0.3).abs() < 1e-4);
                assert!((children[2].0 - 0.4).abs() < 1e-4);
                assert!(matches!(&children[0].1, Node::Group(g) if g.items == vec![file("file1")]));
                assert!(matches!(&children[1].1, Node::Group(g) if g.items == vec![file("file2")]));
                assert!(matches!(&children[2].1, Node::Group(g) if g.items == vec![chat("chat1")]));
            }
            other => panic!("expected one Row of 3 columns, got {other:?}"),
        }

        // Open chat2 and drop it below chat1 -> nested Column inside right column.
        layout.sync(&["chat1".into(), "chat2".into()], &[Doc::file("file1"), Doc::file("file2")]);
        layout.check().unwrap();
        assert_eq!(layout.group_of(&chat("chat2")), Some(chats_id));
        assert!(layout.drop_item(&chat("chat2"), chats_id, Zone::Bottom));
        layout.check().unwrap();
        match layout.root() {
            Node::Split { axis: Axis::Row, children } => {
                assert_eq!(children.len(), 3);
                assert!(matches!(
                    &children[2].1,
                    Node::Split { axis: Axis::Column, children: col } if col.len() == 2
                ));
            }
            other => panic!("expected Row with nested Column, got {other:?}"),
        }

        // all_items returns chats first, then docs, each in visual order.
        let all: Vec<Item> = layout.all_items().into_iter().cloned().collect();
        assert_eq!(all, vec![chat("chat1"), chat("chat2"), file("file1"), file("file2")]);

        // Close file1 (in docs home): docs home transfers to file2's group, old home vanishes.
        layout.sync(&["chat1".into(), "chat2".into()], &[Doc::file("file2")]);
        layout.check().unwrap();
        assert_eq!(layout.groups().len(), 3);
        assert_eq!(layout.home(Kind::Doc), layout.group_of(&file("file2")));

        // Close chat2 (not a home): its group vanishes and chat1 takes full height.
        layout.sync(&["chat1".into()], &[Doc::file("file2")]);
        layout.check().unwrap();
        assert_eq!(layout.groups().len(), 2);
        assert!(layout.is_beside());

        // Turn beside off and close remaining items until single empty group.
        layout.set_beside(false, 0.4);
        layout.check().unwrap();
        assert!(!layout.is_beside());
        assert_eq!(layout.groups().len(), 1);
        layout.sync(&[], &[]);
        layout.check().unwrap();
        assert_eq!(layout.groups().len(), 1);
        assert!(layout.groups()[0].items.is_empty());
    }

    #[test]
    fn drop_noop_cases_and_can_drop_fit_checks() {
        let mut layout = Layout::single();
        layout.sync(&["c1".into()], &[]);
        let g1 = layout.active();
        let big = default_sizes(1200.0, 800.0);

        // Only item on its own edge or center changes nothing.
        for zone in [Zone::Left, Zone::Right, Zone::Top, Zone::Bottom, Zone::Center] {
            assert!(!layout.can_drop(&chat("c1"), g1, zone, big), "{zone:?}");
            assert!(!layout.drop_item(&chat("c1"), g1, zone), "{zone:?}");
            layout.check().unwrap();
        }

        // With two items, edge split works; own center is still a no-op.
        layout.sync(&["c1".into(), "c2".into()], &[Doc::file("a.rs")]);
        assert!(!layout.can_drop(&chat("c1"), g1, Zone::Center, big));
        assert!(layout.can_drop(&chat("c1"), g1, Zone::Right, big));

        // Too narrow for 2 columns -> horizontal split disallowed, vertical split still allowed.
        let narrow = Sizes::new(400.0, 500.0, 240.0, 180.0, 8.0);
        assert!(!layout.can_drop(&chat("c1"), g1, Zone::Right, narrow));
        assert!(layout.can_drop(&chat("c1"), g1, Zone::Bottom, narrow));

        // Split into 2 columns; moving the ONLY item of g2 onto g1's right edge keeps 2 columns,
        // so it still fits a 2-column viewport even though 3 columns would not!
        assert!(layout.drop_item(&file("a.rs"), g1, Zone::Right));
        layout.check().unwrap();
        let two_col = Sizes::new(500.0, 400.0, 240.0, 180.0, 8.0);
        assert!(layout.fits(two_col));
        assert!(layout.can_drop(&file("a.rs"), g1, Zone::Left, two_col));
        assert!(!layout.can_drop(&chat("c1"), g1, Zone::Left, two_col));
    }

    #[test]
    fn drop_center_merges_and_emptied_source_gives_weight_proportionally() {
        let mut layout = Layout::single();
        layout.sync(&[], &[Doc::file("a.rs"), Doc::file("b.rs"), Doc::file("c.rs")]);
        let g1 = layout.active();
        assert!(layout.drop_item(&file("b.rs"), g1, Zone::Right));
        let g2 = layout.group_of(&file("b.rs")).unwrap();
        assert!(layout.drop_item(&file("c.rs"), g2, Zone::Right));
        layout.check().unwrap();
        // Row [(0.5, a), (0.25, b), (0.25, c)]. Move b to c's center -> b's group vanishes,
        // a and c keep 2:1 proportion -> (2/3, 1/3).
        let g3 = layout.group_of(&file("c.rs")).unwrap();
        assert!(layout.drop_item(&file("b.rs"), g3, Zone::Center));
        layout.check().unwrap();
        match layout.root() {
            Node::Split { axis: Axis::Row, children } => {
                assert_eq!(children.len(), 2);
                assert!((children[0].0 - 2.0 / 3.0).abs() < 1e-4);
                assert!((children[1].0 - 1.0 / 3.0).abs() < 1e-4);
            }
            other => panic!("expected Row, got {other:?}"),
        }
        assert_eq!(layout.front_of(g3), Some(&file("b.rs")));
        assert_eq!(layout.active(), g3);
    }

    #[test]
    fn dropping_only_doc_into_chat_home_collapses_beside_cleanly() {
        let mut layout = Layout::beside(0.4);
        layout.sync(&["c1".into()], &[Doc::file("a.rs")]);
        let chat_home = layout.home(Kind::Chat).unwrap();
        assert!(layout.drop_item(&file("a.rs"), chat_home, Zone::Center));
        layout.check().unwrap();
        assert!(!layout.is_beside());
        assert_eq!(layout.groups().len(), 1);
        assert_eq!(layout.groups()[0].items, vec![chat("c1"), file("a.rs")]);
    }

    #[test]
    fn reorder_within_group_and_across_groups() {
        let mut layout = Layout::single();
        layout.sync(&["c1".into(), "c2".into()], &[Doc::file("a.rs"), Doc::file("b.rs"), Doc::file("c.rs")]);
        let g1 = layout.active();

        // Cross-kind or self reorder rejected.
        assert!(!layout.reorder(&chat("c1"), &file("a.rs")));
        assert!(!layout.reorder(&file("a.rs"), &file("a.rs")));

        // Same-group reorder.
        assert!(layout.reorder(&file("c.rs"), &file("a.rs")));
        layout.check().unwrap();
        assert_eq!(layout.group(g1).unwrap().items, vec![chat("c1"), chat("c2"), file("c.rs"), file("a.rs"), file("b.rs")]);

        // Cross-group reorder inserts at target's place and cleans up empty source.
        assert!(layout.drop_item(&file("b.rs"), g1, Zone::Right));
        let g2 = layout.group_of(&file("b.rs")).unwrap();
        assert!(layout.reorder(&file("b.rs"), &file("a.rs")));
        layout.check().unwrap();
        assert_eq!(layout.groups().len(), 1);
        assert_eq!(layout.group(g1).unwrap().items, vec![chat("c1"), chat("c2"), file("c.rs"), file("b.rs"), file("a.rs")]);
        assert_eq!(layout.front_of(g1), Some(&file("b.rs")));
        assert!(layout.group(g2).is_none());
    }

    #[test]
    fn last_used_tracks_front_kind() {
        let mut layout = Layout::single();
        layout.sync(&["c1".into()], &[Doc::file("a.rs"), Doc::file("b.rs")]);
        let g1 = layout.active();
        assert!(layout.drop_item(&file("b.rs"), g1, Zone::Right));
        let g2 = layout.group_of(&file("b.rs")).unwrap();

        // g1 front is c1 (Chat), g2 front is b.rs (Doc) and g2 is active.
        assert_eq!(layout.last_used(Kind::Doc), Some(g2));
        assert_eq!(layout.last_used(Kind::Chat), Some(g1));

        // Switch g1's front to a.rs (Doc): now no group has a Chat in front!
        assert!(layout.show(&file("a.rs")));
        assert_eq!(layout.last_used(Kind::Doc), Some(g1));
        assert_eq!(layout.last_used(Kind::Chat), None);
    }

    #[test]
    fn set_beside_preserves_doc_splits_and_turns_off_cleanly() {
        let mut layout = Layout::single();
        layout.sync(&["c1".into(), "c2".into()], &[Doc::file("a.rs"), Doc::file("b.rs")]);
        let g1 = layout.active();
        assert!(layout.drop_item(&file("b.rs"), g1, Zone::Bottom));
        let g2 = layout.group_of(&file("b.rs")).unwrap();
        assert!(layout.show(&chat("c2")));
        layout.check().unwrap();

        // Turn beside on: docs stay stacked in a Column on the left; chats move to a full-height right group.
        layout.set_beside(true, 0.35);
        layout.check().unwrap();
        assert!(layout.is_beside());
        match layout.root() {
            Node::Split { axis: Axis::Row, children } => {
                assert_eq!(children.len(), 2);
                assert!(matches!(&children[0].1, Node::Split { axis: Axis::Column, children: col } if col.len() == 2));
                assert!(matches!(&children[1].1, Node::Group(g) if g.items == vec![chat("c1"), chat("c2")]));
            }
            other => panic!("expected Row[Column, Chats], got {other:?}"),
        }
        assert_eq!(layout.active_item(), Some(&chat("c2")));

        // Calling set_beside(true) again is a no-op.
        let snapshot = layout.clone();
        layout.set_beside(true, 0.5);
        assert_eq!(layout, snapshot);

        // Touch g2 then turn beside off: chats move into g2, doc Column stays!
        assert!(layout.activate(g2));
        layout.set_beside(false, 0.35);
        layout.check().unwrap();
        assert!(!layout.is_beside());
        assert_eq!(layout.group_of(&chat("c1")), Some(g2));
        assert_eq!(layout.group_of(&chat("c2")), Some(g2));
        assert_eq!(layout.group_of(&file("a.rs")), Some(g1));
        assert_eq!(layout.group_of(&file("b.rs")), Some(g2));
        assert!(matches!(layout.root(), Node::Split { axis: Axis::Column, children } if children.len() == 2));

        // Calling set_beside(false) again is a no-op.
        let snapshot = layout.clone();
        layout.set_beside(false, 0.35);
        assert_eq!(layout, snapshot);
    }

    #[test]
    fn resize_and_equalize() {
        let mut layout = Layout::beside(0.4);
        layout.sync(&["c1".into()], &[Doc::file("a.rs"), Doc::file("b.rs")]);
        let docs = layout.home(Kind::Doc).unwrap();
        assert!(layout.drop_item(&file("b.rs"), docs, Zone::Right));
        // Weights: [0.3, 0.3, 0.4]
        let root = SplitPath::root();
        assert!(layout.resize(&root, 0, 0.1, 0.1, 0.1));
        layout.check().unwrap();
        match layout.root() {
            Node::Split { children, .. } => {
                assert!((children[0].0 - 0.4).abs() < 1e-4);
                assert!((children[1].0 - 0.2).abs() < 1e-4);
                assert!((children[2].0 - 0.4).abs() < 1e-4, "third child untouched");
            }
            _ => unreachable!(),
        }

        // Clamped by min_right.
        assert!(layout.resize(&root, 0, 0.5, 0.1, 0.15));
        layout.check().unwrap();
        match layout.root() {
            Node::Split { children, .. } => {
                assert!((children[0].0 - 0.45).abs() < 1e-4);
                assert!((children[1].0 - 0.15).abs() < 1e-4);
            }
            _ => unreachable!(),
        }

        // Out-of-bounds / NaN rejected.
        assert!(!layout.resize(&root, 2, 0.1, 0.1, 0.1));
        assert!(!layout.resize(&root, 0, f32::NAN, 0.1, 0.1));
        assert!(!layout.resize(&SplitPath(vec![9]), 0, 0.1, 0.1, 0.1));

        // Equalize.
        assert!(layout.equalize(&root));
        layout.check().unwrap();
        match layout.root() {
            Node::Split { children, .. } => {
                for (w, _) in children {
                    assert!((*w - 1.0 / 3.0).abs() < 1e-4);
                }
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn geometry_min_size_tiling_and_minimum_redistribution() {
        let mut layout = Layout::beside(0.75);
        layout.sync(&["c1".into()], &[Doc::file("a.rs"), Doc::file("b.rs")]);
        let docs = layout.home(Kind::Doc).unwrap();
        assert!(layout.drop_item(&file("b.rs"), docs, Zone::Right));
        // Weights: [0.125, 0.125, 0.75]; shrink first to 0.05, second to 0.20, third stays 0.75.
        let root = SplitPath::root();
        assert!(layout.resize(&root, 0, -0.075, 0.02, 0.02));
        layout.check().unwrap();

        // 3 columns, min_w = 200, gap = 10 -> min total width = 620.
        assert_eq!(layout.min_size(200.0, 150.0, 10.0), (620.0, 150.0));
        assert!(layout.fits(Sizes::new(620.0, 150.0, 200.0, 150.0, 10.0)));
        assert!(!layout.fits(Sizes::new(619.0, 150.0, 200.0, 150.0, 10.0)));

        // Available width after 2 gaps of 10 is 1000.
        // Pure weights [0.05, 0.20, 0.75] would give [50, 200, 750].
        // Locking col 0 at 200 leaves 800 for [0.20, 0.75] -> col 1 would drop to 168.42 < 200!
        // Cascading lock gives [200, 200, 600].
        let sizes = Sizes::new(1020.0, 500.0, 200.0, 150.0, 10.0);
        assert!(layout.fits(sizes));
        let rects = layout.rects(sizes);
        let divs = layout.dividers(sizes);
        assert_eq!(rects.len(), 3);
        assert_eq!(divs.len(), 2);

        assert!((rects[0].1.width - 200.0).abs() < 1e-3);
        assert!((rects[1].1.width - 200.0).abs() < 1e-3);
        assert!((rects[2].1.width - 600.0).abs() < 1e-3);
        // Exact tiling with dividers.
        assert_eq!(rects[0].1.x, 0.0);
        assert!((divs[0].rect.x - rects[0].1.width).abs() < 1e-3);
        assert!((rects[1].1.x - (divs[0].rect.x + 10.0)).abs() < 1e-3);
        assert!((divs[1].rect.x - (rects[1].1.x + rects[1].1.width)).abs() < 1e-3);
        assert!((rects[2].1.x - (divs[1].rect.x + 10.0)).abs() < 1e-3);
        let total = rects.iter().map(|(_, r)| r.width).sum::<f32>() + divs.iter().map(|d| d.rect.width).sum::<f32>();
        assert!((total - 1020.0).abs() < 1e-3);

        // Even when it doesn't fit, rects still sum to available width and are non-negative.
        let tight = Sizes::new(320.0, 100.0, 200.0, 150.0, 10.0);
        assert!(!layout.fits(tight));
        let tight_rects = layout.rects(tight);
        let tight_divs = layout.dividers(tight);
        let tight_total =
            tight_rects.iter().map(|(_, r)| r.width).sum::<f32>() + tight_divs.iter().map(|d| d.rect.width).sum::<f32>();
        assert!((tight_total - 320.0).abs() < 1e-3);
        assert!(tight_rects.iter().all(|(_, r)| r.width >= 0.0 && r.height >= 0.0));
    }

    #[test]
    fn zone_at_edges_cap_corners_and_center() {
        // Large pane (1000 x 800): 25% is 250 / 200, both capped at 160 px.
        assert_eq!(Layout::zone_at(10.0, 400.0, 1000.0, 800.0), Zone::Left);
        assert_eq!(Layout::zone_at(160.0, 400.0, 1000.0, 800.0), Zone::Left);
        assert_eq!(Layout::zone_at(161.0, 400.0, 1000.0, 800.0), Zone::Center);
        assert_eq!(Layout::zone_at(840.0, 400.0, 1000.0, 800.0), Zone::Right);
        assert_eq!(Layout::zone_at(500.0, 159.0, 1000.0, 800.0), Zone::Top);
        assert_eq!(Layout::zone_at(500.0, 641.0, 1000.0, 800.0), Zone::Bottom);
        assert_eq!(Layout::zone_at(500.0, 400.0, 1000.0, 800.0), Zone::Center);

        // Smaller pane (400 x 300): bands are 100 and 75.
        assert_eq!(Layout::zone_at(99.0, 150.0, 400.0, 300.0), Zone::Left);
        assert_eq!(Layout::zone_at(101.0, 150.0, 400.0, 300.0), Zone::Center);
        assert_eq!(Layout::zone_at(200.0, 74.0, 400.0, 300.0), Zone::Top);
        assert_eq!(Layout::zone_at(200.0, 76.0, 400.0, 300.0), Zone::Center);

        // Corner picks nearest edge.
        assert_eq!(Layout::zone_at(10.0, 30.0, 400.0, 300.0), Zone::Left);
        assert_eq!(Layout::zone_at(30.0, 10.0, 400.0, 300.0), Zone::Top);
        assert_eq!(Layout::zone_at(390.0, 270.0, 400.0, 300.0), Zone::Right);
        assert_eq!(Layout::zone_at(370.0, 290.0, 400.0, 300.0), Zone::Bottom);

        // Degenerate dimensions return Center.
        assert_eq!(Layout::zone_at(0.0, 0.0, 0.0, 100.0), Zone::Center);
        assert_eq!(Layout::zone_at(f32::NAN, 10.0, 400.0, 300.0), Zone::Center);
    }

    #[test]
    fn moved_renames_paths_and_merges_duplicates() {
        let mut layout = Layout::single();
        layout.sync(
            &[],
            &[
                Doc::file("src/old/a.rs"),
                Doc::file("src/old_other/x.rs"),
                Doc::diff("src/old/a.rs", false),
                Doc::file("src/new/a.rs"),
            ],
        );
        let g1 = layout.active();
        assert!(layout.drop_item(&file("src/new/a.rs"), g1, Zone::Right));
        let g2 = layout.group_of(&file("src/new/a.rs")).unwrap();
        assert!(layout.show(&file("src/old/a.rs")));

        layout.moved("src/old", "src/new");
        layout.check().unwrap();
        // `src/old/a.rs` collided with untouched `src/new/a.rs` in g2, so g2 keeps it and g1 drops the duplicate.
        assert_eq!(layout.group_of(&file("src/new/a.rs")), Some(g2));
        // Prefix boundary respected; diff untouched.
        assert_eq!(layout.group_of(&file("src/old_other/x.rs")), Some(g1));
        assert_eq!(layout.group_of(&diff("src/old/a.rs")), Some(g1));

        // Same-group duplicate merge keeps front on the merged file.
        let mut same = Layout::single();
        same.sync(&[], &[Doc::file("a.rs"), Doc::file("b.rs")]);
        let gs = same.active();
        assert!(same.show(&file("a.rs")));
        same.moved("a.rs", "b.rs");
        same.check().unwrap();
        assert_eq!(same.group(gs).unwrap().items, vec![file("b.rs")]);
        assert_eq!(same.front_of(gs), Some(&file("b.rs")));
    }

    #[test]
    fn json_round_trip_omits_non_files_and_tolerates_malformed_input() {
        let mut layout = Layout::beside(0.35);
        layout.sync(
            &["c1".into(), "c2".into()],
            &[Doc::file("a.rs"), Doc::file("b.rs"), Doc::diff("a.rs", false), Doc::commit("a.rs", "abc", None)],
        );
        let docs = layout.home(Kind::Doc).unwrap();
        assert!(layout.drop_item(&file("b.rs"), docs, Zone::Bottom));
        assert!(layout.show(&chat("c2")));
        layout.check().unwrap();

        let encoded = layout.to_json();
        let decoded = Layout::from_json(&encoded).unwrap();
        decoded.check().unwrap();
        assert!(decoded.is_beside());
        assert_eq!(decoded.active(), layout.active());
        assert_eq!(decoded.front_of(decoded.active()), Some(&chat("c2")));
        assert!(decoded.group_of(&diff("a.rs")).is_none());
        assert_eq!(decoded.group_of(&file("a.rs")), layout.group_of(&file("a.rs")));
        assert_eq!(decoded.group_of(&file("b.rs")), layout.group_of(&file("b.rs")));

        // Invalid roots return None.
        for bad in [json!(null), json!(42), json!([]), json!({}), json!({ "root": "nope" })] {
            assert!(Layout::from_json(&bad).is_none(), "{bad}");
        }

        // Malformed tree: duplicate items, duplicate ids, bad weights, unknown kinds, nested same-axis,
        // empty non-home group, bad homes -> always loads into a valid layout.
        let messy = json!({
            "root": {
                "axis": "row",
                "children": [
                    {
                        "weight": -5,
                        "node": {
                            "axis": "row",
                            "children": [
                                { "weight": 0, "node": { "id": 1, "items": [{ "file": "a.rs" }, { "chat": "c1" }, { "unknown": 1 }, { "file": "" }], "front": { "file": "missing.rs" } } },
                                { "weight": "bad", "node": { "id": 1, "items": [{ "file": "a.rs" }, { "file": "b.rs" }] } }
                            ]
                        }
                    },
                    { "weight": 2.0, "node": { "id": 99, "items": [] } }
                ]
            },
            "active": 777,
            "homes": { "chat": 99, "doc": 99, "future": 1 }
        });
        let loaded = Layout::from_json(&messy).unwrap();
        loaded.check().unwrap();
        assert_eq!(loaded.all_items().len(), 3);

        // Absurd depth (> 16) and too many groups (> 64) are capped safely.
        let mut deep = json!({ "id": 1, "items": [{ "file": "leaf.rs" }] });
        for i in 0..30 {
            let axis = if i % 2 == 0 { "row" } else { "column" };
            deep = json!({
                "axis": axis,
                "children": [
                    { "weight": 0.5, "node": deep },
                    { "weight": 0.5, "node": { "id": i + 2, "items": [{ "file": format!("f{i}.rs") }] } }
                ]
            });
        }
        let capped_deep = Layout::from_json(&json!({ "root": deep })).unwrap();
        capped_deep.check().unwrap();
        assert!(capped_deep.groups().len() <= MAX_JSON_GROUPS);

        let wide_children: Vec<Value> = (0..100)
            .map(|i| json!({ "weight": 1.0, "node": { "id": i + 1, "items": [{ "file": format!("w{i}.rs") }] } }))
            .collect();
        let capped_wide = Layout::from_json(&json!({ "root": { "axis": "row", "children": wide_children } })).unwrap();
        capped_wide.check().unwrap();
        assert_eq!(capped_wide.groups().len(), MAX_JSON_GROUPS);
    }

    #[test]
    fn randomized_operations_preserve_every_invariant() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn range(&mut self, n: usize) -> usize {
                (self.next() as usize) % n
            }
        }

        let mut rng = Rng(0xBA70_4E57_C0DE_1234);
        let mut layout = Layout::single();
        let mut open_chats: Vec<String> = Vec::new();
        let mut open_docs: Vec<Doc> = Vec::new();
        let zones = [Zone::Left, Zone::Right, Zone::Top, Zone::Bottom, Zone::Center];
        let sizes = Sizes::new(1600.0, 1000.0, 150.0, 120.0, 6.0);

        for step in 0..800 {
            match rng.range(12) {
                0 | 1 => {
                    // Add or remove a chat or doc and sync.
                    if rng.range(2) == 0 {
                        let key = format!("c{}", rng.range(8));
                        if let Some(pos) = open_chats.iter().position(|k| k == &key) {
                            open_chats.remove(pos);
                        } else {
                            open_chats.push(key);
                        }
                    } else {
                        let path = format!("dir{}/f{}.rs", rng.range(3), rng.range(6));
                        let doc = if rng.range(5) == 0 { Doc::diff(path, false) } else { Doc::file(path) };
                        if let Some(pos) = open_docs.iter().position(|d| d == &doc) {
                            open_docs.remove(pos);
                        } else {
                            open_docs.push(doc);
                        }
                    }
                    layout.sync(&open_chats, &open_docs);
                }
                2 => {
                    // Show a random open item.
                    let all: Vec<Item> = layout.all_items().into_iter().cloned().collect();
                    if !all.is_empty() {
                        let item = &all[rng.range(all.len())];
                        assert!(layout.show(item));
                    }
                }
                3 => {
                    // Activate a random group.
                    let ids: Vec<GroupId> = layout.groups().into_iter().map(|g| g.id).collect();
                    let id = ids[rng.range(ids.len())];
                    assert!(layout.activate(id));
                }
                4 | 5 => {
                    // Drop a random item onto a random group and zone.
                    let all: Vec<Item> = layout.all_items().into_iter().cloned().collect();
                    let ids: Vec<GroupId> = layout.groups().into_iter().map(|g| g.id).collect();
                    if !all.is_empty() {
                        let item = &all[rng.range(all.len())];
                        let target = ids[rng.range(ids.len())];
                        let zone = zones[rng.range(zones.len())];
                        let can = layout.can_drop(item, target, zone, sizes);
                        let changed = layout.drop_item(item, target, zone);
                        if can {
                            assert!(changed, "step {step}: can_drop was true but drop_item returned false");
                        }
                    }
                }
                6 => {
                    // Reorder two random items.
                    let all: Vec<Item> = layout.all_items().into_iter().cloned().collect();
                    if all.len() >= 2 {
                        let a = &all[rng.range(all.len())];
                        let b = &all[rng.range(all.len())];
                        layout.reorder(a, b);
                    }
                }
                7 => {
                    // Toggle beside mode.
                    let on = rng.range(2) == 0;
                    let share = 0.2 + (rng.range(60) as f32) / 100.0;
                    layout.set_beside(on, share);
                }
                8 => {
                    // Resize a random divider.
                    let divs = layout.dividers(sizes);
                    if !divs.is_empty() {
                        let div = &divs[rng.range(divs.len())];
                        let delta = ((rng.range(60) as f32) - 30.0) / 100.0;
                        layout.resize(&div.split, div.index, delta, 0.05, 0.05);
                    }
                }
                9 => {
                    // Equalize a random split.
                    let divs = layout.dividers(sizes);
                    if !divs.is_empty() {
                        let div = &divs[rng.range(divs.len())];
                        assert!(layout.equalize(&div.split));
                    }
                }
                10 => {
                    // Rename a directory prefix.
                    let from = format!("dir{}", rng.range(3));
                    let to = format!("dir{}", rng.range(3));
                    layout.moved(&from, &to);
                    // Keep mirror open_docs consistent with moved.
                    for doc in &mut open_docs {
                        if doc.is_file() && is_within(&doc.path, &from) {
                            doc.path = format!("{to}{}", &doc.path[from.len()..]);
                        }
                    }
                }
                _ => {
                    // JSON round-trip (then re-sync to restore any diff docs that aren't persisted).
                    let saved = layout.to_json();
                    layout = Layout::from_json(&saved).expect("saved layout always parses");
                    layout.check().unwrap_or_else(|e| panic!("step {step} after json: {e}"));
                    layout.sync(&open_chats, &open_docs);
                }
            }

            layout.check().unwrap_or_else(|e| panic!("step {step} failed check: {e}"));

            // Geometry invariants whenever the tree fits.
            let rects = layout.rects(sizes);
            assert_eq!(rects.len(), layout.groups().len());
            if layout.fits(sizes) {
                for (_, r) in &rects {
                    assert!(r.width + 1e-2 >= sizes.min_width, "step {step}: rect width {} < min", r.width);
                    assert!(r.height + 1e-2 >= sizes.min_height, "step {step}: rect height {} < min", r.height);
                }
            }
        }
    }

    #[test]
    fn rename_chat_keeps_group_order_and_front() {
        let mut layout = Layout::beside(0.4);
        layout.sync(&["c1".into(), "c2".into(), "c3".into()], &[Doc::file("a.rs")]);
        let chats = layout.home(Kind::Chat).unwrap();
        assert!(layout.show(&chat("c2")));
        layout.rename_chat("c2", "c2-new");
        layout.check().unwrap();
        assert_eq!(layout.group_of(&chat("c2")), None);
        assert_eq!(layout.group_of(&chat("c2-new")), Some(chats));
        assert_eq!(layout.group(chats).unwrap().items, vec![chat("c1"), chat("c2-new"), chat("c3")]);
        assert_eq!(layout.front_of(chats), Some(&chat("c2-new")));

        // Renaming to an existing key deduplicates cleanly.
        layout.rename_chat("c1", "c3");
        layout.check().unwrap();
        assert_eq!(layout.group(chats).unwrap().items, vec![chat("c2-new"), chat("c3")]);
    }

    #[test]
    fn open_at_and_divider_drag_info() {
        let mut layout = Layout::single();
        let g1 = layout.active();
        let sizes = Sizes::new(1000.0, 600.0, 280.0, 160.0, 8.0);
        // Empty group accepts center, rejects edge split.
        assert!(layout.can_open_at(&file("a.rs"), g1, Zone::Center, sizes));
        assert!(!layout.can_open_at(&file("a.rs"), g1, Zone::Right, sizes));
        assert!(layout.open_at(&file("a.rs"), g1, Zone::Center));
        assert!(layout.can_open_at(&file("b.rs"), g1, Zone::Right, sizes));
        assert!(layout.open_at(&file("b.rs"), g1, Zone::Right));
        layout.check().unwrap();
        let (rects, divs) = layout.geometry(sizes);
        assert_eq!((rects.len(), divs.len()), (2, 1));

        let limits = layout.divider_drag_info(&divs[0].split, divs[0].index, sizes).unwrap();
        assert!(layout.resize_from(&divs[0].split, divs[0].index, limits, 100.0 / limits.px_per_weight));
        layout.check().unwrap();
        let (rects2, _) = layout.geometry(sizes);
        assert!((rects2[0].1.width - (rects[0].1.width + 100.0)).abs() < 1.0);
    }
}
