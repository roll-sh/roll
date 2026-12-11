/**
 * Model access (docs/code/gateway.md, "One click"; `lib/model-access.ts`).
 *
 * - **One click, quietly** (`useOneClick`, `OneClickLine`): "Set up model access" runs every step
 *   without a dialog. Wherever it was pressed (and on the canvas's toolbar and gateway card) one
 *   calm line says it's going, with the step as a detail; a failure is one line with Try again,
 *   which waits for the sandbox it rented rather than renting another. The button's own line is
 *   THE NOTICE (`ONE_CLICK_LINE`): pressing it is the acknowledgement.
 * - **Your accounts** (`ProviderList`, `ConnectProvider`): the gateway's, which every machine on it
 *   uses. Per provider, a chooser (a `pop` popover): its subscription first, then its API key,
 *   then a custom endpoint. Several accounts of one provider take turns. Every provider shows
 *   whatever the host reports: one its roll can't sign in to says "Needs a gateway update", and its
 *   subscription row carries the update (`UpdateGateway`); the API key stays.
 * - **What a machine needs** (`AccountNeeded`): a machine that sends a provider through the gateway
 *   with nothing there to serve it gets "Connect <provider>" on its card and in the launcher.
 *
 * Nothing here holds a key or a sign-in's code: a key is sealed to the gateway in this browser, a
 * pasted callback address too, and both fields empty before anything is sent. The host is how the
 * gateway is reached, never what the person signs in to: the sign-in UI doesn't name it.
 */

import { Cable, Check, ChevronLeft, ClipboardCopy, ExternalLink, KeyRound, LogIn, Plus, Sparkles } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore, type ReactElement } from "react";
import { flushSync } from "react-dom";
import { GATEWAY_PORT, reachable, type GatewayAccount, type GatewayPlan, type GatewaySignin, type Machine, type MachineId } from "@/lib/agents-api";
import { accessChanged } from "@/lib/agents-access";
import { gatewayOn, joinProviders, joinUrl, KIND_PRESETS, reachLine } from "@/lib/agents-gateway";
import {
  accountsNeeded,
  gatewayName,
  gatewayProviders,
  gatewaySigninsOn,
  hostProblem,
  KEY_NAMES,
  MODEL_PROVIDERS,
  NEEDS_UPDATE,
  ONE_CLICK_LINE,
  served,
  setUpModelAccess,
  signinBlocked,
  signinName,
  stepWords,
  type AccessDeps,
  type AccessStep,
  type ModelProvider,
  type ProviderAccounts,
  type SigninDriver,
} from "@/lib/model-access";
import { copyPlain } from "@/lib/clipboard";
import { setAgentsView } from "@/lib/agents-surface";
import { confirmAction } from "@/components/confirm-dialog";
import { field } from "./settings-ui";
import { closeGatewayPopup, openGatewayPopup } from "./gateway/popup-state";
import { AccountLogo } from "./account-logos";
import { UpdateGateway } from "./gateway/manage";
import { GatewayNotice } from "./gateway/notice";
import { message, primaryBtn, smallBtn, useGatewayPlan } from "./gateway/shared";
import { cn, Popover, PopoverPopup, PopoverTrigger } from "./ui";
import { useAgents } from "./use-agents";

export { ONE_CLICK_LINE };

// ── one click, quietly ──

export type OneClickState =
  | { phase: "idle" }
  | { phase: "busy"; step: AccessStep | null; picked?: MachineId; rented?: MachineId; host?: MachineId }
  | { phase: "failed"; error: string; picked?: MachineId; rented?: MachineId; host?: MachineId };

let oneClick: OneClickState = { phase: "idle" };
/** Which run is the current one (a reset leaves an older one talking to nobody). */
let runs = 0;
let stopped = false;
const listeners = new Set<() => void>();
const setOneClick = (s: OneClickState) => {
  oneClick = s;
  for (const f of listeners) f();
};
const subscribe = (f: () => void) => (listeners.add(f), () => void listeners.delete(f));

/** Back to idle (a test between runs). */
export function resetOneClick() {
  runs++;
  setOneClick({ phase: "idle" });
}

/**
 * The one click, shared by every place that offers it: one run at a time, its state on every one
 * of them. `start(host)`: on that machine instead of a new sandbox.
 */
