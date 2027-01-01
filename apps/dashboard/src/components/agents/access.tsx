/**
 * Model access on the canvas (docs/code/agents.md, "Endpoints" › "On the canvas";
 * docs/code/agents-design.md, "Model access"): the access cards (an endpoint profile, the model
 * gateway, the org's pool), the lines from machines to them, connecting by dragging a machine's
 * port onto a card or from its ⋯ menu (`ConnectPopover`), disconnecting from a hovered line, and
 * the canvas's "+ Add" menu.
 *
 * What it sends is what the settings send: `endpoint.set` with a key sealed in the browser to the
 * one machine (`setEndpointOn`), `endpoint.remove`, the gateway's join and leave, and the pool's
 * (the host seals the machine's key to it: no key is asked for). A key typed
 * here is never kept, shown or logged: it's sealed on Connect and the field empties first. The
 * lines are the machines' own reports (`deriveAccess`); what was asked and isn't reported yet is a
 * dashed line until it is.
 */

import { ArrowLeftRight, Cable, Cloud, Laptop, Link2, Network, Plus, Settings2, Sparkles, UserRound, UsersRound, type LucideIcon } from "lucide-react";
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { flushSync } from "react-dom";
import { GATEWAY_PORT, reachable, type EndpointProfile, type GatewayPlan, type Machine, type MachineId, type ProviderId } from "@/lib/agents-api";
import {
  asksKey,
  connectChoices,
  deriveAccess,
  GATEWAY_CARD,
  linkKey,
  onAccessChange,
  settled,
  type AccessCard,
  type AccessLink,
  type Pending,
  type PoolSummary,
} from "@/lib/agents-access";
import { joinProviders, joinUrl, listNames, reachLine } from "@/lib/agents-gateway";
import { accountsNeeded, gatewayProviders, ONE_CLICK_LINE, served } from "@/lib/model-access";
import type { CanvasLink } from "./agents-canvas";
import { endpointsLocked, setEndpointOn, specOf } from "./endpoint-settings";
import { GatewayMenu, ManageLine } from "./gateway/manage";
import { openGatewayMe, openGatewayPopup } from "./gateway/popup";
import { GatewayNotice } from "./gateway/notice";
import { readSharing, type Sharing } from "./gateway/sharing";
import { OneClickLine, ProviderList, ProviderMarks, useOneClick } from "./model-access";
import { PoolNotice } from "./pool-notice";
import { PoolOnSandbox, poolSettingsHref } from "./pool-sandbox";
import { Card, HoverActions, Tool } from "./nodes";
import { openSettings } from "./provider-setup";
import { field } from "./settings-ui";
import { showInboxToast } from "./threads-sidebar";
import { cn, Menu, MenuGroup, MenuGroupLabel, MenuItem, MenuPopup, MenuSeparator, MenuTrigger, Popover, PopoverPopup } from "./ui";
import { useKept } from "./ui/kept";
import type { MenuItem as MenuEntry } from "./menu";
import { useAgents } from "./use-agents";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A pending connect or disconnect that no record answered this long after is given up, saying so. */
export const PENDING_MS = 90_000;

export interface AccessCtx {
  cards: ReadonlyMap<string, AccessCard>;
  links: readonly AccessLink[];
  /** A machine's lines (what it goes through, what runs on it). */
  linksOf: (machine: MachineId) => readonly AccessLink[];
  /** Open the connect popover for a machine and a card. */
  connect: (machine: MachineId, card: string) => void;
  /** Machines can be connected from here (not a share, not read only). */
  editable: boolean;
  /** The owner's gateway plan (`null`: none, or not loaded yet). */
  plan: GatewayPlan | null;
  /** Whether the plan has been read (so a card doesn't offer setup before it knows). */
  planKnown: boolean;
  /** Without a plan: whose gateway the organization runs on, or the person's own it could. */
  sharing: Sharing | null;
  /** "Set up model access" in one click, quietly (`host`: on that machine instead of a new sandbox). */
  setUpAccess: (host?: MachineId) => void;
  /** The one click is running or failed: its line shows where the button was. */
  oneClick: boolean;
  /** The gateway's host as the machines' records have it (its accounts), if there's a gateway. */
  gatewayHost: Machine | undefined;
  /** Join a machine to the owner's gateway (every provider it can send, the others left where they are). */
  joinGateway: (machine: MachineId) => Promise<void>;
}

const AccessContext = createContext<AccessCtx | null>(null);
export const AccessProvider = AccessContext.Provider;

/** The canvas's model access, where there is a canvas (`null` elsewhere: a share, a test without it). */
export const useCanvasAccess = () => useContext(AccessContext);

/** Where machines reach models, loaded for the owner: profiles, the gateway plan, the org's pool. */

