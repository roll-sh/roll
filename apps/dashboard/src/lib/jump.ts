import type { Avatar, Bot, DisplayState } from "./bots-api";
import { STATES } from "./bot-state";
import type { ResourceKind, WorkspaceProject } from "./workspace-api";
import type { KnownEnv } from "./known-envs";
import { KIND_LABEL, resourceKey, type ResourceState, type ResourceView } from "./workspace-resources";
import { KIND_HOME } from "./home-overview";
import type { Opened } from "./opened";
import { cardHref, type Asked } from "../components/resource/address";
import { canOf, opensPage } from "../components/resource/page";
import { placesOf } from "../components/resource/places";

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
  /** Other words it's found by, not shown ("tokens" finds Connections). */
  also?: string;
  /** What it's a part of. A search that names only that finds that first, and its parts after everything else. */
  of?: string;
}
/** A place: Enter opens `href`. */
export interface Place extends JumpRow {
  href: string;
  /** How it stands, where the list says so (`kindJumps`). */
  state?: ResourceState;
}
/** All of one kind: Enter lists them in ⌘K itself. */
export interface KindJump extends JumpRow {
  kind: ResourceKind;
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
/** A desk to go to (lib/desks.ts). */
export interface DeskJump extends JumpRow {
  desk: string;
}
/** What the open page or the project offers (lib/opened.ts): one of its places, or something it does. */
export interface Offered extends JumpRow {
  run: () => void;
}
export type Jump = Place | KindJump | Act | BotJump | DeskJump | Offered;

/** What's open has its own places and actions, which come before everywhere else. */
export const offeredJumps = ({ name, offers }: Opened): Offered[] =>
  offers.filter((o) => !o.here).map((o) => ({ id: `here:${name}:${o.id}`, label: o.name, hint: name, also: `${name} ${o.also ?? ""}`, run: o.run }));

/** An organisation's places in ⌘K (its page, settings, members, billing). */
export function orgJumps(orgs: readonly { id: string; name: string; display_name?: string | null }[]): Jump[] {
  const out: Jump[] = [];
  for (const o of orgs) {
    const name = o.display_name || o.name;
    out.push({ id: `org:${o.id}`, label: name, hint: "Organisation", href: `/${o.name}`, also: `${o.name} org` });
    out.push({ id: `org-settings:${o.id}`, label: `${name} settings`, hint: "Organisation · Settings", href: `/${o.name}?tab=settings`, also: `${o.name} org` });
    out.push({ id: `org-members:${o.id}`, label: `${name} members`, hint: "Organisation · Members", href: `/${o.name}?tab=settings#members`, also: `${o.name} org people invite` });
    out.push({ id: `org-notifications:${o.id}`, label: `${name} notifications`, hint: "Organisation · Notifications", href: `/dashboard/orgs/${encodeURIComponent(o.name)}/notifications`, also: `${o.name} org alerts slack webhook pagerduty` });
    out.push({ id: `org-billing:${o.id}`, label: `${name} billing`, hint: "Organisation · Billing", href: `/dashboard/orgs/${encodeURIComponent(o.name)}/billing`, also: `${o.name} org plan spend` });
  }
  return out;
}

/** The other desks in ⌘K, and making one. */
export const deskJumps = (desks: readonly { id: string; name: string }[], current: string): Jump[] => [
  ...desks.filter((d) => d.id !== current).map((d) => ({ id: `desk:${d.id}`, label: `Switch to ${d.name}`, hint: "Space", desk: d.id, also: `${d.name} space desk switch workspace organisation team` })),
  { id: "page:/dashboard/spaces/new", label: "New space", hint: "Spaces", href: "/dashboard/spaces/new", also: "desk workspace environment temporary make" },
];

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

const ACTIONS: { action: JumpAction; label: string; agents?: true }[] = [
  { action: "new-project", label: "New project" },
  { action: "agent-settings", label: "Agent settings", agents: true },
  { action: "sign-out", label: "Sign out" },
];

/** A project's own pages, after its canvas and secrets (project-tabs.tsx; settings is a page over the canvas). One with
 *  `kind` is listed only where that product runs, one with `apps` only for a project that has an app. */
const PROJECT_PAGES: { label: string; path: string; kind?: ResourceKind; apps?: true; also?: string }[] = [
  { label: "Previews", path: "/previews", kind: "repo", also: "flows rules notes sessions" },
  { label: "Logs", path: "/logs", apps: true },
  { label: "Metrics", path: "/metrics", apps: true },
  { label: "Members", path: "/members", also: "people invite roles" },
  { label: "Settings", path: "?place=settings", also: "rename icon delete" },
  { label: "Notifications", path: "?place=settings&item=notifications", apps: true, also: "alerts email slack webhooks" },
  { label: "Spending", path: "?place=settings&item=spending", apps: true, also: "limit budget cost bill" },
  { label: "Send logs elsewhere", path: "?place=settings&item=logs", apps: true, also: "drains datadog syslog opentelemetry" },
  { label: "Status page", path: "?place=settings&item=status", apps: true, also: "incidents maintenance" },
];

/** The dashboard's own pages ⌘K opens; `conventions.test.ts` checks every app route is one, or
 *  says why not. A page with `kind` is listed only where that product runs, one with `agents` only
 *  where there are agents. */
export const PAGES: { label: string; href: string; kind?: ResourceKind; agents?: true; /** Only for whoever runs this roll. */ runs?: true; /** What's said beside it, when its name needs it: "Page" otherwise. */ hint?: string; also?: string }[] = [
  { label: "Home", href: "/dashboard" },
  { label: "Repositories", href: "/dashboard/code", kind: "repo" },
  { label: "Inbox", href: "/dashboard/inbox", kind: "repo", also: "notifications mentions replies assigned" },
  { label: "Set up CI", href: "/dashboard?ci", kind: "repo", also: "github actions runners runs-on workflows builds tests pipelines blacksmith" },
  { label: "Explore", href: "/dashboard/explore", kind: "repo", also: "feed trending discover follow people stars popular repositories" },
  { label: "Your previews", href: "/dashboard/previews", kind: "repo", also: "deployments my changes pull requests" },
  { label: "Connections", href: "/dashboard/access", also: "mcp access tokens keys oauth" },
  { label: "New key", href: "/dashboard/access/new", hint: "Connections", also: "make api token access" },
  { label: "Connect a website", href: "/dashboard/access/site", hint: "Connections", also: "site oauth app authorization login with roll client id" },
  { label: "What you allowed", href: "/dashboard/access/approvals", hint: "Connections", also: "approvals approve deny requests waiting" },
  { label: "Everything they did", href: "/dashboard/access/audit", hint: "Connections", also: "audit log activity history" },
  { label: "Rules for your team", href: "/dashboard/access/policy", runs: true, hint: "Connections", also: "token policy who can access guardrails lifetime sso scim" },
  { label: "Workspaces", href: "/dashboard/agents", agents: true, also: "agents sandboxes infrastructure threads" },
  { label: "Needs you", href: "/dashboard/agents/needs", hint: "Workspaces", agents: true, also: "waiting for you questions answer" },
  { label: "Running agents", href: "/dashboard/agents/running", hint: "Workspaces", agents: true },
  { label: "Machines", href: "/dashboard/agents/machines", hint: "Workspaces", agents: true, also: "sandboxes computers servers" },
  { label: "Account", href: "/dashboard/account", also: "profile passkeys sessions two-factor 2fa security email" },
  { label: "Billing", href: "/dashboard/settings/billing", also: "plan spend cap invoices payment subscription" },
  { label: "Notifications", href: "/dashboard/settings/notifications", also: "alerts email slack discord teams webhook pagerduty opsgenie what's wrong" },
  { label: "Your profile", href: "/dashboard/settings/profile", also: "preferences notes what my bots remember forget secrets" },
  { label: "Invites", href: "/dashboard/invites", also: "invitations join" },
  { label: "New organisation", href: "/dashboard/orgs/new", also: "org team create" },
  { label: "People", href: "/dashboard/people", also: "users accounts invite admins" },
  { label: "Chat identities", href: "/dashboard/chat-link", agents: true, also: "slack discord chat" },
  { label: "Connect a machine", href: "/dashboard/agents/connect", agents: true, also: "computer agent up" },
  { label: "Shared threads", href: "/dashboard/agents/shares", agents: true, also: "agents shares" },
  { label: "All of storage", href: "/dashboard/storage/-/all", kind: "bucket", runs: true, also: "buckets size cost growth public keys" },
  { label: "Storage IAM", href: "/dashboard/storage/-/iam", kind: "bucket", also: "users policies" },
  { label: "Storage roles", href: "/dashboard/storage/-/roles", kind: "bucket", also: "iam sts trust" },
  { label: "Storage accounts", href: "/dashboard/storage/-/accounts", kind: "bucket", runs: true },
  { label: "Storage API", href: "/dashboard/storage/-/api", kind: "bucket", also: "keys endpoint s3" },
];

/** What people call a kind besides its name. */
const KIND_WORDS: Partial<Record<ResourceKind, string>> = { postgres: "databases sql", redis: "caches valkey databases", sqlite: "databases sql libsql", mysql: "databases sql", nosql: "databases cassandra scylla", search: "elasticsearch opensearch", stream: "streams kafka topics", bucket: "buckets storage s3 files", queue: "rabbitmq", tasks: "crons jobs", repo: "repositories code git", service: "services apps", ci: "github actions tests builds" };

const holding = (projects: readonly WorkspaceProject[]) => new Map(projects.flatMap((p) => p.resources.map((r) => [resourceKey(r), p] as const)));
/** Every one of a kind, by name, what's down before the rest: ⌘K when that kind is chosen. */
export function kindJumps(kind: ResourceKind, projects: readonly WorkspaceProject[], inventory: ReadonlyMap<string, ResourceView>): Place[] {
  const home = holding(projects);
  const down = (v: ResourceView) => v.state === "failed" || v.state === "missing";
  return [...inventory]
    .filter(([, v]) => v.kind === kind)
    .sort(([, a], [, b]) => Number(down(b)) - Number(down(a)) || a.name.localeCompare(b.name))
    .flatMap(([key, v]) => {
      const project = home.get(key);
      const href = opensPage(kind) ? cardHref(project?.id ?? "", key) : v.href;
      const of = v.parent && inventory.get(resourceKey({ kind, ref: v.parent }))?.name;
      const where = project?.name ?? (of ? `Copy of ${of}` : "Not in a project");
      return href ? [{ id: `resource:${key}`, label: v.name, hint: down(v) ? `${v.stateLabel} · ${where}` : where, href, state: v.state }] : [];
    });
}

/**
 * Every place ⌘K can open and every action, in the order a tie shows them: actions ("new" is New
 * project before New key), pages, projects and their secrets, resources, then the projects' other
 * pages ("shop" shows shop's cards before its logs; "shop logs" names them).
 */
export function jumpTargets(
  projects: WorkspaceProject[],
  inventory: Map<string, ResourceView>,
  kinds: Set<ResourceKind>,
  /** Each project's environments as last seen (lib/known-envs.ts): "shop production". */
  envs: Readonly<Record<string, readonly KnownEnv[]>> = {},
  /** Whether this roll has agents (they come with roll code). */
  agents = true,
  /** Whether who asks runs this roll (lib/runs-roll.ts). */
  runs = false,
): Jump[] {
  const out: Jump[] = ACTIONS.filter((a) => agents || !a.agents).map((a) => ({ id: `action:${a.action}`, label: a.label, hint: "Action", action: a.action }));
  out.push(...PAGES.filter((p) => (!p.kind || kinds.has(p.kind)) && (agents || !p.agents) && (runs || !p.runs)).map((p) => ({ id: `page:${p.href}`, label: p.label, hint: p.hint ?? "Page", href: p.href, also: p.also })));
  // Where a kind has no page with all of them any more, ⌘K is that page.
  const many = new Map<ResourceKind, number>();
  for (const v of inventory.values()) many.set(v.kind, (many.get(v.kind) ?? 0) + 1);
  for (const [kind, n] of many) if (n > 1 && opensPage(kind) && !PAGES.some((p) => p.href === KIND_HOME[kind])) out.push({ id: `kind:${kind}`, label: KIND_LABEL[kind], hint: `All ${n}`, also: KIND_WORDS[kind], kind });
  const home = holding(projects);
  const views: Jump[] = [];
  for (const p of projects) {
    out.push({ id: `project:${p.id}`, label: p.name, hint: "Project", href: `/dashboard/projects/${p.id}` });
    out.push({ id: `secrets:${p.id}`, label: `${p.name} secrets`, hint: "Project · Secrets", href: cardHref(p.id, "secrets") });
    for (const e of envs[p.id] ?? [])
      views.push({ id: `env:${p.id}:${e.slug}`, label: `${p.name} ${e.name}`, hint: "Project · Secrets", href: cardHref(p.id, "secrets", { env: e.slug }), of: p.name });
    const apps = kinds.has("service") && p.resources.some((r) => r.kind === "service");
    for (const v of PROJECT_PAGES.filter((v) => (!v.kind || kinds.has(v.kind)) && (!v.apps || apps)))
      views.push({ id: `project${v.path}:${p.id}`, label: `${p.name} ${v.label.toLowerCase()}`, hint: `Project · ${v.label}`, href: `/dashboard/projects/${p.id}${v.path}`, also: v.also, of: p.name });
  }
  for (const [key, v] of inventory) {
    const project = home.get(key);
    const hint = project ? `${KIND_LABEL[v.kind]} · ${project.name}` : KIND_LABEL[v.kind];
    const page = (asked?: Asked) => cardHref(project?.id ?? "", key, asked);
    const href = opensPage(v.kind) ? page() : v.href;
    // The only one of its kind answers to the kind's words: several have a row that lists them.
    if (href) out.push({ id: `resource:${key}`, label: v.name, hint, href, also: many.get(v.kind) === 1 ? KIND_WORDS[v.kind] : undefined });
    if (project && opensPage(v.kind)) for (const p of placesOf(v.kind, canOf(v.kind, project.role)).slice(1)) views.push({ id: `resource:${key}:${p.id}`, label: `${v.name} ${p.name}`, hint, href: p.href?.(v.ref) ?? page({ place: p.id }), also: p.also, of: `${v.name} ${hint}` });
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
 * "shop secrets", "cache" finds "shop-cache". A name that starts with the query comes first. What's
 * inside a project or a resource comes after the pages, whichever word found them: "keys" leads to
 * Connections however many caches have Keys. What only belongs to something of that name comes last
 * ("cache" isn't shop-cache's metrics).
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
    const part = j.of && tokens.every((t) => wordStart(j.of!, t) !== -1);
    const near = label.startsWith(q) ? 0 : tokens.every((t) => wordStart(j.label, t) !== -1) ? 1 : 2;
    const score = part ? 5 : near && j.of ? near + 2 : near;
    scored.push({ j, score, at });
  });
  return scored
    .sort((a, b) => a.score - b.score || a.at - b.at)
    .slice(0, max)
    .map((s) => s.j);
}