export function useOneClick() {
  const { client, services, owner } = useAgents();
  const state = useSyncExternalStore(subscribe, () => oneClick, () => oneClick);
  const run = async (picked: MachineId | undefined, rented: MachineId | undefined) => {
    if (oneClick.phase === "busy") return;
    const gw = services?.gateway;
    if (!services || !gw) return setOneClick({ phase: "failed", error: "This roll server has no gateway." });
    stopped = false;
    const gen = ++runs;
    const mine = () => gen === runs;
    let at: Extract<OneClickState, { phase: "busy" }> = { phase: "busy", step: null, ...(picked ? { picked } : {}), ...(rented ? { rented } : {}) };
    setOneClick(at);
    let shown = false;
    const deps: AccessDeps = {
      list: () => services.sandboxes.list(owner),
      create: (req) => services.sandboxes.create(owner, req),
      machines: () => Promise.resolve([...client.data.machines.values()].map((r) => r.value)),
      configure: async (h, settings) => void (await gatewayOn(client, h).configure(settings)),
      getPlan: () => gw.get(owner),
      savePlan: (p) => gw.save(owner, p),
      join: async (m) => {
        const providers = joinProviders(m, new Set());
        await gw.join(owner, { machine: m.id, ...(providers ? { providers } : {}) });
        const member = (await gw.get(owner))?.members?.find((x) => x.machine === m.id);
        if (member?.error) throw new Error(member.error);
      },
      sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
      now: () => Date.now(),
    };
    try {
      await setUpModelAccess(
        deps,
        picked ? { host: picked } : rented ? { rented } : {},
        (s) => {
          if (!mine()) return;
          at = { ...at, step: s, ...(s.step === "starting" ? { rented: s.id } : {}), ...(s.step === "configuring" ? { host: s.id } : {}) };
          setOneClick(at);
          // Saved: the gateway's card comes onto the canvas while the machines join.
          if (!shown && (s.step === "joining" || s.step === "joined")) {
            shown = true;
            accessChanged();
          }
        },
        () => stopped || !mine(),
      );
      if (mine()) setOneClick({ phase: "idle" });
    } catch (e) {
      if (mine()) setOneClick({ phase: "failed", error: message(e), ...(at.picked ? { picked: at.picked } : {}), ...(at.rented ? { rented: at.rented } : {}), ...(at.host ? { host: at.host } : {}) });
    } finally {
      accessChanged();
    }
  };
  return {
    state,
    start: (host?: MachineId) => void run(host, undefined),
    /** Again where it was: the host it reached, or the sandbox it rented (never a second one). */
    retry: () => {
      const s = oneClick;
      if (s.phase !== "failed") return;
      void run(s.host ?? s.picked, s.host ? undefined : s.rented);
    },
    /** Stop waiting for the sandbox to start: it stays in Sandboxes. */
    stop: () => {
      stopped = true;
    },
    dismiss: () => setOneClick({ phase: "idle" }),
  };
}

/**
 * The one click going on, in one line (nothing while idle): the step as a detail, or what failed
 * with Try again. `compact` (a toolbar): one line, the details in its title.
 */
export function OneClickLine({ className, compact = false }: { className?: string; compact?: boolean }) {
  const { state, retry, stop, dismiss } = useOneClick();
  if (state.phase === "idle") return null;
  const link = "text-[11.5px] text-muted underline-offset-2 hover:text-fg hover:underline";
  if (compact)
    return (
      <p data-nodrag role={state.phase === "failed" ? "alert" : "status"} className={cn("flex min-w-0 items-center gap-2 text-[12px] whitespace-nowrap", className)} title={state.phase === "failed" ? state.error : state.step ? stepWords(state.step) : undefined}>
        {state.phase === "failed" ? (
          <>
            <span className="min-w-0 truncate text-danger">Model access didn&apos;t set up</span>
            <button type="button" onClick={retry} className={link}>
              Try again
            </button>
          </>
        ) : (
          <span className="min-w-0 truncate shimmer">Setting up model access…</span>
        )}
      </p>
    );
  if (state.phase === "failed")
    return (
      <div data-nodrag className={cn("space-y-1", className)}>
        <p role="alert" className="text-[12px] leading-snug text-danger">
          {state.error}
        </p>
        <p className="flex items-center gap-3">
          <button type="button" onClick={retry} className={link}>
            Try again
          </button>
          <button type="button" onClick={dismiss} className={link}>
            Dismiss
          </button>
        </p>
      </div>
    );
  const detail = state.step ? stepWords(state.step) : undefined;
  return (
    // The step shows only where the line has room for it (never cut mid-word); its title has it always.
    <div className={cn("@container min-w-0", className)}>
    <p data-nodrag role="status" title={detail} className="flex min-w-0 items-baseline gap-2 text-[12px] whitespace-nowrap">
      <span className="shrink-0 shimmer">Setting up model access…</span>
      {detail && <span className="hidden min-w-0 truncate text-[11px] text-subtle @[22rem]:inline">{detail}</span>}
      {state.step?.step === "starting" && (
        <button type="button" onClick={stop} className="ml-auto shrink-0 rounded px-1 text-[11px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg" title="It keeps starting in Sandboxes; set model access up again once it's up">
          Stop
        </button>
      )}
    </p>
    </div>
  );
}

/**
 * Model access first in a machine's Endpoints: nothing once it uses the gateway (its endpoint,
 * below, says so with the notice), "Use <gateway>" when the owner has one, else "Set up model
 * access" with running it on this machine as the quiet way.
 */
