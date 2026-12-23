import { describe, expect, it } from "vitest";
import { createUpdateQueue, FRAME_FALLBACK_MS, type FrameScheduler } from "./updateQueue";

/** Frames and timers that only run when told to. */
function setup() {
  let id = 0;
  const frames = new Map<number, () => void>();
  const timers = new Map<number, { fn: () => void; ms: number }>();
  const scheduler: FrameScheduler = {
    requestFrame: (fn) => (frames.set(++id, fn), id),
    cancelFrame: (i) => void frames.delete(i),
    setTimer: (fn, ms) => (timers.set(++id, { fn, ms }), id),
    clearTimer: (i) => void timers.delete(i),
  };
  const log: unknown[] = [];
  const queue = createUpdateQueue<string, string>(
    { updates: (u) => log.push(u), action: (a) => log.push(a) },
    scheduler,
  );
  const frame = () => {
    const due = [...frames.values()];
    frames.clear();
    due.forEach((fn) => fn());
  };
  return { queue, log, frames, timers, frame };
}

describe("createUpdateQueue", () => {
  it("applies everything queued in a frame once, in order", () => {
    const t = setup();
    t.queue.push("a");
    t.queue.push("b");
    t.queue.push("c");
    expect(t.log).toEqual([]);
    expect(t.frames.size).toBe(1);
    t.frame();
    expect(t.log).toEqual([["a", "b", "c"]]);
    // The fallback timer is gone too, so nothing flushes a second time.
    expect(t.timers.size).toBe(0);
    t.frame();
    t.queue.flush();
    expect(t.log).toHaveLength(1);
  });

  it("schedules again after a flush", () => {
    const t = setup();
    t.queue.push("a");
    t.frame();
    t.queue.push("b");
    t.frame();
    expect(t.log).toEqual([["a"], ["b"]]);
  });

  it("applies waiting updates before any other action", () => {
    const t = setup();
    t.queue.push("a");
    t.queue.push("b");
    t.queue.dispatch("done");
    t.queue.push("c");
    t.frame();
    expect(t.log).toEqual([["a", "b"], "done", ["c"]]);
  });

  it("passes an action straight through when nothing waits", () => {
    const t = setup();
    t.queue.dispatch("x");
    expect(t.log).toEqual(["x"]);
  });

  it("falls back to a timer when frames don't run (hidden window)", () => {
    const t = setup();
    t.queue.push("a");
    t.queue.push("b");
    const [timer] = t.timers.values();
    expect(t.timers.size).toBe(1);
    expect(timer.ms).toBe(FRAME_FALLBACK_MS);
    timer.fn();
    expect(t.log).toEqual([["a", "b"]]);
    expect(t.frames.size).toBe(0);
  });

  it("keeps updates pushed while flushing for the next frame", () => {
    const t = setup();
    const seen: string[][] = [];
    const queue = createUpdateQueue<string, never>(
      {
        updates: (u) => {
          seen.push(u);
          if (u[0] === "a") queue.push("b");
        },
        action: () => {},
      },
      { requestFrame: () => 1, cancelFrame: () => {}, setTimer: () => 2, clearTimer: () => {} },
    );
    queue.push("a");
    queue.flush();
    expect(seen).toEqual([["a"]]);
    queue.flush();
    expect(seen).toEqual([["a"], ["b"]]);
    expect(t.log).toEqual([]);
  });

  it("drops waiting updates when disposed", () => {
    const t = setup();
    t.queue.push("a");
    t.queue.dispose();
    expect(t.frames.size).toBe(0);
    expect(t.timers.size).toBe(0);
    t.queue.flush();
    expect(t.log).toEqual([]);
    // React StrictMode disposes once and carries on with the same queue.
    t.queue.push("b");
    t.frame();
    expect(t.log).toEqual([["b"]]);
  });
});
