/** Helpers that keep references stable, so memoised components skip needless renders. */
import { useCallback, useInsertionEffect, useRef } from "react";
import type { Session } from "./types";

/** Same length and the same elements. */
export function sameItems<T>(a: readonly T[], b: readonly T[]): boolean {
  return a === b || (a.length === b.length && a.every((v, i) => Object.is(v, b[i])));
}

/** `prev` when it holds the same elements, else `next`. */
export function reuseArray<T>(prev: T[] | undefined, next: T[]): T[] {
  return prev && sameItems(prev, next) ? prev : next;
}

/** Copy the named fields; returns `prev` when none of them changed. */
export function pickStable<T extends object, K extends keyof T>(
  prev: Pick<T, K> | null | undefined,
  source: T,
  keys: readonly K[],
): Pick<T, K> {
  if (prev && keys.every((k) => Object.is(prev[k], source[k]))) return prev;
  const out = {} as Pick<T, K>;
  for (const k of keys) out[k] = source[k];
  return out;
}

/**
 * What the sidebar and the rail read from a conversation. They get only these
 * fields, so a streamed chunk (which changes `items`) doesn't re-render them,
 * and the compiler rejects reading a field that isn't tracked here.
 */
const LISTED_KEYS = ["key", "cwd", "title", "busy", "draft", "createdAt", "updatedAt", "lead", "tasks", "parent"] as const;
export type ListedSession = Pick<Session, (typeof LISTED_KEYS)[number]>;

/** The sessions as the sidebar shows them; reuses `prev` (rows and list) where nothing shown changed. */
export function listedSessions(prev: ListedSession[], sessions: Session[]): ListedSession[] {
  const byKey = new Map(prev.map((s) => [s.key, s]));
  return reuseArray(
    prev,
    sessions.map((s) => pickStable<Session, (typeof LISTED_KEYS)[number]>(byKey.get(s.key), s, LISTED_KEYS)),
  );
}

/** What the composer (with its usage ring) reads from the open conversation. */
export const COMPOSER_KEYS = [
  "key",
  "cwd",
  "draft",
  "attached",
  "attachError",
  "archived",
  "busy",
  "commands",
  "configOptions",
  "modes",
  "launch",
  "lead",
  "queued",
  "usage",
  "lastTurn",
] as const;
export type ComposerSession = Pick<Session, (typeof COMPOSER_KEYS)[number]>;

/** Another conversation working in the same folder, as the composer's warning lists it. */
export type OtherWork = Pick<Session, "key" | "title">;

/** Compute a value from its previous one, so a pure helper can hand back the same reference. */
export function useReused<T>(next: (prev: T | undefined) => T): T {
  const ref = useRef<T | undefined>(undefined);
  ref.current = next(ref.current);
  return ref.current;
}

/** A callback whose identity never changes and which always runs the latest `fn`. */
export function useStableCallback<A extends unknown[], R>(fn: (...args: A) => R): (...args: A) => R {
  const latest = useRef(fn);
  // Before layout effects and events, so nobody can call an outdated version.
  useInsertionEffect(() => {
    latest.current = fn;
  });
  return useCallback((...args: A) => latest.current(...args), []);
}
