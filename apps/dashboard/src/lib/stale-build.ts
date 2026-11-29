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
 */

const KEY = "roll:stale-build-reload";
const WINDOW_MS = 60_000;

/** Whether `error` is a module (chunk) that failed to load, in any browser's words. */
export function isStaleChunkError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  return /Importing a module script failed|Failed to fetch dynamically imported module|error loading dynamically imported module|Unable to preload CSS/i.test(message);
}

/** Reload once to pick up the live build; false (and nothing done) if one just happened. */
export function reloadForNewBuild(now = Date.now()): boolean {
  try {
    const last = Number(window.sessionStorage.getItem(KEY) ?? 0);
    if (now - last < WINDOW_MS) return false;
    window.sessionStorage.setItem(KEY, String(now));
  } catch {
    // No session storage (a locked-down browser): reloading without a guard could loop.
    return false;
  }
  window.location.reload();
  return true;
}

let installed = false;

/** Vite's own report of a chunk or its preloads failing to load; handled before it throws. */
export function installStaleBuildReload() {
  if (installed || typeof window === "undefined") return;
  installed = true;
  window.addEventListener("vite:preloadError", (event) => {
    if (reloadForNewBuild()) event.preventDefault();
  });
}
