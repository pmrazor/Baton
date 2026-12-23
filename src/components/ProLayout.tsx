import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ComponentType,
  type PointerEvent,
  type ReactNode,
} from "react";
import {
  ArrowLeft,
  ArrowRight,
  Download,
  Folder,
  FolderPlus,
  GitBranch,
  History,
  Lock,
  MessageSquare,
  PanelBottom,
  PanelLeft,
  PanelRight,
  Plus,
  Search,
  Settings,
  Workflow,
  X,
} from "lucide-react";
import { onProAction } from "../codeNav";
import { detectPlatform } from "../platform";
import { useStableCallback, type ListedSession } from "../stable";
import type { State } from "../store";
import { installedAgents, sessionKey, type PermissionRequest, type Session, type Team } from "../types";
import { ActivityView, ChatBanners, ConversationView, LogsView, NO_LINES, TerminalPane, type ChatViewProps } from "./ChatView";
import CommandCenter from "./CommandCenter";
import MenuBar, { type MenuBarProps } from "./MenuBar";
import { ChatEditorRootContext } from "./Messages";
import { ProChatsView, RailChats, RailTooltip, baseName, useRailTip } from "./Sidebar";
import CodeEditor from "./code/CodeEditor";
import { activateTab, getRootEditorView, onRevealInTree, useEditorRoot } from "./code/editorStore";
import {
  EMPTY_PRO_HISTORY,
  canGoBack,
  canGoForward,
  goBack,
  goForward,
  pushHistory,
  type ProHistoryEntry,
  type ProHistoryState,
} from "./proHistory";
import {
  PANEL_HEIGHT,
  PRO_ACTIVITY_VIEWS,
  PRO_PANEL_TABS,
  PRO_VIEWS,
  clampChatPanelWidth,
  clampPanelHeight,
  clampSubSidebarWidth,
  closeChatTab,
  isInTerminalTarget,
  isNarrowViewport,
  matchProShortcut,
  openChatTab,
  parseProChatTabs,
  parseProPanelTab,
  parseProView,
  reconcileProChatTabs,
  selectProView,
  serializeProChatTabs,
  sessionWorkspace,
  shouldDockChatSide,
  toggleProSidebar,
  waitingOtherWorkspaces,
  type ProActivityViewId,
  type ProCenterMode,
  type ProChatTabsMap,
  type ProPanelTab,
  type ProViewId,
} from "./proLayoutState";
import { isSearchShortcut } from "./search/searchHelpers";
import { requestSearchFocus } from "./search/searchStore";

export const PRO_STORE = {
  view: "baton.proView",
  sidebarOpen: "baton.proSidebarOpen",
  panelOpen: "baton.proPanelOpen",
  panelHeight: "baton.proPanelHeight",
  panelTab: "baton.proPanelTab",
  chatSide: "baton.proChatSide",
  chatTabs: "baton.proChatTabs",
} as const;

const VIEW_ICONS: Record<ProActivityViewId, ComponentType<{ size?: number }>> = {
  files: Folder,
  search: Search,
  git: GitBranch,
};

const HIDDEN_STYLE = { display: "none" } as const;
const EMPTY_KEYS: string[] = [];
const IS_WINDOWS = detectPlatform(typeof navigator !== "undefined" ? navigator.userAgent : "") === "windows";

function readStored<T>(key: string, fallback: T): T {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return fallback;
    return JSON.parse(raw) as T;
  } catch {
    return fallback;
  }
}

function writeStored(key: string, value: unknown): void {
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Ignore storage unavailability.
  }
}

export interface ProLayoutProps {
  workspaces: string[];
  workspace: string | null;
  /** Stable list projection (`listedSessions`) so streaming chunks don't re-render side bar/tabs. */
  sessions: ListedSession[];
  teams: Team[];
  activeKey: string | null;
  /** Pending permission prompts and questions. */
  permissions: Pick<PermissionRequest, "agentId" | "sessionId">[];
  historyLoaded: boolean;
  onNewChat: (workspace?: string) => void;
  onSelectWorkspace: (path: string) => void;
  onActivateChat: (key: string | null) => void;
  onCloseSession: (key: string) => void;
  onImport: (path: string) => void;
  onOpenSettings: () => void;
  /** For the Windows menu bar; all three keep their reference while unchanged. */
  recentFolders: MenuBarProps["recentFolders"];
  onOpenFolder: MenuBarProps["onOpenFolder"];
  onClearRecentFolders: MenuBarProps["onClearRecentFolders"];
  chat: ChatViewProps;
  fileTree: ReactNode;
  searchPanel: ReactNode;
  gitPanel: ReactNode;
  subWidth: number;
  onSubWidthChange: (width: number) => void;
  chatWidth: number;
  onChatWidthChange: (width: number) => void;
}

interface ProChatTabItem {
  key: string;
  title: string;
  lead: boolean;
  busy: boolean;
  waiting: boolean;
}

