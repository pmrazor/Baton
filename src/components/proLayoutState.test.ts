import { describe, expect, it } from "vitest";
import {
  CHAT_PANEL_WIDTH,
  NARROW_BREAKPOINT,
  PANEL_HEIGHT,
  PRO_ACTIVITY_VIEWS,
  PRO_PANEL_TABS,
  PRO_VIEWS,
  SUB_SIDEBAR_WIDTH,
  clampChatPanelWidth,
  clampPanelHeight,
  clampSubSidebarWidth,
  clampWidth,
  closeChatTab,
  isNarrowViewport,
  matchProShortcut,
  normalizeTabForMode,
  openChatTab,
  parseProChatTabs,
  parseProPanelTab,
  parseProView,
  parseUiMode,
  reconcileProChatTabs,
  selectProView,
  serializeProChatTabs,
  sessionWorkspace,
  shouldDockChatSide,
  toggleProSidebar,
  waitingOtherWorkspaces,
} from "./proLayoutState";

describe("parseUiMode / parseProView / parseProPanelTab", () => {
  it("accepts pro and defaults everything else to simple", () => {
    expect(parseUiMode("pro")).toBe("pro");
    expect(parseUiMode("simple")).toBe("simple");
    expect(parseUiMode(null)).toBe("simple");
    expect(parseUiMode("other")).toBe("simple");
  });

  it("parses sidebar views and defaults to files", () => {
    expect(parseProView("files")).toBe("files");
    expect(parseProView("search")).toBe("search");
    expect(parseProView("git")).toBe("git");
    expect(parseProView("chats")).toBe("chats");
    expect(parseProView("unknown")).toBe("files");
    expect(parseProView(null)).toBe("files");
  });

  it("parses bottom panel tabs and defaults to terminal", () => {
    expect(parseProPanelTab("terminal")).toBe("terminal");
    expect(parseProPanelTab("activity")).toBe("activity");
    expect(parseProPanelTab("logs")).toBe("logs");
    expect(parseProPanelTab("bad")).toBe("terminal");
    expect(PRO_PANEL_TABS.map((t) => t.id)).toEqual(["terminal", "activity", "logs"]);
  });
});

describe("width and height clamping", () => {
  it("clamps numbers into [min, max] and rounds", () => {
    expect(clampWidth(100, 180, 480)).toBe(180);
    expect(clampWidth(600, 180, 480)).toBe(480);
    expect(clampWidth(259.6, 180, 480)).toBe(260);
  });

  it("falls back safely on non-finite values", () => {
    expect(clampWidth(Number.NaN, 180, 480, 260)).toBe(260);
    expect(clampWidth(Number.POSITIVE_INFINITY, 180, 480, 260)).toBe(260);
  });

  it("clamps sub-sidebar, chat panel and bottom panel dimensions", () => {
    expect(clampSubSidebarWidth(50)).toBe(SUB_SIDEBAR_WIDTH.min);
    expect(clampSubSidebarWidth(999)).toBe(SUB_SIDEBAR_WIDTH.max);
    expect(clampSubSidebarWidth(300)).toBe(300);
    expect(clampSubSidebarWidth(Number.NaN)).toBe(SUB_SIDEBAR_WIDTH.default);

    expect(clampChatPanelWidth(100)).toBe(CHAT_PANEL_WIDTH.min);
    expect(clampChatPanelWidth(900)).toBe(CHAT_PANEL_WIDTH.max);
    expect(clampChatPanelWidth(420)).toBe(420);
    expect(clampChatPanelWidth(Number.NaN)).toBe(CHAT_PANEL_WIDTH.default);

    expect(clampPanelHeight(40)).toBe(PANEL_HEIGHT.min);
    expect(clampPanelHeight(1200)).toBe(PANEL_HEIGHT.max);
    expect(clampPanelHeight(300.4)).toBe(300);
    expect(clampPanelHeight(Number.NaN)).toBe(PANEL_HEIGHT.default);
  });
});