export function MachineModelAccess({ machine, uses }: { machine: Machine; uses: boolean }) {
  const { services, owner, readOnly } = useAgents();
  const g = useGatewayPlan();
  const one = useOneClick();
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const member = g.plan?.members?.find((m) => m.machine === machine.id);
  const joined = !!member?.client && !member.error;
  const going = one.state.phase !== "idle";
  // Reload the plan once the one click settles here.
  const was = useRef(going);
  useEffect(() => {
    if (was.current && !going) void g.reload();
    was.current = going;
  }, [going, g]);
  const offer = !readOnly && !g.unavailable && g.plan !== undefined && !uses && !joined;
  const join = async () => {
    const api = services?.gateway;
    if (!g.plan || !api) return;
    setBusy(true);
    setProblem(null);
    try {
      const providers = joinProviders(machine, new Set());
      const url = joinUrl(machine, g.plan, g.host, g.info?.settings.port ?? GATEWAY_PORT);
      await api.join(owner, { machine: machine.id, ...(url ? { url } : {}), ...(providers ? { providers } : {}) });
      const error = (await api.get(owner))?.members?.find((x) => x.machine === machine.id)?.error;
      if (error) throw new Error(error);
    } catch (e) {
      setProblem(message(e));
    } finally {
      await g.reload();
      setBusy(false);
    }
  };
  const canHost = !hostProblem(machine);
  if (!offer) return null;
  return (
    <div className="px-3.5 py-3 text-[13px]" role="group" aria-label="Model access">
      <div className="flex flex-wrap items-start gap-3">
        <span className="grid size-6 shrink-0 place-items-center rounded-md border border-line-2 bg-panel-2 text-muted inset-shadow-highlight" aria-hidden>
          <Sparkles className="size-3.5" strokeWidth={1.5} />
        </span>
        <div className="min-w-0 flex-1">
          <h4 className="truncate font-medium tracking-[-0.01em]">{g.plan ? gatewayName(g.host) : "Model access"}</h4>
          <p className="mt-0.5 text-[12px] text-subtle">
            {g.plan
              ? (reachLine(machine, g.plan, g.host) ?? `Its agents reach their models through your gateway, with a key of ${machine.name}'s own.`)
              : "Your own gateway: every machine of yours on it, new sandboxes too. Connect your accounts when you need them."}
          </p>
        </div>
        {g.plan ? (
          <button type="button" disabled={busy || !reachable(machine)} onClick={() => void join()} className={primaryBtn}>
            {busy ? <span className="shimmer">Joining…</span> : `Use ${g.host?.name ?? "the gateway"}`}
          </button>
        ) : (
          !going && (
            <button type="button" onClick={() => one.start()} className={primaryBtn}>
              <Sparkles className="size-3.5" strokeWidth={1.5} /> Set up model access
            </button>
          )
        )}
      </div>
      {g.plan ? (
        <GatewayNotice className="mt-2.5" host={g.host?.name ?? "the gateway's computer"} who={{ kind: "this" }} fallback={!!g.plan.fallback} self={g.plan.host === machine.id} />
      ) : going ? (
        <OneClickLine className="mt-2 pl-9" />
      ) : (
        <p className="mt-2 pl-9 text-[11.5px] leading-snug text-subtle">
          {ONE_CLICK_LINE}
          {canHost && (
            <>
              {" "}
              <button type="button" onClick={() => one.start(machine.id)} className="text-muted underline-offset-2 hover:text-fg hover:underline">
                Run it on {machine.name} instead
              </button>
            </>
          )}
        </p>
      )}
      {(problem ?? member?.error) && (
        <p role="alert" className="mt-1.5 text-[12px] text-danger">
          {problem ?? member?.error}
        </p>
      )}
    </div>
  );
}

// ── your accounts ──

export const ACCOUNT_STATE: Record<GatewayAccount["state"], string> = { ready: "ready", refreshing: "refreshing", cooling: "cooling down", failed: "failed", signed_out: "signed out", paused: "paused" };

/** A provider's state in a few words: "2 accounts", "API key", "Not connected". */
export function accountsWords(p: ProviderAccounts): string {
  const n = p.accounts.length;
  const parts = [n ? `${n} ${n === 1 ? "account" : "accounts"}` : "", p.key ? "API key" : "", !n && !p.key && p.others.length ? `via ${p.others[0]}` : ""].filter(Boolean);
  return parts.length ? parts.join(" · ") : "Not connected";
}

/** Every account it has is failed or signed out, and nothing else serves it. */
const failing = (p: ProviderAccounts) => p.accounts.length > 0 && p.accounts.every((a) => a.state === "failed" || a.state === "signed_out") && !p.key && !p.others.length;

/** Connected ones first, each group in `MODEL_PROVIDERS`' order. */
const connectedFirst = (rows: ProviderAccounts[]) => [...rows.filter(served), ...rows.filter((p) => !served(p))];

/** What a provider's tile says under its name: its accounts and their state, or how it connects. */
function tileLine(p: ProviderAccounts, host: Machine): { text: string; dot?: string } {
  if (failing(p)) return { text: p.accounts.length === 1 ? "Signed out" : `${p.accounts.length} accounts, signed out`, dot: "bg-danger" };
  if (served(p)) {
    // Short enough for a tile: the accounts and how many rest, or what else serves it (its chooser has the rest).
    const n = p.accounts.length;
    const resting = p.accounts.filter((a) => a.state === "cooling").length;
    const text = n ? [`${n} ${n === 1 ? "account" : "accounts"}`, resting ? `${resting} resting` : ""].filter(Boolean).join(" · ") : accountsWords(p);
    return { text, dot: resting ? "bg-accent" : "bg-ok" };
  }
  if (signinBlocked(host, p.provider)) return { text: NEEDS_UPDATE };
  return { text: ["Subscription", p.provider.key && "API key"].filter(Boolean).join(" or ") };
}

/**
 * A row of small marks for "every provider" (an empty state, a card's "and more"): each mark once
 * (both Kimis share one), never a sentence naming them.
 */
export function ProviderMarks({ providers = MODEL_PROVIDERS, className, max = 8 }: { providers?: readonly ModelProvider[]; className?: string; max?: number }) {
  const seen = new Set<string>();
  const ids = providers.filter((p) => {
    const k = p.id.replace(/-ai$/, "");
    return !seen.has(k) && (seen.add(k), true);
  });
  return (
    <span aria-hidden className={cn("inline-flex shrink-0 items-center gap-1.5 text-muted", className)}>
      {ids.slice(0, max).map((p) => (
        <AccountLogo key={p.id} provider={p.id} className="size-3.5" />
      ))}
    </span>
  );
}

