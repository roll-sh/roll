/**
 * roll search: the control-plane API (`/v1/search/...`, crates/search-control/src/api.rs).
 * Clusters speak the Elasticsearch REST API (or OpenSearch's) on their own port; the dashboard
 * reaches them only through the control plane, so it never holds a password: an index's
 * requests go through its per-index routes (what a user granted only some indices may call),
 * everything else through the request console.
 */

import { unheard } from "./in-time";
import { ApiError, apiHeaders, call, onApiStatus, apiUrl, ROLL_API } from "./roll-api";
import { withSession } from "./code-token";
import { clusterPath as cl, clustersApi } from "./search-clusters";
import { analyticsQuery, type AnalyticsRange, type SearchAnalytics } from "./search-analytics";
import type { EvalConfiguration, Evaluation, Judgment, JudgmentList } from "./search-evaluate";
import type { SuggestionsStatus } from "./search-suggestions";
import type { MetricsRange, SearchMetrics, SearchSlowLog } from "./search-performance";
import type { AuditPage } from "./search-audit";
import type { LinkBody, RemoteLink } from "./search-remotes";
import type { AlertDelivery, AlertRule } from "./search-alerts";

export type Flavor = "elasticsearch" | "opensearch";

/** The prefix of a cluster's environment variables, as its flavor's clients read them
 * (`ELASTICSEARCH_URL`, `OPENSEARCH_PASSWORD`; roll apps' links name them the same). */
export function envPrefix(flavor: Flavor) {
  return flavor === "opensearch" ? "OPENSEARCH" : "ELASTICSEARCH";
}

export interface SearchDefaults {
  flavor: Flavor;
  idle_timeout_s: number;
  max_in_flight: number;
  max_body_mb: number;
  destructive_requires_name: boolean;
}

export interface SearchPricing {
  usd_per_gib_hour: number;
  usd_per_million_requests: number;
  usd_per_vcpu_hour: number;
  usd_per_gb_month_s3: number;
  elastic_cloud_usd_per_month: number;
  elastic_cloud_gb_per_block: number;
  /** Elastic Cloud Serverless's published examples: [searchable GB up to, USD a month]. */
  elastic_serverless_examples: [number, number][];
  /** Its VCU-hour range: search's floor, ingest's floor. */
  elastic_serverless_usd_per_vcu_hour: [number, number];
  opensearch_instance_usd_per_hour: number;
  opensearch_gp3_usd_per_gb_month: number;
  opensearch_min_storage_gb: number;
  /** OpenSearch Serverless NextGen: per OCU-hour, at this size while roll had the cluster loaded. */
  opensearch_serverless_usd_per_ocu_hour: number;
  opensearch_serverless_active_ocu: number;
  opensearch_serverless_usd_per_gb_month: number;
}

export interface SearchInfo {
  version: string;
  opensearch_version: string;
  lucene_version: string;
  region: string;
  /** host:port of the REST listener. */
  http: string;
  tls: boolean;
  domain: string | null;
  /** The history window (seconds) of a cluster whose `history_s` is null. */
  history_retention_s: number;
  /** The longest `history_s` a cluster may set. */
  history_max_s: number;
  /** Days the daily backup policy of a new cluster keeps (0: new clusters get none). */
  backup_days: number;
  /** A cluster that has none can be given that policy (`PATCH {"backups": true}`). */
  backups_on_update?: boolean;
  /** How long a deleted cluster can be restored (`--search-deleted-retention-days`; 0: never). */
  deleted_retention_s: number;
  defaults: SearchDefaults;
  pricing: SearchPricing;
  /** A signed-in person's (not an admin's): how many clusters, and always-on ones, they may own
   * (0: no cap). Past one, a create, branch or switch to always-on answers 409 saying so. */
  caps?: { clusters: number; always_on: number };
  /** The operator's (and admins') only: where the node keeps its data, and its node-wide figures. */
  storage?: string;
  loaded?: number;
  cache?: { used_bytes: number; budget_bytes: number };
  /** The operator's (and admins') only: the reseal after a deployment-key rotation
   * (docs/search/architecture.md, "Key rotation"), about the key in `key`. `"all"` once the
   * catalog's pass and every cluster were resealed after the last node on another key stopped,
   * with every value opened; otherwise a count. */
  reseal?: {
    key: string;
    resealed: "all" | number;
    unopened: number;
    finished_at: number | null;
    clusters: { pending: number; deleted_pending: number; failing: number };
    /** While a node on another key may still be live: when it stops counting as live unless it
     * beats again (ms). Until then `pending` stands still. */
    waiting_until?: number;
  };
}

/** Loaded in memory, or asleep (scaled to zero; wakes on the next request). */
export interface SearchStatus {
  state: "loaded" | "asleep";
  in_flight?: number;
  indices?: number;
  /** Loaded with every index open: live documents (the cluster's `docs` is the last metered). */
  docs?: number;
  cluster_uuid?: string;
  /** Asleep: when a background job (a watch, a transform, ILM, a rollup) wakes it (unix s). */
  wakes_at?: number;
  /** Its roll Postgres links and what each is doing, live (absent without any). */
  connectors?: ConnectorLiveState[];
}

export interface SearchSettings {
  flavor: Flavor;
  idle_timeout_s: number;
  max_in_flight: number;
  max_body_mb: number;
  destructive_requires_name: boolean;
  /** Only a project's admins and owners change its data (a developer only reads it). Changing it
   * is an admin's; a branch never is. */
  protected: boolean;
}

/** One entry of a cluster's IP allowlist (roll apps' `allow_ips` have the same shape). */
export interface IpRule {
  /** Canonical: `203.0.113.7/32`, `10.0.0.0/8`, `2001:db8::/32`. */
  cidr: string;
  description?: string;
}

/** A cluster's `http.cors.*`: which web pages may call it from a browser. */
export interface CorsSettings {
  /** `scheme://host[:port]`, `/regex/` or `*`, kept as browsers send origins. */
  allow_origin: string[];
  /** Elasticsearch's defaults when left out. */
  allow_methods?: string[];
  allow_headers?: string[];
  max_age?: number;
}

/** What `PATCH /v1/search/clusters/{id}` takes. */
export type SearchClusterPatch = Partial<SearchSettings> & {
  /** Only these networks reach the cluster's endpoint ([]: anyone). */
  ip_allowlist?: (string | IpRule)[];
  /** null (or no origins) turns CORS off. */
  cors?: CorsSettings | null;
  /** Requests per minute all browser keys may make together; null: the node's default. */
  browser_per_minute?: number | null;
  /** The most a UTC month may cost, in USD; null: no cap. */
  spend_cap_usd?: number | null;
  /** Its history window in seconds (0..`history_max_s`); null: the node's default. */
  history_s?: number | null;
  /** Only null: keep an undo copy for good. */
  expires_at?: null;
};