function useSources(machines: readonly Machine[]) {
  const { services, owner } = useAgents();
  const [profiles, setProfiles] = useState<EndpointProfile[] | null>(null);
  const [plan, setPlan] = useState<GatewayPlan | null>(null);
  const [planKnown, setPlanKnown] = useState(false);
  const [sharing, setSharing] = useState<Sharing | null>(null);
  const [pool, setPool] = useState<PoolSummary | null>(null);
  const live = useRef(0);
  const load = useCallback(async () => {
    if (!services) return;
    const n = ++live.current;
    const [ps, gp, pl] = await Promise.all([
      services.endpoints.list(owner).catch(() => null),
      // A read that failed (undefined) isn't "no gateway": the plan stays as last read (unknown at first).
      services.gateway ? services.gateway.get(owner).catch(() => undefined) : null,
      services.pool ? services.pool.get(owner).catch(() => null) : null,
    ]);
    const sh = gp === null && services.gateway ? await readSharing(services.gateway, owner) : null;
    if (n !== live.current) return;
    setProfiles(ps);
    if (gp !== undefined) {
      setPlan(gp);
      setSharing(sh);
      setPlanKnown(true);
    }
    setPool(pl);
  }, [services, owner]);
  // Again whenever a machine's endpoints change (a profile applied, a gateway joined anywhere), and
  // when the settings say profiles or the plan changed.
  const sig = machines.map((m) => `${m.id}:${(m.info?.settings?.endpoints ?? []).map((e) => `${e.id}=${(e.providers ?? []).join("+")}`).join(",")}`).join("|");
  useEffect(() => {
    void load();
  }, [load, sig]);
  useEffect(() => onAccessChange(() => void load()), [load]);
  return { profiles, plan, planKnown, sharing, pool, reload: load };
}

export interface AccessState {
  ctx: AccessCtx;
  cards: readonly AccessCard[];
  /** The lines as the canvas draws them. */
  links: readonly CanvasLink[];
  onDisconnect: (link: string) => void;
  /** The popover and the dialogs it opens, to render beside the canvas. */
  layer: ReactNode;
  /** "+ Add" (CLIProxyAPI pool): the pool made on a new sandbox, or its settings once there's one. */
  addPool: () => void;
  hasPool: boolean;
  /** "+ Add" (Model access): one click (the gateway on a new sandbox, every machine on it), or its settings once there's one. */
  addModelAccess: () => void;
}

/**
 * The canvas's model access for `machines`: the cards and lines, connecting and disconnecting,
 * and what's on its way. `reveal` brings an access card into view before its popover opens.
 */