describe("sidebar view switching and toggle", () => {
  it("exposes 익스플로러, 찾기, 깃, and 대화 views", () => {
    expect(PRO_VIEWS.map((v) => v.id)).toEqual(["files", "search", "git", "chats"]);
    expect(PRO_VIEWS.map((v) => v.label)).toEqual(["익스플로러", "찾기", "깃", "대화"]);
    expect(PRO_ACTIVITY_VIEWS.map((v) => v.id)).toEqual(["files", "search", "git"]);
  });

  it("keeps sidebar open when clicking the active view and opens when hidden", () => {
    expect(selectProView({ view: "files", open: true }, "files")).toEqual({ view: "files", open: true });
    expect(selectProView({ view: "files", open: false }, "files")).toEqual({ view: "files", open: true });
    expect(selectProView({ view: "files", open: false }, "chats")).toEqual({ view: "chats", open: true });
    expect(selectProView({ view: "files", open: true }, "git")).toEqual({ view: "git", open: true });
  });

  it("toggles sidebar visibility explicitly", () => {
    expect(toggleProSidebar(true)).toBe(false);
    expect(toggleProSidebar(false)).toBe(true);
  });
});

describe("narrow viewport and right chat dock", () => {
  it("treats widths below NARROW_BREAKPOINT as narrow", () => {
    expect(isNarrowViewport(NARROW_BREAKPOINT - 1)).toBe(true);
    expect(isNarrowViewport(NARROW_BREAKPOINT)).toBe(false);
  });

  it("docks only on file tabs when enabled, wide, and unblocked", () => {
    expect(shouldDockChatSide({ centerMode: "code", chatSideOpen: true, isNarrow: false, blocked: false })).toBe(true);
    expect(shouldDockChatSide({ centerMode: "chat", chatSideOpen: true, isNarrow: false, blocked: false })).toBe(false);
    expect(shouldDockChatSide({ centerMode: "code", chatSideOpen: false, isNarrow: false, blocked: false })).toBe(false);
    expect(shouldDockChatSide({ centerMode: "code", chatSideOpen: true, isNarrow: true, blocked: false })).toBe(false);
    expect(shouldDockChatSide({ centerMode: "code", chatSideOpen: true, isNarrow: false, blocked: true })).toBe(false);
  });
});

describe("workspace ownership and waiting badges", () => {
  const sessions = [
    { key: "lead1", cwd: "/ws-a", draft: false, updatedAt: 10 },
    { key: "task1", cwd: "/tmp/wt-1", draft: false, updatedAt: 20, parent: { key: "lead1" } },
    { key: "chatB", cwd: "/ws-b", draft: false, updatedAt: 30 },
    { key: "orphan", cwd: "/tmp/wt-gone", draft: false, updatedAt: 5, parent: { key: "missing" } },
  ];

  it("maps task chats to their lead's workspace", () => {
    expect(sessionWorkspace(sessions[0], sessions)).toBe("/ws-a");
    expect(sessionWorkspace(sessions[1], sessions)).toBe("/ws-a");
    expect(sessionWorkspace(sessions[3], sessions)).toBe("/tmp/wt-gone");
  });

  it("flags only other known workspaces with waiting chats (including task chats)", () => {
    expect([...waitingOtherWorkspaces(["/ws-a", "/ws-b"], "/ws-b", sessions, new Set(["task1"]))]).toEqual(["/ws-a"]);
    expect([...waitingOtherWorkspaces(["/ws-a", "/ws-b"], "/ws-a", sessions, new Set(["task1"]))]).toEqual([]);
    expect([...waitingOtherWorkspaces(["/ws-a", "/ws-b"], "/ws-a", sessions, new Set(["chatB"]))]).toEqual(["/ws-b"]);
    expect([...waitingOtherWorkspaces(["/ws-a"], "/ws-a", sessions, new Set(["chatB"]))]).toEqual([]);
  });
});