/** A key a web page ships (`/v1/search/clusters/{id}/browser-keys`): read-only and rate limited. */
export interface BrowserKey {
  id: string;
  name: string | null;
  /** The indices it reads, or … */
  indices?: string[];
  /** … the one search application whose template it may run. */
  application?: string;
  /** A query every search through it is filtered by. */
  filter?: Record<string, unknown>;
  rate_limit: { per_minute: number; per_ip_per_minute?: number } | null;
  /** Unix seconds. */
  created_at: number | null;
  expires_at: number | null;
  /** Whether a backend may derive narrower keys from it with its signing secret (`lib/search-derive`). */
  derivable?: boolean;
  /** When its signing secret was made (unix seconds). */
  secret_rotated_at?: number;
  /** Its use over the last 24 hours (the hour in progress and the 23 before). */
  usage_24h?: BrowserUsageSummary;
}

/** Why the owner node refused a browser key's request: the first five are 429s. */
export type BrowserRefusal =
  | "key_rate"
  | "address_rate"
  | "user_rate"
  | "concurrency"
  | "cluster_ceiling"
  | "origin"
  | "policy"
  | "body_too_large"
  | "invalid_key";

/** A browser key's requests over a bucket: `throttled` counts 429s, `refused` the other refusals, `reasons` both. */
export interface BrowserUsageSummary {
  requests: number;
  throttled: number;
  refused: number;
  reasons: Partial<Record<BrowserRefusal, number>>;
}

export type BrowserUsageWindow = "1h" | "24h" | "14d";

/** `GET /v1/search/clusters/{id}/browser-keys/{key}/usage`: points only where the key made requests. */
export interface BrowserKeyUsage {
  key: string;
  window: BrowserUsageWindow;
  step_s: number;
  /** Unix seconds: the first point's start, and the end of the last. */
  from: number;
  to: number;
  points: (BrowserUsageSummary & { at: number })[];
  totals: BrowserUsageSummary & {
    /** A derived key's end customers, most requests first (at most 10). */
    users: { user: string; requests: number; throttled: number }[];
    /** Pages whose requests were refused, most first (at most 10). */
    origins: { origin: string; refused: number }[];
  };
}

/** A new browser key: `api_key` (sent as `Authorization: ApiKey …`) and a derivable key's `signing_secret` are shown once. */
export interface NewBrowserKey extends BrowserKey {
  api_key: string;
  url: string;
  signing_secret?: string;
}

/** A derivable browser key's new signing secret, shown once: keys derived under the old one stop working. */
export interface RotatedSigningSecret {
  id: string;
  signing_secret: string;
  secret_rotated_at: number;
}

export interface BrowserKeyRequest {
  name: string;
  indices?: string[];
  application?: string;
  filter?: Record<string, unknown>;
  expires_in_s?: number;
  rate_limit?: { per_minute?: number; per_ip_per_minute?: number };
  /** Whether a backend may derive keys from it: the answer has its signing secret. */
  derivable?: boolean;
}

export interface BranchRef {
  id: string;
  name: string;
  parent_at: number | null;
  created_at: number;
}

export interface SearchCluster extends SearchSettings {
  id: string;
  name: string;
  region: string;
  parent_id: string | null;
  parent_name: string | null;
  parent_at: number | null;
  /** A branch's: the cluster its line began with, also once those between are gone for good. Left
   * out by an older server, and for whoever may not see that cluster. */
  root_id?: string | null;
  created_at: number;
  /** When it was last restored after a delete: its history starts again there. */
  restored_at?: number | null;
  password_rotated_at: number | null;
  /** Its history window as set (seconds); null: the node's default. */
  history_s: number | null;
  /** The window in effect (seconds): how far back it can be reset or branched. */
  history_window_s: number;
  /** The earliest moment it could be reset or branched to when it was read (Unix seconds; null:
   * it keeps no history); later than the window's start after the window grew. */
  restorable_from: number | null;
  /** An undo copy's: when it is deleted (Unix seconds); null keeps it. */
  expires_at: number | null;
  /** What its history window and snapshots keep beyond `stored_bytes` (billed as storage with it). */
  kept_bytes: number;
  /** Last figures metering saw (refreshed while loaded and after each unload). */
  indices: number;
  docs: number;
  stored_bytes: number;
  /** Of `stored_bytes`, what a branch references that its parent's latest commit points don't. */
  own_bytes: number;
  /** The signed-in person (`usr_…`) whose cluster it is; null for the operator's and admins'. */
  owner?: string | null;
  /** Who made it (`usr_…`), where it's a project's and nobody's own. */
  made_by?: string | null;
  /** Only these networks reach its endpoint ([]: anyone). The dashboard and API aren't filtered. */
  ip_allowlist: IpRule[];
  /** Which web pages may call it from a browser (null: CORS off). */
  cors?: CorsSettings | null;
  /** Requests per minute all its browser keys may make together (null: the node's default). */
  browser_per_minute?: number | null;
  /** The most a UTC month may cost, in USD (null: no cap, the default). */
  spend_cap_usd?: number | null;
  /** When this month's cost reached the cap (Unix seconds): its endpoint answers 429. */
  spend_capped_at?: number | null;
  /** Its deletion broke off, so roll shows it again (Unix seconds; `began_at` null: nobody knows
   * when). Null once somebody deletes it again. */
  delete_stopped?: { began_at: number | null; shown_at: number } | null;
  url: string;
  host: string;
  port: number;
  username: string;
  status: SearchStatus;
  branches: BranchRef[];
  /** Only in the responses that create the cluster or rotate its password. */
  password?: string;
}

/** What a reset to a moment made: the copy holding what was written after it. */
export interface UndoCopy {
  id: string;
  name: string;
  /** Unix seconds: the copy is deleted then. */
  expires_at: number | null;
}

/** `POST …/reset`'s answer: the cluster as it is now. */
export type ResetCluster = SearchCluster & { reset: "applied"; undo?: UndoCopy };

/** A reset that didn't apply (now): `dropped` changed nothing and is final; `pending` is recorded
 * and applies when the cluster next loads (sending it again would reset twice). */
export class ResetRefused extends Error {
  readonly reset: "dropped" | "pending";
  constructor(message: string, reset: "dropped" | "pending") {
    super(message);
    this.reset = reset;
  }
}

/** Resets a cluster in place: to a moment inside its history window (`at`, Unix seconds), or to a
 * copy of it (`from`, an id or name: an undo copy). */
