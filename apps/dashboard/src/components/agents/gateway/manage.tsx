/**
 * Managing the gateway in one click (docs/code/gateway.md, "Managing it"; `lib/gateway-move.ts`).
 *
 * - **The menu** (`GatewayMenu`, the "…" on the gateway card): Move to… (each of the owner's
 *   machines, with why one can't take it, and a new sandbox), Restart, Stop or Start, Settings, and
 *   Remove model access…. Only removing asks first, saying what's deleted; a sandbox one click
 *   rented for the gateway is offered for deletion after.
 * - **Quietly** (`useGatewayManage`, `ManageLine`): whatever was picked runs without a dialog, one
 *   line on the card and in Gateway settings saying what's going (a move's step as a detail), a
 *   failure with Try again (a move waits again for the sandbox it rented rather than renting
 *   another), a finished move with what it left to do (a sign-in to make again, the old machine
 *   forgetting it later).
 *
 * Nothing secret passes through here: a move's accounts and keys go sealed from the old machine to
 * the new one through the relay (`POST …/gateway/move`).
 */

import { ArrowRightLeft, MoreHorizontal, Play, RotateCw, Settings2, Square, Trash2 } from "lucide-react";
import { useSyncExternalStore } from "react";
import { reachable, type GatewayPlan, type Machine, type MachineId } from "@/lib/agents-api";
import { accessChanged } from "@/lib/agents-access";
import { gatewayOn } from "@/lib/agents-gateway";
import { moveGateway, movedNotes, moveTargets, moveWords, removeModelAccess, removeQuestion, rentedForIt, type MoveDeps } from "@/lib/gateway-move";
import { confirmAction } from "@/components/confirm-dialog";
import { Menu, type MenuItem } from "../menu";
import { openSettings } from "../provider-setup";
import { cn } from "../ui";
import { useAgents } from "../use-agents";
import { message } from "./shared";

export type ManageAct = { kind: "move"; to?: MachineId; rented?: MachineId } | { kind: "restart" } | { kind: "serve"; on: boolean } | { kind: "remove" };

export type ManageState =
  | { phase: "idle" }
  | { phase: "busy"; act: ManageAct; words: string; detail?: string; /** Waiting for a rented sandbox: Stop offered. */ waiting?: boolean }
  | { phase: "failed"; act: ManageAct; error: string; /** Where it keeps running, after a move that didn't happen. */ stays?: string }
  | { phase: "done"; title: string; notes: string[] };

let state: ManageState = { phase: "idle" };
let runs = 0;
let stopped = false;
const listeners = new Set<() => void>();
const set = (s: ManageState) => {
  state = s;
  for (const f of listeners) f();
};
const subscribe = (f: () => void) => (listeners.add(f), () => void listeners.delete(f));

/** Back to idle (a test between runs). */
export function resetGatewayManage() {
  runs++;
  set({ phase: "idle" });
}

const WORDS: Record<ManageAct["kind"], string> = { move: "Moving the gateway", restart: "Restarting the gateway", serve: "", remove: "Removing model access" };
const wordsOf = (act: ManageAct) => (act.kind === "serve" ? (act.on ? "Starting the gateway" : "Stopping the gateway") : WORDS[act.kind]);

