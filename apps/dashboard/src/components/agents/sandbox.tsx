import { Play, Square, Trash2, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { Machine, SandboxInfo } from "@/lib/agents-api";
import { ApiError } from "@/lib/code-api";
import type { AgentsData } from "@/lib/agents-store";
import type { AgentsServices } from "@/lib/agents-services";
import { formatUsd } from "@/lib/roll-api";
import {
  canStart,
  canStop,
  formatAsleep,
  formatHourly,
  planLimitBilling,
  planLimitText,
  planLimitTransient,
  sandboxUpdateNote,
  sandboxUpdateStatus,
  tierNote,
  type PlanLimit,
  type Sandbox,
  type SandboxList,
  type SandboxUsageRow,
} from "@/lib/sandboxes-api";
import { useAgents } from "./use-agents";
import { useEscapeLayer } from "./escape-layers";

/** The owner's sandboxes as the canvas sees them: by machine, with this month's usage. */
export interface SandboxesState {
  /** `null` while loading, or when the caller can't manage sandboxes (agent tokens). */
  list: SandboxList | null;
  /** Why the list didn't load, in words: not allowed (403), or what went wrong (try again). */
  error: SandboxesError | null;
  byMachine: ReadonlyMap<string, Sandbox>;
  usage: ReadonlyMap<string, SandboxUsageRow>;
  /** Load again now (after an action; status changes reload on their own). */
  reload: () => void;
}

export interface SandboxesError {
  message: string;
  /** Only the owner can (an agent's or another member's token): trying again won't help. */
  forbidden: boolean;
}

function sandboxesError(e: unknown): SandboxesError {
  if (e instanceof ApiError && (e.status === 401 || e.status === 403)) return { message: "Only the owner can rent sandboxes.", forbidden: true };
  return { message: `Couldn't load sandboxes: ${e instanceof Error ? e.message : String(e)}`, forbidden: false };
}

/** Why the sandbox sizes didn't load, with Try again when it might work next time. */
export function SandboxesProblem({ error, onRetry }: { error: SandboxesError; onRetry: () => void }) {
  return (
    <p role={error.forbidden ? undefined : "alert"} className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-lg border border-line bg-bg px-3 py-2 text-[12.5px] text-muted">
      <span className="min-w-0">{error.message}</span>
      {!error.forbidden && (
        <button type="button" onClick={onRetry} className="font-medium text-accent hover:underline">
          Try again
        </button>
      )}
    </p>
  );
}

/**
 * A plan limit that refused a sandbox (roll's machines): which limit, what happens next, and a link
 * to the billing of the account whose plan it is. A 429 is tried again on its own (muted); a 403
 * or 402 holds until the plan changes.
 */
export function PlanLimitNote({ limit, className = "text-[11.5px]" }: { limit: PlanLimit; className?: string }) {
  const href = planLimitBilling(limit);
  const transient = planLimitTransient(limit);
  const spend = limit.code === "spend_cap_reached" || limit.limit === "spend_cap";
  return (
    <p data-line role={transient ? undefined : "alert"} className={`${className} ${transient ? "text-muted" : "text-danger"}`}>
      {planLimitText(limit)}
      {href && (
        <>
          {" "}
          <a href={href} className="font-medium text-accent hover:underline">
            {spend ? "Raise the cap" : transient ? "See the plan" : "Change the plan"}
          </a>
        </>
      )}
    </p>
  );
}

/** What the sandbox machines look like on the canvas, as one string: a change reloads the list. */
export function sandboxSignature(data: AgentsData): string {
  const parts: string[] = [];
  for (const r of data.machines.values()) if (r.value.sandbox) parts.push(`${r.value.id}:${r.cursor}:${r.value.online}`);
  return parts.sort().join(",");
}

/**
 * Load the owner's sandboxes and this month's usage, and again whenever a sandbox machine changes
 * on the stream (the reconciler sends a `machine` event for each). Usage refreshes every few
 * minutes while the canvas is open.
 */
export function useSandboxes(services: AgentsServices | undefined, owner: string, data: AgentsData): SandboxesState {
  const [list, setList] = useState<SandboxList | null>(null);
  const [usage, setUsage] = useState<SandboxUsageRow[]>([]);
  const [error, setError] = useState<SandboxesError | null>(null);
  const [tick, setTick] = useState(0);
  const sig = sandboxSignature(data);
  const gen = useRef(0);
  useEffect(() => {
    if (!services) return;
    const g = ++gen.current;
    (async () => {
      try {
        const l = await services.sandboxes.list(owner);
        if (g !== gen.current) return;
        setList(l);
        setError(null);
        if (l.sandboxes.length) {
          const u = await services.sandboxes.usage(owner).catch(() => null);
          if (g === gen.current && u) setUsage(u.sandboxes);
        }
      } catch (e) {
        if (g === gen.current) setError(sandboxesError(e));
      }
    })();
  }, [services, owner, sig, tick]);
  useEffect(() => {
    const t = setInterval(() => setTick((n) => n + 1), 5 * 60_000);
    return () => clearInterval(t);
  }, []);
  const reload = useCallback(() => setTick((n) => n + 1), []);
  return useMemo(
    () => ({
      list,
      error,
      byMachine: new Map((list?.sandboxes ?? []).map((s) => [s.machine, s])),
      usage: new Map(usage.map((u) => [u.sandbox, u])),
      reload,
    }),
    [list, error, usage, reload],
  );
}

const small = "inline-flex h-7 items-center gap-1.5 rounded-md border border-line-2 px-2.5 text-[12px] text-muted transition-colors hover:bg-fg/[0.04] hover:text-fg disabled:opacity-40";
const danger = "inline-flex h-7 items-center gap-1.5 rounded-md border border-line-2 px-2.5 text-[12px] text-danger transition-colors hover:bg-danger/10 disabled:opacity-40";

const statusLabel: Record<Sandbox["status"], string> = {
  creating: "Starting up",
  starting: "Waking",
  running: "Running",
  stopped: "Stopped",
  failed: "Failed",
  deleting: "Deleting",
};

/** Line 1 when it isn't running: asleep (stopped while idle) reads differently from the owner's stop. */
export function sandboxLabel(info: SandboxInfo): string {
  return info.status === "stopped" && info.stopped_reason !== "owner" ? "Asleep" : statusLabel[info.status];
}

/** `$3.90`. */

/**
 * A sandbox machine's own panel: size, status, price, this month's usage. In its settings
 * (`controls`) it has labelled Start, Stop and Delete too; on the canvas those are the card's ⋯
 * (machine-actions.tsx).
 */
/**
 * `tiled`: on a canvas of many machines it's one line, whatever the sandbox is doing (its header says
 * that), so its card keeps its size as it sleeps, wakes and restarts. Only a problem adds a line.
 */
export function SandboxPanel({ machine, controls = false, botHome = false, tiled = false }: { machine: Machine; controls?: boolean; botHome?: boolean; tiled?: boolean }) {
  const { owner, services, sandboxes } = useAgents();
  const sb = sandboxes?.byMachine.get(machine.id);
  const info = machine.sandbox!;
  const update = sb && sandboxUpdateNote(sb);
  const updateStatus = sb && sandboxUpdateStatus(sb);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState(false);
  useEscapeLayer(confirm, () => setConfirm(false));
  // The relay can publish hello before the fleet reports the boot.
  const status = machine.online && (info.status === "creating" || info.status === "starting") ? "running" : info.status;
  const used = sb ? sandboxes?.usage.get(sb.id) : undefined;
  const moving = status === "creating" || status === "starting" || status === "deleting";
  const asleep = status === "stopped" && info.stopped_reason !== "owner";

  const act = async (what: string, fn: () => Promise<unknown>) => {
    setBusy(what);
    setError(null);
    try {
      await fn();
      sandboxes?.reload();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
      setConfirm(false);
    }
  };

  const size = sb?.size;
  const hourly = sb?.hourly ?? info.hourly;
  // Stopped or asleep it's billed only for its disk, and the plan has some of that for free: past
  // it, or on a plan with none, that rate is the one it shows then.
  const asleepRate = formatAsleep(hourly);
  const freeGb = asleepRate ? sandboxes?.list?.asleep_free_gb : null;
  const asleepCost = freeGb ? null : asleepRate;
  const freeAsleep = freeGb ? `free up to your plan's ${freeGb.toLocaleString("en-US")} GB of sleeping disk, then ${asleepRate}` : null;
  const free = hourly?.running.price_usd === 0;
  const rate = status === "stopped" ? (freeAsleep ? "free" : asleepCost) : formatHourly(hourly);
  const rateTitle = freeAsleep
    ? status === "stopped"
      ? `Stopped: ${freeAsleep}. Running: ${formatHourly(hourly)}`
      : `Running. Asleep, ${freeAsleep}`
    : !asleepCost
      ? undefined
      : status === "stopped"
        ? `Stopped, only its disk is billed. Running: ${formatHourly(hourly)}`
        : `Running. Asleep, ${asleepCost} for its disk`;
  const what = size ? `${size.tier === "vm" ? "Dedicated · " : ""}${size.cpu} vCPU · ${size.memory_gb} GB` : info.size;
  const note = sb?.plan_limit && planLimitText(sb.plan_limit);
  if (tiled) {
    const trouble = !!sb?.error && !moving;
    return (
      <div className="space-y-1" data-nodrag role="group" aria-label="Sandbox">
        <div className="flex items-center gap-2 text-[12px]">
          <span data-line className={`min-w-0 truncate font-mono text-[11px] ${status === "running" ? "text-muted" : "text-subtle"}`} title={[used && `${used.running_hours.toFixed(1)} h this month, ${formatUsd(used.price_usd)}`, status === "creating" && "Booting. It isn't billed until it connects", note, sb?.error].filter(Boolean).join(" · ") || undefined}>
            {what}
            {updateStatus && !sb?.image_failed && <span className="font-sans text-subtle"> · {updateStatus}</span>}
          </span>
          <span className="ml-auto shrink-0 font-mono text-[11px] text-muted" title={rateTitle || undefined}>
            {rate}
          </span>
        </div>
        {sb?.image_failed && <p data-line className="text-[11.5px] text-danger">{updateStatus}</p>}
        {sb?.plan_limit && !planLimitTransient(sb.plan_limit) ? <PlanLimitNote limit={sb.plan_limit} /> : trouble && <p data-line className="text-[11.5px] text-danger">{sb.error}</p>}
      </div>
    );
  }
  return (
    <div className={botHome ? "space-y-1" : "space-y-1 rounded-lg border border-line bg-bg px-2.5 py-2"} data-nodrag role="group" aria-label="Sandbox">
      <div className="flex items-center gap-2 text-[12px]">
        {!botHome && <span className={`size-1.5 shrink-0 rounded-full ${moving ? "bg-accent" : status === "running" ? "bg-ok" : status === "failed" ? "bg-danger" : "bg-subtle"}`} aria-hidden />}
        {/* Running is the machine's "online": then the line is what's rented. */}
        <span data-line className={`min-w-0 truncate ${moving || busy ? "shimmer" : ""} ${status === "running" && !busy ? "font-mono text-[11px] text-muted" : ""}`} title={[size && [`${size.name}: ${size.cpu} vCPU`, `${size.memory_gb} GB`, `${size.disk_gb} GB disk`, tierNote(size.tier)].filter(Boolean).join(", "), used && `${used.running_hours.toFixed(1)} h this month, ${formatUsd(used.price_usd)}`].filter(Boolean).join(" · ") || undefined}>
          {busy === "start"
            ? "Starting…"
            : busy === "stop"
              ? "Stopping…"
              : busy === "delete"
                ? "Deleting…"
                : status === "running"
                  ? what
                  : botHome && status === "stopped"
                    ? asleepCost ? "Disk only" : "No running charges"
                    : sandboxLabel(info)}
        </span>
        {/* Always there: it pushes the controls right even with no rate to show. */}
        <span className="ml-auto shrink-0 font-mono text-[11px] text-muted" title={rateTitle || undefined}>
          {rate}
        </span>
      </div>
      {used && used.running_hours >= 0.1 && (
        // This month's use (once there's some to say): a detail (compact density hides it; the size's tooltip keeps it).
        <p data-detail data-spare={!controls || undefined} data-line className="text-[11.5px] text-subtle">
          <span className="font-mono text-muted">{used.running_hours.toFixed(1)} h</span> this month
          {!(free && used.price_usd === 0) && (
            <>
              {" "}
              · <span className="font-mono text-muted">{formatUsd(used.price_usd)}</span>
            </>
          )}
        </p>
      )}
      {status === "creating" && !sb?.plan_limit && !sb?.error && <p data-line className="text-[11.5px] text-subtle">Booting. It connects automatically and isn't billed until it does.</p>}
      {/* Up, but its daemon never said hello: the server bills nothing until it does. */}
      {status === "running" && !machine.online && !machine.last_seen && (
        <p data-line className="text-[11.5px] text-subtle">Running, but it hasn't connected to roll yet, so it isn't billed. If that takes more than a few minutes, it can't reach this roll server (a network or firewall between them).</p>
      )}
      {asleep && !botHome && <p data-spare={!controls || undefined} data-line className="text-[11.5px] text-subtle">Wakes when an agent needs it. Asleep, {asleepCost ? `it's billed ${asleepCost} for its disk` : freeAsleep ? `it's ${freeAsleep}` : "it isn't billed"}.</p>}
      {updateStatus && status !== "deleting" && (
        <div className="text-[11.5px] text-muted">
          <div className="flex items-center justify-between gap-2">
            <span role="status">{updateStatus}</span>
            {controls && update && !moving && sb && services && !confirm && (
              <button type="button" className={small} disabled={busy !== null} onClick={() => act("update", () => services.sandboxes.update(owner, sb.id))}>
                {busy === "update" ? "Updating…" : "Update"}
              </button>
            )}
          </div>
          {controls && update && !moving && <p className="mt-1 text-subtle">{update}</p>}
        </div>
      )}
      {sb?.plan_limit ? <PlanLimitNote limit={sb.plan_limit} /> : sb?.error && <p data-line className={`text-[11.5px] ${moving ? "text-muted" : "text-danger"}`}>{sb.error}</p>}
      {controls && sb && services && status !== "deleting" && (
        <div className="flex flex-wrap items-center gap-1.5 pt-1.5">
          {confirm ? (
            <>
              <button type="button" disabled={busy !== null} onClick={() => act("delete", () => services.sandboxes.remove(owner, sb.id))} className={`${danger} bg-danger/10`}>
                <Trash2 className="size-3.5" /> Delete it and its disk
              </button>
              <button type="button" onClick={() => setConfirm(false)} className={small}>
                <X className="size-3.5" /> Keep it
              </button>
            </>
          ) : (
            <>
              {canStart(sb) && (
                <button type="button" disabled={busy !== null} onClick={() => act("start", () => services.sandboxes.start(owner, sb.id))} className={small}>
                  <Play className="size-3.5" /> {asleep ? "Wake it now" : "Start"}
                </button>
              )}
              {canStop(sb) && (
                <button type="button" disabled={busy !== null} onClick={() => act("stop", () => services.sandboxes.stop(owner, sb.id))} className={small} title={asleepCost ? `Stopped, it's billed ${asleepCost} for its disk` : freeAsleep ? `Stopped, it's ${freeAsleep}` : "A stopped sandbox isn't billed"}>
                  <Square className="size-3.5" /> Stop
                </button>
              )}
              <button type="button" disabled={busy !== null} onClick={() => setConfirm(true)} className={danger}>
                <Trash2 className="size-3.5" /> Delete sandbox
              </button>
            </>
          )}
        </div>
      )}
      {error && <p className="text-[11.5px] text-danger">{error}</p>}
    </div>
  );
}
