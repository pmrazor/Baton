import { describe, expect, it } from "vitest";
import { COMPOSER_KEYS, listedSessions, pickStable, reuseArray, sameItems } from "./stable";
import type { Session } from "./types";

const session = (key: string, extra: Partial<Session> = {}): Session => ({
  key,
  agentId: "claude",
  sessionId: key,
  cwd: "/w",
  title: key,
  items: [],
  busy: false,
  configOptions: [],
  modes: null,
  createdAt: 1,
  updatedAt: 1,
  draft: false,
  attached: true,
  launch: {},
  usage: null,
  lastTurn: null,
  ...extra,
});

describe("reuseArray", () => {
  it("returns the previous array only for the same elements", () => {
    const a = { n: 1 };
    const b = { n: 2 };
    const prev = [a, b];
    expect(reuseArray(prev, [a, b])).toBe(prev);
    const changed = [a, { n: 2 }];
    expect(reuseArray(prev, changed)).toBe(changed);
    const shorter = [a];
    expect(reuseArray(prev, shorter)).toBe(shorter);
    expect(reuseArray(undefined, shorter)).toBe(shorter);
    expect(sameItems([], [])).toBe(true);
  });
});

describe("listedSessions", () => {
  it("keeps the same list when only the transcript changes", () => {
    const a = session("a", { busy: true });
    const b = session("b");
    const prev = listedSessions([], [a, b]);
    const next = listedSessions(prev, [
      { ...a, items: [{ kind: "assistant", id: "1", text: "hi" }], usage: { used: 1, size: 2 } },
      b,
    ]);
    expect(next).toBe(prev);
  });

  it.each<[string, Partial<Session>]>([
    ["title", { title: "new" }],
    ["busy", { busy: true }],
    ["updatedAt", { updatedAt: 2 }],
    ["draft", { draft: true }],
    ["tasks", { tasks: [] }],
    ["lead", { lead: { teamId: "auto" } }],
    ["parent", { parent: { key: "x", taskId: "t" } }],
    ["cwd", { cwd: "/other" }],
  ])("replaces just the changed row when %s changes", (_name, patch) => {
    const a = session("a");
    const b = session("b");
    const prev = listedSessions([], [a, b]);
    const next = listedSessions(prev, [{ ...a, ...patch }, b]);
    expect(next).not.toBe(prev);
    expect(next[0]).toMatchObject(patch);
    expect(next[1]).toBe(prev[1]);
  });

  it("follows additions, removals and order", () => {
    const a = session("a");
    const b = session("b");
    const prev = listedSessions([], [a, b]);
    expect(listedSessions(prev, [b, a]).map((s) => s.key)).toEqual(["b", "a"]);
    expect(listedSessions(prev, [b]).map((s) => s.key)).toEqual(["b"]);
    expect(listedSessions(prev, [a, b, session("c")])).toHaveLength(3);
  });
});

describe("pickStable for the composer", () => {
  it("ignores streamed items but follows what it shows", () => {
    const a = session("a", { busy: true });
    const prev = pickStable<Session, (typeof COMPOSER_KEYS)[number]>(null, a, COMPOSER_KEYS);
    expect("items" in prev).toBe(false);
    expect(pickStable<Session, (typeof COMPOSER_KEYS)[number]>(prev, { ...a, items: [] }, COMPOSER_KEYS)).toBe(prev);
    const idle = pickStable<Session, (typeof COMPOSER_KEYS)[number]>(prev, { ...a, busy: false }, COMPOSER_KEYS);
    expect(idle).not.toBe(prev);
    expect(idle.busy).toBe(false);
  });
});
