import { Fragment, memo, useCallback, useContext, useEffect, useMemo, useState, type MouseEvent } from "react";
import {
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Folder,
  FolderOpen,
  FolderPlus,
  History,
  Lock,
  MessageSquare,
  MoreHorizontal,
  PanelLeft,
  PanelLeftOpen,
  Plus,
  Settings,
  SquarePen,
  Workflow,
  X,
} from "lucide-react";
import { isTaskActive, sessionKey, type AgentInfo, type PermissionRequest, type Team } from "../types";
import type { ListedSession } from "../stable";
import { canReviewChanges, taskLabel, taskTone, TeamsContext } from "./taskLabels";
import ContextMenu, { type ContextMenuSection } from "./ContextMenu";
import logo from "../assets/logo.png";

export interface RailProps {
  workspaces: string[];
  workspace: string | null;
  /** Only what is listed (`listedSessions`), so streaming doesn't re-render this. */
  sessions: ListedSession[];
  teams?: Team[];
  activeKey: string | null;
  /** Pending permission prompts and questions. */
  permissions: Pick<PermissionRequest, "agentId" | "sessionId">[];
  missing: string[];
  onNewChat: (workspace?: string) => void;
  onAddWorkspace: () => void;
  onSelectWorkspace: (path: string) => void;
  onActivate: (key: string) => void;
  onToggleRail?: () => void;
  onOpenSettings: () => void;
}

interface Props extends RailProps {
  agents: AgentInfo[];
  onRemoveWorkspace: (path: string) => void;
  onImport: (path: string) => void;
  onCloseSession: (key: string) => void;
  /** Icon-only rail instead of the full sidebar. */
  rail: boolean;
  onToggleRail: () => void;
}

export const baseName = (p: string) => p.split(/[\\/]/).filter(Boolean).at(-1) ?? p;

function relativeTime(ts: number) {
  const min = Math.floor((Date.now() - ts) / 60000);
  if (min < 1) return "방금";
  if (min < 60) return `${min}분`;
  if (min < 60 * 24) return `${Math.floor(min / 60)}시간`;
  return `${Math.floor(min / 1440)}일`;
}

/** Re-render now and then: the shown times ("5분") get old without any new props. */
const TIME_REFRESH_MS = 30_000;

export default memo(Sidebar);