describe("open chat tabs persistence and lifecycle", () => {
  it("parses deduplicated string arrays and skips invalid values", () => {
    expect(parseProChatTabs(null)).toEqual({});
    expect(parseProChatTabs(["bad"])).toEqual({});
    expect(
      parseProChatTabs({
        "/ws-a": ["c1", "c1", 123, "c2"],
        "/ws-b": "nope",
        "/ws-c": [],
      }),
    ).toEqual({
      "/ws-a": ["c1", "c2"],
      "/ws-c": [],
    });
  });

  it("strips drafts when serializing while preserving empty workspace arrays", () => {
    const serialized = serializeProChatTabs(
      { "/ws-a": ["draft1", "c1"], "/ws-b": ["draft2"] },
      new Set(["draft1", "draft2"]),
    );
    expect(serialized).toEqual({ "/ws-a": ["c1"], "/ws-b": [] });
  });

  it("does not prune saved tabs while historyLoaded is false", () => {
    const saved = { "/ws-a": ["c1", "c2"] };
    const result = reconcileProChatTabs(saved, {
      workspace: "/ws-a",
      sessions: [],
      activeKey: null,
      historyLoaded: false,
    });
    expect(result).toBe(saved);
  });

  it("prunes deleted keys and seeds first-run workspace once historyLoaded is true", () => {
    const sessions = [
      { key: "lead", cwd: "/ws-a", draft: false, updatedAt: 10 },
      { key: "task", cwd: "/wt/1", draft: false, updatedAt: 50, parent: { key: "lead" } },
      { key: "oldB", cwd: "/ws-b", draft: false, updatedAt: 1 },
      { key: "newB", cwd: "/ws-b", draft: false, updatedAt: 20 },
    ];
    const reconciled = reconcileProChatTabs(
      { "/ws-a": ["deleted", "lead", "task"] },
      { workspace: "/ws-b", sessions, activeKey: null, historyLoaded: true },
    );
    expect(reconciled).toEqual({
      "/ws-a": ["lead", "task"],
      "/ws-b": ["newB"],
    });

    // Keeps reference stable when nothing changes.
    expect(
      reconcileProChatTabs(reconciled, { workspace: "/ws-b", sessions, activeKey: null, historyLoaded: true }),
    ).toBe(reconciled);

    // Explicit empty workspace stays empty (not re-seeded).
    const emptied = { "/ws-b": [] };
    expect(
      reconcileProChatTabs(emptied, { workspace: "/ws-b", sessions, activeKey: null, historyLoaded: true }),
    ).toBe(emptied);
  });

  it("seeds first-run workspace with activeKey when activeKey belongs to it", () => {
    const sessions = [
      { key: "c1", cwd: "/ws-a", draft: false, updatedAt: 100 },
      { key: "c2", cwd: "/ws-a", draft: false, updatedAt: 10 },
    ];
    expect(
      reconcileProChatTabs({}, { workspace: "/ws-a", sessions, activeKey: "c2", historyLoaded: true }),
    ).toEqual({ "/ws-a": ["c2"] });
  });

  it("opens chat tabs idempotently", () => {
    const m1 = openChatTab({}, "/ws-a", "c1");
    expect(m1).toEqual({ "/ws-a": ["c1"] });
    expect(openChatTab(m1, "/ws-a", "c1")).toBe(m1);
    expect(openChatTab(m1, "/ws-a", "c2")).toEqual({ "/ws-a": ["c1", "c2"] });
  });

  it("closes chat tabs to neighbour, else file editor, else empty chat", () => {
    expect(closeChatTab(["c1", "c2", "c3"], "c2", "c2", "chat", false)).toEqual({
      tabs: ["c1", "c3"],
      nextActiveChatKey: "c3",
      nextCenterMode: "chat",
    });
    expect(closeChatTab(["c1"], "c1", "c1", "chat", true)).toEqual({
      tabs: [],
      nextActiveChatKey: null,
      nextCenterMode: "code",
    });
    expect(closeChatTab(["c1"], "c1", "c1", "chat", false)).toEqual({
      tabs: [],
      nextActiveChatKey: null,
      nextCenterMode: "chat",
    });
    expect(closeChatTab(["c1", "c2"], "c1", "c2", "code", true)).toEqual({
      tabs: ["c2"],
      nextActiveChatKey: "c2",
      nextCenterMode: "code",
    });
  });
});

