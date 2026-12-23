/** "최근 폴더 열기": the recently used folders, most recent first. */
import { folderKey } from "./concurrency";
import type { RecentFolderItem } from "./types";

const STORAGE_KEY = "baton.recentFolders";
export const MAX_RECENT_FOLDERS = 10;

/** Ids the macOS menu sends through `app-menu`. */
export const RECENT_MENU_PREFIX = "workspace.recent:";
export const CLEAR_RECENT_MENU_ID = "workspace.clearRecent";

export function sameFolder(a: string, b: string): boolean {
  return folderKey(a) === folderKey(b);
}

/** Moves `path` to the front. Returns `list` itself when it already is there. */
export function addRecent(list: string[], path: string): string[] {
  if (list[0] === path) return list;
  return [path, ...list.filter((p) => !sameFolder(p, path))].slice(0, MAX_RECENT_FOLDERS);
}

/** The list after `current` became the current folder. `null` (nothing stored yet)
 *  starts from the open folders, the last added one being the most recent. */
export function recordRecent(list: string[] | null, open: readonly string[], current: string | null): string[] | null {
  if (!current) return list;
  return addRecent(list ?? open.reduce<string[]>(addRecent, []), current);
}

/** `null` when nothing usable is stored; a cleared list is `[]`. */
export function parseRecent(raw: string | null): string[] | null {
  if (raw === null) return null;
  try {
    const value: unknown = JSON.parse(raw);
    if (!Array.isArray(value)) return null;
    const paths = value.filter((p): p is string => typeof p === "string" && p !== "");
    return paths.reduceRight<string[]>(addRecent, []);
  } catch {
    return null;
  }
}

export function readRecent(): string[] | null {
  try {
    return parseRecent(localStorage.getItem(STORAGE_KEY));
  } catch {
    return null;
  }
}

export function writeRecent(list: string[]): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(list));
  } catch {
    // Ignore: storage may be unavailable.
  }
}

/** Folder names; folders sharing one also show their parents, as far as needed. */
export function folderLabels(paths: readonly string[]): string[] {
  const parts = paths.map((p) => p.split(/[\\/]/).filter(Boolean));
  const label = (i: number, depth: number) => {
    const name = parts[i][parts[i].length - 1] ?? paths[i];
    const parents = depth ? parts[i].slice(0, -1).slice(-depth).join("/") : "";
    return parents ? `${name} — ${parents}` : name;
  };
  const depths = paths.map(() => 0);
  for (;;) {
    const labels = depths.map((depth, i) => label(i, depth));
    let grew = false;
    labels.forEach((l, i) => {
      if (depths[i] < parts[i].length - 1 && labels.indexOf(l) !== labels.lastIndexOf(l)) {
        depths[i]++;
        grew = true;
      }
    });
    if (!grew) return labels;
  }
}

/** What the menus list: everything but the current folder. */
export function recentItems(
  list: readonly string[],
  current: string | null,
  gone: readonly string[],
): RecentFolderItem[] {
  const paths = list.filter((p) => !current || !sameFolder(p, current));
  const labels = folderLabels(paths);
  return paths.map((path, i) => ({ path, label: labels[i], enabled: !gone.includes(path) }));
}