function Sidebar(p: Props) {
  const [, tick] = useState(0);
  useEffect(() => {
    if (p.rail) return;
    const timer = setInterval(() => tick((n) => n + 1), TIME_REFRESH_MS);
    return () => clearInterval(timer);
  }, [p.rail]);
  const contextTeams = useContext(TeamsContext);
  const teams = p.teams ?? contextTeams;
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  // Leads whose finished tasks are unfolded.
  const [showDone, setShowDone] = useState<Record<string, boolean>>({});
  // Leads whose older finished tasks (beyond the recent few) are unfolded too.
  const [showAllDone, setShowAllDone] = useState<Record<string, boolean>>({});
  const waiting = new Set(p.permissions.map((r) => sessionKey(r.agentId, r.sessionId)));

  if (p.rail) return <Rail {...p} />;

  return (
    <aside className="sidebar">
      <div className="sidebar-top" data-tauri-drag-region>
        <div className="brand" data-tauri-drag-region>
          <img className="brand-mark" src={logo} alt="" />
          Baton
        </div>
        <button className="icon-btn" title="사이드바 접기" onClick={p.onToggleRail}>
          <PanelLeft size={17} />
        </button>
      </div>

      <div className="section-head">
        <span>워크스페이스</span>
        <button className="icon-btn" title="폴더 추가" onClick={p.onAddWorkspace}>
          <FolderPlus size={16} />
        </button>
      </div>

      <nav className="workspace-tree">
        {p.workspaces.length === 0 && (
          <button className="empty-hint" onClick={p.onAddWorkspace}>
            작업할 폴더를 추가하세요
          </button>
        )}
        {p.workspaces.map((ws) => {
          // Task chats are listed under their lead, not on their own.
          const sessions = p.sessions
            .filter((s) => s.cwd === ws && !s.draft && !(s.parent && p.sessions.some((l) => l.key === s.parent!.key)))
            .sort((a, b) => b.updatedAt - a.updatedAt);
          const childrenOf = (lead: ListedSession) =>
            p.sessions.filter((s) => s.parent?.key === lead.key).sort((a, b) => a.createdAt - b.createdAt);
          void childrenOf;
          const isOpen = !collapsed[ws];
          const selected = ws === p.workspace;
          return (
            <div key={ws} className="workspace">
              <div
                className={`workspace-row ${selected ? "selected" : ""} ${p.missing.includes(ws) ? "missing" : ""}`}
                title={p.missing.includes(ws) ? `폴더를 찾을 수 없어요: ${ws}` : ws}
              >
                <button
                  className="workspace-name"
                  onClick={() => {
                    p.onSelectWorkspace(ws);
                    if (selected) setCollapsed((c) => ({ ...c, [ws]: !c[ws] }));
                  }}
                >
                  {isOpen ? <FolderOpen size={16} className="folder" /> : <Folder size={16} className="folder" />}
                  <span className="ellipsis">{baseName(ws)}</span>
                  {sessions.length > 0 &&
                    (isOpen ? <ChevronDown size={13} className="chev" /> : <ChevronRight size={13} className="chev" />)}
                </button>
                <span className="row-actions">
                  <button className="icon-btn sm" title="이전 대화 가져오기" onClick={() => p.onImport(ws)}>
                    <History size={14} />
                  </button>
                  <button
                    className="icon-btn sm"
                    title="목록에서 빼기 (대화 기록은 이 폴더의 .baton에 남아요)"
                    onClick={() => p.onRemoveWorkspace(ws)}
                  >
                    <X size={14} />
                  </button>
                </span>
                <button
                  className="icon-btn sm workspace-new-chat"
                  title="이 폴더에서 새 대화"
                  aria-label="이 폴더에서 새 대화"
                  onClick={() => p.onNewChat(ws)}
                >
                  <Plus size={14} />
                </button>
              </div>

              {isOpen && (
                <WorkspaceSessionRows
                  sessions={sessions}
                  allSessions={p.sessions}
                  teams={teams}
                  activeKey={p.activeKey}
                  waiting={waiting}
                  showDone={showDone}
                  showAllDone={showAllDone}
                  setShowDone={setShowDone}
                  setShowAllDone={setShowAllDone}
                  onActivate={p.onActivate}
                  onCloseSession={p.onCloseSession}
                />
              )}
            </div>
          );
        })}
      </nav>

      <button className="sidebar-foot" onClick={p.onOpenSettings}>
        <Settings size={16} />
        설정
      </button>
    </aside>
  );
}

