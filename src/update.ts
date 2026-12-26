import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import { api, type InstallKind } from "./api";
import { openExternal } from "./openExternal";

export const REPO_URL = "https://github.com/Baton-IDE/Baton";

/** Where package installs (deb/rpm/pacman) get the new version. */
export const RELEASES_URL = "https://github.com/Baton-IDE/Baton/releases/latest";

/**
 * "install": the updater downloads and replaces the app (macOS/Windows, AppImage).
 * "notify": a system package the updater must not touch; only point at the release.
 */
export type UpdateMode = "install" | "notify";

export function updateMode(kind: InstallKind): UpdateMode {
  return kind === "package" ? "notify" : "install";
}

let modePromise: Promise<UpdateMode> | null = null;

/** The update mode for this install, asked once; falls back to "install" if the backend can't tell. */
export function currentUpdateMode(): Promise<UpdateMode> {
  modePromise ??= api
    .appInstallKind()
    .then(updateMode)
    .catch((): UpdateMode => "install");
  return modePromise;
}

export function openReleasesPage() {
  return openExternal(RELEASES_URL);
}

/** "0.1.3" as-is; a pre-release keeps every number: "0.1.0-alpha.2" → "0.1.0 Alpha 2". */
export function formatVersion(v: string) {
  const m = /^(\d+\.\d+\.\d+)-([a-z]+)\.?(\d*)/i.exec(v);
  if (!m) return v;
  const stage = m[2].charAt(0).toUpperCase() + m[2].slice(1);
  return `${m[1]} ${stage}${m[3] ? ` ${m[3]}` : ""}`;
}

/** The newer release, or null when up to date. Throws if the check itself fails. */
export async function findUpdate(): Promise<Update | null> {
  return check();
}

/** Download, install and restart into the new version. */
export async function installUpdate(update: Update, onProgress: (percent: number | null) => void) {
  let total = 0;
  let received = 0;
  await update.downloadAndInstall((event) => {
    if (event.event === "Started") total = event.data.contentLength ?? 0;
    if (event.event === "Progress") {
      received += event.data.chunkLength;
      onProgress(total ? Math.round((received / total) * 100) : null);
    }
  });
  await relaunch();
}