/** A provider's mark on a small raised tile (a tile, a chooser's row). */
export function MarkChip({ provider, className }: { provider: ModelProvider["id"]; className?: string }) {
  return (
    <span aria-hidden className={cn("grid size-8 shrink-0 place-items-center rounded-lg border border-line-2 bg-panel-2 text-fg inset-shadow-highlight", className)}>
      <AccountLogo provider={provider} className="size-4" />
    </span>
  );
}

export const tileClass =
  "flex w-full min-w-0 items-center gap-3 rounded-xl border border-line-2 bg-panel px-3 py-2.5 text-left outline-none inset-shadow-highlight transition-colors duration-150 hover:border-line-3 hover:bg-fg/[0.03] focus-visible:ring-1 focus-visible:ring-accent/50 data-popup-open:border-line-3 data-popup-open:bg-fg/[0.05] disabled:cursor-default";

/** A provider's tile: its mark, its name, and its accounts or how it connects. */
function ProviderTile({ p, host, ...button }: { p: ProviderAccounts; host: Machine } & React.ButtonHTMLAttributes<HTMLButtonElement>) {
  const line = tileLine(p, host);
  return (
    <button type="button" {...button} className={tileClass}>
      <MarkChip provider={p.provider.id} />
      <span className="min-w-0 flex-1">
        <span className="block truncate text-[13px] font-[510] tracking-[-0.01em]">{p.provider.name}</span>
        <span className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[11.5px] text-subtle">
          {line.dot && <span className={cn("size-1.5 shrink-0 rounded-full", line.dot)} aria-hidden />}
          <span className="truncate">{line.text}</span>
        </span>
      </span>
    </button>
  );
}

/** The last tile: any URL and key (the owner's endpoint profiles). */
function CustomEndpointTile({ onPick }: { onPick: () => void }) {
  return (
    <button type="button" onClick={onPick} className={tileClass}>
      <span aria-hidden className="grid size-8 shrink-0 place-items-center rounded-lg border border-dashed border-line-3 text-muted">
        <Cable className="size-4" strokeWidth={1.5} />
      </span>
      <span className="min-w-0 flex-1">
        <span className="block truncate text-[13px] font-[510] tracking-[-0.01em]">Custom endpoint</span>
        <span className="mt-0.5 block truncate text-[11.5px] text-subtle">Any URL and key</span>
      </span>
    </button>
  );
}

/**
 * Your accounts on the gateway, a provider at a time. `compact` (the canvas card): the connected
 * ones, each with Manage, then every other provider's mark and one Connect. Otherwise (the popup's
 * Accounts, Gateway settings) the picker: a tile per provider, connected ones first with their
 * accounts and state, each opening its chooser, and a custom endpoint last.
 */
export function ProviderList({ host, compact = false, editable = true }: { host: Machine; compact?: boolean; editable?: boolean }) {
  const rows = connectedFirst(gatewayProviders(host));
  if (compact) return <CardAccounts host={host} rows={rows} editable={editable} />;
  return (
    <ul aria-label="Your accounts" className="grid grid-cols-[repeat(auto-fill,minmax(210px,1fr))] gap-2">
      {rows.map((p) => {
        const label = served(p) ? `${p.provider.name} accounts` : `Connect ${p.provider.name}`;
        return (
          <li key={p.provider.id} className="min-w-0">
            {editable ? (
              <ConnectProvider host={host} provider={p.provider} side="bottom" trigger={<ProviderTile p={p} host={host} aria-label={label} />} />
            ) : (
              <ProviderTile p={p} host={host} disabled aria-label={label} />
            )}
          </li>
        );
      })}
      {editable && (
        <li className="min-w-0">
          <CustomEndpointTile onPick={openCustomEndpoint} />
        </li>
      )}
    </ul>
  );
}

/** The canvas card's accounts: the connected ones, then the others' marks and Connect (the popup's Accounts). */
function CardAccounts({ host, rows, editable }: { host: Machine; rows: ProviderAccounts[]; editable: boolean }) {
  const on = rows.filter(served);
  const off = rows.filter((p) => !served(p));
  const connect = (
    <button data-nodrag type="button" onClick={() => openGatewayPopup("accounts")} className="shrink-0 rounded px-1 text-[11.5px] text-accent outline-none hover:underline focus-visible:ring-1 focus-visible:ring-accent/50">
      {on.length ? "Connect" : "Connect an account"}
    </button>
  );
  return (
    <div className="space-y-1">
      {on.length > 0 && (
        <ul aria-label="Your accounts" className="-mx-1 space-y-px">
          {on.map((p) => (
            <li key={p.provider.id} className="flex min-w-0 items-center gap-2 rounded-md px-1 py-0.5 text-[11.5px]">
              <AccountLogo provider={p.provider.id} className={cn("size-3.5", failing(p) ? "text-danger" : "text-fg")} />
              <span className="min-w-0 flex-1 truncate">
                <span className="text-fg">{p.provider.name}</span>
                <span className={failing(p) ? "text-danger" : "text-subtle"}> · {failing(p) ? "signed out" : accountsWords(p)}</span>
              </span>
              {editable && (
                <ConnectProvider
                  host={host}
                  provider={p.provider}
                  trigger={
                    <button data-nodrag type="button" className="shrink-0 rounded px-1 text-[11.5px] text-muted outline-none hover:text-fg hover:underline focus-visible:ring-1 focus-visible:ring-accent/50" aria-label={`${p.provider.name} accounts`}>
                      Manage
                    </button>
                  }
                />
              )}
            </li>
          ))}
        </ul>
      )}
      {off.length > 0 && (
        <p className="flex min-w-0 items-center gap-2 text-[11.5px] text-subtle">
          <ProviderMarks providers={off.map((p) => p.provider)} max={6} className="text-subtle" />
          <span className="sr-only">{on.length ? "More providers" : "No account yet"}</span>
          <span className="flex-1" />
          {editable && connect}
        </p>
      )}
    </div>
  );
}

