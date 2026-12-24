import type { Avatar, Bot, DisplayState } from "./bots-api";
import { STATES } from "./bot-state";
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
  /** Other words it's found by, not shown ("tokens" finds MCP and access). */
  also?: string;
}
/** A place: Enter opens `href`. */
export interface Place extends JumpRow {
  href: string;
}
/** What the shell does on Enter: the palette carries it out (app-shell.tsx). */
export type JumpAction = "new-project" | "new-bot" | "agent-settings" | "sign-out";
export interface Act extends JumpRow {
  action: JumpAction;
}
/**
 * A bot to ask (docs/code/bots.md §10.2.13): Enter opens a one-line ask to it in the palette,
 * which starts a chat with it and goes to that session. `label` is `@handle`, so typing `@` lists
 * the bots and nothing else.
 */
export interface BotJump extends JumpRow {
  bot: { owner: string; handle: string; display_name: string; avatar: Avatar; display: DisplayState; state: Bot["state"]; estop: boolean };
}
/** A context to switch to (Linear's Switch workspace, Vercel's Switch team): Enter makes it the app's. */
export interface ScopeJump extends JumpRow {
  scope: "personal" | `org_${string}`;
}
export type Jump = Place | Act | BotJump | ScopeJump;

/** An organisation's places in ⌘K (its page, settings, members, billing) and switching to it; and back to your own. */
export function orgJumps(orgs: readonly { id: string; name: string; display_name?: string | null }[], scope: string): Jump[] {
  const out: Jump[] = [];
  for (const o of orgs) {
    const name = o.display_name || o.name;
    if (scope !== o.id) out.push({ id: `scope:${o.id}`, label: `Switch to ${name}`, hint: "Organisation", scope: o.id as `org_${string}`, also: `${o.name} org team workspace` });
    out.push({ id: `org:${o.id}`, label: name, hint: "Organisation", href: `/${o.name}`, also: `${o.name} org` });
    out.push({ id: `org-settings:${o.id}`, label: `${name} settings`, hint: "Organisation · Settings", href: `/${o.name}?tab=settings`, also: `${o.name} org` });
    out.push({ id: `org-members:${o.id}`, label: `${name} members`, hint: "Organisation · Members", href: `/${o.name}?tab=settings#members`, also: `${o.name} org people invite` });
    out.push({ id: `org-billing:${o.id}`, label: `${name} billing`, hint: "Organisation · Billing", href: `/dashboard/orgs/${encodeURIComponent(o.name)}/billing`, also: `${o.name} org plan spend` });
  }
  if (scope !== "personal" && orgs.length) out.unshift({ id: "scope:personal", label: "Switch to your own", hint: "Personal", scope: "personal", also: "personal me switch workspace" });
  return out;
}

/** The bots the viewer can ask, as ⌘K rows; with the bots' own pages ("New bot", "Needs you (2)"). */
export function botJumps(bots: BotJump["bot"][], waiting: number): Jump[] {
  const out: Jump[] = bots.map((b) => ({
    id: `bot:${b.owner}/${b.handle}`,
    label: `@${b.handle}`,
    hint: `${b.estop ? "Stopped" : b.state !== "active" ? "Paused" : b.display === "done" ? "Free" : STATES[b.display].label} · ${b.owner}`,
    bot: b,
  }));
  out.push(
    { id: "action:new-bot", label: "New bot", hint: "Bots", action: "new-bot" },
    { id: "page:/dashboard/bots/inbox", label: waiting ? `Needs you (${waiting})` : "Needs you", hint: "Bots", href: "/dashboard/bots/inbox" },
    { id: "page:/dashboard/bots/settings", label: "Bots' settings", hint: "Bots", href: "/dashboard/bots/settings" },
  );
  return out;
}

const ACTIONS: { action: JumpAction; label: string }[] = [
  { action: "new-project", label: "New project" },
  { action: "agent-settings", label: "Agent settings" },
  { action: "sign-out", label: "Sign out" },
];

/** A project's own pages, after its canvas and secrets (project-tabs.tsx; settings is a sheet on the canvas). */
const PROJECT_PAGES: { label: string; path: string; also?: string }[] = [
  { label: "Previews", path: "/previews", also: "flows rules notes sessions" },
  { label: "Logs", path: "/logs" },
  { label: "Metrics", path: "/metrics" },
  { label: "Members", path: "/members", also: "people invite roles" },
  { label: "Settings", path: "?settings=general" },
  { label: "Notifications", path: "?settings=services", also: "alerts webhooks spend limits drains" },
];

/** The dashboard's own pages ⌘K opens; `conventions.test.ts` checks every app route is one, or
 *  says why not. A page with `kind` is listed only where that product runs. */