async function resetCluster(id: string, to: { at: number } | { from: string }): Promise<ResetCluster> {
  try {
    return await call<ResetCluster>("POST", `${cl(id)}/reset`, to);
  } catch (e) {
    const reset = e instanceof ApiError ? (e.body as { reset?: unknown } | null)?.reset : undefined;
    if (e instanceof ApiError && (reset === "dropped" || reset === "pending")) {
      throw new ResetRefused(
        reset === "pending"
          ? "The reset is recorded and applies the next time the cluster loads. Don't send it again."
          : `The reset was dropped and nothing changed: ${e.message}`,
        reset,
      );
    }
    if (e instanceof ApiError && (e.status === 409 || e.status >= 500)) {
      throw new Error(`${e.message.replace(/\.?$/, ".")} It may not have applied; sending it again is safe.`);
    }
    throw e;
  }
}

/** One of the copies roll keeps of a cluster (`GET …/backups`). Listing them wakes nothing. */
export interface SearchBackup {
  name: string;
  /** `SUCCESS`, or `PARTIAL` when some of it isn't in it. */
  state: string;
  /** Unix seconds. */
  taken_at: number;
  took_ms: number;
  /** Everything it refers to, most of it shared with the cluster and the other copies (null: taken before sizes were kept). */
  bytes: number | null;
  /** Of `bytes`, what no earlier copy had. */
  added_bytes: number | null;
  /** What can be brought back, by name; none of the engine's own. */
  holds: {
    name: string;
    stream: boolean;
    indices: number;
    bytes: number | null;
    /** The one of that name that's there now is deleted by itself, after this long ("30d", "" when not by age). Left out where it isn't. */
    deletes_after?: string;
    /** The lifecycle policy that does it. Left out where it's the stream's own setting. */
    policy?: string;
  }[];
}

/** One index or data stream on its way back out of a copy, or back (`GET …/backups/restores`, the last 7 days). */
export interface SearchRestore {
  id: string;
  state: "running" | "done" | "failed";
  /** Unix seconds. */
  started_at: number;
  finished_at: number | null;
  /** Why it failed. */
  error: string | null;
  backup: string;
  index: string;
  /** The name it comes back under. */
  as: string;
  /** What's there because of it, once it's done. */
  indices: string[];
  /** Its aliases that didn't come back with it. */
  aliases_left: string[];
}

/** A deleted cluster kept for restoring (`GET /v1/search/clusters?deleted=true`). */
export interface DeletedSearchCluster extends SearchSettings {
  id: string;
  /** The name it had (it restores under it unless another cluster took it). */
  name: string;
  region: string;
  parent_id: string | null;
  root_id?: string | null;
  created_at: number;
  indices: number;
  docs: number;
  /** Still billed as storage until it is purged. */
  stored_bytes: number;
  owner?: string | null;
  /** Unix seconds. */
  deleted_at: number;
  /** Unix seconds: when its storage is removed for good. */
  purge_at: number;
}

export interface SearchIndex {
  index: string;
  uuid: string;
  health: "green" | "yellow" | "red" | string;
  status: "open" | "close" | string;
  primaries: number | null;
  replicas: number | null;
  docs: number | null;
  deleted_docs: number | null;
  size_bytes: number | null;
  primary_size_bytes: number | null;
}

export interface ConsoleResponse {
  status: number;
  headers: [string, string][];
  /** The body as the cluster sent it (so JSON keeps Elasticsearch's key order); empty for HEAD. */
  body: string;
  /** The body is JSON. */
  json: boolean;
  took_ms: number;
  truncated: boolean;
}

export interface SearchUsage {
  cluster_id: string;
  days: number;
  hours: number;
  loaded_seconds: number;
  loaded_gib_hours: number;
  requests: number;
  peak_loaded_bytes: number;
  stored_gib_months: number;
  stored_bytes: number;
  /** CPU seconds the node's embedding model (E5) spent on the cluster's inputs. */
  inference_cpu_seconds: number;
  /** CPU seconds its requests took on the node (searches, aggregations, ES|QL, scripts, bulk). */
  request_cpu_seconds: number;
  /** This UTC month's cost so far (what the spend cap is held to). */
  month_usd: number;
  /** Provider tokens of chat answers and completions (the provider bills them, not roll). */
  input_tokens: number;
  output_tokens: number;
  cost: {
    memory_usd: number;
    requests_usd: number;
    request_cpu_usd: number;
    inference_usd: number;
    storage_usd: number;
    total_usd: number;
    elastic_cloud_usd: number;
    /** null: more data than Elastic's published examples. */
    elastic_serverless_usd: number | null;
    opensearch_service_usd: number;
    opensearch_serverless_usd: number;
  };
}

/** `GET /v1/search/usage`: the sums over the clusters the caller reaches, and each one's. */
export interface SearchUsageAll {
  days: number;
  /** null for a scoped token (the gate narrowed `clusters` after the sums): sum the rows. */
  total: {
    requests: number;
    request_cpu_seconds: number;
    inference_cpu_seconds: number;
    loaded_gib_hours: number;
    stored_gib_months: number;
    stored_bytes: number;
    cost_usd: number;
    month_usd: number;
  } | null;
  clusters: (Omit<SearchUsage, "days" | "hours"> & {
    name: string;
    spend_cap_usd: number | null;
    spend_capped_at: number | null;
    /** A deleted cluster whose usage still counts (kept for restoring, or `purged`). */
    deleted_at?: number;
    purged?: boolean;
  })[];
}

/** What an API key may do: `data` is an app's role (every index, templates, pipelines and
 * lifecycle policies, no security); `admin` is everything the cluster's own user may do. */
/** `otel`: an OpenTelemetry Collector's key for the OTLP intake (OTel's data streams, write only). */
/** `read`: searches and reads its indexes. `append`: adds documents to the indexes it names, and
 * can't read them (not on an OpenSearch-flavor cluster, nor is `otel`). */
export type KeyAccess = "data" | "admin" | "otel" | "read" | "append";

/** A new API key (`POST …/keys`), shown once: `api_key` for `Authorization: ApiKey …`, or on an
 * OpenSearch-flavor cluster an internal user's `username` and `password`. */
export interface NewSearchKey {
  id: string;
  name: string;
  api_key?: string;
  username?: string;
  password?: string;
  url: string;
  expires_at?: number;
}

/** A key as the cluster lists it (`GET /_security/api_key`). */
export interface SearchKeyInfo {
  id: string;
  name: string | null;
  creation: number;
  expiration?: number;
  invalidated: boolean;
  role_descriptors?: Record<string, unknown>;
}