/**
 * "Connect an account": a popover from `trigger` with the picker (a row per provider, connected ones
 * first) and, once one's picked, its chooser, with Back to the list. Where a person is about to use
 * the gateway (the launcher), so it never leaves them.
 */
export function ConnectAccount({ host, trigger, side = "bottom", align = "start" }: { host: Machine; trigger: ReactElement; side?: "right" | "bottom" | "top" | "left"; align?: "start" | "center" | "end" }) {
  const { client } = useAgents();
  const [open, setOpen] = useState(false);
  const [picked, setPicked] = useState<ModelProvider | null>(null);
  const live = client.data.machines.get(host.id)?.value ?? host;
  const rows = connectedFirst(gatewayProviders(live));
  return (
    <Popover
      open={open}
      onOpenChange={(o) => {
        setOpen(o);
        if (o) setPicked(null);
      }}
    >
      <PopoverTrigger render={trigger} />
      <PopoverPopup side={side} align={align} sideOffset={8} aria-label={picked ? `Connect ${picked.name}` : "Connect an account"} className="w-[340px] flex-col p-1.5 text-[12.5px]">
        {picked ? (
          <ProviderPanel key={picked.id} host={live} provider={picked} onBack={() => setPicked(null)} onClose={() => setOpen(false)} />
        ) : (
          <div className="space-y-1">
            <p className="px-1.5 pt-1 text-[13px] font-[590] tracking-[-0.01em]">Connect an account</p>
            <p className="px-1.5 pb-0.5 text-[11.5px] leading-snug text-subtle">Every machine on your gateway uses it.</p>
            <ul aria-label="Providers" className="max-h-[min(360px,60vh)] space-y-px overflow-y-auto">
              {rows.map((p) => {
                const line = tileLine(p, live);
                return (
                  <li key={p.provider.id}>
                    <button type="button" onClick={() => setPicked(p.provider)} className={cn(choiceRow, "items-center")}>
                      <MarkChip provider={p.provider.id} className="size-7 rounded-md" />
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-[12.5px] font-[510]">{p.provider.name}</span>
                        <span className="flex min-w-0 items-center gap-1.5 text-[11.5px] text-subtle">
                          {line.dot && <span className={cn("size-1.5 shrink-0 rounded-full", line.dot)} aria-hidden />}
                          <span className="truncate">{line.text}</span>
                        </span>
                      </span>
                    </button>
                  </li>
                );
              })}
              <li>
                <button
                  type="button"
                  onClick={() => {
                    setOpen(false);
                    openCustomEndpoint();
                  }}
                  className={cn(choiceRow, "items-center")}
                >
                  <span aria-hidden className="grid size-7 shrink-0 place-items-center rounded-md border border-dashed border-line-3 text-muted">
                    <Cable className="size-3.5" strokeWidth={1.5} />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block text-[12.5px] font-[510]">Custom endpoint…</span>
                    <span className="block text-[11.5px] text-subtle">Any URL and key: OpenRouter, a proxy…</span>
                  </span>
                </button>
              </li>
            </ul>
          </div>
        )}
      </PopoverPopup>
    </Popover>
  );
}

/**
 * "Connect <provider>": a popover from `trigger` with the provider's accounts (when it has any)
 * and the ways to add one: its subscription (recommended), its API key, a custom endpoint.
 */
export function ConnectProvider({ host, provider, trigger, side = "right", align = "start", defaultOpen = false }: { host: Machine; provider: ModelProvider; trigger: ReactElement; side?: "right" | "bottom" | "top" | "left"; align?: "start" | "center" | "end"; defaultOpen?: boolean }) {
  const [open, setOpen] = useState(defaultOpen);
  const [key, setKey] = useState(0);
  return (
    <Popover
      open={open}
      onOpenChange={(o) => {
        setOpen(o);
        if (o) setKey((k) => k + 1);
      }}
    >
      <PopoverTrigger render={trigger} />
      <PopoverPopup side={side} align={align} sideOffset={8} aria-label={`Connect ${provider.name}`} className="w-[320px] flex-col p-1.5 text-[12.5px]">
        <ProviderPanel key={key} host={host} provider={provider} onClose={() => setOpen(false)} />
      </PopoverPopup>
    </Popover>
  );
}

type Stage = "accounts" | "choose" | "signin" | "key" | "update";

