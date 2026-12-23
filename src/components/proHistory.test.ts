import { describe, expect, it } from "vitest";
import {
  EMPTY_PRO_HISTORY,
  MAX_PRO_HISTORY,
  canGoBack,
  canGoForward,
  goBack,
  goForward,
  pushHistory,
  rekeyHistory,
  sameHistoryEntry,
  type ProHistoryEntry,
} from "./proHistory";

const chat = (key: string): ProHistoryEntry => ({ kind: "chat", key });
const file = (root: string, tabId: string): ProHistoryEntry => ({ kind: "file", root, tabId });
const alwaysValid = () => true;

describe("sameHistoryEntry", () => {
  it("compares chat and file entries accurately", () => {
    expect(sameHistoryEntry(chat("a"), chat("a"))).toBe(true);
    expect(sameHistoryEntry(chat("a"), chat("b"))).toBe(false);
    expect(sameHistoryEntry(file("/r", "a.ts"), file("/r", "a.ts"))).toBe(true);
    expect(sameHistoryEntry(file("/r", "a.ts"), file("/r2", "a.ts"))).toBe(false);
    expect(sameHistoryEntry(file("/r", "a.ts"), file("/r", "b.ts"))).toBe(false);
    expect(sameHistoryEntry(chat("a"), file("/r", "a"))).toBe(false);
    expect(sameHistoryEntry(null, chat("a"))).toBe(false);
  });
});

describe("pushHistory", () => {
  it("pushes distinct entries and ignores consecutive duplicates", () => {
    let h = pushHistory(EMPTY_PRO_HISTORY, chat("c1"));
    expect(h).toEqual({ entries: [chat("c1")], index: 0 });

    const dup = pushHistory(h, chat("c1"));
    expect(dup).toBe(h);

    h = pushHistory(h, file("/ws", "a.ts"));
    expect(h).toEqual({ entries: [chat("c1"), file("/ws", "a.ts")], index: 1 });
  });

  it("truncates forward entries when navigating to a new entry after going back", () => {
    let h = EMPTY_PRO_HISTORY;
    h = pushHistory(h, chat("c1"));
    h = pushHistory(h, file("/ws", "a.ts"));
    h = pushHistory(h, file("/ws", "b.ts"));

    const back = goBack(h, alwaysValid);
    expect(back.entry).toEqual(file("/ws", "a.ts"));
    h = back.state;

    // Re-syncing the current entry after goBack must not push or truncate forward entries.
    const synced = pushHistory(h, file("/ws", "a.ts"));
    expect(synced).toBe(h);
    expect(canGoForward(synced, alwaysValid)).toBe(true);

    h = pushHistory(h, chat("c2"));
    expect(h.entries).toEqual([chat("c1"), file("/ws", "a.ts"), chat("c2")]);
    expect(h.index).toBe(2);
    expect(canGoForward(h, alwaysValid)).toBe(false);
  });

  it("caps history at MAX_PRO_HISTORY (50) entries", () => {
    expect(MAX_PRO_HISTORY).toBe(50);
    let h = EMPTY_PRO_HISTORY;
    for (let i = 0; i < 65; i++) {
      h = pushHistory(h, chat(`c${i}`));
    }
    expect(h.entries).toHaveLength(50);
    expect(h.entries[0]).toEqual(chat("c15"));
    expect(h.entries[49]).toEqual(chat("c64"));
    expect(h.index).toBe(49);
  });
});

describe("back/forward navigation", () => {
  it("disables at boundaries and returns null without moving", () => {
    expect(canGoBack(EMPTY_PRO_HISTORY, alwaysValid)).toBe(false);
    expect(canGoForward(EMPTY_PRO_HISTORY, alwaysValid)).toBe(false);
    expect(goBack(EMPTY_PRO_HISTORY, alwaysValid)).toEqual({ state: EMPTY_PRO_HISTORY, entry: null });
    expect(goForward(EMPTY_PRO_HISTORY, alwaysValid)).toEqual({ state: EMPTY_PRO_HISTORY, entry: null });

    const single = pushHistory(EMPTY_PRO_HISTORY, chat("c1"));
    expect(canGoBack(single, alwaysValid)).toBe(false);
    expect(canGoForward(single, alwaysValid)).toBe(false);
  });

  it("skips closed chats and deleted/closed files in both directions", () => {
    let h = EMPTY_PRO_HISTORY;
    h = pushHistory(h, chat("c1"));
    h = pushHistory(h, chat("closed"));
    h = pushHistory(h, file("/ws", "deleted.ts"));
    h = pushHistory(h, file("/ws", "live.ts"));
    h = pushHistory(h, chat("c2"));

    const valid = (e: ProHistoryEntry) =>
      e.kind === "chat" ? e.key !== "closed" : e.tabId !== "deleted.ts";

    const b1 = goBack(h, valid);
    expect(b1.entry).toEqual(file("/ws", "live.ts"));
    expect(b1.state.index).toBe(3);

    const b2 = goBack(b1.state, valid);
    expect(b2.entry).toEqual(chat("c1"));
    expect(b2.state.index).toBe(0);
    expect(canGoBack(b2.state, valid)).toBe(false);

    const f1 = goForward(b2.state, valid);
    expect(f1.entry).toEqual(file("/ws", "live.ts"));
    expect(f1.state.index).toBe(3);

    const f2 = goForward(f1.state, valid);
    expect(f2.entry).toEqual(chat("c2"));
    expect(f2.state.index).toBe(4);
    expect(canGoForward(f2.state, valid)).toBe(false);
  });

  it("reports disabled when all entries behind or ahead are invalid", () => {
    let h = EMPTY_PRO_HISTORY;
    h = pushHistory(h, chat("gone1"));
    h = pushHistory(h, file("/ws", "gone.ts"));
    h = pushHistory(h, chat("here"));
    const onlyHere = (e: ProHistoryEntry) => e.kind === "chat" && e.key === "here";

    expect(canGoBack(h, onlyHere)).toBe(false);
    expect(goBack(h, onlyHere)).toEqual({ state: h, entry: null });
  });
});

describe("rekeyHistory", () => {
  it("rewrites matching chat entries and keeps reference when unchanged", () => {
    let h = EMPTY_PRO_HISTORY;
    h = pushHistory(h, chat("old"));
    h = pushHistory(h, file("/ws", "a.ts"));

    expect(rekeyHistory(h, "missing", "new")).toBe(h);
    expect(rekeyHistory(h, "old", "old")).toBe(h);

    const updated = rekeyHistory(h, "old", "new");
    expect(updated.entries).toEqual([chat("new"), file("/ws", "a.ts")]);
    expect(updated.index).toBe(1);
  });
});