/** One key of `GET …/keys`: what it may do and whom it's for, never its secret. */
export interface SearchLogin {
  id: string;
  name: string;
  /** `limited`: a role somebody wrote themselves. */
  access: KeyAccess | "limited";
  /** Names or patterns; null: every index. Left out: nobody could say. */
  indices?: string[] | null;
  created_at: number | null;
  expires_at: number | null;
  /** What roll made it for: a linked app, a project's logs, roll secrets, another search's link. Null: somebody made it. */
  made_for: "app" | "logs" | "secrets" | "search" | null;
  /** The app's service, where the key says it. */
  service: string | null;
}
/** `GET /v1/search/clusters/{id}/keys`: what signs in to it besides its own user. */
export interface SearchSignsIn {
  keys: SearchLogin[];
  /** Those with a password in the cluster itself. Null: this server can't say. */
  users: { name: string; roles: string[] }[] | null;
  /** The keys of pages. Left out: they're asked for by themselves. */
  browser_keys?: BrowserKey[];
  /** What else lets somebody in. */
  others?: { kind: "service_token" | "realm"; name: string }[];
}

/** `POST …/connectors/roll-stream`'s body (docs/search/README.md, the roll API's table). */
export interface StreamLinkSpec {
  stream: string;
  topic: string;
  index_name?: string;
  id?: string;
  name?: string;
  start?: "earliest" | "latest";
  id_from?: "offset" | "key";
  interval?: string;
}

/** `POST …/connectors/roll-postgres`'s body (docs/search/README.md, the roll API's table). */
export interface PostgresLinkSpec {
  /** The roll Postgres project, by id or name. */
  project: string;
  branch?: string;
  schema?: string;
  /** A table, or `query` (one SELECT, which needs `key_column`). */
  table?: string;
  query?: string;
  key_column?: string | string[];
  incremental_column?: string;
  index_name?: string;
  id?: string;
  name?: string;
  /** Quartz crons: incremental syncs (every 15 minutes by default) and full ones (daily). */
  interval?: string;
  full_interval?: string;
}

/** What a roll Postgres link is doing (docs/search/architecture.md, "roll Postgres", "Live state"). */
export type PostgresLinkState = "copying" | "syncing" | "synced" | "lagging" | "paused" | "failed" | "pending";

/** A link's live state on its cluster's status (`status.connectors`), and in a `search.connector.state` event. */
export interface ConnectorLiveState {
  connector: string;
  state: PostgresLinkState;
  indexed: number | null;
  error: string | null;
  last_synced: number | null;
  every_ms: number | null;
  /** Rows its newest sync left out for a NULL key. */
  null_keys: number;
}

/** A connector fed from roll Postgres, as `…/connectors/roll-postgres` answers it. */
export interface PostgresLink {
  id: string;
  name: string | null;
  index_name: string;
  project: string | null;
  branch: string | null;
  schema: string | null;
  table: string | null;
  query: string | null;
  key_column: string | null;
  incremental_column: string | null;
  paused: boolean;
  schedule: { incremental: { enabled: boolean; interval: string | null }; full: { enabled: boolean; interval: string | null } };
  status: string | null;
  last_sync_status: string | null;
  last_sync_error: string | null;
  last_synced: string | null;
  last_indexed_document_count: number | null;
  last_deleted_document_count: number | null;
  /** Only on one link's answer: what it's doing now, and its count so far while it reads. */
  state?: PostgresLinkState;
  indexed?: number | null;
  null_keys?: number;
  /** Only on one link's answer: its newest job. */
  last_job?: {
    id: string;
    job_type: "full" | "incremental";
    status: string;
    error: string | null;
    created_at: string | null;
    started_at: string | null;
    completed_at: string | null;
    indexed_document_count: number | null;
    deleted_document_count: number | null;
    total_document_count: number | null;
  } | null;
}

/** One URL through the web crawler's path (`POST …/crawl-test`): what a crawl would do with it. */
export interface CrawlTest {
  url: string;
  /** `allowed`, or why the URL would be skipped (`crawl_rule`, `robots_disallowed`, `out_of_domain`…). */
  verdict: string;
  rule?: string;
  robots?: { origin: string; read: "ok" | "missing" | "unreachable"; allows: boolean; crawl_delay: number | null };
  redirects?: { from: string; status: number; to: string; verdict: string }[];
  status?: number;
  content_type?: string;
  error?: string;
  indexed?: boolean;
  reason?: string;
  noindex?: boolean;
  nofollow?: boolean;
  canonical?: string;
  document?: { id?: string; url?: string; title?: string; body?: string; meta_description?: string; headings?: string[] };
  links?: { url: string; verdict: string }[];
  links_not_shown?: number;
  /** With a connector on the docs preset: the page's first section records, and how many it makes. */
  records?: { url: string; anchor?: string; type: string; hierarchy: Record<string, string | null>; content?: string }[];
  record_count?: number;
}

/** A Discover view as a saved search keeps it (the control plane checks its shape and sizes). */
export interface SavedSpec {
  view: string;
  time_field: string | null;
  mode: "kql" | "esql" | "dql" | "ppl";
  query: string;
  /** Filter pills (`DiscoverFilter`); at most 50. */
  filters: { field: string; value: string | number | boolean; negate: boolean }[];
  range: { last: string | null } | { gte: number; lt: number };
  columns: string[];
  sort: { column: string; field: string; order: "asc" | "desc" } | null;
}

/** One of a cluster's saved searches as the list has it: its name and what it's a view of, not
 * the whole spec (`savedSearch` reads that). */
export interface SavedSearchSummary {
  id: string;
  name: string;
  view: string;
  mode: SavedSpec["mode"];
  made_by: string | null;
  updated_by: string | null;
  created_at: number;
  updated_at: number;
}

/** One of a cluster's saved searches. */
export interface SavedSearch extends SavedSearchSummary {
  search: SavedSpec;
}

/**
 * A domain or origin the cluster's owner verified (or started verifying) for the crawler's higher
 * limits: a domain by a DNS TXT record (every origin on it), an origin by the file it serves
 * itself (that origin alone).
 */
export type SiteVerification = {
  site: string;
  status: "pending" | "verified" | "lapsed";
  error: string | null;
  verified_at: number | null;
  checked_at: number | null;
  next_check_at: number | null;
} & ({ kind: "domain"; dns: { name: string; type: "TXT"; value: string } } | { kind: "origin"; file: { url: string; content: string } });

/** The role `access: "data"` keys carry (search-control's `link_role`). */
export const DATA_ROLE = "roll_link";

/** An export's streams (`crates/search-control/src/exports.rs`). */
export const EXPORT_STREAMS = ["metrics", "slowlog", "audit"] as const;
export type ExportStream = (typeof EXPORT_STREAMS)[number];

/** How a target's batches are written: OTLP/HTTP JSON, or OTLP/HTTP protobuf for an intake that takes only that. */
export const EXPORT_ENCODINGS = ["json", "protobuf"] as const;
export type ExportEncoding = (typeof EXPORT_ENCODINGS)[number];

