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
 * - **To an organization** (`MoveToOrg`, the popup's Organizations): a move to a new sandbox of an
 *   organization its person runs, which has it from then on. It asks first: the person's own space
 *   and every other organization stop using it.
 *
 * - **Updating it** (`UpdateGatewayLine`, `UpdateGateway`): a gateway whose roll can't sign in to
 *   every provider says so in one quiet line. On a sandbox, "Update the gateway" is a move to a new
 *   sandbox (the current roll), saying first what else runs on the old one (only the gateway
 *   moves), then counting what didn't move and offering the old sandbox for deletion. On the
 *   person's own machine, the command that updates roll there: its tiles unlock once it reports.
 *   A gateway that has every sign-in but whose sandbox has a newer image says that instead: roll
 *   updates it in place while it sleeps, and "Update now" does it at once.
 *
 * Nothing secret passes through here: a move's accounts and keys go sealed from the old machine to
 * the new one through the relay (`POST …/gateway/move`).
 */

import { groupByRole } from "@/lib/machine-roles";
import { ArrowRightLeft, Building2, Check, ClipboardCopy, MoreHorizontal, Play, RotateCw, Settings2, Square, Trash2 } from "lucide-react";
import { useState, useSyncExternalStore } from "react";
import { reachable, type GatewayPlan, type Machine, type MachineId } from "@/lib/agents-api";
import { accessChanged } from "@/lib/agents-access";
import { gatewayOn } from "@/lib/agents-gateway";
import type { GatewayShares } from "@/lib/agents-gateway-api";
import { copyPlain } from "@/lib/clipboard";
import { deleteOldQuestion, handOverQuestion, moveGateway, movedNotes, moveTargets, moveWords, otherWork, removeModelAccess, removeQuestion, rentedForIt, updateQuestion, updateRoute, type MoveDeps } from "@/lib/gateway-move";
import { useInstallLine } from "@/lib/install-line";
import { gatewayBehind, ONE_CLICK_LINE } from "@/lib/model-access";
import { sandboxUpdateNote, sandboxUpdateStatus } from "@/lib/sandboxes-api";
import { confirmAction } from "@/components/confirm-dialog";
import { Menu, type MenuItem } from "../menu";
import { openSettings } from "../provider-setup";
import { cn } from "../ui";
import { useAgents } from "../use-agents";
import { message, primaryBtn, smallBtn } from "./shared";
import { openGatewayPopup } from "./popup-state";

export type ManageAct = { kind: "move"; to?: MachineId; rented?: MachineId; /** "Update the gateway": a move to a new sandbox for its roll. */ update?: boolean; /** To this organization, which has it from then on; `others` use it until then. */ org?: string; others?: string[]; /** Said yes to already. */ asked?: boolean } | { kind: "restart" } | { kind: "serve"; on: boolean } | { kind: "remove" };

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
const wordsOf = (act: ManageAct) => (act.kind === "serve" ? (act.on ? "Starting the gateway" : "Stopping the gateway") : act.kind === "move" && act.update ? "Updating the gateway" : WORDS[act.kind]);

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
    // Only the gateway moves: what else runs on the old sandbox is said first (not again on a retry).
    const work = act.kind === "move" && act.update && host ? otherWork(host, client.data.threads.values()) : null;
    if (work && act.kind === "move" && !act.rented && !(await confirmAction(updateQuestion(host!, work), { action: "Update", keep: "Not now" }))) return;
    if (act.kind === "move" && act.org && !act.asked) {
      if (!(await confirmAction(handOverQuestion(act.org, act.others ?? []), { action: "Move it", keep: "Keep it here" }))) return;
      act = { ...act, asked: true };
    }
    stopped = false;
    const gen = ++runs;
    const mine = () => gen === runs;
    let at: Extract<ManageState, { phase: "busy" }> = { phase: "busy", act, words: wordsOf(act) };
    set(at);
    try {
      if (act.kind === "move") {
        const { org } = act;
        const api = gw.shares;
        if (org && !api) throw new Error("This roll server can't move it to an organization.");
        const deps: MoveDeps = {
          list: () => services.sandboxes.list(org ?? owner),
          create: (req) => services.sandboxes.create(org ?? owner, req),
          machines: () => (org ? api!.machines(org) : Promise.resolve(machines())),
          move: (to) => (org ? api!.move(owner, org, to) : gw.move(owner, to)),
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
        if (mine()) set({ phase: "done", title: org ? `${org} has its own model access now: yours moved there.` : act.update ? `The gateway is up to date, on ${to}.` : `The gateway runs on ${to} now.`, notes: movedNotes(moved, from) });
        accessChanged();
        if (act.update && host?.sandbox) await offerSandbox(host, deleteOldQuestion(host, work));
        if (org && rentedForIt(host)) await offerSandbox(host!, `Delete the sandbox ${host!.name} here too? It was rented for the gateway; deleting it stops what it costs.`);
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
        if (rentedForIt(host)) await offerSandbox(host!, `Delete the sandbox ${host!.name} too? It was rented for the gateway; deleting it stops what it costs.`);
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

  /** A sandbox the gateway ran on: deleted too, if the person says so. */
  const offerSandbox = async (host: Machine, question: string) => {
    if (!(await confirmAction(question, { action: "Delete", keep: "Keep it" }))) return;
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
    /** To a new sandbox of `org`, which has it from then on; `others`: the organizations that stop using it. */
    handOver: (org: string, others: string[]) => void run({ kind: "move", org, others }),
    /** To a new sandbox, for the current roll. */
    update: () => void run({ kind: "move", update: true }),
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

/** Handing it to one of the organizations its person runs, for good: the other way to use it there. */
export function MoveToOrg({ all }: { all: GatewayShares | null }) {
  const m = useGatewayManage();
  const on = (all?.shares ?? []).map((s) => s.org.name);
  const orgs = [...on, ...(all?.orgs ?? []).filter((o) => !o.uses).map((o) => o.name)].sort((a, b) => a.localeCompare(b));
  if (!orgs.length) return null;
  return (
    <section aria-label="Move it to an organization" className="mx-4 flex flex-wrap items-center gap-3 border-t border-line py-4 sm:mx-6">
      <div className="min-w-48 flex-1">
        <h3 className="text-[13px] font-medium">Move it to an organization</h3>
        <p className="mt-1 max-w-[56ch] text-[12.5px] leading-relaxed text-muted">It becomes the organization’s own, with its accounts, and your space no longer has it.</p>
      </div>
      <Menu
        label="Move it to an organization"
        triggerClassName={smallBtn}
        trigger={
          <>
            <ArrowRightLeft className="size-3.5" /> Move to…
          </>
        }
        items={orgs.map((org) => ({ label: org, icon: <Building2 />, disabled: m.state.phase === "busy", onSelect: () => m.handOver(org, on.filter((o) => o !== org)) }))}
      />
    </section>
  );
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
        // In role groups, each with its role beside it.
        ...groupByRole(targets.map((t) => ({ ...t, appearance: t.machine.appearance }))).flatMap((g) =>
          g.machines.map((t) => ({ label: t.machine.name, hint: g.role ? g.label : undefined, line: t.problem ?? undefined, disabled: !!t.problem, onSelect: () => m.move(t.machine.id) })),
        ),
        // From a sandbox whose roll is behind, it's the update (its old sandbox offered for deletion after).
        { label: "A new sandbox", line: "roll rents a small one, billed to you.", onSelect: () => (host?.sandbox && gatewayBehind(host) ? m.update() : m.move()) },
      ],
      // THE NOTICE, in brief, once: picking a machine is choosing where requests go out from.
      note: "Your machines' AI requests go out from the one you pick.",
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

const quietLink = "text-[12px] text-accent underline-offset-2 hover:underline";

/**
 * One quiet line when the gateway's roll can't sign in to every provider (`gatewayBehind`), at the
 * top of Overview, Accounts and Gateway settings' accounts: "Update the gateway" on a sandbox, the
 * command on the person's own machine. Nothing while something else is going on (`ManageLine`).
 */
export function UpdateGatewayLine({ host, className }: { host: Machine | undefined; className?: string }) {
  const m = useGatewayManage();
  if (!host || m.state.phase !== "idle") return null;
  if (!gatewayBehind(host)) return <NewerGatewayLine host={host} className={className} />;
  const route = updateRoute(host);
  if (route.kind === "machine") return <UpdateCommand name={route.name} className={className} />;
  return (
    <p data-nodrag className={cn("flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5 text-[12px] text-subtle", className)}>
      <span>Some sign-ins need a newer gateway.</span>
      <button type="button" onClick={m.update} className={quietLink}>
        Update the gateway
      </button>
      <span className="text-[11.5px]">A new sandbox, billed to you.</span>
    </p>
  );
}

/** A newer image for the gateway's own sandbox: it updates itself while it sleeps, or now. */
function NewerGatewayLine({ host, className }: { host: Machine; className?: string }) {
  const { owner, services, sandboxes, readOnly } = useAgents();
  const [error, setError] = useState<string | null>(null);
  const sb = host.sandbox ? sandboxes?.byMachine.get(host.id) : undefined;
  const status = sb && sandboxUpdateStatus(sb);
  if (!sb || !status) return null;
  const note = sandboxUpdateNote(sb);
  const update = async () => {
    if (!services || !(await confirmAction(`Update the gateway now? ${note}`, { action: "Update", keep: "Not now" }))) return;
    setError(null);
    try {
      await services.sandboxes.update(owner, sb.id);
      sandboxes?.reload();
    } catch (e) {
      setError(message(e));
    }
  };
  return (
    <div data-nodrag className={cn("min-w-0 space-y-1 text-[12px] text-subtle", className)}>
      <p className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
        <span>{sb.image_failed || sb.image_pending ? status : "Update available. It installs by itself while the gateway sleeps."}</span>
        {note && services && !readOnly && (
          <button type="button" onClick={() => void update()} className={quietLink}>
            {sb.image_failed ? "Try again" : "Update now"}
          </button>
        )}
      </p>
      {error && (
        <p role="alert" className="text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

/** "Update roll on <machine>": the install line (it updates roll in place), to run there. */
function UpdateCommand({ name, className }: { name: string; className?: string }) {
  const line = useInstallLine();
  const [copied, setCopied] = useState(false);
  return (
    <div data-nodrag className={cn("min-w-0 space-y-1 text-[12px] text-subtle", className)}>
      <p>Update roll on {name} for every sign-in, then restart it there. Its tiles unlock by themselves.</p>
      <p className="flex min-w-0 items-center gap-1.5">
        <code className="min-w-0 truncate rounded-md border border-line-2 bg-panel-2 px-1.5 py-0.5 font-mono text-[11px] text-fg">{line}</code>
        <button
          type="button"
          aria-label="Copy the command"
          onClick={() => void copyPlain(line).then(() => (setCopied(true), setTimeout(() => setCopied(false), 1200)))}
          className="grid size-6 shrink-0 place-items-center rounded text-subtle hover:bg-fg/[0.06] hover:text-fg"
        >
          {copied ? <Check className="size-3.5" /> : <ClipboardCopy className="size-3.5" />}
        </button>
      </p>
    </div>
  );
}

/**
 * A provider's sign-in on a gateway too old for it (its chooser's subscription row): the update in
 * one click on a sandbox (its progress in the gateway's popup), or the command on a machine.
 */
export function UpdateGateway({ host, provider, onStarted }: { host: Machine; provider: string; onStarted?: () => void }) {
  const m = useGatewayManage();
  const route = updateRoute(host);
  if (route.kind === "machine") return <UpdateCommand name={route.name} className="px-1.5 pb-1" />;
  return (
    <div className="space-y-2 px-1.5 pb-1">
      <p className="text-[12px] leading-snug text-muted">Signing in to {provider} needs a newer gateway. It moves to a new sandbox with the current roll; its settings come along.</p>
      <button
        type="button"
        disabled={m.state.phase === "busy"}
        onClick={() => {
          m.update();
          onStarted?.();
          openGatewayPopup("accounts");
        }}
        className={primaryBtn}
      >
        Update the gateway
      </button>
      <p className="text-[11.5px] leading-snug text-subtle">{ONE_CLICK_LINE}</p>
    </div>
  );
}
