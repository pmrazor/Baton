import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ChevronRight } from "lucide-react";
import { clampMenuPosition, submenuPosition } from "./code/codeHelpers";

/** How long the pointer rests on an item before its submenu opens (or another one's closes). */
const SUBMENU_DELAY = 180;

export interface ContextMenuItem<Id extends string = string> {
  id: Id;
  label: string;
  shortcut?: string;
  disabled?: boolean;
  danger?: boolean;
  tooltip?: string;
  /** Makes the item open a submenu of these; it is then never selected itself. */
  children?: ContextMenuSection<Id>[];
}

export interface ContextMenuSection<Id extends string = string> {
  id: string;
  /** Heading above the section. */
  title?: string;
  items: ContextMenuItem<Id>[];
}

export interface ContextMenuProps<Id extends string = string> {
  x: number;
  y: number;
  sections: ContextMenuSection<Id>[];
  onSelect: (id: Id) => void;
  onClose: () => void;
  ariaLabel?: string;
  className?: string;
  /** Pressing the mouse in here leaves the menu open: the opener toggles it itself. */
  keepOpenFor?: React.RefObject<HTMLElement | null>;
  /** Stay open when something else scrolls (e.g. a streaming chat). */
  keepOnScroll?: boolean;
  /** Called instead of `onClose` on Esc. */
  onEscape?: () => void;
  /** ArrowLeft (-1) / ArrowRight (1), for a menu bar. */
  onHorizontal?: (step: -1 | 1) => void;
}

/** Floating right-click menu styled like `Popover`, clamped to the window
 *  with keyboard navigation and automatic close on outside click/Esc/scroll/blur. */
export default function ContextMenu<Id extends string = string>({
  x,
  y,
  sections,
  onSelect,
  onClose,
  ariaLabel = "컨텍스트 메뉴",
  className,
  keepOpenFor,
  keepOnScroll,
  onEscape,
  onHorizontal,
}: ContextMenuProps<Id>) {
  const menuRef = useRef<HTMLDivElement>(null);

  const place = useCallback(
    (width: number, height: number) =>
      clampMenuPosition(x, y, width, height, window.innerWidth, window.innerHeight),
    [x, y],
  );

  // Focus the menu container on open so Arrow keys / Enter / Esc work immediately.
  useEffect(() => {
    menuRef.current?.focus({ preventScroll: true });
  }, []);

  useEffect(() => {
    // Submenus are inside the menu's element, so `contains` covers them.
    const onPointerDown = (e: MouseEvent) => {
      if (!menuRef.current?.contains(e.target as Node) && !keepOpenFor?.current?.contains(e.target as Node)) {
        onClose();
      }
    };
    const onScroll = (e: Event) => {
      if (keepOnScroll) return;
      if (e.target instanceof Node && menuRef.current?.contains(e.target)) return;
      onClose();
    };
    const onBlur = () => onClose();
    const onResize = () => onClose();

    document.addEventListener("mousedown", onPointerDown, true);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("blur", onBlur);
    window.addEventListener("resize", onResize);
    return () => {
      document.removeEventListener("mousedown", onPointerDown, true);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("resize", onResize);
    };
  }, [onClose, keepOpenFor, keepOnScroll]);

  return createPortal(
    <MenuPanel
      panelRef={menuRef}
      className={className ? `context-menu ${className}` : "context-menu"}
      ariaLabel={ariaLabel}
      sections={sections}
      initial={{ left: x, top: y }}
      place={place}
      onPick={(id) => {
        onClose();
        onSelect(id);
      }}
      onEscape={onEscape ?? onClose}
      onHorizontal={onHorizontal}
    />,
    document.body,
  );
}

