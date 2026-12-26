# Side View UI Guide (`baton-native`)

How to build a sidebar view or bottom-panel list using the shared pieces in `src/side_ui.rs`.

## Shared parts (`src/side_ui.rs`)

- `HEAD_HEIGHT` (`30 px`), `ROW_HEIGHT` (`24 px`), `SUB_ROW_HEIGHT` (`22 px`): shared bar and row heights.
- `head_row(t)`: 30 px top bar with a `t.border` bottom line; callers add horizontal padding and gap/justify.
- `head_button(id, icon, name, enabled, cx)`: 22 px `Trigger` (13 px icon, 5 px radius, tooltip + aria label, 0.5 disabled opacity).
- `chevron(open, t)` / `chevron_slot(open, t)`: 13 px muted disclosure chevron and its 14 px fixed slot (`None` reserves width).
- `section_title(label, open, t)`: `chevron_slot` + truncated 11.5 px semibold `t.text_2` label for collapsible sections/groups.
- `count_pill(count, t)`: `t.hover` rounded count badge (`min_w(18.)`, 11 px text, 16 px line height, `t.text_2`).
- `row_button(id, icon, label, enabled, t)`: 20 px hover action button (13 px icon, 4 px radius, stops click propagation, 0.5 disabled opacity; chain `.opacity(...)` if a view uses another opacity).
- `row_actions(id, group, gap, buttons)`: zero-width slot (`ml(-gap)`) that expands on `group_hover` so row text uses full width until hovered.
- `file_label(path, t)`: `[name, dir]` pair — filename (`max_w(relative(0.7))`, truncated) and muted 11.5 px parent folder (`flex_1().min_w_0().truncate()`).
- `file_icon(path, t, cx)`: 14 px file icon from the active `FileIcons` theme, falling back to `file_tree::file_icon` in `t.muted`.
- `note(words, color)`: `flex_none` 12 px status/empty/error line padded `px(12.) py(8.)`.
- `empty_page(words, t)`: centred 12.5 px muted message for an empty view; callers add sizing (`flex_1` / `size_full`), padding (`px(16.)` / `p(24.)`) and `text_center`.
- `menu_item(label, shortcut, danger, disabled)`: 28 px context-menu row (13 px label, muted 11.5 px right-aligned shortcut, `t.danger` for destructive actions, 0.45 disabled opacity).

## Sizes and spacing

- **Head bar**: `HEAD_HEIGHT` (30 px), padding `pl(4.) pr(6.)` when leading with a `Trigger` (`file_tree`) or `px(6.)` (`git_panel`), `gap(2.)` between 22 px buttons. Shell-level sidebar head buttons (e.g. `extensions_panel::head_buttons`) use 24 px (`14 px` icon, `6 px` radius).
- **Rows**: `ROW_HEIGHT` (24 px) for standard file/change/problem/tree rows; `SUB_ROW_HEIGHT` (22 px) for compact child rows (search match lines, git commit files); `44 px * font_scale` for two-line history entries; `26 px` for collapsible section headers (`git_panel`) and scaled day headings (`history_panel`); `24 px` for group/extension section heads.
- **Row actions**: 20 px square buttons with `gap(1.)`; `row_actions` width formula is `count * 20 + (count - 1)`.
- **Indents and paddings**: `gap(5.)` between icon, labels and actions; `14 px` chevron slot; `file_tree` indents `8 + depth * 14` (dirs) and `+ 14` (files), with `status_indent` `18 + depth * 14`; `git_panel` change files `pl(24.) pr(8.)`; `search_panel` file `pl(6.) pr(8.)`, match line `pl(40.) pr(8.)`; `problems_view` file `px(12.)`, problem `pl(30.) pr(12.)`.
- **Containers**: lists pad vertically with `py(4.)` or `pt(2.) pb(4.)`. Side views that paint `t.sidebar` inside the rounded pane card add `.rounded_b(px(9.))` so they do not poke past the card's bottom corners.

## Text sizes

Always pass sizes through `theme::text(size)` (never raw `text_size(px(..))`) so the user's `FontSize` preset scales every view via rems.

