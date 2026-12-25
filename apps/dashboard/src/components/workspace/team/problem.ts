import { useMemo } from "react";
import { PRODUCTION } from "@/lib/apps-services";
import { appsApi, type OpenAlert } from "@/lib/apps-api";
import { refreshNeedsYou } from "@/lib/home-waiting";
import { noRoute } from "@/lib/not-open";
import { setKnown, useKnown } from "@/lib/known";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { stamp } from "../../resource/service/words";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { changes, type Did } from "./did";
import { useHasApps } from "./runs";

const DAY = 86_400_000;
/** The service's own page reads the same one, so what's taken here is taken there. */
export const alertPath = (project: string, id: string) => `${path(project)}/${encodeURIComponent(id)}`;
const path = (project: string) => `/v1/apps/projects/${encodeURIComponent(project)}/alerts`;

/** What's wrong with an app, by its card: production's first, then what has lasted longest. */
export const problemsOf = (alerts: readonly OpenAlert[]): ReadonlyMap<string, OpenAlert[]> =>
  Map.groupBy([...alerts].sort((a, b) => Number(b.environment === PRODUCTION) - Number(a.environment === PRODUCTION) || a.opened_at - b.opened_at), (a) => `service:${a.service}`);

export function useProblems(project: WorkspaceProject) {
  const at = useHasApps(project) ? path(project.id) : null;
  const heard = useKnown<OpenAlert[]>(at, { every: 30_000, read: () => callQuiet(at!) });
  const of = useMemo(() => problemsOf(heard.value ?? []), [heard.value]);
  return { of, known: heard.value !== undefined, error: heard.value ? undefined : heard.error, again: heard.again };
}

/** Whoever has all of it, the last to take a part first. Nobody, while a part is nobody's. */
export const takersOf = (all: readonly OpenAlert[]) => (all.length && all.every((a) => a.acked) ? [...new Set([...all].sort((a, b) => b.acked!.at - a.acked!.at).map((a) => a.acked!.by))] : []);

/** Sends one call per alert. What it makes of them shows at once (`then`), and goes back where it failed; the first failure comes back too. */
async function each(project: string, some: readonly OpenAlert[], then: OpenAlert["acked"] | undefined, call: (a: OpenAlert) => Promise<OpenAlert>) {
  const put = (next: readonly OpenAlert[]) => setKnown<OpenAlert[]>(path(project), (was) => was.map((a) => next.find((n) => n.id === a.id) ?? a));
  if (then !== undefined) put(some.map((a) => ({ ...a, acked: then })));
  const heard = await Promise.allSettled(some.map(call));
  put(heard.map((h, i) => (h.status === "fulfilled" ? h.value : some[i])));
  void refreshNeedsYou();
  const no = heard.flatMap((h) => (h.status === "rejected" ? [h.reason as unknown] : []))[0];
  if (no) void callQuiet<OpenAlert[]>(path(project)).then((now) => setKnown(path(project), () => now), () => {});
  return { heard, no };
}
const wrongly = (no: unknown, what: string) => {
  if (noRoute(no)) return "This server can't do that yet";
  if (no instanceof ApiError && no.status === 409) return (no.body as { alert?: unknown } | undefined)?.alert ? "Somebody else took it meanwhile" : "It's over already";
  return no instanceof ApiError && no.status === 403 ? `You aren't allowed to ${what}` : `Couldn't ${what}. Try again`;
};

/** Takes what nobody has yet, or with `over` what others have too (whoever had it is mailed). What went wrong comes back in words, and `theirs` when somebody was quicker. */
export async function take(project: string, all: readonly OpenAlert[], me: string | undefined, over?: boolean): Promise<{ wrong?: string; theirs?: string }> {
  const { heard, no } = await each(project, all.filter((a) => !a.acked || (over && a.acked.by !== me)), me ? { by: me, at: Date.now() } : undefined, (a) => appsApi.ackAlert(a, project, a.acked?.by));
  if (no) return { wrong: wrongly(no, over ? "take it over" : "take it") };
  return { theirs: heard.flatMap((h) => (h.status === "fulfilled" && me && h.value.acked && h.value.acked.by !== me ? [h.value.acked.by] : []))[0] };
}

/** Gives back what you have: nobody is on it then, and whoever is told next is told again. */
export async function giveBack(project: string, all: readonly OpenAlert[], me: string): Promise<{ wrong?: string }> {
  const { no } = await each(project, all.filter((a) => a.acked?.by === me), null, (a) => appsApi.unackAlert(a));
  return no ? { wrong: wrongly(no, "give it back") } : {};
}

/** A crash loop that has been quiet for a while stays a problem until the app has shown it stays up. */
export const quiet = (a: OpenAlert) => a.kind === "crash_loop" && !!a.last_at && (a.closed_at ?? Date.now()) - a.last_at > 10 * 60_000;
const crashing = (a: OpenAlert) => (quiet(a) ? `Crashed ${stamp(a.opened_at)} to ${stamp(a.last_at!)}` : "Keeps crashing");