interface MenuPanelProps<Id extends string> {
  panelRef: React.RefObject<HTMLDivElement | null>;
  className: string;
  ariaLabel: string;
  sections: ContextMenuSection<Id>[];
  /** Position before the panel is measured. */
  initial: { left: number; top: number };
  place: (width: number, height: number) => { left: number; top: number };
  onPick: (id: Id) => void;
  onEscape: () => void;
  onHorizontal?: (step: -1 | 1) => void;
  /** Set for a submenu: back to the parent menu (ArrowLeft). */
  onBack?: () => void;
  onMouseEnter?: () => void;
  /** A new object each time the submenu is entered by click or keyboard. */
  entered?: Entered;
}

interface Entered {
  /** Highlight the first item (keyboard). */
  highlight: boolean;
}

/** One level of the menu; a submenu is another one inside it. */
function MenuPanel<Id extends string>({
  panelRef,
  className,
  ariaLabel,
  sections,
  initial,
  place,
  onPick,
  onEscape,
  onHorizontal,
  onBack,
  onMouseEnter,
  entered,
}: MenuPanelProps<Id>) {
  const [pos, setPos] = useState(initial);
  const [activeId, setActiveId] = useState<Id | null>(null);
  const [sub, setSub] = useState<{ id: Id; entered?: Entered } | null>(null);
  const subRef = useRef<HTMLDivElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);

  const items = useMemo(() => sections.flatMap((s) => s.items), [sections]);
  const enabledItems = useMemo(() => items.filter((item) => !item.disabled), [items]);
  const subItem = sub ? items.find((item) => item.id === sub.id) : undefined;

  // Measure and clamp to the viewport before paint so the menu never flickers off-screen.
  useLayoutEffect(() => {
    const el = panelRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    setPos(place(rect.width, rect.height));
  }, [place, sections, panelRef]);

  useEffect(() => () => clearTimeout(timer.current), []);

  const buttons = () =>
    panelRef.current?.querySelectorAll<HTMLButtonElement>(':scope > .menu-section > [role="menuitem"]');

  // A menu taller than the window scrolls with the arrow keys.
  const highlight = (index: number) => {
    const { id } = enabledItems[index];
    setActiveId(id);
    buttons()?.[items.findIndex((item) => item.id === id)]?.scrollIntoView?.({ block: "nearest" });
  };

  useEffect(() => {
    if (!entered) return;
    panelRef.current?.focus({ preventScroll: true });
    if (entered.highlight && enabledItems.length) highlight(0);
  }, [entered]);

  /** Hovering leaves the focus here; a click or key moves it into the submenu. */
  const openSub = (id: Id, by: "hover" | "click" | "key") => {
    clearTimeout(timer.current);
    setActiveId(id);
    const entered = by === "hover" ? undefined : { highlight: by === "key" };
    setSub((prev) => ({ id, entered: entered ?? (prev?.id === id ? prev.entered : undefined) }));
  };

  const closeSub = () => {
    clearTimeout(timer.current);
    // Don't lose the keyboard with the submenu.
    if (subRef.current?.contains(document.activeElement)) panelRef.current?.focus({ preventScroll: true });
    setSub(null);
  };

  // Lives as long as the submenu, so the position is taken when it opens.
  const placeSub = useCallback(
    (width: number, height: number) => {
      const menu = panelRef.current!;
      const index = items.findIndex((item) => item.id === sub?.id);
      const item = buttons()![index].getBoundingClientRect();
      return submenuPosition(menu.getBoundingClientRect(), item, width, height, window.innerWidth, window.innerHeight);
    },
    [sub?.id, items],
  );

  const handleKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    // The submenu handles its own keys.
    if (subRef.current?.contains(e.target as Node)) return;
    const handled = () => {
      e.preventDefault();
      e.stopPropagation();
    };
    // The pointer may have left the item whose submenu is open.
    const currentId = activeId ?? sub?.id ?? null;
    const current = enabledItems.find((item) => item.id === currentId);

    if (e.key === "Escape") {
      handled();
      if (sub) closeSub();
      else onEscape();
      return;
    }
    if (!e.altKey && (e.key === "ArrowLeft" || e.key === "ArrowRight")) {
      const left = e.key === "ArrowLeft";
      if (!left && current?.children) {
        handled();
        openSub(current.id, "key");
      } else if (left && sub) {
        handled();
        closeSub();
      } else if (left && onBack) {
        handled();
        onBack();
      } else if (onHorizontal) {
        handled();
        onHorizontal(left ? -1 : 1);
      }
      return;
    }
    if (enabledItems.length === 0) return;

    const currentIdx = current ? enabledItems.indexOf(current) : -1;
    const step = (index: number) => {
      handled();
      closeSub();
      highlight(index);
    };

    if (e.key === "ArrowDown") {
      step(currentIdx < 0 ? 0 : (currentIdx + 1) % enabledItems.length);
    } else if (e.key === "ArrowUp") {
      step(currentIdx < 0 ? enabledItems.length - 1 : (currentIdx - 1 + enabledItems.length) % enabledItems.length);
    } else if (e.key === "Home") {
      step(0);
    } else if (e.key === "End") {
      step(enabledItems.length - 1);
    } else if (e.key === "Enter" || e.key === " ") {
      handled();
      if (current?.children) openSub(current.id, "key");
      else if (current) onPick(current.id);
    }
  };

  return (
    <div
      ref={panelRef}
      className={className}
      role="menu"
      aria-label={ariaLabel}
      tabIndex={-1}
      style={{ left: pos.left, top: pos.top }}
      onKeyDown={handleKeyDown}
      onMouseEnter={onMouseEnter}
      onContextMenu={(e) => e.preventDefault()}
    >
      {sections.map((section) => (
        <div key={section.id} className="menu-section" role="group" aria-label={section.title}>
          {section.title && <div className="menu-title">{section.title}</div>}
          {section.items.map((item) => {
            const isHighlighted = !item.disabled && (activeId === item.id || sub?.id === item.id);
            return (
              <button
                key={item.id}
                type="button"
                role="menuitem"
                disabled={item.disabled}
                aria-disabled={item.disabled || undefined}
                aria-haspopup={item.children ? "menu" : undefined}
                aria-expanded={item.children ? sub?.id === item.id : undefined}
                title={item.tooltip}
                className={`menu-item context-menu-item${isHighlighted ? " highlighted" : ""}${
                  item.danger ? " danger" : ""
                }`}
                onMouseEnter={() => {
                  if (item.disabled) return;
                  setActiveId(item.id);
                  clearTimeout(timer.current);
                  if (item.children || sub) {
                    timer.current = setTimeout(
                      () => (item.children ? openSub(item.id, "hover") : closeSub()),
                      SUBMENU_DELAY,
                    );
                  }
                }}
                onMouseLeave={() => {
                  if (activeId === item.id) setActiveId(null);
                  if (item.children && !sub) clearTimeout(timer.current);
                }}
                onClick={() => {
                  if (item.disabled) return;
                  if (item.children) openSub(item.id, "click");
                  else onPick(item.id);
                }}
              >
                <span className="context-menu-label">{item.label}</span>
                {item.shortcut && <span className="context-menu-shortcut">{item.shortcut}</span>}
                {item.children && <ChevronRight className="context-menu-arrow" size={14} aria-hidden />}
              </button>
            );
          })}
        </div>
      ))}
      {sub && subItem?.children && (
        <MenuPanel
          key={sub.id}
          panelRef={subRef}
          className="context-menu"
          ariaLabel={subItem.label}
          sections={subItem.children}
          initial={{ left: 0, top: 0 }}
          place={placeSub}
          entered={sub.entered}
          onPick={onPick}
          onEscape={closeSub}
          onBack={closeSub}
          onHorizontal={onHorizontal}
          onMouseEnter={() => {
            // The pointer arrived, maybe across other items: keep it open and give it the keys.
            clearTimeout(timer.current);
            setActiveId(sub.id);
            subRef.current?.focus({ preventScroll: true });
          }}
        />
      )}
    </div>
  );
}
