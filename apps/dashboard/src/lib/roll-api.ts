/** Client for the rolld control-plane API (Postgres: crates/pg-control/src/api.rs; streams: crates/stream-broker/src/http; Redis: redis-api.ts). */

import { apiPath } from "./api-path";
import { operatorHeaders, requestSignIn, withSession, readyToWrite } from "./code-token";
import { askSoon, fetchRoll } from "./html-asks";
import { forRead, inTime } from "./in-time";
import { startEarly, viaEarly } from "./prefetch";
import { withReauth } from "./reauth";
import { reaching } from "./reach";
import { noteRefusal } from "./elevation-offer";
import { noteRevealAsk } from "./reveal-ask";
import { sawSeq, withMinSeq } from "./secrets-seq";
import { numbersQuery, spendQuery, type Gauge, type Latency, type Numbers, type NumbersRange, type Spend } from "./numbers-api";

/** The API as browsers reach it (`VITE_ROLL_API`, built in), and the server's default. */
export const ROLL_API = import.meta.env?.VITE_ROLL_API ?? "http://127.0.0.1:7070";

/** A route of roll's API as a URL, its path checked (`apiPath`: no `.`/`..` segment from an id). */
export const apiUrl = (path: string) => `${ROLL_API}${apiPath(path)}`;

/** rolld as the server reaches it: `ROLL_API_URL` at runtime, else the public address. Server code only. */
export const serverApi = () => process.env.ROLL_API_URL ?? ROLL_API;

export type EndpointState = "starting" | "running" | "suspended";

export interface Endpoint {
  id: string;
  project_id: string;
  branch_id: string;
  kind: string;
  state: EndpointState;
  min_cu: number;
  max_cu: number;
  cu: number;
  suspend_timeout_s: number;
  host_port: number | null;
  last_active: number;
  created_at: number;
  connections: number;
}

export interface Branch {
  id: string;
  project_id: string;
  name: string;
  parent_id: string | null;
  /** The moment of its parent it was made from, where that wasn't "now" (unix seconds). */
  parent_at?: number | null;
  created_at: number;
  /** What a restore brought back is only read in when it starts, and it hasn't yet. */
  pending_recovery?: boolean;
  endpoint: Endpoint | null;
  /** As the project's superuser; where it doesn't sign in from outside (`tenant_superuser` false), only where the endpoint is. */
  connection_uri: string | null;
  /** As the branch's own role, once it has one (`appRole` makes it). */
  app_connection_uri: string | null;
  storage_bytes: number | null;
}

/** `GET …/branches/{branch}/history`: the window a restore can reach, in unix seconds. */
export interface BranchHistory {
  start: number | null;
  end: number | null;
  retention_s: number;
}

export interface Project {
  id: string;
  name: string;
  pg_version: number;
  region: string;
  created_at: number;
  /** How far back a branch can be restored. */
  history_retention_s?: number;
  branches: Branch[];
  /** Whether the project's superuser signs in from outside; false on roll's hosted fleet, where code connects as a branch's own role, and to a member who isn't roll's admin. */
  tenant_superuser: boolean;
}

export interface Usage {
  period: { start: number; end: number; days: number };
  compute: { cu_hours: number; usd: number; active_hours: number };
  storage: { current_bytes: number; gib_months: number; usd: number };
  total_usd: number;
  projected_month_usd: number;
  always_on_month_usd: number;
  pricing: { usd_per_cu_hour: number; usd_per_gb_month: number };
  daily: { day: number; cu_hours: number }[];
}

/** `cu` is the compute's size while awake. `connections` are the direct ones; the pooled URL's
 *  clients are apart, all of them and those waiting for a connection, and not there with no pooler.
 *  Queries are only there where the server counts them; `latency` is how long clients waited. */
export type PostgresSeries = "cu" | "queries" | "errors" | Latency<"latency"> | Gauge<"connections" | "pooled_clients" | "pooled_waiting" | "cpu_cores" | "memory_bytes" | "memory_limit_bytes">;

