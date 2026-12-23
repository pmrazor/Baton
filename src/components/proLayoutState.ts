import type { Tab } from "./ChatView";
import { nextActiveAfterClose } from "./code/codeHelpers";

export type UiMode = "simple" | "pro";

/** Views available in the Pro mode side bar. */
export type ProViewId = "files" | "search" | "git" | "chats";

export interface ProViewDef {
  id: ProViewId;
  label: string;
}

export const PRO_VIEWS: readonly ProViewDef[] = [
  { id: "files", label: "익스플로러" },
  { id: "search", label: "찾기" },
  { id: "git", label: "깃" },
  { id: "chats", label: "대화" },
];

export type ProActivityViewId = Exclude<ProViewId, "chats">;

export const PRO_ACTIVITY_VIEWS: readonly (ProViewDef & { id: ProActivityViewId })[] = PRO_VIEWS.filter(
  (v): v is ProViewDef & { id: ProActivityViewId } => v.id !== "chats",
);

export type ProPanelTab = "terminal" | "activity" | "logs";

export interface ProPanelTabDef {
  id: ProPanelTab;
  label: string;
}

export const PRO_PANEL_TABS: readonly ProPanelTabDef[] = [
  { id: "terminal", label: "터미널" },
  { id: "activity", label: "활동" },
  { id: "logs", label: "로그" },
];

export type ProCenterMode = "chat" | "code";

export const SUB_SIDEBAR_WIDTH = {
  default: 260,
  min: 180,
  max: 480,
} as const;

export const CHAT_PANEL_WIDTH = {
  default: 380,
  min: 280,
  max: 640,
} as const;

export const PANEL_HEIGHT = {
  default: 240,
  min: 120,
  max: 600,
} as const;

/** Below this window width, "대화 옆에 보기" does not dock the chat panel. */
export const NARROW_BREAKPOINT = 1100;

export function parseUiMode(raw: unknown): UiMode {
  return raw === "pro" ? "pro" : "simple";
}

export function parseProView(raw: unknown): ProViewId {
  return raw === "search" || raw === "git" || raw === "chats" ? raw : "files";
}

export function parseProPanelTab(raw: unknown): ProPanelTab {
  return raw === "activity" || raw === "logs" ? raw : "terminal";
}

export function clampWidth(value: number, min: number, max: number, fallback = min): number {
  if (!Number.isFinite(value)) return Math.min(max, Math.max(min, fallback));
  return Math.min(max, Math.max(min, Math.round(value)));
}

export function clampSubSidebarWidth(width: number): number {
  return clampWidth(width, SUB_SIDEBAR_WIDTH.min, SUB_SIDEBAR_WIDTH.max, SUB_SIDEBAR_WIDTH.default);
}

export function clampChatPanelWidth(width: number): number {
  return clampWidth(width, CHAT_PANEL_WIDTH.min, CHAT_PANEL_WIDTH.max, CHAT_PANEL_WIDTH.default);
}

export function clampPanelHeight(height: number): number {
  return clampWidth(height, PANEL_HEIGHT.min, PANEL_HEIGHT.max, PANEL_HEIGHT.default);
}

/**
 * Clicking an activity bar view switches to it and ensures the side bar is open.
 * Clicking the already active view keeps the side bar open.
 */
export function selectProView(
  _current: { view: ProViewId; open: boolean },
  clicked: ProViewId,
): { view: ProViewId; open: boolean } {
  return { view: clicked, open: true };
}

/** Toggle Pro mode side bar visibility (title bar toggle / ⌘B / Ctrl+B). */
export function toggleProSidebar(open: boolean): boolean {
  return !open;
}

export function isNarrowViewport(width: number): boolean {
  return width < NARROW_BREAKPOINT;
}

/** Right chat dock ("대화 옆에 보기") appears only on wide viewports when a file tab is active. */
export function shouldDockChatSide(opts: {
  centerMode: ProCenterMode;
  chatSideOpen: boolean;
  isNarrow: boolean;
  blocked: boolean;
}): boolean {
  return !opts.blocked && opts.centerMode === "code" && opts.chatSideOpen && !opts.isNarrow;
}

