/**
 * What waits on a person in each project (Linear's Inbox, gathered): the alerts nobody has
 * acknowledged, what asks for their yes in its secrets, and the previews someone has to look at. Home's pills and the sidebar's project
 * rows read it from one store, asked once a minute while the tab is visible (in the background
 * too once the browser may notify: a new alert then says so, as a new approval does) and again
 * after an alert is acknowledged or a request answered (`refreshNeedsYou`). The secrets cost a few reads a
 * project, so they're asked every five minutes, when the tab comes back, and never behind another. What waits for a yes is the top bar's own list
 * (`components/access/waiting.tsx`), which Home names too, and bots are the sidebar's.
 */

import { useEffect, useSyncExternalStore } from "react";
import { useSession } from "./accounts-session";
import type { OpenAlert } from "./apps-api";
import type { Attention } from "./home-overview";
import { allOf, type Answer, answerOf, isNo, setKnown, useKnown } from "./known";
import { useOrgs } from "./org-scope";
import type { OrgInvite } from "./orgs-api";
import { needsYou } from "./preview-filter";
import type { Preview } from "./previews-api";
import { callQuiet } from "./roll-api";
import { mayApprove, secretAsks, secretAsksAt, type SecretAsk } from "./secrets-waiting";
import type { Invite, ResourceKind, WorkspaceProject } from "./workspace-api";
import { useWorkspace } from "./workspace-store";

/** A preview that waits for a yes: a fork's pull request nobody let run yet, or pages that look different from main's. */
export interface PreviewAsk {
  id: string;
  title: string;
  /** The pull request's number, when it's of one. */
  number: number | null;
  wants: "run" | "look";
}

/** A project's open alerts nobody acknowledged, what waits for this person's yes in its secrets and its previews, and how many of its previews need someone. */
export interface Waiting {
  alerts: OpenAlert[];
  asks: SecretAsk[];
  looks: PreviewAsk[];
  previews: number;
}

export const NOTHING: Waiting = { alerts: [], asks: [], looks: [], previews: 0 };

const waitsForYes = (p: Preview): PreviewAsk[] => {
  const wants = p.desired === "deleted" ? null : p.state === "awaiting_approval" ? "run" : p.visual_review?.state === "changed" ? "look" : null;
  return wants ? [{ id: p.id, title: p.title, number: p.pull?.number ?? p.number ?? p.github_pr, wants }] : [];
};