export type PostgresSpend = Spend<"compute" | "stored"> & {
  /** Those that used anything. `branch_id` and `name` are null for one that's gone. */
  branches: (Spend<"compute" | "stored"> & { branch_id: string | null; name: string | null })[];
};

export interface Health {
  ok: boolean;
  version: string;
  pg_versions: number[];
  default_pg_version: number;
  host_cpus: number;
  pricing: { usd_per_cu_hour: number; usd_per_gb_month: number };
  proxy: string;
}

/** A product rolld can run; `GET /v1/info` lists the ones this node runs (`ROLL_PRODUCTS`). */
export type Product = "postgres" | "redis" | "sqlite" | "mysql" | "streams" | "tasks" | "storage" | "nosql" | "queues" | "code" | "apps" | "search" | "packages";

export interface Info {
  version: string;
  node: string;
  products: Product[];
  /** Those only roll's admins have yet (`ROLL_SQLITE_TRIAL`). `api.info` puts them among `products` for whoever has them. */
  trial?: Product[];
  /** The commit this node's image was built from, and when it was made (null outside roll cloud). */
  commit?: string | null;
  committed_at?: string | null;
  /** When this node started: about when the deploy reached it. */
  started_at?: string;
}

export interface QueryResult {
  columns: string[];
  rows: (string | null)[][];
  affected: number;
}

/** What SQL on an endpoint answered. */
export interface QueryOutput {
  results: QueryResult[];
  took_ms: number;
  /** What roll did to the database before the SQL ran (an event trigger it disabled); absent when nothing. */
  notices?: string[];
  /** The role it ran as where tenants never hold the superuser (roll's hosted fleet: the branch's own); absent for the superuser. */
  ran_as?: string;
  /** Rows past a bound were left out (a preview's branch's SQL: 500 rows, 1 MiB); absent when none were. */
  cut?: boolean;
}

/** Headers for a product's API: the operator token, plus a JSON content type when there's a body. */
export function apiHeaders(body?: unknown): Record<string, string> | undefined {
  const headers: Record<string, string> = { ...operatorHeaders() };
  if (body !== undefined) headers["content-type"] = "application/json";
  return Object.keys(headers).length ? headers : undefined;
}

/** A product's API said 401: rolld wants the operator token. */
export function onApiStatus(status: number) {
  if (status === 401) requestSignIn();
}

/** A product API's refusal, with its `code` (`reauth_required`, `forbidden`…) when it said one,
 *  and the answer's JSON (for a refusal's other fields, such as search's `reset`). */
export class ApiError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly body?: unknown;
  // Plain fields, not parameter properties: Node's type stripping (test:node) can't run those.
  constructor(message: string, status: number, code?: string, body?: unknown) {
    super(message);
    this.status = status;
    this.code = code;
    this.body = body;
  }
}

/**
 * A product API call; sudo mode's refusal asks the person to confirm, then runs it once more. A GET
 * a route started early (`prefetch`) is taken instead of asked again; any write drops those.
 */
export function call<T>(method: string, path: string, body?: unknown, headers?: Record<string, string>): Promise<T> {
  const fresh = () => withReauth(() => callOnce<T>(method, path, body, headers), `${method} ${path}`);
  // A GET with headers of its own isn't the one a route started.
  return headers && method === "GET" ? fresh() : viaEarly(method, `${ROLL_API}${path}`, fresh);
}

/** A GET in the background whose refusal is only "nothing for you here": a 401 or 403 never asks
 *  anyone to sign in (the inventory's lists, where a product may be the operator's alone). One
 *  that isn't answered is given up (lib/in-time.ts). */
export async function callQuiet<T>(path: string): Promise<T> {
  return (await inTime(() => answerOnce<T>("GET", path, undefined, undefined, true, true))).data;
}

/** Start the GETs a page will make (a route's `loader`: on hover, and as its navigation starts).
 *  The page polls, so a revisit shows its last answer at once (lib/prefetch.ts). */
