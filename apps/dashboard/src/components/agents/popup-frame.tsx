import { useReducedMotion } from "@roll/brand";
import { AnimatePresence, motion, type Transition } from "motion/react";
import { useEffect, useRef, type ReactNode } from "react";
import { DRAWER, FADE_IN, POP_OUT } from "@/lib/agents-motion";
import { hideAgents } from "@/lib/agents-surface";
import { isExpandedPage, useTeammatePanel } from "@/lib/bots-panel";
import { useEnteringValue, usePresenceTracks } from "./presence";

/** The agents popup under `AnimatePresence`: in while `open`, out and unmounted after. Its own
 *  module, loaded with the surface (agents-control.tsx), so motion isn't in every page's load. */
export function PopupPresence({ open, children }: { open: boolean; children: ReactNode }) {
  return <AnimatePresence>{open && <PopupFrame key="agents">{children}</PopupFrame>}</AnimatePresence>;
}

/**
 * The popup's frame: in as `.sheet-in` was (up 10px from 0.985 with a fade, on the drawer curve),
 * out the same way over 170 ms however it closes (⌘J, Escape, ×, the scrim), inert and hidden from
 * assistive tech as it goes, so a click lands on the page behind at once; then it unmounts. Was
 * gone in a frame. Not the shared dialog: the surface portals its own layers (the palette, toasts),
 * which a modal dialog's focus trap would shut out.
 */
export function PopupFrame({ children }: { children: ReactNode }) {
  const reduced = useReducedMotion();
  const none: Transition = { duration: 0 };
  const fade = useEnteringValue(0, 1);
  const scale = useEnteringValue(0.985, 1);
  const y = useEnteringValue(10, 0);
  const scrim = useEnteringValue(0, 1);
  const present = usePresenceTracks(
    [
      { value: fade, shown: 1, hidden: 0, enter: reduced ? none : FADE_IN, leave: reduced ? none : POP_OUT },
      { value: scale, shown: 1, hidden: 0.985, enter: reduced ? none : DRAWER, leave: reduced ? none : POP_OUT },
      { value: y, shown: 0, hidden: 10, enter: reduced ? none : DRAWER, leave: reduced ? none : POP_OUT },
      { value: scrim, shown: 1, hidden: 0, enter: reduced ? none : FADE_IN, leave: reduced ? none : POP_OUT },
    ],
    String(reduced),
  );
  // Not modal (the sidebar stays in reach), but opening it takes the keyboard there, unless
  // something inside already took focus (the New agent message box), and closing gives it back.
  const sheet = useRef<HTMLDivElement>(null);
  // A bot opened from the sidebar docks over the popup (teammate-host.tsx): where the popup keeps
  // 700 px beside it, the popup makes room as `AppShell` does, so the panel never covers the canvas.
  const panel = useTeammatePanel();
  const docked = panel.open && !!panel.view && typeof window !== "undefined" && !isExpandedPage(window.location.pathname);
  useEffect(() => {
    const el = sheet.current;
    const before = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    if (el && !el.contains(document.activeElement)) el.focus({ preventScroll: true });
    return () => {
      if (before?.isConnected && (!document.activeElement || document.activeElement === document.body || el?.contains(document.activeElement))) before.focus({ preventScroll: true });
    };
  }, []);
  return (
    <div className={`pointer-events-none fixed inset-0 z-50 *:pointer-events-auto ${present ? "" : "*:pointer-events-none"}`} data-state={present ? "open" : "closing"} inert={!present} aria-hidden={!present || undefined}>
      {/* From md up it sits beside the dashboard's sidebar (projects, running agents), which stays
          in reach: the agents are part of the page, not another one. */}
      <motion.div className="absolute inset-0 bg-(--scrim) backdrop-blur-[2px] md:left-56" style={{ opacity: scrim }} onMouseDown={hideAgents} aria-hidden />
      <motion.div
        ref={sheet}
        tabIndex={-1}
        role="dialog"
        aria-label="Agents"
        data-surface
        data-agents
        className={`absolute inset-0 overflow-hidden bg-bg text-fg transition-[right] duration-[260ms] ease-drawer motion-reduce:transition-none md:inset-y-2 md:right-2 md:left-56 md:rounded-xl md:border md:border-line-2 md:shadow-sheet outline-none ${
          docked ? "min-[1400px]:right-[476px]" : ""
        }`}
        style={{ opacity: fade, scale, y }}
      >
        {children}
      </motion.div>
    </div>
  );
}
