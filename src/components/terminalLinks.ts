/** Pure helpers for terminal links (no Tauri/xterm imports, so they can be unit-tested). */

/** A link opens only while the platform's modifier is held: Cmd on macOS, Ctrl elsewhere. */
export function shouldOpenTerminalLink(e: { ctrlKey: boolean; metaKey: boolean }, mac: boolean): boolean {
  return mac ? e.metaKey : e.ctrlKey;
}

/** Only web links open from the terminal; other schemes (file:, javascript:, …) are ignored. */
export function isWebUrl(uri: string): boolean {
  try {
    const u = new URL(uri);
    return u.protocol === "http:" || u.protocol === "https:";
  } catch {
    return false;
  }
}

/** Hover hint shown on the terminal while a link is under the pointer. */
export function terminalLinkHint(mac: boolean): string {
  return mac ? "⌘-클릭으로 링크를 열어요." : "Ctrl-클릭으로 링크를 열어요.";
}
