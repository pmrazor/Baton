import { memo, useCallback, useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { Menu } from "lucide-react";
import { getCommand, runCommand } from "../commands/registry";
import type { RecentFolderItem } from "../types";
import ContextMenu from "./ContextMenu";
import { MENUS, altTapStep, menuSections, type EditAction, type EditTarget } from "./menuBarItems";

/** Menu id of the single button shown when the window is too narrow for all of them. */
const ALL = "all";
const TEXT_INPUTS = ["text", "search", "url", "tel", "email", "password", "number"];

/** What had the focus (and selection) before the menu took it. */
interface Previous {
  el: HTMLElement | null;
  target: EditTarget;
  /** Page selection, for targets that don't keep their own. */
  ranges: Range[];
  selection: [number, number] | null;
}

const NOTHING: Previous = {
  el: null,
  target: { kind: "none", readOnly: false, hasSelection: false },
  ranges: [],
  selection: null,
};

function describe(el: HTMLElement | null): Pick<EditTarget, "kind" | "readOnly"> {
  if (el?.closest(".xterm")) return { kind: "terminal", readOnly: false };
  if (el instanceof HTMLTextAreaElement || (el instanceof HTMLInputElement && TEXT_INPUTS.includes(el.type))) {
    return { kind: "input", readOnly: el.readOnly || el.disabled };
  }
  const code = el?.closest(".cm-content");
  if (code) return { kind: "code", readOnly: code.getAttribute("aria-readonly") === "true" };
  if (el?.isContentEditable) return { kind: "editable", readOnly: false };
  return { kind: "none", readOnly: false };
}

function capture(element: Element | null): Previous {
  const el = element instanceof HTMLElement && element !== document.body ? element : null;
  const { kind, readOnly } = describe(el);
  const page = window.getSelection();
  const keepsOwn = kind === "input" || kind === "code" || kind === "terminal";
  const ranges: Range[] = [];
  if (!keepsOwn && page) {
    for (let i = 0; i < page.rangeCount; i++) ranges.push(page.getRangeAt(i).cloneRange());
  }
  const field = kind === "input" ? (el as HTMLInputElement) : null;
  return {
    el,
    target: { kind, readOnly, hasSelection: !!page?.toString() },
    ranges,
    // Email and number inputs have no selection range.
    selection: field && field.selectionStart !== null ? [field.selectionStart, field.selectionEnd!] : null,
  };
}

function restore({ el, selection, ranges }: Previous): void {
  if (el?.isConnected) {
    el.focus({ preventScroll: true });
    if (selection) (el as HTMLInputElement).setSelectionRange(...selection);
  } else if (document.activeElement instanceof HTMLElement) {
    document.activeElement.blur();
  }
  if (ranges.length === 0) return;
  const page = window.getSelection();
  page?.removeAllRanges();
  for (const range of ranges) page?.addRange(range);
}

/** Runs an edit item on the restored target. */
async function runEdit(action: EditAction, previous: Previous): Promise<void> {
  restore(previous);
  const { el, target } = previous;

  if (target.kind === "code" && el) {
    const engine = await import("./code/cmEngine");
    const view = engine.editorFromDom(el);
    if (!view) return;
    const run = {
      undo: engine.editorUndo,
      redo: engine.editorRedo,
      cut: engine.editorCut,
      copy: engine.editorCopy,
      paste: engine.editorPaste,
      selectAll: engine.editorSelectAll,
    }[action];
    await run(view);
    return;
  }

  if (target.kind === "terminal" && el) {
    const term = (await import("./TerminalView")).terminalFor(el);
    if (!term) return;
    if (action === "selectAll") term.selectAll();
    else if (action === "copy" && term.hasSelection()) {
      await navigator.clipboard.writeText(term.getSelection()).catch(() => undefined);
    } else if (action === "paste") {
      const text = await navigator.clipboard.readText().catch(() => "");
      if (text) term.paste(text);
    }
    term.focus();
    return;
  }

  // Text fields and page text: the browser's own commands keep undo and React state right.
  if (action !== "paste") {
    document.execCommand(action);
    return;
  }
  let text = await navigator.clipboard.readText().catch(() => "");
  if (!text || !el?.isConnected) return;
  text = text.replace(/\r\n?/g, "\n");
  if (el instanceof HTMLInputElement) text = text.replace(/\n/g, " ");
  el.focus({ preventScroll: true });
  document.execCommand("insertText", false, text);
}

type OpenMenu = { id: string; x: number; y: number } & ReturnType<typeof menuSections>;

export interface MenuBarProps {
  canBack: boolean;
  canForward: boolean;
  recentFolders: RecentFolderItem[];
  onOpenFolder: (path: string) => void;
  onClearRecentFolders: () => void;
}

/** The Windows Pro title bar's menu bar. */
export default memo(function MenuBar({
  canBack,
  canForward,
  recentFolders,
  onOpenFolder,
  onClearRecentFolders,
}: MenuBarProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  const barRef = useRef<HTMLDivElement>(null);
  const previousRef = useRef<Previous>(NOTHING);
  const neededWidth = useRef(0);
  const [collapsed, setCollapsed] = useState(false);
  const [open, setOpen] = useState<OpenMenu | null>(null);
  const [tabStop, setTabStop] = useState(0);

  const buttons = () => Array.from(barRef.current?.querySelectorAll("button") ?? []);

  const remember = (element: Element | null) => {
    if (element && (barRef.current?.contains(element) || element.closest(".context-menu"))) return;
    previousRef.current = capture(element);
  };

  const close = useCallback(() => setOpen(null), []);
  const closeAndRestore = useCallback(() => {
    setOpen(null);
    restore(previousRef.current);
  }, []);

  const openMenu = (id: string) => {
    const button = barRef.current?.querySelector(`[data-menu="${id}"]`);
    if (!button) return;
    const rect = button.getBoundingClientRect();
    const disabled = [...(canBack ? [] : ["nav.back"]), ...(canForward ? [] : ["nav.forward"])];
    setOpen({
      id,
      x: rect.left,
      y: rect.bottom + 2,
      ...menuSections(
        id === ALL ? MENUS : MENUS.filter((m) => m.id === id),
        { command: getCommand, target: previousRef.current.target, disabled, recentFolders },
        id === ALL,
      ),
    });
  };

  // Show the single button when all of them don't fit beside the search box.
  useLayoutEffect(() => {
    const host = hostRef.current;
    const bar = barRef.current;
    if (!host || !bar || typeof ResizeObserver === "undefined") return;
    const measure = () => {
      if (!bar.dataset.collapsed) neededWidth.current = bar.offsetWidth;
      setCollapsed(host.clientWidth < neededWidth.current);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(host);
    observer.observe(bar);
    return () => observer.disconnect();
  }, []);

  // Tapping Alt focuses the bar; tapping it again goes back.
  useEffect(() => {
    let armed = false;
    const onKey = (e: KeyboardEvent) => {
      const step = altTapStep(armed, e);
      armed = step.armed;
      if (!step.tap || document.querySelector(".modal-backdrop")) return;
      e.preventDefault();
      const bar = barRef.current;
      if (!bar) return;
      const active = document.activeElement;
      if (bar.contains(active) || active?.closest(".context-menu")) {
        closeAndRestore();
      } else {
        remember(active);
        bar.querySelector("button")?.focus();
      }
    };
    const disarm = () => {
      armed = false;
    };
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("keyup", onKey, true);
    window.addEventListener("mousedown", disarm, true);
    window.addEventListener("wheel", disarm, true);
    window.addEventListener("blur", disarm);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("keyup", onKey, true);
      window.removeEventListener("mousedown", disarm, true);
      window.removeEventListener("wheel", disarm, true);
      window.removeEventListener("blur", disarm);
    };
  }, [closeAndRestore]);

  const handleSelect = (itemId: string) => {
    const action = open?.actions.get(itemId);
    if (!action) return;
    if ("edit" in action) {
      void runEdit(action.edit, previousRef.current);
    } else {
      // Focus first, so a command that moves the focus wins.
      restore(previousRef.current);
      if ("command" in action) runCommand(action.command);
      else if ("openFolder" in action) onOpenFolder(action.openFolder);
      else onClearRecentFolders();
    }
  };

  const stepMenu = (step: -1 | 1) => {
    const index = MENUS.findIndex((m) => m.id === open?.id);
    openMenu(MENUS[(index + step + MENUS.length) % MENUS.length].id);
  };

  const handleKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    const all = buttons();
    const index = all.indexOf(e.target as HTMLButtonElement);
    if (index < 0) return;
    if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
      all[(index + (e.key === "ArrowLeft" ? -1 : 1) + all.length) % all.length].focus();
    } else if (e.key === "ArrowDown") {
      openMenu(all[index].dataset.menu!);
    } else if (e.key === "Escape") {
      closeAndRestore();
    } else {
      return;
    }
    e.preventDefault();
    e.stopPropagation();
  };

  const button = (id: string, index: number) => ({
    type: "button" as const,
    role: "menuitem",
    "data-menu": id,
    "aria-haspopup": "menu" as const,
    "aria-expanded": open?.id === id,
    tabIndex: index === (collapsed ? 0 : tabStop) ? 0 : -1,
    // Keep the focus (and selection) where it is while clicking.
    onMouseDown: (e: React.MouseEvent) => {
      e.preventDefault();
      if (!open) remember(document.activeElement);
    },
    onMouseEnter: () => {
      if (open && open.id !== id) openMenu(id);
    },
    onFocus: (e: React.FocusEvent) => {
      setTabStop(index);
      if (e.relatedTarget instanceof Element) remember(e.relatedTarget);
    },
    onClick: () => (open?.id === id ? closeAndRestore() : openMenu(id)),
  });

  return (
    <div ref={hostRef} className="pro-menu" data-tauri-drag-region>
      <div
        ref={barRef}
        className="pro-menubar"
        role="menubar"
        aria-label="메뉴 모음"
        data-collapsed={collapsed || undefined}
        onKeyDown={handleKeyDown}
      >
        {collapsed ? (
          <button {...button(ALL, 0)} className="pro-menu-btn icon" title="메뉴" aria-label="메뉴">
            <Menu size={15} />
          </button>
        ) : (
          MENUS.map((menu, index) => (
            <button key={menu.id} {...button(menu.id, index)} className="pro-menu-btn">
              {menu.label}
            </button>
          ))
        )}
      </div>
      {open && (
        <ContextMenu
          key={open.id}
          className="menubar-menu"
          ariaLabel={MENUS.find((m) => m.id === open.id)?.label ?? "메뉴"}
          x={open.x}
          y={open.y}
          sections={open.sections}
          onSelect={handleSelect}
          onClose={close}
          onEscape={closeAndRestore}
          onHorizontal={open.id === ALL ? undefined : stepMenu}
          keepOpenFor={barRef}
          keepOnScroll
        />
      )}
    </div>
  );
});