function WorkspaceSessionRows(p: {
  sessions: ListedSession[];
  allSessions: ListedSession[];
  teams: Team[];
  activeKey: string | null;
  waiting: Set<string>;
  showDone: Record<string, boolean>;
  showAllDone: Record<string, boolean>;
  setShowDone: React.Dispatch<React.SetStateAction<Record<string, boolean>>>;
  setShowAllDone: React.Dispatch<React.SetStateAction<Record<string, boolean>>>;
  onActivate: (key: string) => void;
  onCloseSession: (key: string) => void;
}) {
  const childrenOf = (lead: ListedSession) =>
    p.allSessions.filter((s) => s.parent?.key === lead.key).sort((a, b) => a.createdAt - b.createdAt);

  return (
    <>
      {p.sessions.map((s) => (
        <Fragment key={s.key}>
          <div className={`session-row ${s.key === p.activeKey ? "active" : ""}`}>
            <button className="session-main" onClick={() => p.onActivate(s.key)}>
              <span className="ellipsis">{s.title}</span>
              {s.lead && <span className="lead-tag">총괄</span>}
              <span className="session-meta">
                {p.waiting.has(s.key) ? (
                  <Lock size={12} className="waiting" aria-label="응답 대기" />
                ) : s.busy ? (
                  <span className="spinner" aria-label="응답 중" />
                ) : (
                  <span className="time">{relativeTime(s.updatedAt)}</span>
                )}
              </span>
            </button>
            <button className="icon-btn sm close" title="대화 삭제" onClick={() => p.onCloseSession(s.key)}>
              <X size={13} />
            </button>
          </div>
          {(() => {
            const { active, finished } = splitTasks(s, childrenOf(s), p.waiting);
            const row = (c: ListedSession, done: boolean) => (
              <div
                key={c.key}
                className={`session-row child ${done ? "done" : ""} ${c.key === p.activeKey ? "active" : ""}`}
              >
                <button
                  className="session-main"
                  title={taskLabel(s, c, p.waiting, p.teams)}
                  onClick={() => p.onActivate(c.key)}
                >
                  <span className={`dot task-dot ${taskTone(s, c, p.waiting)}`} />
                  <span className="ellipsis">{c.title}</span>
                </button>
              </div>
            );
            // Keep the open chat visible even if its group is folded.
            const open = p.showDone[s.key] || finished.some((c) => c.key === p.activeKey);
            const recent = recentFinished(finished, !!p.showAllDone[s.key], p.activeKey);
            return (
              <>
                {active.map((c) => row(c, false))}
                {finished.length > 0 && (
                  <div className="session-row child done-toggle">
                    <button
                      className="session-main"
                      onClick={() => {
                        // Folding away the task being viewed goes back to its lead.
                        if (open && finished.some((c) => c.key === p.activeKey)) p.onActivate(s.key);
                        p.setShowDone((o) => ({ ...o, [s.key]: !open }));
                      }}
                    >
                      {open ? <ChevronUp size={13} /> : <ChevronDown size={13} />}
                      <span className="ellipsis">완료된 작업 {finished.length}개</span>
                    </button>
                  </div>
                )}
                {open && recent.shown.map((c) => row(c, true))}
                {open && finished.length > RECENT_DONE_LIMIT && (
                  <div className="session-row child done-toggle">
                    <button
                      className="session-main"
                      onClick={() => {
                        if (recent.expanded) {
                          // Folding away an older task being viewed goes back to its lead.
                          if (recent.activeOlder) p.onActivate(s.key);
                          p.setShowAllDone((o) => ({ ...o, [s.key]: false }));
                        } else {
                          p.setShowAllDone((o) => ({ ...o, [s.key]: true }));
                        }
                      }}
                    >
                      <MoreHorizontal size={13} />
                      <span className="ellipsis">
                        {recent.expanded ? "이전 작업 접기" : `이전 작업 ${recent.hidden}개 더 보기`}
                      </span>
                    </button>
                  </div>
                )}
              </>
            );
          })()}
        </Fragment>
      ))}
    </>
  );
}

/** Conversation list for the Pro mode "대화" side bar view, reusing Simple mode's rows. */
export const ProChatsView = memo(function ProChatsView(p: {
  workspace: string;
  sessions: ListedSession[];
  teams?: Team[];
  activeKey: string | null;
  permissions: Pick<PermissionRequest, "agentId" | "sessionId">[];
  onActivate: (key: string) => void;
  onCloseSession: (key: string) => void;
  onNewChat: (workspace?: string) => void;
}) {
  const [, tick] = useState(0);
  useEffect(() => {
    const timer = setInterval(() => tick((n) => n + 1), TIME_REFRESH_MS);
    return () => clearInterval(timer);
  }, []);
  const contextTeams = useContext(TeamsContext);
  const teams = p.teams ?? contextTeams;
  const [showDone, setShowDone] = useState<Record<string, boolean>>({});
  const [showAllDone, setShowAllDone] = useState<Record<string, boolean>>({});
  const waiting = new Set(p.permissions.map((r) => sessionKey(r.agentId, r.sessionId)));
  const sessions = p.sessions
    .filter((s) => s.cwd === p.workspace && !s.draft && !(s.parent && p.sessions.some((l) => l.key === s.parent!.key)))
    .sort((a, b) => b.updatedAt - a.updatedAt);

  return (
    <div className="pro-chats-list">
      {sessions.length === 0 ? (
        <button type="button" className="empty-hint" onClick={() => p.onNewChat(p.workspace)}>
          새 대화를 시작해 보세요
        </button>
      ) : (
        <WorkspaceSessionRows
          sessions={sessions}
          allSessions={p.sessions}
          teams={teams}
          activeKey={p.activeKey}
          waiting={waiting}
          showDone={showDone}
          showAllDone={showAllDone}
          setShowDone={setShowDone}
          setShowAllDone={setShowAllDone}
          onActivate={p.onActivate}
          onCloseSession={p.onCloseSession}
        />
      )}
    </div>
  );
});