export function useAccess(machines: readonly Machine[], reveal?: (key: string) => void): AccessState {
  const { client, services, owner, readOnly } = useAgents();
  const { profiles, plan, planKnown, sharing, pool, reload } = useSources(machines);
  const [pending, setPending] = useState<ReadonlyMap<string, Pending>>(new Map());
  const editable = !readOnly && !!services;
  const reported = useMemo(() => deriveAccess({ machines, profiles, plan, pool }), [machines, profiles, plan, pool]);
  const access = useMemo(() => (pending.size ? deriveAccess({ machines, profiles, plan, pool, pending }) : reported), [machines, profiles, plan, pool, pending, reported]);
  const byId = useMemo(() => new Map(machines.map((m) => [m.id, m])), [machines]);
  const cards = useMemo(() => new Map(access.cards.map((c) => [c.key, c])), [access.cards]);

  // What was asked goes once the machine's record says so, or after a while, saying it didn't.
  useEffect(() => {
    if (!pending.size) return;
    const now = Date.now();
    const late: string[] = [];
    const next = new Map(pending);
    for (const [k, p] of pending) {
      if (settled(p, reported.links.find((l) => l.key === k))) next.delete(k);
      else if (now - p.at > PENDING_MS) {
        next.delete(k);
        late.push(k);
      }
    }
    if (next.size !== pending.size) setPending(next);
    for (const k of late) {
      const [m, c] = k.slice(2).split(">");
      showInboxToast({ text: `${byId.get(m)?.name ?? m} didn't report the change to ${cards.get(c)?.name ?? "it"}: check its settings.`, error: true });
    }
    const t = setTimeout(() => setPending((p) => new Map(p)), 5_000);
    return () => clearTimeout(t);
  }, [pending, reported, byId, cards]);

  const mark = (k: string, p: Pending | null) =>
    setPending((all) => {
      const next = new Map(all);
      if (p) next.set(k, p);
      else next.delete(k);
      return next;
    });

  const [target, setTarget] = useState<{ machine: MachineId; card: string } | null>(null);
  const connect = useCallback(
    (machine: MachineId, card: string) => {
      if (!editable || cards.get(card)?.readOnly) return;
      reveal?.(card);
      setTarget({ machine, card });
    },
    [editable, cards, reveal],
  );

  /** Send it: a typed key sealed to the machine (`setEndpointOn`), or the gateway's join. */
  const send = async (card: AccessCard, machine: Machine, providers: ProviderId[], key: string | undefined, all: boolean) => {
    const k = linkKey(machine.id, card.key);
    mark(k, { op: "connect", providers, at: Date.now() });
    try {
      if (card.kind === "gateway") {
        if (!services?.gateway || !plan) throw new Error("Set up the gateway first.");
        const host = byId.get(plan.host);
        const url = joinUrl(machine, plan, host, host?.info?.settings?.gateway?.settings.port ?? GATEWAY_PORT);
        await services.gateway.join(owner, { machine: machine.id, ...(url ? { url } : {}), ...(all ? {} : { providers }) });
        await reload();
      } else if (card.kind === "pool") {
        if (!services?.pool?.join) throw new Error("Machines can't be connected to the pool here.");
        // Always named: the server's default counts providers the machine lists but hasn't installed.
        await services.pool.join(owner, { machine: machine.id, providers });
        await reload();
      } else if (card.spec) {
        await setEndpointOn(client, machine, specOf(card.spec, providers), key);
      }
    } catch (e) {
      mark(k, null);
      throw e;
    }
  };

  const onDisconnect = useCallback(
    (key: string) => {
      const l = access.links.find((x) => x.key === key);
      const m = l && byId.get(l.machine);
      const c = l && cards.get(l.card);
      if (!l || !m || !c) return;
      const what = `disconnect ${m.name} from ${c.name}`;
      // The gateway's and the pool's endpoints are the relay's to set and remove.
      const locked = c.kind === "gateway" || c.kind === "pool" ? null : endpointsLocked(m);
      if (locked) return showInboxToast({ text: `Couldn't ${what}: ${locked}`, error: true });
      mark(key, { op: "disconnect", providers: l.providers, at: Date.now() });
      const run = async () => {
        if (c.kind === "gateway") {
          await services!.gateway!.leave(owner, m.id);
          await reload();
        } else if (c.kind === "pool") {
          if (!services?.pool?.leave) throw new Error("machines can't be disconnected from the pool here");
          await services.pool.leave(owner, m.id);
          await reload();
        } else await client.run(m.id, { type: "endpoint.remove", endpoint: c.spec!.id }, "ok");
      };
      run().catch((e) => {
        mark(key, null);
        showInboxToast({ text: `Couldn't ${what}: ${message(e)}`, error: true });
      });
    },
    // `mark` only sets state.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [access.links, byId, cards, services, owner, client, reload],
  );

  const links = useMemo<CanvasLink[]>(
    () =>
      access.links.map((l) => {
        const c = cards.get(l.card);
        const m = byId.get(l.machine);
        // Only what needs attention is said on the line; what it carries shows on hover.
        const label = l.kind === "hosts" ? undefined : l.state === "pending" ? "connecting…" : l.state === "leaving" ? "disconnecting…" : l.state === "failed" ? "couldn't join" : undefined;
        const detail = l.kind === "hosts" ? undefined : carries(l.providers);
        const cut = editable && l.kind === "uses" && l.state !== "leaving" && !c?.readOnly && (l.state !== "pending" || c?.kind === "gateway" || c?.kind === "pool") ? `Disconnect ${m?.name ?? l.machine} from ${c?.name ?? "it"}?` : undefined;
        return { key: l.key, from: `m:${l.machine}`, to: l.card, kind: l.kind, state: l.state, ...(label ? { label } : {}), ...(detail ? { detail } : {}), ...(cut ? { cut } : {}) };
      }),
    [access.links, cards, byId, editable],
  );

  const one = useOneClick();
  const oneStart = one.start;
  const oneClick = one.state.phase !== "idle";
  // The hook's `start` is new each render; what it does isn't.
  const startRef = useRef(oneStart);
  startRef.current = oneStart;
  // Somebody who has model access of their own is offered it here first: the popup asks which.
  const mine = !!sharing?.mine;
  const setUpAccess = useCallback((host?: MachineId) => (mine && !host ? openGatewayPopup() : startRef.current(host)), [mine]);
  const gatewayHost = plan ? byId.get(plan.host) : undefined;
  const joinGateway = useCallback(
    async (machine: MachineId) => {
      const m = byId.get(machine);
      const card = cards.get(GATEWAY_CARD);
      if (!m || !card) throw new Error("Set up the gateway first.");
      const providers = joinProviders(m, new Set()) ?? (m.info?.providers ?? []).map((p) => p.id);
      await send(card, m, providers, undefined, !joinProviders(m, new Set()));
    },
    // `send` reads the same state.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [byId, cards, plan, services, owner],
  );
  const ctx = useMemo<AccessCtx>(
    () => ({ cards, links: access.links, linksOf: (m) => access.links.filter((l) => l.machine === m), connect, editable, plan, planKnown, sharing, setUpAccess, oneClick, gatewayHost, joinGateway }),
    [cards, access.links, connect, editable, plan, planKnown, sharing, setUpAccess, oneClick, gatewayHost, joinGateway],
  );

  const kept = useKept(target);
  const shown = kept.value;
  const card = shown ? cards.get(shown.card) : undefined;
  const machine = shown ? byId.get(shown.machine) : undefined;
  const [rent, setRent] = useState(false);
  const renting = useKept(rent);
  const addPool = useCallback(() => (pool ? window.location.assign(poolSettingsHref(owner)) : setRent(true)), [pool, owner]);
  const layer = (
    <>
      <Popover
        open={kept.open && !!card && !!machine}
        onOpenChange={(o) => !o && setTarget(null)}
        onOpenChangeComplete={(o) => !o && kept.onExited()}
      >
        {card && machine && (
          <ConnectPopover
            key={kept.key}
            card={card}
            machine={machine}
            link={access.links.find((l) => l.key === linkKey(machine.id, card.key) && l.kind === "uses")}
            plan={plan}
            machines={machines}
            onClose={() => setTarget(null)}
            onConnect={async (providers, key, all) => {
              await send(card, machine, providers, key, all);
              setTarget(null);
            }}
          />
        )}
      </Popover>
      {renting.value && <PoolOnSandbox key={renting.key} open={renting.open} onExited={renting.onExited} onClose={() => (setRent(false), void reload())} />}
    </>
  );
  // With a gateway already, "one click" is joining the machines that aren't on it: its settings.
  const addModelAccess = useCallback(() => (plan ? openSettings("owner", "Gateway") : sharing?.shared ? openGatewayPopup() : setUpAccess()), [plan, sharing, setUpAccess]);
  return { ctx, cards: access.cards, links, onDisconnect, layer, addPool, hasPool: !!pool, addModelAccess };
}

