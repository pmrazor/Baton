/**
 * Decides when conversations are written to disk. A save writes the whole
 * transcript, so a running conversation is saved at most every few seconds and
 * an idle one shortly after it changed. One operation at a time per
 * conversation: a save never overlaps another save or the file's deletion.
 */

/** Delay after an idle conversation changed, or its turn ended. */
export const IDLE_SAVE_MS = 800;
/** Least time between two saves of a conversation that is responding. */
export const BUSY_SAVE_MS = 5000;

export interface SaverClock {
  now: () => number;
  setTimer: (fn: () => void, ms: number) => unknown;
  clearTimer: (id: unknown) => void;
}

const systemClock: SaverClock = {
  // Monotonic: a corrected system clock must not postpone saves.
  now: () => performance.now(),
  setTimer: (fn, ms) => setTimeout(fn, ms),
  clearTimer: (id) => clearTimeout(id as ReturnType<typeof setTimeout>),
};

interface Entry<S> {
  /** Version last handed to `save` or read from disk. */
  done?: S;
  /** Newer version waiting to be saved. */
  waiting?: S;
  /** When the waiting changes began; restarts when the turn ends. */
  dirtySince: number;
  /** Folder to save into; null while there is none (its project is gone). */
  home: string | null;
  lastStart: number;
  timer: { id: unknown; due: number } | null;
  /** The save or deletion in progress (deletions queue behind it). */
  op: Promise<void> | null;
}

export class SessionSaver<S extends { key: string; busy: boolean }> {
  private entries = new Map<string, Entry<S>>();
  /** Deleted conversations the caller's list may still hold for a moment. */
  private removed = new Set<string>();
  private paused = 0;

  constructor(
    private save: (home: string, session: S) => Promise<unknown>,
    private onError: (error: unknown) => void = () => {},
    private clock: SaverClock = systemClock,
  ) {}

  /** This version came from disk. Drops a waiting save; the next `sync` decides again. */
  loaded(session: S) {
    const e = this.entry(session.key);
    this.drop(e);
    e.done = session;
  }

  /** Call with every conversation worth saving whenever they, or their folders, change. */
  sync(sessions: readonly S[], homeOf: (session: S) => string | null) {
    const present = new Set<string>();
    for (const s of sessions) {
      present.add(s.key);
      if (this.removed.has(s.key)) continue;
      const e = this.entry(s.key);
      if (s === e.done) {
        this.drop(e);
        continue;
      }
      if (s !== e.waiting) {
        const turnEnded = !!(e.waiting ?? e.done)?.busy && !s.busy;
        if (!e.waiting || turnEnded) e.dirtySince = this.clock.now();
        e.waiting = s;
      }
      e.home = homeOf(s);
      this.arm(e);
    }
    for (const [key, e] of this.entries) if (!present.has(key)) this.drop(e);
    for (const key of this.removed) if (!present.has(key)) this.removed.delete(key);
  }

  /** Forget a conversation: cancel its waiting save, let a running one finish, then run `del`. */
  remove(key: string, del: () => Promise<unknown>): Promise<void> {
    const e = this.entry(key);
    this.drop(e);
    e.done = undefined;
    this.removed.add(key);
    return this.run(e, del);
  }

  /** Run `fn` with no save in progress and none starting until it is done. */
  async whilePaused<T>(fn: () => Promise<T>): Promise<T> {
    this.paused++;
    try {
      await Promise.all([...this.entries.values()].map((e) => e.op));
      return await fn();
    } finally {
      this.paused--;
      for (const e of this.entries.values()) this.arm(e);
    }
  }

  /** Stop all timers; a later `sync` starts them again. */
  dispose() {
    for (const e of this.entries.values()) this.disarm(e);
  }

  private entry(key: string): Entry<S> {
    let e = this.entries.get(key);
    if (!e) {
      e = { dirtySince: 0, home: null, lastStart: -Infinity, timer: null, op: null };
      this.entries.set(key, e);
    }
    return e;
  }

  private drop(e: Entry<S>) {
    e.waiting = undefined;
    this.disarm(e);
  }

  private disarm(e: Entry<S>) {
    if (e.timer) this.clock.clearTimer(e.timer.id);
    e.timer = null;
  }

  /** Schedule the waiting version. During an operation nothing is scheduled: `run` arms it afterwards. */
  private arm(e: Entry<S>) {
    if (!e.waiting || e.home === null || e.op || this.paused > 0) return this.disarm(e);
    const soon = e.dirtySince + IDLE_SAVE_MS;
    const due = e.waiting.busy ? Math.max(soon, e.lastStart + BUSY_SAVE_MS) : soon;
    if (e.timer?.due === due) return;
    this.disarm(e);
    const id = this.clock.setTimer(() => {
      e.timer = null;
      this.start(e);
    }, Math.max(0, due - this.clock.now()));
    e.timer = { id, due };
  }

  private start(e: Entry<S>) {
    const { waiting, home } = e;
    if (!waiting || home === null) return;
    // Marked before it is written: a failed save is retried with the next change, not in a loop.
    e.done = waiting;
    e.waiting = undefined;
    e.lastStart = this.clock.now();
    void this.run(e, () => this.save(home, waiting));
  }

  /** Run `fn` after the operation in progress, then schedule whatever changed meanwhile. */
  private run(e: Entry<S>, fn: () => Promise<unknown>): Promise<void> {
    const op: Promise<void> = Promise.resolve(e.op)
      .then(fn)
      .catch((error) => this.onError(error))
      .then(() => {
        if (e.op !== op) return;
        e.op = null;
        this.arm(e);
      });
    e.op = op;
    return op;
  }
}
