import { REPORT_PATH } from "./client-errors";
import { RELOAD_KEY, RELOAD_WINDOW_MS } from "./stale-build";

/**
 * The page's own code failing to arrive, before any of it runs. A server-rendered page starts as
 * HTML (skeletons where its data goes) and becomes the app when its entry script loads; if that
 * script, a chunk it imports or the stylesheet doesn't arrive (a 404 from a node on another build
 * during a deploy's roll, a dropped connection), nothing of the app runs, so neither does
 * `stale-build.ts`, and the skeletons stay forever. This runs first, inline in the head:
 *
 * 1. an asset under `/assets/` that fails (the entry module script, its imports, a stylesheet) is
 *    asked for once more after `delayMs`;
 * 2. failing again, the page reloads, at most once a minute with `stale-build.ts`'s own guard (one
 *    key for both, so the two never reload a tab twice in a minute between them);
 * 3. if that reload already happened, it says so: one report (`stale`, so the
 *    `DashboardStaleErrors` metric counts it) and a notice with Reload, instead of skeletons.
 *
 * Once the app runs (`markBooted`), it stops: later chunks are Vite's (`vite:preloadError`).
 *
 * Inlined by its source (`bootGuardScript`), so it uses nothing outside itself.
 */
export function bootGuard(key: string, windowMs: number, delayMs: number, reportPath: string, reload: () => void = () => location.reload()) {
  const w = window as Window & { __rollBooted?: boolean };
  const tried: Record<string, true> = {};
  let gaveUp = false;

  const assetOf = (el: EventTarget | null): string | null => {
    const url =
      el instanceof HTMLScriptElement && el.type === "module" ? el.src : el instanceof HTMLLinkElement && el.rel === "stylesheet" ? el.href : "";
    return url && new URL(url, location.href).pathname.indexOf("/assets/") === 0 ? url : null;
  };

  const giveUp = (url: string) => {
    if (gaveUp) return;
    gaveUp = true;
    const path = new URL(url, location.href).pathname;
    try {
      navigator.sendBeacon(
        reportPath,
        JSON.stringify({ kind: "route", path: location.pathname, name: "ChunkLoadError", message: `The page's code didn't load: ${path}`, stack: [], stale: true }),
      );
    } catch {
      // Reporting must never be the second thing to break.
    }
    const show = () => {
      const box = document.createElement("div");
      box.setAttribute("role", "alert");
      box.className = "pop fixed inset-x-4 bottom-4 z-50 mx-auto flex max-w-md items-center gap-3 rounded-xl px-4 py-3 text-[13px] text-fg";
      const text = document.createElement("span");
      text.className = "min-w-0 flex-1 text-muted";
      text.textContent = "This page didn't load. roll was probably just updated, or the connection dropped.";
      const button = document.createElement("button");
      button.type = "button";
      button.className = "inline-flex h-8 shrink-0 items-center rounded-lg bg-fg px-3 text-[13px] font-medium text-bg";
      button.textContent = "Reload";
      button.addEventListener("click", () => reload());
      box.append(text, button);
      document.body.append(box);
    };
    if (document.body) show();
    else document.addEventListener("DOMContentLoaded", show);
  };

  const failed = (el: HTMLScriptElement | HTMLLinkElement, url: string) => {
    if (w.__rollBooted) return;
    if (tried[url]) {
      let last = Date.now();
      try {
        last = Number(sessionStorage.getItem(key) || 0);
        if (Date.now() - last >= windowMs) sessionStorage.setItem(key, String(Date.now()));
      } catch {
        // No session storage (a locked-down browser): reloading without a guard could loop.
      }
      if (Date.now() - last >= windowMs) reload();
      else giveUp(url);
      return;
    }
    tried[url] = true;
    setTimeout(() => {
      if (w.__rollBooted) return;
      const again = document.createElement(el.tagName.toLowerCase()) as HTMLScriptElement & HTMLLinkElement;
      if (el instanceof HTMLScriptElement) {
        again.type = "module";
        again.src = url;
      } else {
        again.rel = "stylesheet";
        again.href = url;
        again.addEventListener("load", () => el.remove());
      }
      again.nonce = el.nonce ?? "";
      if (el.crossOrigin !== null) again.crossOrigin = el.crossOrigin;
      el.after(again);
    }, delayMs);
  };

  // Errors on elements don't bubble; the window sees them while capturing.
  w.addEventListener(
    "error",
    (event) => {
      const url = assetOf(event.target);
      if (url) failed(event.target as HTMLScriptElement | HTMLLinkElement, url);
    },
    true,
  );
  // A stylesheet ahead of this script has finished by now (a script waits for the stylesheets
  // before it), and one that failed has no sheet.
  document.querySelectorAll("link[rel=stylesheet]").forEach((link) => {
    const url = assetOf(link);
    if (url && !(link as HTMLLinkElement).sheet) failed(link as HTMLLinkElement, url);
  });
}

/** The app is running: the boot guard stops (called once the router is up in the browser). */
export function markBooted() {
  (window as Window & { __rollBooted?: boolean }).__rollBooted = true;
}

/** The guard as an inline script, first in the document's head (`__root.tsx`). A function, so the
 *  browser's bundle, which never writes it, leaves its source out. */
export const bootGuardScript = () => `(${bootGuard.toString()})(${JSON.stringify(RELOAD_KEY)},${RELOAD_WINDOW_MS},1500,${JSON.stringify(REPORT_PATH)})`;
