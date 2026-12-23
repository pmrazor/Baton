/** Pure tab navigation history helper for Pro mode (chat tabs and file tabs). */

export const MAX_PRO_HISTORY = 50;

export type ProHistoryEntry =
  | { readonly kind: "chat"; readonly key: string }
  | { readonly kind: "file"; readonly root: string; readonly tabId: string };

export interface ProHistoryState {
  readonly entries: readonly ProHistoryEntry[];
  readonly index: number;
}

export const EMPTY_PRO_HISTORY: ProHistoryState = { entries: [], index: -1 };

export function sameHistoryEntry(
  a: ProHistoryEntry | null | undefined,
  b: ProHistoryEntry | null | undefined,
): boolean {
  if (!a || !b) return false;
  if (a.kind !== b.kind) return false;
  if (a.kind === "chat" && b.kind === "chat") return a.key === b.key;
  if (a.kind === "file" && b.kind === "file") return a.root === b.root && a.tabId === b.tabId;
  return false;
}

/**
 * Push a newly activated tab onto history:
 * - No-op if it matches the current entry (prevents consecutive duplicates and
 *   keeps reactive sync after back/forward from truncating forward entries).
 * - Otherwise truncates forward entries, appends, and caps length at `max`.
 */
export function pushHistory(
  state: ProHistoryState,
  entry: ProHistoryEntry,
  max = MAX_PRO_HISTORY,
): ProHistoryState {
  if (max <= 0) return EMPTY_PRO_HISTORY;
  if (state.index >= 0 && state.index < state.entries.length && sameHistoryEntry(state.entries[state.index], entry)) {
    return state;
  }
  const head = state.index >= 0 ? state.entries.slice(0, state.index + 1) : [];
  if (sameHistoryEntry(head.at(-1), entry)) {
    return head.length === state.entries.length && state.index === head.length - 1
      ? state
      : { entries: head, index: head.length - 1 };
  }
  const next = [...head, entry];
  const trimmed = next.length > max ? next.slice(next.length - max) : next;
  return { entries: trimmed, index: trimmed.length - 1 };
}

function findBackIndex(state: ProHistoryState, isValid: (entry: ProHistoryEntry) => boolean): number {
  for (let i = state.index - 1; i >= 0; i--) {
    if (isValid(state.entries[i])) return i;
  }
  return -1;
}

function findForwardIndex(state: ProHistoryState, isValid: (entry: ProHistoryEntry) => boolean): number {
  for (let i = state.index + 1; i < state.entries.length; i++) {
    if (isValid(state.entries[i])) return i;
  }
  return -1;
}

export function canGoBack(state: ProHistoryState, isValid: (entry: ProHistoryEntry) => boolean): boolean {
  return findBackIndex(state, isValid) >= 0;
}

export function canGoForward(state: ProHistoryState, isValid: (entry: ProHistoryEntry) => boolean): boolean {
  return findForwardIndex(state, isValid) >= 0;
}

export function goBack(
  state: ProHistoryState,
  isValid: (entry: ProHistoryEntry) => boolean,
): { state: ProHistoryState; entry: ProHistoryEntry | null } {
  const idx = findBackIndex(state, isValid);
  if (idx < 0) return { state, entry: null };
  return { state: { entries: state.entries, index: idx }, entry: state.entries[idx] };
}

export function goForward(
  state: ProHistoryState,
  isValid: (entry: ProHistoryEntry) => boolean,
): { state: ProHistoryState; entry: ProHistoryEntry | null } {
  const idx = findForwardIndex(state, isValid);
  if (idx < 0) return { state, entry: null };
  return { state: { entries: state.entries, index: idx }, entry: state.entries[idx] };
}

/** Rewrite chat history entries when a conversation is rekeyed. */
export function rekeyHistory(state: ProHistoryState, oldKey: string, newKey: string): ProHistoryState {
  if (!oldKey || !newKey || oldKey === newKey) return state;
  let changed = false;
  const entries = state.entries.map((entry) => {
    if (entry.kind === "chat" && entry.key === oldKey) {
      changed = true;
      return { kind: "chat" as const, key: newKey };
    }
    return entry;
  });
  return changed ? { entries, index: state.index } : state;
}
