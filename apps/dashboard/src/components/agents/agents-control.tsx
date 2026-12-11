import { Plus } from "lucide-react";
import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { createPortal } from "react-dom";
import { activeClient, DEMO_OWNER, type AgentsClient } from "@/lib/agents-client";
import { rolling } from "@/lib/agents-graph";
import { agentsSurface, hashFor, hideAgents, isNewAgentKey, showAgents, useAgentsSurface, viewFromHash, writeAgentsUrl } from "@/lib/agents-surface";
import { useAgentNotifications } from "@/lib/agents-notify";
import type { AgentsServices } from "@/lib/agents-services";
import { desktop, useDesktop } from "@/lib/desktop";
import { useOwnerSettings } from "@/lib/owner-settings";
import { CenterNote, Trouble } from "./center-note";
import { Catch, useReported } from "../error-page";
import { isStaleChunkError } from "@/lib/stale-build";
import { btn } from "../ui";

/** The canvas and everything under it (the biggest part of the dashboard's code), loaded when the
 *  agents first open, or before that once the page is idle, never on a page's first load. */
let loaded: typeof import("./agents-page").AgentsSurface | null = null;
export const loadSurface = () =>
  Promise.all([import("./agents-page"), loadFrame()]).then(([m]) => {
    loaded = m.AgentsSurface;
    return m;
  });
/** The popup's frame and its motion (the motion library, the size of React's DOM half again), with
 *  the surface: warmed with it, never on a page's first load. */
let Frame: typeof import("./popup-frame").PopupPresence | null = null;
const loadFrame = () => import("./popup-frame").then((m) => (Frame = m.PopupPresence));
const LazyFrame = lazy(() => loadFrame().then((c) => ({ default: c })));
const LazySurface = lazy(() => loadSurface().then((m) => ({ default: m.AgentsSurface })));
import { NoOwner } from "./no-owner";
import { SignIn } from "../code/sign-in";
import { useAgentsSnapshot, useHold, useMarkDriver } from "./use-agents";
import { useAgentsConnection, useDemoParam } from "./use-connection";
import { GatewayMeHost } from "./gateway/me-host";

const loadMe = () => import("./gateway/me");

/**
 * The agents in the header of every dashboard page: how many are running and waiting, and "New
 * agent". Either opens the agents popup over the page (in the desktop app, the Agents window).
 * ⌘J toggles it, ⌘, opens the agents settings; `#agents`, `#agents/new` and `#agents/<thread>`
 * open it from a link. It also drives the shared logo (thinking while anything runs, success when
 * a run completes) and, by the owner's settings, the browser's notifications.
 */
