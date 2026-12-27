/**
 * The products' resources as the project canvas shows them: one shape for every kind, read from
 * each product's own API (the workspace only stores which project a resource is in and where).
 * Costs are each product's own usage report for this month so far; the month's projection is
 * the same rate carried to its end.
 */

import { openHref } from "@/components/resource/address";
import { appLogo } from "./app-logo";
import type { Logo } from "./logos";
import type { Look } from "./look";
import { holdsPassword } from "./new-password";
import { resourceKey } from "./resource-key";
import type { Upstream } from "./mcp-gateway-api";
import { standingOf, upstreamsApi } from "./mcp-upstreams";
import type { ProjectUsage, Service, TrafficEdge } from "./apps-api";
import { deployStatus, hostOf, instanceStateLabel, instanceTone, mainEnvironment, PRODUCTION, servicesApi, sourceLabel } from "./apps-services";
import type { Repo } from "./code-api";
import { codeShell } from "./code-shell";
import { hostLabel, hostName } from "./hosts";
import type { NosqlDb } from "./nosql-api";
import { DIALECT_LABEL, nosqlDatabasesApi } from "./nosql-databases";
import type { RedisDb } from "./redis-api";
import { redisDatabasesApi, redisLook } from "./redis-databases";
import type { MysqlDb } from "./mysql-api";
import type { SearchCluster } from "./search-api";
import { clustersApi, formatCount, searchLook } from "./search-clusters";
import { ApiError, api, callQuiet, formatBytes, maskUri, streams, type Product, type Project as PgProject, type StreamInfo } from "./roll-api";
import { unlessClosed } from "./not-open";
import { qapi, type VHost } from "./queues-api";
import type { ServerlessDb } from "./serverless-api";
import { serverlessApi, type ServerlessKind } from "./serverless-databases";
import type { SqliteDb } from "./sqlite-api";
import type { Bucket } from "./storage-api";
import { tasksServersApi, type TasksServer } from "./tasks-servers";
import { productName } from "./access-approvals";
import { groupDigits } from "./digits";
import { inTime } from "./in-time";
import type { NotMetered, Spend } from "./numbers-api";
import { bucketLook, bucketsApi, keeps } from "./storage-buckets";
import { RESOURCE_KINDS, type PlacedResource, type ResourceKind, type SpendDays } from "./workspace-api";

/** `closed`: there, and only roll's own admins get an answer about it for now. */
export type ResourceState = "online" | "idle" | "starting" | "failed" | "missing" | "off" | "closed";

/** A resource as a canvas card and the inspector show it. */
export interface ResourceView {
  kind: ResourceKind;
  ref: string;
  name: string;
  /** The logo of what runs there, where it isn't its kind's: an app's framework, its image. */
  logo?: Logo;
  /** A branch's parent (its `ref`, of the same kind): a preview's copy, a dev branch. */
  parent?: string;
  /** The project its product says it's in (an app, an MCP server), also while no canvas shows it. */
  project?: string;
  /** The line under the name: an address, an engine. */
  sub: string;
  state: ResourceState;
  stateLabel: string;
  /** How it stands as its page says it, where that's more than `state`: its list says so, or the canvas asked (`components/workspace/looks.ts`). */
  look?: Look;
  /** A small mono note after the state on the card ("$0.00/h" for a service asleep). */
  note?: string;
  /** Small mono figure on the card's right (memory, size, topics). */
  meta: string;
  /** What's in flight, after the state on the card (an import's progress). */
  attached?: string;
  /** The card's figures, at most three: what a glance should answer for this kind. */
  stats: [string, string][];
  /** What a card draws of it: what it holds right now. A branch's `from` is its place in the list of the one it was made from. */
  holds?: { branches: { name: string; from: number | null }[] } | { used: number | null; of: number };
  /** An app: when what's live there was deployed (unix ms), and what it was made from. */
  live?: { at: number; revision?: string };
  /** An app: the repository of roll's it's built from, by its full name. */
  builds?: string;
  /** An app: what it's linked to, as `kind:ref`. */
  uses?: string[];
  /** A serverless database: when it was last used (unix ms), null for never. */
  used?: number | null;
  /** What's stored in it, in bytes, while its product says. */
  bytes?: number | null;
  /** How to reach it, secrets masked. */
  connect?: string;
  /** What Copy puts on the clipboard: `connect` with its secret. */
  copy?: string;
  /** The product's own page for everything else; none where the dashboard can't show it (a tasks
   * tenant other than `default`: its API takes the tenant's own key, never a person's session). */
  href?: string;
  facts: [string, string][];
  /** A service's environments (not previews) with changes their live deployment doesn't run with: a redeploy applies them. */
  toDeploy?: string[];
  /** A service's newest deploy failed: `first` with nothing serving, `live` while an older one keeps serving. */
  deployFailed?: "first" | "live";
  /** An app its project's spend limit stopped: it costs next to nothing until next month. */
  capped?: true;
  /** A repository that's another owner's now: its card stays under the name it had here. */
  moved?: true;
  /** `missing`, and there's no doubt: whoever looks would see it if it were there. `false`: roll can't tell whether what has its name is what was put here. */
  over?: boolean;
}

export const KIND_LABEL: Record<ResourceKind, string> = {
  postgres: "Postgres",
  redis: "Redis",
  sqlite: "SQLite",
  mysql: "MySQL",
  stream: "Stream",
  bucket: "Bucket",
  nosql: "NoSQL",
  search: "Search",
  queue: "Queues",
  tasks: "Tasks",
  repo: "Repository",
  service: "Service",
  mcp_upstream: "MCP server",
};

/** The product whose routes a kind's resources are: `mcp` (the MCP gateway) is on wherever roll's access is. */
export const KIND_PRODUCT: Record<ResourceKind, Product | "mcp"> = {
  postgres: "postgres",
  redis: "redis",
  sqlite: "sqlite",
  mysql: "mysql",
  stream: "streams",
  bucket: "storage",
  nosql: "nosql",
  search: "search",
  queue: "queues",
  tasks: "tasks",
  repo: "code",
  service: "apps",
  mcp_upstream: "mcp",
};

const key = (kind: ResourceKind, ref: string) => `${kind}:${ref}`;
export { resourceKey };

const maskRedis = (url: string) => url.replace(/(rediss?:\/\/[^:]*:)[^@]+@/, "$1••••••••@");