export function waitingOf(alerts: OpenAlert[], previews: Preview[], asks: SecretAsk[] = []): Waiting {
  return { alerts: alerts.filter((a) => !a.acked && a.closed_at === undefined), asks, looks: previews.flatMap(waitsForYes), previews: previews.filter(needsYou).length };
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** Where one problem is told and taken, beside its project's canvas (components/workspace/team/address.ts). */
const problemAt = (project: string, a: Pick<OpenAlert, "service" | "id">) => `/dashboard/projects/${project}?team=${a.service}/${a.id}`;

/** A change to a secret, or somebody who wants to see a value: both are requests. */
const asksSaid = (n: number) => `${plural(n, "request waits", "requests wait")} for your yes`;
const previewsSaid = (n: number) => `${plural(n, "preview needs", "previews need")} you`;

/** What waits in one project's secrets, as Home and the Inbox say it. */
const secretsPill = (p: WorkspaceProject, asks: SecretAsk[]) => ({ key: `asks:${p.id}`, tone: "accent" as const, n: asks.length, text: `${asksSaid(asks.length)} in ${p.name}'s secrets`, href: secretAsksAt(p.id, asks) });

/** Home's pills for a project: its secrets' requests and its previews, each where it's dealt with. What's broken is components/workspace/to-fix.ts. */
export function pills(p: WorkspaceProject, w: Waiting): Attention[] {
  const out: Attention[] = [];
  if (w.asks.length) out.push(secretsPill(p, w.asks));
  if (w.previews) out.push({ key: `previews:${p.id}`, tone: "accent", n: w.previews, text: `${previewsSaid(w.previews)} in ${p.name}`, href: `/dashboard/projects/${p.id}/previews?show=you` });
  return out;
}

// ── the store ──

const EVERY_MS = 60_000;
const ASKS_EVERY_MS = 5 * EVERY_MS;
let state: ReadonlyMap<string, Waiting> = new Map();
/** What the two reads said last, which `state` is made of. */
let heard: ReadonlyMap<string, Waiting> = new Map();
const asks = new Map<string, SecretAsk[]>();
/** Which read of a project's secrets is the latest: an older one's answer is dropped. */
const asking = new Map<string, object>();
let asksAt = 0;
/** The projects asked about: those with a service have alerts and previews, those this person approves in have requests. And their key. */
let asked: { project: WorkspaceProject; runs: boolean; approves: boolean }[] = [];
let askedKey = "";
/** Whether this rolld makes previews. */
let previewed = true;
let loadedAt = 0;
/** Which load is the latest: an older one's answer is dropped. */
let generation = 0;
const listeners = new Set<() => void>();
/** The alerts already seen (null until the first answer, which only learns what's there). */
let seen: Set<string> | null = null;
const EMPTY: ReadonlyMap<string, Waiting> = new Map();

/** Whether what's asked here was heard of every project, by what Home calls it. */
export type NeedsSaid = Readonly<Record<"Alerts" | "Previews" | "Requests", Answer>>;
const UNSAID: NeedsSaid = { Alerts: "coming", Previews: "coming", Requests: "coming" };
let said = UNSAID;
/** The same for each project, once it was heard or failed before it ever was. */
const answers = new Map<string, Answer>();
const answered = (of: keyof NeedsSaid, project: string, ok: boolean) => void ((ok || !answers.has(`${of} ${project}`)) && answers.set(`${of} ${project}`, ok ? "here" : "lost"));
const saidOf = (of: keyof NeedsSaid, who: (typeof asked)[number][]) => allOf(...who.map((a) => answers.get(`${of} ${a.project.id}`) ?? "coming"));
/** One list. A no has nothing waiting, and one that failed isn't known. */
const listAt = <T>(path: string) => callQuiet<T[]>(path).catch((e: unknown) => (isNo(e) ? [] : undefined));

async function load(): Promise<void> {
  const mine = ++generation;
  const projects = asked.filter((a) => a.runs).map((a) => a.project);
  loadedAt = Date.now();
  const each = await Promise.all(
    projects.map(async (p): Promise<[string, Waiting]> => {
      const id = encodeURIComponent(p.id);
      const [alerts, previews] = await Promise.all([listAt<OpenAlert>(`/v1/apps/projects/${id}/alerts`), previewed ? listAt<Preview>(`/v1/previews?project=${id}`) : []]);
      if (mine === generation) {
        answered("Alerts", p.id, !!alerts);
        answered("Previews", p.id, !!previews);
      }
      // One that failed says nothing new, so what was heard last stays.
      const [was, now] = [heard.get(p.id) ?? NOTHING, waitingOf(alerts ?? [], previews ?? [])];
      return [p.id, { ...now, ...(!alerts && { alerts: was.alerts }), ...(!previews && { looks: was.looks, previews: was.previews }) }];
    }),
  );
  if (mine !== generation) return;
  heard = new Map(each);
  say();
  tell(projects);
}

/** What waits in the secrets of the projects this person approves in, or of these alone. */
async function loadAsks(only?: ReadonlySet<string>): Promise<void> {
  if (document.visibilityState !== "visible") return;
  if (!only) asksAt = Date.now();
  const mine = {};
  const ids = asked.filter((a) => a.approves && (!only || only.has(a.project.id))).map((a) => a.project.id);
  ids.forEach((id) => asking.set(id, mine));
  await Promise.all(
    ids.map(async (id) => {
      // One that failed says nothing new, so what was heard last stays. Somebody who may not read it any more has nothing waiting.
      const got = await secretAsks(id).catch((e: unknown) => (isNo(e) ? [] : undefined));
      if (asking.get(id) !== mine) return;
      answered("Requests", id, !!got);
      if (got) asks.set(id, got);
    }),
  );
  if (ids.length) say();
}

function say() {
  state = new Map(asked.map(({ project: { id }, approves }) => [id, { ...(heard.get(id) ?? NOTHING), asks: (approves && asks.get(id)) || [] }]));
  const runs = asked.filter((a) => a.runs);
  said = { Alerts: saidOf("Alerts", runs), Previews: saidOf("Previews", runs), Requests: saidOf("Requests", asked.filter((a) => a.approves)) };
  listeners.forEach((l) => l());
}

/** Ask again now (an alert was acknowledged, a request answered): Home and the sidebar follow. Only the secrets something waited in are read again, and those of `answered`: the project it was in, where more may have come in since. */
export async function refreshNeedsYou(answered?: string): Promise<void> {
  if (asked.length) await Promise.all([load(), loadAsks(new Set([...[...state].filter(([, w]) => w.asks.length).map(([id]) => id), ...(answered ? [answered] : [])]))]);
}

/** Ask about these projects (the workspace's, by `useNeedsYou`), when they aren't the ones asked about already. */
export function askNeedsYou(projects: WorkspaceProject[], off?: ReadonlySet<ResourceKind>, ours: ReadonlySet<string> = new Set()): Promise<void> {
  const next = projects.map((project) => ({ project, runs: !off?.has("service") && project.resources.some((r) => r.kind === "service"), approves: mayApprove(project, ours) })).filter((a) => a.runs || a.approves);
  previewed = !off?.has("repo");
  const key = next.map((a) => `${a.project.id}${a.runs ? "+" : ""}${a.approves ? "!" : ""}`).join(",");
  if (key === askedKey) return Promise.resolve();
  askedKey = key;
  asked = next;
  // Another set of projects: their alerts aren't new, only learned.
  seen = null;
  if (next.length) {
    // Of a new one nothing was heard yet.
    say();
    return Promise.all([load(), loadAsks(asksAt ? new Set(next.filter((a) => !asks.has(a.project.id)).map((a) => a.project.id)) : undefined)]).then(() => {});
  }
  generation++;
  heard = EMPTY;
  answers.clear();
  asks.clear();
  asksAt = 0;
  say();
  return Promise.resolve();
}

const mayNotify = () => typeof Notification !== "undefined" && Notification.permission === "granted";

/** A new alert nobody acknowledged, while roll is in the background: the browser says it, and its
 * click opens the alert's service in its environment. */
function tell(projects: WorkspaceProject[]) {
  const open = [...state].flatMap(([id, w]) => w.alerts.map((a) => ({ a, project: projects.find((p) => p.id === id) })));
  const before = seen;
  seen = new Set(open.map(({ a }) => a.id));
  if (!before || document.visibilityState === "visible" || !mayNotify()) return;
  for (const { a, project } of open.filter(({ a }) => !before.has(a.id))) {
    const n = new Notification(a.about, { body: project ? `Open in ${project.name}` : undefined, tag: a.id });
    n.onclick = () => {
      window.focus();
      window.location.assign(project ? problemAt(project.id, a) : "/dashboard");
    };
  }
}

const tick = () => {
  if ((document.visibilityState === "visible" || mayNotify()) && asked.length && Date.now() - loadedAt >= EVERY_MS) void load();
  if (Date.now() - asksAt >= ASKS_EVERY_MS) void loadAsks();
  else if (said.Requests === "lost") void loadAsks(new Set(asked.flatMap(({ project: { id } }) => (answers.get(`Requests ${id}`) === "here" ? [] : [id]))));
};
/** The tab is in front again. Somebody who only goes back and forth doesn't ask each time. */
const back = () => {
  tick();
  if (Date.now() - asksAt >= EVERY_MS) void loadAsks();
};
let timer: ReturnType<typeof setInterval> | undefined;

function subscribe(l: () => void) {
  listeners.add(l);
  if (listeners.size === 1) {
    timer = setInterval(tick, EVERY_MS);
    document.addEventListener("visibilitychange", back);
  }
  return () => {
    listeners.delete(l);
    if (!listeners.size) {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", back);
    }
  };
}

/** What waits in each project, by its id (nothing until the workspace and the first answer are in). */
export function useNeedsYou(): ReadonlyMap<string, Waiting> {
  const ws = useWorkspace();
  const { orgs } = useOrgs();
  const session = useSession();
  const me = session.status === "signed_in" ? session.user.id : null;
  useEffect(() => {
    if (ws.status === "ready") void askNeedsYou(ws.projects, ws.off, new Set([...(me ? [me] : []), ...orgs.map((o) => o.id)]));
  }, [ws.status, ws.projects, ws.off, me, orgs]);
  return useSyncExternalStore(subscribe, () => state, () => EMPTY);
}
/** Whether all of that was heard, for a page that also says when nothing waits. Read beside `useNeedsYou`, which asks. */
export const useNeedsSaid = (): NeedsSaid => useSyncExternalStore(subscribe, () => said, () => UNSAID);

// ── what waits for a yes ──

/** The projects whose secrets have a request for this person: a line each for the Inbox, and the requests in it for the top bar. */
export function useSecretAsks(): (ReturnType<typeof secretsPill> & { project: WorkspaceProject; asks: SecretAsk[] })[] {
  const { projects } = useWorkspace();
  const needs = useNeedsYou();
  return projects.flatMap((p) => {
    const asks = needs.get(p.id)?.asks ?? [];
    return asks.length ? [{ ...secretsPill(p, asks), project: p, asks }] : [];
  });
}

/** The projects whose previews wait for a yes this person can give: whoever only looks at a project can't. */
export function usePreviewAsks(): { project: WorkspaceProject; asks: PreviewAsk[] }[] {
  const { projects } = useWorkspace();
  const needs = useNeedsYou();
  return projects.flatMap((project) => {
    const asks = project.role === "viewer" ? [] : (needs.get(project.id)?.looks ?? []);
    return asks.length ? [{ project, asks }] : [];
  });
}

/** Where one preview is looked at and answered. */
export const previewAskAt = (project: string, a: Pick<PreviewAsk, "id">) => `/dashboard/projects/${encodeURIComponent(project)}/previews?preview=${encodeURIComponent(a.id)}`;

/** Home's pills for the requests the top bar's "2 waiting" counts: the first two by name, then how many more. */
export function approvalPills(asks: readonly { id: string; text: string; href: string }[]): Attention[] {
  const first = asks.slice(0, 2).map(({ id, ...a }) => ({ key: `ask:${id}`, tone: "accent" as const, ...a }));
  const rest = asks.slice(2);
  return rest.length ? [...first, { key: "ask:more", tone: "accent", n: rest.length, text: `${plural(rest.length, "more request waits", "more requests wait")} for your yes`, href: rest[0].href }] : first;
}

// ── what waits on your review ──

/** `GET /v1/code/review-requests`: an open pull request asking you to review its current head. */
export interface ReviewAsk {
  repo: string;
  change: string;
  number: number;
  title: string;
  /** A fork's pull request: its title is its author's. */
  outside?: boolean;
  required: boolean;
  requested_at: number;
}

/** Home's pills for what waits on your review (GitHub's review-requested:@me): one each for the
 *  first two, newest first, then how many more, which goes to the newest of those. */
export function reviewPills(asks: ReviewAsk[]): Attention[] {
  const href = (a: ReviewAsk) => `/${a.repo}/changes/${a.number}`;
  const first = asks.slice(0, 2).map((a) => ({ key: `review:${a.change}`, tone: "accent" as const, text: `Review ${a.repo}#${a.number}: ${a.title}`, href: href(a) }));
  const rest = asks.slice(2);
  return rest.length ? [...first, { key: "review:more", tone: "accent", n: rest.length, text: `${plural(rest.length, "more pull request waits", "more pull requests wait")} on your review`, href: href(rest[0]) }] : first;
}

/** What comes from other people: asked again each time somebody comes to it, as it may be done by then, and every five minutes while it's on screen (sooner where it couldn't be read). */
function useTheirs<T>(path: string) {
  const ask = { person: true, read: () => callQuiet<T>(path) };
  useKnown<T>(path, ask);
  return useKnown<T>(path, { ...ask, every: 5 * EVERY_MS });
}
/** What waits on your review, with whether it was heard. */
export const useReviews = () => useTheirs<ReviewAsk[]>("/v1/code/review-requests");
const NONE: ReviewAsk[] = [];
/** Those alone: nothing while it loads, for someone roll code doesn't know, or when the call fails. */
export const useReviewAsks = (): ReviewAsk[] => useReviews().value ?? NONE;

// ── invites waiting on you ──

/** An invite waiting for the signed-in person: to a project (`GET /v1/workspace/invites`) or an organisation (`GET /v1/org-invites`). */
export interface InviteAsk {
  id: string;
  /** The project's or the organisation's name. */
  to: string;
  role: string;
  state: string;
}

/** Home's pill for each invite still to accept (`pending`): it goes to the invites page, where
 *  it's answered (a project's by the email's link while the server takes nothing else). */
export function invitePills(invites: InviteAsk[]): Attention[] {
  return invites
    .filter((i) => i.state === "pending")
    .map((i) => ({ key: `invite:${i.id}`, tone: "accent" as const, text: `You're invited to ${i.to} as ${i.role}`, href: "/dashboard/invites" }));
}

const ORG_INVITES = "/v1/org-invites";
const PROJECT_INVITES = "/v1/workspace/invites";
/** The person's invites, and whether they were heard; none for someone signed out. */
export function useInviteAsks(): { invites: InviteAsk[]; said: Answer } {
  const orgs = useTheirs<OrgInvite[]>(ORG_INVITES);
  const projects = useTheirs<Invite[]>(PROJECT_INVITES);
  const ask = (i: OrgInvite | Invite, to: string): InviteAsk => ({ id: i.id, to, role: i.role, state: i.state });
  return { invites: [...(orgs.value ?? []).map((i) => ask(i, i.org_name)), ...(projects.value ?? []).map((i) => ask(i, i.project_name))], said: allOf(answerOf(orgs), answerOf(projects)) };
}
/** The invites page read them, and one that was answered there waits no more. */
export function invitesRead(orgs: OrgInvite[] | null, projects: Invite[] | null) {
  if (orgs) setKnown(ORG_INVITES, () => orgs);
  if (projects) setKnown(PROJECT_INVITES, () => projects);
}