export default function ProLayout(p: ProLayoutProps) {
  const { chat, workspace, workspaces, sessions, historyLoaded } = p;
  const { state, session } = chat;
  const isMac = useMemo(
    () => detectPlatform(typeof navigator !== "undefined" ? navigator.userAgent : "") === "mac",
    [],
  );

  const [activeView, setActiveView] = useState<ProViewId>(() => parseProView(readStored(PRO_STORE.view, "files")));
  const [sidebarOpen, setSidebarOpen] = useState<boolean>(() => {
    const raw = readStored<unknown>(PRO_STORE.sidebarOpen, true);
    return typeof raw === "boolean" ? raw : true;
  });
  const [panelOpen, setPanelOpen] = useState<boolean>(() => {
    const raw = readStored<unknown>(PRO_STORE.panelOpen, false);
    return typeof raw === "boolean" ? raw : false;
  });
  const [panelHeight, setPanelHeight] = useState<number>(() =>
    clampPanelHeight(Number(readStored<unknown>(PRO_STORE.panelHeight, PANEL_HEIGHT.default))),
  );
  const [panelTab, setPanelTab] = useState<ProPanelTab>(() =>
    parseProPanelTab(readStored(PRO_STORE.panelTab, "terminal")),
  );
  const [chatSideOpen, setChatSideOpen] = useState<boolean>(() => {
    const raw = readStored<unknown>(PRO_STORE.chatSide, false);
    return typeof raw === "boolean" ? raw : false;
  });
  const [chatTabsMap, setChatTabsMap] = useState<ProChatTabsMap>(() =>
    parseProChatTabs(readStored<unknown>(PRO_STORE.chatTabs, {})),
  );
  const [centerMode, setCenterMode] = useState<ProCenterMode>("chat");
  const [isNarrow, setIsNarrow] = useState(() => isNarrowViewport(window.innerWidth));
  const [fileTabsHost, setFileTabsHost] = useState<HTMLDivElement | null>(null);
  const [terminalOpened, setTerminalOpened] = useState<string | null>(null);
  const [history, setHistory] = useState<ProHistoryState>(EMPTY_PRO_HISTORY);

  const panelRef = useRef<HTMLElement>(null);
  const prevActiveKeyRef = useRef<string | null>(null);
  const prevWorkspaceRef = useRef<string | null>(workspace);
  const prevFilesWorkspaceRef = useRef<string | null>(workspace);

  const editorRoot = useEditorRoot(workspace ?? "");
  const prevFileTabCountRef = useRef(editorRoot.tabs.length);

  // Persist layout preferences.
  useEffect(() => writeStored(PRO_STORE.view, activeView), [activeView]);
  useEffect(() => writeStored(PRO_STORE.sidebarOpen, sidebarOpen), [sidebarOpen]);
  useEffect(() => writeStored(PRO_STORE.panelOpen, panelOpen), [panelOpen]);
  useEffect(() => writeStored(PRO_STORE.panelHeight, panelHeight), [panelHeight]);
  useEffect(() => writeStored(PRO_STORE.panelTab, panelTab), [panelTab]);
  useEffect(() => writeStored(PRO_STORE.chatSide, chatSideOpen), [chatSideOpen]);

  // Persist open chat tabs without drafts so reload never holds dead draft keys.
  useEffect(() => {
    if (!historyLoaded) return;
    const draftKeys = new Set(sessions.filter((s) => s.draft).map((s) => s.key));
    writeStored(PRO_STORE.chatTabs, serializeProChatTabs(chatTabsMap, draftKeys));
  }, [chatTabsMap, sessions, historyLoaded]);

  // Keep the active file tab in sight when the strip gets narrower (docked chat, side bar).
  useEffect(() => {
    if (!fileTabsHost || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() =>
      fileTabsHost.querySelector(".code-tab.active")?.scrollIntoView({ block: "nearest", inline: "nearest" }),
    );
    observer.observe(fileTabsHost);
    return () => observer.disconnect();
  }, [fileTabsHost]);

  // Track narrow breakpoint for "대화 옆에 보기".
  useEffect(() => {
    const onResize = () => setIsNarrow(isNarrowViewport(window.innerWidth));
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  // Reconcile saved chat tabs with loaded sessions without pruning before historyLoaded.
  useEffect(() => {
    setChatTabsMap((prev) =>
      reconcileProChatTabs(prev, {
        workspace,
        sessions,
        activeKey: p.activeKey,
        historyLoaded,
      }),
    );
  }, [workspace, sessions, p.activeKey, historyLoaded]);

  // Remember that the current workspace has opened a terminal so it stays mounted while panel hides.
  useEffect(() => {
    if (panelOpen && panelTab === "terminal" && workspace) {
      setTerminalOpened(workspace);
    }
  }, [panelOpen, panelTab, workspace]);

  // Blur any focused terminal before hiding the panel so keys stop going to a hidden xterm.
  const blurHiddenPanel = useStableCallback(() => {
    const el = document.activeElement;
    if (el instanceof HTMLElement && panelRef.current?.contains(el)) {
      el.blur();
    }
  });

  const handleTogglePanel = useStableCallback(() => {
    setPanelOpen((prev) => {
      if (prev) blurHiddenPanel();
      return !prev;
    });
  });

  const handleClosePanel = useStableCallback(() => {
    blurHiddenPanel();
    setPanelOpen(false);
  });

  const handleToggleSidebar = useStableCallback(() => {
    setSidebarOpen((prev) => toggleProSidebar(prev));
  });

  const handleToggleChatSide = useStableCallback(() => {
    setChatSideOpen((prev) => !prev);
  });

  const handleSelectView = useStableCallback((view: ProViewId) => {
    const next = selectProView({ view: activeView, open: sidebarOpen }, view);
    setActiveView(next.view);
    setSidebarOpen(next.open);
    if (next.view === "search") requestSearchFocus();
  });

  const handleActivateEditor = useStableCallback(() => {
    setCenterMode("code");
  });

  const openChatInWorkspace = useStableCallback((key: string) => {
    const target = sessions.find((s) => s.key === key);
    const targetWs = target ? sessionWorkspace(target, sessions) : workspace;
    if (targetWs) {
      setChatTabsMap((prev) => openChatTab(prev, targetWs, key));
    }
    p.onActivateChat(key);
    setCenterMode("chat");
  });

  // Auto-open a tab when a new draft chat is created (or activeKey changes to a draft).
  useEffect(() => {
    const curKey = p.activeKey;
    const prevKey = prevActiveKeyRef.current;
    prevActiveKeyRef.current = curKey;
    if (!curKey || curKey === prevKey) return;
    const s = sessions.find((x) => x.key === curKey);
    if (!s || !s.draft) return;
    const targetWs = sessionWorkspace(s, sessions);
    setChatTabsMap((prev) => openChatTab(prev, targetWs, curKey));
    setCenterMode("chat");
  }, [p.activeKey, sessions]);

  // When switching workspaces, activate the target workspace's first open chat tab (or newest chat).
  useEffect(() => {
    if (prevWorkspaceRef.current === workspace) return;
    prevWorkspaceRef.current = workspace;
    if (!workspace || !historyLoaded) return;

    const current = p.activeKey ? sessions.find((s) => s.key === p.activeKey) : undefined;
    if (current && sessionWorkspace(current, sessions) === workspace) return;

    const savedTabs = (chatTabsMap[workspace] ?? []).filter((k) => {
      const s = sessions.find((x) => x.key === k);
      return !!s && sessionWorkspace(s, sessions) === workspace;
    });
    if (savedTabs.length > 0) {
      p.onActivateChat(savedTabs[0]);
      return;
    }

    const hasOwnEntry = Object.prototype.hasOwnProperty.call(chatTabsMap, workspace);
    if (!hasOwnEntry) {
      const byKey = new Map(sessions.map((s) => [s.key, s]));
      const newest = sessions
        .filter(
          (s) =>
            !s.draft &&
            sessionWorkspace(s, sessions) === workspace &&
            !(s.parent && byKey.has(s.parent.key)),
        )
        .sort((a, b) => b.updatedAt - a.updatedAt)[0];
      if (newest) {
        setChatTabsMap((prev) => openChatTab(prev, workspace, newest.key));
        p.onActivateChat(newest.key);
        return;
      }
    }

    if (getRootEditorView(workspace).tabs.length > 0) {
      setCenterMode("code");
      p.onActivateChat(null);
      return;
    }

    p.onActivateChat(null);
  }, [workspace, historyLoaded, sessions, p.activeKey, chatTabsMap, p.onActivateChat]);

  // If the active chat was deleted while another open tab exists in the workspace, pick a survivor.
  useEffect(() => {
    if (!workspace || !historyLoaded || p.activeKey !== null) return;
    const savedTabs = (chatTabsMap[workspace] ?? []).filter((k) => {
      const s = sessions.find((x) => x.key === k);
      return !!s && sessionWorkspace(s, sessions) === workspace;
    });
    if (savedTabs.length > 0) {
      p.onActivateChat(savedTabs[0]);
    }
  }, [workspace, historyLoaded, p.activeKey, chatTabsMap, sessions, p.onActivateChat]);

  // Closing the last file tab switches back to the chat view.
  useEffect(() => {
    const prevCount = prevFileTabCountRef.current;
    prevFileTabCountRef.current = editorRoot.tabs.length;
    if (prevFilesWorkspaceRef.current !== workspace) {
      prevFilesWorkspaceRef.current = workspace;
      // A folder without open files starts on its conversation.
      if (editorRoot.tabs.length === 0) setCenterMode("chat");
      return;
    }
    if (prevCount > 0 && editorRoot.tabs.length === 0 && centerMode === "code") {
      setCenterMode("chat");
    }
  }, [workspace, editorRoot.tabs.length, centerMode]);

  const openChatKeys = workspace ? (chatTabsMap[workspace] ?? EMPTY_KEYS) : EMPTY_KEYS;
  const activeChatInTabs = !!p.activeKey && openChatKeys.includes(p.activeKey);
  const shownChatSession = activeChatInTabs ? session : null;
  const hasStartedChat = !!session && !session.draft;

  const noAgents = state.agents.length > 0 && installedAgents(state.agents).length === 0;
  const noWorkspace = !workspace;
  const blocked = noAgents || noWorkspace;
  const showEditor = !blocked && centerMode === "code";
  const dockChatSide = shouldDockChatSide({ centerMode, chatSideOpen, isNarrow, blocked });

  // History validity check: skip closed chat tabs and closed/deleted file tabs.
  const isEntryValid = useStableCallback((entry: ProHistoryEntry): boolean => {
    if (entry.kind === "chat") {
      const s = sessions.find((x) => x.key === entry.key);
      if (!s) return false;
      const ws = sessionWorkspace(s, sessions);
      return !!chatTabsMap[ws]?.includes(entry.key);
    }
    return getRootEditorView(entry.root).tabs.some((t) => t.id === entry.tabId && !t.deleted);
  });

  const currentEntry = useMemo<ProHistoryEntry | null>(() => {
    if (blocked) return null;
    if (centerMode === "code" && workspace && editorRoot.active) {
      return { kind: "file", root: workspace, tabId: editorRoot.active };
    }
    if (centerMode === "chat" && p.activeKey && openChatKeys.includes(p.activeKey)) {
      return { kind: "chat", key: p.activeKey };
    }
    return null;
  }, [blocked, centerMode, workspace, editorRoot.active, p.activeKey, openChatKeys]);

  // Push newly activated tabs to history; back/forward updates match state.index so they never re-push.
  useEffect(() => {
    if (!currentEntry) return;
    setHistory((prev) => pushHistory(prev, currentEntry));
  }, [currentEntry]);

  const historyRef = useRef(history);
  historyRef.current = history;

  const canBack = canGoBack(history, isEntryValid);
  const canForward = canGoForward(history, isEntryValid);

  const navigateToEntry = useStableCallback((entry: ProHistoryEntry) => {
    if (entry.kind === "chat") {
      p.onActivateChat(entry.key);
      setCenterMode("chat");
      return;
    }
    if (entry.root !== workspace) {
      p.onSelectWorkspace(entry.root);
    }
    activateTab(entry.root, entry.tabId);
    setCenterMode("code");
  });

  const handleBack = useStableCallback(() => {
    const res = goBack(historyRef.current, isEntryValid);
    if (!res.entry) return;
    historyRef.current = res.state;
    setHistory(res.state);
    navigateToEntry(res.entry);
  });

  const handleForward = useStableCallback(() => {
    const res = goForward(historyRef.current, isEntryValid);
    if (!res.entry) return;
    historyRef.current = res.state;
    setHistory(res.state);
    navigateToEntry(res.entry);
  });

  // Close a chat tab without deleting the conversation or stopping the agent.
  const handleCloseChatTab = useStableCallback((key: string) => {
    if (!workspace) return;
    const currentTabs = chatTabsMap[workspace] ?? [];
    const hasOpenFiles = getRootEditorView(workspace).tabs.length > 0;
    const res = closeChatTab(currentTabs, key, p.activeKey, centerMode, hasOpenFiles);
    setChatTabsMap((prev) => ({ ...prev, [workspace]: res.tabs }));
    if (res.nextCenterMode !== centerMode) setCenterMode(res.nextCenterMode);
    if (res.nextActiveChatKey && res.nextActiveChatKey !== p.activeKey) {
      p.onActivateChat(res.nextActiveChatKey);
    }
  });

  // Subscribe to reveal-in-tree requests from CodeEditor.
  useEffect(() => {
    return onRevealInTree((revealRoot) => {
      if (revealRoot !== workspace) return;
      setActiveView("files");
      setSidebarOpen(true);
    });
  }, [workspace]);

  // Subscribe to command/navigation actions dispatched from App.tsx and deep components.
  useEffect(() => {
    return onProAction((action) => {
      switch (action.type) {
        case "openCode":
          setCenterMode("code");
          return;
        case "openChat":
          if (action.key) {
            openChatInWorkspace(action.key);
          } else {
            setCenterMode("chat");
          }
          return;
        case "openView":
          handleSelectView(action.view);
          return;
        case "toggleSidebar":
          handleToggleSidebar();
          return;
        case "openPanel":
          setPanelTab(action.tab);
          setPanelOpen(true);
          return;
        case "togglePanel":
          handleTogglePanel();
          return;
        case "navBack":
          handleBack();
          return;
        case "navForward":
          handleForward();
          return;
      }
    });
  }, [openChatInWorkspace, handleSelectView, handleToggleSidebar, handleTogglePanel, handleBack, handleForward]);

  // ⌘⇧F / Ctrl+Shift+F opens 찾기 view and focuses search input.
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!isSearchShortcut(e, isMac)) return;
      e.preventDefault();
      e.stopPropagation();
      setActiveView("search");
      setSidebarOpen(true);
      requestSearchFocus();
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [isMac]);

  // Pro layout shortcuts: ⌘B/Ctrl+B, ⌘J/Ctrl+J, Ctrl+`, ⌃-/⌃⇧- (macOS), Alt+←/→ (others).
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (document.querySelector(".modal-backdrop")) return;
      const inTerminal = isInTerminalTarget(e.target);
      const action = matchProShortcut(e, isMac, inTerminal);
      if (!action || action === "openWorkspace") return;
      e.preventDefault();
      e.stopPropagation();
      if (action === "toggleSidebar") handleToggleSidebar();
      else if (action === "togglePanel") handleTogglePanel();
      else if (action === "navBack") handleBack();
      else if (action === "navForward") handleForward();
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [isMac, handleToggleSidebar, handleTogglePanel, handleBack, handleForward]);

  const waitingKeys = useMemo(
    () => new Set(p.permissions.map((r) => sessionKey(r.agentId, r.sessionId))),
    [p.permissions],
  );

  const otherWaiting = useMemo(
    () => waitingOtherWorkspaces(workspaces, workspace, sessions, waitingKeys),
    [workspaces, workspace, sessions, waitingKeys],
  );

  const chatTabItems = useMemo<ProChatTabItem[]>(() => {
    const byKey = new Map(sessions.map((s) => [s.key, s]));
    const out: ProChatTabItem[] = [];
    for (const key of openChatKeys) {
      const s = byKey.get(key);
      if (!s) continue;
      out.push({
        key: s.key,
        title: s.title,
        lead: !!s.lead,
        busy: s.busy,
        waiting: waitingKeys.has(s.key),
      });
    }
    return out;
  }, [sessions, openChatKeys, waitingKeys]);

  const activeViewMeta = PRO_VIEWS.find((v) => v.id === activeView) ?? PRO_VIEWS[0];
  const agentName = useCallback(
    (id: string) => state.agents.find((a) => a.id === id)?.name ?? id,
    [state.agents],
  );
  const newChatHere = useStableCallback(() => p.onNewChat(workspace ?? undefined));
  const importHere = useStableCallback(() => {
    if (workspace) p.onImport(workspace);
  });

  return (
    <ChatEditorRootContext.Provider value={workspace}>
      <div className="app pro-mode">
        <ProTitleBar
          state={state}
          session={session}
          workspace={workspace}
          canBack={canBack}
          canForward={canForward}
          recentFolders={p.recentFolders}
          onOpenFolder={p.onOpenFolder}
          onClearRecentFolders={p.onClearRecentFolders}
          onBack={handleBack}
          onForward={handleForward}
          sidebarOpen={sidebarOpen}
          onToggleSidebar={handleToggleSidebar}
          panelOpen={panelOpen}
          onTogglePanel={handleTogglePanel}
          chatSideOpen={chatSideOpen}
          onToggleChatSide={handleToggleChatSide}
          onOpenSession={chat.onOpenSession}
          isMac={isMac}
        />

        <div className="pro-body">
          <ProActivityBar
            activeView={activeView}
            sidebarOpen={sidebarOpen}
            workspace={workspace}
            sessions={sessions}
            teams={p.teams}
            activeKey={p.activeKey}
            permissions={p.permissions}
            hasOtherWaiting={otherWaiting.size > 0}
            onSelectView={handleSelectView}
            onActivateChat={openChatInWorkspace}
            onCloseSession={p.onCloseSession}
            onNewChat={p.onNewChat}
            onOpenSettings={p.onOpenSettings}
          />

          <div className="pro-cards">
            {sidebarOpen && (
              <>
                <aside className="pro-sub-sidebar" style={{ width: p.subWidth }}>
                  <div className="pro-pane-head">
                    <span className="pro-pane-title">{activeViewMeta.label}</span>
                    {activeView === "chats" && workspace && (
                      <div className="pro-pane-actions">
                        <button
                          type="button"
                          className="icon-btn sm"
                          title="이전 대화 가져오기"
                          aria-label="이전 대화 가져오기"
                          onClick={importHere}
                        >
                          <History size={14} />
                        </button>
                        <button
                          type="button"
                          className="icon-btn sm"
                          title="새 대화"
                          aria-label="새 대화"
                          onClick={newChatHere}
                        >
                          <Plus size={14} />
                        </button>
                      </div>
                    )}
                  </div>
                  <div className="pro-pane-body">
                    {!workspace ? (
                      <div className="pro-placeholder">폴더를 열면 내용을 볼 수 있어요.</div>
                    ) : activeView === "files" ? (
                      p.fileTree
                    ) : activeView === "search" ? (
                      p.searchPanel
                    ) : activeView === "git" ? (
                      p.gitPanel
                    ) : (
                      <ProChatsView
                        workspace={workspace}
                        sessions={sessions}
                        teams={p.teams}
                        activeKey={p.activeKey}
                        permissions={p.permissions}
                        onActivate={openChatInWorkspace}
                        onCloseSession={p.onCloseSession}
                        onNewChat={p.onNewChat}
                      />
                    )}
                  </div>
                </aside>
                <VerticalSplitter
                  label="사이드바 너비 조절"
                  width={p.subWidth}
                  direction="right"
                  clamp={clampSubSidebarWidth}
                  onWidth={p.onSubWidthChange}
                />
              </>
            )}

            <main className="main pro-center">
              <div className="pro-center-card">
                {!blocked && (
                  <ProTabStrip
                    tabs={chatTabItems}
                    activeChatKey={centerMode === "chat" ? p.activeKey : null}
                    onActivateChat={openChatInWorkspace}
                    onCloseChat={handleCloseChatTab}
                    onNewChat={newChatHere}
                    fileTabsHostRef={setFileTabsHost}
                  />
                )}

                <div className="pro-center-body">
                  <ChatBanners {...chat} />

                  {noAgents ? (
                    <div className="welcome">
                      <h1>에이전트를 하나 설치해 주세요</h1>
                      <p className="muted">Baton은 이 컴퓨터에 설치된 코딩 에이전트와 대화해요. 아직 찾은 에이전트가 없어요.</p>
                      <button className="btn btn-primary" onClick={chat.onOpenAgents}>
                        <Download size={16} /> 에이전트 설치
                      </button>
                    </div>
                  ) : noWorkspace ? (
                    <div className="welcome">
                      <h1>작업할 폴더를 열어 주세요</h1>
                      <p className="muted">에이전트는 선택한 워크스페이스 안에서 파일을 읽고 수정해요.</p>
                      <button className="btn btn-primary" onClick={chat.onAddWorkspace}>
                        <FolderPlus size={16} /> 폴더 열기
                      </button>
                    </div>
                  ) : (
                    <>
                      <div className="pro-editor-slot" style={showEditor ? undefined : HIDDEN_STYLE}>
                        <CodeEditor
                          key={workspace}
                          root={workspace}
                          tabBarHost={fileTabsHost}
                          editorActive={showEditor}
                          onActivate={handleActivateEditor}
                        />
                      </div>
                      {!showEditor &&
                        (shownChatSession ? (
                          <ConversationView {...chat} session={shownChatSession} agentName={agentName} />
                        ) : (
                          <div className="pro-empty-chat">
                            <p className="muted">열린 대화가 없어요.</p>
                            <button type="button" className="btn btn-primary" onClick={newChatHere}>
                              <Plus size={15} /> 새 대화
                            </button>
                          </div>
                        ))}
                    </>
                  )}
                </div>
              </div>

              {!blocked && (
                <>
                  {panelOpen && (
                    <HorizontalSplitter
                      label="하단 패널 높이 조절"
                      height={panelHeight}
                      clamp={clampPanelHeight}
                      onHeight={setPanelHeight}
                    />
                  )}
                  <section
                    ref={panelRef}
                    className="pro-bottom-panel"
                    style={panelOpen ? { height: panelHeight } : HIDDEN_STYLE}
                    aria-label="하단 패널"
                  >
                    <div className="pro-panel-head">
                      <div className="pro-panel-tabs" role="tablist" aria-label="하단 패널 탭">
                        {PRO_PANEL_TABS.map((t) => (
                          <button
                            key={t.id}
                            type="button"
                            role="tab"
                            aria-selected={panelTab === t.id}
                            className={panelTab === t.id ? "active" : ""}
                            disabled={t.id !== "terminal" && !hasStartedChat}
                            onClick={() => setPanelTab(t.id)}
                          >
                            {t.label}
                          </button>
                        ))}
                      </div>
                      <button
                        type="button"
                        className="icon-btn sm"
                        title="하단 패널 닫기"
                        aria-label="하단 패널 닫기"
                        onClick={handleClosePanel}
                      >
                        <X size={14} />
                      </button>
                    </div>
                    <div className="pro-panel-body">
                      {workspace && (terminalOpened === workspace || (panelOpen && panelTab === "terminal")) && (
                        <div
                          className="pro-panel-pane"
                          style={panelOpen && panelTab === "terminal" ? undefined : HIDDEN_STYLE}
                        >
                          <TerminalPane key={workspace} cwd={workspace} />
                        </div>
                      )}
                      {panelOpen && panelTab === "activity" &&
                        (session && !session.draft ? (
                          <ActivityView session={session} />
                        ) : (
                          <div className="pro-placeholder">표시할 대화가 없어요.</div>
                        ))}
                      {panelOpen && panelTab === "logs" &&
                        (session && !session.draft ? (
                          <LogsView lines={state.logs[session.agentId] ?? NO_LINES} />
                        ) : (
                          <div className="pro-placeholder">표시할 대화가 없어요.</div>
                        ))}
                    </div>
                  </section>
                </>
              )}
            </main>

            {dockChatSide && (
              <>
                <VerticalSplitter
                  label="채팅 패널 너비 조절"
                  width={p.chatWidth}
                  direction="left"
                  clamp={clampChatPanelWidth}
                  onWidth={p.onChatWidthChange}
                />
                <aside className="pro-chat-panel" style={{ width: p.chatWidth }}>
                  <div className="pro-pane-head">
                    <span className="pro-pane-title">대화</span>
                    <button
                      type="button"
                      className="icon-btn sm"
                      title="대화 옆에 보기 닫기"
                      aria-label="대화 옆에 보기 닫기"
                      onClick={() => setChatSideOpen(false)}
                    >
                      <X size={14} />
                    </button>
                  </div>
                  <ConversationView {...chat} agentName={agentName} />
                </aside>
              </>
            )}
          </div>
        </div>
      </div>
    </ChatEditorRootContext.Provider>
  );
}