/** What a line carries, whole words only: "claude and codex", "claude, codex and 3 more". */
function carries(providers: readonly ProviderId[]): string {
  const names = providers.map((p) => p.replace(/^acp:/, ""));
  return names.length ? shortNames(names) : "Every provider";
}

/** Three names, or two and how many more. */
const shortNames = (names: readonly string[]) => (names.length <= 3 ? listNames(names) : `${names.slice(0, 2).join(", ")} and ${names.length - 2} more`);

const KIND_ICON: Record<AccessCard["kind"], LucideIcon> = { cliproxy: ArrowLeftRight, endpoint: Link2, gateway: Network, pool: UsersRound };

function KindTile({ kind, className }: { kind: AccessCard["kind"]; className?: string }) {
  const Icon = KIND_ICON[kind];
  return (
    <span className={cn("grid size-6 shrink-0 place-items-center rounded-md border border-line-2 bg-panel-2 text-muted inset-shadow-highlight", className)} aria-hidden>
      <Icon className="size-3.5" strokeWidth={1.75} />
    </span>
  );
}

const settingsOf = (c: AccessCard) => (c.kind === "gateway" ? () => openSettings("owner", "Gateway") : c.kind === "pool" ? undefined : () => openSettings("owner", "Endpoints"));

/** An access card: what it is, where it runs, who uses it, and its port on the right where lines come in. */
export function AccessNode({ cardKey }: { cardKey: string }) {
  const a = useCanvasAccess();
  const { client, owner } = useAgents();
  const c = a?.cards.get(cardKey);
  if (!a || !c) return null;
  const name = (id: MachineId) => client.data.machines.get(id)?.value.name ?? id;
  const users = a.links.filter((l) => l.card === c.key && l.kind === "uses" && l.state === "on");
  const host = c.host ? name(c.host) : null;
  const open = settingsOf(c);
  // The gateway's card opens its popup; its own buttons, links and menus keep their clicks.
  const popup =
    c.kind === "gateway" && (a.plan || a.sharing?.shared) && a.editable
      ? (e: React.MouseEvent<HTMLDivElement>) => {
          const t = e.target as HTMLElement;
          if (!t.closest("[data-card-open]") && t.closest("button, a, input, [role=menu], [role=menuitem], [data-nodrag]")) return;
          openGatewayPopup();
        }
      : undefined;
  return (
    <Card width={240} label={`${c.label} ${c.name}`} onClick={popup} className={c.readOnly ? "" : "[[data-connecting]_&]:border-accent/45 [[data-connecting]_&]:shadow-card-hover"}>
      <span aria-hidden data-port className={cn("absolute top-[24.5px] -right-[3.5px] size-[7px] rounded-full border transition-colors duration-150 [[data-greek]_&]:hidden", users.length ? "border-subtle bg-subtle" : "border-line-3 bg-panel")} />
      <div className="space-y-2 px-3 pt-2.5 pb-3">
        <div className="flex items-center gap-2.5">
          <KindTile kind={c.kind} />
          <div className="min-w-0 flex-1">
            <p className="font-mono text-[10.5px] tracking-[0.06em] text-subtle uppercase">
              {c.label}
            </p>
            <p data-title className="truncate text-[13.5px] font-semibold tracking-[-0.015em]">
              {c.name}
            </p>
          </div>
          {c.kind === "gateway" && a.plan && (
            <button
              data-nodrag
              type="button"
              onClick={() => openGatewayMe(owner)}
              aria-label="Your model access"
              title="Your model access: your accounts, keys and usage"
              className="grid size-6 shrink-0 place-items-center rounded-md text-subtle outline-none transition-colors hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-1 focus-visible:ring-accent/50"
            >
              <UserRound className="size-3.5" strokeWidth={1.75} />
            </button>
          )}
        </div>
        {c.kind !== "gateway" && (
          <p className="truncate font-mono text-[11px] text-subtle" title={c.detail}>
            {c.detail}
          </p>
        )}
        {c.kind === "gateway" && a.sharing?.shared && (
          <p className="truncate text-[11.5px] text-muted">
            From <span className="font-medium text-fg">@{a.sharing.shared.from.name}</span>
          </p>
        )}
        {host && (
          <p className="text-[11.5px] text-muted">
            Runs on <span className="font-medium text-fg">{host}</span>
          </p>
        )}
        {c.readOnly ? (
          <p className="text-[11.5px] leading-snug text-subtle">
            Bots only.{" "}
            <a data-nodrag href={poolSettingsHref(owner)} className="text-accent hover:underline">
              Pool settings
            </a>
          </p>
        ) : (
          <p className="text-[11.5px] text-subtle" title={users.length > 3 ? listNames(users.map((u) => name(u.machine))) : undefined}>
            {users.length ? `Used by ${shortNames(users.map((u) => name(u.machine)))}` : a.editable ? "No machine uses it: drag a machine's dot here." : "No machine uses it."}
          </p>
        )}
        {c.kind === "gateway" && <OneClickLine className="[&_span]:text-[11.5px]" />}
        {c.kind === "gateway" && <ManageLine className="[&_span]:text-[11.5px]" />}
        {c.kind === "gateway" && c.host && <GatewayAccounts host={c.host} editable={a.editable} />}
        {c.kind === "gateway" && host && users.some((u) => u.machine !== c.host) && (
          <GatewayNotice
            variant="brief"
            className="[[data-density=compact]_&]:hidden"
            host={host}
            who={{ kind: "machines", names: users.filter((u) => u.machine !== c.host).map((u) => name(u.machine)) }}
            fallback={false}
          />
        )}
        {c.kind === "pool" && !c.readOnly && (
          <>
            {users.some((u) => u.machine !== c.host) && (
              <PoolNotice variant="inline" className="[[data-density=compact]_&]:hidden" host={host} who={users.filter((u) => u.machine !== c.host).map((u) => name(u.machine))} sandbox={!!c.sandbox} />
            )}
            <a data-nodrag href={poolSettingsHref(owner)} className="block text-[11.5px] text-accent hover:underline">
              Pool settings
            </a>
          </>
        )}
      </div>
      {open && (
        <HoverActions>
          <Tool label={c.kind === "gateway" ? "Gateway settings" : "Endpoint profiles"} onClick={open}>
            <Settings2 />
          </Tool>
          {c.kind === "gateway" && a.editable && a.plan && (
            <GatewayMenu className="[&>button]:size-6" plan={a.plan} host={a.gatewayHost} machines={[...client.data.machines.values()].map((r) => r.value)} />
          )}
        </HoverActions>
      )}
    </Card>
  );
}

