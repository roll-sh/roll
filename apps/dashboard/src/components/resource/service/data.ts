import { useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { deployStatus, followChanges, type AppEvent, type Backup, type CronRun, type Deployment, type Environment, type Job, type OpenAlert, type Pending, type Plan, type Service, type SiteForm, type UptimeCheck, type Variables } from "@/lib/apps-api";
import { env as envPath, mainEnvironment, PRODUCTION, svc } from "@/lib/apps-services";
import { refreshNeedsYou } from "@/lib/home-waiting";
import { beganEarlier, forgetAsks } from "@/lib/html-asks";
import { ahead, Looking, setKnown, useKnown } from "@/lib/known";
import { noticeFailed } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { workspaceApi } from "@/lib/workspace-api";
import { refreshInventory } from "@/lib/workspace-store";
import { numbersAhead, spendAhead } from "../numbers";
import { doing } from "./words";

/** An environment without what somebody wrote into it: its live config, its own pages and its snippets. Settings asks for those itself. */
export type Env = Omit<Environment, "config" | "pages" | "snippets" | "checks" | "heartbeat_urls"> & { checks?: CheckSeen[] };
export const bareEnv = ({ config: _config, pages: _pages, snippets: _snippets, heartbeat_urls: _urls, checks, ...e }: Environment): Env => ({ ...e, ...(e.frozen && { frozen: whenOf(e) }), ...(checks && { checks: checks.map(bareCheck) }) });
/** A server from before says only that deploys are stopped now: until when and why is in what was set. */
const whenOf = ({ frozen, freeze }: Pick<Environment, "frozen" | "freeze">) => ((frozen as unknown) === true ? { until: freeze?.until, reason: freeze?.reason } : frozen);
/** A check without what it sends and the script it runs, where somebody may have typed a password. */
export type CheckSeen = Omit<UptimeCheck, "headers" | "body" | "browser"> & { headers?: string[]; body?: boolean; browser?: boolean };
export const bareCheck = ({ headers, body, browser, ...c }: UptimeCheck): CheckSeen => ({ ...c, ...(headers && { headers: Object.keys(headers) }), ...(body && { body: true }), ...(browser && { browser: true }) });
/** A deployment without what the app printed when it failed, which its log shows to whoever opens it. */
export type Deploy = Omit<Deployment, "error_detail" | "restore_points" | "plan"> & { plan: Pick<Plan, "provider" | "framework" | "install" | "build" | "start" | "variables"> | null };
export const bareDeploy = ({ error_detail: _detail, restore_points: _points, plan, ...d }: Deployment): Deploy => ({ ...d, plan: plan && { provider: plan.provider, framework: plan.framework, install: plan.install, build: plan.build, start: plan.start, variables: plan.variables } });
/** The keys its code names (`.env.example`), when the newest deploy failed. */
export const askedFor = (deploys: readonly Deploy[] | undefined): readonly string[] => (deploys?.[0]?.status === "failed" && deploys[0].plan?.variables) || NONE;
const NONE: readonly string[] = [];

export const deploysPath = (id: string, e: string) => `${envPath(id, e)}/deploys`;
const readEnv = (id: string, e: string) => callQuiet<Environment>(envPath(id, e)).then(bareEnv);
export const readDeploys = (id: string, e: string) => callQuiet<Deployment[]>(deploysPath(id, e)).then((all) => all.map(bareDeploy));

/** Reads of roll's own records and what it counted. None of them starts the app, reads a value or a line it printed, or is written down (docs/apps/http-api.md, docs/numbers.md). */
export function serviceAhead(id: string) {
  ahead(svc(id), () => callQuiet<Service>(svc(id)));
  ahead(envPath(id, PRODUCTION), () => readEnv(id, PRODUCTION));
  ahead(deploysPath(id, PRODUCTION), () => readDeploys(id, PRODUCTION));
  numbersAhead(envPath(id, PRODUCTION));
  spendAhead(svc(id));
}

export type App = ReturnType<typeof useApp>;
/** Everything its places read of one environment, asked again when the service says something changed. */
export function useApp(id: string, asked: string | undefined, project: string, place?: string) {
  const [open, setOpen] = useState(false);
  const every = open ? 30_000 : 5_000;
  const service = useKnown<Service>(svc(id), { every, read: () => callQuiet(svc(id)) });
  const main = (service.value && mainEnvironment(service.value)?.name) ?? PRODUCTION;
  /** The address may name one that's gone: the page then says so and shows its first. */
  const there = !asked || !service.value || service.value.environments.some((e) => e.name === asked);
  const name = asked && there ? asked : main;
  const at = !service.value || service.value.environments.length ? envPath(id, name) : null;
  const env = useKnown<Env>(at, { every, read: () => readEnv(id, name) });
  const deploys = useKnown<Deploy[]>(at && deploysPath(id, name), { every, read: () => readDeploys(id, name) });
  const events = useKnown<AppEvent[]>(`${svc(id)}/activity?all=1`, { every: 60_000, read: () => callQuiet(`${svc(id)}/activity?all=1`) });
  const alerts = useKnown<OpenAlert[]>(`/v1/apps/projects/${encodeURIComponent(project)}/alerts`, { every: 60_000, read: () => callQuiet(`/v1/apps/projects/${encodeURIComponent(project)}/alerts`) });
  // The sidebar counts them too, and asks only once a minute by itself.
  const problems = alerts.value?.map((a) => a.id + !!a.acked).join();
  const had = useRef(problems);
  useEffect(() => {
    if (had.current !== undefined && problems !== undefined && had.current !== problems) void refreshNeedsYou();
    had.current = problems;
  }, [problems]);
  /** What waits for a deploy, and which code that deploy runs while a newer one is on its way. */
  const pending = useKnown<Pending>(at && env.value?.active && (env.value.needs_deploy || deploys.value?.some((d) => deployStatus(d.status).tone === "busy")) ? `${at}/pending` : null, { every: 30_000, read: () => callQuiet(`${at}/pending`) });
  // What's known of it is from before the last deploy when something waits again.
  const { again: seeWaiting } = pending;
  const waits = !!env.value?.needs_deploy;
  useEffect(() => void (waits && seeWaiting()), [waits, seeWaiting]);
  /** The newest 50 of what somebody or a schedule ran, and of a cron service's own runs, where they're shown. */
  const jobs = useKnown<Job[]>(at && place === "jobs" ? `${at}/jobs` : null, { every, read: () => callQuiet(`${at}/jobs`) });
  const cron = service.value?.run.type === "cron" && (!place || place === "overview" || place === "jobs");
  const runs = useKnown<CronRun[]>(at && cron ? `${at}/runs` : null, { every, read: () => callQuiet(`${at}/runs`) });
  const disk = !!service.value?.run.volume;
  const backups = useKnown<Backup[]>(at && disk && place === "backups" ? `${at}/volume/backups` : null, { every: 60_000, read: () => callQuiet(`${at}/volume/backups`) });
  /** Only a site of files has forms of its own. */
  const site = !!deploys.value?.some((d) => d.plan?.provider === "static");
  const forms = useKnown<SiteForm[]>(at && site ? `${at}/forms` : null, { every: 60_000, read: () => callQuiet(`${at}/forms`) });
  /** Those of them nobody set, by name: what the card says too (workspace/unset.ts). */
  const asks = askedFor(deploys.value);
  const names = useKnown<string[]>(at && asks.length ? `names:${at}/variables` : null, { every: 30_000, read: () => callQuiet<Variables>(`${at}/variables`).then(({ vars }) => vars.map((v) => v.name)) });
  const unset = useMemo(() => (names.value && asks.length ? asks.filter((n) => !names.value!.includes(n)) : NONE), [names.value, asks]);
  const readers = { service, env, deploys, events, alerts, pending, names, jobs, runs, backups, forms };
  const again = useLive(id, readers, setOpen);

  const { acting, act } = useAct(again);
  /** Shown at once; what the server makes of it comes right after. */
  const show = useCallback((change: Partial<Env>) => at && setKnown<Env>(at, (was) => ({ ...was, ...change })), [at]);
  return { id, name, at, there, site, ...readers, unset, again, acting, act, show };
}

type Readers = Record<string, { again: () => Promise<void> }>;
/** Follows the service while somebody looks. A deploy moves many things at once, which is one round of reads. */
function useLive(id: string, readers: Readers, setOpen: (open: boolean) => void) {
  const latest = useRef(readers);
  latest.current = readers;
  const again = useCallback(() => Promise.all(Object.values(latest.current).map((r) => r.again())), []);
  const look = useContext(Looking);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const onChange = () => {
      timer ??= setTimeout(() => {
        timer = undefined;
        forgetAsks();
        void again();
      }, 300);
    };
    const onOpen = (open: boolean) => {
      setOpen(open);
      // A deploy that moved while the page's code came is in neither.
      if (open && beganEarlier()) onChange();
    };
    let off = () => {};
    const follow = () => {
      off();
      off = look.now ? followChanges(id, { onChange, onOpen }) : () => {};
    };
    follow();
    const stop = look.subscribe(follow);
    return () => {
      stop();
      off();
      clearTimeout(timer);
    };
  }, [id, again, look, setOpen]);
  return again;
}