/** The deploy that failed, when that's the problem itself. */
const itself = (d: Did, alerts: readonly OpenAlert[]) => "deploy" in d && d.deploy.status === "failed" && alerts.some((a) => a.kind === "deploy.failed" && a.environment === d.env && Math.abs(a.opened_at - d.at) < 60_000);
export type Told = { at: number } & ({ did: Did } | { began: OpenAlert; /** What failed, when it was a deploy. */ by?: Did; /** ms since the change right before it. An order in time, never a cause. */ later?: number } | { took: string } | { over: true });
/** What was done to an app around its problems, the oldest first: the last three changes of the day before, and all since, until it was over. */
export function storyOf(did: readonly Did[], alerts: readonly OpenAlert[]): Told[] {
  const start = Math.min(...alerts.map((a) => a.opened_at));
  const end = alerts.every((a) => a.closed_at) ? Math.max(...alerts.map((a) => a.closed_at!)) : undefined;
  const near = did.filter((d) => d.at <= (end ?? Infinity) && changes(d) && !itself(d, alerts) && (!d.env || alerts.some((a) => a.environment === d.env)) && d.at > start - DAY).sort((a, b) => a.at - b.at);
  const before = near.filter((d) => d.at <= start).slice(-3);
  const all: Told[] = [
    ...[...before, ...near.filter((d) => d.at > start)].map((d) => ({ at: d.at, did: d })),
    ...alerts.map((a) => ({ at: a.opened_at, began: a, by: did.find((d) => itself(d, [a])) })),
    ...alerts.flatMap((a) => (a.acked ? [{ at: a.acked.at, took: a.acked.by }] : [])),
    ...(end ? [{ at: end, over: true as const }] : []),
  ].sort((a, b) => a.at - b.at);
  return all.flatMap((t, i) => {
    const last = all[i - 1];
    // Taken in one press, told once.
    if ("took" in t && last && "took" in last && last.took === t.took) return [];
    return "began" in t && last && "did" in last ? [{ ...t, later: t.at - last.at }] : [t];
  });
}

/** What's wrong, for somebody who doesn't know the alert's name. */
export function wrongOf(a: OpenAlert, app: string): string {
  const about = a.about.startsWith(`${app} in ${a.environment}: `) ? a.about.slice(app.length + a.environment.length + 6) : a.about;
  const known: Record<string, string> = {
    crash_loop: crashing(a),
    "deploy.failed": "The last deploy failed",
    "alert.memory": "Its memory is nearly full",
    "alert.cpu": "Its CPU is busy all the time",
    "alert.errors": "Too many requests fail",
    "alert.slo": "Too many requests fail",
    "alert.latency": "It answers slowly",
    "alert.capacity": "It gets more requests than it can take",
    "alert.log": "Its log says something it's watched for",
  };
  return known[a.kind] ?? about.charAt(0).toUpperCase() + about.slice(1);
}
/** What the app was called then, for one that's gone. */
export const appOf = (a: OpenAlert) => a.about.split(` in ${a.environment}: `, 1)[0];
/** What was wrong, once it's over. */
export function pastOf(a: OpenAlert, app: string): string {
  const known: Record<string, string> = {
    "deploy.failed": "A deploy failed",
    crash_loop: "Kept crashing",
    "alert.memory": "Its memory was nearly full",
    "alert.cpu": "Its CPU was busy all the time",
    "alert.errors": "Too many requests failed",
    "alert.slo": "Too many requests failed",
    "alert.latency": "It answered slowly",
    "alert.capacity": "It got more requests than it could take",
    "alert.log": "Its log said something it's watched for",
  };
  return known[a.kind] ?? wrongOf(a, app).replace(/ is (down|slow|failing|burning)$/, " was $1");
}
/** The same with how long it took, once it's one of many things that happened. The row says which app and where. */
export function wasOf(a: OpenAlert): string {
  const app = appOf(a);
  if (!a.closed_at) return `${wrongOf(a, app)}, for ${long(Date.now() - a.opened_at)} now`;
  return `${pastOf(a, app)}, ${a.kind === "deploy.failed" ? "put right after" : "for"} ${long(a.closed_at - a.opened_at)}`;
}

const count = (n: number, of: string) => `${n} ${of}${n === 1 ? "" : "s"}`;
/** "4 minutes", "2 hours". */
export const long = (ms: number) => (ms < 3_600_000 ? count(Math.max(1, Math.round(ms / 60_000)), "minute") : ms < 48 * 3_600_000 ? count(Math.round(ms / 3_600_000), "hour") : count(Math.round(ms / 86_400_000), "day"));

/** The same on a card, which has room for a word or two. The card leaves it out where it says so itself. */
export const shortOf = (a: OpenAlert): string =>
  ({
    "deploy.failed": "Deploy failed",
    crash_loop: crashing(a),
    "alert.memory": "Memory nearly full",
    "alert.cpu": "CPU busy",
    "alert.errors": "Requests fail",
    "alert.slo": "Requests fail",
    "alert.latency": "Slow",
    "alert.capacity": "Too many requests",
    "alert.route": "A route has trouble",
    "check.down": "Down",
    "heartbeat.missed": "Didn't report",
  })[a.kind] ?? "An alert";