export function prefetch(...paths: string[]) {
  for (const path of paths) startEarly(`${ROLL_API}${path}`, () => callOnce("GET", path, undefined, undefined, true));
}

/** `prefetch` for a page that reads once: never a remembered answer, which would stay on screen. */
export function prefetchOnce(...paths: string[]) {
  for (const path of paths) startEarly(`${ROLL_API}${path}`, () => callOnce("GET", path, undefined, undefined, true), false);
}

/** What a page asks for once its code is here, asked for now: its own request takes the answer (lib/html-asks.ts). */
export function askAhead(...paths: string[]) {
  for (const path of paths) {
    let url: string;
    try {
      url = apiUrl(path);
    } catch {
      // An id that isn't one: the page's own request says so.
      continue;
    }
    askSoon(url, withSession({ headers: withMinSeq(path, apiHeaders()), cache: "no-store" }));
  }
}

/** rolld couldn't be reached at all (not running, the network, CORS): the browser's own words
 *  ("Failed to fetch", "Load failed") said as what they mean. A `TypeError`, as fetch's is. */
export class Unreachable extends TypeError {
  constructor() {
    super(`Can't reach roll's API at ${ROLL_API.replace(/^https?:\/\//, "")}. Check your connection, then try again.`);
  }
}

/** A page of a list, and where the next one starts (the answer's `X-Roll-Next-After`; null: the
 *  last page). rolld drops the rows a token or a member can't read after the page is cut, so a
 *  short page, or an empty one, isn't the end: follow `next`, never count rows. */
export function callPage<T>(path: string): Promise<{ page: T; next: string | null }> {
  return withReauth(async () => {
    const { data, res } = await answerOnce<T>("GET", path);
    return { page: data, next: res.headers.get("x-roll-next-after") };
  });
}

async function callOnce<T>(method: string, path: string, body?: unknown, headers?: Record<string, string>, quiet = false): Promise<T> {
  return (await answerOnce<T>(method, path, body, headers, quiet)).data;
}

/** `quiet`: a 401 doesn't ask for sign-in (a GET started early); `background` also keeps a 403
 *  from offering more access (`callQuiet`). */
function answerOnce<T>(method: string, path: string, body?: unknown, headers?: Record<string, string>, quiet = false, background = false): Promise<{ data: T; res: Response }> {
  return forRead(method, (signal) => sendOnce<T>(method, path, body, headers, quiet, background, signal));
}
/** A change to a project is sent though the page is left right after it: a card put down before a reload stays there.
 *  The browser takes 64 KB at a time this way, which an icon's picture is over. */
const outlasts = (method: string, path: string, body = "") => method !== "GET" && path.startsWith("/v1/workspace/") && body.length < 16_000;
async function sendOnce<T>(method: string, path: string, body: unknown, headers: Record<string, string> | undefined, quiet: boolean, background: boolean, signal?: AbortSignal): Promise<{ data: T; res: Response }> {
  await readyToWrite(method);
  const sent = body === undefined ? undefined : JSON.stringify(body);
  let res: Response;
  try {
    res = await reaching(fetchRoll(
      apiUrl(path),
      withSession({
        method,
        headers: withMinSeq(path, headers ? { ...apiHeaders(body), ...headers } : apiHeaders(body)),
        body: sent,
        cache: "no-store",
        signal,
        ...(outlasts(method, path, sent) && { keepalive: true }),
      }),
    ));
  } catch (e) {
    throw e instanceof TypeError ? new Unreachable() : e;
  }
  // A write a read region's reads rest on (a token made, a member added) carries the next beat's.
  sawSeq(path, res.headers);
  if (!quiet) onApiStatus(res.status);
  const text = await res.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    // Not the API (a proxy's error page, say): report the status, not a JSON syntax error.
    if (res.ok) throw new Error(`${method} ${path}: the response isn't JSON`);
  }
  if (!res.ok) {
    if (!background) {
      noteRefusal(res.status, data);
      // Another product's registration that waits on a lasting approval in roll secrets.
      noteRevealAsk(res.status, path, data);
    }
    throw new ApiError(data?.error ?? `${res.status} ${res.statusText}`.trim(), res.status, typeof data?.code === "string" ? data.code : undefined, data);
  }
  return { data: data as T, res };
}

