import { deployStatus, type AppEvent, type AuditChange, type DeployStatus, type OpenAlert, type Pending, type Run, type Service } from "@/lib/apps-api";
import { PRODUCTION } from "@/lib/apps-services";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { wrongOf } from "@/components/workspace/team/problem";
import { failsNow, goingOn, heldUp } from "./backups-model";
import type { Deploy, Env } from "./data";
import { dateAt } from "../trace";
import { dayAt, endedFor, envName, lostLink, memory, sentence, sha, span, whyFailed } from "./words";

/** On its way: queued, building or starting. */
export const under = (d: Pick<Deploy, "status">) => deployStatus(d.status).tone === "busy";
const COMING: Partial<Record<DeployStatus, string>> = { queued: "waiting in line", building: "building now", deploying: "starting now" };
/** The newer version that a redeploy pressed now runs, as the server says it. Nothing while that's the live one. */
export const comingOf = (code: Pending["code"]) => (code && COMING[code.status] ? { name: sha(code.revision) ?? "the new version", is: COMING[code.status]! } : undefined);
/** The same as a sentence after another one, next to a button that deploys. */
export const runsNext = (pending: Pending | null | undefined) => {
  const next = comingOf(pending?.code);
  return next ? ` This deploys ${next.name}, which is ${next.is}.` : "";
};
/** It answered once, so there's something to go back to. */
export const wasLive = (d: Deploy) => d.ready_ms !== null && (d.status === "active" || d.status === "inactive" || d.status === "removed");
export const kept = (d: Deploy) => wasLive(d) && !d.pruned_at && d.status !== "removed";

