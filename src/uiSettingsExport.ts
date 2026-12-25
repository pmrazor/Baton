// Exports the choices kept only in localStorage to `<config>/ui-settings.json`,
// where the native app reads them.
import { api } from "./api";

/** The file's contract: add keys here, never rename one. */
const KEYS = [
  "baton.workspaces",
  "baton.workspace",
  "baton.activeSession",
  "baton.lastAgent",
  "baton.agentMode",
  "baton.team",
  "baton.uiMode",
  "baton.notifications",
  "baton.theme",
  "baton.recentFolders",
  "baton.recentCommands",
  "baton.extensionRegistry",
  "baton.blame",
  "baton.diffViewMode",
];

/** Launch options have a key per agent: `baton.launch.<agent>`. */
const LAUNCH_PREFIX = "baton.launch.";

type SettingsStorage = Pick<Storage, "getItem" | "key" | "length">;

const START_DELAY_MS = 5_000;
const INTERVAL_MS = 30_000;

/** The raw strings of the exported keys that exist. */
export function collectUiSettings(storage: SettingsStorage): Record<string, string> {
  const values: Record<string, string> = {};
  const launch = Array.from({ length: storage.length }, (_, i) => storage.key(i))
    .filter((key): key is string => !!key?.startsWith(LAUNCH_PREFIX))
    .sort();
  for (const key of [...KEYS, ...launch]) {
    const raw = storage.getItem(key);
    if (raw !== null) values[key] = raw;
  }
  return values;
}

interface ExportEnv {
  storage: () => SettingsStorage;
  save: (values: Record<string, string>) => Promise<unknown>;
  window: EventTarget;
  document: EventTarget & { visibilityState: string };
}

function browserEnv(): ExportEnv {
  return { storage: () => localStorage, save: api.saveUiSettings, window, document };
}

/**
 * Exports shortly after the start, then every 30 s and when the window is hidden
 * or left, whenever something changed. Returns the function that stops it.
 */
export function startUiSettingsExport(env: ExportEnv = browserEnv()): () => void {
  let exported: string | null = null;
  let saving = false;
  let again = false;
  let stopped = false;

  // One save at a time, so an older one can't land on top of a newer one.
  const run = async () => {
    if (stopped) return;
    if (saving) {
      again = true;
      return;
    }
    saving = true;
    try {
      const values = collectUiSettings(env.storage());
      const snapshot = JSON.stringify(values);
      // Nothing stored (e.g. just after a reset) must not replace an earlier export.
      if (snapshot !== exported && Object.keys(values).length > 0) {
        await env.save(values);
        exported = snapshot;
      }
    } catch (e) {
      console.warn("화면 설정을 내보내지 못했어요:", e);
    } finally {
      saving = false;
    }
    if (again) {
      again = false;
      void run();
    }
  };

  const onVisibility = () => {
    if (env.document.visibilityState === "hidden") void run();
  };
  const onPageHide = () => void run();

  const first = setTimeout(() => void run(), START_DELAY_MS);
  const every = setInterval(() => void run(), INTERVAL_MS);
  env.document.addEventListener("visibilitychange", onVisibility);
  env.window.addEventListener("pagehide", onPageHide);

  return () => {
    stopped = true;
    clearTimeout(first);
    clearInterval(every);
    env.document.removeEventListener("visibilitychange", onVisibility);
    env.window.removeEventListener("pagehide", onPageHide);
  };
}