export const api = {
  info: async () => {
    const info = await call<Info>("GET", "/v1/info");
    if (!info.trial?.length) return info;
    // Everybody is told of it here, and its own door says who has it: to the others it's a product that's off.
    const here = await Promise.all(info.trial.map((p) => callQuiet(`/v1/${p}`).then(() => true, (e) => (e as { status?: unknown } | null)?.status !== 404)));
    return { ...info, products: [...info.products, ...info.trial.filter((_, i) => here[i])] };
  },
  health: () => call<Health>("GET", "/v1/health"),
  projects: () => call<Project[]>("GET", "/v1/projects"),
  /** With `projectId`, made in that workspace project (`X-Roll-Project`): a member's role there decides, and it's at home there. */
  createProject: (name: string, pg_version?: number, projectId?: string) =>
    call<Project & { password?: string }>("POST", "/v1/projects", { name, pg_version }, projectId ? { "x-roll-project": projectId } : undefined),
  deleteProject: (id: string) => call<null>("DELETE", `/v1/projects/${id}`),
  /** From `parent` as it is now, or as it was `at` a moment. `schema_only`: its tables without their rows. */
  createBranch: (project: string, name: string, parent?: string, more?: { at?: number; schema_only?: true }) =>
    call<{ branch: Omit<Branch, "endpoint">; took_ms: number }>("POST", `/v1/projects/${project}/branches`, { name, parent, ...more }),
  /** How far back its branches can be restored: an hour to 90 days. */
  keepHistory: (project: string, history_retention_s: number) => call<Project>("PATCH", `/v1/projects/${project}`, { history_retention_s }),
  /** What a branch can be restored to: unix seconds, `start` to `end` (none before its first WAL is kept). */
  history: (project: string, branch: string) => call<BranchHistory>("GET", `/v1/projects/${project}/branches/${branch}/history`),
  /** Back to a moment, in place (same endpoint and connection string); what it held is kept as `backup_branch`. */
  restore: (project: string, branch: string, at: number) =>
    call<{ backup_branch: Branch; took_ms: number }>("POST", `/v1/projects/${project}/branches/${branch}/restore`, { at }),
  /** Back to its parent's current state, in place. */
  reset: (project: string, branch: string) => call<{ branch: Branch; took_ms: number }>("POST", `/v1/projects/${project}/branches/${branch}/reset`, {}),
  deleteBranch: (project: string, branch: string) => call<null>("DELETE", `/v1/projects/${project}/branches/${branch}`),
  /** Give a branch its own role (idempotent): its `app_connection_uri`. */
  appRole: (project: string, branch: string) =>
    call<{ app_connection_uri: string }>("POST", `/v1/projects/${project}/branches/${branch}/app-role`, {}),
  /** A new password for that role. The one before opens no new connection from then on; what's open stays. */
  newPassword: (project: string, branch: string) => call<unknown>("POST", `/v1/projects/${project}/branches/${branch}/app-role`, { rotate: true }),
  start: (endpoint: string) => call<{ took_ms: number }>("POST", `/v1/endpoints/${endpoint}/start`),
  suspend: (endpoint: string) => call<Endpoint>("POST", `/v1/endpoints/${endpoint}/suspend`),
  updateEndpoint: (endpoint: string, body: { min_cu?: number; max_cu?: number; suspend_timeout_s?: number }) =>
    call<Endpoint>("PATCH", `/v1/endpoints/${endpoint}`, body),
  usage: (project: string, days = 30) => call<Usage>("GET", `/v1/projects/${project}/usage?days=${days}`),
  /** A month's spend by day, for the project and each branch. */
  spend: (project: string, month?: string) => call<PostgresSpend>("GET", `/v1/projects/${project}/spend${spendQuery(month)}`),
  /** A branch's compute over time. */
  numbers: (project: string, branch: string, range: NumbersRange, to?: number) =>
    call<Numbers<PostgresSeries>>("GET", `/v1/projects/${project}/branches/${branch}/numbers${numbersQuery(range, to)}`),
  project: (id: string) => call<Project>("GET", `/v1/projects/${encodeURIComponent(id)}`),
  /** `read_only`: as a role that can only read (Postgres refuses a write), at `read` on the endpoint. */
  /** `bound`: at most so many rows and bytes of the answer are kept (`cut` says so), and it's cancelled past `ms`. */
  query: (endpoint: string, sql: string, opts?: { read_only?: true; bound?: { rows: number; bytes: number; ms: number } }) =>
    call<QueryOutput>("POST", `/v1/endpoints/${endpoint}/query`, { sql, ...opts }),
  // A page asks these five by itself, so none wakes a compute: one that sleeps answers what was kept as it
  // fell asleep (`as_of`), or 409 `asleep` where nothing was. One that's too busy to say answers 503 `busy`, after
  // ten seconds or two behind a lock.
  /** Its tables and views, the largest first: names, types, keys and sizes, never a row. `name`: those whose name has that in it, also past where the list ends. */
  schema: (endpoint: string, name = "") => call<{ tables: PgSchemaTable[]; total: number; more: boolean } & PgAsOf>("GET", `/v1/endpoints/${endpoint}/schema?wake=false${name && `&name=${encodeURIComponent(name)}`}`),
  /** What one is made of. With `definitions` also what its author wrote, for whoever may `reveal`, and only while it's awake. */
  schemaTable: (endpoint: string, table: string, definitions: boolean) => call<PgTableParts>("GET", `/v1/endpoints/${endpoint}/schema/${encodeURIComponent(table)}?wake=false&definitions=${definitions}`),
  /** What its Advice is judged from: names, sizes and counts, never a value. */
  advice: <Facts>(endpoint: string) => call<Facts & PgAsOf>("GET", `/v1/endpoints/${endpoint}/advice?wake=false`),
  /** What its own roles ran, slowest first, values as `$1`. 409 until `pg_stat_statements` is made. */
  slowQueries: (endpoint: string, text: boolean) => call<PgStatements>("GET", `/v1/endpoints/${endpoint}/slow-queries?wake=false&text=${text}`),
  /** Its sessions now, blocked ones first. With `text`, what they run as it was sent, for whoever may `reveal`: recorded as opened. */
  activity: (endpoint: string, text: boolean) => call<PgStatements>("GET", `/v1/endpoints/${endpoint}/activity?wake=false&text=${text}`),
  /** One of the extensions roll makes itself, such as `pg_stat_statements`. */
  createExtension: (endpoint: string, name: string) => call<{ created: boolean }>("POST", `/v1/endpoints/${endpoint}/extensions`, { name }),
};

