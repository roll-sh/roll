import type { ResourceKind, WorkspaceProject } from "./workspace-api";
import type { KnownEnv } from "./known-envs";
import { KIND_LABEL, type ResourceView } from "./workspace-resources";

/**
 * ⌘K goes places and does things (docs/dashboard-polish.md, "Keys"): type part of a name and Enter
 * opens it. The dashboard's pages (the products this rolld runs), every project and its own pages,
 * every resource, and the shell's actions, from the workspace store the sidebar already holds;
 * nothing is fetched to search.
 */
interface JumpRow {
  id: string;
  label: string;
  /** What it is, on the right: "Project", "Redis · shop", "Action". */
  hint: string;
}
/** A place: Enter opens `href`. */
export interface Place extends JumpRow {
  href: string;
}
/** What the shell does on Enter: the palette carries it out (app-shell.tsx). */
export type JumpAction = "new-project" | "agent-settings" | "sign-out";
export interface Act extends JumpRow {
  action: JumpAction;
}
export type Jump = Place | Act;

const ACTIONS: { action: JumpAction; label: string }[] = [
  { action: "new-project", label: "New project" },
  { action: "agent-settings", label: "Agent settings" },
  { action: "sign-out", label: "Sign out" },
];

/** A project's own pages, after its canvas and secrets (project-tabs.tsx; settings is a sheet on the canvas). */
const PROJECT_PAGES: { label: string; path: string }[] = [
  { label: "Previews", path: "/previews" },
  { label: "Logs", path: "/logs" },
  { label: "Metrics", path: "/metrics" },
  { label: "Members", path: "/members" },
  { label: "Settings", path: "?settings=general" },
];

const PAGES: { label: string; href: string; kind?: ResourceKind }[] = [
  { label: "Home", href: "/dashboard" },
  { label: "Repositories", href: "/dashboard/code", kind: "repo" },
  { label: "MCP and access", href: "/dashboard/access" },
  { label: "New token", href: "/dashboard/access/new" },
  { label: "Approvals", href: "/dashboard/access/approvals" },
  { label: "Audit log", href: "/dashboard/access/audit" },
  { label: "Agents", href: "/dashboard/agents" },
  { label: "Account", href: "/dashboard/account" },
  { label: "Services", href: "/dashboard/apps", kind: "service" },
  { label: "Databases", href: "/dashboard/databases", kind: "postgres" },
  { label: "Redis", href: "/dashboard/redis", kind: "redis" },
  { label: "NoSQL", href: "/dashboard/nosql", kind: "nosql" },
  { label: "Search", href: "/dashboard/search", kind: "search" },
  { label: "Streams", href: "/dashboard/streams", kind: "stream" },
  { label: "Storage", href: "/dashboard/storage", kind: "bucket" },
  { label: "Queues", href: "/dashboard/queues", kind: "queue" },
  { label: "Tasks", href: "/dashboard/tasks", kind: "tasks" },
];

/**
 * Every place ⌘K can open and every action, in the order a tie shows them: actions ("new" is New
 * project before New token), pages, projects and their secrets, resources, then the projects' other
 * pages ("shop" shows shop's cards before its logs; "shop logs" names them).
 */
export function jumpTargets(
  projects: WorkspaceProject[],
  inventory: Map<string, ResourceView>,
  kinds: Set<ResourceKind>,
  /** Each project's environments as last seen (lib/known-envs.ts): "shop production". */
  envs: Readonly<Record<string, readonly KnownEnv[]>> = {},
): Jump[] {
  const out: Jump[] = ACTIONS.map((a) => ({ id: `action:${a.action}`, label: a.label, hint: "Action", action: a.action }));
  out.push(...PAGES.filter((p) => !p.kind || kinds.has(p.kind)).map((p) => ({ id: `page:${p.href}`, label: p.label, hint: "Page", href: p.href })));
  const home = new Map<string, string>();
  const views: Jump[] = [];
  for (const p of projects) {
    out.push({ id: `project:${p.id}`, label: p.name, hint: "Project", href: `/dashboard/projects/${p.id}` });
    out.push({ id: `secrets:${p.id}`, label: `${p.name} secrets`, hint: "Project · Secrets", href: `/dashboard/projects/${p.id}/secrets` });
    for (const e of envs[p.id] ?? [])
      views.push({ id: `env:${p.id}:${e.slug}`, label: `${p.name} ${e.name}`, hint: "Project · Secrets", href: `/dashboard/projects/${p.id}/secrets?env=${encodeURIComponent(e.slug)}` });
    for (const v of PROJECT_PAGES)
      views.push({ id: `project${v.path}:${p.id}`, label: `${p.name} ${v.label.toLowerCase()}`, hint: `Project · ${v.label}`, href: `/dashboard/projects/${p.id}${v.path}` });
    for (const r of p.resources) home.set(`${r.kind}:${r.ref}`, p.name);
  }
  for (const [key, v] of inventory) {
    const project = home.get(key);
    if (v.href) out.push({ id: `resource:${key}`, label: v.name, hint: project ? `${KIND_LABEL[v.kind]} · ${project}` : KIND_LABEL[v.kind], href: v.href });
  }
  out.push(...views);
  return out;
}

/** Where a word of `text` starts with `token` (any word, case-insensitive), or -1. */
function wordStart(text: string, token: string): number {
  const t = text.toLowerCase();
  for (let i = t.indexOf(token); i !== -1; i = t.indexOf(token, i + 1)) if (i === 0 || !/[a-z0-9]/.test(t[i - 1])) return i;
  return -1;
}

/**
 * The places whose name (or kind) has a word starting with each word typed: "shop sec" finds
 * "shop secrets", "cache" finds "shop-cache". A name that starts with the query comes first.
 */
export function findJumps(targets: Jump[], query: string, max = 6): Jump[] {
  const tokens = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!tokens.length) return [];
  const q = tokens.join(" ");
  const scored: { j: Jump; score: number; at: number }[] = [];
  targets.forEach((j, at) => {
    const hay = `${j.label} ${j.hint}`;
    if (!tokens.every((t) => wordStart(hay, t) !== -1)) return;
    const label = j.label.toLowerCase();
    const score = label.startsWith(q) ? 0 : tokens.every((t) => wordStart(j.label, t) !== -1) ? 1 : 2;
    scored.push({ j, score, at });
  });
  return scored
    .sort((a, b) => a.score - b.score || a.at - b.at)
    .slice(0, max)
    .map((s) => s.j);
}