/** One stream of an export; times are Unix ms. `error`: a batch is held and tried again at `retry_at`. */
export interface SearchExportStream {
  state: "new" | "ok" | "partial" | "error" | "paused";
  last_success_at: number | null;
  last_error: string | null;
  last_error_at: number | null;
  failures: number;
  retry_at: number | null;
  records: number;
  bytes: number;
  rejected: number;
}

/** One target of a cluster's push over OTLP/HTTP. Header values are never answered: `headers` holds their names. */
export interface SearchExport {
  /** a-z, 0-9 and -; `default` is the one an export set before targets became. */
  name: string;
  /** `failing`: a stream holds a batch; `paused`: whoever set it may no longer administer the cluster. */
  status: "ok" | "failing" | "paused";
  paused: string | null;
  /** The collector's origin and path (never its query). */
  url: string;
  /** `url` is one signal's endpoint, used as is (no /v1/metrics or /v1/logs added). */
  exact: boolean;
  /** How its batches are written. Absent from a rolld before encodings, which sends JSON. */
  encoding?: ExportEncoding;
  headers: string[];
  streams: Partial<Record<ExportStream, SearchExportStream>>;
  made_by: string;
  created_at: number;
  updated_at: number;
  test: { asked_at: number; state: "queued" } | { at: number; ok: boolean; error?: string } | null;
}

/** `GET …/export`: every target, and `export`, the one `?target=` names (default `default`). */
export interface SearchExports {
  export: SearchExport | null;
  /** Targets besides `export`. */
  other_targets: number;
  targets: SearchExport[];
  max_targets: number;
}

/** A cluster's default target, the one a call naming none acts on. */
export const DEFAULT_EXPORT_TARGET = "default";

/** Why a target name won't do (the API's rule: 1 to 32 of a-z, 0-9 and -, not starting with -), or null. */
export function exportTargetNameError(name: string): string | null {
  return /^[a-z0-9][a-z0-9-]{0,31}$/.test(name) ? null : "A name is 1 to 32 of a-z, 0-9 and -, not starting with -.";
}

/** Why streams won't go to a URL used as is, or null: it is one signal's endpoint, so metrics alone or the logs. */
export function exactStreamsError(exact: boolean, streams: readonly ExportStream[]): string | null {
  return exact && streams.includes("metrics") && streams.some((s) => s !== "metrics")
    ? "A URL used as is takes one signal: metrics alone, or the slow log and audit log. Add another target for the other."
    : null;
}

const target = (name: string) => `?target=${encodeURIComponent(name)}`;

export interface SearchExportBody {
  url: string;
  /** `url` is used as is: the streams are then metrics alone, or slowlog and/or audit. Left out on a change: the target's stays. */
  exact?: boolean;
  /** Replaces every header; `{}` sends none. Left out: the ones it has stay (same collector only). */
  headers?: Record<string, string>;
  streams?: ExportStream[];
  /** Left out on a change: the target's stays (a new one's is `json`). */
  encoding?: ExportEncoding;
}

/** `skipped`: records the collector never gets (`null`: an audit object that wouldn't read, skipped unread). */
export interface SearchExportSkip {
  target: string;
  stream: ExportStream;
  skipped: number | null;
  through: unknown;
}

export { clustersApi, formatCount } from "./search-clusters";