function ProTitleBar(p: {
  state: State;
  session: Session | null;
  workspace: string | null;
  canBack: boolean;
  canForward: boolean;
  recentFolders: MenuBarProps["recentFolders"];
  onOpenFolder: MenuBarProps["onOpenFolder"];
  onClearRecentFolders: MenuBarProps["onClearRecentFolders"];
  onBack: () => void;
  onForward: () => void;
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  panelOpen: boolean;
  onTogglePanel: () => void;
  chatSideOpen: boolean;
  onToggleChatSide: () => void;
  onOpenSession: (key: string) => void;
  isMac: boolean;
}) {
  const sidebarKey = p.isMac ? "⌘B" : "Ctrl+B";
  const panelKey = p.isMac ? "⌘J" : "Ctrl+J";
  const backKey = p.isMac ? "⌃-" : "Alt+←";
  const forwardKey = p.isMac ? "⌃⇧-" : "Alt+→";

  return (
    <header className="title-bar full pro-title-bar" data-tauri-drag-region>
      <div className="pro-title-left" data-tauri-drag-region>
        {IS_WINDOWS && (
          <MenuBar
            canBack={p.canBack}
            canForward={p.canForward}
            recentFolders={p.recentFolders}
            onOpenFolder={p.onOpenFolder}
            onClearRecentFolders={p.onClearRecentFolders}
          />
        )}
      </div>
      <div className="pro-title-center" data-tauri-drag-region>
        <div className="pro-nav-btns">
          <button
            type="button"
            className="icon-btn sm"
            title={`뒤로 (${backKey})`}
            aria-label="뒤로"
            disabled={!p.canBack}
            onClick={p.onBack}
          >
            <ArrowLeft size={15} />
          </button>
          <button
            type="button"
            className="icon-btn sm"
            title={`앞으로 (${forwardKey})`}
            aria-label="앞으로"
            disabled={!p.canForward}
            onClick={p.onForward}
          >
            <ArrowRight size={15} />
          </button>
        </div>
        <CommandCenter
          state={p.state}
          session={p.session}
          onOpenSession={p.onOpenSession}
          center
          root={p.workspace}
          idleLabel={p.workspace ? baseName(p.workspace) : undefined}
        />
      </div>
      <div className="pro-title-right" data-tauri-drag-region>
        <button
          type="button"
          className={`icon-btn sm pro-layout-btn ${p.sidebarOpen ? "active" : ""}`}
          title={`사이드바 토글 (${sidebarKey})`}
          aria-label="사이드바 토글"
          aria-pressed={p.sidebarOpen}
          onClick={p.onToggleSidebar}
        >
          <PanelLeft size={15} />
        </button>
        <button
          type="button"
          className={`icon-btn sm pro-layout-btn ${p.panelOpen ? "active" : ""}`}
          title={`하단 패널 토글 (${panelKey})`}
          aria-label="하단 패널 토글"
          aria-pressed={p.panelOpen}
          onClick={p.onTogglePanel}
        >
          <PanelBottom size={15} />
        </button>
        <button
          type="button"
          className={`icon-btn sm pro-layout-btn ${p.chatSideOpen ? "active" : ""}`}
          title="대화 옆에 보기"
          aria-label="대화 옆에 보기"
          aria-pressed={p.chatSideOpen}
          onClick={p.onToggleChatSide}
        >
          <PanelRight size={15} />
        </button>
      </div>
    </header>
  );
}