/** One thing at a time, shared by the card's menu and Gateway settings. */
export function useGatewayManage() {
  const { client, services, owner } = useAgents();
  const now = useSyncExternalStore(subscribe, () => state, () => state);
  const machines = () => [...client.data.machines.values()].map((r) => r.value);

  const run = async (act: ManageAct) => {
    if (state.phase === "busy") return;
    const gw = services?.gateway;
    if (!services || !gw) return set({ phase: "failed", act, error: "This roll server has no gateway." });
    let plan: GatewayPlan | null;
    try {
      plan = await gw.get(owner);
    } catch (e) {
      return set({ phase: "failed", act, error: message(e) });
    }
    if (!plan) return set({ phase: "failed", act, error: "There's no gateway to manage: set up model access first." });
    const host = machines().find((m) => m.id === plan.host);
    const from = host?.name ?? "its machine";
    if (act.kind === "remove" && !(await confirmAction(removeQuestion(plan, host, (id) => machines().find((m) => m.id === id)?.name ?? id), { action: "Remove", keep: "Keep it" }))) return;
    stopped = false;
    const gen = ++runs;
    const mine = () => gen === runs;
    let at: Extract<ManageState, { phase: "busy" }> = { phase: "busy", act, words: wordsOf(act) };
    set(at);
    try {
      if (act.kind === "move") {
        const deps: MoveDeps = {
          list: () => services.sandboxes.list(owner),
          create: (req) => services.sandboxes.create(owner, req),
          machines: () => Promise.resolve(machines()),
          move: (to) => gw.move(owner, to),
          sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
          now: () => Date.now(),
        };
        let moving = act;
        const moved = await moveGateway(
          deps,
          moving.to ? { to: moving.to } : moving.rented ? { rented: moving.rented } : {},
          (s) => {
            if (!mine()) return;
            // A try again waits for the sandbox this one rented.
            if (s.step === "starting") act = moving = { ...moving, rented: s.id };
            at = { ...at, act, detail: moveWords(s), waiting: s.step === "starting" };
            set(at);
          },
          () => stopped || !mine(),
        );
        const to = machines().find((m) => m.id === moved.plan.host)?.name ?? "its new machine";
        if (mine()) set({ phase: "done", title: `The gateway runs on ${to} now.`, notes: movedNotes(moved, from) });
        return;
      }
      if (act.kind === "remove") {
        await removeModelAccess({
          plan,
          leave: (m) => gw.leave(owner, m),
          removeOnHost: host && reachable(host) && host.info?.settings?.gateway ? () => gatewayOn(client, host).remove().then(() => {}) : null,
          removePlan: () => gw.remove(owner),
        });
        if (mine()) set({ phase: "idle" });
        accessChanged();
        if (rentedForIt(host)) await offerSandbox(host!);
        return;
      }
      if (!host || !reachable(host) || !host.info?.settings?.gateway) throw new Error(`${from} isn't connected: it can't be ${act.kind === "restart" ? "restarted" : act.kind === "serve" && act.on ? "started" : "stopped"} from here now.`);
      const cmds = gatewayOn(client, host);
      if (act.kind === "restart") await cmds.restart();
      else await cmds.configure({ ...host.info.settings.gateway.settings, enabled: act.on });
      if (mine()) set({ phase: "idle" });
    } catch (e) {
      if (mine()) set({ phase: "failed", act, error: message(e), ...(act.kind === "move" ? { stays: from } : {}) });
    } finally {
      accessChanged();
    }
  };

  /** A sandbox one click rented for it: deleted too, if the person says so. */
  const offerSandbox = async (host: Machine) => {
    if (!(await confirmAction(`Delete the sandbox ${host.name} too? It was rented for the gateway; deleting it stops what it costs.`, { action: "Delete", keep: "Keep it" }))) return;
    try {
      const sandbox = (await services!.sandboxes.list(owner)).sandboxes.find((s) => s.machine === host.id);
      if (sandbox) await services!.sandboxes.remove(owner, sandbox.id);
    } catch (e) {
      set({ phase: "done", title: `${host.name} stays: ${message(e)}`, notes: ["Delete it from Sandboxes."] });
    }
  };

  return {
    state: now,
    /** To `to`, or to a new sandbox. */
    move: (to?: MachineId) => void run({ kind: "move", ...(to ? { to } : {}) }),
    restart: () => void run({ kind: "restart" }),
    serve: (on: boolean) => void run({ kind: "serve", on }),
    remove: () => void run({ kind: "remove" }),
    retry: () => {
      if (state.phase === "failed") void run(state.act);
    },
    /** Stop waiting for a rented sandbox: it stays in Sandboxes. */
    stop: () => {
      stopped = true;
    },
    dismiss: () => set({ phase: "idle" }),
  };
}

