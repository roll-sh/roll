/**
 * What waits on a person in each project (Linear's Inbox, gathered): the alerts nobody has
 * acknowledged and the previews someone has to look at. Home's pills and the sidebar's project
 * rows read it from one store, asked once a minute while the tab is visible (in the background
 * too once the browser may notify: a new alert then says so, as a new approval does) and again
 * after an alert is acknowledged (`refreshNeedsYou`). Access approvals and bots aren't here: the header and
 * the sidebar show those on every page.
 */

import { useEffect, useState, useSyncExternalStore } from "react";
import type { OpenAlert } from "./apps-api";
import type { Attention } from "./home-overview";
import { needsYou } from "./preview-filter";
import type { Preview } from "./previews-api";
import { callQuiet } from "./roll-api";
import type { WorkspaceProject } from "./workspace-api";
import { useWorkspace } from "./workspace-store";

/** A project's open alerts nobody acknowledged, and how many of its previews need someone. */
export interface Waiting {
  alerts: OpenAlert[];
  previews: number;
}

export const NOTHING: Waiting = { alerts: [], previews: 0 };

export function waitingOf(alerts: OpenAlert[], previews: Preview[]): Waiting {
  return { alerts: alerts.filter((a) => !a.acked && a.closed_at === undefined), previews: previews.filter(needsYou).length };
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** Home's pills for a project: its alerts (danger), then its previews (accent), each where it's dealt with. */
export function pills(p: WorkspaceProject, w: Waiting): Attention[] {
  const out: Attention[] = [];
  const open = w.alerts;
  if (open.length) {
    const places = new Set(open.map((a) => `${a.service}/${a.environment}`));
    out.push({
      key: `alerts:${p.id}`,
      tone: "danger",
      text: open.length === 1 ? `${open[0].about} · ${p.name}` : `${plural(open.length, "open alert", "open alerts")} in ${p.name}`,
      // One environment's: its service's page there, whose conditions say each with Acknowledge; else the project's notifications.
      href: places.size === 1 ? `/dashboard/apps/${encodeURIComponent(open[0].service)}?env=${encodeURIComponent(open[0].environment)}` : `/dashboard/projects/${p.id}?settings=services`,
    });
  }
  if (w.previews) out.push({ key: `previews:${p.id}`, tone: "accent", text: `${plural(w.previews, "preview needs", "previews need")} you in ${p.name}`, href: `/dashboard/projects/${p.id}/previews?show=you` });
  return out;
}

// ── the store ──

const EVERY_MS = 60_000;
let state: ReadonlyMap<string, Waiting> = new Map();
/** The projects asked about (those with a service: only they have alerts or previews), and their key. */
let asked: WorkspaceProject[] = [];
let askedKey = "";
let loadedAt = 0;
/** Which load is the latest: an older one's answer is dropped. */
let generation = 0;
const listeners = new Set<() => void>();
/** The alerts already seen (null until the first answer, which only learns what's there). */
let seen: Set<string> | null = null;
const EMPTY: ReadonlyMap<string, Waiting> = new Map();

async function load(): Promise<void> {
  const mine = ++generation;
  const projects = asked;
  loadedAt = Date.now();
  const each = await Promise.all(
    projects.map(async (p): Promise<[string, Waiting]> => {
      const id = encodeURIComponent(p.id);
      // A product this rolld doesn't run, or a call that fails, says nothing.
      const [alerts, previews] = await Promise.all([
        callQuiet<OpenAlert[]>(`/v1/apps/projects/${id}/alerts`).catch(() => []),
        callQuiet<Preview[]>(`/v1/previews?project=${id}`).catch(() => []),
      ]);
      return [p.id, waitingOf(alerts, previews)];
    }),
  );
  if (mine !== generation) return;
  state = new Map(each);
  tell(projects);
  listeners.forEach((l) => l());
}

/** Ask again now (an alert was acknowledged): Home and the sidebar follow. */
export function refreshNeedsYou(): Promise<void> {
  return asked.length ? load() : Promise.resolve();
}

/** Ask about these projects (the workspace's, by `useNeedsYou`), when they aren't the ones asked about already. */
export function askNeedsYou(projects: WorkspaceProject[]): Promise<void> {
  const withService = projects.filter((p) => p.resources.some((r) => r.kind === "service"));
  const key = withService.map((p) => p.id).join(",");
  if (key === askedKey) return Promise.resolve();
  askedKey = key;
  asked = withService;
  // Another set of projects: their alerts aren't new, only learned.
  seen = null;
  if (withService.length) return load();
  generation++;
  state = EMPTY;
  listeners.forEach((l) => l());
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
      window.location.assign(`/dashboard/apps/${encodeURIComponent(a.service)}?env=${encodeURIComponent(a.environment)}`);
    };
  }
}

const tick = () => {
  if ((document.visibilityState === "visible" || mayNotify()) && asked.length && Date.now() - loadedAt >= EVERY_MS) void load();
};
let timer: ReturnType<typeof setInterval> | undefined;

function subscribe(l: () => void) {
  listeners.add(l);
  if (listeners.size === 1) {
    timer = setInterval(tick, EVERY_MS);
    document.addEventListener("visibilitychange", tick);
  }
  return () => {
    listeners.delete(l);
    if (!listeners.size) {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", tick);
    }
  };
}

/** What waits in each project, by its id (nothing until the workspace and the first answer are in). */
export function useNeedsYou(): ReadonlyMap<string, Waiting> {
  const ws = useWorkspace();
  useEffect(() => {
    if (ws.status === "ready") void askNeedsYou(ws.projects);
  }, [ws.status, ws.projects]);
  return useSyncExternalStore(subscribe, () => state, () => EMPTY);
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
  return rest.length ? [...first, { key: "review:more", tone: "accent", text: `${plural(rest.length, "more pull request waits", "more pull requests wait")} on your review`, href: href(rest[0]) }] : first;
}

/** What waits on your review, read when Home opens and when its tab comes back. Nothing while it
 *  loads, for someone roll code doesn't know, or when the call fails. */
export function useReviewAsks(): ReviewAsk[] {
  const [asks, setAsks] = useState<ReviewAsk[]>([]);
  useEffect(() => {
    let live = true;
    const read = () => void callQuiet<ReviewAsk[]>("/v1/code/review-requests").then((a) => live && setAsks(a), () => {});
    read();
    const back = () => document.visibilityState === "visible" && read();
    document.addEventListener("visibilitychange", back);
    return () => {
      live = false;
      document.removeEventListener("visibilitychange", back);
    };
  }, []);
  return asks;
}

// ── invites waiting on you ──

/** `GET /v1/workspace/invites`: the invites to projects waiting for the signed-in person. */
export interface InviteAsk {
  id: string;
  project_name: string;
  role: string;
  state: string;
}

/** Home's pill for each invite still to accept (`pending`): it goes to the invites page, where
 *  the email's link accepts it (the token is only in the email). */
export function invitePills(invites: InviteAsk[]): Attention[] {
  return invites
    .filter((i) => i.state === "pending")
    .map((i) => ({ key: `invite:${i.id}`, tone: "accent" as const, text: `You're invited to ${i.project_name} as ${i.role}`, href: "/dashboard/invites" }));
}

/** The person's invites, read when Home opens; nothing for someone signed out or when it fails. */
export function useInviteAsks(): InviteAsk[] {
  const [invites, setInvites] = useState<InviteAsk[]>([]);
  useEffect(() => {
    let live = true;
    void callQuiet<InviteAsk[]>("/v1/workspace/invites").then((l) => live && setInvites(l), () => {});
    return () => {
      live = false;
    };
  }, []);
  return invites;
}
