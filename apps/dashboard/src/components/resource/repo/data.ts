import { useContext, useEffect, useMemo, useRef } from "react";
import { appLogo } from "@/lib/app-logo";
import type { Deployment, Service } from "@/lib/apps-api";
import { env, mainEnvironment, servicesApi } from "@/lib/apps-services";
import { subscribe, type Change, type ChangesetSummary, type CiView, type Queue, type Repo, type WorkItem } from "@/lib/code-api";
import { beganEarlier, forgetAsks } from "@/lib/html-asks";
import { ahead, Looking, setKnown, useKnown, type Heard } from "@/lib/known";
import type { Logo } from "@/lib/logos";
import { viewerHome } from "@/lib/repo-data";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { headOf, type Broken } from "./landings";

export const pathOf = (ref: string) => `/v1/code/repos/${ref.split("/").map(encodeURIComponent).join("/")}`;

/** A pull request as the page shows it: what it says and its comments stay on its own page. */
export type Pull = Omit<Change, "body">;
const bare = ({ body: _, ...c }: Change): Pull => c;

const openPath = (ref: string) => `${pathOf(ref)}/changes?state=open,queued,conflict&sort=updated&limit=50`;
const landedPath = (ref: string, limit: number) => `${pathOf(ref)}/changes?state=landed&limit=${limit}`;
const logPath = (ref: string, limit: number) => `${pathOf(ref)}/log?limit=${limit}`;
/** What changed between two commits. It has the code itself: never kept. */
export const comparePath = (ref: string, from: string, to: string) => `${pathOf(ref)}/compare/${from}..${to}`;
const pulls = (path: string) => callQuiet<Change[]>(path).then((all) => all.map(bare));
const commits = (path: string) => callQuiet<{ items: ChangesetSummary[] }>(path).then((p) => p.items);

/** What's read at first, which is a day of a busy repository, and what more is when somebody looks further back. */
const near = { pulls: 60, commits: 100 };
export const far = { pulls: 200, commits: 500 };

/** What the overview shows first. Four plain reads of the repository, which wake nothing and are written nowhere. */
export function repoAhead(ref: string) {
  ahead(pathOf(ref), async () => {
    const repo = await callQuiet<Repo>(pathOf(ref));
    if (repo.head) ahead(homeOf(ref), () => viewerHome(repo));
    return repo;
  });
  ahead(openPath(ref), () => pulls(openPath(ref)));
  ahead(landedPath(ref, near.pulls), () => pulls(landedPath(ref, near.pulls)));
  ahead(logPath(ref, near.commits), () => commits(logPath(ref, near.commits)));
}

const homeOf = (ref: string) => `${pathOf(ref)}#home`;
/** Its files and README on the default branch, and the latest release. */
export const useHome = (ref: string, repo: Repo | undefined) => useKnown(repo && headOf(repo) ? homeOf(ref) : null, { every: 300_000, read: () => viewerHome(repo!) });

export type Repository = ReturnType<typeof useRepository>;
/** Everything the overview reads, asked again when the repository says that something happened. */
export function useRepository(ref: string, long: boolean) {
  const repo = useKnown<Repo>(pathOf(ref), { every: 30_000, read: () => callQuiet(pathOf(ref)) });
  const some = repo.value && headOf(repo.value) ? ref : null;
  const open = useKnown<Pull[]>(some && openPath(ref), { every: 30_000, read: () => pulls(openPath(ref)) });
  const mine = useKnown<number[]>(some && `${pathOf(ref)}/changes?state=open&review_requested=@me`, {
    every: 60_000,
    read: () => pulls(`${pathOf(ref)}/changes?state=open&review_requested=%40me&limit=50`).then(
        (all) => all.map((c) => c.number),
        // Only a person is asked for a review; whoever looks with another key isn't.
        (e) => (e instanceof ApiError && [400, 401, 403].includes(e.status) ? [] : Promise.reject(e)),
      ),
  });
  const landed = useKnown<Pull[]>(some && landedPath(ref, near.pulls), { every: 60_000, read: () => pulls(landedPath(ref, near.pulls)) });
  const log = useKnown<ChangesetSummary[]>(some && logPath(ref, near.commits), { every: 60_000, read: () => commits(logPath(ref, near.commits)) });
  const more = long ? some : null;
  const allLanded = useKnown<Pull[]>(more && landedPath(ref, far.pulls), { every: 300_000, read: () => pulls(landedPath(ref, far.pulls)) });
  const allLog = useKnown<ChangesetSummary[]>(more && logPath(ref, far.commits), { every: 300_000, read: () => commits(logPath(ref, far.commits)) });
  const queued = some && repo.value?.land_policy === "queue" ? `${pathOf(ref)}/queue` : null;
  const queue = useKnown<Queue>(queued, { every: 30_000, read: () => callQuiet(queued!) });
  const ci = useKnown<CiView>(some && `${pathOf(ref)}/ci`, { every: 60_000, read: () => callQuiet(`${pathOf(ref)}/ci`) });
  const broken = useKnown<Broken[]>(some && `${pathOf(ref)}/work?label=broken-main`, {
    every: 60_000,
    read: () => brokenIn(ref),
  });
  const all = { repo, open, mine, landed, log, allLanded, allLog, queue, ci, broken };
  useLive(ref, all);
  return all;
}

