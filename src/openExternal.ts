import { openUrl } from "@tauri-apps/plugin-opener";
import { isWebUrl } from "./components/terminalLinks";

/** Opens a web link in the system browser. The only way the UI should open links. */
export async function openExternal(url: string): Promise<void> {
  if (!isWebUrl(url)) return;
  try {
    await openUrl(url);
  } catch (err) {
    console.error(`Failed to open ${url}:`, err);
  }
}