/** Rows about statements. `query` is null in each of them when `text_hidden`, and in one that sleeps wherever it could hold a value. */
export type PgStatements = Pick<QueryResult, "columns" | "rows"> & { text_hidden: boolean } & PgAsOf;
/** When it was read (unix seconds), as its compute fell asleep. Null: just now, from one that's awake. */
export type PgAsOf = { as_of: number | null };
export interface PgSchemaTable {
  /** Its oid: a name can repeat across schemas. */
  id: string;
  schema: string;
  name: string;
  kind: "table" | "view" | "materialized view" | "foreign table";
  /** The planner's estimate; null where it was never analysed. */
  rows: number | null;
  /** Null while something holds it, as a migration does. */
  bytes: number | null;
  /** The first hundred of `column_count`. */
  columns: { name: string; type: string; nullable: boolean }[];
  column_count: number;
  /** Its primary key's columns, in the key's order. */
  key: string[];
}
export interface PgLink {
  name: string;
  /** The table at the other end. */
  schema: string;
  table: string;
  columns: string[];
  their_columns: string[];
}
export interface PgTableParts extends PgAsOf {
  columns: {
    name: string;
    type: string;
    nullable: boolean;
    /** The database makes it. */
    made: boolean;
    has_default: boolean;
    default?: string | null;
    /** The words an enum allows: the first hundred of `label_count`. */
    labels?: string[] | null;
    label_count?: number | null;
    comment?: string | null;
  }[];
  // Of each of these three the first two hundred, and how many there are.
  /** `columns` has a null for an expression. `used` is how often a query read by it. `bytes` is null while something holds the table. */
  indexes: { name: string; columns: (string | null)[]; unique: boolean; primary: boolean; partial: boolean; bytes: number | null; used: number | null; definition?: string }[];
  index_count: number;
  /** Its foreign keys, and those of others that lead here. */
  references: PgLink[];
  references_count: number;
  referenced_by: PgLink[];
  referenced_by_count: number;
  /** Defaults, labels, comments and definitions were left out. */
  definitions_hidden: boolean;
}