describe("matchProShortcut", () => {
  const base = { key: "", code: "", metaKey: false, ctrlKey: false, shiftKey: false, altKey: false };

  it("matches macOS shortcuts including Korean IME codes", () => {
    expect(matchProShortcut({ ...base, key: "ㅠ", code: "KeyB", metaKey: true }, true, false)).toBe("toggleSidebar");
    expect(matchProShortcut({ ...base, key: "ㅓ", code: "KeyJ", metaKey: true }, true, true)).toBe("togglePanel");
    expect(matchProShortcut({ ...base, key: "ㅐ", code: "KeyO", metaKey: true }, true, false)).toBe("openWorkspace");
    expect(matchProShortcut({ ...base, key: "`", code: "Backquote", ctrlKey: true }, true, true)).toBe("togglePanel");
    expect(matchProShortcut({ ...base, key: "-", code: "Minus", ctrlKey: true }, true, false)).toBe("navBack");
    expect(matchProShortcut({ ...base, key: "_", code: "Minus", ctrlKey: true, shiftKey: true }, true, false)).toBe("navForward");
    expect(matchProShortcut({ ...base, key: "b", code: "KeyB", ctrlKey: true }, true, false)).toBeNull();
  });

  it("matches Windows/Linux shortcuts and spares Ctrl+B/J/O in focused terminal", () => {
    expect(matchProShortcut({ ...base, key: "b", code: "KeyB", ctrlKey: true }, false, false)).toBe("toggleSidebar");
    expect(matchProShortcut({ ...base, key: "j", code: "KeyJ", ctrlKey: true }, false, false)).toBe("togglePanel");
    expect(matchProShortcut({ ...base, key: "o", code: "KeyO", ctrlKey: true }, false, false)).toBe("openWorkspace");
    expect(matchProShortcut({ ...base, key: "b", code: "KeyB", ctrlKey: true }, false, true)).toBeNull();
    expect(matchProShortcut({ ...base, key: "j", code: "KeyJ", ctrlKey: true }, false, true)).toBeNull();
    expect(matchProShortcut({ ...base, key: "o", code: "KeyO", ctrlKey: true }, false, true)).toBeNull();
    expect(matchProShortcut({ ...base, key: "`", code: "Backquote", ctrlKey: true }, false, true)).toBe("togglePanel");
    expect(matchProShortcut({ ...base, key: "ArrowLeft", altKey: true }, false, false)).toBe("navBack");
    expect(matchProShortcut({ ...base, key: "ArrowRight", altKey: true }, false, false)).toBe("navForward");
    expect(matchProShortcut({ ...base, key: "ArrowLeft", altKey: true }, false, true)).toBeNull();
  });

  it("ignores IME composing events", () => {
    expect(matchProShortcut({ ...base, key: "b", code: "KeyB", metaKey: true, isComposing: true }, true, false)).toBeNull();
  });
});

describe("normalizeTabForMode", () => {
  it("maps code back to chat in simple mode and keeps all other tabs", () => {
    expect(normalizeTabForMode("code", "simple")).toBe("chat");
    expect(normalizeTabForMode("code", "pro")).toBe("code");
    expect(normalizeTabForMode("terminal", "simple")).toBe("terminal");
    expect(normalizeTabForMode("activity", "simple")).toBe("activity");
    expect(normalizeTabForMode("logs", "simple")).toBe("logs");
  });
});
