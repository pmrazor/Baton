import type { ProPanelTab, ProViewId } from "./components/proLayoutState";

/** Lets deep components (chat messages, command palette) ask the app shell to show the code editor. */
type Listener = () => void;

const listeners = new Set<Listener>();

export function onOpenRequest(fn: Listener): () => void {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}

export function requestOpenCode(): void {
  for (const fn of [...listeners]) fn();
}

export type ProAction =
  | { type: "openCode" }
  | { type: "openChat"; key?: string }
  | { type: "openView"; view: ProViewId }
  | { type: "toggleSidebar" }
  | { type: "openPanel"; tab: ProPanelTab }
  | { type: "togglePanel" }
  | { type: "navBack" }
  | { type: "navForward" };

type ProActionListener = (action: ProAction) => void;

const proActionListeners = new Set<ProActionListener>();
let pendingActions: ProAction[] = [];

export function onProAction(fn: ProActionListener): () => void {
  proActionListeners.add(fn);
  if (pendingActions.length > 0) {
    const queued = pendingActions;
    pendingActions = [];
    for (const action of queued) fn(action);
  }
  return () => {
    proActionListeners.delete(fn);
  };
}

export function requestProAction(action: ProAction): void {
  if (proActionListeners.size === 0) {
    pendingActions.push(action);
    return;
  }
  for (const fn of [...proActionListeners]) fn(action);
}