export type Titled = { title: string; /** What was done with it, when it isn't new code. */ how?: "back" | "again" | "settings" | "promoted" };
/** What a deployment is called: what changed in it, in the words of whoever made it. */
export function titleOf(d: Deploy, all: readonly Deploy[], depth = 0): Titled {
  const named = (id: string | null | undefined) => (depth < 9 ? all.find((o) => o.id === id) : undefined);
  const said = d.message.split("\n")[0].trim();
  if (d.trigger === "rollback") {
    const to = named(d.rollback_of);
    // The one that ran until then, as after a move to another project: nothing went back.
    const same = !!to && all.slice(all.indexOf(d) + 1).find(wasLive) === to;
    return { title: to ? titleOf(to, all, depth + 1).title : "An older deployment", how: same ? "again" : "back" };
  }
  const again = said.match(/^Redeploy of (dep_\w+)$/);
  if (again) {
    const of = named(again[1]);
    return { title: of ? titleOf(of, all, depth + 1).title : "The same version", how: "again" };
  }
  const settings = said.match(/^Redeploy: (.+)$/);
  if (settings) return { title: settings[1][0].toUpperCase() + settings[1].slice(1), how: "settings" };
  // roll's own, which name what they're about by its id.
  const kind = said.match(/^Rotate the (\w+) link's credential/)?.[1];
  if (kind) return { title: `A new login for ${KIND_LABEL[kind as keyof typeof KIND_LABEL] ?? "what it links"}`, how: "settings" };
  const own = said.match(/^Rotate (.+)'s password$/)?.[1];
  if (own) return { title: `A new password for ${own}`, how: "settings" };
  if (/^data copy \S+: cut over to /.test(said)) return { title: "Moved to its new database", how: "settings" };
  const from = said.match(/^Promote dep_\w+ from (\S+)$/);
  if (from) return { title: "What ran in " + envName(from[1]), how: "promoted" };
  if (d.trigger === "promote" && said) return { title: said, how: "promoted" };
  return { title: said || { push: "A push", manual: "Deployed by hand", upload: "Uploaded files", api: "Deployed from the API", settings: "New settings", promote: "From another environment" }[d.trigger] };
}

/** When each of them answered, in ms; `to` is null for the one that still does. */
export function livesOf(deploys: readonly Deploy[]): ReadonlyMap<string, { from: number; to: number | null }> {
  const found = new Map<string, { from: number; to: number | null }>();
  let next: number | null = null;
  for (const d of deploys) {
    if (!wasLive(d)) continue;
    const from = d.finished_at ?? d.created_at;
    found.set(d.id, { from, to: d.status === "active" ? null : (next ?? from) });
    next = from;
  }
  return found;
}

const unbuilt = (d: Deploy) => d.trigger === "rollback" || d.trigger === "settings" || d.trigger === "promote";
/** How long the last ones like it took until they were live, in the middle: with a build, or without. `ready_ms` is only their start. */
export function usual(deploys: readonly Deploy[], like: Deploy): number | null {
  const took = deploys.filter((d) => wasLive(d) && unbuilt(d) === unbuilt(like)).slice(0, 7).flatMap((d) => (d.finished_at === null ? [] : [d.finished_at - d.created_at]));
  return took.length ? took.sort((a, b) => a - b)[took.length >> 1] : null;
}

/** A process that ended by itself. */
export type Crash = { at: number; reason: string; instance: string | null; deployment: string | null };
export const crashesOf = (events: readonly AppEvent[], env: string): Crash[] =>
  events
    .filter((e) => e.kind === "instance.crashed" && e.environment === env)
    .map((e) => ({ at: e.at, reason: endedFor(e.data.reason), instance: typeof e.data.instance === "string" ? e.data.instance : null, deployment: e.deployment }))
    .sort((a, b) => b.at - a.at);
/** When somebody paused it and let it go on, the oldest first. */
export const pausesOf = (events: readonly AppEvent[], env: string) =>
  events
    .filter((e) => e.environment === env)
    .flatMap((e) => ((e.data.changes as AuditChange[] | undefined) ?? []).filter((c) => c.key === "paused").map((c) => ({ at: e.at, on: !!c.after })))
    .sort((a, b) => a.at - b.at);
/** The deployments that kept ending: not something to go back to. */
export const brokenOf = (events: readonly AppEvent[], env: string): ReadonlySet<string> =>
  new Set(events.filter((e) => e.kind === "crash_loop" && e.environment === env && e.deployment).map((e) => e.deployment!));

/** The deployment whose upload another one runs: going back to one sends nothing. */
export function uploadOf(deploys: readonly Deploy[], id: string | undefined): string {
  const by = (id: string | null | undefined) => deploys.find((d) => d.id === id);
  let from = by(id);
  for (let i = 0; from?.rollback_of && by(from.rollback_of) && i < 9; i++) from = by(from.rollback_of);
  return from?.id ?? id ?? "";
}
/** Whether it's what runs now: the live one itself, or what somebody went back to with it. */
export const runs = (deploys: readonly Deploy[], live: string | undefined, d: Deploy) => !!live && uploadOf(deploys, d.id) === uploadOf(deploys, live);
/** The one to go back to: the last that answered before `live`, that's still kept and didn't keep ending. */
export function wayBack(deploys: readonly Deploy[], live: string | undefined, broken: ReadonlySet<string>): Deploy | undefined {
  const by = (id: string | null | undefined) => deploys.find((d) => d.id === id);
  // Something somebody went back to stands where it was the first time.
  const from = by(uploadOf(deploys, live));
  if (!from) return undefined;
  return deploys.slice(deploys.indexOf(from) + 1).find((d) => kept(d) && !broken.has(d.id));
}

/**
 * The code in `some`, each version once and as what brought it, so a commit deployed again keeps its own words. New
 * settings bring none. One that failed is in what came after it, unless it was files, which nothing else has.
 */
export function versionsIn(some: readonly Deploy[], all: readonly Deploy[]): Deploy[] {
  const code = (d: Deploy) => d.revision ?? uploadOf(all, d.id);
  const found = new Map<string, Deploy>();
  for (const d of some) {
    const of = code(d);
    const first = found.has(of) || !(d.revision || wasLive(d)) ? undefined : all.findLast((o) => o.trigger !== "settings" && code(o) === of);
    if (first) found.set(of, first);
  }
  return [...found.values()];
}
/** What `there` runs that `here` doesn't have, the newest first. Nothing where what both ran doesn't tell: other code, or further back than the lists go. */
export function aheadOf(there: readonly Deploy[], here: readonly Deploy[]): Deploy[] {
  const [top, mine] = [there, here].map((all) => all.find((d) => d.status === "active"));
  if (!top || !mine) return [];
  // What was promoted names the deployment it came from, what was pushed only its commit.
  const from = uploadOf([...here, ...there], mine.id);
  const has = (d: Deploy) => d.id === from || (!!mine.revision && d.revision === mine.revision);
  const up = there.findIndex((d) => d.id === uploadOf(there, top.id));
  const at = there.findIndex(has);
  return up >= 0 && at > up ? versionsIn(there.slice(up, at), there).filter((d) => !has(d)) : [];
}

/** What a button on a line does. */
export type Do =
  | { do: "back"; to: string }
  | { do: "undo"; to: string }
  /** A size it had before, and the deploy that puts it to work. */
  | { do: "size"; field: SizeField; to: number; from: number }
  /** Settings that wait, as the live one has them: this environment's own, or the service's. */
  | { do: "put"; run: Record<string, unknown>; own: boolean }
  /** To the project's spending limit. */
  | { do: "limit" }
  | { do: "logs"; deploy?: string; instance?: string; end?: number; kind?: "build" }
  | { do: "again" | "deploy" | "fresh" | "wake" | "pushes" | "resume" | "end" | "schedules" | "seed" | "keep" }
  /** A cron service's run. In Production it's asked about in Jobs first, unless it was. */
  | { do: "run"; sure?: boolean }
  /** Builds it again: `revision` is the commit that's live, when it's only built another way. */
  | { do: "rebuild"; revision?: string }
  | { do: "place"; place: string; /** The part of it, as a section of Settings. */ item?: string; /** Which of the Numbers, and what they're sorted by. */ show?: string; sort?: string; /** Something to change there, not to look at, and by whom: `service` is what all its environments share. */ fix?: true | "service" | "admin" }
  | { do: "roll"; deployment: string; how: "advance" | "all" | "abort"; share: number };
export type Need = {
  id: string;
  /** Somebody using it can tell. */
  bad?: boolean;
  title: string;
  text?: string;
  /** Some of it changes what whoever uses the app gets. */
  felt?: boolean;
  /** What was sent out about it, which somebody can take. Not every problem has one. */
  alert?: OpenAlert;
  buttons: (Do & { name: string; main?: boolean })[];
};

type All = { service: Service; env: Env; deploys: readonly Deploy[]; events: readonly AppEvent[]; alerts: readonly OpenAlert[]; pending?: Pending; /** What the newest deploy failed without. */ unset?: readonly string[]; now: number; time: (at: number) => string; /** Who an entry of the activity is by. */ named?: (actor: string | null) => string };
const HOUR = 3_600_000;
/** What a new version can do to whoever uses it. */
const USES: ReadonlySet<string> = new Set(["crash_loop", "alert.errors", "alert.slo", "alert.latency", "alert.route", "alert.capacity", "alert.memory", "alert.cpu", "error.new", "error.regressed", "check.down", "check.slow"]);
const plural = (n: number, one: string, many = one + "s") => `${n} ${n === 1 ? one : many}`;
export const listed = (all: string[]) => (all.length < 2 ? (all[0] ?? "") : all.slice(0, -1).join(", ") + " and " + all.at(-1));

const FIELD: Partial<Record<string, string>> = {
  // What it's built from.
  install: "Install command", build: "Build command", output: "Output folder", builder: "How it's built", builder_image: "Builder image", run_image: "Image it runs on", kind: "Where it comes from", repo: "Repository", url: "Git address", root: "Folder", image: "Image", size: "Build machine", packages: "System packages", watch: "What a push has to change", target: "Stage", dockerfile: "Dockerfile", spa: "One page for every address", submodules: "Its submodules", submodule_repos: "Where private submodules come from", lfs: "Large files", otel: "Traces without code",
  // How it runs.
  type: "Kind", metrics: "Numbers for Prometheus", log_metrics: "What's counted in its log", slo: "Its goal", alerts: "What counts as a problem", volume: "Disk", rollout: "How it goes live", sidecars: "What runs beside it", start: "Start command", pre_deploy: "Command before a deploy", preview_seed: "Command in a new preview", teardown: "Command before a preview goes", port: "Port", public: "Who can reach it", tcp: "TCP", udp: "UDP", h2c: "HTTP/2", schedule: "Schedule", schedules: "Schedules", timezone: "Time zone", timeout_s: "The most time it gets", retries: "Tries again when it fails", restart: "When it ends by itself", restart_tries: "How often it starts again", restart_every_h: "A fresh instance", affinity: "Each visitor stays on one instance", oidc_audiences: "Who trusts its identity", drain_s: "Time to finish",
  // Health.
  health_path: "Health check", health_grpc: "Health check over gRPC", health_command: "Health check's command", health_timeout_s: "Time to start", health_every_s: "How often its health is asked", health_failures: "Failed checks before it's replaced",
  // Size.
  memory_mb: "Memory", cpu: "CPU", min_instances: "Fewest instances", max_instances: "Most instances", concurrency: "Requests at once", sleep_after_s: "Falls asleep after", suspend_after_s: "Rests after", cpu_target: "One more when CPU is over", memory_target: "One more when memory is over", latency_target_ms: "One more when answers are slower than", busy_cpu: "Stays awake while CPU is over", queue_s: "How long a request may wait", scale: "What it follows", schedule_scale: "Instances by the hour", push: "Records it gets",
  // Going live.
  branch: "Branch", wait_for_ci: "Waits for its checks", follow_tag: "Follows its tag", deploy_tags: "New tags", redeploy_on_secrets: "Takes changed secrets by itself", rollback_on_crash: "Goes back by itself", block_on: "Known security holes", skew_protection: "Open pages keep their version", rebuild_on_base: "Built again when its base is updated", release_after: "The app it waits for", release_wait_s: "How long it waits for another app", report: "Shows deploys on their commit", approvals: "How many have to say yes", freeze: "When deploys are stopped", keep_days: "Days older versions are kept",
  // The environment.
  data: "Its data", config: "Values it reads while it runs", scheduled: "Runs on its schedule", pause_schedule: "Hours it's paused", badge: "Badge", traces: "Traces", vitals: "Page speed", log_retention_days: "Days its logs are kept",
  // Visitors and network.
  hostname: "Address", access: "Who can open it", allow_ips: "Networks that get in", rate_limit: "Limit for each visitor", firewall: "Firewall", attack_mode: "Under attack", maintenance: "Closed for maintenance", split: "Visitors on another environment", mirror: "Copied requests", egress: "What its code can reach", headers: "Headers", routes: "Paths another app answers", redirects: "Redirects", hsts: "Only ever over HTTPS", csp_reports: "Hears what browsers blocked", snippets: "Code in every page", checks: "Uptime checks", "pages.error": "Its page when it can't answer", "pages.maintenance": "Its page while it's closed",
};
/** What waits for a deploy names a setting `memory_mb`, the audit log `run.memory_mb`. */
const alone = (field: string) => field.replace(/^(run|build|source)\./, "");
export const fieldName = (field: string) => FIELD[alone(field)] ?? sentence(alone(field).replace(/[_.]/g, " "));
/** A setting's value as a person says it, where it's short enough to say. */
export function valueOf(key: string, value: unknown): string | undefined {
  const field = alone(key);
  if (value === null) return "none";
  if (field === "memory_mb" && Number(value)) return memory(Number(value));
  if (typeof value === "boolean") return value ? "on" : "off";
  return (typeof value === "string" && value.length < 80) || typeof value === "number" ? String(value) : undefined;
}
/** What changes for whoever uses it, in words that say so. */
const FELT: Partial<Record<string, (value: unknown) => string>> = {
  type: (v) => (v === "web" ? "It answers requests" : "It stops answering requests"),
  public: (v) => (v === false ? "Nobody outside can reach it" : "Anyone can reach it"),
  tcp: (v) => (v ? "It speaks TCP, so its domains stop answering" : "It doesn't speak TCP any more"),
  udp: (v) => (v ? "It speaks UDP, so its domains stop answering" : "It doesn't speak UDP any more"),
  h2c: (v) => (v ? "It's spoken to in HTTP/2" : "It's spoken to in HTTP/1.1"),
  port: (v) => (v ? `Visitors go to port ${v}` : "roll finds its port"),
  volume: (v) => (v ? "Its disk" : "Its disk is taken away"),
};
/** A setting in the settings' own words, what it becomes, and what it is until then where that's known. */
function becomes(field: string, value: unknown, was?: unknown) {
  const to = value === undefined ? undefined : valueOf(field, value);
  const from = was === undefined || was === null ? undefined : valueOf(field, was);
  return fieldName(field) + (to ? `${from ? ` from ${from}` : ""} to ${to}` : "");
}
/** The settings somebody changed, as the audit log has them: what each was, and what it became. */
export function changedOf(e: AppEvent): string | undefined {
  const all = e.data.changes as { key: string; before?: unknown; after?: unknown }[] | undefined;
  if (!Array.isArray(all) || !all.length) return undefined;
  const one = (c: (typeof all)[number]) => {
    const [was, is] = [c.before === undefined ? undefined : valueOf(c.key, c.before), c.after === undefined ? undefined : valueOf(c.key, c.after)];
    return was && is ? `${fieldName(c.key)} from ${was} to ${is}` : fieldName(c.key);
  };
  return "changed " + listed(all.length > 5 ? [...all.slice(0, 4).map(one), `${all.length - 4} more`] : all.map(one));
}

/**
 * What it's built from and with, as changed since the live one was made: only a new build takes these. The
 * server says that a deploy waits, not that it waits for these, so they're read from who changed what.
 */
export function rebuildsOf(events: readonly AppEvent[], since: number): AuditChange[] {
  const all = new Map<string, AuditChange>();
  for (const e of events.filter((e) => e.kind === "audit.settings" && !e.environment && e.at > since).sort((a, b) => a.at - b.at))
    for (const c of (e.data.changes as AuditChange[] | undefined) ?? []) if (/^(build|source)\./.test(c.key)) all.set(c.key, { ...c, ...(all.has(c.key) && { before: all.get(c.key)!.before }) });
  // One that was put back changes nothing. What's long comes without its values, and always counts.
  return [...all.values()].filter((c) => !("after" in c) || JSON.stringify(c.before ?? null) !== JSON.stringify(c.after ?? null));
}

/** How the live one runs. What's set since only counts from the next deploy, and the audit log has what it was. */
export function liveRun({ service, env, events, pending }: Pick<All, "service" | "env" | "events" | "pending">, since: number): Run {
  const run = { ...service.run, ...env.run } as Run;
  const was = new Map<string, unknown>();
  for (const e of events.filter((e) => e.at > since && (e.kind === "audit.environment" ? e.environment === env.name : e.kind === "audit.settings" && !e.environment)).sort((a, b) => a.at - b.at))
    for (const c of (e.data.changes as AuditChange[] | undefined) ?? []) {
      const field = c.key.replace(/^run\./, "") as keyof Run;
      // An environment that had none of its own ran with the service's.
      if (field !== c.key && "before" in c && !was.has(field)) was.set(field, c.before ?? service.run[field]);
    }
  // What the server says it runs with comes first: the log is only read so far back.
  return { ...run, ...Object.fromEntries((pending?.run ?? []).filter((f) => was.has(f)).map((f) => [f, was.get(f)])), ...pending?.was };
}

/** The kind of app and its disk aren't put back with a button, and a build may have worked the others out by itself. */
const NOT_BACK = ["type", "volume", "port", "pre_deploy"];
/** The settings that take back what waits, where all of it is settings of one place: this environment's own, or the service's in Production. */
export function backOf(p: Pending | undefined, count: number, service: Service, env: Env): { run: Record<string, unknown>; own: boolean } | undefined {
  const set = p?.run ?? [];
  if (!p?.was || !set.length || set.length !== count || set.some((f) => !(f in p.was!) || NOT_BACK.includes(f))) return undefined;
  const mine = (env.run ?? {}) as Record<string, unknown>;
  const own = set.every((f) => f in mine);
  if (!own && (env.name !== PRODUCTION || set.some((f) => f in mine))) return undefined;
  // One of its own that says what the service says isn't its own any more.
  return { own, run: Object.fromEntries(set.map((f) => [f, own && JSON.stringify(p.was![f]) === JSON.stringify(service.run[f as keyof Run]) ? null : p.was![f]])) };
}
/** Whether what its code may reach was changed since the live one was made. What runs keeps its way out until a deploy. */
export const reachMoved = (events: readonly AppEvent[], env: string, since: number) => events.some((e) => e.kind === "audit.environment" && e.environment === env && e.at > since && ((e.data.changes as AuditChange[] | undefined) ?? []).some((c) => /^egress(\.|$)/.test(c.key)));

/** In the middle of a sentence. CPU stays as it is. */
const small = (s: string) => (/^[A-Z][a-z]/.test(s) ? s[0].toLowerCase() + s.slice(1) : s);
/** What waits: a sentence for each one that whoever uses it will notice, then the others. A variable is its name alone, a setting what it becomes. */
export function waitsOf(p: Pending | undefined, run: Record<string, unknown>, built: readonly AuditChange[] = [], reach = false) {
  const [v, set] = [p?.variables, p?.run ?? []];
  const felt = Object.keys(FELT).filter((f) => set.includes(f)).map((f) => FELT[f]!(run[f]));
  const names = [...(v?.changed ?? []), ...(v?.added ?? []).map((n) => n + " added"), ...(v?.removed ?? []).map((n) => n + " removed")];
  const fields = [...set.filter((f) => !FELT[f]).map((f) => becomes(f, run[f], p?.was?.[f])), ...built.map((c) => becomes(c.key, c.after)), ...(reach ? ["What its code can reach"] : []), ...(p?.secrets ? ["Shared secrets"] : [])];
  const rest = [...names, ...fields.map((f, i) => (i || names.length ? small(f) : f))];
  const room = Math.max(1, 4 - felt.length);
  const others = rest.length > room ? [...rest.slice(0, Math.max(1, room - 1)), `${rest.length - Math.max(1, room - 1)} more`] : rest;
  return { count: felt.length + rest.length, felt: felt.length > 0, text: [...felt, ...(others.length ? [listed(others)] : [])].map((s) => s + ".").join(" ") };
}

export type SizeField = "memory_mb" | "cpu" | "max_instances";
export const sizeSaid = (field: SizeField, n: number) => (field === "memory_mb" ? memory(n) : field === "cpu" ? `${n} CPU` : plural(n, "instance"));
/** Which sizes, made smaller, set it off, and what helps where nothing was changed. */
const FULL: Partial<Record<string, { of: readonly SizeField[]; more?: string }>> = {
  "alert.memory": { of: ["memory_mb"], more: "Give it more memory" },
  "alert.cpu": { of: ["cpu"], more: "Give it more CPU" },
  "alert.capacity": { of: ["max_instances"], more: "Allow more instances" },
  "alert.latency": { of: ["cpu", "max_instances"] },
};
/** What works as soon as it's saved. A size, a variable or its code waits for a deploy. */
const AT_ONCE = /^(access|allow_ips|rate_limit|firewall|attack_mode|split|mirror|config|headers|redirects|routes|snippets)(\.|$)/;
/** What was set for an environment after `from` and until `to`, the oldest first: its own, and the service's where it has none of its own. */
const setIn = (events: readonly AppEvent[], env: string, own: object, from: number, to: number) =>
  events
    .filter((e) => e.at > from && e.at <= to && (e.kind === "audit.environment" ? e.environment === env : e.kind === "audit.settings" && !e.environment))
    .sort((a, b) => a.at - b.at)
    .flatMap((e) => ((e.data.changes as AuditChange[] | undefined) ?? []).filter((c) => e.kind === "audit.environment" || !(alone(c.key) in own)).map((c) => ({ ...c, at: e.at })));
/** Its size in one deployment and in a later one, where somebody changed it between them. One that went back runs with the sizes of then, so of that nothing is said. */
export function sizesOf(one: Deploy, later: Deploy, events: readonly AppEvent[], env: string, own: object = {}): { field: SizeField; was: number; is: number }[] {
  if (one.trigger === "rollback" || later.trigger === "rollback") return [];
  const set = setIn(events, env, own, one.created_at, later.created_at);
  return (["memory_mb", "cpu", "max_instances"] as const).flatMap((field) => {
    const of = set.filter((c) => c.key === `run.${field}`);
    const [was, is] = [Number(of[0]?.before), Number(of.at(-1)?.after)];
    return was && is && was !== is ? [{ field, was, is }] : [];
  });
}
export type Fix = Do & { name: string; main: true };
/**
 * What set a problem off, by what changed right before it, and the button that takes that back. An order
 * in time is all there is, so it says when. Nothing is offered where nothing says what helps. The page, the
 * card and the team's panel all ask here. `events` and `deploys` are the newest first; `own` is what the
 * environment runs with instead of the service's.
 */
export function causeOf({ kind, environment, opened_at: at }: Pick<OpenAlert, "kind" | "environment" | "opened_at">, deploys: readonly Deploy[], events: readonly AppEvent[], own: object = {}): { /** "5m after the last deploy". */ after?: string; fix?: Fix } {
  const full = FULL[kind];
  const more: Fix | undefined = full?.more ? { do: "place", place: "settings", item: "size", fix: true, name: full.more, main: true } : undefined;
  const all = deploys.filter((d) => d.environment === environment);
  const live = all.find((d) => d.status === "active");
  const went = live && (live.finished_at ?? live.created_at);
  // Something newer is live, and it's still wrong.
  if (!live || !went || went > at) return { fix: more };
  const before = all.slice(all.indexOf(live) + 1).find(wasLive);
  const smaller = full && before && sizesOf(before, live, events, environment, own).find((s) => full.of.includes(s.field) && s.is < s.was);
  if (smaller) {
    const { field, was: to, is: from } = smaller;
    const [now, before] = [sizeSaid(field, from), sizeSaid(field, to)];
    return { after: `${span(at - went)} after ${field === "max_instances" ? `it was held to ${now}, not ${before}` : `its ${field === "cpu" ? "CPU" : "memory"} went from ${before} to ${now}`}`, fix: { do: "size", field, to, from, name: `Back to ${before}`, main: true } };
  }
  if (!USES.has(kind) || at - went >= 6 * HOUR) return { fix: more };
  const since = setIn(events, environment, own, went, at).findLast((c) => AT_ONCE.test(c.key));
  if (since) return { after: `${span(at - since.at)} after a change in its settings: ${small(fieldName(since.key.split(".")[0]!))}`, fix: more };
  const back = wayBack(all, live.id, brokenOf(events, environment));
  return { after: `${span(at - went)} after the last deploy`, fix: back ? { do: "back", to: back.id, name: "Roll back", main: true } : more };
}

/** As its card says it (workspace/project-page.tsx). */
const missing = (names: readonly string[]) => (names.length > 1 ? `${names.length} keys aren't set: ${names.length > 4 ? `${names.slice(0, 3).join(", ")} and ${names.length - 3} more` : names.join(", ")}` : `${names[0]} isn't set`);
/** Where it's seen which route, which instance or which check it is. The routes come first there, by how slow they are. */
const LOOK: Partial<Record<string, Do & { name: string }>> = {
  "alert.errors": { do: "place", place: "numbers", sort: "failed", name: "Which routes" },
  "alert.slo": { do: "place", place: "numbers", sort: "failed", name: "Which routes" },
  "alert.latency": { do: "place", place: "numbers", name: "Which routes" },
  "alert.route": { do: "place", place: "numbers", name: "Its routes" },
  "alert.memory": { do: "place", place: "numbers", show: "instances", name: "Which instance" },
  "alert.cpu": { do: "place", place: "numbers", show: "instances", name: "Which instance" },
  "check.down": { do: "place", place: "alerts", item: "checks", name: "See why" },
  "check.slow": { do: "place", place: "alerts", item: "checks", name: "Which check" },
  "heartbeat.missed": { do: "place", place: "alerts", item: "heartbeats", name: "Which job" },
  "cron.failed": { do: "place", place: "jobs", name: "See why" },
};
/**
 * What roll says of an environment's variables (`Environment.notices`): the references it goes on reading only once
 * somebody saves them again, why none of the project's secrets get here, whose place one of them takes, and anything
 * else, in its own words.
 */
export function noticesOf(env: Pick<Env, "notices">) {
  const resave: { name: string; ref: string; /** Its last day, or the day it ended. */ day: number; ended: boolean }[] = [];
  const said: string[] = [];
  const replaced: string[] = [];
  let withheld: { why: string; /** The next deploy ends it. */ deploy: boolean } | undefined;
  for (const n of env.notices ?? []) {
    const old = /^(\w+) \((roll:\/\/.+)\): re-save .*(until|since) (\d{4}-\d\d-\d\d)$/.exec(n);
    if (old) resave.push({ name: old[1], ref: old[2], day: Date.parse(old[4] + "T12:00:00Z"), ended: old[3] === "since" });
    else if (/^none of the project's .+ secrets reach this service: /.test(n)) withheld = { why: n.slice(n.indexOf(": ") + 2), deploy: n.includes("Deploy it once") };
    else if (/ comes? from the project's secrets, not from the linked /.test(n)) replaced.push(n);
    else said.push(n);
  }
  return { resave, said, withheld, replaced };
}
/** The shells and commands still open in an environment, the longest first. Before roll gave each its own id an end could get lost, so those aren't in it. */
export function openIn(events: readonly AppEvent[], env: string) {
  const ended = new Set(events.filter((e) => e.kind === "audit.exec.session").map((e) => e.data.shell));
  return events.filter((e) => (e.kind === "audit.exec.opened" || e.kind === "audit.console.opened") && e.environment === env && !!e.data.shell && !ended.has(e.data.shell)).sort((a, b) => a.at - b.at);
}
/** What wants a person, worst first, each with what helps. Everything in it is the server's own word. */
export function needsOf({ service, env, deploys, events, alerts, pending, unset = [], now, time, named = () => "Somebody" }: All): Need[] {
  const all: Need[] = [];
  const live = deploys.find((d) => d.id === env.active?.id);
  const crashes = crashesOf(events, env.name).filter((c) => !live || c.deployment === live.id);
  const broken = brokenOf(events, env.name);
  const back = wayBack(deploys, live?.id, broken);
  const own = alerts.filter((a) => a.service === service.id && a.environment === env.name);
  const runsNow = liveRun({ service, env, events, pending }, live?.created_at ?? 0);
  const rebuilds = live ? rebuildsOf(events, live.created_at) : [];
  // Uploaded files are built when they're sent again, which nobody does from here.
  const [built, later] = service.source.kind === "upload" ? [[], rebuilds.map((c) => fieldName(c.key))] : [rebuilds, []];
  const again: Do = built.length ? { do: "rebuild", revision: built.some((c) => c.key.startsWith("source.")) ? undefined : (live?.revision ?? undefined) } : { do: "again" };
  /** What helps against a problem. More of what it ran out of may be set already, and only wait for a deploy. */
  const helps = (a: Parameters<typeof causeOf>[0]): { after?: string; fix?: Fix; waits?: SizeField } => {
    const found = causeOf(a, deploys, events, env.run);
    const set = { ...service.run, ...env.run };
    const waits = env.needs_deploy && !under(deploys[0]) ? FULL[a.kind]?.of.find((f) => pending?.run?.includes(f) && Number(set[f]) > Number(runsNow[f])) : undefined;
    if (!waits) return found;
    const to = sizeSaid(waits, Number(set[waits]));
    return { after: [found.after, `${to} ${waits === "max_instances" ? "are" : "is"} set and wait${waits === "max_instances" ? "" : "s"} for a deploy`].filter(Boolean).join(". "), fix: { ...again, name: `Deploy ${to}`, main: true }, waits };
  };
  const told = new Set<string>();
  /** With the line it's about, so nothing is said twice. */
  const about = (kind: string, end = "") => {
    const a = own.find((x) => x.kind === kind && x.about.endsWith(end));
    if (a) told.add(a.id);
    return a;
  };

  /** What waits and is said with the problem it ends. */
  let ending: SizeField | undefined;
  const last = crashes[0];
  const loop = env.crash_loop;
  if (loop || env.state === "crashed" || (last && now - last.at < HOUR)) {
    const reason = last?.reason ?? endedFor(loop?.last_error);
    const at = last?.at ?? loop?.last_at;
    const down = !env.instances.some((i) => i.state === "running");
    const often = crashes.length > 1 ? `${crashes.length} times since ${time(crashes.at(-1)!.at)}.` : at ? `At ${time(at)}.` : "";
    const ends: Need["buttons"] = [{ do: "logs", deploy: last?.deployment ?? live?.id, instance: last?.instance ?? undefined, end: at, name: "See its last lines" }];
    const { fix, waits } = helps({ kind: reason.includes("out of memory") ? "alert.memory" : "crash_loop", environment: env.name, opened_at: crashes.at(-1)?.at ?? at ?? now });
    if (waits) ending = waits;
    all.push({
      id: "crash",
      bad: down,
      title: reason,
      text: `${often} ${down ? (service.run.type === "web" ? "Nobody gets an answer until it stays up." : "Nothing is worked on until it stays up.") : "It started again and runs."}${waits ? ` ${sizeSaid(waits, Number({ ...service.run, ...env.run }[waits]))} is set and waits for a deploy.` : ""}`.trim(),
      alert: about("crash_loop"),
      // Down for a reason nobody knows, the version before is still a way out. It's only not said to be the one that helps.
      buttons: [...ends, ...(down && back && fix?.do !== "back" ? [{ do: "back" as const, to: back.id, name: "Roll back" }] : []), ...(fix ? [fix] : [])],
    });
  }

  const newest = deploys[0];
  if (newest?.status === "failed" && unset.length) {
    all.push({
      id: "unset",
      bad: true,
      title: missing(unset),
      text: `The last deploy failed without ${unset.length > 1 ? "them" : "it"}.${live ? " The one before it still answers." : ""}`,
      alert: about("deploy.failed"),
      buttons: [{ do: "logs", deploy: newest.id, kind: "build", name: "See why" }, { do: "place", place: "variables", fix: true, name: unset.length > 1 ? "Set them" : "Set it", main: true }],
    });
  } else if (newest?.status === "failed") {
    all.push({
      id: "failed",
      bad: true,
      title: live ? "The last deploy failed" : "It couldn't start",
      text: [whyFailed(newest).why?.replace(/\.?$/, "."), whyFailed(newest).fix, live && "The one before it still answers."].filter(Boolean).join(" "),
      alert: about("deploy.failed"),
      buttons: lostLink(newest.error)
        ? [{ do: "logs", deploy: newest.id, kind: "build", name: "See why" }, { do: "place", place: "variables", fix: true, name: "Show it", main: true }]
        : [{ do: "logs", deploy: newest.id, kind: "build", name: "See why", main: true }, ...(service.source.kind === "upload" ? [] : [{ do: "deploy" as const, name: "Try again" }])],
    });
  } else about("deploy.failed");

  if (service.source_unreadable && service.source.kind === "repo")
    all.push({
      id: "source",
      title: `${service.source.repo} is private or gone now`,
      text: `Ask its owner for access, or connect another repository.${live ? " What's live keeps running, but nothing new is built." : " Nothing is built until then."}`,
      buttons: [{ do: "keep", name: "Keep using this repository" }, { do: "place", place: "settings", item: "source", fix: "service", name: "Connect another", main: true }],
    });

  const { resave, said, withheld } = noticesOf(env);
  // It runs as it did, so nothing's broken: it only never had them.
  if (withheld)
    all.push({
      id: "withheld",
      bad: !withheld.deploy,
      title: "It gets none of the project's Secrets",
      text: withheld.deploy ? "It's from before roll kept which project a service belongs to. Deploy it once and it gets them." : sentence(withheld.why).replace(/\.?$/, "."),
      // The same version again will do.
      buttons: withheld.deploy && env.active ? [{ do: "again", name: "Deploy it", main: true }] : [],
    });
  for (const n of said) {
    const at = n.indexOf(": ");
    all.push({ id: "said:" + n.slice(0, at), bad: true, title: sentence(at < 0 ? n : n.slice(0, at)), text: at < 0 ? undefined : n.slice(at + 2).replace(/\.?$/, "."), buttons: [{ do: "place", place: "variables", name: "See its variables" }] });
  }
  if (resave.length) {
    const [first, one] = [resave[0], resave.length === 1];
    all.push({
      id: "resave",
      bad: first.ended,
      title: one ? `${first.name} has to be saved again` : `${resave.length} variables have to be saved again`,
      text: `${one ? "It points at a secret" : `${listed(resave.map((r) => r.name))} point at secrets`}, and roll ${first.ended ? "stopped reading" : "stops reading"} ${one ? "it" : "them"} on ${dateAt(first.day / 1000)}.`,
      buttons: [{ do: "place", place: "variables", fix: true, name: one ? "Save it again" : "Save them again", main: true }],
    });
  }

  // A preview without its database runs nothing, so there's nothing to fill either.
  const seed = env.preview_seed;
  if (env.left_out) {
    const unset = /^it has no (\w+)/.exec(env.left_out)?.[1];
    all.push({
      id: "left",
      bad: true,
      title: unset ? missing([unset]) : "This preview has no database",
      text: unset ? "A database never starts without its password." : `${sentence(env.left_out)}.`,
      buttons: unset ? [{ do: "place", place: "variables", fix: true, name: "Set it", main: true }] : [{ do: "again", name: "Try again", main: true }],
    });
  } else if (seed && seed.status !== "succeeded") {
    const stopped = seed.status === "failed" || seed.status === "skipped" || seed.status === "cancelled";
    const exit = /^failed \(exit (\d+)\)$/.exec(seed.error ?? "")?.[1];
    all.push({
      id: "seed",
      bad: seed.status === "failed",
      title: stopped ? "This preview's first data is missing" : seed.status === "due" ? "This preview gets its first data" : "Its first data is on its way",
      text: stopped ? (exit ? `The command that fills it in ended with exit ${exit}.` : seed.error && `${sentence(seed.error).replace(/\.$/, "")}.`) : seed.status === "due" ? "Once a deploy is live and its databases answer." : "It's up already, and may look empty until then.",
      buttons: [...(seed.job ? [{ do: "place" as const, place: "jobs", item: seed.job, name: stopped ? "See why" : "Watch" }] : []), ...(stopped ? [{ do: "seed" as const, name: "Run it again", main: true }] : [])],
    });
  }

  if (env.canary)
    all.push({
      id: "canary",
      title: `A new version gets ${env.canary.share}% of the visitors`,
      text: env.canary.waiting ? "It waits for somebody to say yes." : "It gets more by itself while it does well.",
      buttons: [
        { do: "roll", deployment: env.canary.deployment, how: "abort", share: env.canary.share, name: "Stop it" },
        { do: "roll", deployment: env.canary.deployment, how: "all", share: env.canary.share, name: "Give it to all" },
        ...(env.canary.waiting ? [{ do: "roll" as const, deployment: env.canary.deployment, how: "advance" as const, share: env.canary.share, name: "Next step", main: true }] : []),
      ],
    });
  if (env.attention?.includes("capped")) all.push({ id: "capped", bad: true, title: "The project reached its spending limit", text: "Nothing runs until an admin raises it, or next month.", buttons: [{ do: "limit", name: "Raise it" }] });
  if (env.paused) {
    const since = pausesOf(events, env.name).at(-1);
    all.push({ id: "paused", title: "It's paused", text: `${since?.on ? `Since ${time(since.at)}. ` : ""}Nothing runs, and pushes don't deploy.`, buttons: [{ do: "resume", name: "Resume", main: true }] });
  }
  if (env.maintenance) all.push({ id: "maintenance", title: "Closed for maintenance", text: env.maintenance.message ? `Visitors read: ${env.maintenance.message}` : "Visitors see a page that says so.", buttons: [{ do: "end", name: "Open it again", main: true }] });

  const stuck = env.volume_work?.stuck;
  if (stuck && goingOn(env.volume_work)) all.push({ id: "restore", bad: true, title: "Its files can't be put in place yet", text: heldUp(stuck.since), buttons: [{ do: "place", place: "backups", name: "See the backups" }] });
  else if (goingOn(env.volume_work) === "restore") all.push({ id: "restore", title: env.volume_work!.from ? `${envName(env.volume_work!.from)}'s files are being copied here` : "Its files are being restored", text: `${service.run.type === "web" ? "Nobody gets an answer" : "It doesn't run"} until it's done.`, buttons: [] });

  if (env.challenge_until && env.challenge_until > now) all.push({ id: "attack", title: "Everybody is checked before they get in", text: `Until ${time(env.challenge_until)}. Scripts and other apps can't get past it.`, buttons: [{ do: "place", place: "settings", item: "firewall", fix: true, name: "Change it" }] });

  for (const d of env.domains) {
    if (d.status !== "failed" && d.tls !== "failed") continue;
    all.push({ id: "domain:" + d.hostname, bad: true, title: `${d.hostname} doesn't work`, text: sentence(d.error ?? d.tls_error ?? ""), buttons: [{ do: "place", place: "domains", name: "See its records" }] });
  }
  for (const s of env.schedules ?? []) {
    // The last time it was due. One that's running again may have mended it.
    const called = s.last_call && !(s.last_call.status && s.last_call.status < 400) ? s.last_call.at : 0;
    const at = called || (!s.last_call && s.last && (s.last.status === "failed" || s.last.status === "timed_out") ? s.last.started_at : 0);
    const since = s.failing_since && at - s.failing_since > 60 * 60_000 ? s.failing_since : 0;
    if (at) all.push({ id: "schedule:" + s.name, bad: true, alert: about("cron.failed", `schedule ${s.name} failed`), title: `${s.name} ${since ? "keeps failing" : "failed"}`, text: `${since ? `Since ${dayAt(since).replace(/^[TY]/, (c) => c.toLowerCase())}` : dayAt(at)}.${s.next_run_at ? ` It runs again ${dayAt(s.next_run_at).replace(/^T/, "t")}.` : ""}`, buttons: [{ do: "place", place: "jobs", item: s.name, name: "See why" }] });
  }
  for (const a of own) {
    if (told.has(a.id)) continue;
    const { after, fix, waits } = helps(a);
    if (waits) ending = waits;
    all.push({ id: a.id, bad: true, title: wrongOf(a, service.name), text: `Since ${[time(a.opened_at), after].filter(Boolean).join(", ")}.`, alert: a, buttons: [...(LOOK[a.kind] ? [LOOK[a.kind]!] : []), ...(fix ? [fix] : [])] });
  }

  const disk = service.run.volume;
  if (disk) {
    const part = env.volume_used ? env.volume_used.bytes / (disk.size_gb * 1024 ** 3) : 0;
    if (part >= 0.9) all.push({ id: "disk", bad: true, title: part >= 0.99 ? "Its disk is full" : `Its disk is ${Math.floor(part * 100)}% full`, text: `${disk.size_gb} GB. When it's full, nothing more can be written.`, buttons: [{ do: "place", place: "settings", item: "disk", fix: true, name: "Make it larger" }] });
    const failed = failsNow(events, env.name, now);
    if (failed) all.push({ id: "backup", bad: true, title: "Its files couldn't be backed up", text: `${dayAt(failed.at)}. ${sentence(failed.why).replace(/\.?$/, ".")} roll tries again every hour.`, buttons: [{ do: "place", place: "backups", name: "See the backups" }] });
  }

  if (env.held || env.held_after || env.held_why) {
    // What answered before somebody went back: undoing it is going there again.
    const was = env.held_after && live?.id === env.held_after ? deploys.slice(deploys.indexOf(live) + 1).find(kept) : undefined;
    const undo = was && !broken.has(was.id) ? [{ do: "undo" as const, to: was.id, name: "Undo" }] : [];
    // Only what deploys by itself waits: files and a fixed image are put live by hand, which always goes.
    const { kind } = service.source;
    const waits = !!env.held_why || kind === "repo" || kind === "git" || (kind === "image" && !!env.follow_tag);
    if (waits || undo.length)
      all.push({
        id: "held",
        title: env.held_after ? "Rolled back" : "Deploys are held",
        text: env.held_why ? sentence(env.held_why) : waits ? "New pushes wait until somebody deploys." : "The next deploy goes live as always.",
        buttons: waits ? [...undo, { do: "pushes", name: "Let pushes deploy" }] : undo,
      });
  }
  if (env.frozen) all.push({ id: "frozen", title: "Deploys are stopped", text: [env.frozen.until ? `Until ${time(env.frozen.until)}.` : !env.freeze?.windows?.length && "Until somebody lifts it.", env.frozen.reason && sentence(env.frozen.reason)].filter(Boolean).join(" "), buttons: [{ do: "place", place: "settings", item: "deploys", fix: "admin", name: "Change it" }] });
  if (env.waiting_for_ci) all.push({ id: "ci", title: "A push waits for its checks", text: `${env.waiting_for_ci.slice(0, 7)} deploys when they pass.`, buttons: [] });

  const waits = env.needs_deploy && live && !under(newest) ? waitsOf(pending, { ...service.run, ...env.run }, built, reachMoved(events, env.name, live.created_at)) : undefined;
  if (waits && !(ending && waits.count === 1 && !later.length)) {
    const put = backOf(pending, waits.count + later.length, service, env);
    all.push({
      id: "waits",
      title: waits.count ? plural(waits.count, "change waits", "changes wait") + " for a deploy" : later.length ? "Changes wait for new files" : "Changes wait for a deploy",
      text: [waits.text, later.length && `${listed(later)} ${later.length === 1 ? "is" : "are"} used the next time somebody runs roll up.`].filter(Boolean).join(" ") || undefined,
      felt: waits.felt,
      buttons: later.length && !waits.count ? [] : [{ ...again, name: waits.count === 1 ? "Deploy it" : "Deploy them", main: !ending }, ...(put ? [{ do: "put" as const, ...put, name: waits.count === 1 ? "Put it back" : "Put them back" }] : [])],
    });
  }
  // Forgotten, it costs somebody money: the app can't sleep while it's open, and a copy of it runs for nothing else.
  const sleeps = runsNow.min_instances === 0;
  const long = openIn(events, env.name).filter((e) => now - e.at >= HOUR && (sleeps || e.kind === "audit.console.opened"));
  if (long.length) {
    const [first] = long;
    const by = named((first.data.actor as string | null) ?? null);
    all.push({
      id: "shell",
      title: `${by || "Somebody"} ${by === "You" ? "have" : "has"} been in it for ${span(now - first.at)}`,
      text: `${first.kind === "audit.console.opened" ? `${by === "You" ? "Your" : "Their"} shell runs in a copy of the app, which costs money until it's closed.` : `The app can't fall asleep until ${by === "You" ? "your" : "their"} shell or command ends.`}${long.length > 1 ? ` ${long.length - 1} more ${long.length > 2 ? "have" : "has"} been open for over an hour.` : ""}`,
      buttons: [{ do: "place", place: "shell", fix: "admin", name: "Who's in it" }],
    });
  }
  if (env.credentials_ending?.length) all.push({ id: "ending", title: "It runs with a password that ends soon", text: `A new one is ready. It ends ${time(Math.min(...env.credentials_ending.map((c) => c.at)))}.`, buttons: [{ do: "again", name: "Deploy again", main: true }] });
  if (env.base_updated?.length) all.push({ id: "base", title: "Its base image has an update", text: listed(env.base_updated) + ".", buttons: [{ do: "fresh", name: "Build on it" }] });
  return all.sort((a, b) => Number(!!b.bad) - Number(!!a.bad));
}