function pg(p: PgProject): ResourceView {
  const main = p.branches.find((b) => b.parent_id === null) ?? p.branches[0];
  const ep = main?.endpoint;
  // Where the superuser doesn't sign in from outside, the branch's own role's (once it has one).
  const uri = p.tenant_superuser === false ? main?.app_connection_uri : main?.connection_uri;
  const state: ResourceState = !ep ? "idle" : ep.state === "running" ? "online" : ep.state === "starting" ? "starting" : "idle";
  // Main first, then as they were made.
  const branches = [...p.branches].sort((a, b) => Number(!!a.parent_id) - Number(!!b.parent_id) || a.created_at - b.created_at);
  return {
    kind: "postgres",
    ref: p.id,
    name: p.name,
    sub: `Postgres ${p.pg_version} · ${p.branches.length} ${p.branches.length === 1 ? "branch" : "branches"}`,
    state,
    stateLabel: state === "online" ? "Running" : state === "starting" ? "Starting" : "Asleep",
    meta: ep ? `${ep.min_cu}–${ep.max_cu} CU` : "",
    stats: [
      ["compute", ep ? `${ep.min_cu}–${ep.max_cu} CU` : "—"],
      ["connections", ep ? String(ep.connections) : "0"],
      ["storage", main ? formatBytes(main.storage_bytes) : "—"],
    ],
    bytes: main?.storage_bytes,
    holds: { branches: branches.map((b) => ({ name: b.name, from: b.parent_id ? Math.max(0, branches.findIndex((o) => o.id === b.parent_id)) : null })) },
    connect: uri ? maskUri(uri) : undefined,
    copy: uri ?? undefined,
    // The page opens the project in its address, as roll MCP's links do.
    href: `/dashboard/databases?project=${encodeURIComponent(p.id)}`,
    facts: [
      ["region", p.region],
      ["compute", ep ? `${ep.min_cu} – ${ep.max_cu} CU` : "—"],
      ["connections", ep ? String(ep.connections) : "0"],
      ["sleeps after", ep ? (ep.suspend_timeout_s ? `${Math.round(ep.suspend_timeout_s / 60)} min idle` : "never") : "—"],
      ["branches", p.branches.map((b) => b.name).join(", ")],
    ],
  };
}

function redis(d: RedisDb): ResourceView {
  const look = redisLook(d);
  return {
    kind: "redis",
    ref: d.id,
    name: d.name,
    parent: d.parent_id ?? undefined,
    sub: `${d.host}:${d.port}`,
    state: look.tone === "bad" ? "failed" : d.status.state === "active" ? "online" : "idle",
    stateLabel: look.says,
    look,
    meta: d.status.used_memory != null ? formatBytes(d.status.used_memory) : `${d.max_memory_mb} MB max`,
    stats: [
      ["memory", d.status.used_memory != null ? formatBytes(d.status.used_memory) : "—"],
      ["keys", d.status.keys != null ? formatCount(d.status.keys) : "—"],
      ["limit", `${d.max_memory_mb} MB`],
    ],
    bytes: d.status.used_memory,
    holds: { used: d.status.used_memory ?? null, of: d.max_memory_mb * 1024 ** 2 },
    connect: maskRedis(d.redis_url),
    copy: d.redis_url,
    href: openHref(`redis:${d.id}`),
    facts: [
      ["region", d.region],
      ["memory", `${d.max_memory_mb} MB max`],
      ["eviction", d.eviction_policy],
      ["keys", d.status.keys != null ? String(d.status.keys) : "—"],
      ["sleeps after", d.idle_timeout_s ? `${Math.round(d.idle_timeout_s / 60)} min idle` : "never"],
    ],
  };
}

/** One of roll sqlite's or roll mysql's. Neither is ever on or off: it's there when somebody asks. */
function serverless(kind: ServerlessKind, d: ServerlessDb, at: string): ResourceView {
  return {
    kind,
    ref: d.id,
    name: d.name,
    parent: d.parent_id ?? undefined,
    sub: at,
    state: "online",
    stateLabel: "Ready",
    meta: formatBytes(d.size_bytes),
    stats: [["size", formatBytes(d.size_bytes)]],
    used: d.last_used_ms,
    bytes: d.size_bytes,
    connect: at,
    href: openHref(`${kind}:${d.id}`),
    facts: [
      ["region", d.region],
      ["size", formatBytes(d.size_bytes)],
      ["goes back", d.history_days === 1 ? "1 day" : `${d.history_days} days`],
    ],
  };
}
const sqlite = (d: SqliteDb) => serverless("sqlite", d, d.url);
const mysql = (d: MysqlDb) => serverless("mysql", d, `${d.connection.host}:${d.connection.port}`);

function stream(s: StreamInfo): ResourceView {
  return {
    kind: "stream",
    ref: s.id,
    name: s.name,
    sub: s.bootstrap,
    state: "online",
    stateLabel: "Ready",
    meta: `${s.topics} ${s.topics === 1 ? "topic" : "topics"}`,
    stats: [
      ["topics", String(s.topics)],
      ["partitions", String(s.partitions)],
      ["in", formatBytes(s.throughput.total_in_bytes)],
    ],
    connect: s.bootstrap,
    href: openHref(`stream:${s.id}`),
    facts: [
      ["region", s.region],
      ["topics", String(s.topics)],
      ["partitions", String(s.partitions)],
      ["in", formatBytes(s.throughput.total_in_bytes)],
      ["out", formatBytes(s.throughput.total_out_bytes)],
    ],
  };
}

function bucket(b: Bucket): ResourceView {
  return {
    kind: "bucket",
    ref: b.name,
    name: b.name,
    parent: b.parent?.name,
    sub: b.endpoint,
    state: "online",
    stateLabel: bucketLook(b).says,
    look: bucketLook(b),
    meta: formatBytes(keeps(b)),
    bytes: keeps(b),
    stats: [
      ["objects", formatCount(b.objects)],
      ["size", formatBytes(keeps(b))],
      ["trash", `${b.recover_days} d`],
    ],
    connect: b.endpoint,
    href: openHref(`bucket:${b.name}`),
    facts: [
      ["region", b.region],
      ["objects", groupDigits(b.objects)],
      ["size", formatBytes(keeps(b))],
      // S3 reports a bucket that never had versioning as no status at all: that's "off", not "null".
      ["versioning", b.versioning ? String(b.versioning).toLowerCase() : "off"],
      ["trash", `${b.recover_days} days`],
    ],
  };
}

