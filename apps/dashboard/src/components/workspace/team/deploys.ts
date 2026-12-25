import { useMemo } from "react";
import { appsApi, type AppEvent, type AuditChange, type Environment, type EnvironmentPut, type Freeze, type Service } from "@/lib/apps-api";
import { env as envPath, PRODUCTION } from "@/lib/apps-services";
import { setKnown, useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import { ApiError, callQuiet } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { bareEnv, type Env } from "../../resource/service/data";
import { useHasApps } from "./runs";
import { at } from "./when";

/** One app's Production, as who may deploy there sees it. */
export type One = {
  id: string;
  name: string;
  env: Env;
  /** A new version can wait beside the old one. Where it can't, a deploy that needs a yes is refused. */
  waits: boolean;
  /** Its code comes from a repository. */
  code: boolean;
  /** When it was made, ms. */
  born: number;
};
const oneOf = (s: Service, env: Env): One => ({ id: s.id, name: s.name, env, waits: s.run.type === "web" && (!s.run.volume || !!s.run.volume.shared), code: s.source.kind === "repo" || s.source.kind === "git", born: s.created_at });

/** How many are asked at once. */
const BESIDE = 8;
async function inTurns<A, B>(all: readonly A[], ask: (one: A) => Promise<B>): Promise<PromiseSettledResult<B>[]> {
  const heard: PromiseSettledResult<B>[] = [];
  for (let i = 0; i < all.length; i += BESIDE) heard.push(...(await Promise.allSettled(all.slice(i, i + BESIDE).map(ask))));
  return heard;
}

const listAt = (project: string) => `/v1/apps/projects/${encodeURIComponent(project)}/services`;
const useApps = (project: WorkspaceProject) =>
  useKnown<Service[]>(useHasApps(project) ? listAt(project.id) : null, { every: 30_000, read: () => appsApi.services(project.id) });

/** What's stopped in Production now, for the header: which apps, until when and why. */
export function haltOf(services: readonly Service[], now = Date.now()): { says: string; until?: number; why?: string } | null {
  const live = services.flatMap((s) => s.environments.filter((e) => e.name === PRODUCTION).map((e) => ({ name: s.name, frozen: e.frozen })));
  const shut = live.filter(({ frozen: f }) => f && !(f.until && f.until <= now));
  if (!shut.length) return null;
  const one = <T,>(of: (f: NonNullable<(typeof shut)[number]["frozen"]>) => T) => (new Set(shut.map((s) => of(s.frozen!))).size === 1 ? of(shut[0].frozen!) : undefined);
  return { says: shut.length === live.length ? "Deploys stopped" : shut.length === 1 ? `${shut[0].name}'s deploys stopped` : `Deploys of ${shut.length} apps stopped`, until: one((f) => f.until), why: one((f) => f.reason) };
}
export const useHalt = (project: WorkspaceProject) => {
  const { value } = useApps(project);
  return value ? haltOf(value) : null;
};

type Heard = { envs: Record<string, Env>; unheard: string[] };
export function useDeploys(project: WorkspaceProject) {
  const apps = useHasApps(project);
  const services = useApps(project);
  const mine = useMemo(() => services.value?.filter((s) => s.environments.some((e) => e.name === PRODUCTION)), [services.value]);
  const at = mine?.length ? `deploys to production: ${mine.map((s) => s.id).join()}` : null;
  const envs = useKnown<Heard>(at, {
    every: 30_000,
    read: async () => {
      const heard = await inTurns(mine!, (s) => callQuiet<Environment>(envPath(s.id, PRODUCTION)));
      const failed = heard.find((h) => h.status === "rejected");
      if (failed && heard.every((h) => h.status === "rejected")) throw failed.reason;
      return { envs: Object.fromEntries(heard.flatMap((h, i) => (h.status === "fulfilled" ? [[mine![i].id, bareEnv(h.value)]] : []))), unheard: heard.flatMap((h, i) => (h.status === "rejected" ? [mine![i].name] : [])) };
    },
  });
  return useMemo(() => {
    const all = !apps || (mine && !mine.length) ? [] : envs.value && mine?.flatMap((s) => (envs.value!.envs[s.id] ? [oneOf(s, envs.value!.envs[s.id])] : [])).sort((a, b) => a.name.localeCompare(b.name));
    return {
      all,
      unheard: envs.value?.unheard ?? [],
      error: all ? undefined : (services.value ? envs.error : services.error),
      again: () => (services.value ? envs.again() : services.again()),
      /** What the server made of a change, here and on the app's own page. */
      put: (id: string, env: Env) => {
        if (at) setKnown<Heard>(at, (was) => ({ ...was, envs: { ...was.envs, [id]: env } }));
        setKnown<Env>(envPath(id, PRODUCTION), () => env);
        const frozen = env.frozen ? { until: env.freeze?.until, reason: env.freeze?.reason } : undefined;
        setKnown<Service[]>(listAt(project.id), (was) => was.map((s) => (s.id === id ? { ...s, environments: s.environments.map((e) => (e.name === PRODUCTION ? { ...e, frozen } : e)) } : s)));
      },
    };
  }, [apps, mine, envs, services, at, project.id]);
}

const weekly = (f: Freeze | undefined) => !!f?.windows?.length;
/** Stopped by somebody, and not by the weekly times it has anyway. */
export const stopped = ({ freeze: f }: Pick<Env, "freeze">, now = Date.now()) => !!f && (f.until ? f.until > now : !weekly(f));
/** What stops an app until then, or until somebody opens it. Weekly times stay, and nothing can stand in for those that has no end. */
export const stopOf = (f: Freeze | undefined, until: number | undefined, why: string): Freeze | undefined => (weekly(f) ? (until ? { ...f, until } : undefined) : { ...(until && { until }), ...(why && { reason: why }) });
/** What it goes back to when it's opened again. */
export function openOf(f: Freeze | undefined): Freeze | null {
  if (!f || !weekly(f)) return null;
  const { until: _until, ...rest } = f;
  return rest;
}

type To = Pick<EnvironmentPut, "freeze" | "approvals">;
type Change = { app: One; to: To };
/** What an app had before, and what it was left with. */
type Back = Change & { left: string };
/** The same settings of an app as the server says them now. */
const sameOf = (to: To, env: Pick<Env, "freeze" | "approvals">): To => ({ ...("freeze" in to && { freeze: env.freeze ?? null }), ...("approvals" in to && { approvals: env.approvals ?? 0 }) });
type Put = (id: string, env: Env) => void;
/**
 * One call for each app. The first goes alone, so somebody who has to confirm it's them is asked once.
 * Says which didn't take it, and what every other one had before. `what`: what it does, for that question.
 */
export async function changeAll(all: readonly Change[], put: Put, what: string): Promise<{ failed: { app: One; why: unknown }[]; back: Back[] }> {
  const one = async ({ app, to }: Change): Promise<Back> => {
    const now = bareEnv(await toDo(what, () => appsApi.putEnvironment(app.id, PRODUCTION, to)));
    put(app.id, now);
    return { app, to: sameOf(to, app.env), left: JSON.stringify(sameOf(to, now)) };
  };
  const [first] = await Promise.allSettled(all.slice(0, 1).map(one));
  const heard = [...(first ? [first] : []), ...(first?.status === "rejected" && !worthMore(first.reason) ? all.slice(1).map((): PromiseRejectedResult => first) : await inTurns(all.slice(1), one))];
  return {
    failed: heard.flatMap((h, i) => (h.status === "rejected" ? [{ app: all[i].app, why: h.reason as unknown }] : [])),
    back: heard.flatMap((h) => (h.status === "fulfilled" ? [h.value] : [])),
  };
}
/** Gives every app back what it had, except one somebody changed since: theirs stays. */
export async function giveBack(back: readonly Back[], put: Put): Promise<{ failed: { app: One; why: unknown }[]; theirs: One[] }> {
  const read = await inTurns(back, async ({ app }) => bareEnv(await appsApi.environment(app.id, PRODUCTION)));
  const mine: Change[] = [];
  const theirs: One[] = [];
  const failed: { app: One; why: unknown }[] = [];
  read.forEach((r, i) => {
    const { app, to, left } = back[i];
    if (r.status === "rejected") return void failed.push({ app, why: r.reason });
    put(app.id, r.value);
    if (JSON.stringify(sameOf(to, r.value)) === left) mine.push({ app, to });
    else theirs.push(app);
  });
  return { failed: [...failed, ...(await changeAll(mine, put, "Put it back as it was")).failed], theirs };
}
/** Whoever isn't allowed to change one, or didn't confirm it's them, isn't asked for each of the others. */
const worthMore = (e: unknown) => e instanceof ApiError && ![401, 403].includes(e.status);
export const wrongOf = (e: unknown) => (e instanceof ApiError && e.status === 403 ? "You aren't allowed to change this" : "");

/** The ends people mean most, the next first. */
export function endsOf(now = Date.now()): number[] {
  const monday = (8 - new Date(now).getDay()) % 7 || 7;
  return [at(0, 18, now), at(1, 9, now), at(monday, 9, now)].filter((ms, i, all) => ms > now + 1_800_000 && all.indexOf(ms) === i);
}

/** What puts something live there without anybody pressing a button, and in which apps. */
export function doorsOf(all: readonly One[], now = Date.now()): [string, string[]][] {
  const doors = new Map<string, string[]>();
  const add = (door: string, app: string) => doors.set(door, [...(doors.get(door) ?? []), app]);
  for (const { name, env, code } of all) {
    if (env.held || env.approvals || env.frozen || stopped(env, now) || env.attention?.includes("paused")) continue;
    if (env.deploy_tags) add(`A new tag like ${env.deploy_tags}`, name);
    else if (code && env.branch) add(`A push to ${env.branch}`, name);
    if (env.follow_tag) add("A new image", name);
    if (env.hook) add("A deploy link", name);
  }
  return [...doors];
}

/** Who set something, and when. */
export type Set = { who: string | null; at: number };
/** What a stop is made of. An app's weekly times are changed apart from it. */
const KEYS = { freeze: ["freeze", "freeze.until", "freeze.reason"], approvals: ["approvals"] };
/** Who last changed it in an app's Production, among what the project's log says, the newest first. */
export function setterOf(log: readonly AppEvent[], app: string, what: keyof typeof KEYS): Set | undefined {
  const e = log.find((e) => {
    if (e.service !== app || e.environment !== PRODUCTION) return false;
    const keys = Array.isArray(e.data.changes) ? (e.data.changes as AuditChange[]).map((c) => c.key) : ((e.data.changed as string[] | undefined) ?? []);
    return keys.some((k) => KEYS[what].includes(k));
  });
  return e && { who: typeof e.data.actor === "string" ? e.data.actor : null, at: e.at };
}
/** Who set what's in the way of a deploy. Nothing is asked while nothing is. */
export function useSetters(project: string, all: readonly One[] | undefined) {
  const set = (all ?? []).flatMap((a): [string, keyof typeof KEYS][] => [...(stopped(a.env) ? [[a.id, "freeze"] as [string, "freeze"]] : []), ...(a.env.approvals ? [[a.id, "approvals"] as [string, "approvals"]] : [])]);
  const log = useKnown<AppEvent[]>(set.length ? `/v1/apps/projects/${encodeURIComponent(project)}/activity?action=environment&limit=200` : null);
  // Set longer ago than the project's last changes: the app's own log reaches further back.
  const far = log.value ? [...new Set(set.flatMap(([id, what]) => (setterOf(log.value!, id, what) ? [] : [id])))] : [];
  const own = useKnown<AppEvent[]>(far.length ? `who set it: ${far.join()}` : null, { read: async () => (await inTurns(far, (service) => appsApi.projectActivity(project, { service, action: "environment", limit: 200 }))).flatMap((h) => (h.status === "fulfilled" ? h.value : [])) });
  const known = useMemo(() => [...(log.value ?? []), ...(own.value ?? [])], [log.value, own.value]);
  return { of: (app: string, what: keyof typeof KEYS) => setterOf(known, app, what), log: known, /** Whether it's known by now, or known not to be known. */ heard: !set.length || !!log.error || (!!log.value && (!far.length || !!own.value || !!own.error)), again: log.again };
}

/** The apps stopped alike, the ones that aren't, and which of those were made after the stop. */
export function stopsOf(all: readonly One[], at: (app: string) => Set | undefined, now = Date.now()) {
  const alike = new Map<string, One[]>();
  for (const a of all) {
    if (!stopped(a.env, now)) continue;
    const key = JSON.stringify([a.env.freeze!.until ?? 0, a.env.freeze!.reason ?? ""]);
    alike.set(key, [...(alike.get(key) ?? []), a]);
  }
  const stops = [...alike.values()].sort((a, b) => b.length - a.length);
  const since = Math.max(0, ...stops.flat().map((a) => at(a.id)?.at ?? 0));
  const open = stops.length ? all.filter((a) => !stopped(a.env, now)) : [];
  return { stops, late: open.filter((a) => since && a.born > since), open: open.filter((a) => !since || a.born <= since) };
}
