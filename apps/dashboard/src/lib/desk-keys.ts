/**
 * The desks' keys (lib/desks.ts), the same on every page, in a field too:
 *
 * - ⌃1 to ⌃9 on a Mac, Alt+1 to Alt+9 elsewhere: that desk
 * - ⌃Tab and ⌃⇧Tab in the desktop app: the next one and the one before (a browser keeps those for its tabs)
 * - [ and ]: the one before and the next, when nothing is being typed (go-keys.tsx)
 *
 * The desktop app's menu has the same ones: a key the page took never reaches the menu.
 */
import { useEffect } from "react";
import { desktop } from "./desktop";
import { goDesk, stepDesk } from "./desk-switch";
import { desksState } from "./desks";

const mac = () => typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);

/** How a desk's own key is written, or nothing past the ninth. */
export const deskKey = (index: number) => (index > 8 ? "" : `${mac() ? "⌃" : "Alt+"}${index + 1}`);

export function onDeskKey(e: KeyboardEvent): boolean {
  // The Agents window has no desks: there they're the app's menu's, for the main window.
  if (e.defaultPrevented || e.metaKey || desktop()?.window === "agents") return false;
  if (e.key === "Tab" && e.ctrlKey && !e.altKey && desktop()) {
    stepDesk(e.shiftKey ? -1 : 1);
    return true;
  }
  const digit = /^Digit([1-9])$/.exec(e.code)?.[1];
  if (!digit || e.shiftKey || (mac() ? !e.ctrlKey || e.altKey : !e.altKey || e.ctrlKey)) return false;
  // Elsewhere than on a Mac those are the agents' views, on their canvas.
  if (!mac() && location.pathname.startsWith("/dashboard/agents")) return false;
  const desk = desksState().desks[Number(digit) - 1];
  if (desk) goDesk(desk.id);
  return !!desk;
}

export function useDeskKeys() {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!onDeskKey(e)) return;
      e.preventDefault();
      e.stopImmediatePropagation();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
}
