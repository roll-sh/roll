/**
 * What waits on a person in each project (Linear's Inbox, gathered): the alerts nobody has
 * acknowledged and the previews someone has to look at. Home's pills and the sidebar's project
 * rows read it from one store, asked once a minute while the tab is visible and again after an
 * alert is acknowledged (`refreshNeedsYou`). Access approvals and bots aren't here: the header and
 * the sidebar show those on every page.
 */

import { useEffect, useSyncExternalStore } from "react";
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
      href: places.size === 1 ? `/app/apps/${encodeURIComponent(open[0].service)}?env=${encodeURIComponent(open[0].environment)}` : `/app/projects/${p.id}?settings=services`,
    });
  }
  if (w.previews) out.push({ key: `previews:${p.id}`, tone: "accent", text: `${plural(w.previews, "preview needs", "previews need")} you in ${p.name}`, href: `/app/projects/${p.id}/previews?show=you` });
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
  listeners.forEach((l) => l());
}

/** Ask again now (an alert was acknowledged): Home and the sidebar follow. */
export function refreshNeedsYou(): Promise<void> {
  return asked.length ? load() : Promise.resolve();
}

function ask(projects: WorkspaceProject[]) {
  const withService = projects.filter((p) => p.resources.some((r) => r.kind === "service"));
  const key = withService.map((p) => p.id).join(",");
  if (key === askedKey) return;
  askedKey = key;
  asked = withService;
  if (withService.length) void load();
  else {
    generation++;
    state = EMPTY;
    listeners.forEach((l) => l());
  }
}

const tick = () => {
  if (document.visibilityState === "visible" && asked.length && Date.now() - loadedAt >= EVERY_MS) void load();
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
    if (ws.status === "ready") ask(ws.projects);
  }, [ws.status, ws.projects]);
  return useSyncExternalStore(subscribe, () => state, () => EMPTY);
}