/**
 * The gateway card's accounts, a row per provider: what's connected ("Claude · 2 accounts") and
 * Connect, or Manage for the accounts and "Add another" (`ProviderList`). They're the gateway's:
 * every machine on it uses them.
 */
function GatewayAccounts({ host: hostId, editable }: { host: MachineId; editable: boolean }) {
  const a = useCanvasAccess();
  const host = a?.gatewayHost?.id === hostId ? a.gatewayHost : undefined;
  if (!host?.info?.settings?.gateway || (!host.online && !gatewayProviders(host).some(served))) return null;
  return (
    <div className="space-y-1 border-t border-line pt-2 [[data-density=compact]_&]:hidden">
      <p className="text-[11px] font-medium text-subtle">Your accounts</p>
      <ProviderList host={host} compact editable={editable} />
    </div>
  );
}

/**
 * Show the general setup prompt only for a known empty gateway. The launcher checks
 * the particular provider picked there.
 */
export function CardAccountNeeded({ machine }: { machine: Machine }) {
  const a = useCanvasAccess();
  if (!a?.editable || !a.gatewayHost) return null;
  if (!accountsNeeded(machine, a.plan, a.gatewayHost).length) return null;
  return (
    <p data-nodrag className="flex min-w-0 items-center gap-2 text-[11.5px] text-subtle">
      <ProviderMarks max={5} className="text-subtle" />
      <span className="sr-only">Your gateway has no account yet.</span>
      <button type="button" onClick={() => openGatewayPopup("accounts")} className="min-w-0 truncate text-accent hover:underline">
        Connect an account
      </button>
    </p>
  );
}