export const searchApi = {
  ...clustersApi,
  info: () => call<SearchInfo>("GET", "/v1/search"),
  get: (id: string) => call<SearchCluster>("GET", cl(id)),
  /** `backups`: the daily backup policy, for one that has none (409: it has one). */
  update: (id: string, settings: SearchClusterPatch & { backups?: true }) => call<SearchCluster>("PATCH", cl(id), settings),
  remove: (id: string) => call<{ deleted: string; name: string }>("DELETE", cl(id)),
  deleted: () => call<DeletedSearchCluster[]>("GET", "/v1/search/clusters?deleted=true"),
  /** Without `name` it comes back under its own (409 when another cluster took it). */
  restore: (id: string, name?: string) => call<SearchCluster>("POST", `${cl(id)}/restore`, name ? { name } : {}),
  /** The daily copies and what each holds, from the cluster's stored state: a sleeping one sleeps on. */
  backups: (id: string) => call<{ backups: SearchBackup[] }>("GET", `${cl(id)}/backups`).then((r) => r.backups),
  /** One index or data stream back beside what's there, never over it (409 when `as` is taken). Answered at once, and the same again while it runs; `restores` says how it went. */
  bringBack: (id: string, backup: string, index: string, as: string) => call<SearchRestore>("POST", `${cl(id)}/backups/${encodeURIComponent(backup)}/restore`, { index, as }),
  restores: (id: string) => call<{ restores: SearchRestore[] }>("GET", `${cl(id)}/backups/restores`).then((r) => r.restores),
  reset: resetCluster,
  branch: (id: string, name: string, at?: number) => call<SearchCluster>("POST", `${cl(id)}/branches`, { name, at }),
  rotatePassword: (id: string) => call<SearchCluster>("POST", `${cl(id)}/password`, {}),
  unload: (id: string) => call<{ unloaded: boolean }>("POST", `${cl(id)}/unload`, {}),
  indices: (id: string) => call<SearchIndex[]>("GET", `${cl(id)}/indices`),
  /** A string body is sent as is (the control plane passes it through byte for byte). */
  request: (id: string, method: string, path: string, body?: unknown) =>
    call<ConsoleResponse>("POST", `${cl(id)}/request`, { method, path, body }).catch((e) => Promise.reject(unheard(e, method === "GET" || method === "HEAD" || READS.test(path)))),
  /** Usage summed over every cluster the caller reaches, with each cluster's own. */
  usageAll: (days = 30) => call<SearchUsageAll>("GET", `/v1/search/usage?days=${days}`),
  metrics: (id: string, range: MetricsRange) => call<SearchMetrics>("GET", `${cl(id)}/metrics?range=${range}`),
  slowlog: (id: string) => call<SearchSlowLog>("GET", `${cl(id)}/slowlog`),
  /** Health alert rules with their state (`docs/search/README.md`, "Health alerts"). */
  alerts: (id: string) => call<{ rules: AlertRule[] }>("GET", `${cl(id)}/alerts`),
  /** Queues a test delivery to each of the rule's targets. */
  testAlert: (id: string, rule: string) => call<{ queued: string[] }>("POST", `${cl(id)}/alerts/${encodeURIComponent(rule)}/test`, {}),
  /** A rule (at most 20 a cluster): 400 for a private address or a bad window, 409 past 20. */
  createAlert: (id: string, body: { name?: string; metric: AlertRule["metric"]; op: AlertRule["op"]; threshold: number; window?: string; targets: ({ type: "webhook"; url: string; secret: string } | { type: "slack" | "discord"; install: string; channel: string })[] }) =>
    call<AlertRule>("POST", `${cl(id)}/alerts`, body),
  /** Drops what the rule still owed. */
  deleteAlert: (id: string, rule: string) => call<null>("DELETE", `${cl(id)}/alerts/${encodeURIComponent(rule)}`),
  alertDeliveries: (id: string, rule: string) => call<{ deliveries: AlertDelivery[] }>("GET", `${cl(id)}/alerts/${encodeURIComponent(rule)}/deliveries`),
  /** The cluster's OTLP export targets with each stream's state (docs/search/guides/metrics-prometheus-datadog.md, "Push over OTLP"). */
  export: (id: string) => call<SearchExports>("GET", `${cl(id)}/export`),
  /** Sets or adds target `name` (409 past `max_targets`). Without `headers` the ones it has stay, on the same collector only (scheme, host and port): another one answers 400. */
  setExport: (id: string, name: string, body: SearchExportBody) => call<SearchExports & { export: SearchExport }>("PUT", `${cl(id)}/export${target(name)}`, body),
  deleteExport: (id: string, name: string) => call<null>("DELETE", `${cl(id)}/export${target(name)}`),
  /** Queues one test record to the target's collector; its `test` says how it went (409 within 30 s of the last). */
  testExport: (id: string, name: string) => call<{ queued: boolean; asked_at: number }>("POST", `${cl(id)}/export/test${target(name)}`, {}),
  /** Moves a target's stream past the batch its collector refuses, which the collector then never gets. */
  skipExport: (id: string, name: string, stream: ExportStream) => call<SearchExportSkip>("POST", `${cl(id)}/export/streams/${stream}/skip${target(name)}`, {}),
  /** The cluster's Prometheus (OpenMetrics) scrape target, read with a token that may read it. */
  prometheusUrl: (id: string) => `${ROLL_API}${cl(id)}/metrics/prometheus`,
  analytics: (id: string, index: string | null, range: AnalyticsRange) => call<SearchAnalytics>("GET", `${cl(id)}/analytics?${analyticsQuery(index, range)}`),
  /** One or two search configurations scored against judged queries (`_rank_eval`) on an index. */
  evaluate: (id: string, index: string, body: ({ judgments: Judgment[] } | { judgments_list: string }) & { configurations: EvalConfiguration[]; metric?: unknown }) =>
    call<Evaluation>("POST", `${cl(id)}/indices/${encodeURIComponent(index)}/evaluate`, body),
  /** The cluster's stored judgment lists (indices `roll-judgments-<name>`). */
  judgmentLists: (id: string) => call<{ lists: JudgmentList[] }>("GET", `${cl(id)}/judgments`),
  /** Makes or replaces a stored judgment list with these judged queries. */
  putJudgmentList: (id: string, name: string, judgments: Judgment[], source: "manual" | "import" = "manual") =>
    call<JudgmentList>("PUT", `${cl(id)}/judgments/${encodeURIComponent(name)}`, { judgments, source }),
  /** Makes or replaces a stored judgment list from an index's click analytics (COEC). */
  judgmentsFromClicks: (id: string, name: string, body: { index: string; min_searches?: number; max_rank?: number; days?: number }) =>
    call<JudgmentList>("POST", `${cl(id)}/judgments/${encodeURIComponent(name)}/_from_clicks`, body),
  deleteJudgmentList: (id: string, name: string) => call<{ deleted: string }>("DELETE", `${cl(id)}/judgments/${encodeURIComponent(name)}`),
  /** An index's query suggestions: settings, last build, heaviest suggestions (never wakes the cluster). */
  suggestions: (id: string, index: string) => call<SuggestionsStatus>("GET", `${cl(id)}/indices/${encodeURIComponent(index)}/suggestions`),
  /** An index made with a preset (`app`: no mapping to write) and its search application. */
  createPresetIndex: (id: string, index: string, preset: "app") =>
    call<{ preset: string; index: string; application: string; search: string }>("POST", `${cl(id)}/indices/${encodeURIComponent(index)}/preset`, { preset }),
  rebuildSuggestions: (id: string, index: string) => call<SuggestionsStatus>("POST", `${cl(id)}/indices/${encodeURIComponent(index)}/suggestions/rebuild`, {}),
  /** `indices`: names or patterns it reaches (every index without them; not with `admin` or `otel`). */
  createKey: (id: string, name: string, access: KeyAccess, expiresInS?: number, indices?: string[]) =>
    call<NewSearchKey>("POST", `${cl(id)}/keys`, { name, access, expires_in_s: expiresInS, indices }),
  /** What signs in to it with a login of its own, never a secret, and without waking it. A server before it answers 404 or 405. */
  signsIn: (id: string) => call<SearchSignsIn>("GET", `${cl(id)}/keys`),
  revokeKey: (id: string, key: string) => call<null>("DELETE", `${cl(id)}/keys/${encodeURIComponent(key)}`),
  browserKeys: (id: string) => call<{ keys: BrowserKey[] }>("GET", `${cl(id)}/browser-keys`),
  createBrowserKey: (id: string, k: BrowserKeyRequest) => call<NewBrowserKey>("POST", `${cl(id)}/browser-keys`, k),
  revokeBrowserKey: (id: string, key: string) => call<null>("DELETE", `${cl(id)}/browser-keys/${encodeURIComponent(key)}`),
  rotateBrowserKeySecret: (id: string, key: string) => call<RotatedSigningSecret>("POST", `${cl(id)}/browser-keys/${encodeURIComponent(key)}/rotate`),
  browserKeyUsage: (id: string, key: string, window: BrowserUsageWindow) =>
    call<BrowserKeyUsage>("GET", `${cl(id)}/browser-keys/${encodeURIComponent(key)}/usage?window=${window}`),
  /** One URL through the web crawler's path, writing nothing (with a connector's configuration, or none). */
  crawlTest: (id: string, url: string, connector?: string) => call<CrawlTest>("POST", `${cl(id)}/crawl-test`, { url, connector }),
  /** A roll stream's topic into an index (docs/search/guides/roll-streams.md): the new connector. */
  linkStream: (id: string, link: StreamLinkSpec) => call<{ id: string }>("POST", `${cl(id)}/connectors/roll-stream`, link),
  /** A roll Postgres table or query into an index (docs/search/architecture.md, "roll Postgres"). */
  linkPostgres: (id: string, link: PostgresLinkSpec) => call<PostgresLink>("POST", `${cl(id)}/connectors/roll-postgres`, link),
  postgresLinks: (id: string) => call<{ connectors: PostgresLink[] }>("GET", `${cl(id)}/connectors/roll-postgres`),
  postgresLink: (id: string, connector: string) => call<PostgresLink>("GET", `${cl(id)}/connectors/roll-postgres/${encodeURIComponent(connector)}`),
  pausePostgresLink: (id: string, connector: string) => call<PostgresLink>("POST", `${cl(id)}/connectors/roll-postgres/${encodeURIComponent(connector)}/pause`, {}),
  resumePostgresLink: (id: string, connector: string) => call<PostgresLink>("POST", `${cl(id)}/connectors/roll-postgres/${encodeURIComponent(connector)}/resume`, {}),
  unlinkPostgres: (id: string, connector: string) => call<{ deleted: boolean; role_dropped: boolean }>("DELETE", `${cl(id)}/connectors/roll-postgres/${encodeURIComponent(connector)}`),
  siteVerifications: (id: string) => call<{ verifications: SiteVerification[] }>("GET", `${cl(id)}/site-verifications`),
  /** Discover's saved searches (docs/search/README.md, the roll API's `saved-searches` rows): the cluster's, by name. */
  savedSearches: (id: string) => call<{ saved_searches: SavedSearchSummary[] }>("GET", `${cl(id)}/saved-searches`),
  savedSearch: (id: string, saved: string) => call<SavedSearch>("GET", `${cl(id)}/saved-searches/${encodeURIComponent(saved)}`),
  saveSearch: (id: string, name: string, search: SavedSpec) => call<SavedSearch>("POST", `${cl(id)}/saved-searches`, { name, search }),
  updateSavedSearch: (id: string, saved: string, change: { name?: string; search?: SavedSpec }) =>
    call<SavedSearch>("PUT", `${cl(id)}/saved-searches/${encodeURIComponent(saved)}`, change),
  deleteSavedSearch: (id: string, saved: string) => call<null>("DELETE", `${cl(id)}/saved-searches/${encodeURIComponent(saved)}`),
  /** Starts verifying a domain (by DNS) or one origin (by its file). */
  verifySite: (id: string, what: { domain: string } | { origin: string }) => call<SiteVerification>("POST", `${cl(id)}/site-verifications`, what),
  checkSite: (id: string, site: string) => call<SiteVerification>("POST", `${cl(id)}/site-verifications/${encodeURIComponent(site)}/check`, {}),
  /** The remote clusters roll holds credentials for (never wakes the cluster, never the key). */
  remotes: (id: string) => call<{ remotes: RemoteLink[] }>("GET", `${cl(id)}/remotes`),
  /** Links another of the person's clusters as remote `alias` (roll makes its cross-cluster key). */
  linkRemote: (id: string, alias: string, body: LinkBody) => call<unknown>("PUT", `${cl(id)}/remotes/${encodeURIComponent(alias)}`, body),
  /** Unlinks it: its settings and credentials go, a key roll made is revoked. */
  unlinkRemote: (id: string, alias: string) => call<null>("DELETE", `${cl(id)}/remotes/${encodeURIComponent(alias)}`),
  /** The endpoints whose key comes from a roll secret, and the projects whose secrets may key one. */
  inferenceSecrets: (id: string) => call<InferenceSecrets>("GET", `${cl(id)}/inference/secrets`),
  /** An endpoint keyed by a roll secret: `config` is the `_inference` body without `api_key`. */
  createInferenceFromSecret: (id: string, e: NewInferenceFromSecret) =>
    call<{ endpoint: unknown; binding: InferenceBinding }>("POST", `${cl(id)}/inference/secrets`, e),
  /** The cluster's security audit log, newest first (never wakes it). `from`/`to`: Unix ms; `actor`: only what they did through roll. */
  audit: (id: string, q: { from?: number; to?: number; event?: string; actor?: string; size?: number } = {}) => {
    const params = new URLSearchParams();
    for (const [k, v] of Object.entries(q)) if (v !== undefined && v !== "") params.set(k, String(v));
    const qs = params.toString();
    return call<AuditPage>("GET", `${cl(id)}/audit${qs ? `?${qs}` : ""}`);
  },
};