/** Simple mode has no 코드 tab; fall back to 대화 when leaving Pro mode. */
export function normalizeTabForMode(tab: Tab, uiMode: UiMode): Tab {
  if (uiMode === "simple" && tab === "code") return "chat";
  return tab;
}

/** The workspace a conversation belongs to: a task chat belongs to its lead's folder. */
export function sessionWorkspace(
  s: { cwd: string; parent?: { key: string } },
  sessions: readonly { key: string; cwd: string }[],
): string {
  if (!s.parent) return s.cwd;
  return sessions.find((l) => l.key === s.parent!.key)?.cwd ?? s.cwd;
}

/** Workspaces other than `currentWorkspace` that have a conversation waiting for the user. */
export function waitingOtherWorkspaces(
  workspaces: readonly string[],
  currentWorkspace: string | null,
  sessions: readonly { key: string; cwd: string; parent?: { key: string } }[],
  waitingKeys: ReadonlySet<string>,
): Set<string> {
  const result = new Set<string>();
  if (waitingKeys.size === 0) return result;
  const known = new Set(workspaces);
  for (const s of sessions) {
    if (!waitingKeys.has(s.key)) continue;
    const ws = sessionWorkspace(s, sessions);
    if (ws !== currentWorkspace && known.has(ws)) result.add(ws);
  }
  return result;
}

export type ProChatTabsMap = Record<string, string[]>;

export function parseProChatTabs(raw: unknown): ProChatTabsMap {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const out: ProChatTabsMap = {};
  for (const [ws, list] of Object.entries(raw as Record<string, unknown>)) {
    if (!ws || !Array.isArray(list)) continue;
    const seen = new Set<string>();
    const clean: string[] = [];
    for (const item of list) {
      if (typeof item === "string" && item && !seen.has(item)) {
        seen.add(item);
        clean.push(item);
      }
    }
    out[ws] = clean;
  }
  return out;
}

/** Strip draft session keys before persisting, keeping empty workspace arrays intact. */
export function serializeProChatTabs(map: ProChatTabsMap, draftKeys: ReadonlySet<string>): ProChatTabsMap {
  const out: ProChatTabsMap = {};
  for (const [ws, list] of Object.entries(map)) {
    out[ws] = draftKeys.size === 0 ? list : list.filter((k) => !draftKeys.has(k));
  }
  return out;
}

function sameStringArray(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((v, i) => v === b[i]);
}

/**
 * Reconcile open chat tabs per workspace with loaded sessions:
 * - While `historyLoaded` is false, never prune saved keys (sessions haven't loaded yet).
 * - Once loaded, drop deleted or mismatched-workspace keys.
 * - On first visit for `workspace` (no own property in map), seed with `activeKey` if valid,
 *   else the newest non-draft top-level session of `workspace`, else `[]`.
 */
export function reconcileProChatTabs(
  map: ProChatTabsMap,
  opts: {
    workspace: string | null;
    sessions: readonly { key: string; cwd: string; draft: boolean; updatedAt: number; parent?: { key: string } }[];
    activeKey: string | null;
    historyLoaded: boolean;
  },
): ProChatTabsMap {
  const { workspace, sessions, activeKey, historyLoaded } = opts;
  const byKey = new Map(sessions.map((s) => [s.key, s]));
  const hasOwn = (obj: ProChatTabsMap, key: string) => Object.prototype.hasOwnProperty.call(obj, key);

  if (!historyLoaded) {
    if (!workspace || hasOwn(map, workspace)) return map;
    const active = activeKey ? byKey.get(activeKey) : undefined;
    if (active && sessionWorkspace(active, sessions) === workspace) {
      return { ...map, [workspace]: [active.key] };
    }
    return map;
  }

  let changed = false;
  const next: ProChatTabsMap = {};
  for (const [ws, list] of Object.entries(map)) {
    const filtered = list.filter((k) => {
      const s = byKey.get(k);
      return !!s && sessionWorkspace(s, sessions) === ws;
    });
    next[ws] = sameStringArray(filtered, list) ? list : filtered;
    if (next[ws] !== list) changed = true;
  }

  if (workspace && !hasOwn(next, workspace)) {
    changed = true;
    const active = activeKey ? byKey.get(activeKey) : undefined;
    if (active && sessionWorkspace(active, sessions) === workspace) {
      next[workspace] = [active.key];
    } else {
      const topLevel = sessions
        .filter(
          (s) =>
            !s.draft &&
            sessionWorkspace(s, sessions) === workspace &&
            !(s.parent && byKey.has(s.parent.key)),
        )
        .sort((a, b) => b.updatedAt - a.updatedAt);
      next[workspace] = topLevel[0] ? [topLevel[0].key] : [];
    }
  }

  return changed ? next : map;
}