/** A machine card's port: drag it onto an access card to connect (filled while the machine goes through anything). */
export function MachinePort({ machine }: { machine: Machine }) {
  const a = useCanvasAccess();
  if (!a?.editable || !a.cards.size) return null;
  const on = a.linksOf(machine.id).some((l) => l.kind === "uses" && l.state !== "leaving");
  return (
    <span
      data-connect={machine.id}
      data-nodrag
      title="Drag onto a model access card to connect"
      aria-hidden
      className={cn(
        // Small and quiet; a wider invisible ring keeps it easy to grab. The accent only under the pointer.
        "absolute top-[min(max(50%,52px),calc(100%-14px))] -left-[3.5px] z-[1] size-[7px] -translate-y-1/2 cursor-crosshair rounded-full border transition-[scale,background-color,border-color] duration-150 before:absolute before:-inset-[5px] before:content-[''] hover:scale-150 hover:border-accent motion-reduce:hover:scale-100 [[data-greek]_&]:hidden",
        on ? "border-subtle bg-subtle" : "border-line-3 bg-panel",
      )}
    />
  );
}

/** What a machine's agents reach models through, by name: a chip each, and a click shows its card. Its own sign-ins when it goes through nothing. */
export function ViaChips({ machine }: { machine: Machine }) {
  const a = useCanvasAccess();
  const { focus } = useAgents();
  const via = (a?.linksOf(machine.id) ?? []).filter((l) => l.kind === "uses");
  if (!a || (!via.length && !machine.info?.providers.some((p) => p.installed && p.auth === "ready"))) return null;
  return (
    <ul aria-label="Model access" className="flex flex-wrap items-center gap-1 text-[11px] text-muted">
      {via.length ? <li className="mr-0.5 text-subtle">via</li> : <li title="Its agents use the accounts signed in on it, not a gateway">Its own sign-ins</li>}
      {via.map((l) => {
        const c = a.cards.get(l.card);
        const name = c?.name ?? l.card;
        const Icon = c && KIND_ICON[c.kind];
        const says = l.state === "failed" ? `Couldn't join ${name}${l.error ? `: ${l.error}` : ""}` : l.state === "pending" ? `Connecting to ${name}…` : `${carries(l.providers)} through ${name}`;
        return (
          <li key={l.key} className="flex min-w-0">
            <button
              type="button"
              data-nodrag
              onClick={() => focus(l.card)}
              aria-label={says}
              title={says}
              className={cn(
                "inline-flex h-5 min-w-0 items-center gap-1 rounded-md border px-1.5 outline-none transition-colors hover:border-line-3 hover:text-fg focus-visible:ring-1 focus-visible:ring-accent/50",
                l.state === "failed" ? "border-danger/40 text-danger" : l.state === "on" ? "border-line-2 text-fg/85" : "border-dashed border-accent/35",
              )}
            >
              {Icon && <Icon className={cn("size-3 shrink-0", l.state === "on" ? "text-subtle" : l.state === "failed" ? "" : "pulse-dot text-accent")} strokeWidth={1.75} />}
              <span className="truncate">{name}</span>
            </button>
          </li>
        );
      })}
    </ul>
  );
}

/** The ⋯ menu's "Connect to…": every access card, the pool's disabled with why. */
export function connectEntries(a: AccessCtx | null, machine: Machine): MenuEntry | null {
  if (!a?.editable || !a.cards.size) return null;
  return {
    label: "Connect to…",
    icon: <Cable />,
    // A submenu: its rows pick.
    onSelect: () => undefined,
    items: [...a.cards.values()].map((c) => ({ label: c.name, hint: c.label, disabled: !!c.readOnly, onSelect: () => a.connect(machine.id, c.key) })),
  };
}

const primaryBtn = "flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg shadow-card inset-shadow-highlight transition active:scale-[0.97] hover:opacity-90 disabled:opacity-50 motion-reduce:active:scale-100";

/**
 * "Connect <machine> to <card>": which providers (only those the card serves and the machine has;
 * the others shown with why), a key only when nothing would supply one, and Connect.
 */
