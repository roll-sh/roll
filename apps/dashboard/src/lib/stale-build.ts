/**
 * A tab outlives its build: after a deploy, a chunk it hasn't loaded yet may no longer be served
 * (an image keeps the last builds' assets, `assets.mjs`, but not forever, and not during a roll on
 * a node of the older build). The import then fails ("Importing a module script failed", "Failed
 * to fetch dynamically imported module"). One reload picks up the live build. Another within a
 * minute doesn't happen, so a real outage shows its error instead of reloading in a loop.
 *
 * TanStack Router's `lazyRouteComponent` reloads once on its own, but its guard is a
 * sessionStorage key per error message that is never cleared. Safari's message names no file, so
 * after one deploy a Safari tab never reloads again (the blank page of 2026-11-29). This guard is a
 * time window instead; with both, a route chunk still reloads at most once a minute.
 *
 * Before the app runs at all (its entry script or stylesheet didn't arrive), `boot-guard.ts` asks
 * once more and then reloads under the same guard.
 */

/** When this tab last reloaded for a new build (session storage), and how long until it may again. */
export const RELOAD_KEY = "roll:stale-build-reload";
export const RELOAD_WINDOW_MS = 60_000;

/** Whether `error` is a module (chunk) that failed to load, in any browser's words. */
export function isStaleChunkError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  return /Importing a module script failed|Failed to fetch dynamically imported module|error loading dynamically imported module|Unable to preload CSS/i.test(message);
}

/**
 * Load the live build once: at `to` (a path, query and hash: where a navigation was going when its
 * chunk failed, so the person lands where they clicked), else the page as it is. False, with nothing
 * done, if this tab did so in the last minute.
 */
export function reloadForNewBuild(to?: string, now = Date.now()): boolean {
  try {
    const last = Number(window.sessionStorage.getItem(RELOAD_KEY) ?? 0);
    if (now - last < RELOAD_WINDOW_MS) return false;
    window.sessionStorage.setItem(RELOAD_KEY, String(now));
  } catch {
    // No session storage (a locked-down browser): reloading without a guard could loop.
    return false;
  }
  const here = window.location.pathname + window.location.search + window.location.hash;
  if (to && to !== here) window.location.assign(to);
  else window.location.reload();
  return true;
}

let installed = false;

/**
 * Vite's own report of a chunk or its preloads failing to load, handled before it throws. It fires
 * before the navigation that needed the chunk commits, so `destination` says where that was.
 */
export function installStaleBuildReload(destination: () => string | undefined) {
  if (installed || typeof window === "undefined") return;
  installed = true;
  window.addEventListener("vite:preloadError", (event) => {
    if (reloadForNewBuild(destination())) event.preventDefault();
  });
}