export function AgentsControl({ pill = true }: { pill?: boolean } = {}) {
  const demo = useDemoParam();
  const conn = useAgentsConnection({ demo });
  // The page's own surface (`/dashboard/agents`) may show another owner: follow it.
  const active = useSyncExternalStore(activeClient.subscribe, activeClient.get, () => null);
  const client = active ?? conn.client;

  // The canvas's code, a few seconds after the page loaded and once the browser is idle: opening
  // the agents stays instant, and the page's own first load (its code and data) never shares the
  // network with it. Idle alone came while the page still waited for its data.
  useEffect(() => {
    const warm = () => void loadSurface().catch(() => {});
    let idle = 0;
    const t = setTimeout(() => {
      if ("requestIdleCallback" in window) idle = window.requestIdleCallback(warm, { timeout: 4000 });
      else warm();
    }, 3000);
    return () => {
      clearTimeout(t);
      if (idle) window.cancelIdleCallback(idle);
    };
  }, []);

  // ⌘J, and links that open the popup (before the popup writes its own state into the URL).
  useLayoutEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // ⌘N / ⌘⇧O: a new agent from any page (the open surface handles it itself).
      if (isNewAgentKey(e) && !agentsSurface.get().open && !(e.target as HTMLElement | null)?.closest?.(".xterm")) {
        e.preventDefault();
        showAgents({ kind: "new" });
        return;
      }
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey) return;
      if (e.key === ",") {
        // T3's ⌘, (its desktop menu's "Settings…"): the agents settings, beside the canvas.
        e.preventDefault();
        showAgents({ kind: "settings", target: "owner" });
        return;
      }
      if (e.key.toLowerCase() !== "j") return;
      e.preventDefault();
      if (agentsSurface.get().open) hideAgents();
      else showAgents({ kind: "canvas" });
    };
    const onHash = () => {
      const v = viewFromHash(window.location.hash);
      if (v) showAgents(v);
      // Back past the popup's entry: it closes.
      else if (agentsSurface.get().open) hideAgents();
    };
    onHash();
    window.addEventListener("keydown", onKey);
    window.addEventListener("hashchange", onHash);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("hashchange", onHash);
    };
  }, []);

  return (
    <>
      {/* Without the pill (the dashboard's sidebar shows the agents), Counts still drives the logo and the notifications. */}
      {client ? <Counts client={client} services={conn.services ?? undefined} pill={pill} /> : pill && <Pill count={0} waiting={0} />}
      <Popup client={conn.client} services={conn.services} error={conn.error} need={conn.need} admin={conn.admin} retry={conn.retry} demo={demo} />
      {/* "Your model access" (the account menu's), for everyone who uses a gateway: its code loads when it opens. */}
      <GatewayMeHost api={conn.services?.gateway} agentsOwner={client?.owner ?? null} load={loadMe} />
    </>
  );
}

function Counts({ client, services, pill }: { client: AgentsClient; services: AgentsServices | undefined; pill: boolean }) {
  useHold(client);
  const snap = useAgentsSnapshot(client);
  useMarkDriver(snap);
  // Notifications by the owner's settings, from every page (not only while the popup is open).
  const prefs = useOwnerSettings(services?.settings, client.owner, snap?.data.settings?.revision ?? 0);
  useAgentNotifications(snap?.data ?? null, prefs.settings.notifications, (thread) => showAgents({ kind: "thread", thread }));
  // The tray, badge and notifications of the desktop app's main window (a no-op in a browser).
  const inMain = typeof window !== "undefined" && desktop()?.window === "main";
  useDesktop(snap && inMain && client.owner !== DEMO_OWNER ? snap.data : null, (key) => key.startsWith("t:") && showAgents({ kind: "thread", thread: key.slice(2) }));
  if (!pill) return null;
  if (!snap) return <Pill count={0} waiting={0} />;
  const { busy, requests } = rolling(snap.data);
  // Waiting on you isn't running: those show as the waiting count.
  const running = busy.filter((t) => t.status !== "waiting");
  return <Pill count={running.length} waiting={requests.length} first={requests[0]?.thread ?? running[0]?.id} />;
}

/** `● 3 running · 1 waiting | + New agent`. */
function Pill({ count, waiting, first }: { count: number; waiting: number; first?: string }) {
  const live = count > 0 || waiting > 0;
  return (
    // Resting on it starts the canvas's code, if the idle warm-up hasn't yet.
    <div onPointerEnter={() => void loadSurface().catch(() => {})} className={`flex h-[30px] shrink-0 items-stretch overflow-hidden rounded-lg border text-[12px] transition-colors ${live ? "border-accent/40" : "border-line hover:border-line-2"}`}>
      <button
        onClick={() => showAgents(waiting > 0 && first ? { kind: "thread", thread: first } : { kind: "canvas" })}
        className={`flex items-center gap-2 px-2.5 whitespace-nowrap transition-colors hover:bg-panel-2 ${live ? "text-fg" : "text-muted hover:text-fg"}`}
        title={waiting > 0 ? "Answer what's waiting (⌘J for all agents)" : "Your agents (⌘J)"}
        aria-label={`Agents: ${count} running, ${waiting} waiting`}
      >
        <span className={`size-1.5 rounded-full ${count ? "pulse-dot bg-accent" : "bg-subtle"}`} aria-hidden />
        {count > 0 ? (
          <span>
            <span className="font-mono tabular-nums">{count}</span> running
          </span>
        ) : (
          <span>Agents</span>
        )}
        {waiting > 0 && (
          <span className="rounded-full bg-accent px-1.5 font-mono text-[10.5px] leading-[16px] font-semibold text-white tabular-nums" title={`${waiting} waiting for you`}>
            {waiting}
          </span>
        )}
      </button>
      <span className={`w-px ${live ? "bg-accent/30" : "bg-line"}`} aria-hidden />
      <button onClick={() => showAgents({ kind: "new" })} className="flex items-center gap-1 px-2.5 text-muted whitespace-nowrap transition-colors hover:bg-panel-2 hover:text-fg" title="Start a new agent" aria-label="New agent">
        <Plus className="size-3.5" />
        <span className="max-md:hidden">New agent</span>
      </button>
    </div>
  );
}

