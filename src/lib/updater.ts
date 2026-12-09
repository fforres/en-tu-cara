// The "Updated to v<current>" notice. The update machinery itself — a check every
// 10 minutes, a quiet verified download, install on the user's say-so — lives in
// Rust (src-tauri/src/updates.rs); this file only tells the user when a new
// version has just taken over.
//
// Fired by the NEW version on its first launch, by comparing the running version
// against the last version we recorded. That requires the previous version to
// have recorded its version, so this code must ship in the version you update
// *from*.
//
// Distribution: see docs/RELEASING.md.
import {
  isPermissionGranted,
  requestPermission,
  sendNotification,
} from "@tauri-apps/plugin-notification";
import { load } from "@tauri-apps/plugin-store";
import { updatedNotice } from "./update-notice";

// Persisted in app_data_dir (survives the .app swap, unlike anything in-bundle).
const STORE_FILE = "update-state.json";
const LAST_VERSION_KEY = "lastRunVersion";

async function ensureNotificationPermission(): Promise<boolean> {
  if (await isPermissionGranted()) {
    return true;
  }
  return (await requestPermission()) === "granted";
}

async function notify(title: string, body: string): Promise<void> {
  try {
    if (await ensureNotificationPermission()) {
      sendNotification({ title, body });
    }
  } catch (error) {
    console.warn("[updater] notification failed:", error);
  }
}

/**
 * If this launch runs a different version than the last launch recorded, the app
 * was just updated — notify the user. Records the current version for next time.
 * Call once on startup (tray window). __APP_VERSION__ is injected by Vite.
 */
export async function notifyIfUpdated(): Promise<void> {
  const current = __APP_VERSION__;
  try {
    // Pre-authorize now so the post-update notification can actually show.
    await ensureNotificationPermission();
    const store = await load(STORE_FILE, { autoSave: true, defaults: {} });
    const last = await store.get<string>(LAST_VERSION_KEY);
    const notice = updatedNotice(last, current);
    if (notice) {
      await notify(notice.title, notice.body);
    }
    await store.set(LAST_VERSION_KEY, current);
  } catch (error) {
    console.warn("[updater] version-check failed:", error);
  }
}