/**
 * Split a lead's task chats: still in play (running, queued, asking
 * permission, or awaiting a merge decision) vs. finished.
 */
function splitTasks(lead: ListedSession, children: ListedSession[], waiting: Set<string>) {
  const inPlay = (c: ListedSession) => {
    const task = lead.tasks?.find((t) => t.id === c.parent?.taskId);
    return waiting.has(c.key) || c.busy || (!!task && (isTaskActive(task.status) || canReviewChanges(task)));
  };
  return { active: children.filter(inPlay), finished: children.filter((c) => !inPlay(c)) };
}

/** How many finished task chats a lead lists before "이전 작업 N개 더 보기". */
export const RECENT_DONE_LIMIT = 10;

/**
 * Pick the finished task chats to list. `finished` is oldest first, so the
 * most recent ones are at the end; their order is kept. The older ones stay
 * visible when asked for or when the open chat is among them.
 */
export function recentFinished<T extends { key: string }>(
  finished: T[],
  showAll: boolean,
  activeKey: string | null,
  limit = RECENT_DONE_LIMIT,
): { shown: T[]; hidden: number; expanded: boolean; activeOlder: boolean } {
  if (finished.length <= limit) return { shown: finished, hidden: 0, expanded: false, activeOlder: false };
  const cut = finished.length - limit;
  const activeOlder = activeKey !== null && finished.slice(0, cut).some((c) => c.key === activeKey);
  if (showAll || activeOlder) return { shown: finished, hidden: 0, expanded: true, activeOlder };
  return { shown: finished.slice(cut), hidden: cut, expanded: false, activeOlder: false };
}

export type RailTip = { text: string; x: number; y: number };

export type RailTipFor = (text: string) => {
  "aria-label": string;
  onMouseEnter: (e: MouseEvent<HTMLElement>) => void;
  onMouseLeave: () => void;
};

/** Tooltip state for scrollable icon rails, drawn fixed beside the hovered item. */
export function useRailTip() {
  const [tip, setTip] = useState<RailTip | null>(null);
  const clearTip = useCallback(() => setTip(null), []);
  const tipFor = useCallback<RailTipFor>(
    (text) => ({
      "aria-label": text,
      onMouseEnter: (e: MouseEvent<HTMLElement>) => {
        const r = e.currentTarget.getBoundingClientRect();
        setTip({ text, x: r.right + 8, y: r.top + r.height / 2 });
      },
      onMouseLeave: () => setTip(null),
    }),
    [],
  );
  return { tip, tipFor, clearTip };
}

export function RailTooltip({ tip }: { tip: RailTip | null }) {
  if (!tip) return null;
  return (
    <div className="rail-tip" style={{ left: tip.x, top: tip.y }} role="tooltip">
      {tip.text}
    </div>
  );
}

export interface RailChatsProps {
  workspace: string;
  sessions: ListedSession[];
  teams?: Team[];
  activeKey: string | null;
  permissions: Pick<PermissionRequest, "agentId" | "sessionId">[];
  tipFor: RailTipFor;
  onActivate: (key: string) => void;
  /** Given: right-clicking a conversation offers to delete it. */
  onCloseSession?: (key: string) => void;
  onNewChat: (workspace?: string) => void;
}

