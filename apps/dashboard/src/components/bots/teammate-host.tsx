import { useLocation } from "@tanstack/react-router";
import { Suspense, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { onDemand } from "@/components/on-demand";
import { useAgentsSurface } from "@/lib/agents-surface";
import { closeTeammate, PanelLinks, isExpandedPage, shellPresence, useTeammatePanel } from "@/lib/bots-panel";
import { useTeamFollow } from "@/lib/bots-team";
import { useOrgs } from "@/lib/org-scope";
import { useViewer } from "@/lib/viewer";

/** The panel's contents (every bots pane): loaded when it first opens, or once the page is idle. */
const Panel = onDemand(() => import("./teammate-panel").then((m) => m.TeammatePanel));

/** How long a closing panel takes to leave (the frame's 260 ms), before it unmounts. */
const LEAVE_MS = 260;

/**
 * The teammate panel's host, at the document's root (docs/code/bots.md §10.2): it outlives every
 * page, so a navigation never closes the panel or drops the team's streams. While a dashboard frame
 * is on the page it follows the viewer's bots (`useTeamFollow`) and shows the panel when it's open:
 * docked at the right edge, beside the page where the page keeps 700 px (the frame makes room for it:
 * `AppShell` from 1400 px, a public page from 1200), floating over the page below that, the whole screen on a phone. It slides in from the window's edge
 * (260 ms on the drawer curve) and back out the same way, inert as it goes; Escape and its × close
 * it, focus goes into it as it opens and back where it came from as it closes. On the panel's own
 * expanded pages (`/dashboard/bots/…`) it stays out of the way: the page is the panel there.
 */
export function TeammateHost() {
  // Nothing (not even the viewer's read) until a frame has mounted, so the page under it hydrates first.
  return useShellPresent() ? <Hosted /> : null;
}

function Hosted() {
  const viewer = useViewer();
  return viewer.status === "signed_in" ? (
    <PanelLinks.Provider value={true}>
      <Follow handle={viewer.handle} />
      <Frame />
    </PanelLinks.Provider>
  ) : null;
}

/** Whether a dashboard frame is on the page, believed gone only after a moment without one (a page change swaps frames). */
function useShellPresent(): boolean {
  const present = useSyncExternalStore(shellPresence.subscribe, shellPresence.get, () => false);
  const [kept, setKept] = useState(present);
  useEffect(() => {
    if (present) return setKept(true);
    const t = window.setTimeout(() => setKept(false), 400);
    return () => window.clearTimeout(t);
  }, [present]);
  return present || kept;
}

function Follow({ handle }: { handle: string | null }) {
  const { orgs, status } = useOrgs();
  const owners = handle && status !== "loading" ? [handle, ...orgs.map((o) => o.name)] : [];
  useTeamFollow(owners);
  useEffect(() => {
    const t = window.setTimeout(() => Panel.warm(), 3000);
    return () => window.clearTimeout(t);
  }, []);
  return null;
}

function Frame() {
  const panel = useTeammatePanel();
  // Over the agents popup while it's open (its frame is z-50; it makes room for the panel), under
  // the page's own dialogs otherwise.
  const { open: agentsOpen } = useAgentsSurface();
  const pathname = useLocation({ select: (l) => l.pathname });
  const docked = panel.open && !!panel.view && !isExpandedPage(pathname);
  // Mounted while open and while it leaves; `shown` drives the slide (set a frame after mounting, so it slides in).
  const [mounted, setMounted] = useState(docked);
  const [shown, setShown] = useState(docked);
  const view = useRef(panel.view);
  if (panel.view) view.current = panel.view;
  const aside = useRef<HTMLElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (docked) {
      const el = document.activeElement;
      opener.current = el instanceof HTMLElement && el !== document.body ? el : null;
      setMounted(true);
      const f = requestAnimationFrame(() => requestAnimationFrame(() => setShown(true)));
      return () => cancelAnimationFrame(f);
    }
    setShown(false);
    const t = window.setTimeout(() => setMounted(false), LEAVE_MS);
    // Focus left inside it counts as lost: back where it came from.
    if (aside.current?.contains(document.activeElement) && opener.current?.isConnected) opener.current.focus({ preventScroll: true });
    return () => window.clearTimeout(t);
  }, [docked]);
  // Into it as it opens (a row's click or Enter), unless something in it already has focus.
  useEffect(() => {
    if (shown && aside.current && !aside.current.contains(document.activeElement)) aside.current.focus({ preventScroll: true });
  }, [shown, panel.view]);
  if (!mounted || !view.current) return null;
  return (
    <aside
      ref={aside}
      data-agents
      data-panel
      tabIndex={-1}
      aria-label="Teammate"
      inert={!docked}
      onKeyDown={(e) => {
        if (e.key === "Escape" && !e.defaultPrevented && !(e.target instanceof HTMLTextAreaElement && e.target.value)) {
          e.preventDefault();
          closeTeammate();
        }
      }}
      className={`fixed inset-0 ${agentsOpen ? "z-[55]" : "z-[45]"} flex flex-col overflow-hidden bg-sheet outline-none md:inset-y-2 md:right-2 md:left-auto md:w-[460px] md:rounded-xl md:border md:border-line-2 md:shadow-sheet md:inset-shadow-highlight ${
        shown ? "translate-x-0 opacity-100 transition-[translate,opacity] duration-[260ms] ease-drawer" : "translate-x-[calc(100%+16px)] opacity-0 transition-[translate,opacity] duration-[260ms] ease-[cubic-bezier(0.4,0,0.2,1)]"
      } motion-reduce:transition-none`}
    >
      <Suspense fallback={<div className="shimmer px-5 py-5 text-[12.5px] text-muted">Opening…</div>}>
        <Panel view={view.current} />
      </Suspense>
    </aside>
  );
}