/** The agents over the page: the whole window, like an app of its own. */
function Popup({ client, services, error, need, admin, retry, demo }: Pick<ReturnType<typeof useAgentsConnection>, "client" | "services" | "error" | "need" | "admin" | "retry"> & { demo: boolean }) {
  const { open, view } = useAgentsSurface();

  // The URL says what's open, so a reload (or a copied link) comes back to it; opening the popup is
  // a history entry, so Back closes it.
  const wasOpen = useRef(false);
  useEffect(() => {
    const was = wasOpen.current;
    wasOpen.current = open;
    const { hash, pathname, search } = window.location;
    const want = open ? hashFor(view) : "";
    const shown = viewFromHash(hash);
    // Already showing it; a query after the view (`?linear=connected`) stays for whoever reads it.
    if (open ? shown !== null && hashFor(shown) === want : !shown) return;
    writeAgentsUrl(pathname + search + want, open ? 1 : 0, was ? 1 : 0);
  }, [open, view]);

  // The page behind doesn't scroll while it's open.
  useEffect(() => {
    if (!open) return;
    const prev = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    return () => {
      document.body.style.overflow = prev;
    };
  }, [open]);

  // Portaled only once mounted: the server renders nothing here.
  const [mounted, setMounted] = useState(false);
  const opened = useRef(false);
  useEffect(() => setMounted(true), []);
  // Mounted from its first opening on, so closing still plays the frame's exit.
  if (open) opened.current = true;
  if (!mounted || !opened.current) return null;
  const PopupPresence = Frame ?? LazyFrame;
  return createPortal(
    <Suspense fallback={null}>
      <PopupPresence open={open}>
          {client && services ? (
            // The surface's code can fail to arrive (a deploy replaced the build): it says so here,
            // and the page under the popup stays.
            <Catch fallback={(e) => <SurfaceFailed error={e} />}>
              <Suspense fallback={<CenterNote shimmer>Connecting…</CenterNote>}>
                {/* Already loaded (warmed, or opened before): straight in, no Suspense round. */}
                {(() => {
                  const Surface = loaded ?? LazySurface;
                  return <Surface client={client} services={services} demo={demo} admin={admin} chrome="popup" onClose={hideAgents} />;
                })()}
              </Suspense>
            </Catch>
          ) : (
            <CenterNote shimmer={!error} action={need === "owner" ? <NoOwner /> : retry ? <Trouble onRetry={retry} /> : need === "sign-in" ? <SignIn /> : undefined}>
              {error ?? "Connecting…"}
            </CenterNote>
          )}
      </PopupPresence>
    </Suspense>,
    document.body,
  );
}

/** The surface's code didn't load: why, in words, and Reload (a module that failed stays failed in this tab). */
function SurfaceFailed({ error }: { error: unknown }) {
  useReported("agents", error, isStaleChunkError(error));
  return (
    <CenterNote
      action={
        <button type="button" onClick={() => window.location.reload()} className={btn}>
          Reload
        </button>
      }
    >
      {isStaleChunkError(error) ? "The agents didn't load. roll was probably updated since this tab opened, or the connection dropped." : "The agents ran into a problem and stopped."}
    </CenterNote>
  );
}