export const PAGES: { label: string; href: string; kind?: ResourceKind; also?: string }[] = [
  { label: "Home", href: "/dashboard" },
  { label: "Repositories", href: "/dashboard/code", kind: "repo" },
  { label: "Inbox", href: "/dashboard/inbox", kind: "repo", also: "notifications mentions replies assigned" },
  { label: "Your previews", href: "/dashboard/previews", also: "deployments my changes pull requests" },
  { label: "MCP and access", href: "/dashboard/access", also: "tokens keys oauth connections" },
  { label: "New token", href: "/dashboard/access/new", also: "api key" },
  { label: "Connect a site", href: "/dashboard/access/site", also: "oauth app authorization login with roll client id" },
  { label: "Approvals", href: "/dashboard/access/approvals" },
  { label: "Audit log", href: "/dashboard/access/audit" },
  { label: "Agents", href: "/dashboard/agents" },
  { label: "Account", href: "/dashboard/account", also: "profile passkeys sessions two-factor 2fa security email" },
  { label: "Billing", href: "/dashboard/settings/billing", also: "plan spend cap invoices payment subscription" },
  { label: "Your profile", href: "/dashboard/settings/profile", also: "preferences notes what my bots remember forget secrets" },
  { label: "Invites", href: "/dashboard/invites", also: "invitations join" },
  { label: "New organisation", href: "/dashboard/orgs/new", also: "org team create" },
  { label: "People", href: "/dashboard/people", also: "users accounts invite admins" },
  { label: "Chat identities", href: "/dashboard/chat-link", also: "slack discord chat" },
  { label: "Connect a machine", href: "/dashboard/agents/connect", also: "computer agent up" },
  { label: "Shared threads", href: "/dashboard/agents/shares", also: "agents shares" },
  { label: "Services", href: "/dashboard/apps", kind: "service" },
  { label: "Databases", href: "/dashboard/databases", kind: "postgres" },
  { label: "Redis", href: "/dashboard/redis", kind: "redis" },
  { label: "NoSQL", href: "/dashboard/nosql", kind: "nosql" },
  { label: "Search", href: "/dashboard/search", kind: "search" },
  { label: "Streams", href: "/dashboard/streams", kind: "stream" },
  { label: "Storage", href: "/dashboard/storage", kind: "bucket" },
  { label: "Storage IAM", href: "/dashboard/storage/-/iam", kind: "bucket", also: "users policies roles" },
  { label: "Storage accounts", href: "/dashboard/storage/-/accounts", kind: "bucket" },
  { label: "Storage API", href: "/dashboard/storage/-/api", kind: "bucket", also: "keys endpoint s3" },
  { label: "Queues", href: "/dashboard/queues", kind: "queue" },
  { label: "Queue list", href: "/dashboard/queues/queues", kind: "queue" },
  { label: "Queues exchanges", href: "/dashboard/queues/exchanges", kind: "queue" },
  { label: "Queues connections", href: "/dashboard/queues/connections", kind: "queue" },
  { label: "Queues vhosts", href: "/dashboard/queues/vhosts", kind: "queue" },
  { label: "Queues users", href: "/dashboard/queues/users", kind: "queue" },
  { label: "Queues policies", href: "/dashboard/queues/policies", kind: "queue" },
  { label: "Queues usage", href: "/dashboard/queues/usage", kind: "queue" },
  { label: "Migrate to roll queues", href: "/dashboard/queues/migrate", kind: "queue", also: "rabbitmq import" },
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
  out.push(...PAGES.filter((p) => !p.kind || kinds.has(p.kind)).map((p) => ({ id: `page:${p.href}`, label: p.label, hint: "Page", href: p.href, also: p.also })));
  const home = new Map<string, string>();
  const views: Jump[] = [];
  for (const p of projects) {
    out.push({ id: `project:${p.id}`, label: p.name, hint: "Project", href: `/dashboard/projects/${p.id}` });
    out.push({ id: `secrets:${p.id}`, label: `${p.name} secrets`, hint: "Project · Secrets", href: `/dashboard/projects/${p.id}/secrets` });
    for (const e of envs[p.id] ?? [])
      views.push({ id: `env:${p.id}:${e.slug}`, label: `${p.name} ${e.name}`, hint: "Project · Secrets", href: `/dashboard/projects/${p.id}/secrets?env=${encodeURIComponent(e.slug)}` });
    for (const v of PROJECT_PAGES)
      views.push({ id: `project${v.path}:${p.id}`, label: `${p.name} ${v.label.toLowerCase()}`, hint: `Project · ${v.label}`, href: `/dashboard/projects/${p.id}${v.path}`, also: v.also });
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
  // "@" alone lists every bot (a team is rarely more than a screenful).
  if (tokens.length === 1 && tokens[0] === "@") return targets.filter((j) => "bot" in j).slice(0, 12);
  const q = tokens.join(" ");
  const scored: { j: Jump; score: number; at: number }[] = [];
  targets.forEach((j, at) => {
    const hay = "bot" in j ? `${j.label} ${j.bot.display_name} ${j.hint}` : `${j.label} ${j.hint} ${j.also ?? ""}`;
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