function nosql(d: NosqlDb): ResourceView {
  const running = d.state === "running";
  return {
    kind: "nosql",
    ref: d.id,
    name: d.name,
    parent: d.parent_id ?? undefined,
    sub: `${DIALECT_LABEL[d.dialect]} · ${d.endpoints.cql}`,
    state: running ? "online" : d.state === "closed" ? "failed" : "idle",
    stateLabel: running ? "Running" : d.state === "closed" ? "Closed" : "Asleep",
    meta: formatBytes(d.storage_bytes),
    bytes: d.storage_bytes,
    stats: [
      ["storage", formatBytes(d.storage_bytes)],
      ["connections", String(d.connections)],
      ["datacenter", d.datacenter],
    ],
    connect: d.endpoints.cql,
    href: openHref(`nosql:${d.id}`),
    facts: [
      ["engine", DIALECT_LABEL[d.dialect]],
      ["datacenter", d.datacenter],
      ["connections", String(d.connections)],
      ["sleeps after", d.idle_timeout ? `${Math.round(d.idle_timeout / 60)} min idle` : "never"],
    ],
  };
}

function search(c: SearchCluster): ResourceView {
  const look = searchLook(c);
  const engine = c.flavor === "opensearch" ? "OpenSearch" : "Elasticsearch";
  return {
    kind: "search",
    ref: c.id,
    name: c.name,
    parent: c.parent_id ?? undefined,
    sub: `${engine} · ${c.host}:${c.port}`,
    state: look.tone === "bad" ? "failed" : c.status.state === "loaded" ? "online" : "idle",
    stateLabel: look.says,
    look,
    meta: formatBytes(c.stored_bytes),
    bytes: c.stored_bytes,
    stats: [
      ["indices", String(c.indices)],
      ["documents", formatCount(c.docs)],
      ["stored", formatBytes(c.stored_bytes)],
    ],
    connect: c.url,
    href: openHref(`search:${c.id}`),
    facts: [
      ["engine", engine],
      ["user", c.username],
      ["indices", String(c.indices)],
      ["documents", formatCount(c.docs)],
      ["sleeps after", c.idle_timeout_s ? `${Math.round(c.idle_timeout_s / 60)} min idle` : "never"],
    ],
  };
}

export function repo(r: Repo): ResourceView {
  const importing = r.import?.state === "importing";
  // An import that stopped: said on the card, with what went wrong (its page has the rest).
  const failed = r.import?.state === "error";
  const changes = `${r.stats.open_changes} open ${r.stats.open_changes === 1 ? "pull request" : "pull requests"}`;
  return {
    kind: "repo",
    ref: r.full_name,
    name: r.name,
    sub: r.full_name,
    state: importing ? "starting" : failed ? "failed" : "online",
    stateLabel: importing ? "Importing" : failed ? "Import failed" : r.default_branch,
    meta: r.source === "native" ? r.visibility : r.remote ? hostLabel(r.remote) : hostName(r.source),
    // An import's progress, while it runs (open changes are one of the card's figures).
    attached: importing ? `${formatCount(r.import!.commits)}${r.import!.total ? ` of ${formatCount(r.import!.total)}` : ""} commits` : failed ? (r.import!.error ?? undefined) : undefined,
    stats: [
      ["branch", r.default_branch],
      ["pull requests", String(r.stats.open_changes)],
      ["issues", String(r.stats.open_work)],
    ],
    connect: r.clone_url,
    copy: `git clone ${r.clone_url}`,
    href: `/${r.full_name}`,
    facts: [
      ["default branch", r.default_branch],
      ["source", r.source === "native" ? "roll" : `${r.remote ? hostLabel(r.remote) : hostName(r.source)}, mirrored`],
      ["visibility", r.visibility],
      ["pull requests", changes],
      ["issues", `${r.stats.open_work} open`],
    ],
  };
}

function vhost(v: VHost): ResourceView {
  const asleep = v.state === "sleeping" || v.sleeping;
  return {
    kind: "queue",
    ref: v.ref ?? v.name,
    // RabbitMQ's default vhost is named "/": alone, on a card or in a list, that reads as nothing.
    name: v.name === "/" ? "/ (default vhost)" : v.name,
    sub: maskUri(v.amqp_url),
    state: asleep ? "idle" : "online",
    stateLabel: asleep ? "Asleep" : "Running",
    meta: formatBytes(v.stored_bytes),
    bytes: v.stored_bytes,
    stats: [
      ["queues", String(v.queues)],
      ["messages", formatCount(v.messages_ready + v.messages_unacked)],
      ["connections", String(v.connections)],
    ],
    connect: maskUri(v.amqp_url),
    href: openHref(`queue:${v.name}`),
    facts: [
      ["queues", String(v.queues)],
      ["messages", String(v.messages_ready + v.messages_unacked)],
      ["connections", String(v.connections)],
    ],
  };
}

/** A roll apps service: its main environment's state, URL and latest deploy. */
export function service(s: Service): ResourceView {
  const env = mainEnvironment(s);
  const st = env?.state ?? "none";
  const latest = env?.latest ? deployStatus(env.latest.status) : null;
  const pending = latest?.tone === "busy";
  // A first deploy that failed: nothing serves, and why is in its deploy log. One that failed while
  // an older deployment keeps serving is said too (Railway's card), never read as all well.
  const failed = !pending && (latest?.tone === "error" || (env?.attention ?? []).includes("deploy_failed"));
  const failedFirst = failed && !env?.active;
  const failedLive = failed && !!env?.active;
  // What wants its owner's eye, over the instances' state: crashing reads failed even between
  // restarts, a capped project paused, maintenance said. Nothing runs while its files are restored.
  const attention = env?.attention ?? [];
  const flagged = attention.includes("restoring") ? ({ state: "starting", label: "Restoring" } as const) : attention.includes("crash_loop") ? ({ state: "failed", label: "Crashing" } as const) : attention.includes("capped") ? ({ state: "idle", label: "Paused (spend limit)" } as const) : attention.includes("paused") ? ({ state: "idle", label: "Paused" } as const) : attention.includes("maintenance") ? ({ state: "idle", label: "In maintenance" } as const) : null;
  const instances = s.run.min_instances === s.run.max_instances ? `${s.run.min_instances}` : `${s.run.min_instances}–${s.run.max_instances}`;
  return {
    kind: "service",
    ref: s.id,
    name: s.name,
    logo: appLogo(s),
    project: s.project,
    ...(s.source.kind === "repo" && { builds: s.source.repo }),
    uses: (s.links ?? []).map((l) => `${l.kind}:${l.ref}`),
    sub: hostOf(env?.url) || sourceLabel(s.source),
    // A deploy on its way is busy whatever the instances are doing.
    state: pending ? "starting" : failedFirst ? "failed" : (flagged?.state ?? instanceTone(st)),
    stateLabel: pending ? `${latest.label}…` : failedFirst ? "Deploy failed" : `${flagged?.label ?? instanceStateLabel(st, s.run.type === "cron" && env)}${failedLive ? " · last deploy failed" : ""}`,
    ...(failedFirst ? { deployFailed: "first" as const } : failedLive ? { deployFailed: "live" as const } : {}),
    ...(attention.includes("capped") && { capped: true as const }),
    // Asleep or frozen meters nothing: say so where the state is.
    note: !pending && (st === "stopped" || st === "suspended") ? "$0.00/h" : undefined,
    // "Active" beside "Running" says nothing more.
    meta: latest && !pending && env?.latest?.status !== "active" ? latest.label : "",
    stats: [
      ["instances", instances],
      ["CPU", `${s.run.cpu} vCPU`],
      ["memory", s.run.memory_mb % 1024 ? `${s.run.memory_mb} MB` : `${s.run.memory_mb / 1024} GB`],
    ],
    ...(env?.active ? { live: { at: env.active.created_at, ...(env.active.revision ? { revision: env.active.revision } : {}) } } : {}),
    connect: env?.url ?? undefined,
    href: openHref(`service:${s.id}`),
    toDeploy: s.environments.filter((e) => e.needs_deploy && e.active && !e.ephemeral).map((e) => e.name),
    facts: [
      ["source", sourceLabel(s.source)],
      ["type", s.run.type],
      ["environments", s.environments.map((e) => e.name).join(", ") || "—"],
    ],
  };
}

