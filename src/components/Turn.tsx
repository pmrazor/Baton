import { memo, useEffect, useState } from "react";
import { Atom, ChevronRight } from "lucide-react";
import type { AgentInfo, ChatItem, ElicitationRequest, PermissionRequest, TaskInfo } from "../types";
import { reuseArray } from "../stable";
import type { Answers } from "./questionForm";
import { ChatItemView, Md, PlanView, ThoughtRow, ToolRow } from "./Messages";
import TaskCard from "./TaskCard";

/** What starts a turn: the user's message, or a lead's instruction to a task. */
type UserItem = Extract<ChatItem, { kind: "user" | "brief" }>;

export interface TurnGroup {
  key: string;
  user: UserItem | null;
  /** Thoughts, tool calls, plans and interim text before the answer. */
  process: ChatItem[];
  /** The trailing assistant message, shown outside the process group. */
  answer: ChatItem | null;
  /** Notices (errors, "중단됨") stay visible after the answer. */
  notices: ChatItem[];
  /** Context compactions, shown right under the message that triggered them. */
  markers: ChatItem[];
}

/** Split a transcript into turns, each starting at a user message. */
export function groupTurns(items: ChatItem[]): TurnGroup[] {
  const turns: TurnGroup[] = [];
  let rest: ChatItem[] = [];
  let user: UserItem | null = null;

  const flush = () => {
    if (!user && rest.length === 0) return;
    const notices = rest.filter((i) => i.kind === "notice");
    const markers = rest.filter((i) => i.kind === "compaction");
    const body = rest.filter((i) => i.kind !== "notice" && i.kind !== "compaction");
    const last = body.at(-1);
    const answer = last?.kind === "assistant" ? last : null;
    turns.push({
      key: user?.id ?? `pre-${rest[0]?.id}`,
      user,
      process: answer ? body.slice(0, -1) : body,
      answer,
      notices,
      markers,
    });
  };

  for (const item of items) {
    if (item.kind === "user" || item.kind === "brief") {
      flush();
      user = item;
      rest = [];
    } else {
      rest.push(item);
    }
  }
  flush();
  return turns;
}

/**
 * Reuse the previous render's turns where nothing changed, so memoised views
 * skip them. A turn whose answer is streaming still keeps its other parts.
 */
export function reuseTurns(prev: TurnGroup[], next: TurnGroup[]): TurnGroup[] {
  const byKey = new Map(prev.map((t) => [t.key, t]));
  const turns = next.map((t) => {
    const old = byKey.get(t.key);
    if (!old) return t;
    const process = reuseArray(old.process, t.process);
    const notices = reuseArray(old.notices, t.notices);
    const markers = reuseArray(old.markers, t.markers);
    const same =
      old.user === t.user &&
      old.answer === t.answer &&
      old.process === process &&
      old.notices === notices &&
      old.markers === markers;
    return same ? old : { ...t, process, notices, markers };
  });
  return reuseArray(prev, turns);
}

/**
 * The tasks each turn started, keyed by turn. Tasks without a turn belong to
 * the first one. Lists with the same tasks as in `prev` are reused.
 */
export function tasksByTurn(
  turns: TurnGroup[],
  tasks: TaskInfo[] | undefined,
  prev?: Map<string, TaskInfo[]>,
): Map<string, TaskInfo[]> {
  const out = new Map<string, TaskInfo[]>();
  if (!tasks?.length) return out;
  turns.forEach((turn, i) => {
    const own = tasks.filter((t) => t.turnId === turn.user?.id || (i === 0 && !t.turnId));
    if (own.length > 0) out.set(turn.key, reuseArray(prev?.get(turn.key), own));
  });
  return out;
}

