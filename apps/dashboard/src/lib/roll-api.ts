/** Client for the rolld control-plane API (Postgres: crates/pg-control/src/api.rs; streams: crates/stream-broker/src/http; Redis: redis-api.ts). */

import { apiPath } from "./api-path";
import { operatorHeaders, requestSignIn, withSession, readyToWrite } from "./code-token";
import { startEarly, viaEarly } from "./prefetch";
import { withReauth } from "./reauth";
import { reaching } from "./reach";
import { noteRefusal } from "./elevation-offer";
import { noteRevealAsk } from "./reveal-ask";
import { sawSeq, withMinSeq } from "./secrets-seq";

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
  created_at: number;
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

export interface Health {
  ok: boolean;
  version: string;
  pg_versions: number[];
  default_pg_version: number;
  host_cpus: number;
  proxy: string;
}

/** A product rolld can run; `GET /v1/info` lists the ones this node runs (`ROLL_PRODUCTS`). */
export type Product = "postgres" | "redis" | "streams" | "tasks" | "storage" | "nosql" | "queues" | "code" | "apps" | "search" | "packages";

export interface Info {
  version: string;
  node: string;
  products: Product[];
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
 *  anyone to sign in (the inventory's tasks tenants, which only the operator lists). */
export async function callQuiet<T>(path: string): Promise<T> {
  return (await answerOnce<T>("GET", path, undefined, undefined, true, true)).data;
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
async function answerOnce<T>(method: string, path: string, body?: unknown, headers?: Record<string, string>, quiet = false, background = false): Promise<{ data: T; res: Response }> {
  await readyToWrite(method);
  let res: Response;
  try {
    res = await reaching(fetch(
      apiUrl(path),
      withSession({
        method,
        headers: withMinSeq(path, headers ? { ...apiHeaders(body), ...headers } : apiHeaders(body)),
        body: body === undefined ? undefined : JSON.stringify(body),
        cache: "no-store",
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
  info: () => call<Info>("GET", "/v1/info"),
  health: () => call<Health>("GET", "/v1/health"),
  projects: () => call<Project[]>("GET", "/v1/projects"),
  /** With `projectId`, made in that workspace project (`X-Roll-Project`): a member's role there decides, and it's at home there. */
  createProject: (name: string, pg_version?: number, projectId?: string) =>
    call<Project & { password?: string }>("POST", "/v1/projects", { name, pg_version }, projectId ? { "x-roll-project": projectId } : undefined),
  deleteProject: (id: string) => call<null>("DELETE", `/v1/projects/${id}`),
  createBranch: (project: string, name: string, parent?: string) =>
    call<{ took_ms: number }>("POST", `/v1/projects/${project}/branches`, { name, parent }),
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
  start: (endpoint: string) => call<{ took_ms: number }>("POST", `/v1/endpoints/${endpoint}/start`),
  suspend: (endpoint: string) => call<Endpoint>("POST", `/v1/endpoints/${endpoint}/suspend`),
  updateEndpoint: (endpoint: string, body: { min_cu?: number; max_cu?: number; suspend_timeout_s?: number }) =>
    call<Endpoint>("PATCH", `/v1/endpoints/${endpoint}`, body),
  usage: (project: string, days = 30) => call<Usage>("GET", `/v1/projects/${project}/usage?days=${days}`),
  project: (id: string) => call<Project>("GET", `/v1/projects/${encodeURIComponent(id)}`),
  /** `read_only`: as a role that can only read (Postgres refuses a write), at `read` on the endpoint. */
  query: (endpoint: string, sql: string, opts?: { read_only?: true }) =>
    call<QueryOutput>("POST", `/v1/endpoints/${endpoint}/query`, { sql, ...opts }),
};

// ── streams (Kafka-compatible) ──

export interface StreamInfo {
  id: string;
  name: string;
  region: string;
  created_at: number;
  cluster_id: string;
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
  create: (name: string) => call<StreamInfo & { connect: Connect }>("POST", "/v1/streams", { name }),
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