/** The chooser's content: the accounts, the three ways, then the one picked. */
export function ProviderPanel({ host, provider, onClose, onBack }: { host: Machine; provider: ModelProvider; onClose?: () => void; /** Back to the picker it came from. */ onBack?: () => void }) {
  const { client } = useAgents();
  // Live: what the host reports changes as accounts are added.
  const live = client.data.machines.get(host.id)?.value ?? host;
  const state = gatewayProviders(live).find((p) => p.provider.id === provider.id) ?? { provider, accounts: [], key: false, others: [] };
  const has = state.accounts.length > 0 || state.key;
  const [stage, setStage] = useState<Stage>(has ? "accounts" : "choose");
  const blocked = signinBlocked(live, provider);
  const inner = stage === "signin" || stage === "key" || stage === "update" || (stage === "choose" && has);
  const back = (
    <button type="button" onClick={() => (inner ? setStage(has ? "accounts" : "choose") : onBack?.())} className="flex items-center gap-0.5 rounded px-1 text-[11.5px] text-muted hover:text-fg">
      <ChevronLeft className="size-3.5" /> Back
    </button>
  );
  return (
    <div className="space-y-1.5">
      <div className="flex items-center gap-2 px-1.5 pt-1">
        <AccountLogo provider={provider.id} className="size-4 text-fg" />
        <p className="min-w-0 flex-1 truncate text-[13px] font-[590] tracking-[-0.01em]">{stage === "accounts" ? `Your ${provider.name} accounts` : has ? `Add another ${provider.name} account` : `Connect ${provider.name}`}</p>
        {(inner || onBack) && back}
      </div>
      {stage === "accounts" ? (
        <>
          <p className="px-1.5 text-[11.5px] leading-snug text-subtle">Every machine on your gateway uses them{state.accounts.length > 1 ? ", taking turns: when one hits its limit, the next one answers" : ""}.</p>
          {state.accounts.length > 0 && <Accounts host={live} accounts={state.accounts} />}
          {state.key && provider.key && (
            <p className="flex items-center gap-2 px-1.5 text-[12px] text-muted">
              <KeyRound className="size-3.5 shrink-0 text-subtle" aria-hidden /> {KEY_NAMES[provider.key]} API key
            </p>
          )}
          <button type="button" onClick={() => setStage("choose")} className={cn(choiceRow, "text-[12.5px]")}>
            <Plus className="size-3.5 text-muted" /> Add another {provider.name} account
          </button>
        </>
      ) : stage === "choose" ? (
        <ul className="space-y-0.5" aria-label="Ways to connect">
          <li>
            <Choice
              icon={<LogIn />}
              title={`Sign in with your ${provider.name} subscription`}
              line={blocked ?? `Your ${provider.name} plan, once, for every machine.`}
              {...(blocked ? {} : { badge: "Recommended" })}
              onClick={() => setStage(blocked ? "update" : "signin")}
            />
          </li>
          {provider.key && (
            <li>
              <Choice icon={<KeyRound />} title={`Use an ${KEY_NAMES[provider.key]} API key`} line={state.key ? "Replaces the key it has. Sealed in your browser." : "Sealed in your browser: roll never shows it again."} onClick={() => setStage("key")} />
            </li>
          )}
          <li>
            <Choice
              icon={<Cable />}
              title="Custom endpoint…"
              line="Any URL and key: OpenRouter, a proxy…"
              onClick={() => {
                onClose?.();
                openCustomEndpoint();
              }}
            />
          </li>
        </ul>
      ) : stage === "update" ? (
        <UpdateGateway host={live} provider={provider.name} onStarted={onClose} />
      ) : stage === "signin" ? (
        <SubscriptionSignIn signins={gatewaySigninsOn(client, live)} provider={provider} onAgain={() => setStage("choose")} />
      ) : (
        <ApiKey host={live} kind={provider.key!} />
      )}
    </div>
  );
}

const choiceRow = "flex w-full items-start gap-2.5 rounded-md px-1.5 py-1.5 text-left outline-none transition-colors hover:bg-fg/[0.06] focus-visible:bg-fg/[0.06] disabled:cursor-not-allowed disabled:hover:bg-transparent";

function Choice({ icon, title, line, badge, disabled, onClick }: { icon: ReactElement; title: string; line: string; badge?: string; disabled?: boolean; onClick: () => void }) {
  return (
    <button type="button" disabled={disabled} onClick={onClick} className={choiceRow}>
      <span className={cn("mt-0.5 grid size-[22px] shrink-0 place-items-center rounded-md border border-line-2 bg-panel-2 text-muted inset-shadow-highlight [&>svg]:size-3.5 [&>svg]:stroke-[1.75]", disabled && "opacity-50")}>{icon}</span>
      <span className="min-w-0 flex-1">
        <span className={cn("flex items-center gap-1.5 text-[12.5px] font-[510]", disabled && "text-subtle")}>
          {title}
          {badge && !disabled && <span className="rounded border border-line-2 px-1 py-px text-[10px] font-normal text-muted">{badge}</span>}
        </span>
        <span className="block text-[11.5px] leading-snug text-subtle">{line}</span>
      </span>
    </button>
  );
}

/** The owner's endpoint profiles with a new one open. */
function openCustomEndpoint() {
  closeGatewayPopup();
  setAgentsView({ kind: "settings", target: "owner" });
  if (typeof document === "undefined") return;
  let tries = 0;
  const find = () => {
    if (typeof document === "undefined") return;
    const el = document.querySelector<HTMLElement>('section[aria-label="Endpoints"]');
    if (el) {
      el.scrollIntoView?.({ block: "start" });
      el.querySelector<HTMLButtonElement>("[data-add-profile]")?.click();
    } else if (++tries < 20) setTimeout(find, 50);
  };
  setTimeout(find, 0);
}