/** What's going on with the gateway, in one line (nothing while idle). */
export function ManageLine({ className }: { className?: string }) {
  const { state: s, retry, stop, dismiss } = useGatewayManage();
  if (s.phase === "idle") return null;
  const link = "text-[11.5px] text-muted underline-offset-2 hover:text-fg hover:underline";
  if (s.phase === "failed")
    return (
      <div data-nodrag className={cn("space-y-1", className)}>
        <p role="alert" className="text-[12px] leading-snug text-danger">
          {s.error}
        </p>
        {s.stays && <p className="text-[11.5px] leading-snug text-subtle">It keeps running on {s.stays}, with everything it had.</p>}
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
  if (s.phase === "done")
    return (
      <div data-nodrag role="status" className={cn("space-y-1", className)}>
        <p className="text-[12px] leading-snug">{s.title}</p>
        {s.notes.map((n) => (
          <p key={n} className="text-[11.5px] leading-snug text-subtle">
            {n}
          </p>
        ))}
        <button type="button" onClick={dismiss} className={link}>
          Dismiss
        </button>
      </div>
    );
  return (
    <div className={cn("@container min-w-0", className)}>
      <p data-nodrag role="status" title={s.detail} className="flex min-w-0 items-baseline gap-2 text-[12px] whitespace-nowrap">
        <span className="shrink-0 shimmer">{s.words}…</span>
        {s.detail && <span className="hidden min-w-0 truncate text-[11px] text-subtle @[20rem]:inline">{s.detail}</span>}
        {s.waiting && (
          <button type="button" onClick={stop} className="ml-auto shrink-0 rounded px-1 text-[11px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg" title="It keeps starting in Sandboxes; move the gateway to it once it's up">
            Stop
          </button>
        )}
      </p>
    </div>
  );
}

/** The menu's entries for the owner's gateway on `host` (`machines`: the owner's, for Move to…). */
export function gatewayEntries(m: ReturnType<typeof useGatewayManage>, plan: GatewayPlan, host: Machine | undefined, machines: readonly Machine[], settings = true): MenuItem[] {
  const busy = m.state.phase === "busy";
  const live = !!host && reachable(host) && !!host.info?.settings?.gateway;
  const serving = !!host?.info?.settings?.gateway?.settings.enabled;
  const targets = moveTargets(plan, machines);
  return [
    {
      label: "Move to…",
      icon: <ArrowRightLeft />,
      disabled: busy,
      onSelect: () => {},
      items: [
        // THE NOTICE, in brief, on each choice: picking one is choosing where requests go out from.
        ...targets.map((t) => ({ label: t.machine.name, line: t.problem ?? "Your machines' AI requests go out from it.", disabled: !!t.problem, onSelect: () => m.move(t.machine.id) })),
        { label: "A new sandbox", line: "roll rents a small one for it, billed to you. Requests go out from it.", onSelect: () => m.move() },
      ],
    },
    { label: "Restart", icon: <RotateCw />, disabled: busy || !live, onSelect: m.restart },
    serving ? { label: "Stop", icon: <Square />, disabled: busy || !live, onSelect: () => m.serve(false) } : { label: "Start", icon: <Play />, disabled: busy || !live, onSelect: () => m.serve(true) },
    ...(settings ? [{ label: "Settings", icon: <Settings2 />, onSelect: () => openSettings("owner", "Gateway") }] : []),
    { label: "Remove model access…", icon: <Trash2 />, danger: true, disabled: busy, onSelect: m.remove },
  ];
}

/** The gateway card's "…". */
export function GatewayMenu({ plan, host, machines, className }: { plan: GatewayPlan; host: Machine | undefined; machines: readonly Machine[]; className?: string }) {
  const m = useGatewayManage();
  return <Menu label="Manage the gateway" className={className} trigger={<MoreHorizontal className="size-3.5" />} items={gatewayEntries(m, plan, host, machines)} />;
}