const CHAT_MENU: ContextMenuSection<"delete">[] = [
  { id: "main", items: [{ id: "delete", label: "대화 삭제…", danger: true }] },
];

/** Icon-only conversation and task list shared by simple-mode `Rail` and Pro-mode `ProActivityBar`. */
export const RailChats = memo(function RailChats(p: RailChatsProps) {
  const contextTeams = useContext(TeamsContext);
  const teams = p.teams ?? contextTeams;
  const waiting = useMemo(
    () => new Set(p.permissions.map((r) => sessionKey(r.agentId, r.sessionId))),
    [p.permissions],
  );
  // Leads whose finished tasks are unfolded.
  const [showDone, setShowDone] = useState<Record<string, boolean>>({});
  // Leads whose older finished tasks (beyond the recent few) are unfolded too.
  const [showAllDone, setShowAllDone] = useState<Record<string, boolean>>({});
  const [menu, setMenu] = useState<{ key: string; x: number; y: number } | null>(null);
  const chats = p.sessions
    .filter(
      (s) => s.cwd === p.workspace && !s.draft && !(s.parent && p.sessions.some((l) => l.key === s.parent!.key)),
    )
    .sort((a, b) => b.updatedAt - a.updatedAt);

  return (
    <div className="rail-chats">
      {chats.length === 0 && (
        <button
          type="button"
          className="icon-btn rail-chat"
          onClick={() => p.onNewChat(p.workspace)}
          {...p.tipFor("이 폴더에서 새 대화")}
        >
          <SquarePen size={15} />
        </button>
      )}
      {chats.map((c) => {
        const Icon = c.lead ? Workflow : MessageSquare;
        const { active, finished } = splitTasks(
          c,
          p.sessions.filter((s) => s.parent?.key === c.key).sort((a, b) => a.createdAt - b.createdAt),
          waiting,
        );
        const doneOpen = showDone[c.key] || finished.some((f) => f.key === p.activeKey);
        const recent = recentFinished(finished, !!showAllDone[c.key], p.activeKey);
        const dot = (t: ListedSession, done: boolean) => (
          <button
            key={t.key}
            type="button"
            className={`rail-task ${done ? "done" : ""} ${t.key === p.activeKey ? "active" : ""}`}
            onClick={() => p.onActivate(t.key)}
            {...p.tipFor(taskLabel(c, t, waiting, teams))}
          >
            <span className={`dot task-dot ${taskTone(c, t, waiting)}`} />
          </button>
        );
        return (
          <Fragment key={c.key}>
            <button
              type="button"
              className={`rail-chat ${c.key === p.activeKey ? "active" : ""} ${c.lead ? "lead" : ""}`}
              onClick={() => p.onActivate(c.key)}
              onContextMenu={
                p.onCloseSession &&
                ((e) => {
                  e.preventDefault();
                  setMenu({ key: c.key, x: e.clientX, y: e.clientY });
                })
              }
              {...p.tipFor(c.lead ? `${c.title} · 총괄` : c.title)}
            >
              <Icon size={15} />
              {waiting.has(c.key) ? (
                <span className="rail-badge waiting" />
              ) : (
                c.busy && <span className="rail-badge busy" />
              )}
            </button>
            {active.map((t) => dot(t, false))}
            {finished.length > 0 && (
              <button
                type="button"
                className="rail-task rail-done-toggle"
                aria-expanded={doneOpen}
                onClick={() => {
                  // Folding away the task being viewed goes back to its lead.
                  if (doneOpen && finished.some((f) => f.key === p.activeKey)) p.onActivate(c.key);
                  setShowDone((o) => ({ ...o, [c.key]: !doneOpen }));
                }}
                {...p.tipFor(`완료된 작업 ${finished.length}개 ${doneOpen ? "접기" : "펼치기"}`)}
              >
                {doneOpen ? <ChevronUp size={13} /> : <ChevronDown size={13} />}
              </button>
            )}
            {doneOpen && recent.shown.map((t) => dot(t, true))}
            {doneOpen && finished.length > RECENT_DONE_LIMIT && (
              <button
                type="button"
                className="rail-task rail-done-toggle"
                aria-expanded={recent.expanded}
                onClick={() => {
                  if (recent.expanded) {
                    // Folding away an older task being viewed goes back to its lead.
                    if (recent.activeOlder) p.onActivate(c.key);
                    setShowAllDone((o) => ({ ...o, [c.key]: false }));
                  } else {
                    setShowAllDone((o) => ({ ...o, [c.key]: true }));
                  }
                }}
                {...p.tipFor(recent.expanded ? "이전 작업 접기" : `이전 작업 ${recent.hidden}개 더 보기`)}
              >
                <MoreHorizontal size={13} />
              </button>
            )}
          </Fragment>
        );
      })}
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          sections={CHAT_MENU}
          ariaLabel="대화 메뉴"
          onSelect={() => p.onCloseSession?.(menu.key)}
          onClose={() => setMenu(null)}
        />
      )}
    </div>
  );
});