export function ConnectPopover({
  card,
  machine,
  link,
  plan,
  machines,
  onConnect,
  onClose,
}: {
  card: AccessCard;
  machine: Machine;
  link?: AccessLink;
  plan: GatewayPlan | null;
  machines: readonly Machine[];
  /** Sends it; throws what to show. `all`: every provider (the gateway's join takes none named). */
  onConnect: (providers: ProviderId[], key: string | undefined, all: boolean) => Promise<void>;
  onClose: () => void;
}) {
  const choices = useMemo(() => connectChoices(card, machine, link), [card, machine, link]);
  const [picked, setPicked] = useState<ReadonlySet<ProviderId>>(() => new Set(choices.filter((c) => c.on).map((c) => c.id)));
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const gateway = card.kind === "gateway";
  const pool = card.kind === "pool";
  const host = gateway && plan ? machines.find((m) => m.id === plan.host) : undefined;
  const poolHost = pool && card.host ? machines.find((m) => m.id === card.host) : undefined;
  const blocked = gateway
    ? !plan
      ? "Set up the gateway first."
      : !reachable(machine)
        ? `${machine.name} isn't reachable now.`
        : null
    : pool
      ? machine.id === card.host
        ? `${machine.name} hosts the pool: its own bots reach it there.`
        : !reachable(machine)
          ? `${machine.name} isn't reachable now.`
          : null
      : endpointsLocked(machine);
  const askKey = !gateway && !pool && asksKey(card, machine);
  const usable = choices.filter((c) => !c.why);
  const chosen = usable.filter((c) => picked.has(c.id)).map((c) => c.id);
  const anchor = typeof document === "undefined" ? undefined : (document.querySelector<HTMLElement>(`[data-card][data-key="${CSS.escape(card.key)}"]`) ?? document.querySelector<HTMLElement>(`[data-card][data-key="m:${CSS.escape(machine.id)}"]`) ?? undefined);
  const submit = async () => {
    const typed = askKey ? key.trim() || undefined : undefined;
    // The key leaves the field (and the page's state) before anything is sent.
    flushSync(() => setKey(""));
    setBusy(true);
    setProblem(null);
    try {
      await onConnect(chosen, typed, chosen.length === usable.length);
    } catch (e) {
      setProblem(message(e));
      setBusy(false);
    }
  };
  return (
    <PopoverPopup anchor={anchor} side="right" align="start" sideOffset={12} aria-label={`Connect ${machine.name} to ${card.name}`} className="w-[300px] flex-col p-3 text-[12.5px]">
      <form
        className="space-y-2.5"
        onSubmit={(e) => {
          e.preventDefault();
          if (!busy && !blocked && chosen.length) void submit();
        }}
      >
        <div>
          <p className="text-[13px] font-[590] tracking-[-0.01em]">
            Connect {machine.name} to {card.name}
          </p>
          <p className="mt-1 leading-snug text-muted">
            {gateway
              ? "Its agents send these providers through the gateway instead of their own logins."
              : pool
                ? "Its agents send these providers through the org's pool, with a key of their own that the pool's machine seals to it."
                : `Its agents send these providers to ${card.name} instead of their own logins.`}
          </p>
        </div>
        {choices.length === 0 ? (
          <p className="text-subtle">No provider is installed on {machine.name} yet.</p>
        ) : (
          <ul className="space-y-0.5" aria-label="Providers">
            {choices.map((c) => (
              <li key={c.id}>
                <label className={cn("flex items-start gap-2 rounded-md px-1 py-1", c.why ? "cursor-not-allowed" : "cursor-pointer hover:bg-fg/[0.04]")}>
                  <input
                    type="checkbox"
                    disabled={!!c.why || busy}
                    checked={!c.why && picked.has(c.id)}
                    onChange={(e) =>
                      setPicked((s) => {
                        const n = new Set(s);
                        if (e.target.checked) n.add(c.id);
                        else n.delete(c.id);
                        return n;
                      })
                    }
                    className="mt-0.5 size-3.5 accent-[var(--accent)]"
                    aria-label={c.name}
                  />
                  <span className="min-w-0 flex-1">
                    <span className={c.why ? "text-subtle" : ""}>{c.name}</span>
                    {(c.why || c.now) && <span className="block text-[11.5px] leading-snug text-subtle">{c.why ?? `Now via ${c.now}: it moves here`}</span>}
                  </span>
                </label>
              </li>
            ))}
          </ul>
        )}
        {askKey && (
          <label className="block space-y-1">
            <span className="text-[11.5px] font-[510] text-muted">Key</span>
            <input
              type="password"
              autoComplete="off"
              spellCheck={false}
              aria-label="Key"
              value={key}
              onChange={(e) => setKey(e.target.value)}
              placeholder="Empty if it takes none"
              disabled={busy}
              data-1p-ignore
              data-lpignore="true"
              className={cn(field, "w-full font-mono text-[12px]")}
            />
            <span className="block text-[11.5px] leading-snug text-subtle">Sealed in your browser to {machine.name}: roll only carries it encrypted, and never shows it again.</span>
          </label>
        )}
        {gateway && plan && reachLine(machine, plan, host) && <p className="text-[11.5px] leading-snug text-subtle">{reachLine(machine, plan, host)}</p>}
        {gateway && host && <GatewayNotice host={host.name} self={machine.id === host.id} who={{ kind: "this" }} fallback={!!plan?.fallback} />}
        {pool && machine.id !== card.host && <PoolNotice host={poolHost?.name ?? null} who="this" sandbox={!!card.sandbox} />}
        {blocked && <p className="text-[12px] text-subtle">{blocked}</p>}
        {problem && (
          <p role="alert" className="text-[12px] text-danger">
            {problem}
          </p>
        )}
        <div className="flex items-center justify-end gap-1.5 pt-0.5">
          <button type="button" onClick={onClose} className="h-7 rounded-md px-2.5 text-[12px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
            Cancel
          </button>
          <button type="submit" disabled={busy || !!blocked || !chosen.length} className={primaryBtn}>
            {busy ? <span className="shimmer">Connecting…</span> : link ? "Save" : "Connect"}
          </button>
        </div>
      </form>
    </PopoverPopup>
  );
}