export function Accounts({ host, accounts }: { host: Machine; accounts: readonly GatewayAccount[] }) {
  const { client } = useAgents();
  const [busy, setBusy] = useState<string | null>(null);
  const [removeError, setRemoveError] = useState<string | null>(null);
  return (
    <>
      <ul className="divide-y divide-line overflow-hidden rounded-lg border border-line-2" aria-label="Accounts">
        {accounts.map((a) => (
          <li key={a.id} className="flex items-center gap-2 px-2.5 py-1.5 text-[12.5px]">
            <span className="relative shrink-0" aria-hidden>
              <AccountLogo provider={a.provider} className="size-3.5 text-fg" />
              <span className={cn("absolute -right-0.5 -bottom-0.5 size-1.5 rounded-full ring-2 ring-(--popover)", a.state === "ready" ? "bg-ok" : a.state === "failed" || a.state === "signed_out" ? "bg-danger" : "bg-subtle")} />
            </span>
            <span className="min-w-0 flex-1 truncate">{a.label ?? a.email ?? signinName(a.provider)}</span>
            <span className={cn("shrink-0 text-[11.5px]", a.state === "failed" ? "text-danger" : "text-subtle")} title={a.error}>
              {ACCOUNT_STATE[a.state]}
            </span>
            <button
              type="button"
              disabled={busy !== null}
              onClick={async () => {
                const name = `${signinName(a.provider)}${a.label ?? a.email ? ` (${a.label ?? a.email})` : ""}`;
                if (!(await confirmAction(`Remove ${name} from your accounts? Your machines stop using it; the others go on.`, { action: "Remove", danger: true }))) return;
                setBusy(a.id);
                setRemoveError(null);
                gatewaySigninsOn(client, host)
                  .removeAccount(a.id)
                  .catch((e: unknown) => setRemoveError(`${name} wasn't removed: ${message(e)}`))
                  .finally(() => setBusy(null));
              }}
              className="rounded px-1 text-[11.5px] text-muted hover:text-danger disabled:opacity-40"
              aria-label={`Remove ${signinName(a.provider)} ${a.label ?? a.email ?? ""}`.trim()}
            >
              {busy === a.id ? <span className="shimmer">Removing…</span> : "Remove"}
            </button>
          </li>
        ))}
      </ul>
      {removeError && (
        <p role="alert" className="mt-1.5 text-[12px] text-danger">
          {removeError}
        </p>
      )}
    </>
  );
}

/**
 * A subscription's sign-in, started as it shows: a device flow shows its code and waits; a browser
 * flow takes the address the browser lands on, sealed here to the gateway. `signins`: the host's
 * commands (the gateway's settings) or the relay's routes (a person's own, "Your model access").
 */