- `text(13.)`: context-menu labels, extension card titles.
- `text(12.5)`: standard row text, inputs, `empty_page` messages.
- `text(12.)`: view head titles, `note` lines, compact file rows, descriptions.
- `text(11.5)`: section/group titles (`FontWeight::SEMIBOLD`), parent folder paths, menu shortcuts, subtle notices/errors.
- `text(11.)`: `count_pill`, diff line counts, secondary metadata, git status letters.
- `text(10.5)`: compact search count badges.
- Use `theme::MONO_FONT` for git letters, `+n`/`−n` diff counts and code/search match previews.

## Colours (`theme::tokens(cx)`)

Never hard-code RGB values in views; pick tokens by role:

- **Surfaces**: `t.sidebar` (side view background), `t.surface` (inputs, drag ghosts), `t.surface_2` (inline bars), `t.surface_3` (tiles, search/extension badges), `t.border` (1 px dividers and borders).
- **Text**: `t.text` (primary), `t.text_2` (section heads, secondary labels, problem text), `t.muted` (icons, chevrons, folders, metadata, loading/empty copy).
- **Interaction**: `t.hover` (pointer hover, keyboard selection when not active, row `focus_visible`, `count_pill`), `t.accent_soft` (active/selected row fill), `t.accent` (active file text/icon, focus borders, update counts, info severity), `t.on_accent` (text on `t.accent`).
- **Status**: `t.ok` (added/untracked, `+n`), `t.warn` (modified, warnings), `t.danger` (deleted/conflict, errors, destructive menu items, `−n`), `t.search_match` / `t.add_bg` / `t.del_bg` (inline search/replace highlights).

## Keyboard and accessibility

- Implement `Focusable` and attach `.track_focus(&self.focus)` on the root. Set `.key_context(...)` only while no inline input is open so typing and IME work normally.
- Bind shortcuts with explicit `cmd-` (macOS) / `ctrl-` (elsewhere); GPUI's `KeyBinding::new` does not understand `secondary-`.
- On inline inputs, check `!input.read(cx).is_composing()` before handling `input::Escape` so Escape cancels IME composition first.
- Give interactive elements stable `.id(...)`, `.debug_selector(...)`, `.aria_label(...)` and tooltips (`Trigger::named` or `row_button`). Expandable headers set `.role(Role::Button)`, `.aria_expanded(open)`, `.tab_index(0)` and `.focus_visible(...)`.
- Nested row buttons call `cx.stop_propagation()` in `.on_click` even when disabled so clicks never trigger the row behind them.

## Loading, empty and error states (Korean 해요체)

- **Loading**: `note("불러오는 중...", t.muted)` (or `"확장 목록을 불러오는 중이에요…"`), `opacity(0.6)` over stale search results while re-querying, or a small `Spinner` in a section head (`git_panel`).
- **Empty**: `note(..., t.muted)` for folder/section states (`"열린 폴더가 없어요."`, `"표시할 파일이 없어요."`, `"비어 있어요"`, `"변경 사항이 없어요"`, `"아직 커밋이 없어요"`, `"설치한 확장이 없어요."`) or `empty_page(..., t)` for full-pane empty views (`"아직 수정한 파일이 없어요"`, `"찾은 문제가 없어요."`).
- **Error**: `note(error, t.danger)` for inline failures, or a padded column with `t.danger` text and a `"다시 시도"` retry button. When refreshing fails, keep previously loaded items visible where possible.

## Lists and icon updates

- **Uniform fixed-height rows** (`file_tree`, `git_panel` changes, `problems_view`): use `gpui::uniform_list` with `UniformListScrollHandle`.
- **Mixed or font-scaled row heights** (`search_panel`, `history_panel`): use `gpui_component::v_virtual_list` with `VirtualListScrollHandle` and `Rc<Vec<Size<Pixels>>>` (rebuilt when rows or `Theme` font sizes change).
- **Dynamically expanding / paginated rows** (`git_panel` commits): use `gpui::list(ListState, ...)`.
- **Short views** (`extensions_panel`): `overflow_y_scroll()` flex column with `.flex_none()` children.
- Any view calling `side_ui::file_icon` or `file_icons::element` must observe `FileIcons` (`cx.observe_global::<FileIcons>(|_, cx| cx.notify())`) so icon-theme changes redraw immediately.
