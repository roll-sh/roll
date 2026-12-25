import { useEffect, useRef, useState } from "react";
import { approvalLink, type DeployAnswer, type LogLine, type VariablesMove } from "@/lib/apps-api";
import { useMarkActions } from "../mark-state";

export const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A queued deploy that moved its environment's variables on the way (`variables_move`). */
export interface DeployMove {
  environment: string;
  move: VariablesMove;
}

function deployMove(out: unknown): DeployMove | null {
  const d = out as Partial<DeployAnswer> | null;
  return d && typeof d === "object" && d.variables_move && typeof d.environment === "string" ? { environment: d.environment, move: d.variables_move } : null;
}

/** Runs an action against rolld; a failure shows and plays `error` on every mark. */
export function useRunner(after: () => unknown) {
  const { play } = useMarkActions();
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Where to ask for an approved reveal, when that's why it failed (`reveal_approval_required`).
  const [ask, setAsk] = useState<string | null>(null);
  // What failed (the action's key: "firewall", "restart:<instance>"), for the toast to name.
  const [failed, setFailed] = useState<string | null>(null);
  // What a deploy the action queued did with the environment's variables, for a toast to say.
  const [moved, setMoved] = useState<DeployMove | null>(null);
  const run = async <T,>(key: string, fn: () => Promise<T>): Promise<T | undefined> => {
    setBusy(key);
    setError(null);
    setMoved(null);
    try {
      const out = await fn();
      setMoved(deployMove(out));
      await after();
      return out;
    } catch (e) {
      setFailed(key.split(":")[0]);
      setAsk(approvalLink(e));
      setError(message(e));
      play([["error", 1600]]);
      return undefined;
    } finally {
      setBusy(null);
    }
  };
  return { busy, error, failed, ask, setError, moved, setMoved, run };
}
export type Runner = ReturnType<typeof useRunner>;

/** Unix ms as the time of day (and the date when it isn't today). */
export function clock(t: number, withDate = false) {
  const d = new Date(t);
  const time = d.toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });
  return withDate ? `${d.toLocaleDateString("en-US", { month: "short", day: "numeric" })} ${time}` : time;
}

/** A line's day, as a log view heads it: "Wed, Dec 10" (the year when it isn't this one's). */
export function dayOf(t: number): string {
  const d = new Date(t);
  return d.toLocaleDateString("en-US", { weekday: "short", month: "short", day: "numeric", ...(d.getFullYear() === new Date().getFullYear() ? {} : { year: "numeric" }) });
}

export function since(t: number, now = Date.now()) {
  const s = Math.max(0, Math.floor((now - t) / 1000));
  if (s < 45) return "just now";
  if (s < 3600) return `${Math.max(1, Math.round(s / 60))}m ago`;
  if (s < 86400) return `${Math.round(s / 3600)}h ago`;
  return `${Math.round(s / 86400)}d ago`;
}

/** How long something lasted: "45s", "12m", "3h 5m", "2d 4h". */
export function lasted(ms: number) {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`;
}

/** How far ahead `t` is: "in 4m", "in 3h", "in 2d". */
export function until(t: number, now = Date.now()) {
  const s = Math.max(0, Math.floor((t - now) / 1000));
  if (s < 60) return "in under a minute";
  if (s < 3600) return `in ${Math.round(s / 60)}m`;
  if (s < 86400) return `in ${Math.round(s / 3600)}h`;
  return `in ${Math.round(s / 86400)}d`;
}

/** A line's colour: what the app says its level is when it says one (an nginx notice on stderr
 *  isn't an error), else its stream. */
export function lineTone(l: LogLine): string {
  if (l.level === "error" || l.level === "fatal") return "text-danger";
  if (l.level) return l.level === "debug" || l.level === "trace" ? "text-muted" : "text-fg";
  return STREAM_TEXT[l.stream];
}

const STREAM_TEXT: Record<LogLine["stream"], string> = {
  stdout: "text-fg",
  stderr: "text-danger",
  build: "text-soft",
  system: "text-muted",
  http: "text-fg",
};

/** Keeps the latest value of something in a ref (for callbacks a stream holds on to). */
export function useLatest<T>(v: T) {
  const r = useRef(v);
  useEffect(() => {
    r.current = v;
  });
  return r;
}

/** The sizes an instance comes in. */
export const CPU = [0.25, 0.5, 1, 2, 4, 8];