export function SubscriptionSignIn({ signins: s, provider, onAgain, who = "Every machine on your gateway uses it from its next session." }: { signins: SigninDriver; provider: ModelProvider; onAgain: () => void; who?: string }) {
  const [started, setStarted] = useState<GatewaySignin | null>(null);
  const [phase, setPhase] = useState<"starting" | "open" | "sending" | "waiting" | "done" | "failed">("starting");
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const begun = useRef(false);
  const waiting = (phase === "open" && started?.code) || phase === "waiting" ? started?.id : undefined;
  const start = async () => {
    setPhase("starting");
    setError(null);
    try {
      setStarted(await s.start(provider.id));
      setPhase("open");
    } catch (e) {
      setPhase("failed");
      setError(message(e));
    }
  };
  useEffect(() => {
    if (begun.current) return;
    begun.current = true;
    void start();
    // Once, as it shows.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useEffect(() => {
    if (!waiting) return;
    let gone = false;
    const t = window.setInterval(async () => {
      try {
        const st = await s.status(waiting);
        if (gone) return;
        if (st.state === "done") setPhase("done");
        else if (st.state !== "waiting") {
          setPhase("failed");
          setError(st.error ?? (st.state === "expired" ? "That sign-in expired." : "The provider didn't accept the sign-in."));
        }
      } catch (e) {
        if (!gone) (setPhase("failed"), setError(message(e)));
      }
    }, 1500);
    return () => {
      gone = true;
      window.clearInterval(t);
    };
    // The gateway's commands are the same while the sign-in waits.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [waiting]);
  // Closed before it finished: the gateway stops waiting for it.
  const latest = useRef({ started, phase });
  latest.current = { started, phase };
  useEffect(
    () => () => {
      const { started: st, phase: ph } = latest.current;
      if (st && ph !== "done" && ph !== "failed") void s.cancel(st.id).catch(() => null);
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [],
  );
  const finish = async () => {
    const el = input.current;
    const pasted = el?.value.trim() ?? "";
    if (!started || !pasted) return;
    // Out of the field before it's sealed and sent.
    if (el) el.value = "";
    setPhase("sending");
    setError(null);
    try {
      const st = await s.finish(started.id, pasted);
      if (st.state === "done") setPhase("done");
      else if (st.state === "waiting") setPhase("waiting");
      else {
        // A browser sign-in that failed can't take another address: a new one starts over.
        setPhase("failed");
        setError(st.error ?? "The provider didn't accept the sign-in.");
      }
    } catch (e) {
      setPhase("open");
      setError(message(e));
    }
  };
  return (
    <div className="space-y-2 px-1.5 pb-1 text-[12.5px]">
      {phase === "starting" ? (
        <p className="shimmer text-muted">Starting the sign-in…</p>
      ) : phase === "done" ? (
        <div className="space-y-1.5" role="status">
          <p className="flex items-center gap-1.5">
            <Check className="size-3.5 text-ok" /> {provider.name} account added.
          </p>
          <p className="text-[11.5px] text-subtle">{who}</p>
          <button type="button" onClick={onAgain} className="text-[11.5px] text-muted underline-offset-2 hover:text-fg hover:underline">
            Add another
          </button>
        </div>
      ) : phase === "failed" ? (
        <button type="button" onClick={() => void start()} className={smallBtn}>
          Start again
        </button>
      ) : (
        <>
          <div className="flex flex-wrap items-center gap-2">
            <span className="min-w-0 flex-1">Sign in with your own {provider.name} account{started?.code ? ", and enter this code there:" : "."}</span>
            <a href={started?.url} target="_blank" rel="noreferrer noopener" className={smallBtn}>
              Open sign-in <ExternalLink className="size-3.5 opacity-60" />
            </a>
            <button type="button" aria-label="Copy the sign-in link" onClick={() => started && void copyPlain(started.url).then(() => (setCopied(true), window.setTimeout(() => setCopied(false), 1500)))} className={smallBtn}>
              {copied ? <Check className="size-3.5" /> : <ClipboardCopy className="size-3.5" />}
            </button>
          </div>
          {started?.code ? (
            <p className="flex items-center gap-2">
              <span className="rounded-md border border-line-2 px-2 py-1 font-mono text-[13px] tracking-[0.12em]">{started.code}</span>
              <span className="shimmer text-subtle">Waiting for {provider.name}…</span>
            </p>
          ) : (
            <>
              <form
                className="flex gap-2"
                onSubmit={(e) => {
                  e.preventDefault();
                  void finish();
                }}
              >
                <input
                  ref={input}
                  type="password"
                  autoComplete="off"
                  spellCheck={false}
                  aria-label="The address your browser landed on"
                  placeholder="http://localhost:…/callback?code=…"
                  disabled={phase !== "open"}
                  data-1p-ignore
                  data-lpignore="true"
                  className={cn(field, "min-w-0 flex-1 font-mono text-[12px]")}
                />
                <button type="submit" disabled={phase !== "open"} className={smallBtn}>
                  {phase === "sending" ? <span className="shimmer">Sealing…</span> : phase === "waiting" ? <span className="shimmer">Signing in…</span> : "Add it"}
                </button>
              </form>
              <p className="text-[11.5px] leading-snug text-subtle">Your browser ends on a page that doesn&apos;t load: copy its whole address here. It&apos;s sealed in your browser for your gateway.</p>
            </>
          )}
        </>
      )}
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

/** An API key on the gateway: an upstream of the kind, its key sealed to the gateway here. */
function ApiKey({ host, kind }: { host: Machine; kind: "anthropic" | "openai" }) {
  const { client } = useAgents();
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const preset = KIND_PRESETS[kind];
  const add = async () => {
    const typed = key.trim();
    if (!typed) return;
    // The key leaves the field (and the page's state) before anything is sent.
    flushSync(() => setKey(""));
    setBusy(true);
    setError(null);
    try {
      const gw = gatewayOn(client, host);
      const now = host.info?.settings?.gateway?.settings ?? { enabled: true, port: GATEWAY_PORT };
      const upstreams = (now.upstreams ?? []).filter((u) => u.id !== kind);
      await gw.configure({ ...now, enabled: true, upstreams: [...upstreams, { id: kind, name: preset.label, kind }] });
      await gw.setKey(kind, typed);
      setDone(true);
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="space-y-2 px-1.5 pb-1"
      onSubmit={(e) => {
        e.preventDefault();
        if (!busy) void add();
      }}
    >
      <div className="flex gap-2">
        <input
          type="password"
          autoComplete="off"
          spellCheck={false}
          aria-label={`${preset.label} API key`}
          value={key}
          onChange={(e) => setKey(e.target.value)}
          placeholder={preset.key.placeholder}
          disabled={busy}
          autoFocus
          data-1p-ignore
          data-lpignore="true"
          className={cn(field, "min-w-0 flex-1 font-mono text-[12px]")}
        />
        <button type="submit" disabled={busy || !key.trim()} className={smallBtn}>
          {busy ? <span className="shimmer">Sealing…</span> : "Add key"}
        </button>
      </div>
      <p className="text-[11.5px] leading-snug text-subtle">Sealed in your browser for your gateway: roll only carries it encrypted, and never shows it again.</p>
      {done && (
        <p className="flex items-center gap-1.5 text-[12px]" role="status">
          <Check className="size-3.5 text-ok" /> {preset.label} key added. Every machine on your gateway uses it.
        </p>
      )}
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </form>
  );
}

// ── what a machine needs ──

/**
 * A machine whose agents go through the gateway for a provider it has nothing for: every
 * provider's mark and one "Connect an account" (the picker, here, so the launcher stays). Nothing
 * otherwise. It names no provider: any account the gateway can route there will do.
 */
export function AccountNeeded({ machine, plan, host, className }: { machine: Machine; plan: GatewayPlan | null | undefined; host: Machine | undefined; className?: string }) {
  const { readOnly } = useAgents();
  const needs = host ? accountsNeeded(machine, plan, host) : [];
  if (readOnly || !host || !needs.length) return null;
  return (
    <div data-nodrag role="group" aria-label="Connect an account" className={cn("flex flex-wrap items-center gap-x-3 gap-y-2 rounded-lg border border-line-2 px-3 py-2", className)}>
      <ProviderMarks />
      <p data-line className="min-w-0 flex-1 text-[12px] text-muted">
        Your gateway has no account yet.
      </p>
      <ConnectAccount
        host={host}
        trigger={
          <button type="button" className={cn(smallBtn, "data-popup-open:bg-fg/[0.06]")}>
            <LogIn className="size-3.5" /> Connect an account
          </button>
        }
      />
    </div>
  );
}

/** `AccountNeeded` where there's no canvas (the launcher): reads the plan itself. */
export function AccountNeededHere({ machine, className }: { machine: Machine; className?: string }) {
  const g = useGatewayPlan();
  return <AccountNeeded machine={machine} plan={g.plan} host={g.host} className={className} />;
}