/** One thing at a time, said by its name. What went wrong is said plainly, and the page and its card hear the rest together. */
function useAct(again: () => Promise<unknown>) {
  const [acting, set] = useState<string | null>(null);
  const busy = useRef(false);
  const act = useCallback(
    async <T,>(name: string, failed: string, run: () => Promise<T>): Promise<T | undefined> => {
      if (busy.current) return undefined;
      busy.current = true;
      set(name);
      try {
        const done = await toDo(doing(failed), run);
        await again();
        void refreshInventory().catch(() => {});
        return done;
      } catch (e) {
        noticeFailed(failed, e);
        return undefined;
      } finally {
        busy.current = false;
        set(null);
      }
    },
    [again],
  );
  return { acting, act };
}

/** Who did something, as a deployment or an entry names them. Nobody's name where the server names somebody this person can't see. */
export type Who = { name: string; kind: "person" | "token" | "roll"; /** It's who looks. */ me?: boolean };
/** In a sentence: "you", their name, or nothing. */
export const calledBy = (w: Who) => (w.me ? "you" : w.name);
/** Turns those names into people of this project. `mine`: who looks, who needn't be one of its people to do something in it. */
export function usePeople(project: string, mine?: { id: string; handle: string }) {
  const { value: known } = useKnown<[string, string][]>(`names:${project}`, { read: () => workspaceApi.members(project).then((all) => all.map((m) => [m.user, m.handle])) });
  const [id, handle] = [mine?.id, mine?.handle];
  return useMemo(() => {
    const names = new Map(known);
    return (actor: string | null): Who => {
      if (actor && actor === id) return { name: handle!, kind: "person", me: true };
      if (!actor || actor === "operator" || actor === "roll") return { name: "roll", kind: "roll" };
      if (actor.startsWith("token:")) return { name: actor.slice(6), kind: "token" };
      if (actor.startsWith("git:")) return { name: actor.slice(4), kind: "person" };
      if (actor.startsWith("usr_")) return { name: names.get(actor) ?? "", kind: "person" };
      return { name: actor, kind: "person" };
    };
  }, [known, id, handle]);
}