/** An upstream MCP server roll's gateway fronts, at home in a project: whose credential its calls carry and what's pinned. */
export function mcpUpstream(u: Upstream): ResourceView {
  const is = standingOf(u);
  const auth = u.auth === "oauth" ? "each person's sign-in" : "the project's credential";
  return {
    kind: "mcp_upstream",
    ref: u.id,
    name: u.name,
    project: u.project ?? undefined,
    sub: u.origin.replace(/^https?:\/\//, ""),
    state: { good: "online", quiet: "idle", bad: "failed" }[is.tone] as ResourceState,
    stateLabel: is.says,
    meta: `${u.tools.length} ${u.tools.length === 1 ? "tool" : "tools"}`,
    stats: [
      ["tools", String(u.tools.length)],
      ["calls carry", u.auth === "oauth" ? "each sign-in" : "project key"],
    ],
    href: openHref(`mcp_upstream:${u.id}`),
    facts: [
      ["origin", u.origin],
      ["calls carry", auth],
      ["tools", String(u.tools.length)],
    ],
  };
}

export function tasksServer({ id, name, path, parent }: TasksServer): ResourceView {
  return {
    kind: "tasks",
    ref: id,
    name,
    parent,
    sub: path,
    state: "online",
    stateLabel: "Ready",
    meta: "",
    stats: [],
    href: openHref(`tasks:${id}`),
    facts: [["api", path]],
  };
}

/** A placed resource its product no longer has (deleted elsewhere), or one that can't be seen from
 *  here: its list was refused, didn't answer, or its product is off. Those are never shown as
 *  deleted, so nobody tidies away a card everyone else still uses. A list has what its reader may
 *  see: only roll's admins, and who's in the project it's at home in, know from it that it's gone.
 *  Who may see a repository is said in the repository itself. */
export function missing(p: { kind: ResourceKind; ref: string; home?: PlacedResource["home"] }, { refused, unread, off, coming }: { [k in "refused" | "unread" | "off" | "coming"]?: ReadonlySet<ResourceKind> }, last?: string, admin?: boolean): ResourceView {
  // Most products call theirs by an id, and nobody knows one by that.
  const name = last ?? ((p.kind === "queue" ? /^vh_[0-9a-f]{20}$/ : p.kind === "nosql" ? /^n[0-9a-z]{11}$/ : p.kind === "sqlite" || p.kind === "mysql" ? /^(sq|my)-[0-9a-z]{12}$/ : p.kind === "tasks" ? /^(default$|[a-z]{2,5}_)/ : /^[a-z]{2,5}_/).test(p.ref) && !["bucket", "repo"].includes(p.kind) ? KIND_LABEL[p.kind] : (p.ref.split("/").pop() ?? p.ref));
  if (off?.has(p.kind)) return { kind: p.kind, ref: p.ref, name, sub: `This roll doesn't run ${productName(KIND_PRODUCT[p.kind])}`, state: "off", stateLabel: "Switched off", meta: "", stats: [], facts: [] };
  // Its product hasn't answered yet, so it says nothing. The line under its name keeps its place.
  if (coming?.has(p.kind)) return { kind: p.kind, ref: p.ref, name, sub: "\u00a0", state: "idle", stateLabel: "", meta: "", stats: [], facts: [] };
  if (refused?.has(p.kind) || unread?.has(p.kind)) {
    const admins = refused?.has(p.kind);
    return {
      kind: p.kind,
      ref: p.ref,
      name,
      sub: admins ? "for roll's admins for now" : "didn't answer just now",
      state: admins ? "closed" : "idle",
      stateLabel: admins ? "Admins only" : "Not read",
      meta: "",
      stats: [],
      facts: [],
    };
  }
  const over = p.kind !== "repo" && (admin || p.home === "here");
  return {
    kind: p.kind,
    ref: p.ref,
    name,
    sub: over ? "Not found any more" : "",
    state: "missing",
    stateLabel: over ? "Missing" : "Can't be opened",
    ...(over && { over }),
    meta: "",
    stats: [],
    href: "/dashboard",
    facts: [],
  };
}

export interface Inventory {
  /** Every resource, keyed by `kind:ref`. */
  views: Map<string, ResourceView>;
  /** The kinds whose product this rolld runs and this person may use. */
  kinds: Set<ResourceKind>;
  /** The kinds whose list this person was refused (403): their cards aren't missing. */
  refused?: Set<ResourceKind>;
  /** The kinds whose list failed otherwise (a 500, a timeout): not known, so not missing either. */
  unread?: Set<ResourceKind>;
  /** The kinds whose product is off here (`/v1/info` doesn't name it, or its list is a 404): nothing of theirs is missing. */
  off?: Set<ResourceKind>;
  /** The kinds whose list isn't here yet (they're in `unread` too), while there's anything to wait for. */
  coming?: Set<ResourceKind>;
}

/** One kind's resources, from its product's own list. One that isn't open to this person is asked once, and one that doesn't answer is given up. */
const listOf = (k: ResourceKind) => unlessClosed(KIND_PRODUCT[k], () => inTime(() => readList(k)));
function readList(k: ResourceKind): Promise<ResourceView[]> {
  switch (k) {
    case "postgres":
      return api.projects().then((l) => l.map(pg));
    case "redis":
      return redisDatabasesApi.list().then((l) => l.map(redis));
    case "sqlite":
      return serverlessApi.list("sqlite").then((l) => l.map(sqlite));
    case "mysql":
      return serverlessApi.list("mysql").then((l) => l.map(mysql));
    case "stream":
      return streams.list().then((l) => l.map(stream));
    case "bucket":
      return bucketsApi.buckets().then((l) => l.map(bucket));
    case "nosql":
      return nosqlDatabasesApi.list().then((l) => l.map(nosql));
    case "search":
      return clustersApi.list().then((l) => l.map(search));
    case "queue":
      return qapi.vhosts().then((l) => l.map(vhost));
    case "tasks":
      return tasksServersApi.list().then((l) => l.map(tasksServer));
    case "repo":
      return codeShell.repos().then((l) => l.map(repo));
    case "service":
      return servicesApi.services().then((l) => l.map(service));
    case "mcp_upstream":
      // Only a project's upstreams are its resources: the deployment's stay the operator's registry.
      return upstreamsApi.upstreams().then((l) => l.filter((u) => u.project).map(mcpUpstream));
  }
}

/** Some kinds' resources read again (the live feed named one this tab hasn't seen, or one whose
 * state flipped): `views` only of the kinds that were read. */
export async function loadKinds(kinds: Iterable<ResourceKind>): Promise<{ read: Set<ResourceKind>; views: ResourceView[] }> {
  const read = new Set<ResourceKind>();
  const lists = await Promise.all(
    [...new Set(kinds)].map((k) =>
      listOf(k).then(
        (l) => (read.add(k), l),
        () => [],
      ),
    ),
  );
  return { read, views: lists.flat() };
}

/**
 * A placed resource's card while its product is still making it, or after it gave up
 * (docs/workspace.md, "Provisioning"): "Creating" (the canvas's busy sweep) or "Failed" with why,
 * over what the product says, unless the product says it's running. A product that doesn't list it
 * yet gets a card from the placement.
 */
export function withProvisioning(view: ResourceView | undefined, r: PlacedResource): ResourceView | undefined {
  // Whatever has its old name now isn't what was put here.
  if (r.moved_at) return { kind: r.kind, ref: r.ref, name: r.ref.split("/").pop() ?? r.ref, sub: r.ref, state: "missing", stateLabel: "Moved to another owner", look: { says: "Moved to another owner", short: "Moved away", tone: "quiet" }, meta: "", stats: [], facts: [], moved: true, over: true };
  if (r.deleted) return { kind: r.kind, ref: r.ref, name: r.ref, sub: r.ref, state: "missing", stateLabel: "Deleted", look: { says: "Deleted", short: "Deleted", tone: "quiet" }, meta: "", stats: [], facts: [], over: true };
  const p = r.provisioning;
  if (!p) return view;
  // Its product's own word wins over a `creating` that may be stale (a tell lost to a crash, until
  // the workspace's sweep asks): running is ready, its own failure says more.
  if (view && p.state === "creating" && (view.state === "online" || view.state === "failed")) return view;
  const base: ResourceView = view ?? { kind: r.kind, ref: r.ref, name: r.ref.split("/").pop() ?? r.ref, sub: KIND_LABEL[r.kind], state: "starting", stateLabel: "", meta: "", stats: [], facts: [] };
  return p.state === "creating" ? { ...base, state: "starting", stateLabel: "Creating" } : { ...base, state: "failed", stateLabel: "Failed", attached: p.error ?? base.attached };
}

/** The kinds whose product this rolld doesn't run. None while it doesn't say. */
const kindsOff = () =>
  inTime(() => api.info()).then(
    (i) => {
      const on = new Set<string>(i.products).add("mcp");
      return new Set(RESOURCE_KINDS.filter((k) => !on.has(KIND_PRODUCT[k])));
    },
    () => new Set<ResourceKind>(),
  );

/** Every resource of every product this rolld runs. Off products are skipped. `tell` hears before the first list and with each one: what it's given says what's here by then. */
export async function loadInventory(tell?: (soFar: () => Inventory) => void): Promise<Inventory> {
  const off = new Set(await kindsOff());
  const on = (k: ResourceKind) => !off.has(k);
  // An MCP server is registered with its own form (the Add list's, for a project's admins), never
  // staged on a canvas: it counts as a kind only where a project has one.
  const kinds = new Set(RESOURCE_KINDS.filter((k) => on(k) && k !== "mcp_upstream"));
  const refused = new Set<ResourceKind>();
  const unread = new Set<ResourceKind>();
  // A product answers a signed-in person who isn't an admin 403 (`operator_only`; roll apps, the
  // data products): none for them, not none at all. A 404 is a product that's off. Any other
  // failure is not knowing.
  const failed = (k: ResourceKind) => (e: unknown) => {
    const status = (e as { status?: unknown } | null)?.status;
    (status === 403 ? refused : status === 404 ? off : unread).add(k);
    return [];
  };
  // Asked beside the lists.
  const previews = on("repo") && callQuiet<{ id: string; resources?: { kind: string; parent: string; ref: string | null }[] }[]>("/v1/previews").catch(() => null);
  const lists = new Map<ResourceKind, ResourceView[]>();
  const all = () => RESOURCE_KINDS.flatMap((k) => lists.get(k) ?? []);
  const soFar = (): Inventory => {
    const coming = new Set(RESOURCE_KINDS.filter((k) => !lists.has(k)));
    return {
      views: new Map(all().map((v) => [resourceKey(v), v])),
      // What this person may make: a kind they're refused, or that's off, isn't offered (Add, the canvas's bar, a new project).
      kinds: new Set([...kinds].filter((k) => !refused.has(k) && !off.has(k))),
      refused: new Set(refused),
      unread: new Set([...unread, ...coming]),
      off: new Set(off),
      coming,
    };
  };
  tell?.(soFar);
  await Promise.all(
    RESOURCE_KINDS.map(async (k) => {
      lists.set(k, on(k) ? await listOf(k).catch(failed(k)) : []);
      tell?.(soFar);
    }),
  );
  // Previews' own copies of a project's resources, of every kind: a preview lists its copies with
  // their parents, and an earlier push's copy carries the preview's name (`pv-<id>-<revision>`).
  // Only the previews the caller reads; a list refused or off says nothing.
  const copies = await previews;
  if (copies) copiesOf(all(), copies);
  return { ...soFar(), coming: undefined };
}

/** Sets `parent` on the views that are a preview's copies, from the previews list (see `loadInventory`). */
export function copiesOf(views: ResourceView[], previews: { id: string; resources?: { kind: string; parent: string; ref: string | null }[] }[]) {
  const listed = new Map<string, string>();
  const byPreview = new Map<string, Map<string, string>>();
  for (const p of previews)
    for (const r of p.resources ?? []) {
      if (r.ref) listed.set(`${r.kind}:${r.ref}`, r.parent);
      const kinds = byPreview.get(p.id.replace(/^pv_/, "")) ?? new Map<string, string>();
      kinds.set(r.kind, r.parent);
      byPreview.set(p.id.replace(/^pv_/, ""), kinds);
    }
  for (const v of views) {
    if (v.parent) continue;
    const named = v.name.match(/^pv-([a-z2-7]+)(?:-[0-9a-f]+)?$/);
    v.parent = listed.get(`${v.kind}:${v.ref}`) ?? (named ? byPreview.get(named[1])?.get(v.kind) : undefined);
  }
}

/** A product's resources as rules name them (their ids), with their names: the token builder's picker. */
export function resourcesByProduct(inv: Inventory): Record<string, { id: string; name: string }[]> {
  const out: Record<string, { id: string; name: string }[]> = {};
  for (const v of inv.views.values()) {
    const product = KIND_PRODUCT[v.kind];
    (out[product] ??= []).push({ id: v.ref, name: v.name });
  }
  for (const list of Object.values(out)) list.sort((a, b) => a.name.localeCompare(b.name));
  return out;
}

/** What a new project can start with, in Add's order; `service` is the person's own code, which Add asks for. */
export const CREATABLE: ResourceKind[] = ["service", "postgres", "redis", "sqlite", "mysql", "bucket", "queue", "stream", "search", "nosql", "tasks"];

export const KIND_BLURB: Record<ResourceKind, string> = {
  postgres: "A database you can branch",
  redis: "Cache, queues, pub/sub",
  sqlite: "Small databases, as many as you like",
  mysql: "Any MySQL client connects",
  nosql: "ScyllaDB / Cassandra",
  search: "Elasticsearch-compatible",
  stream: "Kafka-compatible topics",
  bucket: "S3-compatible storage",
  queue: "RabbitMQ-compatible, run by roll",
  tasks: "Messages, schedules, workflows",
  repo: "From GitHub, or new on roll",
  service: "Your code, on a URL",
  mcp_upstream: "An MCP server roll fronts",
};

/** What a new resource of `kind` would be called in `project` (unique among `taken`). */
export function suggestName(kind: ResourceKind, project: string, taken: Set<string>) {
  const base = `${project}-${{ postgres: "db", redis: "cache", sqlite: "sqlite", mysql: "mysql", nosql: "nosql", search: "search", stream: "events", bucket: "files", queue: "jobs", tasks: "tasks", repo: "repo", service: "web", mcp_upstream: "mcp" }[kind]}`;
  return taken.has(base) ? nextName(base, taken) : base;
}
/** The next one like it that's free: `shop-cache-3` after `shop-cache-2`. */
export function nextName(name: string, taken: ReadonlySet<string>) {
  const base = name.replace(/-\d+$/, "").slice(0, 29);
  for (let i = 2; ; i++) if (!taken.has(`${base}-${i}`)) return `${base}-${i}`;
}

/** What a new one is asked to be, beside its name. What's left out is roll's own choice. `backups`: false leaves out a search cluster's daily copy. */
export type Like = { backups?: false; pg_version?: number; dialect?: NosqlDb["dialect"]; datacenter?: string; rack?: string; cluster_name?: string; queue_type?: string };

/** What a create answers when the thing was made and couldn't be put in its project: why, in a sentence. */
export const outsideWhy = (answer: object) => (answer as { workspace_error?: string }).workspace_error?.replace(/^(created|restored), but not put in the workspace project: /, "");

/** Creates the resource in its product: its ref, and why it isn't in the project where rolld says so. `projectId`: the
 * project it's made in, which every product is told: a member's role there decides, and its people get in. */
export async function createResource(kind: ResourceKind, name: string, projectId?: string, { pg_version, queue_type, backups, ...nosql }: Like = {}): Promise<{ ref: string; outside?: string }> {
  const is = (ref: string, answer: object) => ({ ref, outside: outsideWhy(answer) });
  const id = <T extends { id: string }>(made: T) => is(made.id, made);
  switch (kind) {
    case "postgres":
      return id(await api.createProject(name, pg_version, projectId));
    case "redis":
      return id(await redisDatabasesApi.create(name, {}, projectId));
    case "sqlite":
    case "mysql":
      return id(await serverlessApi.create(kind, name, projectId));
    case "stream":
      return id(await streams.create(name, projectId));
    case "bucket": {
      const made = await bucketsApi.createBucket(name, {}, projectId);
      return is(made.name, made);
    }
    case "nosql":
      return id(await nosqlDatabasesApi.create({ name, ...nosql }, projectId));
    case "search": {
      const hold = holdsPassword();
      const made = await clustersApi.create(name, backups === false ? { backups } : {}, projectId);
      hold(made.id, made.password);
      return id(made);
    }
    case "queue": {
      const made = await qapi.createVhost({ name, default_queue_type: queue_type }, projectId);
      return is(made.ref ?? made.name, made);
    }
    case "tasks":
      return id(await tasksServersApi.create(name, projectId));
    case "repo":
      throw new Error("A repository is added with its own sheet: Add, then Repository.");
    case "service":
      throw new Error("A service needs a source: make it with New service.");
    case "mcp_upstream":
      throw new Error("An MCP server is registered with its own form: Add, then MCP server.");
  }
}

// ── this month's spend ──

/** Dollars as a bill shows them: cents, and whole dollars from $1,000. Less than a cent is still something. */
export const usd = (n: number) => (n > 0 && n < 0.005 ? "less than $0.01" : n >= 1000 ? `$${groupDigits(Math.round(n))}` : `$${n.toFixed(2)}`);

export interface Month {
  /** Days of the month so far, today included. */
  elapsed: number;
  days: number;
  label: string;
  end: string;
}

// The month is asked for on every render of the sidebar, Home and the canvas: one answer a day, and
// its name from a list (it was `toLocaleString` with options: a date formatter built every call,
// and the first one loads the locale's data, about 30 ms of every page's start).
const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
let lastMonth: { day: number; month: Month } | null = null;

/** The month everything is billed by: UTC's, wherever somebody looks from. */
export function monthOf(now: Date): Month {
  const day = Math.floor(now.getTime() / 86_400_000);
  if (lastMonth?.day === day) return lastMonth.month;
  const days = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth() + 1, 0)).getUTCDate();
  const label = MONTHS[now.getUTCMonth()];
  const month = { elapsed: now.getUTCDate(), days, label, end: `${label.slice(0, 3)} ${days}` };
  lastMonth = { day, month };
  return month;
}