export const Rail = memo(function Rail(p: RailProps) {
  const waiting = new Set(p.permissions.map((r) => sessionKey(r.agentId, r.sessionId)));
  // Workspaces whose chats are unfolded under their letter (simple mode rail only).
  const [open, setOpen] = useState<Record<string, boolean>>(() => (p.workspace ? { [p.workspace]: true } : {}));
  // The rail scrolls, which would clip a CSS tooltip, so draw one fixed beside the hovered item.
  const { tip, tipFor, clearTip } = useRailTip();

  return (
    <aside className="sidebar rail" onScroll={clearTip}>
      <div className="rail-top" data-tauri-drag-region>
        <button className="rail-logo" onClick={p.onToggleRail} {...tipFor("사이드바 펼치기")}>
          <img src={logo} alt="" />
          <PanelLeftOpen size={18} className="rail-logo-hover" />
        </button>
      </div>
      <button className="icon-btn rail-btn" onClick={() => p.onNewChat()} {...tipFor("새 대화")}>
        <SquarePen size={18} />
      </button>

      <div className="rail-divider" />

      <nav className="rail-workspaces" onScroll={clearTip}>
        {p.workspaces.map((ws) => {
          const all = p.sessions.filter((s) => s.cwd === ws);
          const flag = all.some((s) => waiting.has(s.key)) ? "waiting" : all.some((s) => s.busy) ? "busy" : null;
          const name = baseName(ws);
          const isOpen = !!open[ws];
          return (
            <div key={ws} className={`rail-group ${isOpen ? "open" : ""}`}>
              <button
                className={`rail-ws ${ws === p.workspace ? "selected" : ""} ${p.missing.includes(ws) ? "missing" : ""}`}
                aria-expanded={isOpen}
                onClick={() => {
                  p.onSelectWorkspace(ws);
                  setOpen((o) => ({ ...o, [ws]: !o[ws] }));
                }}
                {...tipFor(p.missing.includes(ws) ? `${name} · 폴더를 찾을 수 없어요` : name)}
              >
                {name.charAt(0).toUpperCase()}
                {flag && !isOpen && <span className={`rail-badge ${flag}`} />}
              </button>
              {isOpen && (
                <RailChats
                  workspace={ws}
                  sessions={p.sessions}
                  teams={p.teams}
                  activeKey={p.activeKey}
                  permissions={p.permissions}
                  tipFor={tipFor}
                  onActivate={p.onActivate}
                  onNewChat={p.onNewChat}
                />
              )}
            </div>
          );
        })}
        <button className="icon-btn rail-btn" onClick={p.onAddWorkspace} {...tipFor("폴더 추가")}>
          <FolderPlus size={18} />
        </button>
      </nav>

      <button className="icon-btn rail-btn" onClick={p.onOpenSettings} {...tipFor("설정")}>
        <Settings size={18} />
      </button>
      <RailTooltip tip={tip} />
    </aside>
  );
});