/** It isn't open any more, or it changed: shown before it's heard again. */
export const changePull = (ref: string, id: string, to: (c: Pull) => Pull | null) => setKnown<Pull[]>(openPath(ref), (all) => all.flatMap((c) => (c.id === id ? (to(c) ?? []) : c)));
export const addPull = (ref: string, c: Change) => setKnown<Pull[]>(openPath(ref), (all) => [bare(c), ...all.filter((o) => o.id !== c.id)]);
export const setRepo = (ref: string, to: (r: Repo) => Repo) => setKnown<Repo>(pathOf(ref), to);

/** What's open about a red main. */
export const brokenIn = (ref: string) => callQuiet<WorkItem[]>(`${pathOf(ref)}/work?label=broken-main&state=open,claimed,review&limit=20`).then((all) => all.map(brokenOf));
/** What roll's own issue about a red main says: which checks, on which commit, and the one it was traced to. */
function brokenOf(w: WorkItem): Broken {
  return {
    id: w.id,
    number: w.number,
    checks: w.title.match(/\((.+)\)$/)?.[1].split(", ") ?? [],
    at: w.body.match(/ at `(cs_\w+)`/)?.[1],
    // A check's output and a commit's title are in it too, and either can say anything: only the line roll wrote counts.
    traced: w.body.replace(/^```$[\s\S]*?^```$/gm, "").match(/^Bisected to `(cs_\w+)`/m)?.[1],
    since: w.created_at,
  };
}

type Reader = Pick<Heard<unknown>, "again">;
/** The repository's own stream, while somebody looks: a burst of landings is one more read, not a hundred. */
function useLive(ref: string, all: Record<"repo" | "open" | "landed" | "log" | "allLanded" | "allLog" | "queue" | "ci" | "broken", Reader>) {
  const latest = useRef(all);
  latest.current = all;
  const look = useContext(Looking);
  useEffect(() => {
    const due = new Set<keyof typeof all>();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const soon = (...which: (keyof typeof all)[]) => {
      which.forEach((w) => due.add(w));
      timer ??= setTimeout(() => {
        timer = undefined;
        forgetAsks();
        for (const w of due) void latest.current[w].again();
        due.clear();
      }, 600);
    };
    let off = () => {};
    const follow = () => {
      off();
      off = look.now
        ? subscribe(ref, {
            // What moved while the page's code came is in neither.
            open: (open) => open && beganEarlier() && soon("repo", "open", "landed", "log"),
            landed: () => soon("repo", "landed", "log", "allLanded", "allLog", "open", "queue"),
            change: () => soon("open", "repo"),
            check: () => soon("open", "ci", "broken"),
            review: () => soon("open"),
            queue: () => soon("queue", "open"),
            work: () => soon("broken"),
            push: () => soon("repo", "log", "allLog"),
          })
        : () => {};
    };
    follow();
    const stop = look.subscribe(follow);
    return () => {
      stop();
      off();
      clearTimeout(timer);
    };
  }, [ref, look]);
}

/** An app of this project that's built from the repository. */
export type App = { id: string; name: string; root?: string; logo?: Logo; env: string; live: string | null };
/** One of its deploys, as far as the line shows it. */
export type Deploy = Pick<Deployment, "id" | "status" | "revision" | "created_at" | "finished_at" | "trigger">;

/** `now`: its name, where the card still has an older one. */
export function useApps(project: string | null, ref: string, now = ref) {
  const names = [ref, now].map((n) => n.toLowerCase());
  return useKnown<App[]>(project && `/v1/apps/services?project=${project}&repo=${ref}`, {
    every: 60_000,
    read: async () =>
      (await servicesApi.services(project!)).flatMap((s: Service) => {
        const e = mainEnvironment(s);
        return s.source.kind === "repo" && names.includes(s.source.repo.toLowerCase()) && e
          ? { id: s.id, name: s.name, root: s.source.root, logo: appLogo(s), env: e.name, live: e.active?.id ?? null }
          : [];
      }),
  });
}

const slim = ({ id, status, revision, created_at, finished_at, trigger }: Deployment): Deploy => ({ id, status, revision, created_at, finished_at, trigger });
async function twoAtOnce<T, R>(all: readonly T[], ask: (t: T) => Promise<R>): Promise<R[]> {
  const heard: R[] = [];
  const left = all.entries();
  const go = async () => {
    for (const [i, one] of left) heard[i] = await ask(one);
  };
  await Promise.all([go(), go()]);
  return heard;
}
/** Each app's last hundred deploys, newest first. One whose deploys couldn't be read isn't in it. */
export function useDeploys(apps: readonly App[] | undefined): ReadonlyMap<string, readonly Deploy[]> {
  const key = apps?.length ? "deploys:" + apps.map((a) => a.id + "/" + a.env).join() : null;
  const known = useKnown<[string, Deploy[]][]>(key, {
    every: 60_000,
    read: async () => (await twoAtOnce(apps!, (a) => callQuiet<Deployment[]>(`${env(a.id, a.env)}/deploys`).then((all): [string, Deploy[]][] => [[a.id, all.map(slim)]], () => []))).flat(),
  });
  return useMemo(() => new Map(known.value), [known.value]);
}