const ProActivityBar = memo(function ProActivityBar(p: {
  activeView: ProViewId;
  sidebarOpen: boolean;
  workspace: string | null;
  sessions: ListedSession[];
  teams: Team[];
  activeKey: string | null;
  permissions: Pick<PermissionRequest, "agentId" | "sessionId">[];
  hasOtherWaiting: boolean;
  onSelectView: (view: ProViewId) => void;
  onActivateChat: (key: string) => void;
  onCloseSession: (key: string) => void;
  onNewChat: (workspace?: string) => void;
  onOpenSettings: () => void;
}) {
  const { tip, tipFor, clearTip } = useRailTip();

  return (
    <aside className="pro-activity-bar" aria-label="활동 표시줄" onScroll={clearTip}>
      <div className="pro-activity-top">
        {PRO_ACTIVITY_VIEWS.map((view) => {
          const ViewIcon = VIEW_ICONS[view.id];
          const active = p.sidebarOpen && p.activeView === view.id;
          return (
            <button
              key={view.id}
              type="button"
              className={`pro-activity-btn ${active ? "active" : ""}`}
              aria-pressed={active}
              onClick={() => p.onSelectView(view.id)}
              {...tipFor(view.label)}
            >
              <ViewIcon size={18} />
              {view.id === "files" && p.hasOtherWaiting && (
                <span className="rail-badge waiting" aria-label="다른 폴더 응답 대기" />
              )}
            </button>
          );
        })}
      </div>

      {p.workspace && (
        <>
          <div className="rail-divider" />
          <nav className="pro-activity-chats" aria-label="대화" onScroll={clearTip}>
            <RailChats
              workspace={p.workspace}
              sessions={p.sessions}
              teams={p.teams}
              activeKey={p.activeKey}
              permissions={p.permissions}
              tipFor={tipFor}
              onActivate={p.onActivateChat}
              onCloseSession={p.onCloseSession}
              onNewChat={p.onNewChat}
            />
          </nav>
        </>
      )}

      <div className="pro-activity-bottom">
        <button
          type="button"
          className="pro-activity-btn"
          onClick={p.onOpenSettings}
          {...tipFor("설정")}
        >
          <Settings size={18} />
        </button>
      </div>

      <RailTooltip tip={tip} />
    </aside>
  );
});

