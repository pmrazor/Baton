/** Pure helpers for the crash screen (no React / Tauri imports). */

/** localStorage keys outside the `baton.` prefix that Baton owns. None today; add here if one appears. */
export const EXTRA_APP_STORAGE_KEYS: string[] = [];

/** The subset of `allKeys` that are Baton UI settings (safe to clear; conversations live on disk). */
export function appStorageKeys(allKeys: string[]): string[] {
  return allKeys.filter((k) => k.startsWith("baton.") || EXTRA_APP_STORAGE_KEYS.includes(k));
}

export function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message || error.name;
  if (typeof error === "string") return error;
  try {
    return JSON.stringify(error) ?? String(error);
  } catch {
    return String(error);
  }
}

/** Plain-text report shown on the crash screen and copied by the "복사" button. */
export function errorReport(error: unknown, componentStack?: string | null, version?: string): string {
  const lines = [`Error: ${errorMessage(error)}`];
  if (error instanceof Error && error.stack) lines.push("", error.stack);
  if (componentStack?.trim()) lines.push("", "Component stack:", componentStack.trim());
  lines.push("", `User agent: ${typeof navigator !== "undefined" ? navigator.userAgent : "unknown"}`);
  if (version) lines.push(`Version: ${version}`);
  return lines.join("\n");
}
