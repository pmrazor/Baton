import { describe, expect, it } from "vitest";
import { BUSY_SAVE_MS, IDLE_SAVE_MS, SessionSaver, type SaverClock } from "./sessionSaver";

interface S {
  key: string;
  busy: boolean;
  v: number;
}

/** Let promise chains settle. */
const settle = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};

function setup() {
  let now = 1_000_000;
  let id = 0;
  const timers = new Map<number, { fn: () => void; at: number }>();
  const clock: SaverClock = {
    now: () => now,
    setTimer: (fn, ms) => (timers.set(++id, { fn, at: now + ms }), id),
    clearTimer: (i) => void timers.delete(i as number),
  };
  const log: string[] = [];
  const errors: unknown[] = [];
  /** While set, saves hang until released with `finish`. */
  const t = {
    hold: false,
    fail: false,
    home: "/w" as string | null,
    pending: [] as (() => void)[],
    running: 0,
    maxRunning: 0,
  };
  const saver = new SessionSaver<S>(
    async (home, s) => {
      log.push(`${home} ${s.key} ${s.v} @${now - 1_000_000}`);
      t.running++;
      t.maxRunning = Math.max(t.maxRunning, t.running);
      if (t.hold) await new Promise<void>((r) => t.pending.push(r));
      t.running--;
      if (t.fail) throw new Error("disk full");
    },
    (e) => errors.push(e),
    clock,
  );
  const advance = async (ms: number) => {
    const end = now + ms;
    for (;;) {
      const next = [...timers].filter(([, x]) => x.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
      if (!next) break;
      now = Math.max(now, next[1].at);
      timers.delete(next[0]);
      next[1].fn();
      await settle();
    }
    now = end;
    await settle();
  };
  const sync = (...list: S[]) => saver.sync(list, () => t.home);
  const finish = async () => {
    t.pending.splice(0).forEach((r) => r());
    await settle();
  };
  return { t, saver, sync, advance, finish, log, errors, timers };
}

const s = (v: number, busy = false, key = "a"): S => ({ key, busy, v });

describe("SessionSaver", () => {
  it("saves an idle conversation shortly after it changed, once", async () => {
    const x = setup();
    x.sync(s(1));
    await x.advance(IDLE_SAVE_MS - 1);
    expect(x.log).toEqual([]);
    await x.advance(1);
    expect(x.log).toEqual(["/w a 1 @800"]);
    await x.advance(60_000);
    expect(x.log).toHaveLength(1);
  });

  it("doesn't save what was just read from disk", async () => {
    const x = setup();
    const a = s(1);
    x.saver.loaded(a);
    x.sync(a);
    await x.advance(10_000);
    expect(x.log).toEqual([]);
  });

  it("saves during continuous streaming, at most every 5 s", async () => {
    const x = setup();
    for (let v = 1; v <= 1200; v++) {
      x.sync(s(v, true));
      await x.advance(10);
    }
    expect(x.log.map((l) => Number(l.split("@")[1]))).toEqual([IDLE_SAVE_MS, IDLE_SAVE_MS + BUSY_SAVE_MS, IDLE_SAVE_MS + 2 * BUSY_SAVE_MS]);
  });

  it("saves the final version soon after the turn ends", async () => {
    const x = setup();
    x.sync(s(1, true));
    await x.advance(1000); // saved at 800
    x.sync(s(2, true)); // would wait until 5800
    await x.advance(500);
    x.sync(s(3, false));
    await x.advance(IDLE_SAVE_MS);
    expect(x.log).toEqual(["/w a 1 @800", "/w a 3 @2300"]);
  });

  it("never overlaps saves and writes the latest version afterwards", async () => {
    const x = setup();
    x.t.hold = true;
    x.sync(s(1));
    await x.advance(IDLE_SAVE_MS);
    x.sync(s(2));
    await x.advance(3000);
    x.sync(s(3));
    await x.advance(3000);
    expect(x.log).toHaveLength(1);
    await x.finish();
    await x.advance(0);
    expect(x.log.map((l) => l.split(" @")[0])).toEqual(["/w a 1", "/w a 3"]);
    expect(x.t.maxRunning).toBe(1);
    await x.finish();
    await x.advance(10_000);
    expect(x.log).toHaveLength(2);
  });

  it("saves different conversations independently", async () => {
    const x = setup();
    x.t.hold = true;
    x.sync(s(1), s(1, false, "b"));
    await x.advance(IDLE_SAVE_MS);
    expect(x.log).toHaveLength(2);
  });

  it("retries a failed save with the next change, not before", async () => {
    const x = setup();
    x.t.fail = true;
    x.sync(s(1));
    await x.advance(IDLE_SAVE_MS);
    expect(x.errors).toHaveLength(1);
    x.sync(s(1, false, "b")); // drops "a"; only b saves
    x.t.fail = false;
    const a2 = s(2);
    await x.advance(10_000);
    expect(x.log.filter((l) => l.includes(" a "))).toHaveLength(1);
    x.sync(a2);
    await x.advance(IDLE_SAVE_MS);
    expect(x.log.at(-1)).toContain("/w a 2");
  });

  it("retries right away when it changed while the failing save ran", async () => {
    const x = setup();
    x.t.hold = x.t.fail = true;
    x.sync(s(1));
    await x.advance(IDLE_SAVE_MS);
    x.sync(s(2));
    await x.advance(IDLE_SAVE_MS);
    x.t.hold = false;
    await x.finish();
    x.t.fail = false;
    await x.advance(0);
    expect(x.log.at(-1)).toContain("/w a 2");
  });

  it("survives a save that throws synchronously", async () => {
    const errors: unknown[] = [];
    const saver = new SessionSaver<S>(
      () => {
        throw new Error("boom");
      },
      (e) => errors.push(e),
      { now: () => 0, setTimer: (fn) => fn(), clearTimer: () => {} },
    );
    saver.sync([s(1)], () => "/w");
    await settle();
    expect(errors).toHaveLength(1);
  });

  it("deletes after the running save and drops the waiting one", async () => {
    const x = setup();
    x.t.hold = true;
    x.sync(s(1));
    await x.advance(IDLE_SAVE_MS);
    x.sync(s(2));
    const gone = x.saver.remove("a", async () => void x.log.push("delete a"));
    await x.advance(10_000);
    expect(x.log).toHaveLength(1);
    // An outdated list from before the deletion must not bring it back.
    x.sync(s(3));
    await x.finish();
    await gone;
    x.sync();
    await x.advance(10_000);
    expect(x.log.slice(1)).toEqual(["delete a"]);
  });

  it("cancels a scheduled save on deletion", async () => {
    const x = setup();
    x.sync(s(1));
    await x.saver.remove("a", async () => void x.log.push("delete a"));
    x.sync();
    await x.advance(10_000);
    expect(x.log).toEqual(["delete a"]);
  });

  it("saves a conversation that comes back after its deletion", async () => {
    const x = setup();
    let release = () => {};
    const gone = x.saver.remove("a", () => new Promise<void>((r) => (release = r)));
    await settle();
    x.sync();
    x.sync(s(9));
    await x.advance(10_000);
    expect(x.log).toEqual([]);
    release();
    await gone;
    await x.advance(0);
    expect(x.log).toHaveLength(1);
  });

  it("waits while there is no folder, then saves", async () => {
    const x = setup();
    x.t.home = null;
    const a = s(1);
    x.sync(a);
    await x.advance(10_000);
    expect(x.log).toEqual([]);
    x.t.home = "/new";
    x.sync(a);
    await x.advance(0);
    expect(x.log).toHaveLength(1);
    expect(x.log[0]).toContain("/new a 1");
  });

  it("moves to a new folder without another write to the old one", async () => {
    const x = setup();
    x.t.hold = true;
    x.sync(s(1));
    await x.advance(IDLE_SAVE_MS);
    x.sync(s(2)); // waiting for the old folder
    const order: string[] = [];
    const moved = x.saver.whilePaused(async () => {
      order.push(`load after ${x.t.running} running`);
      await settle();
      x.saver.loaded(s(1));
    });
    await x.advance(10_000);
    expect(order).toEqual([]);
    x.t.hold = false;
    await x.finish();
    await moved;
    expect(order).toEqual(["load after 0 running"]);
    await x.advance(10_000);
    expect(x.log).toHaveLength(1);
    x.t.home = "/new";
    x.sync(s(3));
    await x.advance(IDLE_SAVE_MS);
    expect(x.log[1]).toContain("/new a 3");
  });

  it("starts nothing while paused and catches up afterwards", async () => {
    const x = setup();
    let release = () => {};
    const done = x.saver.whilePaused(() => new Promise<void>((r) => (release = r)));
    await settle();
    x.sync(s(1));
    await x.advance(10_000);
    expect(x.log).toEqual([]);
    release();
    await done;
    await x.advance(0);
    expect(x.log).toHaveLength(1);
  });

  it("carries on after dispose when synced again", async () => {
    const x = setup();
    const a = s(1);
    x.sync(a);
    x.saver.dispose();
    expect(x.timers.size).toBe(0);
    x.sync(a);
    await x.advance(IDLE_SAVE_MS);
    expect(x.log).toHaveLength(1);
  });
});