const ProTabStrip = memo(function ProTabStrip(p: {
  tabs: readonly ProChatTabItem[];
  activeChatKey: string | null;
  onActivateChat: (key: string) => void;
  onCloseChat: (key: string) => void;
  onNewChat: () => void;
  fileTabsHostRef: (el: HTMLDivElement | null) => void;
}) {
  const chatStripRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!p.activeChatKey) return;
    chatStripRef.current
      ?.querySelector(".pro-chat-tab.active")
      ?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [p.activeChatKey, p.tabs.length]);

  return (
    <div className="pro-tab-strip">
      <div className="pro-chat-tabs-zone">
        <div
          ref={chatStripRef}
          className="pro-chat-tabs"
          role="tablist"
          aria-label="열린 대화"
          onWheel={(ev) => {
            if (Math.abs(ev.deltaY) > Math.abs(ev.deltaX)) {
              ev.currentTarget.scrollLeft += ev.deltaY;
            }
          }}
        >
          {p.tabs.map((t) => {
            const Icon = t.lead ? Workflow : MessageSquare;
            const active = t.key === p.activeChatKey;
            return (
              <div
                key={t.key}
                className={`pro-chat-tab ${active ? "active" : ""}`}
                title={t.lead ? `${t.title} · 총괄` : t.title}
                onMouseDown={(ev) => ev.button === 1 && ev.preventDefault()}
                onAuxClick={(ev) => ev.button === 1 && p.onCloseChat(t.key)}
              >
                <button
                  type="button"
                  role="tab"
                  aria-selected={active}
                  className="pro-chat-tab-label"
                  onClick={() => p.onActivateChat(t.key)}
                >
                  <Icon size={13} className={`pro-chat-tab-icon ${t.lead ? "lead" : ""}`} />
                  <span className="pro-chat-tab-name">{t.title}</span>
                  {t.waiting ? (
                    <Lock size={11} className="pro-chat-tab-waiting" aria-label="응답 대기" />
                  ) : (
                    t.busy && <span className="pro-chat-tab-busy" aria-label="응답 중" />
                  )}
                </button>
                <button
                  type="button"
                  className="pro-chat-tab-close"
                  title="탭 닫기"
                  aria-label={`${t.title} 탭 닫기`}
                  onClick={() => p.onCloseChat(t.key)}
                >
                  <X size={12} />
                </button>
              </div>
            );
          })}
        </div>
        <button
          type="button"
          className="pro-chat-tab-add"
          title="새 대화"
          aria-label="새 대화"
          onClick={p.onNewChat}
        >
          <Plus size={14} />
        </button>
      </div>
      <div className="pro-file-tabs-host" ref={p.fileTabsHostRef} />
    </div>
  );
});