/** One row of "+ Add": its icon, what it is and a line on what it takes. */
function AddRow({ icon, title, line, onClick }: { icon: ReactNode; title: string; line: string; onClick: () => void }) {
  return (
    <MenuItem onClick={onClick} className="h-auto items-start gap-2.5 py-1.5">
      <span className="mt-0.5 grid size-[22px] shrink-0 place-items-center rounded-md border border-line-2 bg-panel-2 text-muted inset-shadow-highlight [&>svg]:size-3.5 [&>svg]:stroke-[1.75]">{icon}</span>
      <span className="min-w-0">
        <span className="block text-[12.5px] font-[510]">{title}</span>
        <span className="block text-[11.5px] text-subtle">{line}</span>
      </span>
    </MenuItem>
  );
}

/** The canvas toolbar's "+ Add": a machine (a sandbox or your computer), or a way to reach models. */
export function AddMenu(props: Parameters<typeof AddMenuButton>[0]) {
  return (
    <>
      <OneClickLine compact className="max-w-[320px] px-1" />
      <AddMenuButton {...props} />
    </>
  );
}

function AddMenuButton({
  onMachine,
  hasGateway,
  onPool,
  hasPool,
  onModelAccess,
}: {
  onMachine: (way: "sandbox" | "computer") => void;
  hasGateway: boolean;
  /** CLIProxyAPI on a sandbox for an org (after model access, which is the way in), or its settings. */
  onPool: () => void;
  hasPool: boolean;
  /** Model access in one click (the gateway on a new sandbox, every machine on it), or its settings once set up. */
  onModelAccess: () => void;
}) {
  return (
    <Menu>
      <MenuTrigger aria-label="Add" title="Add a machine or model access" className="flex h-7 items-center gap-1 rounded-md px-2 text-[12px] text-fg/85 transition-colors duration-150 hover:bg-panel-2 hover:text-fg data-popup-open:bg-fg/[0.07]">
        <Plus className="size-3.5 stroke-[1.75]" /> <span className="@max-[250px]/zoom:sr-only">Add</span>
      </MenuTrigger>
      <MenuPopup side="top" align="end" sideOffset={8} className="w-[284px]">
        <MenuGroup>
          <MenuGroupLabel>Machines</MenuGroupLabel>
          <AddRow icon={<Cloud />} title="Sandbox" line="roll hosts it for you" onClick={() => onMachine("sandbox")} />
          <AddRow icon={<Laptop />} title="Your computer" line="One command" onClick={() => onMachine("computer")} />
        </MenuGroup>
        <MenuSeparator />
        <MenuGroup>
          <MenuGroupLabel>Model access</MenuGroupLabel>
          {hasGateway ? (
            <AddRow icon={<Network />} title="Settings" line="Sign-ins, keys, machines and usage" onClick={onModelAccess} />
          ) : (
            <AddRow icon={<Sparkles />} title="Set up in one click" line={ONE_CLICK_LINE} onClick={onModelAccess} />
          )}
          <AddRow icon={<Link2 />} title="Custom endpoint" line="Any URL and key: OpenRouter, a proxy…" onClick={addEndpoint} />
          <AddRow icon={<UsersRound />} title={hasPool ? "Pool settings" : "CLIProxyAPI pool"} line="An org's subscriptions on a sandbox of its own" onClick={onPool} />
        </MenuGroup>
      </MenuPopup>
    </Menu>
  );
}

/** "+ Add → Endpoint": the owner's settings at their endpoint profiles, a new one open. */
function addEndpoint() {
  openSettings("owner", "Endpoints", (el) => el.querySelector<HTMLButtonElement>("[data-add-profile]")?.click());
}

export { GATEWAY_CARD };
