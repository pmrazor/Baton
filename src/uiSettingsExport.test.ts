import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { collectUiSettings, startUiSettingsExport } from "./uiSettingsExport";

function storageOf(data: Map<string, string>) {
  return {
    getItem: (key: string) => data.get(key) ?? null,
    key: (i: number) => [...data.keys()][i] ?? null,
    get length() {
      return data.size;
    },
  };
}

function setup(initial: Record<string, string> = { "baton.uiMode": '"pro"' }) {
  const data = new Map(Object.entries(initial));
  const storage = storageOf(data);
  const save = vi.fn((_values: Record<string, string>) => Promise.resolve());
  const win = new EventTarget();
  const doc = Object.assign(new EventTarget(), { visibilityState: "visible" });
  const hide = () => {
    doc.visibilityState = "hidden";
    doc.dispatchEvent(new Event("visibilitychange"));
  };
  const start = () => startUiSettingsExport({ storage: () => storage, save, window: win, document: doc });
  return { data, save, win, doc, hide, start };
}

const tick = (ms: number) => vi.advanceTimersByTimeAsync(ms);

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("collectUiSettings", () => {
  it("takes the raw strings of the listed keys that exist", () => {
    const { data } = setup({
      "baton.workspaces": '["/a"]',
      "baton.blame": "1",
      "baton.diffViewMode": "",
      "baton.launch.claude": '{"mode":"plan"}',
      "baton.themeCache": "{}",
      other: "x",
    });
    expect(collectUiSettings(storageOf(data))).toEqual({
      "baton.workspaces": '["/a"]',
      "baton.blame": "1",
      "baton.diffViewMode": "",
      "baton.launch.claude": '{"mode":"plan"}',
    });
  });
});

describe("startUiSettingsExport", () => {
  it("exports after a few seconds, then only what changed", async () => {
    const { data, save, start } = setup();
    const stop = start();
    await tick(4_999);
    expect(save).not.toHaveBeenCalled();
    await tick(1);
    expect(save.mock.calls).toEqual([[{ "baton.uiMode": '"pro"' }]]);

    await tick(60_000);
    expect(save).toHaveBeenCalledTimes(1);

    data.set("baton.blame", "1");
    await tick(30_000);
    expect(save).toHaveBeenLastCalledWith({ "baton.uiMode": '"pro"', "baton.blame": "1" });
    stop();
  });

  it("exports when the window is hidden or left", async () => {
    const { data, save, win, doc, hide, start } = setup();
    const stop = start();
    doc.dispatchEvent(new Event("visibilitychange"));
    expect(save).not.toHaveBeenCalled();
    hide();
    await tick(0);
    expect(save).toHaveBeenCalledTimes(1);

    data.set("baton.blame", "1");
    win.dispatchEvent(new Event("pagehide"));
    await tick(0);
    expect(save).toHaveBeenCalledTimes(2);
    stop();
  });

  it("never exports an empty collection", async () => {
    const { data, save, hide, start } = setup({});
    const stop = start();
    await tick(35_000);
    hide();
    expect(save).not.toHaveBeenCalled();

    data.set("baton.blame", "1");
    await tick(30_000);
    data.clear();
    await tick(30_000);
    expect(save).toHaveBeenCalledTimes(1);
    stop();
  });

  it("only warns on failure and tries again", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const { save, start } = setup();
    save.mockRejectedValueOnce("nope");
    const stop = start();
    await tick(5_000);
    expect(warn).toHaveBeenCalledTimes(1);
    await tick(25_000);
    expect(save).toHaveBeenCalledTimes(2);
    await tick(30_000);
    expect(save).toHaveBeenCalledTimes(2);
    stop();
  });

  it("saves one at a time and sends a change made meanwhile afterwards", async () => {
    const { data, save, hide, start } = setup();
    let finish = () => {};
    save.mockImplementationOnce(() => new Promise<void>((resolve) => (finish = resolve)));
    const stop = start();
    await tick(5_000);
    data.set("baton.blame", "1");
    hide();
    expect(save).toHaveBeenCalledTimes(1);
    finish();
    await tick(0);
    expect(save).toHaveBeenCalledTimes(2);
    expect(save).toHaveBeenLastCalledWith({ "baton.uiMode": '"pro"', "baton.blame": "1" });
    stop();
  });

  it("does nothing once stopped", async () => {
    const { save, win, hide, start } = setup();
    start()();
    await tick(60_000);
    hide();
    win.dispatchEvent(new Event("pagehide"));
    expect(save).not.toHaveBeenCalled();
  });
});