/** The month's total at the rate so far. */
export const projectMonth = (spent: number, m: Month) => (m.elapsed ? (spent / m.elapsed) * m.days : spent);
/** What the month comes to by its end. `said` is the server's own word, which is null until it has a full day to go by. Without one it's the rate so far, and the month's first day is too short for that. */
export const monthEnds = (spent: number, m: Month, said?: number | null) => (said !== undefined ? said : m.elapsed > 1 ? projectMonth(spent, m) : null);

/** Whether a kind has a bill of its own (the rest are counted in what they use). */
export const metered = (kind: ResourceKind) => kind !== "queue" && kind !== "tasks" && kind !== "repo" && kind !== "mcp_upstream";

/**
 * The kinds whose month is asked for one by one (`spentThisMonth`): all of them on a server without the one answer (`days`),
 * and with it those it's without for now (`unread`) whose own page says this month's, so the card goes on saying the same.
 */
export const askedAlone = (days: SpendDays | null) => (kind: ResourceKind) => !days || (["postgres", "bucket", "service"].includes(kind) && days.unread.includes(KIND_PRODUCT[kind]));

// A project's month is one read for all its services (each placed service asked for it).
const projectMonths = new Map<string, { at: number; usage: Promise<ProjectUsage> }>();
function usageOfProject(project: string) {
  const had = projectMonths.get(project);
  if (had && Date.now() - had.at < 60_000) return had.usage;
  const usage = servicesApi.projectUsage(project);
  projectMonths.set(project, { at: Date.now(), usage });
  usage.catch(() => projectMonths.delete(project));
  return usage;
}

