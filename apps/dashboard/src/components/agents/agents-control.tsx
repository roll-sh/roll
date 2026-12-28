import { Plus } from "lucide-react";
import { useEffect, useLayoutEffect, useSyncExternalStore } from "react";
import { activeClient, DEMO_OWNER, type AgentsClient } from "@/lib/agents-client";
import { rolling } from "@/lib/agents-rolling";
import { agentsSurface, hideAgents, isNewAgentKey, showAgents } from "@/lib/agents-surface";
import { useAgentNotifications } from "@/lib/agents-notify";
import type { AgentsServices } from "@/lib/agents-services";
import { desktop, useDesktop } from "@/lib/desktop";
import { loadThen } from "@/lib/early";
import { useOwnerSettings } from "@/lib/owner-settings";
import { useAgentsSnapshot, useHold, useMarkDriver } from "./use-agents";
import { useAgentsConnection, useDemoParam } from "./use-connection";
import { GatewayMeHost } from "./gateway/me-host";

const loadMe = () => import("./gateway/me");

const loadSurface = () => import("./agents-page");

/** Dashboard shortcuts, activity, the shared logo and notifications. */
export function AgentsControl({ pill = true }: { pill?: boolean } = {}) {
  const demo = useDemoParam();
  const conn = useAgentsConnection({ demo });
  // The page's own surface (`/dashboard/agents`) may show another owner: follow it.
  const active = useSyncExternalStore(activeClient.subscribe, activeClient.get, () => null);
  const client = active ?? conn.client;

  // The canvas's code, a few seconds after the page loaded and once the browser is idle: opening
  // the agents stays instant, and the page's own first load (its code and data) never shares the
  // network with it. Idle alone came while the page still waited for its data. On Home a project's
  // page goes before it.
  useEffect(() => {
    const warm = () => loadThen(loadSurface);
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

  useLayoutEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // ⌘N / ⌘⇧O: a new agent from any page (the open surface handles it itself).
      if (isNewAgentKey(e) && !agentsSurface.get().open && !(e.target as HTMLElement | null)?.closest?.(".xterm")) {
        e.preventDefault();
        showAgents({ kind: "new" });
        return;
      }
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey) return;
      if (e.key === "," && !agentsSurface.get().open) {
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
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  return (
    <>
      {/* Without the pill (the dashboard's sidebar shows the agents), Counts still drives the logo and the notifications. */}
      {client ? <Counts client={client} services={conn.services ?? undefined} pill={pill} /> : pill && <Pill count={0} waiting={0} />}
      {/* "Your model access" (the account menu's), for everyone who uses a gateway: its code loads when it opens. */}
      <GatewayMeHost api={conn.services?.gateway} agentsOwner={client?.owner ?? null} load={loadMe} />
    </>
  );
}

function Counts({ client, services, pill }: { client: AgentsClient; services: AgentsServices | undefined; pill: boolean }) {
  useHold(client);
  const snap = useAgentsSnapshot(client);
  useMarkDriver(snap);
  // Notifications by the owner's settings, from every page.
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
