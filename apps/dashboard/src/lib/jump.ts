import type { ResourceKind, WorkspaceProject } from "./workspace-api";
import { KIND_LABEL, type ResourceView } from "./workspace-resources";

/**
 * ⌘K goes places (docs/dashboard-polish.md, "Keys"): type part of a name and Enter opens it. The
 * dashboard's pages (the products this rolld runs), every project and its secrets, and every
 * resource, from the workspace store the sidebar already holds; nothing is fetched to search.
 */
export interface Jump {
  id: string;
  label: string;
  /** What it is, on the right: "Project", "Redis · shop". */
  hint: string;
  href: string;
}

const PAGES: { label: string; href: string; kind?: ResourceKind }[] = [
  { label: "Home", href: "/dashboard" },
  { label: "Repositories", href: "/dashboard/code", kind: "repo" },
  { label: "MCP and access", href: "/dashboard/access" },
  { label: "Agents", href: "/dashboard/agents" },
  { label: "Account", href: "/dashboard/account" },
  { label: "Databases", href: "/dashboard/databases", kind: "postgres" },
  { label: "Redis", href: "/dashboard/redis", kind: "redis" },
  { label: "NoSQL", href: "/dashboard/nosql", kind: "nosql" },
  { label: "Search", href: "/dashboard/search", kind: "search" },
  { label: "Streams", href: "/dashboard/streams", kind: "stream" },
  { label: "Storage", href: "/dashboard/storage", kind: "bucket" },
  { label: "Queues", href: "/dashboard/queues", kind: "queue" },
  { label: "Tasks", href: "/dashboard/tasks", kind: "tasks" },
];

/** Every place ⌘K can open, in the order a tie shows them: pages, projects, then resources. */
export function jumpTargets(projects: WorkspaceProject[], inventory: Map<string, ResourceView>, kinds: Set<ResourceKind>): Jump[] {
  const out: Jump[] = PAGES.filter((p) => !p.kind || kinds.has(p.kind)).map((p) => ({ id: `page:${p.href}`, label: p.label, hint: "Page", href: p.href }));
  const home = new Map<string, string>();
  for (const p of projects) {
    out.push({ id: `project:${p.id}`, label: p.name, hint: "Project", href: `/dashboard/projects/${p.id}` });
    out.push({ id: `secrets:${p.id}`, label: `${p.name} secrets`, hint: "Project · Secrets", href: `/dashboard/projects/${p.id}/secrets` });
    for (const r of p.resources) home.set(`${r.kind}:${r.ref}`, p.name);
  }
  for (const [key, v] of inventory) {
    const project = home.get(key);
    out.push({ id: `resource:${key}`, label: v.name, hint: project ? `${KIND_LABEL[v.kind]} · ${project}` : KIND_LABEL[v.kind], href: v.href });
  }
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