/** This month so far in USD. `ends` is the server's own word on the month's end (`monthEnds`), from the products that have one. */
export interface Spent {
  usd: number;
  ends?: number | null;
}

/**
 * What a thing's own page says it cost this month (docs/numbers.md, "Spend"), so its card says the same. A server without that
 * answer has it in its `usage`, asked for at the same time where that's likely (`older`).
 */
async function billed(of: string, usage: () => Promise<number>, older?: boolean): Promise<Spent> {
  const used = older ? usage() : undefined;
  used?.catch(() => {});
  const spend = await callQuiet<Spend<string> | NotMetered>(`${of}/spend`).catch((e: unknown) => {
    // Without the route a signed-in person hears 403, only an admin 404.
    if (!(e instanceof ApiError && [403, 404].includes(e.status))) throw e;
  });
  if (!spend) return { usd: await (used ?? usage()) };
  return spend.metered ? { usd: spend.total_usd, ends: spend.projected_usd } : { usd: 0, ends: 0 };
}

/** This month's spend so far on one resource (0 for kinds without a bill). A service's is
 *  every environment's and its previews' (what its bill counts), read from its project's month;
 *  without the project, its production's. `older`: the server has no answer for everything at once. */
export async function spentThisMonth(kind: ResourceKind, ref: string, m: Month, project?: string, older?: boolean): Promise<Spent> {
  const days = m.elapsed;
  switch (kind) {
    case "postgres":
      return billed(`/v1/projects/${encodeURIComponent(ref)}`, async () => (await api.usage(ref, days)).total_usd, older);
    case "redis":
      return { usd: (await redisDatabasesApi.usage(ref, days)).cost.total_usd };
    case "sqlite":
    case "mysql":
      // (Nothing is charged for them while they have no prices.)
      return { usd: (await serverlessApi.usage(kind, ref, days)).cost?.total_usd ?? 0 };
    case "nosql":
      return { usd: (await nosqlDatabasesApi.usage(ref, days)).cost.total_usd };
    case "search":
      return { usd: (await clustersApi.usage(ref, days)).month_usd };
    case "bucket":
      return billed(`/v1/storage/buckets/${encodeURIComponent(ref)}`, async () => (await bucketsApi.usage(ref, days)).cost.total_usd, older);
    case "stream": {
      // Streams estimate a month from recent traffic; the part of it this month has used.
      const u = await streams.usage(ref, days * 24);
      return { usd: (u.estimate.monthly_usd.total * m.elapsed) / m.days };
    }
    case "queue":
    case "tasks":
    case "repo":
    case "mcp_upstream":
      return { usd: 0 };
    case "service":
      if (project) return { usd: (await usageOfProject(project)).rows.filter((r) => r.service === ref).reduce((sum, r) => sum + r.usd, 0) };
      return { usd: (await servicesApi.usage(ref, PRODUCTION, days)).total_usd };
  }
}