function fmtDuration(ms: number) {
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(1)}초`;
  return `${Math.floor(s / 60)}분 ${Math.round(s % 60)}초`;
}

interface TurnProps {
  turn: TurnGroup;
  running: boolean;
  isLast: boolean;
  /** Tasks the lead created during this turn (agent mode). */
  tasks?: TaskInfo[];
  agents?: AgentInfo[];
  permissions?: PermissionRequest[];
  onOpen?: (sessionKey: string) => void;
  onPermission?: (key: string, optionId: string | null) => void;
  elicitations?: ElicitationRequest[];
  onQuestion?: (request: ElicitationRequest, answers: Answers | null) => void;
  onMerge?: (taskId: string, files?: string[]) => Promise<unknown> | void;
  onDiscard?: (taskId: string) => void;
  onOpenTaskDiff?: (hash: string, path: string) => void;
  /** The lead conversation is responding. */
  leadBusy?: boolean;
  /** Item id being revealed from search; expands collapsed process group if needed. */
  revealItemId?: string | null;
}

// Stable defaults: fresh ones would defeat the memoised TaskCard.
const NOOP = () => {};
const NO_AGENTS: AgentInfo[] = [];
const NO_PERMISSIONS: PermissionRequest[] = [];
const NO_QUESTIONS: ElicitationRequest[] = [];

export const TurnView = memo(function TurnView(p: TurnProps) {
  const { turn, running, isLast, tasks, agents, permissions, onOpen, onPermission, revealItemId } = p;
  return (
    <>
      {turn.user && <ChatItemView item={turn.user} isLast={false} />}
      {turn.markers.map((m) => (
        <ChatItemView key={m.id} item={m} isLast={false} />
      ))}
      {turn.process.length > 0 && (
        <ProcessGroup
          steps={turn.process}
          running={running}
          streaming={running && !turn.answer}
          startedAt={turn.user?.startedAt}
          durationMs={turn.user?.durationMs}
          revealItemId={revealItemId}
        />
      )}
      {tasks && tasks.length > 0 && (
        <TaskCard
          tasks={tasks}
          agents={agents ?? NO_AGENTS}
          permissions={permissions ?? NO_PERMISSIONS}
          onOpen={onOpen ?? NOOP}
          onPermission={onPermission ?? NOOP}
          elicitations={p.elicitations ?? NO_QUESTIONS}
          onQuestion={p.onQuestion ?? NOOP}
          onMerge={p.onMerge ?? NOOP}
          onDiscard={p.onDiscard ?? NOOP}
          onOpenDiff={p.onOpenTaskDiff}
          leadBusy={!!p.leadBusy}
        />
      )}
      {turn.answer && <ChatItemView item={turn.answer} isLast={isLast && !running} />}
      {turn.notices.map((n) => (
        <ChatItemView key={n.id} item={n} isLast={false} onOpenSession={onOpen} />
      ))}
    </>
  );
});

/** "작업 중 · 12.3초", ticking on its own so the steps below don't re-render with it. */
function RunningLabel({ startedAt }: { startedAt?: number }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 100);
    return () => clearInterval(timer);
  }, []);
  return <>{`작업 중${startedAt ? ` · ${fmtDuration(now - startedAt)}` : ""}`}</>;
}

const ProcessGroup = memo(function ProcessGroup(p: {
  steps: ChatItem[];
  running: boolean;
  /** Running and no answer yet: the last step is what the agent is doing now. */
  streaming: boolean;
  startedAt?: number;
  durationMs?: number;
  revealItemId?: string | null;
}) {
  // Follows the turn (open while running, folded when done) until the user toggles it.
  const [userOpen, setUserOpen] = useState<boolean | null>(null);
  const hasReveal = Boolean(p.revealItemId && p.steps.some((s) => s.id === p.revealItemId));
  useEffect(() => {
    if (hasReveal) setUserOpen(true);
  }, [hasReveal, p.revealItemId]);
  const open = userOpen ?? (p.running || hasReveal);
  const doneLabel = p.durationMs !== undefined ? `${fmtDuration(p.durationMs)} 동안 작업` : "작업 과정";

  return (
    <div className={`process ${open ? "open" : ""} ${p.running ? "running" : ""}`}>
      <button className="process-head" onClick={() => setUserOpen(!open)}>
        <Atom size={15} className="process-icon" />
        <span>{p.running ? <RunningLabel startedAt={p.startedAt} /> : doneLabel}</span>
        <ChevronRight size={14} className="trace-chev" />
      </button>
      {open && (
        <div className="process-body">
          {p.steps.map((step, i) => (
            <Step key={step.id} item={step} live={p.streaming && i === p.steps.length - 1} />
          ))}
        </div>
      )}
    </div>
  );
});

const Step = memo(function Step({ item, live }: { item: ChatItem; live: boolean }) {
  switch (item.kind) {
    case "thought":
      return <ThoughtRow text={item.text} live={live} />;
    case "tool":
      return <ToolRow item={item} />;
    case "plan":
      return <PlanView entries={item.entries} />;
    case "assistant":
      return (
        <div className="process-note" data-item-id={item.id}>
          <Md text={item.text} />
        </div>
      );
    default:
      return <ChatItemView item={item} isLast={false} />;
  }
});
