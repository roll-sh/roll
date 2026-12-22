/**
 * What the window may load, what goes to the system browser and which web permissions the page
 * gets. Ported in spirit from T3 Code's `apps/desktop/src/window/DesktopWindow.ts`
 * (`isSameOriginRendererNavigation`) and `electron/ElectronShell.ts` (`parseSafeExternalUrl`).
 */

/** The origins the window may show: the app's own plus any configured extras (sign-in). */
export interface Origins {
  app: string;
  extra: readonly string[];
  /** The API's origin: where a provider sends the browser back to (never shown in the two windows). */
  api: string;
}

/** `scheme://host[:port]` of an http(s) URL, or null. */
export function httpOrigin(raw: string): string | null {
  try {
    const url = new URL(raw);
    if (url.protocol !== "https:" && url.protocol !== "http:") return null;
    if (url.username || url.password) return null;
    return url.origin;
  } catch {
    return null;
  }
}

/** True when `target` may load inside the window. */
export function isInApp(origins: Origins, target: string): boolean {
  const origin = httpOrigin(target);
  return origin !== null && (origin === origins.app || origins.extra.includes(origin));
}

const EXTERNAL_PROTOCOLS = new Set(["https:", "http:", "mailto:"]);

/** The URL to hand to the system browser, or null when it must not be opened at all. */
export function externalUrl(raw: string): string | null {
  try {
    const url = new URL(raw);
    return EXTERNAL_PROTOCOLS.has(url.protocol) ? url.href : null;
  } catch {
    return null;
  }
}

/** roll's GitHub App being installed or changed: GitHub comes back with the `state` it was given. */
const APP_INSTALL = /^\/apps\/[^/]+\/installations\//;

/**
 * True for a trip: a page elsewhere that sends the browser back to roll when it's done (signing in
 * with GitHub or a company's provider, installing the GitHub App, connecting Linear or Slack).
 * roll ties each to a cookie of the browser that started it, so it can't finish in the system
 * browser: it needs this app's session.
 */
export function isTrip(origins: Origins, target: string): boolean {
  if (!httpOrigin(target)) return false;
  const url = new URL(target);
  if (!url.searchParams.get("state")) return false;
  const back = httpOrigin(url.searchParams.get("redirect_uri") ?? "");
  return back !== null ? back === origins.app || back === origins.api : APP_INSTALL.test(url.pathname);
}

export type NavigationDecision =
  | { action: "allow" }
  | { action: "main"; url: string }
  | { action: "trip"; url: string }
  | { action: "external"; url: string }
  | { action: "deny" };

/**
 * For `will-navigate`, `will-redirect` and `setWindowOpenHandler`. A page never opens windows:
 * one of the app's own pages asked for in a new window (a change's link in the Agents window)
 * shows in the main window, a trip gets a window of its own (`startTrip`, main.ts), and anything else goes to
 * the system browser.
 */
export function decideNavigation(origins: Origins, target: string, newWindow: boolean): NavigationDecision {
  if (!newWindow && isInApp(origins, target)) return { action: "allow" };
  if (newWindow && httpOrigin(target) === origins.app) return { action: "main", url: new URL(target).href };
  if (!newWindow && isTrip(origins, target)) return { action: "trip", url: new URL(target).href };
  const url = externalUrl(target);
  return url ? { action: "external", url } : { action: "deny" };
}

/**
 * Web permissions the app's own pages get. Everything else (camera, microphone, geolocation,
 * MIDI, HID, serial, USB, screen capture, pointer lock, `openExternal`, …) is denied, and nothing
 * is granted to any other origin or to subframes.
 */
const GRANTED = new Set(["notifications", "clipboard-sanitized-write", "fullscreen"]);

export function permissionAllowed(origins: Origins, permission: string, requestingUrl: string, isMainFrame: boolean): boolean {
  return isMainFrame && GRANTED.has(permission) && httpOrigin(requestingUrl) === origins.app;
}

/** What a trip's window does with a navigation: back at roll ends it, the web goes on, the rest stops. */
export function decideTrip(origins: Origins, target: string): "back" | "allow" | "deny" {
  const origin = httpOrigin(target);
  if (origin === null) return "deny";
  return origin === origins.app ? "back" : "allow";
}
