/**
 * Auto-update through electron-updater against a generic feed: `latest*.yml` in roll's rolling
 * `desktop-latest` release (scripts/feed.ts), or at `settings.autoUpdate.url`. A new version is
 * downloaded in the background and installed when the app quits.
 */
import type { Settings } from "./settings.ts";
import type { Log } from "./supervisor.ts";

/** As electron-builder.yml's `publish.url`. */
const FEED = "https://github.com/roll-sh/roll/releases/download/desktop-latest";

export interface Updater {
  check(): void;
}

/** Null when it's off, and when it can't start: the app opens either way. */
export function startUpdater(s: Settings["autoUpdate"], packaged: boolean, log: Log): Updater | null {
  if (!s.enabled || !packaged) return null;
  try {
    return start(s.url ?? FEED, log);
  } catch (e) {
    log.event(`updates are off: ${(e as Error).message}`);
    return null;
  }
}

function start(url: string, log: Log): Updater {
  // A plain require (main.cjs is CommonJS): ESM interop can't see electron-updater's getter exports.
  const { autoUpdater } = require("electron-updater") as typeof import("electron-updater");
  autoUpdater.logger = { info: log.event.bind(log), warn: log.event.bind(log), error: log.event.bind(log), debug() {} };
  autoUpdater.setFeedURL({ provider: "generic", url });
  autoUpdater.autoDownload = true;
  autoUpdater.autoInstallOnAppQuit = true;
  const check = () => {
    autoUpdater.checkForUpdatesAndNotify().catch((e: Error) => log.event(`update check failed: ${e.message}`));
  };
  check();
  setInterval(check, 6 * 60 * 60 * 1000).unref();
  return { check };
}