export function openChatTab(map: ProChatTabsMap, workspace: string, key: string): ProChatTabsMap {
  if (!workspace || !key) return map;
  const cur = map[workspace];
  if (cur && cur.includes(key)) return map;
  return { ...map, [workspace]: cur ? [...cur, key] : [key] };
}

/**
 * Remove a chat tab without deleting the conversation.
 * If the closing tab was shown in the center chat view, move to a neighbour chat tab,
 * else the open file editor if any, else an empty chat state.
 */
export function closeChatTab(
  tabs: readonly string[],
  closingKey: string,
  activeChatKey: string | null,
  centerMode: ProCenterMode,
  hasOpenFiles: boolean,
): { tabs: string[]; nextActiveChatKey: string | null; nextCenterMode: ProCenterMode } {
  const nextTabs = tabs.filter((k) => k !== closingKey);
  if (activeChatKey !== closingKey) {
    return { tabs: nextTabs, nextActiveChatKey: activeChatKey, nextCenterMode: centerMode };
  }
  const neighbour = nextActiveAfterClose([...tabs], activeChatKey, closingKey);
  if (centerMode === "chat") {
    if (neighbour !== null) {
      return { tabs: nextTabs, nextActiveChatKey: neighbour, nextCenterMode: "chat" };
    }
    if (hasOpenFiles) {
      return { tabs: nextTabs, nextActiveChatKey: null, nextCenterMode: "code" };
    }
    return { tabs: nextTabs, nextActiveChatKey: null, nextCenterMode: "chat" };
  }
  return { tabs: nextTabs, nextActiveChatKey: neighbour, nextCenterMode: centerMode };
}

export function isInTerminalTarget(target: EventTarget | null): boolean {
  return typeof Element !== "undefined" && target instanceof Element && target.closest(".xterm") !== null;
}

export type ProShortcutAction = "toggleSidebar" | "togglePanel" | "openWorkspace" | "navBack" | "navForward";

export function matchProShortcut(
  e: {
    key: string;
    code?: string;
    metaKey: boolean;
    ctrlKey: boolean;
    shiftKey: boolean;
    altKey: boolean;
    isComposing?: boolean;
  },
  isMac: boolean,
  inTerminal: boolean,
): ProShortcutAction | null {
  if (e.isComposing) return null;
  const lower = e.key.toLowerCase();

  // Ctrl+` toggles the bottom panel on all platforms (even from a focused terminal).
  if (e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && (e.code === "Backquote" || e.key === "`")) {
    return "togglePanel";
  }

  // Primary modifier shortcuts: ⌘B/J/O on macOS, Ctrl+B/J/O elsewhere (don't steal from xterm on Win/Linux).
  const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (mod && !e.altKey && !e.shiftKey) {
    if (!isMac && inTerminal) {
      if (
        lower === "b" ||
        e.code === "KeyB" ||
        lower === "j" ||
        e.code === "KeyJ" ||
        lower === "o" ||
        e.code === "KeyO"
      ) {
        return null;
      }
    }
    if (lower === "o" || e.code === "KeyO") return "openWorkspace";
    if (lower === "b" || e.code === "KeyB") return "toggleSidebar";
    if (lower === "j" || e.code === "KeyJ") return "togglePanel";
  }

  // Back/forward: macOS ⌃- / ⌃⇧-, others Alt+← / Alt+→.
  if (isMac) {
    if (
      e.ctrlKey &&
      !e.metaKey &&
      !e.altKey &&
      (e.code === "Minus" || e.key === "-" || (e.shiftKey && e.key === "_"))
    ) {
      return e.shiftKey ? "navForward" : "navBack";
    }
    return null;
  }

  if (!inTerminal && e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
    if (e.key === "ArrowLeft") return "navBack";
    if (e.key === "ArrowRight") return "navForward";
  }

  return null;
}
