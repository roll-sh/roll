/**
 * The model gateway's popup (docs/code/gateway.md, "The popup"): the canvas's gateway card opens it.
 * A header that says what it is and where it runs (Move to…, the card's "…", close), a nav on the
 * left, and one pane at a time: Overview and Usage (`panes.tsx`), Connect (`keys.tsx`: its public
 * address and a key per person or computer), and Accounts, Machines and people, Request log and
 * Settings, which are Gateway settings' own rows (`GatewayRows`), never a copy of them. The nav's
 * foot says once where requests go out from.
 */

import { ArrowRightLeft, MoreHorizontal, Network, UserRound, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { reachable, type GatewayStatus } from "@/lib/agents-api";
import { gatewayOn } from "@/lib/agents-gateway";
import { ProviderMarks, useOneClick } from "../model-access";
import { Menu } from "../menu";
import { cn } from "../ui";
import { Connecting } from "../../loading";
import { DialogSheet, DialogTitle } from "../ui/dialog";
import { useAgents } from "../use-agents";
import { gatewayEntries, ManageLine, MoveToOrg, UpdateGatewayLine, useGatewayManage } from "./manage";
import { GatewayRows, type GatewayPart } from "./section";
import { message, Problem, smallBtn, useGatewayPlan, usePoll, type GatewayState } from "./shared";
import { ConnectPane, MemberLimits } from "./keys";
import { GuestAccess } from "./guests";
import { OrgModelAccess, OrgShares, useShares, useSharing } from "./sharing";
import { OverviewPane, UsagePane } from "./panes";
import { closeGatewayPopup, openGatewayMe, setGatewayTab, useGatewayPopup, type GatewayTab } from "./popup-state";

export { closeGatewayPopup, openGatewayMe, openGatewayPopup, type GatewayTab } from "./popup-state";

const setTab = setGatewayTab;

/** Its tabs that are Gateway settings' rows. */
const ROWS: Partial<Record<GatewayTab, GatewayPart[]>> = {
  accounts: ["accounts"],
  machines: ["members"],
  log: ["log"],
  settings: ["computer", "upstreams", "routes", "options"],
};

/**
 * Mounted once in the agents surface. It's the whole window's, not the surface's: portaled to
 * <body> (carrying the agents tokens, `useLayer`) at the dialogs' layer, its scrim over the
 * dashboard's sidebar and header and the agents page alike, never inside a transformed or clipped
 * ancestor. It grows from what opened it (`DialogSheet`), still under reduced motion.
 */
export function GatewayPopupHost() {
  const now = useGatewayPopup();
  return (
    <DialogSheet
      open={now.open}
      onClose={closeGatewayPopup}
      label="Model gateway"
      viewportClassName="fixed inset-0 z-[125] grid place-items-center p-2 sm:p-6"
      className="flex h-[min(820px,100%)] w-[min(1180px,100%)] min-w-0 flex-col overflow-hidden rounded-2xl border border-line-2 bg-sheet text-fg shadow-sheet inset-shadow-highlight"
    >
      <GatewayPopup tab={now.tab} />
    </DialogSheet>
  );
}

const NAV: { tab: GatewayTab; label: string }[] = [
  { tab: "overview", label: "Overview" },
  { tab: "usage", label: "Usage" },
  { tab: "accounts", label: "Accounts" },
  { tab: "machines", label: "Machines and people" },
  { tab: "orgs", label: "Organizations" },
  { tab: "connect", label: "Connect" },
  { tab: "log", label: "Request log" },
  { tab: "settings", label: "Settings" },
];

/** What every pane reads: the plan, the host and its commands, and its status while the popup's open. */
export interface GatewayView extends GatewayState {
  gw: ReturnType<typeof gatewayOn> | null;
  /** The host is connected and runs it. */
  live: boolean;
  status: GatewayStatus | null;
  hostName: string;
}

function GatewayPopup({ tab }: { tab: GatewayTab }) {
  const g = useGatewayPlan();
  const { client, owner, services } = useAgents();
  const one = useOneClick();
  const manage = useGatewayManage();
  const host = g.host;
  const gw = useMemo(() => (host ? gatewayOn(client, host) : null), [client, host]);
  const live = !!host && reachable(host) && !!g.info;
  const [status, setStatus] = useState<GatewayStatus | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  usePoll(live, 15_000, async () => {
    if (!gw) return;
    try {
      setStatus(await gw.status());
      setProblem(null);
    } catch (e) {
      setProblem(message(e));
    }
  });
  // A move or a removal finished: read the plan again (the host changed, or it's gone).
  const busy = manage.state.phase === "busy";
  const wasBusy = useRef(busy);
  useEffect(() => {
    if (wasBusy.current && !busy) void g.reload();
    wasBusy.current = busy;
  }, [busy, g]);
  const hostName = host?.name ?? "its computer";
  const view: GatewayView = { ...g, gw, live, status, hostName };
  const plan = g.plan;
  // A person's gateway in the organizations they run; an organization without one on somebody's.
  const shares = useShares(services?.gateway, owner, !!plan);
  const { sharing, reload: readSharing } = useSharing(services?.gateway, owner, plan === null);
  const tabs = NAV.filter((n) => n.tab !== "orgs" || shares.any);
  const machines = (plan?.members ?? []).length;
  const keys = (g.info?.clients ?? []).filter((c) => c.public).length;
  const accounts = (g.info?.accounts ?? []).length;
  const count: Partial<Record<GatewayTab, number>> = { accounts, machines: machines + keys, orgs: shares.all?.shares.length };
  const run = g.info?.run;
  const state = !plan ? (sharing?.shared ? "Shared" : plan === null ? "Not set up" : "Loading") : !host ? "Its computer is gone" : !reachable(host) ? "Offline" : !g.info ? "Not set up" : run?.state === "running" ? "Running" : run?.state === "failed" ? "Can't start" : "Stopped";
  const dot = state === "Running" || state === "Shared" ? "bg-ok" : state === "Can't start" || state === "Its computer is gone" ? "bg-danger" : "bg-faint";
  const meta = !plan ? [] : [
    `on ${hostName}`,
    `${accounts} account${accounts === 1 ? "" : "s"}`,
    [machines && `${machines} machine${machines === 1 ? "" : "s"}`, keys && `${keys} key${keys === 1 ? "" : "s"}`].filter(Boolean).join(", ") || "no machines yet",
    plan?.public?.on ? "Public" : null,
  ].filter((x): x is string => !!x);
  const entries = plan ? gatewayEntries(manage, plan, host, g.machines, false) : [];

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <header className="flex items-center gap-3 border-b border-line px-4 py-3.5 sm:px-5">
        <span className="grid size-9 shrink-0 place-items-center rounded-lg border border-line-2 bg-panel-2 text-muted inset-shadow-highlight" aria-hidden>
          <Network className="size-4" strokeWidth={1.75} />
        </span>
        <div className="min-w-0 flex-1">
          <DialogTitle className="text-[15px] font-[590] tracking-[-0.02em]">Model gateway</DialogTitle>
          <p className="mt-0.5 flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 text-[12px] text-muted">
            <span className="inline-flex items-center gap-1.5">
              <span className={cn("size-1.5 rounded-full", dot)} aria-hidden />
              {state}
            </span>
            {meta.map((m) => (
              <span key={m} className="inline-flex items-center gap-2">
                <span aria-hidden className="text-faint">
                  ·
                </span>
                {m}
              </span>
            ))}
          </p>
        </div>
        {plan && (
          <div className="flex shrink-0 items-center gap-1.5">
            {/* "Your model access": the same frame, this person's view of it. */}
            <button type="button" onClick={() => openGatewayMe(owner)} className={smallBtn} title="Your model access: your accounts, keys and usage">
              <UserRound className="size-3.5" /> You
            </button>
            <Menu
              label="Move the gateway to…"
              triggerClassName={cn(smallBtn, "max-sm:hidden")}
              trigger={
                <>
                  <ArrowRightLeft className="size-3.5" /> Move to…
                </>
              }
              items={entries[0]?.items?.map((t) => ({ ...t, disabled: t.disabled || busy })) ?? []}
            />
            <Menu label="Manage the gateway" triggerClassName={cn(smallBtn, "w-7 justify-center px-0")} trigger={<MoreHorizontal className="size-4" />} items={entries.slice(1)} />
          </div>
        )}
        <button type="button" onClick={closeGatewayPopup} aria-label="Close" className="grid size-8 shrink-0 place-items-center rounded-lg text-subtle transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg">
          <X className="size-4" strokeWidth={1.75} />
        </button>
      </header>
      <div className="flex min-h-0 flex-1 flex-col md:flex-row">
        {plan !== null && <nav className="flex shrink-0 flex-col border-line max-md:border-b md:w-56 md:border-r">
          <div role="tablist" aria-label="Model gateway" aria-orientation="vertical" className="flex gap-0.5 overflow-x-auto p-2 md:flex-col md:p-3">
            {tabs.map((n) => (
              <button
                key={n.tab}
                type="button"
                role="tab"
                id={`gw-tab-${n.tab}`}
                aria-selected={tab === n.tab}
                aria-controls="gw-pane"
                onClick={() => setTab(n.tab)}
                className={cn(
                  "flex h-8 shrink-0 items-center gap-2 rounded-lg px-2.5 text-left text-[13px] whitespace-nowrap transition-colors duration-150",
                  tab === n.tab ? "bg-fg/[0.07] text-fg" : "text-muted hover:bg-fg/[0.04] hover:text-fg",
                )}
              >
                <span className="flex-1">{n.label}</span>
                {count[n.tab] ? <span className="font-mono text-[11px] text-subtle tabular-nums">{count[n.tab]}</span> : null}
              </button>
            ))}
          </div>
          {/* THE NOTICE, once, where it's always in sight. */}
          <p className="mt-auto hidden px-5 pb-5 text-[11.5px] leading-snug text-subtle md:block">Requests go out from {hostName}: providers see its network and IP address.</p>
        </nav>}
        <section id="gw-pane" {...(plan === null ? {} : { role: "tabpanel", "aria-labelledby": `gw-tab-${tab}` })} className="min-h-0 min-w-0 flex-1 overflow-y-auto">
          <div className="space-y-2 px-4 pt-4 sm:px-6 sm:pt-5 empty:hidden">
            <ManageLine />
            {tab === "overview" && <UpdateGatewayLine host={host} />}
            {problem && <Problem>{problem}</Problem>}
            {g.error && <Problem>{g.error}</Problem>}
          </div>
          {plan === undefined ? (
            <div className="p-6"><Connecting shape="lines" rows={3} label="Loading the gateway…" /></div>
          ) : plan === null ? (
            sharing?.shared && services?.gateway ? (
              <OrgModelAccess gw={services.gateway} owner={owner} sharing={sharing} onChanged={readSharing} className="m-4 sm:m-6" />
            ) : (
              <>
                {services?.gateway && <OrgModelAccess gw={services.gateway} owner={owner} sharing={sharing} onChanged={readSharing} className="m-4 mb-0 sm:m-6 sm:mb-0" />}
                <NoGateway own={!!sharing?.mine} onSetup={() => one.start()} />
              </>
            )
          ) : tab === "orgs" ? (
            services?.gateway && (
              <>
                <OrgShares gw={services.gateway} owner={owner} shares={shares} onLimits={() => setTab("machines")} />
                <MoveToOrg all={shares.all} />
              </>
            )
          ) : ROWS[tab] ? (
            <div className="px-1 pb-4 sm:px-3">
              {tab === "machines" && <GuestAccess view={view} />}
              <GatewayRows g={g} onSetup={() => one.start(plan.host || undefined)} parts={ROWS[tab]} />
              {tab === "machines" && <MemberLimits view={view} />}
              {tab === "machines" && keys > 0 && (
                <p className="px-3.5 py-3 text-[12.5px] text-muted">
                  And {keys} key{keys === 1 ? "" : "s"} on its public address.{" "}
                  <button type="button" onClick={() => setTab("connect")} className="text-accent hover:underline">
                    Connect
                  </button>
                </p>
              )}
            </div>
          ) : (
            <div className="px-4 py-4 sm:px-6 sm:py-5">
              {tab === "overview" && <OverviewPane view={view} onAccounts={() => setTab("accounts")} />}
              {tab === "usage" && <UsagePane view={view} />}
              {tab === "connect" && <ConnectPane view={view} onGuests={() => setTab("machines")} />}
            </div>
          )}
          {plan && <p className="px-4 pb-4 text-[11.5px] leading-snug text-subtle md:hidden">Requests go out from {hostName}: providers see its network and IP address.</p>}
        </section>
      </div>
    </div>
  );
}

/** `own`: using the person's own is offered above it, so a second one is the quiet way. */
function NoGateway({ own, onSetup }: { own: boolean; onSetup: () => void }) {
  return (
    <div className="grid place-items-center px-6 py-16 text-center">
      <ProviderMarks className="mb-4 gap-3 [&>svg]:size-5" />
      <p className="text-[14px] font-medium">{own ? "Or set up a separate one" : "There's no gateway yet"}</p>
      <p className="mt-1 max-w-sm text-[12.5px] text-muted">Set up model access and every machine of yours reaches its models through one computer.</p>
      <button type="button" onClick={onSetup} className={cn(smallBtn, "mt-4")}>
        Set up model access
      </button>
    </div>
  );
}
