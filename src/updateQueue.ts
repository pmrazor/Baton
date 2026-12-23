/**
 * Batches streamed agent updates so the UI renders at most once per frame.
 * Anything else that changes state goes through `dispatch`, which applies the
 * waiting updates first, so the order of events is kept.
 */

/** requestAnimationFrame doesn't run while the window is hidden; a timer steps in. */
export const FRAME_FALLBACK_MS = 100;

export interface FrameScheduler {
  requestFrame: (fn: () => void) => number;
  cancelFrame: (id: number) => void;
  setTimer: (fn: () => void, ms: number) => number;
  clearTimer: (id: number) => void;
}

export const browserScheduler: FrameScheduler = {
  requestFrame: (fn) => window.requestAnimationFrame(fn),
  cancelFrame: (id) => window.cancelAnimationFrame(id),
  setTimer: (fn, ms) => window.setTimeout(fn, ms),
  clearTimer: (id) => window.clearTimeout(id),
};

export interface UpdateQueue<U, A> {
  /** Queue an update for the next frame. */
  push: (update: U) => void;
  /** Apply waiting updates, then this action. */
  dispatch: (action: A) => void;
  /** Apply waiting updates now. */
  flush: () => void;
  /** Drop waiting updates and stop the scheduled flush (a later push starts over). */
  dispose: () => void;
}

export function createUpdateQueue<U, A>(
  apply: { updates: (updates: U[]) => void; action: (action: A) => void },
  scheduler: FrameScheduler = browserScheduler,
): UpdateQueue<U, A> {
  let queue: U[] = [];
  let scheduled: { frame: number; timer: number } | null = null;

  const unschedule = () => {
    if (!scheduled) return;
    scheduler.cancelFrame(scheduled.frame);
    scheduler.clearTimer(scheduled.timer);
    scheduled = null;
  };

  const flush = () => {
    unschedule();
    if (queue.length === 0) return;
    const updates = queue;
    queue = [];
    apply.updates(updates);
  };

  return {
    push: (update) => {
      queue.push(update);
      // Whichever comes first flushes and cancels the other.
      scheduled ??= { frame: scheduler.requestFrame(flush), timer: scheduler.setTimer(flush, FRAME_FALLBACK_MS) };
    },
    dispatch: (action) => {
      flush();
      apply.action(action);
    },
    flush,
    dispose: () => {
      unschedule();
      queue = [];
    },
  };
}