// ── canvas geometry ──

/** A card on the canvas: wide enough for an address and three figures. The grid a new card lands on is
 *  looser than the one before it (208 × 96 at a 264 × 140 pitch), so cards placed then still clear each other. */
export const CARD_W = 248;
export const CARD_H = 124;
export const GAP_X = 56;
const GAP_Y = 48;

type Spot = { x: number; y: number };

const clearOf = (taken: Spot[], x: number, y: number) => taken.every((t) => Math.abs(t.x - x) >= CARD_W + 16 || Math.abs(t.y - y) >= CARD_H + 16);

/** A free spot for a new card: the first cell of a grid, row by row, no card overlaps. */
export function freeSpot(taken: Spot[], cols = 3): Spot {
  for (let row = 0; row < 50; row++)
    for (let col = 0; col < cols; col++) {
      const x = 48 + col * (CARD_W + GAP_X);
      const y = 48 + row * (CARD_H + GAP_Y);
      if (clearOf(taken, x, y)) return { x, y };
    }
  return { x: 48, y: 48 };
}

/** Where a card asked for at `at` (a right-click, a double-click) goes: there, its corner under the
 *  pointer, or the nearest clear spot below when a card is in the way. */
export function spotAt(taken: Spot[], at: Spot): Spot {
  const x = Math.round(at.x);
  let y = Math.round(at.y);
  for (let i = 0; i < 50 && !clearOf(taken, x, y); i++) y += CARD_H + GAP_Y;
  return { x, y };
}

