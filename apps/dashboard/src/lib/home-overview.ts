/**
 * What Home says about the workspace, worked out from what the workspace store already holds (the
 * projects, every product's resources, this month's spend): nothing here asks rolld for anything.
 */

import type { ResourceKind, WorkspaceProject } from "./workspace-api";
import { CARD_H, CARD_W, resourceKey, type ResourceState, type ResourceView } from "./workspace-resources";

type Inventory = ReadonlyMap<string, ResourceView>;

/** The page with every one of a kind, until its resources open pages of their own: its line goes with that page. */
export const KIND_HOME: Partial<Record<ResourceKind, string>> = {
  postgres: "/dashboard/databases",
  repo: "/dashboard/code",
};

/** The order Home lists kinds in: what runs your code, then data, then messaging, then source, then the MCP servers agents reach. */
export const KIND_ORDER: ResourceKind[] = ["service", "postgres", "redis", "sqlite", "mysql", "nosql", "search", "stream", "queue", "tasks", "bucket", "repo", "mcp_upstream", "ci"];

/** How many resources are up, asleep (scaled to zero) and failing. A repository is there and runs nothing, and neither does its CI between jobs: it's in the total alone, until something is wrong with it. */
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
  off: "asleep",
  closed: "asleep",
};

export function tally(views: Iterable<ResourceView>): Tally {
  const t: Tally = { total: 0, running: 0, asleep: 0, failing: 0 };
  for (const v of views) {
    t.total++;
    const is = BUCKET[v.state];
    if ((v.kind !== "repo" && v.kind !== "ci") || is === "failing") t[is]++;
  }
  return t;
}

/** Every kind this rolld runs with its tally, in Home's order (kinds with none included). */
export function fleet(inventory: Inventory, kinds: ReadonlySet<ResourceKind>): { kind: ResourceKind; tally: Tally }[] {
  const by = new Map<ResourceKind, ResourceView[]>();
  for (const v of inventory.values()) by.set(v.kind, [...(by.get(v.kind) ?? []), v]);
  // CI has a part of Home of its own.
  return KIND_ORDER.filter((k) => k !== "ci" && (kinds.has(k) || by.has(k))).map((kind) => ({ kind, tally: tally(by.get(kind) ?? []) }));
}

/** A project's resources as its product has them now (one the product no longer has is left out). */
export const viewsOf = (p: WorkspaceProject, inventory: Inventory) => p.resources.flatMap((r) => inventory.get(resourceKey(r)) ?? []);

/** Something that wants its owner: said once at the top of Home, and it goes where it's fixed. */
export interface Attention {
  key: string;
  /** Red is what's broken, the accent what waits for somebody's yes, and the rest is plain. */
  tone: "danger" | "accent" | "plain";
  text: string;
  href: string;
  /** How many things it says, one when it's left out: Home's headline is what its lines add up to. */
  n?: number;
  /** There may be more than it says, so no number is made of it. */
  more?: boolean;
  /** It's in a project this person only looks at. */
  watched?: boolean;
}

const URGENT = { danger: 0, accent: 1, plain: 2 };
type Weighed = Pick<Attention, "tone" | "watched">;
/** What this person can do something about first, and of that the most urgent. */
export const urgentFirst = (a: Weighed, b: Weighed) => +!!a.watched - +!!b.watched || URGENT[a.tone] - URGENT[b.tone];

/** What stands at the top of Home, and what its "4 more" opens: the first three where they stand, and beside them whichever of the three most urgent came later. */
export function firstOf<T extends Weighed>(all: readonly T[]): [T[], T[]] {
  const urgent = new Set([...all].sort(urgentFirst).slice(0, 3));
  const stands = (w: T, i: number) => i < 3 || urgent.has(w);
  return [all.filter(stands), all.filter((w, i) => !stands(w, i))];
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** "Alerts", "Alerts and Invites", "Alerts, Invites and 2 more". */
const named = (all: readonly string[]) => (all.length < 3 ? all.join(" and ") : `${all[0]}, ${all[1]} and ${all.length - 2} more`);

/**
 * How things are, in a sentence. While a product in these projects is `late`, or something that could still add
 * to the number is (`checking`), no number is said, or another one would come after it, and nothing is called
 * working. Nor is it with one that couldn't be read (`lost`).
 */
export function headline(n: number, { more, fresh, needed, checking, late, lost }: { /** Not everything was asked yet, so another number would come after this one. */ more: boolean; fresh: boolean; /** Else it's broken where they may only look. */ needed: boolean; checking: boolean; late: readonly string[]; lost: readonly string[] }): string {
  const early = checking || late.length > 0;
  if (n === 1 || (n && early)) return `${more || early ? "Something" : "One thing"} ${needed ? "needs you" : "is broken"}`;
  if (n) return `${more ? "At least " : ""}${n} things ${needed ? "need you" : "are broken"}`;
  if (late.length) return `Still reading ${late.length > 1 ? "the rest" : late[0]}`;
  if (checking) return "Checking…";
  if (lost.length) return `${named(lost)} couldn't be read`;
  return fresh ? "Welcome to roll" : "Everything is working";
}

/** What waits for a deploy, project by project. What's broken is components/workspace/to-fix.ts. */
export const changePills = (projects: WorkspaceProject[], inventory: Inventory): Attention[] =>
  projects.flatMap((p) => {
    const n = viewsOf(p, inventory).reduce((n, v) => n + (v.toDeploy?.length ?? 0), 0);
    return n ? [{ key: `changes:${p.id}`, tone: "plain" as const, text: `${plural(n, "change", "changes")} to deploy in ${p.name}`, href: `/dashboard/projects/${p.id}` }] : [];
  });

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
  key: "project" | "repo" | "agent";
  title: string;
  detail: string;
  done: boolean;
}

const isCode = ({ kind }: { kind: ResourceKind }) => kind === "repo" || kind === "service";

/**
 * The first things a workspace does, each ticked from what exists (never from a click): Home shows
 * them until they're all done. `agents`: whether a machine is connected or an agent ever ran. Code
 * is there with a repository, and with an app, which has its own from somewhere: one in a project is
 * known from the project, before its product's list is here. A project somebody
 * may only look at is another's: neither it nor what's in it is a step of theirs.
 */
export function nextSteps(all: WorkspaceProject[], inventory: Inventory, agents: boolean, /** This roll runs apps. */ apps = true): Step[] {
  const projects = all.filter((p) => p.role !== "viewer");
  const others = new Set(all.flatMap((p) => (p.role === "viewer" ? p.resources.map(resourceKey) : [])));
  const code = projects.some((p) => p.resources.some((r) => isCode(r) && !r.deleted)) || [...inventory].some(([key, v]) => isCode(v) && !others.has(key));
  return [
    { key: "project", title: "Make a project", detail: "A canvas for one app and everything it needs.", done: projects.length > 0 },
    { key: "repo", title: "Bring your code", detail: apps ? "A repository from GitHub, a link or a folder. roll runs it, with the database it needs." : "Connect a repository from GitHub, or start one on roll.", done: code },
    { key: "agent", title: "Put an agent to work", detail: "Connect your computer, then say what to get done.", done: agents },
  ];
}
