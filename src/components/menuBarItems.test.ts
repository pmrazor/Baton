import { describe, expect, it } from "vitest";
import { MENUS, altTapStep, canEdit, menuSections, type AltTapEvent, type EditTarget, type MenuContext } from "./menuBarItems";

const input: EditTarget = { kind: "input", readOnly: false, hasSelection: false };

function context(commands: Record<string, ReturnType<MenuContext["command"]>>, extra?: Partial<MenuContext>): MenuContext {
  return { command: (id) => commands[id], target: input, ...extra };
}

const items = (result: ReturnType<typeof menuSections>) => result.sections.flatMap((s) => s.items);

describe("menuSections", () => {
  const file = MENUS.filter((m) => m.id === "file");

  it("disables items whose command is missing or unavailable and takes shortcuts from commands", () => {
    const result = menuSections(
      file,
      context({
        "chat.new": {},
        "workspace.add": { shortcut: "Ctrl+O" },
        "editor.save": { shortcut: "Ctrl+S", when: () => false },
      }),
    );
    const byId = new Map(items(result).map((i) => [i.id, i]));
    expect(byId.get("file:chat.new")).toMatchObject({ label: "새 대화", disabled: false });
    expect(byId.get("file:workspace.add")).toMatchObject({ shortcut: "Ctrl+O", disabled: false });
    expect(byId.get("file:editor.save")).toMatchObject({ shortcut: "Ctrl+S", disabled: true });
    expect(byId.get("file:settings.open")?.disabled).toBe(true);
    expect(result.actions.get("file:chat.new")).toEqual({ command: "chat.new" });
  });

  it("disables commands listed as disabled", () => {
    const go = MENUS.filter((m) => m.id === "go");
    const result = menuSections(go, context({ "nav.back": {}, "nav.forward": {} }, { disabled: ["nav.back"] }));
    expect(items(result).map((i) => i.disabled)).toEqual([true, false, true, true]);
  });

  it("lists every menu under its name with unique ids", () => {
    const result = menuSections(MENUS, context({}), true);
    const ids = items(result).map((i) => i.id);
    expect(new Set(ids).size).toBe(ids.length);
    // "최근 폴더 열기" has nothing to do by itself.
    expect(result.actions.size).toBe(ids.length - 1);
    expect(result.sections.flatMap((s) => s.title ?? [])).toEqual(["파일", "편집", "보기", "이동", "터미널", "도움말"]);
    expect(menuSections(file, context({})).sections.every((s) => !s.title)).toBe(true);
  });
});

describe("recent folders submenu", () => {
  const file = MENUS.filter((m) => m.id === "file");
  const submenu = (recentFolders?: MenuContext["recentFolders"]) => {
    const result = menuSections(file, context({}, { recentFolders }));
    const list = items(result);
    const index = list.findIndex((i) => i.id === "file:recentFolders");
    expect(list[index - 1].id).toBe("file:workspace.add");
    return { item: list[index], actions: result.actions };
  };

  it("is disabled without recent folders", () => {
    expect(submenu().item).toMatchObject({ label: "최근 폴더 열기", disabled: true });
    expect(submenu([]).item.children).toBeUndefined();
  });

  it("lists the folders, then a separate clear item", () => {
    const { item, actions } = submenu([
      { path: "C:\\a", label: "a", enabled: true },
      { path: "C:\\gone", label: "gone", enabled: false },
    ]);
    const [folders, clear] = item.children!;
    expect(folders.items.map((i) => [i.label, i.tooltip, i.disabled])).toEqual([
      ["a", "C:\\a", false],
      ["gone", "C:\\gone", true],
    ]);
    expect(actions.get(folders.items[0].id)).toEqual({ openFolder: "C:\\a" });
    expect(clear.items[0].label).toBe("최근 기록 지우기");
    expect(actions.get(clear.items[0].id)).toEqual({ clearRecent: true });
  });
});

describe("canEdit", () => {
  it("keeps read-only targets from cut and paste", () => {
    const readOnly: EditTarget = { kind: "code", readOnly: true, hasSelection: false };
    expect(canEdit("cut", readOnly)).toBe(false);
    expect(canEdit("paste", readOnly)).toBe(false);
    expect(canEdit("copy", readOnly)).toBe(true);
  });

  it("pastes into a terminal but does not undo or cut there", () => {
    const terminal: EditTarget = { kind: "terminal", readOnly: false, hasSelection: false };
    expect(canEdit("paste", terminal)).toBe(true);
    expect(canEdit("undo", terminal)).toBe(false);
    expect(canEdit("cut", terminal)).toBe(false);
  });

  it("only copies selected page text when nothing editable had the focus", () => {
    const page: EditTarget = { kind: "none", readOnly: false, hasSelection: true };
    expect(canEdit("copy", page)).toBe(true);
    expect(canEdit("selectAll", page)).toBe(false);
    expect(canEdit("copy", { ...page, hasSelection: false })).toBe(false);
  });
});

describe("altTapStep", () => {
  const event = (over: Partial<AltTapEvent>): AltTapEvent => ({
    type: "keydown",
    key: "Alt",
    code: "AltLeft",
    ctrlKey: false,
    shiftKey: false,
    metaKey: false,
    repeat: false,
    isComposing: false,
    ...over,
  });
  const run = (...events: AltTapEvent[]) =>
    events.reduce((state, e) => altTapStep(state.armed, e), { armed: false, tap: false }).tap;

  it("fires on a lone press and release", () => {
    expect(run(event({}), event({ repeat: true }), event({ type: "keyup" }))).toBe(true);
  });

  it("ignores Alt used with another key", () => {
    expect(run(event({}), event({ key: "ArrowLeft", code: "ArrowLeft" }), event({ type: "keyup" }))).toBe(false);
  });

  it("ignores AltGr and the right Alt key", () => {
    const altGr = { code: "AltRight", key: "AltGraph", ctrlKey: true };
    expect(run(event(altGr), event({ ...altGr, type: "keyup" }))).toBe(false);
    expect(run(event({ code: "AltRight" }), event({ code: "AltRight", type: "keyup" }))).toBe(false);
  });
});
