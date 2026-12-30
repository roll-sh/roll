/** Which computer a visitor is on. Apart from desktop-release.ts: every page has the mark, only the download page the files. */
export type DesktopOs = "mac" | "win" | "linux";
export const SYSTEM: Record<DesktopOs, string> = { mac: "Mac", win: "Windows", linux: "Linux" };

/** The computer a browser runs on; null on a phone or a tablet, which the app isn't for. Uses nothing outside itself: the page's head runs its text (`osMark`). */
export function desktopOs(userAgent: string, touchPoints = 0): DesktopOs | null {
  if (/iPhone|iPad|Android/.test(userAgent)) return null;
  // An iPad says it's a Mac; no Mac has a touch screen.
  if (/Macintosh/.test(userAgent)) return touchPoints > 1 ? null : "mac";
  if (/Windows/.test(userAgent)) return "win";
  return /Linux|X11/.test(userAgent) ? "linux" : null;
}

export type LinuxDistro = "arch" | "ubuntu" | "debian" | "fedora";

/** The distribution a browser on Linux names; most name none. */
export function linuxDistro(userAgent: string): LinuxDistro | null {
  const named = /Ubuntu|Debian|Fedora|Arch ?Linux/i.exec(userAgent)?.[0].toLowerCase();
  if (!named) return null;
  return named.startsWith("arch") ? "arch" : (named as LinuxDistro);
}

/**
 * Inline in the head, before the first paint: the visitor's computer (`html[data-os]`, none on a phone or in the app
 * itself), so a page says "Download for Mac" from the start (the `os-*` and `computer` variants in globals.css).
 */
export const osMark = () => `(function(o){if(o&&!window.rollDesktop)document.documentElement.dataset.os=o})((${desktopOs.toString()})(navigator.userAgent,navigator.maxTouchPoints))`;
