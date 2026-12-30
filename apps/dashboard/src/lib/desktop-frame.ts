import { desktopOs } from "./desktop-release";

/** The desktop app's window frame, on the document where the styles read it (globals.css). Apart
 *  from desktop.ts: every page has the mark, few need the bridge. */
const SIDEBAR_KEY = "roll:desktop-sidebar";

/**
 * Inline in the head, before the first paint: marks the document as the desktop app's
 * (`html[data-desktop]` its platform, `data-window` which window), so the frame is native from the
 * first frame (globals.css, "The desktop app's windows"). Uses nothing outside itself.
 */
export const DESKTOP_MARK = `(function(d,h){if(!d)return;h.dataset.desktop=d.platform==="darwin"?"mac":d.platform;h.dataset.window=d.window;try{if(localStorage.getItem(${JSON.stringify(SIDEBAR_KEY)})==="hidden")h.dataset.sidebar="hidden"}catch(e){}})(window.rollDesktop,document.documentElement)`;

/**
 * Beside it in the head: the computer a visitor is on (`html[data-os]`, none on a phone or in the app itself), so a page
 * says "Download for Mac" from its first paint (the `os-*` and `computer` variants in globals.css).
 */
export const OS_MARK = `(function(o){if(o&&!window.rollDesktop)document.documentElement.dataset.os=o})((${desktopOs.toString()})(navigator.userAgent,navigator.maxTouchPoints))`;

const sidebarListeners = new Set<() => void>();

/** Whether the desktop app's sidebar is hidden: kept on the document, where the styles read it. */
export const sidebarHidden = {
  subscribe(fn: () => void) {
    sidebarListeners.add(fn);
    return () => void sidebarListeners.delete(fn);
  },
  get: () => document.documentElement.dataset.sidebar === "hidden",
};

export function toggleSidebar(): void {
  const hide = !sidebarHidden.get();
  if (hide) document.documentElement.dataset.sidebar = "hidden";
  else delete document.documentElement.dataset.sidebar;
  try {
    localStorage.setItem(SIDEBAR_KEY, hide ? "hidden" : "shown");
  } catch {
    // It holds for this page.
  }
  for (const l of sidebarListeners) l();
}