/**
 * A clear spot among the cards that are there, so one more doesn't make the canvas larger and everything
 * on it smaller: in one of their columns, over or under a card, the rightmost first. None where they
 * leave no such gap.
 */
export function spotWithin(taken: readonly Spot[]): Spot | undefined {
  const step = CARD_H + GAP_Y / 2;
  const [top, bottom] = [Math.min(...taken.map((t) => t.y)), Math.max(...taken.map((t) => t.y))];
  return taken
    .flatMap((t) => [{ x: t.x, y: t.y + step }, { x: t.x, y: t.y - step }])
    .filter((s) => s.y >= top && s.y <= bottom && taken.every((t) => Math.abs(t.x - s.x) >= CARD_W + GAP_X / 2 || Math.abs(t.y - s.y) >= step))
    .sort((a, b) => b.x - a.x || b.y - a.y)[0];
}

/**
 * Where each card is drawn: where it's kept, unless that covers a card before it (`spots` in the
 * order they were added), then the next free cell of the grid. A resource added through the API,
 * the CLI or an agent has no spot of its own (0, 0), and ten of them were one card on the canvas.
 * Cards that share a spot exactly all go to the grid, the first too, so they line up. The canvas keeps
 * them there a moment later (project-page.tsx). `fixed` stand where they are whatever comes.
 */
export function untangle(spots: readonly Spot[], fixed: readonly Spot[] = []): Spot[] {
  const key = (s: Spot) => `${s.x},${s.y}`;
  const uses = new Map<string, number>();
  for (const s of spots) uses.set(key(s), (uses.get(key(s)) ?? 0) + 1);
  const covers = (a: Spot, b: Spot) => Math.abs(a.x - b.x) < CARD_W && Math.abs(a.y - b.y) < CARD_H;
  // First the cards that keep their spot: placed by someone (no other card on exactly that spot,
  // which nothing chooses) and clear of every kept card before them.
  const drawn: (Spot | undefined)[] = [];
  const kept = [...fixed];
  spots.forEach((s, i) => {
    if (uses.get(key(s)) === 1 && !kept.some((k) => covers(k, s))) kept.push((drawn[i] = { x: s.x, y: s.y }));
  });
  // Then the rest, in order, each in the next free cell of the grid.
  spots.forEach((_, i) => {
    if (!drawn[i]) kept.push((drawn[i] = freeSpot(kept)));
  });
  return drawn as Spot[];
}

/**
 * Where a card asked for with no spot of its own (the dock, a key) goes: `at` when it's clear, else
 * the clear spot nearest to it that lines up with a card already there (beside, above or below one),
 * so what's added lands in view and in the grid the others keep.
 */
export function spotNear(taken: Spot[], at: Spot): Spot {
  // To a tenth, as a dragged card's.
  const want = { x: Math.round(at.x * 10) / 10, y: Math.round(at.y * 10) / 10 };
  if (clearOf(taken, want.x, want.y)) return want;
  const [dx, dy] = [CARD_W + GAP_X, CARD_H + GAP_Y];
  let best: Spot | undefined;
  let near = Infinity;
  for (const t of taken)
    for (const s of [
      { x: t.x + dx, y: t.y },
      { x: t.x - dx, y: t.y },
      { x: t.x, y: t.y + dy },
      { x: t.x, y: t.y - dy },
    ]) {
      if (!clearOf(taken, s.x, s.y)) continue;
      const far = Math.hypot(s.x - want.x, s.y - want.y);
      if (far < near) [best, near] = [s, far];
    }
  return best ?? spotAt(taken, want);
}

/** Where a placed resource's card is, as the canvas and the sidebar's map draw it. */
export const cardBox = (r: Pick<PlacedResource, "x" | "y">) => ({ x: r.x, y: r.y, w: CARD_W, h: CARD_H });

/** A line the canvas draws for the calls between two services (`…/projects/{project}/traffic`). */
export interface TrafficLine {
  /** Cards' keys (`service:<id>`): the one called most, and its callers' side. */
  from: string;
  to: string;
  /** A link joins them too: the link's line carries it. Without one it's drawn dashed. */
  declared: boolean;
  conns: number;
  /** Bytes the caller sent, and got back. */
  bytesIn: number;
  bytesOut: number;
  resets: number;
  /** Bytes both ways a second over the window. */
  rate: number;
}

/**
 * The traffic between the services on a canvas, one line a pair of cards: calls each way between
 * two services add up, a service calling itself has no line, and a pair either of whose cards
 * isn't placed is left out. Each service's calls are its main environment's (`envOf`, the one its
 * card shows): only edges in the environment of the service called count. `declared`: the
 * canvas's linked pairs (either way round).
 */
export function trafficLines(edges: TrafficEdge[], declared: [string, string][], placed: ReadonlySet<string>, envOf: (service: string) => string | undefined, seconds: number): TrafficLine[] {
  const pair = (a: string, b: string) => (a < b ? `${a}\n${b}` : `${b}\n${a}`);
  const linked = new Set(declared.map(([a, b]) => pair(a, b)));
  const lines = new Map<string, TrafficLine & { most: number }>();
  for (const e of edges) {
    if (e.from === e.to || envOf(e.to) !== e.environment) continue;
    const from = key("service", e.from);
    const to = key("service", e.to);
    if (!placed.has(from) || !placed.has(to)) continue;
    const k = pair(from, to);
    const bytes = e.bytes_in + e.bytes_out;
    const l = lines.get(k) ?? { from, to, declared: linked.has(k), conns: 0, bytesIn: 0, bytesOut: 0, resets: 0, rate: 0, most: -1 };
    // Drawn from the caller of the busier direction.
    if (bytes > l.most) Object.assign(l, { from, to, most: bytes });
    l.conns += e.conns;
    l.bytesIn += e.bytes_in;
    l.bytesOut += e.bytes_out;
    l.resets += e.resets;
    l.rate = (l.bytesIn + l.bytesOut) / Math.max(1, seconds);
    lines.set(k, l);
  }
  return [...lines.values()].map(({ most: _, ...l }) => l);
}

/** A traffic line's stroke: 1.25 px idle, up to 3.5 px past a megabyte a second. */
export const trafficWidth = (rate: number) => 1.25 + Math.min(2.25, Math.log10(1 + rate) * 0.375);