// ── streams (Kafka-compatible) ──

export interface StreamInfo {
  id: string;
  name: string;
  region: string;
  created_at: number;
  cluster_id: string;
  /** Only the project's admins open its messages or change it. An older server doesn't say. */
  protected?: boolean;
  bootstrap: string;
  http: string;
  topics: number;
  partitions: number;
  throughput: { total_in_bytes: number; total_out_bytes: number };
}

export interface StreamKey {
  username: string;
  label: string;
  created_at: number;
  /** The person, or `token:…` where nobody stands behind the token. Null: from before that was kept. */
  made_by?: string | null;
  /** It's from before the stream was given to the project it's in. */
  before?: boolean;
}

export interface StreamDetail extends StreamInfo {
  topic_list: TopicSummary[];
  keys: StreamKey[];
}

export interface Connect {
  bootstrap: string;
  security_protocol: string;
  sasl_mechanism: string;
  username: string;
  secret: string;
  properties: string;
  http: { produce: string; authorization: string };
}

export interface TopicSummary {
  id: string;
  name: string;
  partitions: number;
  created_at: number;
  configs: Record<string, string>;
}

export interface PartitionStats {
  partition: number;
  log_start_offset: number;
  high_watermark: number;
  last_stable_offset: number;
  local_bytes: number;
  remote_bytes: number;
  pending_upload_bytes: number;
  segments: number;
  chunks: number;
  producers: number;
  max_timestamp: number;
}

export interface TopicDetail extends TopicSummary {
  records: number;
  local_bytes: number;
  remote_bytes: number;
  partition_stats: PartitionStats[];
}

export interface StreamRecord {
  partition: number;
  offset: number;
  timestamp: number;
  key: unknown;
  value: unknown;
}

export interface StreamUsage {
  hours: number;
  estimate: {
    monthly_usd: { s3_storage: number; local_storage: number; requests: number; transfer: number; total: number };
    msk_monthly_usd: { brokers: number; storage: number; total: number };
    projected: { bytes_in: number; bytes_out: number; remote_gb: number; local_gb: number };
  };
}

export interface StreamGroup {
  group_id: string;
  /** `consumer` for Kafka clients, `http` for the HTTP API's. */
  protocol_type: string;
  /** Kafka's: `Stable`, `Empty`, `PreparingRebalance`, … */
  state: string;
  members: number;
  http_consumers: number;
  /** Records behind, summed over every partition it has committed on. */
  lag: number;
}

export interface StreamGroupDetail {
  group_id: string;
  offsets: { topic: string; partition: number; committed_offset: number; high_watermark: number | null; lag: number | null; committed_at?: number }[];
  lag: number;
}

export interface KafkaInfo {
  bootstrap: string;
  security_protocol: string;
  default_stream: string | null;
  storage: string;
  streams: number;
}

const st = (id: string) => `/v1/streams/${encodeURIComponent(id)}`;
const tp = (id: string, topic: string) => `${st(id)}/topics/${encodeURIComponent(topic)}`;