/** An inference endpoint whose key follows a roll secret (a `search-inference` sync). */
export interface InferenceBinding {
  endpoint: string;
  project: string;
  environment: string;
  path: string;
  key: string;
  /** The sync (roll secrets' `…/syncs/{id}`: run it to push the key now, delete it to stop). */
  sync: string;
  status: "pending" | "ok" | "error";
  error: string | null;
  last_synced_at: number | null;
  /** When the sync was made (Unix ms): branches copied since hold the key, and no sync follows them. */
  bound_at: number;
}

export interface InferenceSecrets {
  /** The projects whose canvas holds the cluster (and stands for it) that the caller may read. */
  projects: { id: string; name: string }[];
  bindings: InferenceBinding[];
}

export interface NewInferenceFromSecret {
  inference_id: string;
  task_type?: string;
  config: Record<string, unknown>;
  secret: { project?: string; environment: string; path?: string; key: string };
}

/**
 * An Elasticsearch error body's reason (`error.reason`, or the first root cause's), followed by
 * the innermost `caused_by` reason when the outer one doesn't already say it: a parse failure's
 * outer reason is a generic wrapper ("Failed to build [query_rule] …") and the cause is the news.
 */
export function esReason(body: unknown, status: number): string {
  const e = (body as { error?: unknown } | null)?.error;
  if (typeof e === "string") return e;
  if (e && typeof e === "object") {
    type Cause = { type?: string; reason?: string; caused_by?: Cause };
    const o = e as Cause & { root_cause?: Cause[] };
    // "all shards failed" says nothing of what was wrong. What the first shard said does.
    const first = o.root_cause?.[0];
    if (o.reason === "all shards failed" && first?.reason && first.reason !== o.reason) return esReason({ error: { ...first, caused_by: first.caused_by ?? o.caused_by } }, status);
    const reason = o.reason ?? o.root_cause?.[0]?.reason;
    let inner: Cause | undefined = o.caused_by;
    for (let i = 0; inner?.caused_by && i < 16; i++) inner = inner.caused_by;
    const cause = inner?.reason && reason && !reason.includes(inner.reason) ? `: ${inner.reason}` : "";
    if (reason) return (o.type ? `${o.type}: ${reason}` : reason) + cause;
  }
  return `HTTP ${status}`;
}

/**
 * One REST request through the console: the response parsed as JSON, and its text (for what
 * must stay exact: `_source`, numbers beyond 2^53). Throws Elasticsearch's reason on 4xx/5xx.
 * A string body is sent byte for byte; anything else is encoded with `JSON.stringify`.
 */
export async function esRaw<T = unknown>(id: string, method: Method, path: string, body?: unknown): Promise<{ value: T; text: string }> {
  const route = perIndexRoute(method, path);
  const r = route ? await perIndexCall(id, route, body) : await searchApi.request(id, method, path, body);
  let parsed: unknown = null;
  if (r.body) {
    try {
      parsed = JSON.parse(r.body);
    } catch {
      parsed = r.body;
    }
  }
  if (r.status >= 400) throw new Error(esReason(parsed, r.status));
  return { value: parsed as T, text: r.body };
}