function VerticalSplitter(p: {
  label: string;
  width: number;
  direction: "right" | "left";
  clamp: (width: number) => number;
  onWidth: (width: number) => void;
}) {
  const [dragging, setDragging] = useState(false);
  const drag = useRef<{ startX: number; startWidth: number } | null>(null);

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    drag.current = { startX: e.clientX, startWidth: p.width };
    setDragging(true);
  };

  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    if (!drag.current) return;
    const dx = e.clientX - drag.current.startX;
    const raw = p.direction === "right" ? drag.current.startWidth + dx : drag.current.startWidth - dx;
    p.onWidth(p.clamp(raw));
  };

  const endDrag = () => {
    if (!drag.current) return;
    drag.current = null;
    setDragging(false);
  };

  return (
    <div
      className={`pro-splitter ${dragging ? "dragging" : ""}`}
      role="separator"
      aria-orientation="vertical"
      aria-label={p.label}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onKeyDown={(e) => {
        if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
        e.preventDefault();
        const step = e.key === "ArrowRight" ? 16 : -16;
        p.onWidth(p.clamp(p.direction === "right" ? p.width + step : p.width - step));
      }}
    />
  );
}

function HorizontalSplitter(p: {
  label: string;
  height: number;
  clamp: (height: number) => number;
  onHeight: (height: number) => void;
}) {
  const [dragging, setDragging] = useState(false);
  const drag = useRef<{ startY: number; startHeight: number } | null>(null);

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    drag.current = { startY: e.clientY, startHeight: p.height };
    setDragging(true);
  };

  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    if (!drag.current) return;
    const dy = drag.current.startY - e.clientY;
    p.onHeight(p.clamp(drag.current.startHeight + dy));
  };

  const endDrag = () => {
    if (!drag.current) return;
    drag.current = null;
    setDragging(false);
  };

  return (
    <div
      className={`pro-h-splitter ${dragging ? "dragging" : ""}`}
      role="separator"
      aria-orientation="horizontal"
      aria-label={p.label}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onKeyDown={(e) => {
        if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
        e.preventDefault();
        const step = e.key === "ArrowUp" ? 16 : -16;
        p.onHeight(p.clamp(p.height + step));
      }}
    />
  );
}
