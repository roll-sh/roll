import { ApiError } from "@/lib/roll-api";
import { cronHint } from "@/lib/tasks-api";
import type { Backoff, Rate, Stopped } from "@/lib/tasks-api";
import type { Went } from "./went";
import { over, type Fn, type Run, type Schedule, type Starts, type Waits } from "./data";

export { listed } from "../repo/words";

/** Why something failed: in our words where nothing it runs on answered, else in the server's. */
export const whyOf = (e: unknown) => (e instanceof ApiError && [502, 503, 504].includes(e.status) ? "Its data couldn't be reached, try again in a moment." : reasonOf(e));
import { when } from "../mcp_upstream/words";
import { whyOf as reasonOf } from "../repo/words";
export { dated, when, whenExactly } from "../mcp_upstream/words";

const upper = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
const place = (tz: string | undefined) => (tz && tz !== "UTC" ? `in ${tz.split("/").pop()!.replaceAll("_", " ")}` : "UTC");
/** A schedule in words where there are some, else as it was written. An hour is said with whose it is. */
export function oftenOf(cron: string, tz?: string) {
  const says = cronHint(cron);
  if (!says) return `${cron} ${place(tz)}`;
  return upper(says.replace(", on the hour", "").replace(/ at 00:00/, " at midnight")) + (/ at (\d\d:|midnight)/.test(says.replace("00:00", "midnight")) ? " " + place(tz) : "");
}
/** What starts a function. */
export function startOf(f: Pick<Fn, "triggers">) {
  const says = f.triggers.map((t) => (t.event ? "On " + t.event : t.cron ? oftenOf(t.cron, t.tz) : "")).filter(Boolean);
  if (!says.length) return "When it's called";
  return says.length > 2 ? `${says[0]} and ${says.length - 1} more` : says.map((s, i) => (i ? s.charAt(0).toLowerCase() + s.slice(1) : s)).join(" or ");
}
export const targetOf = (s: Starts) => (s.type === "function" ? s.id : s.type === "event" ? s.name : s.name.replace(/^https?:\/\//, ""));
/** What a schedule is called: its label, else the id somebody gave it, else what it starts. */
export const nameOf = (s: Schedule) => s.label ?? (s.own || s.id.startsWith("sch_") ? targetOf(s.starts) : s.id);

/** "42 ms", "1.9 s", "3m 10s", "4h", "2d 4h". */
export function lasted(ms: number) {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${+(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)} s`;
  const s = Math.round(ms / 1000);
  const parts = [
    [Math.floor(s / 86_400), "d"],
    [Math.floor((s % 86_400) / 3600), "h"],
    [Math.floor((s % 3600) / 60), "m"],
    [s % 60, "s"],
  ] as const;
  const from = parts.findIndex(([n]) => n);
  return parts.slice(from, from + 2).filter(([n]) => n).map(([n, unit]) => n + unit).join(" ");
}
const weekday = new Intl.DateTimeFormat("en-US", { weekday: "long" });
const date = new Intl.DateTimeFormat("en-US", { day: "numeric", month: "short" });
const midnight = (ms: number) => new Date(ms).setHours(0, 0, 0, 0);
/** "in 5m", "in 2h", "tomorrow", "Sunday", "Jan 3". */
export function until(ms: number, now = Date.now()) {
  const left = ms - now;
  if (left < 60_000) return left < 0 ? "now" : "in a moment";
  const days = Math.round((midnight(ms) - midnight(now)) / 86_400_000);
  if (!days || left < 6 * 3_600_000) return `in ${left < 3_600_000 ? Math.round(left / 60_000) + "m" : Math.round(left / 3_600_000) + "h"}`;
  return days === 1 ? "tomorrow" : days < 7 ? weekday.format(ms) : date.format(ms);
}
const clock = new Intl.DateTimeFormat("en-US", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
/** What became of a call a release cut. */
export const movedOf = (again: number, now = Date.now()) =>
  again > now ? `Waits until ${clock.format(again)}: roll moved to another server during a call, and that one may still be running until then.` : "Sent again now: roll moved to another server during a call.";
/** Why one waits behind such a call. */
export const behindOf = (until: number, now = Date.now()) =>
  until > now ? `Waits until ${clock.format(until)} or longer, for the one before it: roll moved to another server during its call.` : "Waits for the one before it.";
/** Before it's sent again by hand while the cut call may go on. */
export const stillOf = (until: number) => `roll moved to another server during its last call. That one may still be running until ${clock.format(until)}, so your code can have both at once.`;
/** "just now", "12m ago", "3h ago", "2d ago". */
export function since(ms: number, now = Date.now()) {
  const s = Math.max(0, (now - ms) / 1000);
  return s < 10 ? "just now" : s < 60 ? `${Math.round(s)}s ago` : s < 3600 ? `${Math.floor(s / 60)}m ago` : s < 86_400 ? `${Math.floor(s / 3600)}h ago` : `${Math.floor(s / 86_400)}d ago`;
}

export const said: Record<Run["status"], string> = { queued: "Queued", running: "Running", waiting: "Waiting", completed: "Done", failed: "Failed", canceled: "Canceled" };
/** What it waits for, after "Waits". */
export function waitsFor(w: Waits) {
  if (w.op === "sleep") return w.until ? `until ${when(w.until)}` : "a while";
  return w.op === "invoke" ? `for ${w.target ?? "another function"}` : `for ${w.target ?? "an event"}`;
}
export const tookOf = (r: Run, now = Date.now()) => (r.began ? (r.ended ?? (over(r) ? r.began : now)) - r.began : undefined);

const times = (n: number) => (n === 1 ? "1 try" : `${n} tries`);
/** Where a run stopped. What went wrong there is what the code says, which is only shown to somebody who asks. */
export function stopOf(s: Stopped | undefined, past = false, tries = true) {
  const stops = past ? "Stopped" : "Stops";
  if (!s) return past ? "Failed" : "Fails";
  if (s.at === "step") return `${stops} at ${s.name ?? s.id}${tries && s.tries > 1 ? `, after ${times(s.tries)}` : ""}`;
  if (s.at === "app") return s.status ? `Its app ${past ? "answered" : "answers"} ${s.status}` : `Its app ${past ? "didn't" : "doesn't"} answer`;
  return s.after ? `${stops} between its steps` : `${stops} before its first step`;
}

/** How runs that went on did: "6 done, 1 failed again at tell-warehouse". */
export function wentOf({ ids, ended }: Went) {
  const runs = ids.flatMap((id) => ended[id] ?? []);
  const failed = runs.filter((r) => r.status === "failed");
  const done = runs.filter((r) => r.status === "completed").length;
  const canceled = runs.length - failed.length - done;
  const left = ids.length - runs.length;
  const steps = [...new Set(failed.map((r) => (r.stopped?.at === "step" ? (r.stopped.name ?? r.stopped.id) : "")))];
  const again = `failed again${steps.length < 3 && steps.every(Boolean) && steps.length ? ` at ${steps.join(" and ")}` : ""}`;
  if (ids.length === 1) return left ? "Goes on now" : failed.length ? upper(again) : done ? "Went through" : "Canceled";
  if (!runs.length) return `${ids.length.toLocaleString("en-US")} go on now`;
  if (done === ids.length) return `All ${done.toLocaleString("en-US")} done`;
  const says = ([[done, "done"], [failed.length, again], [canceled, "canceled"], [left, "still going"]] as const).filter(([n]) => n);
  return says.map(([n, how]) => `${n.toLocaleString("en-US")} ${how}`).join(", ");
}

const bare = (url: string) => url.replace(/^https?:\/\//, "");
/** Where redirects led a message that was sent to `url`, and what that means for who sent it. */
export function ledOf(to: string, url: string | undefined) {
  const open = to.startsWith("http:") && !url?.startsWith("http:");
  // How it's reached is only said where that's what changed.
  const at = open || (url && bare(url) === bare(to)) ? to : bare(to);
  return { at, says: open ? "Its answer came over an unencrypted address." : "Use this address, so your headers don't pass through the old one." };
}
/** Endpoints and apps by name, else by host. Two that would be called the same are numbered. */
export function endpointsOf(all: readonly { name?: string; url: string }[]) {
  const names = all.map((e) => e.name ?? bare(e.url));
  return names.map((name, i) => (names.indexOf(name) === names.lastIndexOf(name) ? name : `${name}, ${names.slice(0, i + 1).filter((n) => n === name).length}`));
}
/** Whose a key is, from the name it was given: a service's is made as `roll apps svc_…`. */
export function keyOf(name: string, services: readonly { id: string; name: string }[]) {
  const id = name.match(/^roll apps (svc_\S+)$/)?.[1];
  return id ? { service: services.find((s) => s.id === id)?.name ?? id } : { name };
}

/** How long roll waits before it sends one again. */
export function waitsOf({ strategy, base_ms, max_ms }: Backoff) {
  if (strategy === "fixed" || max_ms <= base_ms) return lasted(base_ms);
  return `${lasted(base_ms)}, then ${strategy === "linear" ? "that much longer" : "twice as long"} each time, up to ${lasted(max_ms)}`;
}

const units: Readonly<Record<number, string>> = { 1000: "a second", 60_000: "a minute", 3_600_000: "an hour", 86_400_000: "a day" };
/** "20 a minute", "100 in 2m". */
export const rateOf = (r: Rate) => `${r.limit.toLocaleString("en-US")} ${units[r.period_ms] ?? `in ${lasted(r.period_ms)}`}`;
/** What a function's code says about when it may run and how often it's tried. */
export function rulesOf(f: Fn): string[] {
  const per = (key: string | undefined) => (key ? ` for each ${key}` : "");
  const only = (c: string | undefined) => (c ? `, only if ${c}` : "");
  return [
    ...f.triggers.flatMap((t) => (t.event && t.if ? [`On ${t.event}${only(t.if)}`] : [])),
    ...(f.concurrency ?? []).map((c) => `At most ${c.limit} at once${per(c.key)}`),
    f.throttle && `Starts at most ${rateOf(f.throttle)}${per(f.throttle.key)}, the rest wait`,
    f.rate_limit && `Runs at most ${rateOf(f.rate_limit)}${per(f.rate_limit.key)}, the rest are left out`,
    f.debounce && `Waits ${lasted(f.debounce.period_ms)} for a newer event and runs once${per(f.debounce.key)}`,
    f.batch && `Takes up to ${f.batch.max_size} events in one run, or what came in ${lasted(f.batch.timeout_ms)}${per(f.batch.key)}`,
    f.singleton && `One at a time${per(f.singleton.key)}, ${f.singleton.mode === "skip" ? "others are left out" : "a newer one ends it"}`,
    f.idempotency && `Once for each ${f.idempotency}`,
    ...(f.cancel_on ?? []).map((c) => `Canceled by ${c.event}${c.match ? ` with the same ${c.match}` : ""}${only(c.if)}`),
    f.priority && `Its turn comes by ${f.priority}`,
    f.timeouts?.start_ms && `Given up when it can't start in ${lasted(f.timeouts.start_ms)}`,
    f.timeouts?.finish_ms && `Stopped after ${lasted(f.timeouts.finish_ms)}`,
    `A step that fails is tried ${times((f.retries ?? 3) + 1).replace("tries", "times").replace("1 try", "once")}`,
  ].filter((s): s is string => !!s);
}