/**
 * The per-index control-plane route an Elasticsearch request maps onto, or `null` when it has
 * none (cluster APIs, which take the console). `path` is as the console takes it: an encoded
 * index first, then the API, then the query string (passed through).
 */
export function perIndexRoute(method: string, path: string): { method: string; path: string } | null {
  const [pathname, query] = path.split("?", 2);
  const seg = pathname.split("/").filter(Boolean);
  const index = seg[0];
  if (!index || index.startsWith("_")) return null;
  const q = query ? `?${query}` : "";
  const at = (rest: string, m = method) => ({ method: m, path: `/indices/${index}${rest}${q}` });
  const [api, id, extra] = [seg[1], seg[2], seg[3]];
  if (extra !== undefined) return null;
  if (api === undefined) return ["GET", "PUT", "DELETE"].includes(method) ? at("") : null;
  if (id !== undefined) return api === "_doc" && ["GET", "PUT", "DELETE"].includes(method) ? at(`/docs/${id}`) : null;
  switch (api) {
    case "_doc":
      return method === "POST" ? at("/docs") : null;
    case "_mapping":
      return method === "GET" || method === "PUT" ? at("/mapping") : null;
    case "_settings":
      return method === "GET" ? at("/settings") : null;
    case "_refresh":
      return method === "POST" ? at("/refresh") : null;
    case "_analyze":
      return method === "GET" || method === "POST" ? at("/analyze", "POST") : null;
    case "_search":
      return method === "GET" || method === "POST" ? at("/search", "POST") : null;
    case "_bulk":
      return method === "POST" ? at("/bulk") : null;
    case "_delete_by_query":
      return method === "POST" ? at("/delete_by_query") : null;
    default:
      return null;
  }
}

/** A per-index route's answer as Elasticsearch gave it: status and exact text. */
async function perIndexCall(id: string, route: { method: string; path: string }, body?: unknown): Promise<{ status: number; body: string }> {
  const text = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
  const ndjson = route.path.includes("/bulk");
  const headers = { ...(apiHeaders(text) ?? {}), ...(text !== undefined ? { "content-type": ndjson ? "application/x-ndjson" : "application/json" } : {}) };
  const res = await fetch(apiUrl(`/v1/search/clusters/${encodeURIComponent(id)}${route.path}`), withSession({ method: route.method, headers, body: text, cache: "no-store" }));
  onApiStatus(res.status);
  return { status: res.status, body: await res.text() };
}

/**
 * A streaming REST request through the console (`_inference/…/_stream`): the control plane passes
 * the cluster's server-sent events through as they come (`text/event-stream`), and each piece of
 * text goes to `onText` as it arrives. An error the cluster answered before streaming comes in the
 * console's JSON envelope and throws its reason. `signal` aborts the request, which closes the
 * cluster's upstream call too.
 */
export async function esStream(id: string, req: { method: string; path: string; body: string }, onText: (text: string) => void, signal?: AbortSignal): Promise<void> {
  const payload = JSON.stringify({ method: req.method, path: req.path, body: JSON.parse(req.body) });
  const res = await fetch(apiUrl(`/v1/search/clusters/${encodeURIComponent(id)}/request`), withSession({ method: "POST", headers: apiHeaders(payload), body: payload, cache: "no-store", signal }));
  onApiStatus(res.status);
  const type = res.headers.get("content-type") ?? "";
  if (type.startsWith("text/event-stream") && res.body) {
    const reader = res.body.getReader();
    const decoder = new TextDecoder();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      onText(decoder.decode(value, { stream: true }));
    }
    onText(decoder.decode());
    return;
  }
  const text = await res.text();
  let envelope: ConsoleResponse | null = null;
  try {
    envelope = JSON.parse(text) as ConsoleResponse;
  } catch {
    // Not the console's envelope: a control-plane error.
  }
  if (!res.ok || !envelope) {
    const err = (() => {
      try {
        return JSON.parse(text) as { error?: string };
      } catch {
        return null;
      }
    })();
    throw new Error(err?.error ?? `HTTP ${res.status}`);
  }
  if (envelope.status >= 400) {
    let parsed: unknown = envelope.body;
    try {
      parsed = JSON.parse(envelope.body);
    } catch {
      // Plain text.
    }
    throw new Error(esReason(parsed, envelope.status));
  }
  // A node that answered the stream whole: the same events, at once.
  onText(envelope.body);
}

/** [`esRaw`]'s parsed response. */
export async function esJson<T = unknown>(id: string, method: Method, path: string, body?: unknown): Promise<T> {
  return (await esRaw<T>(id, method, path, body)).value;
}

/** An index name as a path segment. */
export const indexPath = (index: string) => `/${encodeURIComponent(index)}`;

/** Same rule as the control plane: a DNS label (it is the Basic auth user and the host label). */
export const NAME_RE = /^[a-z](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
export const NAME_HINT = "1–63 lowercase letters, digits or -, starting with a letter.";

export const IDLE_OPTIONS = [
  { label: "1 min", value: 60 },
  { label: "5 min", value: 300 },
  { label: "15 min", value: 900 },
  { label: "1 hour", value: 3600 },
  { label: "Always loaded", value: 0 },
];

export const IN_FLIGHT_STEPS = [4, 8, 16, 32, 64, 128, 256, 512];
export const BODY_MB_STEPS = [1, 10, 50, 100, 200, 500, 1024];

/** What only answers, though it's asked with a POST. */
const READS = /\/_(m?search|count|mget|field_caps|analyze|explain|validate|rank_eval|m?termvectors|render|search_shards|terms_enum|sql|query|eql)\b/;
export const METHODS = ["GET", "POST", "PUT", "DELETE", "HEAD"] as const;
export type Method = (typeof METHODS)[number];

export function formatDuration(s: number) {
  if (s === 0) return "0s";
  if (s % 86_400 === 0) return `${s / 86_400}d`;
  if (s % 3600 === 0) return `${s / 3600}h`;
  if (s % 60 === 0) return `${s / 60}m`;
  return `${s}s`;
}

/** A window such as the deleted-cluster retention: whole days in words ("7 days"). */
export function formatWindow(s: number) {
  if (s > 0 && s % 86_400 === 0) {
    const d = s / 86_400;
    return `${d} day${d === 1 ? "" : "s"}`;
  }
  return formatDuration(s);
}

/** The URL with credentials embedded (`http://user:password@host:port`). */
export function urlWithPassword(url: string, user: string, password: string) {
  const i = url.indexOf("://");
  if (i < 0) return url;
  return `${url.slice(0, i + 3)}${encodeURIComponent(user)}:${encodeURIComponent(password)}@${url.slice(i + 3)}`;
}
