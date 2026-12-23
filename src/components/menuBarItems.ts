/** Menu bar of the Windows Pro title bar: its definition and pure helpers. */
import type { Command } from "../commands/registry";
import type { RecentFolderItem } from "../types";
import type { ContextMenuItem, ContextMenuSection } from "./ContextMenu";

export type EditAction = "undo" | "redo" | "cut" | "copy" | "paste" | "selectAll";

/** A registered command, an edit on whatever had the focus before the menu opened,
 *  or something with the recent folders. */
export type MenuAction = { command: string } | { edit: EditAction } | { openFolder: string } | { clearRecent: true };

export type MenuEntry = { label: string } & (
  | { command: string }
  | { edit: EditAction; shortcut: string }
  | { submenu: "recentFolders" }
);

export interface MenuDefinition {
  id: string;
  label: string;
  /** Items between two separators. */
  groups: MenuEntry[][];
}

export const MENUS: MenuDefinition[] = [
  {
    id: "file",
    label: "파일",
    groups: [
      [
        { label: "새 대화", command: "chat.new" },
        { label: "폴더 열기…", command: "workspace.add" },
        { label: "최근 폴더 열기", submenu: "recentFolders" },
        { label: "저장", command: "editor.save" },
      ],
      [{ label: "설정", command: "settings.open" }],
      [{ label: "창 닫기", command: "window.close" }],
    ],
  },
  {
    id: "edit",
    label: "편집",
    groups: [
      [
        { label: "실행 취소", edit: "undo", shortcut: "Ctrl+Z" },
        { label: "다시 실행", edit: "redo", shortcut: "Ctrl+Y" },
      ],
      [
        { label: "잘라내기", edit: "cut", shortcut: "Ctrl+X" },
        { label: "복사", edit: "copy", shortcut: "Ctrl+C" },
        { label: "붙여넣기", edit: "paste", shortcut: "Ctrl+V" },
      ],
      [{ label: "모두 선택", edit: "selectAll", shortcut: "Ctrl+A" }],
      [{ label: "파일에서 찾기", command: "view.search" }],
    ],
  },
  {
    id: "view",
    label: "보기",
    groups: [
      [{ label: "명령 팔레트", command: "center.commands" }],
      [
        { label: "익스플로러", command: "view.files" },
        { label: "찾기", command: "view.search" },
        { label: "깃", command: "view.git" },
        { label: "대화", command: "view.chats" },
      ],
      [
        { label: "사이드바 토글", command: "view.toggleSidebar" },
        { label: "하단 패널 토글", command: "view.togglePanel" },
      ],
      [
        { label: "심플 모드로 전환", command: "ui.simple" },
        { label: "테마 고르기…", command: "settings.appearance" },
      ],
    ],
  },
  {
    id: "go",
    label: "이동",
    groups: [
      [
        { label: "뒤로", command: "nav.back" },
        { label: "앞으로", command: "nav.forward" },
      ],
      [
        { label: "파일로 이동…", command: "center.files" },
        { label: "줄로 이동…", command: "center.line" },
      ],
    ],
  },
  {
    id: "terminal",
    label: "터미널",
    groups: [[{ label: "터미널 열기", command: "tab.terminal" }]],
  },
  {
    id: "help",
    label: "도움말",
    groups: [
      [
        { label: "업데이트 확인", command: "help.checkUpdate" },
        { label: "GitHub 페이지", command: "help.github" },
      ],
      [{ label: "정보", command: "settings.about" }],
    ],
  },
];

/** What had the focus before the menu opened. */
export interface EditTarget {
  /** "input": textarea or text input, "code": CodeMirror, "none": nothing editable (maybe selected page text). */
  kind: "input" | "code" | "terminal" | "editable" | "none";
  readOnly: boolean;
  /** Whether page text is selected; only read for "none". */
  hasSelection: boolean;
}

export function canEdit(action: EditAction, target: EditTarget): boolean {
  if (target.kind === "none") return action === "copy" && target.hasSelection;
  // The shell owns its input line: there is nothing to undo or cut.
  if (target.kind === "terminal") return action === "copy" || action === "paste" || action === "selectAll";
  if (target.readOnly) return action === "copy" || action === "selectAll";
  return true;
}

export interface MenuContext {
  /** A registered command, available or not. */
  command: (id: string) => Pick<Command, "shortcut" | "when"> | undefined;
  target: EditTarget;
  /** Command ids to disable although their command is available. */
  disabled?: readonly string[];
  recentFolders?: readonly RecentFolderItem[];
}

/** "최근 폴더 열기" with its submenu; disabled when there is nothing to list. */
function recentFoldersItem(
  menuId: string,
  label: string,
  folders: readonly RecentFolderItem[],
  actions: Map<string, MenuAction>,
): ContextMenuItem {
  const id = `${menuId}:recentFolders`;
  if (folders.length === 0) return { id, label, disabled: true };
  const items = folders.map((folder) => {
    const itemId = `${id}:${folder.path}`;
    actions.set(itemId, { openFolder: folder.path });
    return { id: itemId, label: folder.label, tooltip: folder.path, disabled: !folder.enabled };
  });
  const clearId = `${id}.clear`;
  actions.set(clearId, { clearRecent: true });
  return {
    id,
    label,
    children: [
      { id: "folders", items },
      { id: "clear", items: [{ id: clearId, label: "최근 기록 지우기" }] },
    ],
  };
}

/** Context menu sections for `menus`, and what each item id does.
 *  With `headings`, several menus make one list, each under its name. */
export function menuSections(
  menus: readonly MenuDefinition[],
  context: MenuContext,
  headings = false,
): { sections: ContextMenuSection[]; actions: Map<string, MenuAction> } {
  const actions = new Map<string, MenuAction>();
  const sections = menus.flatMap((menu) =>
    menu.groups.map((group, index): ContextMenuSection => ({
      id: `${menu.id}-${index}`,
      title: headings && index === 0 ? menu.label : undefined,
      items: group.map((entry): ContextMenuItem => {
        if ("submenu" in entry) return recentFoldersItem(menu.id, entry.label, context.recentFolders ?? [], actions);
        if ("edit" in entry) {
          const id = `${menu.id}:${entry.edit}`;
          actions.set(id, { edit: entry.edit });
          return { id, label: entry.label, shortcut: entry.shortcut, disabled: !canEdit(entry.edit, context.target) };
        }
        const id = `${menu.id}:${entry.command}`;
        const command = context.command(entry.command);
        const available = !!command && (!command.when || command.when()) && !context.disabled?.includes(entry.command);
        actions.set(id, { command: entry.command });
        return { id, label: entry.label, shortcut: command?.shortcut, disabled: !available };
      }),
    })),
  );
  return { sections, actions };
}

export interface AltTapEvent {
  type: string;
  key: string;
  code: string;
  ctrlKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
  repeat: boolean;
  isComposing: boolean;
}

/** Follows a lone press and release of the left Alt key. Any other key pressed
 *  meanwhile (Alt+←, Alt+Tab) cancels it; AltGr and 한/영 use the right one. */
export function altTapStep(armed: boolean, e: AltTapEvent): { armed: boolean; tap: boolean } {
  const isAlt = e.key === "Alt" && e.code === "AltLeft";
  const plain = isAlt && !e.ctrlKey && !e.shiftKey && !e.metaKey && !e.isComposing;
  if (e.type === "keydown") return { armed: plain && (armed || !e.repeat), tap: false };
  if (!isAlt) return { armed, tap: false };
  return { armed: false, tap: armed && plain };
}