export const streams = {
  info: () => call<KafkaInfo>("GET", "/v1/kafka"),
  list: () => call<StreamInfo[]>("GET", "/v1/streams"),
  get: (id: string) => call<StreamDetail>("GET", st(id)),
  /** With `projectId`, made in that workspace project (`X-Roll-Project`): a member's role there decides, and it's at home there. */
  create: (name: string, projectId?: string) => call<StreamInfo & { connect: Connect }>("POST", "/v1/streams", { name }, projectId ? { "x-roll-project": projectId } : undefined),
  remove: (id: string) => call<null>("DELETE", st(id)),
  createKey: (id: string, label?: string) => call<StreamKey & { connect: Connect }>("POST", `${st(id)}/keys`, { label }),
  deleteKey: (id: string, username: string) => call<null>("DELETE", `${st(id)}/keys/${encodeURIComponent(username)}`),
  topic: (id: string, topic: string) => call<TopicDetail>("GET", tp(id, topic)),
  createTopic: (id: string, name: string, partitions: number, configs: Record<string, string>) =>
    call<TopicDetail>("POST", `${st(id)}/topics`, { name, partitions, configs }),
  deleteTopic: (id: string, topic: string) => call<null>("DELETE", tp(id, topic)),
  produce: (id: string, topic: string, record: { key?: string; value: string }) =>
    call<{ offsets: { partition: number; offset: number }[] }>("POST", `${tp(id, topic)}/records`, record),
  usage: (id: string, hours = 168) => call<StreamUsage>("GET", `${st(id)}/usage?hours=${hours}`),
  /** Its consumer groups (Kafka's and the HTTP API's), each with its total lag. */
  groups: (id: string) => call<StreamGroup[]>("GET", `${st(id)}/groups`),
  /** One group: its committed offset, the partition's end and the lag, per partition. */
  group: (id: string, g: string) => call<StreamGroupDetail>("GET", `${st(id)}/groups/${encodeURIComponent(g)}`),
  /** Move a stopped group's offsets on a topic: `earliest`, `latest` or `timestamp:<ms>` (409 while it has consumers). */
  resetGroup: (id: string, g: string, topic: string, to: string) => call<unknown>("POST", `${st(id)}/groups/${encodeURIComponent(g)}/reset`, { topic, to }),
  deleteGroup: (id: string, g: string) => call<null>("DELETE", `${st(id)}/groups/${encodeURIComponent(g)}`),
  /** Server-Sent Events URL for new records (`record` events). */
  /** The tail from where it's asked to start (its `from`; `offset` is a plain read's): `latest`
   *  (the server's default), `earliest`, `-N` (the last N of each partition) or a time (epoch ms). */
  tailUrl: (id: string, topic: string, start?: { from?: string; timestamp?: number }) => {
    const q = new URLSearchParams();
    if (start?.from) q.set("from", start.from);
    if (start?.timestamp != null) q.set("timestamp", String(start.timestamp));
    const s = q.toString();
    return `${ROLL_API}${tp(id, topic)}/tail${s ? `?${s}` : ""}`;
  },
};

export const CU_STEPS = [0.25, 0.5, 1, 2, 3, 4, 6, 8, 16, 32];

export function formatBytes(n: number | null | undefined) {
  if (n == null) return "—";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n.toFixed(n < 10 && i > 0 ? 1 : 0)} ${units[i]}`;
}

export function formatUsd(n: number) {
  if (n === 0) return "$0";
  // Less than four places can show is still something: "$0.0000" read as free.
  if (n < 0.0001) return "<$0.0001";
  if (n < 0.01) return `$${n.toFixed(4)}`;
  return `$${n.toFixed(2)}`;
}

/** Hide the password in a connection string. */
/** A connection URL with its password hidden, whatever its scheme (`postgres://`, `amqp://`,
 *  `redis://`…): only Postgres's was, so a queue's `amqp://user:pass@…` showed on Home. */
export function maskUri(uri: string) {
  return uri.replace(/^([a-z][a-z0-9+.-]*:\/\/[^:/?#@]*:)[^@/?#]+@/i, "$1••••••••@");
}
