/**
 * What Home says about the workspace, worked out from what the workspace store already holds (the
 * projects, every product's resources, this month's spend): nothing here asks rolld for anything.
 */

import type { ResourceKind, WorkspaceProject } from "./workspace-api";
import { CARD_H, CARD_W, resourceKey, type ResourceState, type ResourceView } from "./workspace-resources";

type Inventory = ReadonlyMap<string, ResourceView>;
type Spend = ReadonlyMap<string, number | null>;

/** Where a kind's own page is (the list of every one of them). */
export const KIND_HOME: Record<ResourceKind, string> = {
  service: "/dashboard/apps",
  postgres: "/dashboard/databases",
  redis: "/dashboard/redis",
  nosql: "/dashboard/nosql",
  search: "/dashboard/search",
  stream: "/dashboard/streams",
  bucket: "/dashboard/storage",
  queue: "/dashboard/queues",
  tasks: "/dashboard/tasks",
  repo: "/dashboard/code",
};

/** The order Home lists kinds in: what runs your code, then data, then messaging, then source. */
export const KIND_ORDER: ResourceKind[] = ["service", "postgres", "redis", "nosql", "search", "stream", "queue", "tasks", "bucket", "repo"];

/** How many resources are up, asleep (scaled to zero) and failing. */
export interface Tally {
  total: number;
  running: number;
  asleep: number;
  failing: number;
}

const BUCKET: Record<ResourceState, keyof Omit<Tally, "total">> = {
  online: "running",
  starting: "running",
  idle: "asleep",
  failed: "failing",
  missing: "failing",
};

export function tally(views: Iterable<ResourceView>): Tally {
  const t: Tally = { total: 0, running: 0, asleep: 0, failing: 0 };
  for (const v of views) {
    t.total++;
    t[BUCKET[v.state]]++;
  }
  return t;
}

/** Every kind this rolld runs with its tally, in Home's order (kinds with none included). */
export function fleet(inventory: Inventory, kinds: ReadonlySet<ResourceKind>): { kind: ResourceKind; tally: Tally }[] {
  const by = new Map<ResourceKind, ResourceView[]>();
  for (const v of inventory.values()) by.set(v.kind, [...(by.get(v.kind) ?? []), v]);
  return KIND_ORDER.filter((k) => kinds.has(k) || by.has(k)).map((kind) => ({ kind, tally: tally(by.get(kind) ?? []) }));
}

/** A project's resources as its product has them now (one the product no longer has is left out). */
export const viewsOf = (p: WorkspaceProject, inventory: Inventory) => p.resources.flatMap((r) => inventory.get(resourceKey(r)) ?? []);

/** This month's spend on the placed resources, by kind, largest first; kinds with nothing placed are left out. */
export function spendByKind(projects: WorkspaceProject[], spend: Spend): { kind: ResourceKind; usd: number }[] {
  const by = new Map<ResourceKind, number>();
  for (const r of projects.flatMap((p) => p.resources)) by.set(r.kind, (by.get(r.kind) ?? 0) + (spend.get(resourceKey(r)) ?? 0));
  return [...by].map(([kind, usd]) => ({ kind, usd })).sort((a, b) => b.usd - a.usd || KIND_ORDER.indexOf(a.kind) - KIND_ORDER.indexOf(b.kind));
}

/** Something that wants its owner: said once at the top of Home, and it goes where it's fixed. */
export interface Attention {
  key: string;
  tone: "danger" | "accent";
  text: string;
  href: string;
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** What's failing and what waits for a redeploy, project by project (failures first). */
export function attention(projects: WorkspaceProject[], inventory: Inventory): Attention[] {
  const failing: Attention[] = [];
  const changes: Attention[] = [];
  for (const p of projects) {
    const views = viewsOf(p, inventory);
    const href = `/dashboard/projects/${p.id}`;
    const failed = views.filter((v) => v.state === "failed");
    if (failed.length) failing.push({ key: `failing:${p.id}`, tone: "danger", text: failed.length === 1 ? `${failed[0].name} in ${p.name}: ${failed[0].stateLabel.toLowerCase()}` : `${failed.length} failing in ${p.name}`, href });
    const staged = views.reduce((n, v) => n + (v.toDeploy?.length ?? 0), 0);
    if (staged) changes.push({ key: `changes:${p.id}`, tone: "accent", text: `${plural(staged, "change", "changes")} to deploy in ${p.name}`, href });
  }
  return [...failing, ...changes];
}

/** One line for the top of Home: how much there is and how it's doing. */
export function summary(projects: WorkspaceProject[], all: Tally): string {
  const parts = [plural(projects.length, "project", "projects"), plural(all.total, "resource", "resources")];
  if (!all.total) return parts.join(" · ");
  const doing = [all.running && `${all.running} running`, all.asleep && `${all.asleep} scaled to zero`, all.failing && `${all.failing} failing`].filter(Boolean);
  return `${parts.join(" · ")} · ${doing.join(", ")}`;
}

// ── a project's canvas, small ──

/** The least of the canvas a small map shows, so one card isn't drawn the size of the map. */
const MAP_MIN = { w: 1000, h: 300 };
const MAP_PAD = 36;

/** The part of a project's canvas its small map shows: every card, centred, never closer than `MAP_MIN`. */
export function mapBox(cards: { x: number; y: number }[]): { x: number; y: number; w: number; h: number } {
  if (!cards.length) return { x: 0, y: 0, ...MAP_MIN };
  const x0 = Math.min(...cards.map((c) => c.x)) - MAP_PAD;
  const y0 = Math.min(...cards.map((c) => c.y)) - MAP_PAD;
  const x1 = Math.max(...cards.map((c) => c.x + CARD_W)) + MAP_PAD;
  const y1 = Math.max(...cards.map((c) => c.y + CARD_H)) + MAP_PAD;
  const w = Math.max(x1 - x0, MAP_MIN.w);
  const h = Math.max(y1 - y0, MAP_MIN.h);
  return { x: x0 - (w - (x1 - x0)) / 2, y: y0 - (h - (y1 - y0)) / 2, w, h };
}

// ── what to do next ──

export interface Step {
  key: "project" | "resource" | "repo" | "agent";
  title: string;
  detail: string;
  done: boolean;
}

/**
 * The first things a workspace does, each ticked from what exists (never from a click): Home shows
 * them until they're all done. `agents`: whether a machine is connected or an agent ever ran
 * (null while that isn't known, which counts as not yet).
 */
export function nextSteps(projects: WorkspaceProject[], inventory: Inventory, agents: boolean | null): Step[] {
  const repos = [...inventory.values()].some((v) => v.kind === "repo");
  return [
    { key: "project", title: "Make a project", detail: "A canvas for one app and everything it needs.", done: projects.length > 0 },
    { key: "resource", title: "Add what it runs", detail: "A service from your code, a database, a cache or a bucket. Idle ones cost nothing.", done: projects.some((p) => p.resources.length > 0) },
    { key: "repo", title: "Bring your code", detail: "Push a repository to roll or connect one from GitHub.", done: repos },
    { key: "agent", title: "Put an agent to work", detail: "Connect a computer with `roll agent up`, then say what to get done.", done: agents === true },
  ];
}
