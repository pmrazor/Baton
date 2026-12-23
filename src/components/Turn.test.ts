import { describe, expect, it } from "vitest";
import type { ChatItem, TaskInfo } from "../types";
import { groupTurns, reuseTurns, tasksByTurn } from "./Turn";

const user = (id: string): ChatItem => ({ kind: "user", id, text: id });
const say = (id: string): ChatItem => ({ kind: "assistant", id, text: id });
const think = (id: string): ChatItem => ({ kind: "thought", id, text: id });
const notice = (id: string): ChatItem => ({ kind: "notice", id, text: id, tone: "info" });
const compaction = (id: string): ChatItem => ({ kind: "compaction", id, compactionId: id, status: "completed", summary: "" });

describe("groupTurns", () => {
  it("splits at each user message and pulls out the final answer", () => {
    const turns = groupTurns([user("u1"), think("t1"), say("a1"), say("a2"), user("u2"), say("a3")]);
    expect(turns.map((t) => t.key)).toEqual(["u1", "u2"]);
    expect(turns[0].process.map((i) => i.id)).toEqual(["t1", "a1"]);
    expect(turns[0].answer?.id).toBe("a2");
    expect(turns[1].process).toEqual([]);
    expect(turns[1].answer?.id).toBe("a3");
  });

  it("keeps notices and compactions out of the process", () => {
    const [turn] = groupTurns([user("u1"), compaction("c1"), think("t1"), notice("n1")]);
    expect(turn.markers.map((i) => i.id)).toEqual(["c1"]);
    expect(turn.notices.map((i) => i.id)).toEqual(["n1"]);
    expect(turn.process.map((i) => i.id)).toEqual(["t1"]);
    expect(turn.answer).toBeNull();
  });

  it("starts turns at a lead's brief too, and keeps items before any message", () => {
    const turns = groupTurns([
      notice("n0"),
      { kind: "brief", id: "b1", text: "do it", label: "총괄이 맡긴 작업" },
      say("a1"),
    ]);
    expect(turns.map((t) => [t.key, t.user?.id ?? null])).toEqual([
      ["pre-n0", null],
      ["b1", "b1"],
    ]);
  });

  it("returns nothing for an empty chat", () => {
    expect(groupTurns([])).toEqual([]);
  });
});

describe("reuseTurns", () => {
  const items = [user("u1"), think("t1"), say("a1"), user("u2"), think("t2"), say("a2")];

  it("returns the same list when no item changed", () => {
    const prev = groupTurns(items);
    expect(reuseTurns(prev, groupTurns([...items]))).toBe(prev);
  });

  it("replaces only the turn being streamed, and keeps its finished steps", () => {
    const prev = groupTurns(items);
    const next = reuseTurns(prev, groupTurns([...items.slice(0, -1), { kind: "assistant", id: "a2", text: "more" }]));
    expect(next).not.toBe(prev);
    expect(next[0]).toBe(prev[0]);
    expect(next[1]).not.toBe(prev[1]);
    expect(next[1].process).toBe(prev[1].process);
    expect(next[1].notices).toBe(prev[1].notices);
    expect(next[1].answer).toMatchObject({ text: "more" });
  });

  it("notices a changed step, message, notice or marker", () => {
    const base = [user("u1"), compaction("c1"), think("t1"), say("a1"), notice("n1")];
    const prev = groupTurns(base);
    base.forEach((item, i) => {
      const next = reuseTurns(prev, groupTurns(base.map((it, n) => (n === i ? { ...item } : it))));
      expect(next[0]).not.toBe(prev[0]);
    });
    expect(reuseTurns(prev, groupTurns([...base, notice("n2")]))[0].notices).toHaveLength(2);
  });

  it("adds a new turn and drops removed ones", () => {
    const prev = groupTurns(items);
    const more = reuseTurns(prev, groupTurns([...items, user("u3")]));
    expect(more.map((t) => t.key)).toEqual(["u1", "u2", "u3"]);
    expect(more[1]).toBe(prev[1]);
    expect(reuseTurns(prev, groupTurns(items.slice(0, 3)))).toEqual([prev[0]]);
    expect(reuseTurns(prev, [])).toEqual([]);
  });
});

describe("tasksByTurn", () => {
  const task = (id: string, turnId?: string) => ({ id, turnId }) as TaskInfo;
  const turns = groupTurns([user("u1"), user("u2"), user("u3")]);

  it("lists tasks under their turn, in order, and strays under the first", () => {
    const map = tasksByTurn(turns, [task("a", "u2"), task("b"), task("c", "u2"), task("d", "gone")]);
    expect([...map].map(([k, v]) => [k, v.map((t) => t.id)])).toEqual([
      ["u1", ["b"]],
      ["u2", ["a", "c"]],
    ]);
    expect(tasksByTurn(turns, undefined).size).toBe(0);
  });

  it("reuses the lists of turns whose tasks didn't change", () => {
    const [a, b] = [task("a", "u1"), task("b", "u2")];
    const prev = tasksByTurn(turns, [a, b]);
    const next = tasksByTurn(turns, [a, { ...b, title: "x" }], prev);
    expect(next.get("u1")).toBe(prev.get("u1"));
    expect(next.get("u2")).not.toBe(prev.get("u2"));
  });
});
