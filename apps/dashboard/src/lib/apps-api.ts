/**
 * Client for roll apps (`crates/apps-control`, `/v1/apps`): the contract is docs/apps/http-api.md,
 * and the types below are its "Shapes". Change both together.
 */

import { operatorHeaders, withSession } from "./code-token";
import { readDotenv } from "./dotenv";
import { deployStatus, enc, env, PRODUCTION, qs, servicesApi, sshInfo, svc } from "./apps-services";
import { madeAnyway } from "./in-time";
import { noRoute } from "./not-open";
import { withReauth } from "./reauth";
import { ApiError, apiHeaders, call, onApiStatus, apiUrl, ROLL_API, Unreachable } from "./roll-api";

export { deployStatus, hostOf, instanceStateLabel, instanceTone, mainEnvironment, PRODUCTION, servicesApi, sourceLabel } from "./apps-services";
import { followScreen, streamSse, type ScreenHandlers } from "./sse";

// ── shapes (docs/apps/http-api.md) ──

export interface Prices {
  cpu_second: number;
  gb_second: number;
  egress_gb: number;
  build_minute: number;
  /** A GB-month stored: logs kept past the first week, build caches. */
  stored_gb_month: number;
}

/** Signing visitors in through a provider (`access.sso`): `@acme.com`, `ada@acme.com`, `org:acme` (GitHub), `group:eng@acme.com` (`sso`: the organisation's own provider, through roll's SSO connections). */
export interface Sso {
  provider: "github" | "google" | "sso";
  allow: string[];
}

/** An issuer whose CI tokens open a preview (`access.bypass_issuers`, roll previews' rule with its subject resolved). */
export interface BypassIssuer {
  issuer: string;
  audience: string;
  subject: string;
  claims?: Record<string, string>;
}

/** What a deploys list is narrowed to. */
export interface DeployFilter {
  status?: DeployStatus;
  actor?: string;
  q?: string;
}

/** One session in a sign-in-gated environment (`…/visitors`). */
export interface Visitor {
  id: string;
  /** A provider's verified email, or a roll person's id. */
  who: string;
  how: "github" | "google" | "sso" | "roll";
  /** The `access.sso` entry that let a provider's visitor in. */
  entry: string | null;
  since: number | null;
  until: number;
}

/** What an environment's last week says about a setting, and the body that acts on it. */
export interface Advice {
  kind: "memory" | "cpu" | "max_instances" | "min_instances";
  message: string;
  set: EnvironmentPut;
  saving_usd_month?: number;
}

/**
 * The reseal under the current deployment key (`GET /v1/apps/health`; docs/secrets.md, "Key
 * rotation"): `resealed` is `"all"` once nothing roll apps keeps needs the previous key.
 */
export interface AppsHealth {
  /** The current deployment key's id (a hash, never the key). */
  key: string;
  resealed: "all" | number;
  /** Values no key the node has opens. */
  unopened: number;
  finished_at: number | null;
  /** Preview databases open across every project, and this node's cap on them (an older node leaves it out). */
  template_previews?: { open: number; cap: number };
}

/**
 * roll apps' SSH listener (`GET /v1/apps/ssh`; docs/apps/README.md, "Plain SSH, scp and rsync"):
 * where people's own `ssh`, `scp`, `sftp` and `rsync` reach it (`host`, `port`, `known_hosts`: null
 * when it's off), and its host key to pin, the same on every node.
 */
export interface SshInfo {
  listening: boolean;
  host: string | null;
  port: number | null;
  /** The host key as an `authorized_keys`-style line: `ssh-ed25519 AAAA…`. */
  host_key: string;
  /** `SHA256:…`, as `ssh` prints it on first connecting. */
  fingerprint: string;
  known_hosts: string | null;
}

/** Where services may run (`GET /v1/apps/regions`; docs/apps/README.md, "Region"). */
export interface Region {
  id: string;
  /** "This server" for a node that names none. */
  name: string;
  default: boolean;
  available: boolean;
  /** As {@link Service}'s, for a project that has no app yet to say it. */
  link_access?: LinkKind[];
}

/**
 * The addresses services' outbound connections leave from (`GET /v1/apps/egress-ips`;
 * docs/apps/README.md, "Outbound IPs"), as the operator names them; none, with `note`, when unset.
 */
export interface EgressIps {
  ips: { address: string; region: string; family: "ipv4" | "ipv6" }[];
  /** They stay until an `apps.egress_ips.changed` says otherwise. */
  stable: boolean;
  source: "node" | "nat";
  note: string | null;
}

/** The plain `ssh` command for an environment (its service's id and the environment: a username that never changes). */
export function sshCommand(info: Pick<SshInfo, "host" | "port">, service: string, env: string, instance?: string): string | null {
  if (!info.host) return null;
  const user = [service, env, instance].filter(Boolean).join(".");
  return `ssh ${info.port && info.port !== 22 ? `-p ${info.port} ` : ""}${user}@${info.host}`;
}

/** What a service would cost at most (`POST /v1/apps/quote`), in US dollars at roll's prices. */
export interface Quote {
  instance_hour: number;
  idle_hour: number;
  /** The highest floor by the clock's hour, while it holds; null without one higher. */
  scheduled_idle_hour: number | null;
  month: { least: number; most: number };
  scales_to_zero: boolean;
  currency: "USD";
  note: string;
  prices: Prices;
}

export interface Overview {
  services: Service[];
  runtime: "docker" | "fargate";
  /** The node that answered, on Docker (null on Fargate). */
  node: NodeStatus | null;
  /** Where generated URLs live: `up.roll.site`, `apps.localhost`. */
  domain: string;
  prices: Prices;
}

export interface NodeStatus {
  /** `ROLL_APPS_DOCKER_RUNTIME` (`runsc`): customer containers' OCI runtime; null: the daemon's default. */
  oci_runtime: string | null;
  /** Whether a container on an instances' network gets data from 169.254.169.254, probed at start. */
  metadata_endpoint: "checking" | "blocked" | "reachable" | "unchecked";
}

export type Source =
  | { kind: "repo"; repo: string; root?: string }
  | { kind: "image"; image: string }
  /** `function`: a function from the dashboard (`lib/apps-function.ts`), its files edited on its Code tab. */
  | { kind: "upload"; function?: boolean }
  /** A public Git repository by URL: each deploy fetches its branch's head. */
  | { kind: "git"; url: string; root?: string };

export interface Build {
  builder: "auto" | "dockerfile" | "functions" | "buildpacks";
  dockerfile?: string;
  /** builder "buildpacks": its builder image (default Heroku's, pinned) and the image the app runs on. */
  builder_image?: string;
  run_image?: string;
  install?: string;
  build?: string;
  start?: string;
  /** A push deploys only when it changes a path these match (gitignore-style, from the repo's root). */
  watch?: string[];
  /** A single-page app (a page path with no file answers index.html); unset: detected. */
  spa?: boolean;
  /** Where a static build's files are (Netlify's publish directory): a Node app with one is served as a static site. */
  output?: string;
  /** The Dockerfile's stage to build (a multi-stage one whose last stage isn't what runs). */
  target?: string;
  /** System packages the generated Dockerfile installs (apt, or apk on Alpine): `ffmpeg`, `chromium`. */
  packages?: string[];
  /** The longest its build may take, seconds (60–21600, held to the node's own limit); unset: the node's. */
  timeout_s?: number;
  /** Its builder: small (2 vCPU, 4 GiB; default), medium (4, 8 GiB) or large (8, 16 GiB), minutes metered by size on the fleet. */
  size?: "small" | "medium" | "large";
  /** Submodules fetched into the tree (default: left out): a Git URL's, or a roll code repo's. */
  submodules?: boolean;
  /** The private roll code repos (owner/name) a roll code repo's submodules may come from. */
  submodule_repos?: string[];
  /** The language's OpenTelemetry agent (Node, Python, the JVM, .NET 8+), started while traces are on. */
  otel?: boolean;
  /** A Git URL service's Git LFS objects in place of their pointers (default: pointers as text). */
  lfs?: boolean;
}

export type ServiceType = "web" | "worker" | "cron";

/** One of `run.push`: a topic of a stream (`st_…`, on the project) delivered to one environment's path. */
export interface Push {
  stream: string;
  topic: string;
  group: string;
  path: string;
  /** Default production. */
  environment?: string;
  /** A topic of the same stream a record goes to after `max_attempts` (default 5) failed tries. */
  dead_letter?: string;
  max_attempts?: number;
  timeout_s?: number;
  /** Records POSTed at once, each from its own partitions (1–32, default 4). */
  max_in_flight?: number;
  /** `oidc`: each POST carries roll's OIDC token for the service instead of `CRON_SECRET`. */
  auth?: "oidc";
}

/** A push rule as it stands (`…/environments/{env}/push`), on the service's owner since it began delivering. */
export interface PushState extends Push {
  /** Records its group hasn't committed, every partition. */
  lag?: number;
  /** Why nothing is delivered. */
  off?: string;
  delivered: number;
  dead_lettered: number;
  last_delivered_at?: number;
  failing_since?: number;
  last_error?: string;
}

/** An alert on one of the app's own gauges: above or below a threshold for 1–5 minutes running. */
/** An alert on one route (a route group as Routes shows it, or a prefix `/api/*`), for one method or all; at most 10. */
export interface RouteAlert {
  route: string;
  method?: string;
  /** 5xx at or above this share of its requests in five minutes (0, off). */
  error_pct?: number;
  /** Its p95 at or above this (0, off). */
  p95_ms?: number;
}

export interface MetricAlert {
  name: string;
  above?: number;
  below?: number;
  minutes?: number;
  sum?: boolean;
}

/** `POST …/fetch`'s body: a request to the environment (GET / by default). */
export interface SendAsk {
  method?: string;
  /** On the environment, with its query. */
  path?: string;
  headers?: Record<string, string>;
  body?: string;
}

/** Its answer: every header (repeated ones joined), the body as text, at most 256 KiB. */
export interface SentAnswer {
  status: number;
  url: string;
  headers: Record<string, string>;
  body: string;
  truncated: boolean;
  took_ms: number;
}

export interface Run {
  type: ServiceType;
  port?: number;
  start?: string;
  /** Once per deploy before the switch (a migration); a non-zero exit fails the deploy. */
  pre_deploy?: string;
  /** Once before a preview environment is deleted (Heroku's `pr-predestroy`). */
  teardown?: string;
  /** Once in a preview environment after its first deploy goes live (Heroku's `postdeploy`), read from the default branch's head. */
  preview_seed?: string;
  /** Another service of the project (its name) this one goes live after: a push's deploy waits at `ready` for the leader's release of the same push. */
  release_after?: string;
  /** How long such a deploy waits for its leader (60–21600 s; 1800 when unset). */
  release_wait_s?: number;
  schedule?: string;
  /** The zone a cron schedule's fields are in (IANA); UTC when unset. */
  timezone?: string;
  timeout_s?: number;
  /** A cron service's failed run is tried again this many times (0–5). */
  retries?: number;
  min_instances: number;
  max_instances: number;
  concurrency: number;
  cpu: number;
  memory_mb: number;
  health_path?: string;
  health_timeout_s: number;
  /** Seconds between two health checks while running (2–300; unset 10). */
  health_every_s?: number;
  /** Failed checks in a row that replace an instance (1–10; unset 3). */
  health_failures?: number;
  /** A worker's health check: a shell command in its instance, healthy on exit 0. */
  health_command?: string;
  /** A replaced instance's time to finish: its requests, then SIGTERM, SIGKILL when it's up (1–300; unset 30). */
  drain_s?: number;
  /** A web service also scales on CPU: another instance while they average over this percent for a minute (10–100). */
  cpu_target?: number;
  /** 1–100: an instance over this percent of its CPU counts as busy and isn't put to sleep or scaled in. */
  busy_cpu?: number;
  /** A web service also scaled on its answers' p95 (50–60,000 ms). */
  latency_target_ms?: number;
  /** Audiences its instances may ask roll's OIDC issuer for, at ROLL_OIDC_URL (`?aud=`, the first by default). */
  oidc_audiences?: string[];
  /** And on memory: another while they average over this percent of their memory for a minute (10–100). */
  memory_target?: number;
  suspend_after_s: number;
  sleep_after_s: number;
  /** backups: how often (hours, 0: by hand only) and how many are kept; none: daily, seven. */
  volume?: { mount: string; size_gb: number; /** Every instance mounts it: many instances, overlapping deploys. */ shared?: boolean; backups?: { every_hours: number; keep: number } };
  /** Metric alerts (`alert.*` events), over five minutes; each 0 is off. */
  /** log_match: text its output holds log_count times in five minutes (alert.log). */
  alerts?: { memory_pct: number; error_pct: number; /** Set, it's judged instead of `slow_pct`. */ p95_ms: number; /** That share of ten minutes' requests, of at least 50, took longer than `slow_ms` to begin their answer (0 off). Not there: the server can't tell. */ slow_pct?: number; slow_ms?: number; capacity_pct?: number; log_match?: string; log_count?: number; cpu_pct?: number; metrics?: MetricAlert[]; /** The last hour against the same hour of the week over four weeks: alert.anomaly. */ anomaly?: boolean; /** One route's 5xx share or p95 over five minutes: alert.route. */ routes?: RouteAlert[] };
  /** Its service level objective: `objective`% of requests not 5xx (and of minutes under `latency_ms` at p95) over `window_days`; `alert.slo` when its budget burns fast. */
  slo?: Slo;
  /** Its own Prometheus endpoint, scraped every 15 s on each running instance (port: the app's own by default). */
  metrics?: { port?: number; path?: string };
  /** Counts of its own log lines as gauges (Cloud Logging's log-based metrics): each minute, the lines holding `pattern` (any case). At most ten. */
  log_metrics?: { name: string; pattern: string }[];
  /** A gradual rollout: the new deployment takes each percent of `steps` for `step_s`, rolled
   *  back by a 5xx share of `error_pct` or more (worse than the old one); no steps: at once. */
  rollout?: { steps: number[]; step_s: number; error_pct: number; /** Each step waits for a person once it passes. */ manual?: boolean; /** With run.slo: a step fails past this burn rate (default 14.4). */ slo_burn?: number; /** A step fails when the new deployment's p95 is this many percent above the old one's. */ p95_pct?: number; /** false: the old instances stop before the new ones start (two never run at once). */ overlap?: boolean; /** The environment's browser checks run against the new deployment's own URL before it takes requests; one that fails rolls it back. */ checks?: boolean };
  /** The app speaks HTTP/2 without TLS (a gRPC server). */
  h2c?: boolean;
  /** With h2c: the gRPC service whose grpc.health.v1 check must answer SERVING ("" the whole server). */
  health_grpc?: string;
  /** false: no public URL, only the project's private network (absent: public). */
  public?: boolean;
  /** A worker that stops: started again always (default), on failure (up to restart_tries in a row), or never. */
  restart?: "always" | "on_failure" | "never";
  restart_tries?: number;
  /** Each instance replaced once it's this many hours old (6–168), staggered, one at a time. */
  restart_every_h?: number;
  /** A web service keeps each visitor on one instance (a cookie) while it's up. */
  affinity?: boolean;
  /** Its port speaks TCP, not HTTP: each environment answers on a port of its own. */
  tcp?: boolean;
  /** Its port speaks UDP: a UDP port of its own per environment (one node). */
  udp?: boolean;
  /** A deployment that crash-loops within ten minutes of going live is replaced by the one before it. */
  rollback_on_crash?: boolean;
  /** Build the same revision again, without the cache, when one of its base images moves. */
  rebuild_on_base?: boolean;
  /** A web service's page loaded before a deploy keeps talking to the deployment that served it, for a day (`x-deployment-id`, `?dpl=`, or the `__roll_dpl` cookie). */
  skew_protection?: boolean;
  /** Continuous profiling: the language's profiler (Node, Python) built in and started with the instances, which push CPU and heap profiles to roll. */
  profiling?: boolean;
  /** At max_instances with every instance at its concurrency, a request waits this long (1–60 s) for a slot, then gets a 429; unset, the least busy takes it past its concurrency. */
  queue_s?: number;
  /** A deploy whose image has a known vulnerability this severe or worse fails before it goes live (a rollback never does). */
  block_on?: Exclude<Severity, "unknown">;
  /** Where it runs: one of `GET /v1/apps/regions`' available ids; absent, the deployment's default. */
  region?: string;
  /** A worker follows `group`'s lag on `stream` (a roll stream of its project): one instance per `per_instance` behind. */
  /** A worker follows a stream group's lag, or a gauge of its own (`metric`: the largest series, or their `sum`). */
  /** A worker's: a stream group's lag, a queue's depth (`vhost` a queue resource on the project, `queue` its name), a Redis queue's length (`redis` a Redis on the project, with one of `list` a key, `sidekiq`/`bullmq`/`celery` a queue's name; `due` Sidekiq's due scheduled and retried jobs too), or its own gauge. */
  scale?: { stream?: string; group?: string; vhost?: string; queue?: string; redis?: string; list?: string; sidekiq?: string; bullmq?: string; celery?: string; due?: boolean; metric?: string; sum?: boolean; per_instance?: number };
  /** Commands on a schedule, each a job of the live deployment at its due times (Heroku Scheduler); at most 20. */
  schedules?: Scheduled[];
  /** A web service's: a roll stream's records POSTed to `path` as they arrive, the group's offset committed on a 2xx (Cloud Run's Pub/Sub push); at most 4. */
  push?: Push[];
  /** Containers beside each instance, in its network namespace (a web service's or a worker's); at most 4. */
  sidecars?: Sidecar[];
  /** Floors by the clock: in any of a rule's weekly windows (as a freeze's, in its timezone), its min_instances is the floor when higher; at most 10. */
  schedule_scale?: { windows: { from: string; to: string }[]; timezone?: string; min_instances: number }[];
}

/** A container beside each instance: `name` a-z, 0-9 and - (unique, at most 20); its image pinned with each deployment. */
export interface Sidecar {
  name: string;
  image: string;
  /** Run as `sh -c` instead of the image's own. */
  command?: string;
  /** Plain settings, shown as they are: never a secret. */
  env?: Record<string, string>;
  /** The environment's own variables it gets, by name (its secrets too). */
  variables?: string[];
  /** 0.1–2, default 0.25. */
  cpu?: number;
  /** 64–4096, default 128. */
  memory_mb?: number;
}

/** A command on a schedule: `name` a-z, 0-9 and - (unique), `schedule` five fields or `@daily`, `timezone` IANA (default UTC). */
export interface Scheduled {
  name: string;
  schedule: string;
  /** A command each due time, or (absent) `path`'s call. */
  command?: string;
  /** A web service's path GET'd each due time instead (Vercel's crons), with `Authorization: Bearer $CRON_SECRET`. */
  path?: string;
  timezone?: string;
  timeout_s?: number;
  /** A command's run at its own size (0.25–8, 256–16384); absent, the service's. */
  cpu?: number;
  memory_mb?: number;
  /** `oidc`: a path's call carries roll's OIDC token for the service instead of `CRON_SECRET`. */
  auth?: "oidc";
}

export type InstanceState = "none" | "stopped" | "suspended" | "waking" | "running" | "crashed" | "deploying";

export type DeployStatus = "queued" | "building" | "deploying" | "active" | "inactive" | "failed" | "canceled" | "superseded" | "removed" | "ready";

/** A link credential a deployment of the environment still runs with, revoked at `at` (unix ms) whatever runs. `deployment` null: an instance or template read it. */
export interface CredentialEnding {
  kind: LinkKind;
  ref: string;
  deployment: string | null;
  at: number;
}

export interface EnvironmentSummary {
  name: string;
  state: InstanceState;
  url: string | null;
  active: { id: string; revision: string | null; created_at: number } | null;
  latest: { id: string; status: DeployStatus } | null;
  /** What wants its owner's eye: a crash loop, the project capped by its spend limit, paused, maintenance, its latest deploy failed. */
  attention?: ("crash_loop" | "capped" | "paused" | "held" | "maintenance" | "restoring" | "deploy_failed")[];
  /** Settings, variables, links or the project's secrets changed since the live deployment: a redeploy applies them. */
  needs_deploy: boolean;
  /** A preview's (made for a branch or a pull request). */
  ephemeral: boolean;
  /** false: its schedules don't run. A service's list of environments leaves it out. */
  scheduled?: false;
  /** Where it runs: its own `run.region`, else its service's, else the deployment's default (an older node leaves it out). */
  region?: string;
  /** Its deploy freeze is on now: automatic deploys build to ready, a person's deploy needs the `X-Roll-Override: 1` header (admin). `until`: absent until somebody lifts it. */
  frozen?: { until?: number; reason?: string };
}

/** A deleted service, kept stopped for a restore until `purge_at` (ms), then deleted for good. */
/** A service offered to another owner's project (`…/transfer`), accepted there within a week. */
export interface Transfer {
  id: string;
  service: string;
  service_name: string;
  from_project: string;
  to_project: string;
  by: string | null;
  created_at: number;
  expires_at: number;
  state: "pending" | "accepted" | "cancelled" | "expired";
  decided_by: string | null;
  decided_at: number | null;
  /** A pending one: where the service's code comes from, and the environments that would get the
   *  receiving project's secrets once resumed there. */
  offered?: { source: Source; environments: string[] };
}

/** What accepting a transfer did. Nothing of the old owner's is named: `dropped` and `left_out`
 *  count their links and secrets; `domains` wait for their new TXT records; every environment
 *  in `paused` stays stopped until it's resumed (a 503 until the accept has finished); `source`
 *  is what it deploys from now (a Git URL's branch is no longer followed: `dropped` says so). */
export interface TransferAccepted {
  id: string;
  project: string;
  transfer: string;
  dropped: string[];
  left_out: string[];
  domains: string[];
  paused: string[];
  source: Source;
}

export interface DeletedService {
  id: string;
  project: string;
  name: string;
  deleted_at: number;
  purge_at: number;
}

export interface Service {
  id: string;
  project: string;
  name: string;
  source: Source;
  build: Build;
  run: Run;
  /** The template it was made from: `mysql`, `mongodb` or `rabbitmq`, a database (broker) on a volume, private for good; a link to it gives `DATABASE_URL` (MySQL), `MONGODB_URL` or `AMQP_URL` (RabbitMQ). */
  template?: ServiceTemplate;
  /** The private registry login its image pulls with (the password is never returned). */
  registry: { server: string; username: string } | null;
  /** A private Git repository's login, bound to the source URL's host (the password is never returned). */
  git_login: { host: string; username: string; secret?: string } | null;
  /** Connected to roll's GitHub App: fetches use its installation's tokens, deploys post statuses. */
  github: { installation: number; repo: string } | null;
  /** What it links (the canvas draws them). */
  links?: { kind: LinkKind; ref: string; access?: Link["access"] }[];
  /** The kinds whose links take `access: "read" | "write"` here. A server from before says nothing. */
  link_access?: LinkKind[];
  created_at: number;
  environments: EnvironmentSummary[];
  /** Its project may not read its repository any more: what's live keeps running, and nothing new is built until another is chosen or somebody who reads it sends the same `source` again. */
  source_unreadable?: true;
  /** Only in the answer that made it or brought it back: it runs, but it couldn't be put on its project's canvas, and why. */
  workspace_error?: string;
}

/** A project in one file (`POST /v1/apps/import`): a roll.toml's `[apps]` and `[databases]`, or a Compose file as them. */
export interface ProjectImport {
  /** The file as roll.toml (a Compose file's, to keep). */
  roll_toml: string;
  /** What a Compose file's import left out, and why. */
  notes: string[];
  apps: Record<
    string,
    {
      source: { kind: "repo"; repo: string; root: string | null } | { kind: "git"; url: string; root: string | null } | { kind: "image"; image: string } | { kind: "upload"; root: string };
      /** `[apps.<name>] template`: made with it (its image is `source`). */
      template?: ServiceTemplate | null;
      branch: string | null;
      run: Partial<Run>;
      /** Its `[apps.<name>.build]`: builder (and a buildpacks one's images), dockerfile, target (a stage), install, build, start, output. */
      build?: Partial<Pick<Build, "builder" | "builder_image" | "run_image" | "dockerfile" | "target" | "install" | "build" | "start" | "output">>;
      /** A database's kind, or `service`: another app of the file, by its name. */
      links: { kind: "postgres" | "redis" | "bucket" | "stream" | "nosql" | "search" | "service"; name: string }[];
      /** What it's set to as it is. */
      variables: Record<string, string>;
      /** Made once, when the service is (`{ generate = "secret" }`): 32 random bytes in hex. */
      generate: string[];
      /** Asked of whoever makes it (`{ ask = "…" }`), its default offered. */
      ask: { name: string; ask: string; default: string | null }[];
      /** Its other environments (`[apps.<name>.environments.<env>]`). */
      environments?: Record<string, { branch: string | null; run: Partial<Record<EnvRunField, number>>; variables: Record<string, string> }>;
    }
  >;
  /** `access`: what the apps that link a bucket may do there, where the file says so. */
  databases: Record<string, { kind: "postgres" | "redis" | "bucket" | "stream" | "nosql" | "search"; access?: "read" | "write" }>;
}

/** A database or broker roll runs as a service (docs/apps/README.md, "MySQL", "MongoDB" and "RabbitMQ"). */
export type ServiceTemplate = "mysql" | "mongodb" | "rabbitmq";

export interface NewService {
  project: string;
  name: string;
  source: Source;
  /** Its image, run settings and generated, sealed variables filled in (what the request gives wins). */
  template?: ServiceTemplate;
  build?: Partial<Build>;
  run?: Partial<Run>;
  /** Production's variables, set before its first deploy. */
  variables?: Record<string, string>;
  /** Which of those are sealed from the start: never shown again. */
  sealed?: string[];
  /** An image source's private registry login, before its first pull. */
  registry?: { username: string; password: string; server?: string };
  /** A Git URL source's private repository login, before its branch is checked. */
  git_login?: { username: string; password: string };
  /** Resources to link before the first deploy (their variables are in it). */
  links?: ({ kind: LinkKind; ref: string; prefix?: string } & Pick<Link, "indices" | "access">)[];
  /** A repo source: production follows it (default: the repo's default branch). */
  branch?: string;
  /** The site whose functions it runs ("Run its functions"): its edge paths go to this service, kept by id. */
  functions_for?: string;
  x?: number;
  y?: number;
}

/**
 * `.env` text as variables, the way `roll apps vars --from-file` reads it (roll-cli's
 * `parse_env`), as every `.env` roll writes is read back ({@link readDotenv}): a quoted value may
 * go on over the next lines. A key set twice is its last value. `errors` names the lines it can't read (1-based): one that isn't `KEY=value`, or the line a quote
 * opens on when nothing closes it. The lines after such a quote are still read.
 */
export function parseEnv(text: string): { vars: Record<string, string>; errors: number[] } {
  // No prototype: `__proto__` and `toString` are names like any other.
  const vars: Record<string, string> = Object.create(null);
  const errors: number[] = [];
  for (const read of readDotenv(text)) {
    if ("error" in read) errors.push(read.line);
    else vars[read.key] = read.value;
  }
  return { vars, errors };
}

/**
 * A value as a `.env` line's right-hand side, exactly as `roll_secrets_ref::dotenv_value` writes
 * it (docs/secrets.md, "Quoting"; the same table checks both), so a shell sourcing the text gets
 * the value back and runs nothing in it: plain as it is; else in single quotes, line breaks
 * included, unless it holds a `'`, a carriage return or `\\`, or ends with `\`; else in double
 * quotes with `\`, `"`, `$` and `` ` `` escaped and a carriage return written `\r`.
 */
function envValue(v: string): string {
  if (/^[A-Za-z0-9\-_./:@+,=%]+$/.test(v)) return v;
  if (!/['\r]/.test(v) && !v.includes("\\\\") && !v.endsWith("\\")) return `'${v}'`;
  return `"${v.replace(/[\\"$`]/g, "\\$&").replace(/\r/g, "\\r")}"`;
}

/** Variables as `.env` text that {@link parseEnv} reads back as they are, each value quoted by {@link envValue}. */
export function toEnv(vars: Record<string, string>): string {
  return Object.entries(vars)
    .map(([k, v]) => `${k}=${envValue(v)}\n`)
    .join("");
}

/** A field set to `null` goes back to its default (apps-control's `merge`). */
export type Reset<T> = { [K in keyof T]?: T[K] | null };

/** An environment's alert silence: its alerts reach no target until `until` (ms). */
export interface Silence {
  id: string;
  until: number;
  /** The alert kinds it quiets; none: every one. */
  alerts: string[];
  reason: string;
  created_at: number;
  /** A repeating one: quiet only inside these weekly windows. */
  every?: { windows: { from: string; to: string }[]; timezone?: string };
}

/** What a project's board charts (`board.rs`): one service's metric in one environment. */
export const BOARD_METRICS = ["requests", "errors", "error_pct", "p50_ms", "p95_ms", "p99_ms", "cpu", "memory_bytes", "instances", "cold_starts", "egress_bytes", "over_capacity"] as const;
export interface BoardPanel {
  title?: string;
  service: string;
  environment?: string;
  /** One of [`BOARD_METRICS`], or `app:<name>`: one of the app's own series. */
  metric: (typeof BOARD_METRICS)[number] | `app:${string}`;
}

/** One caller, service called and environment of `GET …/projects/{project}/traffic` (`flows.rs`): calls over the private network. */
export interface TrafficEdge {
  from: string;
  to: string;
  environment: string;
  /** Connections `from` opened. */
  conns: number;
  /** Bytes `from` sent, and got back (IP packets' bytes). */
  bytes_in: number;
  bytes_out: number;
  /** Refused or broken-off connections, either way. */
  resets: number;
}

/** `counted` false: the runtime doesn't count these (the fleet), so none are shown. */
export interface ProjectTraffic {
  counted: boolean;
  since: number;
  until: number;
  edges: TrafficEdge[];
}

export interface ServicePatch {
  name?: string;
  source?: Source;
  build?: Reset<Build>;
  run?: Reset<Run>;
}

export interface IpRule {
  /** Canonical: `203.0.113.7/32`, `10.0.0.0/8`, `2001:db8::/32`. */
  cidr: string;
  description?: string;
}

/** What the next deploy changes (names only; null variables: no snapshot to compare). */
export interface Pending {
  variables: { added: string[]; removed: string[]; changed: string[] } | null;
  run: string[];
  /** What the live one runs with of each in `run`, null for none. A server that doesn't say leaves it out. */
  was?: Record<string, unknown>;
  /** The project's secrets changed since the live deployment (roll secrets' digest); null: nothing to compare. */
  secrets?: boolean | null;
  /** The deployment whose code a redeploy asked for now runs: one on its way live, else the live one. Null while nothing is live; a server that doesn't say leaves it out. */
  code?: { deployment: string; revision: string | null; status: DeployStatus } | null;
}

/** The changes as a line ("MODE changed, ADDED added, memory_mb"), or null when there are none to name. */
export function describePending(p: Pending): string | null {
  const parts = [
    ...(p.variables?.changed ?? []).map((n) => `${n} changed`),
    ...(p.variables?.added ?? []).map((n) => `${n} added`),
    ...(p.variables?.removed ?? []).map((n) => `${n} removed`),
    ...p.run.map((f) => `${f.replaceAll("_", " ")} set`),
    ...(p.secrets ? ["the project's secrets changed"] : []),
  ];
  return parts.length ? parts.join(", ") : null;
}

export interface FirewallRule {
  /** `limit`: let in at `per_minute` a client, a 429 past it. */
  action: "allow" | "deny" | "limit" | "challenge" | "log";
  per_minute?: number;
  burst?: number;
  /** `limit`'s client: `ip` (default), `header:<name>` or `cookie:<name>` (a request without it counts by address). */
  key?: string;
  /** A path, or a prefix ending in `*`. */
  path?: string;
  methods?: string[];
  /** Text the User-Agent contains. */
  user_agent?: string;
  /** Clients by address: addresses or networks (`203.0.113.0/24`). */
  ips?: string[];
  /** A request header, cookie or query parameter there (and holding `contains`, case aside). */
  header?: FieldMatch;
  cookie?: FieldMatch;
  query?: FieldMatch;
  /** Kinds of client from roll's managed lists; any of them matches. */
  bots?: BotKind[];
  /** Kinds of attack from roll's managed patterns; any of them matches. */
  attacks?: AttackKind[];
}

/** Probes for left-out files and scanners' user agents, `../` in any encoding, SQL injection, script in the request, and Log4Shell/Shellshock/shell in a parameter: read on the request line and the user agent, referer and cookies, never a body. */
export type AttackKind = "scanners" | "traversal" | "sqli" | "xss" | "rce";

/** `ai` crawlers and assistants' fetchers, `search` engines, link `preview`s, HTTP `tools` and headless browsers; `verified`: a crawler its operator's DNS vouches for; `spoofed`: one claiming such a crawler's name from elsewhere. */
export type BotKind = "ai" | "search" | "preview" | "tools" | "verified" | "spoofed";

export interface FieldMatch {
  name: string;
  contains?: string;
}

/** Firewall rules as typed, one a line: `deny /admin/*`, `limit 100 /api/* key=header:x-api-key`, `deny method=DELETE,PUT`, `allow /admin/health`, `deny ip=203.0.113.0/24`, `deny header=X-Bot`, `deny query=debug:1`, `deny bots=ai`, `deny ua=BadBot` (`ua=` last: the rest of the line). */
export function parseFirewall(text: string): FirewallRule[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l && !l.startsWith("#"))
    .map((l) => {
      const [action, ...words] = l.split(/\s+/);
      const rule: FirewallRule = { action: action === "allow" ? "allow" : action === "limit" ? "limit" : action === "challenge" ? "challenge" : action === "log" ? "log" : "deny" };
      let rest = words;
      // `limit N[:BURST] …`
      if (rule.action === "limit") {
        const [n, b] = (rest[0] ?? "").split(":");
        rule.per_minute = Number(n) || 60;
        if (b) rule.burst = Number(b) || undefined;
        rest = rest.slice(1);
      }
      for (let i = 0; i < rest.length; i++) {
        const t = rest[i];
        if (t.startsWith("ua=")) {
          rule.user_agent = [t.slice(3), ...rest.slice(i + 1)].join(" ");
          break;
        }
        // `name[:contains]`: there, or there and holding that.
        const field = (v: string) => {
          const at = v.indexOf(":");
          return at < 0 ? { name: v } : { name: v.slice(0, at), contains: v.slice(at + 1) };
        };
        if (t.startsWith("method=")) rule.methods = t.slice(7).split(",").filter(Boolean);
        else if (t.startsWith("ip=")) rule.ips = t.slice(3).split(",").filter(Boolean);
        else if (t.startsWith("header=")) rule.header = field(t.slice(7));
        else if (t.startsWith("cookie=")) rule.cookie = field(t.slice(7));
        else if (t.startsWith("query=")) rule.query = field(t.slice(6));
        else if (t.startsWith("key=")) rule.key = t.slice(4);
        else if (t.startsWith("bots=")) rule.bots = t.slice(5).split(",").filter(Boolean) as BotKind[];
        else if (t.startsWith("attacks=")) rule.attacks = t.slice(8).split(",").filter(Boolean) as AttackKind[];
        else if (t.startsWith("/")) rule.path = t;
      }
      return rule;
    });
}

/** The rules as one line each, as `parseFirewall` reads them. */
export function formatFirewall(rules: FirewallRule[]): string {
  return rules
    .map((r) => {
      const field = (k: string, f?: FieldMatch) => (f ? `${k}=${f.name}${f.contains ? `:${f.contains}` : ""}` : undefined);
      return [
        r.action,
        r.action === "limit" ? `${r.per_minute ?? 60}${r.burst ? `:${r.burst}` : ""}` : undefined,
        r.path,
        r.methods?.length ? `method=${r.methods.join(",")}` : undefined,
        r.ips?.length ? `ip=${r.ips.join(",")}` : undefined,
        field("header", r.header),
        field("cookie", r.cookie),
        field("query", r.query),
        r.key ? `key=${r.key}` : undefined,
        r.bots?.length ? `bots=${r.bots.join(",")}` : undefined,
        r.attacks?.length ? `attacks=${r.attacks.join(",")}` : undefined,
        // Last: it takes the rest of the line.
        r.user_agent ? `ua=${r.user_agent}` : undefined,
      ]
        .filter(Boolean)
        .join(" ");
    })
    .join("\n");
}

/** Headers an environment's answers carry, on a path (or every path); the app's own of the same name wins unless `replace`. */
export interface HeaderRule {
  path?: string;
  set: Record<string, string>;
  replace?: boolean;
}

/**
 * Header rules as typed, one header a line: `[!][/path] Name: value` (`!`: replace the app's own;
 * no path: every answer). Lines with the same path and `!` are one rule.
 */
export function parseHeaders(text: string): HeaderRule[] {
  const rules: HeaderRule[] = [];
  for (const raw of text.split("\n")) {
    let l = raw.trim();
    if (!l || l.startsWith("#")) continue;
    const replace = l.startsWith("!");
    if (replace) l = l.slice(1).trim();
    let path: string | undefined;
    if (l.startsWith("/")) {
      const at = l.search(/\s/);
      path = at < 0 ? l : l.slice(0, at);
      l = at < 0 ? "" : l.slice(at).trim();
    }
    const colon = l.indexOf(":");
    if (colon <= 0) continue;
    const [name, value] = [l.slice(0, colon).trim(), l.slice(colon + 1).trim()];
    let rule = rules.find((r) => r.path === path && !!r.replace === replace);
    if (!rule) {
      rule = { ...(path ? { path } : {}), set: {}, ...(replace ? { replace } : {}) };
      rules.push(rule);
    }
    rule.set[name] = value;
  }
  return rules;
}

/** The rules as one header a line, as `parseHeaders` reads them. */
/** A path (a prefix ends in `*`) another service of the project answers. */
export interface RouteRule {
  path: string;
  service: string;
}

/** Routes as lines, `/api/* api`. */
export function parseRoutes(text: string): RouteRule[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      const [path, service = ""] = l.split(/\s+/);
      return { path, service };
    });
}

export function formatRoutes(rules: RouteRule[]): string {
  return rules.map((r) => `${r.path} ${r.service}`).join("\n");
}

export function formatHeaders(rules: HeaderRule[]): string {
  return rules.flatMap((r) => Object.entries(r.set).map(([k, v]) => `${r.replace ? "!" : ""}${r.path ? `${r.path} ` : ""}${k}: ${v}`)).join("\n");
}

export { parseAllowList } from "./allow-list";

/** How an environment differs from another (`GET …/diff?from=`): never a value. */
export interface EnvironmentDiff {
  from: string;
  to: string;
  variables: {
    /** `from`'s own variables this one lacks (a sealed one can't be copied). */
    missing: { name: string; sealed: boolean }[];
    extra: string[];
    /** Set in both with other values; null: the caller can't reveal both, so isn't told. */
    differ: string[] | null;
  };
  /** Each setting that differs, and the `PUT …/environments/{to}` body that makes it `from`'s. */
  settings: { field: string; from: unknown; to: unknown; put: EnvironmentPut }[];
}

export interface Hsts {
  max_age: number;
  include_subdomains?: boolean;
  preload?: boolean;
}

export interface EnvironmentPut {
  /** A pv- environment's code from outside the repo (roll previews', the operator's only): never sent by the dashboard. */
  untrusted?: boolean | null;
  /** Attack mode by itself: once a minute's requests reach per_minute, a challenge for every visitor without a pass for minutes; null: never by itself. */
  attack_mode?: { per_minute: number; minutes?: number } | null;
  /** Attack mode on by hand until then (unix ms, within 24 hours); null ends it. */
  challenge_until?: number | null;
  /** Paths whose CORS preflights reach the app past its gate; null: none. */
  preflight?: string[] | null;
  /** false: its schedules don't run (deploys and runs still do). */
  scheduled?: boolean;
  /** Admin only. Data of its own: a branch of each database it links, masked and subset as the project's previews are (a new environment's default); `"none"` (or null) shares production's, which asks production's check (reveal there, a fresh sign-in). */
  data?: "branch" | "none" | null;
  branch?: string | null;
  /** Its name on the roll domain (`<hostname>.<domain>`): the old one stops answering. */
  hostname?: string;
  ephemeral?: boolean;
  /** Private: visitors need `?roll_access=<token>` once; null makes it public again. */
  /** `signed_in`: people signed in to roll who can open the project get in (alone, or with a token). */
  /** Who gets in: a link's token, people signed in to roll, or a password visitors type (8–200; replaces the whole of access). */
  /** `key_sha256`, `untrusted`: roll previews' own on its pv- environments (the operator's only). */
  /** `keep`: the ways in that stay as they are, as roll has no copy of a link, a password or a bypass secret to send again (409 for one it doesn't have). */
  access?: { token?: string; signed_in?: boolean; password?: string; sso?: Sso; callers?: string[]; bypass_sha256?: string; keep?: ("token" | "password" | "bypass_sha256")[]; key_sha256?: string | null; untrusted?: boolean; bypass_issuers?: BypassIssuer[] | null } | null;
  /** Creating it: start with this environment's variables. The answer's `not_copied` names what it didn't get. */
  variables_from?: string;
  /** With data of its own made now: the protected Redis and search clusters to copy with what they hold, `redis:<id>`. Each asks `reveal` on it; without this they start empty. */
  copies?: string[];
  wait_for_ci?: boolean;
  /** Deploy when the image's tag moves (an image service with a tag). */
  follow_tag?: boolean;
  /** A Git URL service: deploy the repository's new tags matching this (`v*`), each once; null stops it. */
  deploy_tags?: string | null;
  /** Redeploy (same image, new values) when the project's secrets change. */
  redeploy_on_secrets?: boolean;
  /** Its instances send OpenTelemetry traces to roll (`OTEL_*` from the next deploy). */
  traces?: boolean;
  /** Its pages measure their Web Vitals (a tag roll adds). */
  vitals?: boolean;
  /** Its answers send their Content-Security-Policy reports to roll (`/__roll/csp`). */
  csp_reports?: boolean;
  /** Strict-Transport-Security over HTTPS: its own, false (none) or null (the default, two years). */
  hsts?: Hsts | false | null;
  /** How long its logs are kept (null: 7 days). */
  log_retention_days?: 7 | 30 | 90 | null;
  /** Days its built deployments stay to roll back to past the newest ten (1–90); null: only those. */
  keep_days?: number | null;
  /** Approvals a deployment needs before it goes live (0 or null: none). */
  approvals?: number | null;
  /** A deploy status badge anyone may load. */
  badge?: boolean;
  /** Its deploys post commit statuses and GitHub Deployments (false: someone else reports them). */
  report?: boolean;
  /** What its code may reach from the next deploy: roll and `hosts` only, or anything. null: open. */
  egress?: Egress | null;
  /** Paused (Render's Suspend): nothing runs, wakes, deploys or is scheduled until false. */
  paused?: boolean;
  /** `false` resumes deploys held after a rollback. */
  held?: boolean;
  /** Maintenance: its public names answer roll's page with the message; false ends it. */
  maintenance?: boolean | { message?: string | null };
  /** Its own HTML (at most 64 KiB) instead of roll's pages; null goes back to roll's, an absent field stays. */
  pages?: { error?: string | null; maintenance?: string | null };
  /** Only these networks get in through its public names; null or [] lets anyone in. */
  allow_ips?: (string | IpRule)[] | null;
  /** Each client's requests a minute through its public names, with a burst; null: no limit. */
  rate_limit?: { per_minute: number; burst?: number } | null;
  /** Its firewall rules, in order (the first match decides); null or [] for none. */
  firewall?: FirewallRule[] | null;
  headers?: HeaderRule[] | null;
  /** Paths another service of the project answers (its environment of the same name); null or [] for none. */
  /** Its own redirects on any service: `_redirects` lines (301 by default, 302, 303, 307, 308); null: none. */
  redirects?: string | null;
  routes?: RouteRule[] | null;
  /** Its uptime checks (at most 5), or null for none. */
  checks?: UptimeCheck[] | null;
  /** Its deploy freeze: on until lifted (null), until `until`, or in weekly `windows`; a person's deploy then needs the header `X-Roll-Override: 1` (admin). */
  freeze?: Freeze | null;
  /** Paused by the clock: as a window starts it's paused, as it ends resumed; null removes it. */
  pause_schedule?: { windows: { from: string; to: string }[]; timezone?: string } | null;
  /** Traffic mirroring: copies of `percent` of GET and HEAD requests to `environment`, answers dropped; null ends it. */
  mirror?: { environment: string; percent: number } | null;
  /** Its own HTML in every page: before `</head>` or `</body>` (at most 5, each up to 16 KiB); null: none. */
  snippets?: Snippet[] | null;
  /** Runtime config its instances read at `ROLL_CONFIG_URL` without a deploy (at most 200 keys, 64 KiB); null: none. */
  config?: Record<string, unknown> | null;
  /** Its split test: `percent` of visitors (1–99) served by `environment`, or null to end it. */
  split?: { environment: string; percent: number } | null;
  /** Its heartbeats (at most 10), or null for none; one kept by name keeps its URL. */
  heartbeats?: Pick<Heartbeat, "name" | "every_s" | "grace_s">[] | null;
  /** Its own size, scale and region over the service's; a null field goes back to the service's. */
  run?: Partial<Record<EnvRunField, number | null>> & { region?: string | null };
}

/** The run settings an environment may set for itself. */
export const ENV_RUN_FIELDS = ["min_instances", "max_instances", "cpu", "memory_mb", "concurrency", "suspend_after_s", "sleep_after_s"] as const;
export type EnvRunField = (typeof ENV_RUN_FIELDS)[number];

export interface Instance {
  id: string;
  deployment: string;
  state: InstanceState;
  started_at: number | null;
  in_flight: number;
}

/** Where a custom domain's records are written for the customer (`…/domains/{host}/configure`):
 *  Cloudflare and DigitalOcean with their API token, a `roll://` reference; Route 53 and Cloud
 *  DNS with no key (the role or the workload identity pool trusts roll's issuer). */
export type DnsAt =
  | { provider: "cloudflare"; cloudflare_token: string }
  | { provider: "digitalocean"; digitalocean_token: string }
  | { provider: "route53"; role_arn: string; hosted_zone_id: string }
  | { provider: "clouddns"; workload_identity_provider: string; project: string; managed_zone: string; service_account?: string };
export type DnsProvider = DnsAt["provider"];

export interface Domain {
  hostname: string;
  kind: "roll" | "custom";
  /** The records a custom domain needs: a CNAME (a subdomain), the TXT challenge (an apex), or both
   *  (where the CNAME target is shared by every tenant, the TXT record proves the domain is yours). */
  record: "cname" | "txt" | "both" | "none";
  status: "pending" | "issuing" | "active" | "failed";
  target: string;
  token: string;
  error: string | null;
  /** The certificate: `none` where nothing issues them, else pending → issued, or failed. */
  tls: "none" | "pending" | "issued" | "failed";
  /** Why it failed, or what it's waiting for. */
  tls_error: string | null;
  created_at: number;
  /** Its requests go, 308, to this hostname of the same environment (www → apex). */
  redirect_to?: string | null;
  /** The app's port it's sent to, when it isn't the service's own (published from the next deploy). */
  port?: number;
}

/** What an environment's code may reach: `roll` keeps it on a network with no route out, the
 *  listed hosts (on 443 and 80) through its egress proxy. */
export interface Egress {
  mode: "roll" | "open";
  hosts?: string[];
}

/** `POST …/environments/{env}/preview-seed`: a preview's failed or cancelled seed set due again;
 * `now`: it runs now, else after the next deploy that goes live. */
export type PreviewSeedAgain = { seed: "due"; now: boolean };

/** A preview's first-deploy command (`run.preview_seed`): where it is; `job` its job (log `job:<id>`); `error` why it failed, was skipped or was cancelled. */
export interface PreviewSeed {
  status: "due" | "starting" | "running" | "succeeded" | "failed" | "skipped" | "cancelled";
  job?: string;
  error?: string;
}

export interface Environment extends EnvironmentSummary {
  service: string;
  branch: string | null;
  instances: Instance[];
  domains: Domain[];
  port: number | null;
  /** A TCP service's address (`host:port`), once it has its port. */
  tcp?: string | null;
  /** A UDP service's address (host:port). */
  udp?: string;
  /** Its hostnames answer only visitors with its access token (a preview). */
  private: boolean;
  /** While it's private: whether a link lets visitors in (`access.token`), and an automation's secret (`access.bypass_sha256`). A server from before says neither, and doesn't know `access.keep`. */
  link?: boolean;
  bypass?: boolean;
  /** A cron service's next scheduled run, once deployed. */
  next_run_at: number | null;
  /** How full its volume was when last measured (hourly), when it has one. */
  volume_used?: { bytes: number; at: number };
  /** The backup or restore of its volume that goes on now, else the last one and how it ended. */
  volume_work?: VolumeWork;
  /** Its schedules as the live deployment runs them: when each is next due, and the job it last started. `calling`: a path's call isn't answered yet. `failing_since`: its first failure since it last worked. An older server says neither, nor `schedule`. */
  schedules?: { name: string; schedule?: string; timezone?: string; calling?: boolean; failing_since?: number; next_run_at: number | null; last: { job: string; status: Job["status"]; started_at: number } | null; last_call?: { at: number; status?: number; ms: number; error?: string } }[];
  /** Its instances keep crashing: three or more in the last ten minutes. */
  crash_loop: { crashes: number; last_at: number; last_error: string } | null;
  /** Its last cold start on the node serving it: the container up, then the app until it answered. */
  last_cold_start?: { at: number; ms: number; runtime_ms: number; app_ms: number };
  /** A gradual rollout under way: the new deployment and the percent of requests it takes. */
  canary?: { deployment: string; share: number; /** Its step passed and it waits for a person (`rollout.manual`). */ waiting?: boolean } | null;
  /** Its own run settings over the service's; empty: the service's. */
  run?: Partial<Record<EnvRunField, number>> & { region?: string };
  /** Which its `region` is (an older node leaves these out). */
  region_from?: "environment" | "service" | "default";
  /** Where the databases it links are, for those whose product says (Postgres). */
  databases_in?: { kind: LinkKind; ref: string; region: string }[];
  /** One of them is in another region than it. */
  far_from_data?: boolean;
  /** The addresses its outbound connections leave from (`GET /v1/apps/egress-ips`); empty when the node doesn't say. */
  egress_ips?: string[];
  /** They stay until an `apps.egress_ips.changed` says otherwise. */
  egress_stable?: boolean;
  /** `proxy`: a closed environment, whose connections leave through its egress proxy (the same addresses). */
  egress_source?: "node" | "proxy";
  /** It has a deploy hook. */
  hook?: boolean;
  /** A worker that follows its work: the backlog it last read and the instances that wants. */
  scaling?: { backlog: number | null; wanted: number } | null;
  /** An image service's tag is watched: a new digest behind it deploys. */
  follow_tag?: boolean;
  /** A Git URL service's environment deploys the repository's new tags matching this. */
  deploy_tags?: string;
  /** Redeploys (same image, new values) when the project's secrets change, checked each minute. */
  redeploy_on_secrets?: boolean;
  /** Its instances send OpenTelemetry traces to roll. */
  traces?: boolean;
  /** Its pages measure their Web Vitals for roll. */
  vitals?: boolean;
  /** Its answers send their Content-Security-Policy reports to roll (`…/csp-reports`). */
  csp_reports?: boolean;
  /** Its Strict-Transport-Security over HTTPS (null: none sent). */
  hsts?: Hsts | null;
  /** Days its logs are kept: 7 (default), 30 or 90; a preview's are 7. */
  log_retention_days?: number;
  /** Days its built deployments stay to roll back to past the newest ten. */
  keep_days?: number;
  /** People other than a deployment's author who approve it before it goes live (0–3). */
  approvals?: number;
  /** Its deploy status badge (an SVG for a README), when it has one. */
  badge_url?: string;
  /** Its deploys are reported to the Git host (commit statuses, GitHub Deployments); false:
   *  someone else reports them (roll previews' `pv-` environments). */
  report?: boolean;
  /** People signed in to roll who can open its project get in. */
  signed_in?: boolean;
  /** People GitHub or Google vouches for get in, by domain, email or GitHub organisation. */
  sso?: Sso;
  /** Paths whose CORS preflights reach the app past its gate. */
  preflight?: string[];
  /** Other services of the project let in with roll's token for this environment. */
  callers?: string[];
  /** A preview's: CI's issuers whose OIDC tokens open it (`x-roll-preview-oidc`; roll previews sets them). */
  bypass_issuers?: BypassIssuer[];
  /** What to act on. First of the project's secrets: when none of them reach the service, why
   *  (`VariablesStore.withheld`), or of one that takes the place of a link's variable, "DATABASE_URL
   *  comes from the project's secrets, not from the linked database main". Then its own environment's `roll://` references kept before roll
   *  apps bound them to who chose them, `VAR (roll://…): re-save this reference to keep it working…`. */
  notices?: string[];
  /** Visitors may type its password (`access.password`, never returned). */
  password?: boolean;
  /** What its code may reach: roll and the listed hosts (`roll`), or anything (`open`). */
  egress?: Egress;
  /** Hosts its egress proxy refused lately: not listed, or (`private`) resolving only to private addresses. */
  egress_refused?: { host: string; private?: true }[];
  /** Who a closed environment's placeholders are made by; null: no one (its bound keys withheld). */
  closed_by?: string | null;
  /** Data of its own: a branch of each Postgres and Redis database it links. */
  data?: {
    mode: "branch";
    branches: {
      kind: LinkKind;
      ref: string;
      /** Its id: a Postgres branch's, a Redis database's. */
      branch?: string;
      name?: string;
      /** Known to be masked under its resource's rules now; false: a copy of production's data in the clear, which keeps the environment an admin's. */
      masked: boolean;
      /** It started empty: its Redis or search cluster is protected, and nobody who may open it said to copy it (`copies`). */
      empty?: true;
    }[];
    /** Links the project's previews leave out: no copy of them here, never production's. */
    left_out: { kind: LinkKind; ref: string; why: string }[];
    /** Links whose branch failed (a mask failing or refusing), in roll previews' words: no copy of them here until a deploy makes one, and a deploy fails with this until then. */
    failed: { kind: LinkKind; ref: string; error: string }[];
  };
  /** The answer to making it only: variables it didn't start with although the one it starts from has them. */
  not_copied?: { name: string; why: string }[];
  /** Its links reach production's own data (no data of its own, on a service that links some): what it runs writes production's database. */
  shares_production_data?: true;
  /** With `shares_production_data`: what it links, none of which can have its own yet (a tasks tenant), so it keeps sharing. */
  cannot_branch?: string[];
  /** A closed environment's interception (roll secrets' placeholders): requests filtered, placeholders swapped, the latest refusals. */
  intercepted?: { requests: number; swapped: number; refused?: string[] };
  /** A push deploys only once its commit's checks pass. */
  wait_for_ci?: boolean;
  /** The push (sha) waiting for its checks, if one is. */
  waiting_for_ci?: string | null;
  /** `egress` roll: its builds get no secret values. */
  build_closed?: boolean;
  /** Base images the live deployment was built on that have moved since in their registries. */
  base_updated?: string[];
  /** Paused: nothing runs, wakes, deploys or is scheduled. Absent: not paused. */
  paused?: boolean;
  /** Link credentials its running deployments still hold that are revoked within a day whatever runs: one roll secrets rotated, whose 7-day grace is ending (docs/apps/links-in-secrets.md). A redeploy picks up the new one. Absent: none. */
  credentials_ending?: CredentialEnding[];
  /** Deploys are held after this rollback: pushes, hooks and tag moves aren't put live until a person deploys or resumes them. */
  /** Why deploys are held when a link made the environment protected under a developer's deployment: an admin's redeploy lifts it. */
  held_why?: string;
  held_after?: string;
  /** A person holds its deploys: pushes, hooks and tag moves build to `ready` for them to put live. */
  held?: boolean;
  /** In maintenance: what visitors read (null: roll's words). Null: serving. */
  maintenance?: { message: string | null } | null;
  /** Its own pages (Heroku's): `error` for the 502/503/504 while the app can't answer or wake, `maintenance` while in maintenance. Absent: roll's. */
  pages?: { error?: string; maintenance?: string };
  /** Only these networks get in through its public names (empty: anyone). */
  allow_ips?: IpRule[];
  /** Each client's requests a minute through its public names (null: no limit). */
  rate_limit?: { per_minute: number; burst?: number | null } | null;
  /** Its firewall rules, in order. */
  firewall?: FirewallRule[];
  /** Requests each rule matched in the last 24 hours, in their order. */
  firewall_hits?: number[];
  /** When attack mode goes on by itself. */
  attack_mode?: { per_minute: number; minutes: number };
  /** Attack mode is on until then (unix ms). */
  challenge_until?: number;
  /** Headers its answers carry. */
  headers?: HeaderRule[];
  /** Paths another service of the project answers. */
  /** Its own redirects, `_redirects` lines. */
  redirects?: string;
  routes?: RouteRule[];
  checks?: UptimeCheck[];
  /** How each check stands on its owner. */
  check_states?: UptimeCheckState[];
  /** A preview's first-deploy command: where it is (absent: not a preview, or nothing to run). */
  preview_seed?: PreviewSeed;
  /** A template's preview (`pv-`) left out: why it runs nothing (its deploys `inactive`, "skipped") and how it's tried again. Absent: it runs. */
  left_out?: string;
  /** A preview's environment with a volume: why a restore into it is refused, whatever the backup. Absent: one may go. */
  restore_refused?: string;
  heartbeats?: Heartbeat[];
  heartbeat_states?: HeartbeatState[];
  /** When it's paused by the clock (weekly windows). */
  pause_schedule?: { windows: { from: string; to: string }[]; timezone?: string };
  /** Where a share of its GET and HEAD requests is copied, answers dropped. */
  mirror?: { environment: string; percent: number };
  snippets?: Snippet[];
  /** Its runtime config, and the version its instances read. */
  config?: Record<string, unknown>;
  config_version?: number;
  /** When its config's token was last rotated: the address before it reads until a deploy made after it is live. */
  config_rotated_at?: number;
  freeze?: Freeze;
  /** Its split test: a share of its visitors, kept by their bucket cookie, served by another environment. */
  split?: { environment: string; percent: number };
  /** Only in the answer to the PUT that added them: each new heartbeat's ping URL (shown once). */
  heartbeat_urls?: Record<string, string>;
  created_at: number;
}

/** `…/deploys/{dep}/commits`: newest first, at most 50; `complete`: the one it's measured against was reached. Null: nothing to compare. */
export interface DeployCommits {
  since: { id: string; revision: string } | null;
  commits: { sha: string; summary: string; author: string }[] | null;
  complete: boolean;
}

export interface NewDeploy {
  revision?: string;
  image?: string;
  message?: string;
  /** Build from scratch: no cached layer, base images pulled again, the cache mounts empty from then on. */
  no_cache?: boolean;
  /** Built and health-checked, never put live: tried at its own URL first, then put live from the list. */
  no_traffic?: boolean;
  /** Fails unless it goes live with this settings and variables hash (roll's gate sets it for a service's own deploy). */
  expect_vars?: string;
}

/** Where a linked database was before a deployment's pre-deploy ran: what a rollback with its data rewinds it to. */
export type RestorePoint = {
  kind: "postgres" | "redis";
  ref: string;
  /** What's rewound: a Postgres branch (the main one, or the environment's own), a Redis branch's database. */
  branch?: string;
  /** Unix seconds. */
  at: number;
  lsn?: string;
  timeline?: number;
  /** It wasn't read when the deploy ran: it can't be rewound to that deployment. */
  error?: string;
};

export type DataRollbackPlan = {
  to: string;
  from: string | null;
  /** The deployment whose restore points it goes back to. */
  points_of: string;
  databases: (RestorePoint & { unrewindable?: string; allowed: boolean })[];
  /** Every database can be rewound, and the caller may rewind each. */
  ready: boolean;
};

export type DataRollbackState = "maintenance" | "rewinding" | "deploying" | "done" | "failed";

export type DataRollback = {
  id: string;
  service: string;
  environment: string;
  to: string;
  from: string | null;
  points_of: string;
  state: DataRollbackState;
  databases: (RestorePoint & { state: "pending" | "rewound" | "failed"; kept?: string; backup?: string; error?: string })[];
  deployment: string | null;
  keep_variables: boolean;
  actor: string | null;
  error: string | null;
  started_at: number;
  finished_at: number | null;
};

export type DeployTrigger = "push" | "manual" | "rollback" | "upload" | "api" | "settings" | "promote";

export interface Plan {
  provider: "dockerfile" | "deno" | "node" | "python" | "go" | "rust" | "ruby" | "php" | "java" | "dotnet" | "elixir" | "scala" | "clojure" | "gleam" | "swift" | "dart" | "shell" | "static" | "functions" | "buildpacks";
  framework: string | null;
  language_version: string | null;
  install: string | null;
  build: string | null;
  start: string | null;
  port: number;
  dockerfile: string;
  notes: string[];
  /** A single-page app: the proxy answers a page path with no file with index.html. */
  spa?: boolean;
  /** Datastores the code has client libraries for (New service offers to make and link them). */
  uses?: ("postgres" | "redis")[];
  /** The variables its `.env.example` (or `.env.sample`, `.env.template`, `.env.dist`, `example.env`) names: asked for before the first deploy. */
  variables?: string[];
  /** What its framework suggests a new service sets (its migrations, its health route): offered, never applied on its own. */
  suggest?: { pre_deploy?: string; health_path?: string };
  /** A static site's function directories (`netlify/functions`, `api`) the `functions` builder runs. */
  functions?: string[];
  /** A static site's edge functions: run before its files on their paths by its `-fn` service. */
  edge?: { name: string; kind: "netlify" | "vercel"; file: string; paths: string[]; excluded?: string[] }[];
  /** roll's Next.js adapter is in the image: its instances share ISR, fetch and "use cache" entries. */
  next_cache?: boolean;
  /** Its Node build writes source maps: it starts with `--enable-source-maps`. */
  source_maps?: boolean;
  /** The profiler the build added (`run.profiling`). */
  profiler?: "node" | "python";
}

export interface RootCandidate {
  root: string;
  provider: string;
  framework?: string;
}

export type PlanRequest = { repo: string; revision?: string; root?: string } | { git: string; branch?: string; root?: string; git_login?: { username: string; password: string } } | { files: Record<string, string> };

/** One of a build's steps (BuildKit's): a Dockerfile step, sending the context, exporting the image. */
export interface BuildStep {
  name: string;
  /** How long it ran, once it finished. */
  ms?: number;
  /** Its cache answered: it didn't run. */
  cached: boolean;
  failed?: true;
}

/** A preview environment's view (docs/apps/http-api.md, "Views"): roll previews' flows runs on
 * copies of its data. Operator only, so the dashboard never calls it; the type is the contract. */
export interface View {
  name: string;
  /** The deployment it runs again (never its own). */
  deployment: string;
  status: "starting" | "ready" | "failed";
  url: string | null;
  /** With `failed`: why. */
  error?: string;
}

export interface Deployment {
  id: string;
  service: string;
  environment: string;
  status: DeployStatus;
  trigger: DeployTrigger;
  /** Who asked: a push's commit author, the calling token ("operator" for the operator's); null when roll did it on its own. */
  actor: string | null;
  /** The person behind it (`usr_…`), when one asked: with `roll login` or a token of theirs, `actor` names that. */
  person?: string;
  revision: string | null;
  message: string;
  image: string | null;
  plan: Plan | null;
  rollback_of: string | null;
  /** Where each linked roll Postgres and Redis was before its pre-deploy ran (a single deployment's GET). */
  restore_points?: RestorePoint[];
  error: string | null;
  created_at: number;
  started_at: number | null;
  finished_at: number | null;
  ready_ms: number | null;
  /** Its image's size, where the runtime says. */
  image_bytes?: number;
  /** When it was pinned: never pruned, so always one rollback away. */
  pinned_at?: number;
  /** What the app or the build printed when it failed (the step, its last line): only shown here, never sent in a commit status or a notification. */
  error_detail?: string;
  /** A failed one: asking why ([`explain`]) would be answered. */
  explainable?: true;
  /** How to fix a failure roll knows (a private image's login, more memory, a lockfile): the setting and its command. */
  fix?: string;
  /** Pruned (older than its environment keeps): history only, its image gone, so it can't be rolled back to. */
  pruned_at?: number;
  /** When each step began (`build`, `pre_deploy`, `rollout`, then `live` or `failed`): on a single deployment's GET. */
  steps?: { step: string; at: number }[];
  /** An upload from a Git checkout (`roll up`): its branch, and whether its tree had local changes. On a single deployment's GET. */
  git?: { branch?: string; dirty?: true };
  /** Its build's steps from BuildKit's progress, in order: how long each took, which its cache answered, where it failed. On a single deployment's GET. */
  build_steps?: BuildStep[];
  /** Its image's last scan for known vulnerabilities, once one ran. */
  vulnerabilities?: ScanSummary;
  /** Who approved putting it live, where its environment asks for approvals (single GET only). */
  approved_by?: string[];
  /** Its own URL (`<id>--<env slug>`), where one answers: null for a worker, a volume, one never built, pruned or waiting for approvals or its leader's release. */
  url?: string | null;
  /** The leader's release it waits or waited for (`run.release_after`). */
  release?: Release;
}

/** A follower's deploy and its leader's deployment of the same push. */
export interface Release {
  leader: string;
  leader_service: string;
  leader_name: string;
  /** `waiting` at ready; `released` once the leader went live; `held_by_release` when it failed for it; `ended` canceled or passed over. */
  state: "waiting" | "released" | "held_by_release" | "ended";
  /** When it stops waiting (unix ms). */
  until: number;
}

export interface Slo {
  objective: number;
  latency_ms?: number;
  window_days?: number;
  /** Single routes' own objectives over the same window (at most 5). */
  routes?: RouteSlo[];
}

/** One route's objective: a route as Routes names it (or a prefix `/api/*`), one method or all. */
export interface RouteSlo {
  route: string;
  method?: string;
  objective: number;
  latency_ms?: number;
}

/** One indicator over the objective's window: `budget_left` is the share of the budget still unspent (negative once spent). */
export interface SloIndicator {
  total: number;
  bad: number;
  sli: number | null;
  budget_left: number | null;
}

/** `…/slo`: the live objective against its window, and the burn alert firing now. */
export interface SloReport {
  slo: Slo | null;
  availability?: SloIndicator;
  latency?: SloIndicator | null;
  burning?: { indicator: "availability" | "latency"; burn_rate: number; window: "1h" | "6h" } | null;
  /** Each route's own objective against the window, from its own minutes. */
  routes?: (RouteSlo & { availability: SloIndicator; latency: SloIndicator | null; burning: SloReport["burning"] })[];
}

export type Severity = "critical" | "high" | "medium" | "low" | "unknown";

/** A deployment's scan: counts by severity (`error`: it didn't finish, and the counts mean nothing). */
export interface ScanSummary {
  critical: number;
  high: number;
  medium: number;
  low: number;
  unknown: number;
  fixable: number;
  scanned_at: number;
  scanner: string;
  error?: string;
  /** Its SBOM (CycloneDX) is kept: `…/sbom`. */
  sbom?: boolean;
}

/** One row of a project's month: a service's environment, its previews (`previews`), or deleted services (`deleted`). */
export interface UsageRow {
  service: string | null;
  name: string | null;
  environment: string | null;
  previews?: boolean;
  deleted?: boolean;
  usd: number;
  cpu_seconds: number;
  gb_seconds: number;
  requests: number;
  egress_bytes: number;
  build_seconds: number;
}

/** A project's month (`…/projects/{project}/usage`). */
export interface ProjectUsage {
  month: string;
  total_usd: number;
  /** This month at the pace so far (the current month only). */
  projected_usd: number | null;
  rows: UsageRow[];
}

/** Why a failed deployment failed, from the repo owner's model (`…/explain`). The model's words: shown as text. */
export interface Explanation {
  summary: string;
  cause: string;
  /** What to change, in order (at most 5; none when it isn't the app's fault). */
  steps: string[];
  confidence: "high" | "medium" | "low";
  model: string;
  at: number;
  /** Older log lines it didn't see. */
  lines_left_out: number;
}

/** One known vulnerability: a package at a version an advisory names. */
export interface Vulnerability {
  id: string;
  severity: Severity;
  package: string;
  installed: string;
  fixed?: string;
  title?: string;
  /** Where in the image: the OS's packages or a lockfile. */
  target: string;
}

/**
 * `search`: a roll search cluster, an API key of its own per link (`ELASTICSEARCH_URL`, `ELASTICSEARCH_API_KEY`; an
 * OpenSearch-flavor cluster's `OPENSEARCH_URL`, `OPENSEARCH_USERNAME`, `OPENSEARCH_PASSWORD`). `service`: another web service of the project, its `<NAME>_URL`
 * (private) and `<NAME>_PUBLIC_URL`.
 */
export type LinkKind = "postgres" | "redis" | "bucket" | "stream" | "queue" | "nosql" | "search" | "service" | "tasks";

export interface Link {
  kind: LinkKind;
  /** The resource's id (a bucket's and a queue's is its name). */
  ref: string;
  /** What it's called now, where its product says; once it's `deleted`, what it was called when the project last had it. */
  name?: string;
  prefix: string;
  vars: string[];
  /** A search link's key: only these indices (names or patterns). */
  indices?: string[];
  /** A bucket link's key: read, or write (delete too). A search link's: read, or append (create documents on exact names); none: read and write. */
  access?: "read" | "write" | "append";
  /** A credential of its own, which {@link appsApi.rotateLink} replaces. */
  rotates?: true;
  /** Its earlier credentials (a rotation's) still waiting to be revoked: how many. */
  revoking?: number;
  /** A bucket link that only reads now: an earlier key that writes may still work, ending it failed and is tried again. */
  old_key_works?: true;
  /** Only in the answer that took writing away: the environments whose running app is without the bucket until its next deploy. */
  cut_off?: string[];
  /** It points to nothing the service's project has. No deploy goes live with it, and what starts again goes without its variables. */
  deleted?: true;
}

/** A link's rotation: the redeploys it made, and the environments that keep the old credential until their next deploy. */
export interface Rotation {
  kind: LinkKind;
  ref: string;
  deployments: { environment: string; id: string; status: DeployStatus }[];
  waiting: string[];
  live: boolean;
}

/** What a template's password rotation did (`POST …/template/rotate`, docs/apps/http-api.md). */
export interface TemplateRotation {
  template: ServiceTemplate;
  /** The user its links get now (MongoDB's and RabbitMQ's take turns: `app`, `app_2`). */
  user: string;
  /** The linked services' redeploys, followed until they settled. */
  deployments: { service: string; environment: string; id: string; status: DeployStatus }[];
  /** Linked services not redeployed, and why: they keep the old password until their next deploy. */
  waiting: string[];
  live: boolean;
}

/** A template database's or a linked roll Postgres' table, collection or queue (`GET …/template/tables`, docs/apps/http-api.md). */
export interface TemplateTable {
  /** MySQL's schema, MongoDB's database, RabbitMQ's vhost, a Postgres' schema. */
  database: string;
  name: string;
  kind: "table" | "view" | "collection" | "queue" | "materialized_view" | "foreign_table" | (string & {});
  /** An estimate (a queue's messages); none for a view. */
  rows: number | null;
  /** On its disk with its indexes (a queue's messages'); null where the server doesn't say. Absent from servers before it. */
  bytes?: number | null;
}

export interface TemplateTables {
  template: ServiceTemplate | "postgres";
  tables: TemplateTable[];
  /** More than 1,000: the first ones. */
  cut: boolean;
}

/** A table's columns, or the fields a collection's first 100 documents have (`GET …/template/tables/{table}/columns`): the Data tab editor's completion, and what its table browser knows of each. */
export interface TemplateColumns {
  template: ServiceTemplate | "postgres";
  /** `fields`' names. */
  columns: string[];
  /** Absent from servers before them. */
  fields?: TemplateField[];
  /** More than 1,000: the first ones. */
  cut: boolean;
}

/** One column as its table's catalog says: its type as the database writes it (MySQL's `column_type`, Postgres' `format_type`, the BSON types a collection's sampled documents hold there, `|` between). */
export interface TemplateField {
  name: string;
  type: string;
  nullable: boolean;
  primary_key: boolean;
  /** What a foreign key on it references: a MySQL's `database` or a Postgres' `schema`, its table and column. */
  references?: { database?: string; schema?: string; table: string; column: string };
}

/** One read's answer (`POST …/template/query`): MySQL's and a linked Postgres' values are strings or null, MongoDB's relaxed Extended JSON. */
export interface TemplateQuery {
  template: ServiceTemplate | "postgres";
  columns: string[];
  rows: unknown[][];
  /** `rows`: there were more than `limit`; `bytes`: the output passed 1 MiB (the rows before it). */
  cut: "rows" | "bytes" | null;
  limit: number;
  took_ms: number;
}

/** A read kept under a name in an environment (`…/template/queries`), its text sealed at rest. */
export interface SavedQuery {
  id: string;
  name: string;
  query: string;
  created_at: number;
  updated_at: number;
  /** Its text's version: 1 when it was saved, one more each time its text changes. */
  version: number;
  /** Where it runs: `template`, or `pg:<ref>` (a linked roll Postgres). */
  source: string;
}

/** One of your own recent runs in an environment (`…/template/history`, yours alone), its text sealed at rest. */
export interface QueryRun {
  id: string;
  query: string;
  at: number;
  /** The rows it answered; null when it failed. */
  rows: number | null;
  failed: boolean;
  took_ms: number;
}

/** One of a saved query's earlier texts (`…/template/queries/{q}/versions`): the version it was, who wrote it and when; its text only when one is asked for. */
export interface QueryVersion {
  id: string;
  number: number;
  created_at: number;
  created_by: string | null;
  query?: string;
}

/** A link that runs one saved query for whoever holds it (`…/template/queries/{q}/links`, admin); its token only in `path`, once. */
export interface QueryLink {
  id: string;
  saved: string;
  created_at: number;
  expires_at: number;
  created_by: string | null;
  reads: number;
  last_read_at: number | null;
  /** How long its last result answers its reads, in seconds (0: it runs every read). */
  max_age: number;
  /** When the result its last read answered in place of an error (the database waking, a 429) was read; null when its last read was fresh. */
  stale_from: number | null;
  /** Since when it reads for nobody because its maker can't any more (null while it reads), and why: `service`, they may no longer make links to the query; `database`, they may no longer read the linked Postgres. Its maker's told through the project's notifications (`data.link_stopped`). */
  stopped_at: number | null;
  stopped_reason: "service" | "database" | null;
  path?: string;
}

/** What `POST …/template/query` runs: a query, or a saved one by its id. */
/** `source`: where it runs, the template database by default or `pg:<ref>`, a roll Postgres the service links. */
/** What a browse filter keeps: `eq`, `ne`, `lt`, `gt`, `contains`, `before` and `after` (a date, `YYYY-MM-DD[THH:MM[:SS]]`) compare with `value`; `has_key` looks for the key `value` in a JSON object. */
export type BrowseOp = "eq" | "ne" | "lt" | "gt" | "contains" | "is_null" | "not_null" | "before" | "after" | "is_true" | "is_false" | "has_key";
export interface BrowseFilter {
  column: string;
  op: BrowseOp;
  value?: string;
}
export interface BrowseSort {
  column: string;
  desc?: boolean;
}
/**
 * One table read a page at a time (the Data tab's table browser): roll builds the read from this,
 * every column one the table has. `database` is a template's, `schema` a linked Postgres'; at most
 * 3 sorts, 10 filters (all must match) and an `offset` of 1,000,000.
 */
export interface Browse {
  table: string;
  database?: string;
  schema?: string;
  sort?: BrowseSort[];
  filters?: BrowseFilter[];
  offset?: number;
}
export type QueryAsk = ({ query: string } | { saved: string } | { browse: Browse }) & { source?: `pg:${string}` };

/** `reference`: one of its own with `${{ … }}` in it, filled in at the deploy. */
export type VariableSource = "service" | "secret" | "link" | "roll" | "reference";

export interface Variables {
  /**
   * reference: a reference variable's template (names, never a value). sealed: run with, never
   * shown again (not by `reveal` either); a reference that reads a sealed value is sealed too.
   */
  vars: {
    name: string;
    masked: string;
    source: VariableSource;
    reference?: string;
    sealed?: boolean;
    /** Kept as a file at this path in its instances (not in their environment). */
    file?: string;
    /** Only its instances get it, never a build's steps. */
    runtime_only?: boolean;
    /** From roll secrets: `/` (the environment's) or `/services/<service id>` (the service's own, which wins). */
    path?: string;
  }[];
  /** Where its variables live: roll apps' own until they move into the service's roll secrets folder (absent from a node older than the env store). */
  store?: VariablesStore;
  /** A change's: the change request roll secrets opened for what went to the folder. */
  request?: string;
}

/**
 * apps: roll apps' own (`available`: they can move). requested: a change request is open. moved:
 * read from the folder, roll apps' copies kept until a deploy resolves from it. folder: done; plain
 * variables set here are written into the folder.
 */
export interface VariablesStore {
  folder: string;
  state: "apps" | "requested" | "moved" | "folder";
  available: boolean;
  request: string | null;
  /** The project has secrets in this environment and none reach the service: why, never a name or a value. */
  withheld?: string;
}

/** A deploy's or redeploy's answer: with `variables_move` when moving the environment's variables into roll secrets did something on the way. */
export type DeployAnswer = Deployment & { variables_move?: VariablesMove };

/** What moving the variables into roll secrets did (`…/variables/move`, a deploy's `variables_move`). */
export interface VariablesMove {
  state: VariablesStore["state"] | "declined";
  folder: string;
  moved?: string[];
  /** Links' keys written as roll secrets' own links in the folder (docs/apps/links-in-secrets.md). */
  links?: string[];
  /** Why roll secrets refused the links' keys: they stay roll apps', and the variables moved without them. */
  links_refused?: string;
  kept?: { name: string; why: string }[];
  seq?: number;
  request?: string;
  refused?: string;
  message?: string;
}

export interface LogLine {
  t: number;
  /** `http`: the proxy's access log, its text JSON (`AccessLine`). */
  stream: "stdout" | "stderr" | "build" | "system" | "http";
  instance: string | null;
  deployment: string | null;
  text: string;
  /** The level the app's line says (JSON's `level`/`severity`, logfmt's `level=`, a leading `ERROR`). */
  level?: LogLevel;
  /** Part of a stack trace: `start` on its first line, `more` on the rest from its instance and stream. */
  trace?: "start" | "more";
}

export type LogLevel = "trace" | "debug" | "info" | "warn" | "error" | "fatal";
export const LOG_LEVELS: LogLevel[] = ["trace", "debug", "info", "warn", "error", "fatal"];
/** At `min` or worse: a line that says no level isn't. */
export const atLeast = (l: LogLine, min: LogLevel | "") => !min || (!!l.level && LOG_LEVELS.indexOf(l.level) >= LOG_LEVELS.indexOf(min));

/** One route's last minutes, from the access log: ids folded (`/users/:id`), no query. */
export interface RouteStat {
  method: string;
  route: string;
  requests: number;
  /** 5xx */
  errors: number;
  /** 4xx */
  client_errors: number;
  p50_ms: number;
  p95_ms: number;
  max_ms: number;
}

/** One deployment's or instance's requests in a `RouteStats` window. */
export interface SplitStat {
  deployment?: string;
  instance?: string;
  requests: number;
  errors: number;
  client_errors: number;
  p50_ms: number;
  p95_ms: number;
  max_ms: number;
}

export interface RouteStats {
  minutes: number;
  requests: number;
  /** Read only the newest 50,000 requests: the counts are theirs. */
  cut: boolean;
  /** The busiest, the most 5xx and the slowest (5 requests or more), each at most 50. */
  routes: RouteStat[];
  /** The same requests by the deployment that answered (a canary beside the live one), the busiest first. */
  deployments?: SplitStat[];
  /** And by the instance that answered. */
  instances?: SplitStat[];
}

/** A trace's root span, its duration and its spans' count. */
export interface TraceSummary {
  trace: string;
  name: string;
  service: string;
  start_ms: number;
  ms: number;
  spans: number;
  error: boolean;
}

/** A span: ids in hex, times in Unix nanoseconds. */
export interface Span {
  trace: string;
  span: string;
  parent?: string;
  name: string;
  service?: string;
  start: number;
  end: number;
  error?: boolean;
  attrs?: [string, string][];
}

/** Visitors and page views from the access log (no script, no cookie). */
/** An environment's errors, grouped from its log: a trace joined from its lines, or an error line. */
export interface ErrorGroup {
  fingerprint: string;
  kind: "python" | "java" | "node" | "go" | "ruby" | "php" | "dotnet" | "rust" | "elixir" | "line";
  title: string;
  count: number;
  first_seen: number;
  last_seen: number;
  instances: number;
  /** The newest one, whole (at most 8 KiB). */
  sample: string;
  /** Open; resolved (said again, `error.regressed`, if it comes back); muted (never said). */
  state?: "open" | "resolved" | "muted";
  /** The deployment it was first seen in. */
  first_deployment?: string | null;
}

/** One series of the app's own metrics (OpenTelemetry, traces on): a name and its attributes. */
export interface AppSeries {
  name: string;
  kind: "gauge" | "sum" | "histogram";
  unit: string;
  attrs: { key: string; value: string }[];
  /** What the points are: a gauge's value, a counter's rate a second, a histogram's mean. */
  shows: "value" | "per_second" | "mean";
  /** [unix ms, value] a bucket. */
  points: [number, number][];
}
export interface AppMetrics {
  minutes: number;
  step_minutes: number;
  series: AppSeries[];
  cut: boolean;
}

/** A merged profile's frame: its own value and its subtree's, callees largest first. */
export interface ProfileFrame {
  name: string;
  self: number;
  total: number;
  children: ProfileFrame[];
}
export type ProfileType = "cpu" | "heap";
/** The profiles an environment's instances pushed (`run.profiling`), merged: a flamegraph from `root` (at most 1,000 frames named, the rest of each frame's callees one `other`). CPU time is added up over them; heap is their average snapshot (one instance's memory in use). */
export interface Profiles {
  type: ProfileType;
  /** CPU nanoseconds over the profiles merged, or bytes in use in their average snapshot. */
  unit: "nanoseconds" | "bytes";
  minutes: number;
  deployment: string | null;
  /** How many profiles it merged. */
  profiles: number;
  /** The deployments the window has profiles of (whichever one was asked for), each one's count. */
  deployments: { deployment: string; profiles: number }[];
  cut: boolean;
  flamegraph: ProfileFrame;
}

/** A file `POST /v1/apps/import` reads: roll's own, Compose, or another platform's (Heroku's
 *  app.json with its Procfile's text, if it has one). */
export type ImportFile = { roll_toml: string } | { compose: string } | { render: string } | { fly: string } | { railway: string } | { heroku: string; procfile?: string };

/** A Web Vital's 75th percentile, rated by web.dev's thresholds. */
export interface Vital {
  p75: number;
  rating: "good" | "needs-improvement" | "poor";
  samples: number;
}
export type VitalName = "lcp" | "inp" | "cls" | "fcp" | "ttfb";
/** An uptime check: GET `path` every `every_s` (30–3600, default 60) through the environment's own proxy; passes on `status` (any 2xx/3xx when none) and, with `contains`, an answer holding it. */
export interface UptimeCheck {
  name: string;
  /** An HTTP check's; none for a TCP check. */
  path?: string;
  /** A TCP service's check: its port connected to through its own network, `contains` read in its banner. */
  tcp?: boolean;
  every_s?: number;
  timeout_s?: number;
  status?: number;
  contains?: string;
  /** A browser check: a Playwright script run in Chromium against `path` (the body of an async function given `page`, `context` and `url`; it fails by throwing). At most 16 KiB; every 300–3600 s, timeout 1–120 s. */
  browser?: string;
  /** A browser check's performance budgets: its lab metrics past any fail it. */
  budgets?: { lcp_ms?: number; cls?: number; ttfb_ms?: number; kb?: number; requests?: number };
  /** `public`: fetched over the internet as a visitor's request (DNS, a custom domain's TLS, the edge, its gates); default: through roll's own proxy. */
  from?: "roll" | "public";
  /** A public check's host: one of its active custom domains (none: its own URL). */
  host?: string;
  /** Its request beyond a GET: a header value's `${NAME}` is the environment's own variable. */
  method?: "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS";
  headers?: Record<string, string>;
  body?: string;
  /** 50–60000 ms: two passes in a row slower than this are `check.slow` (degraded), until one isn't. Not a browser check's; a TCP check's is its connect. */
  slow_ms?: number;
  /** An HTTP check's, at most 5, all must hold: a JSON value at a dotted path (`$.items.0.id`), text its answer mustn't hold, or a header holding text (never a pattern). */
  assert?: ({ json: string; equals: unknown } | { not_contains: string } | { header: string; matches: string })[];
  /** 1–5: failures in a row before down (default 2), and passes in a row before up again (default 1). */
  fail_after?: number;
  recover_after?: number;
}

export interface UptimeCheckState {
  name: string;
  /** null: not tried yet; false once it failed `fail_after` times in a row, until `recover_after` passes. */
  up: boolean | null;
  failures: number;
  last_at: number | null;
  status: number | null;
  ms: number | null;
  error: string | null;
  down_since: number | null;
  /** Two passes in a row over its `slow_ms`, until one isn't. */
  slow: boolean;
  /** A browser check's last failure kept (its screenshot and Playwright trace), as the owner knows. */
  failure_at?: number;
  /** A preview's: the deployment this result is of (production's browser checks, run on each of its heads). */
  deployment?: string;
  /** A browser check's lab metrics from its last run. */
  metrics?: { lcp_ms: number; cls: number; ttfb_ms: number; kb: number; requests: number };
  /** Its last pass was over its budgets, and how (never down). */
  over_budget?: string;
}

/** A heartbeat: something outside roll pings its URL at least every `every_s` (60–604800); one not come within that and `grace_s` (default 300) is `heartbeat.missed`. */
/** A deploy freeze: `until` (unix ms), weekly `windows` (`{ from: "fri 17:00", to: "mon 09:00" }`) in `timezone`, or always. */
export interface Freeze {
  until?: number;
  windows?: { from: string; to: string }[];
  timezone?: string;
  reason?: string;
}

/** A project's public status page: its checks and heartbeats (all, or `items`), at `url`. */
export type IncidentState = "investigating" | "identified" | "monitoring" | "resolved" | "scheduled" | "maintenance";
/** A status page's incident: a person's, or one a check going down or a heartbeat missed opened (`automatic`). */
export interface Incident {
  id: string;
  title: string;
  state: IncidentState;
  started_at: number;
  resolved_at: number | null;
  automatic: boolean;
  updates: { at: number; state: IncidentState; text: string }[];
  /** A scheduled maintenance's window (ms): `scheduled` until it begins, `maintenance` until it ends. */
  scheduled: { from: number; until: number } | null;
}

export interface StatusPage {
  title: string;
  url: string;
  items: { service: string; environment?: string; check?: string; heartbeat?: string }[];
}

export interface Heartbeat {
  name: string;
  every_s: number;
  grace_s?: number;
  added_at: number;
}

export interface HeartbeatState {
  name: string;
  last_ping_at: number | null;
  /** When the next ping is due (before the grace). */
  due_at: number;
  missed: boolean;
}

/** What visitors' browsers measured (`vitals: true`): overall and for the busiest routes. */
export interface Vitals {
  minutes: number;
  samples: number;
  metrics: Partial<Record<VitalName, Vital>>;
  routes: { route: string; samples: number; metrics: Partial<Record<VitalName, Vital>> }[];
  cut: boolean;
}

/** What browsers reported an environment's CSP blocked (`csp_reports: true`), grouped. */
export interface CspReports {
  minutes: number;
  on: boolean;
  groups: CspGroup[];
}

export interface CspGroup {
  directive: string;
  /** An origin, a scheme (`data:`), a keyword (`inline`, `eval`) or `other`. */
  blocked: string;
  /** The document's path, ids folded as `:id`. */
  path: string;
  disposition: "enforce" | "report";
  count: number;
  first_seen: number;
  last_seen: number;
}

export interface Analytics {
  minutes: number;
  /** Minutes a point of `series` stands for. */
  step: number;
  page_views: number;
  /** An address and browser a day, counted for this answer only. */
  visitors: number;
  pages: { path: string; views: number; visitors: number }[];
  /** Referring sites' hosts (never the site's own). */
  referrers: { host: string; views: number }[];
  /** The edge's country codes (Cloudflare's), where it said one. */
  countries: { country: string; views: number }[];
  /** Page views that came with UTM parameters (empty strings where one wasn't given). */
  campaigns?: { source: string; medium: string; campaign: string; views: number; visitors: number }[];
  /** From the user agent: browsers, operating systems, and `mobile`/`tablet`/`desktop`/`bot`. */
  devices?: { browsers: { browser: string; views: number }[]; os: { os: string; views: number }[]; classes: { class: string; views: number }[] };
  /** Custom events (`roll.track(name, props)` or `POST /__roll/event`), by name, each property's most common values. */
  events?: { name: string; count: number; props: Record<string, { value: string; count: number }[]> }[];
  series: { t: number; views: number; visitors: number }[];
  cut: boolean;
}

export interface Metrics {
  /** Minutes a point stands for: 1, or 60 past a week. */
  step?: number;
  minutes: number[];
  requests: number[];
  errors: number[];
  p50_ms: number[];
  p95_ms: number[];
  p99_ms: number[];
  /** Null, as `memory_bytes`: instances ran and nothing could measure them (Fargate). They're billed by their size. */
  cpu: (number | null)[];
  memory_bytes: (number | null)[];
  instances: number[];
  cold_starts: number[];
  cold_start_ms: number[];
  /** Bytes answered a minute (what egress is billed by). */
  egress_bytes: number[];
  /** Requests a minute that found every instance busy at `max_instances` (saturation). */
  over_capacity: number[];
  /** Each instance's own last hour by minute (those it has now), whatever the range. */
  by_instance?: InstanceSeries[];
  /** Its volume's size by the hour (measured hourly), and when it'd be full at its last week's pace. */
  volume?: { size_gb: number; points: { hour: number; bytes: number }[]; full_in_days: number | null };
}

/** One instance's last hour (Railway's per replica): cores in use on average each minute, and
 *  the minute's peak memory. */
export interface InstanceSeries {
  instance: string;
  deployment: string;
  minutes: number[];
  cpu: number[];
  memory_bytes: number[];
}

export interface Usage {
  /** `day` is a unix day (days since 1970-01-01, UTC); every day of the window is there. */
  days: { day: number; cpu_seconds: number; gb_seconds: number; requests: number; egress_bytes: number; build_seconds: number; stored_gb_hours: number; usd: number }[];
  total_usd: number;
}

/** Where a project's events go: a signed webhook, a Slack or a Discord incoming webhook. */
export interface NotifyTarget {
  id: string;
  project: string;
  /** `email`: the project's people `to` names, each at their account's address (never an address
   *  someone names). `chat`: cards with buttons through one of roll code's chat installs
   *  (`bindChat` makes it). */
  kind: "webhook" | "slack" | "discord" | "teams" | "googlechat" | "email" | "pagerduty" | "opsgenie" | "chat";
  /** The URL's host (the URL itself isn't returned); an email target's says who it reaches. */
  host: string;
  /** An email target's: who of the project it mails, looked up at each send. */
  to?: NotifyEmailTo;
  events: NotifyEvent[];
  /** Only these environments' events; empty: every environment's. */
  environments: string[];
  /** Only these services' events (ids); empty: every service's. */
  services: string[];
  /** Preview (ephemeral) environments' events too. */
  previews: boolean;
  /** An alert it was sent, still open and unacknowledged `after_min` on, goes to target `to` once. */
  escalate?: NotifyEscalation;
  created_at: number;
  /** Only in the answer to its creation, for a webhook: what its requests are signed with. */
  secret?: string;
}

/** A person's own email from a project (`…/notifications/me`): it only narrows what the project's
 *  email targets send them, never widens it. Nothing set: everything (`updated_at` absent). */
export interface MyNotifications {
  /** None of the project's email. */
  none: boolean;
  /** Only these of what its targets send; empty: all of it. */
  events: NotifyEvent[];
  /** Only these environments' events; empty: every one's (a project's own, spend, come anyway). */
  environments: string[];
  updated_at?: number;
  /** Whether they have a role on the project (only then does its email reach them). */
  member: boolean;
  /** Its email targets that reach them now: what they send and where from, never which services
   *  they follow or where they escalate. */
  targets: Pick<NotifyTarget, "id" | "to" | "host" | "events" | "environments" | "previews">[];
  /** The names of its services' environments, previews left out: what there is to pick from. */
  project_environments: string[];
}

/** Who an email target mails: the project's owners, its admins (and owners), everyone with a
 *  role on it, or who started the deploy (when roll knows their account and they're a member). */
export type NotifyEmailTo = "owner" | "admins" | "members" | "author";

export interface NotifyEscalation {
  /** 5–1440 minutes. */
  after_min: number;
  /** Another of the project's targets. */
  to: string;
}

/** An alert: open from its opening event until one closing it (its resolve, a deploy that
 *  works), then the project's history for 30 days. */
export interface OpenAlert {
  /** `alr_…`, the same for the whole incident. */
  id: string;
  /** Its opening event's: what a list's next page is `before`. */
  seq: number;
  kind: string;
  service: string;
  environment: string;
  /** The opening message's title. */
  about: string;
  opened_at: number;
  /** A closed one's: read by id, or listed with `state: "closed" | "all"`. */
  closed_at?: number;
  acked: { by: string; at: number } | null;
  escalated_at: number | null;
  /** A crash loop's last crash: it stays open after it until the app has shown it stays up. */
  last_at?: number;
  /** The deployment it's about; a crash loop's: the one that crashed last. */
  deployment?: string;
}

export type NotifyEvent =
  | "alert.acked"
  | "alert.anomaly"
  | "attack.mode"
  | "deploy.started"
  | "scale.out"
  | "scale.in"
  | "instance.crashed"
  | "deploy.failed"
  | "deploy.base_updated"
  | "rollout.waiting"
  | "deploy.ready"
  | "crash_loop"
  | "deploy.active"
  | "spend.alert"
  | "spend.spike"
  | "spend.limit"
  | "alert.memory"
  | "alert.cpu"
  | "alert.metric"
  | "alert.errors"
  | "alert.latency"
  | "alert.capacity"
  | "alert.log"
  | "alert.route"
  | "visit.admitted"
  | "visit.denied"
  | "error.new"
  | "error.regressed"
  | "cron.failed"
  | "job.failed"
  | "domain.active"
  | "domain.expiring"
  | "domain.expired"
  | "domain.tls_failed"
  | "volume.backup_failed"
  | "volume.full"
  /** A copy that follows its source is a day from being ended as abandoned. */
  | "data.copy_expiring"
  /** A followed copy's end keeps failing to drop the source's slot (data.sql: what to run there). */
  | "data.copy_slot_left"
  /** A saved query's link stopped reading because its maker can't any more (data: link, saved, name, maker, why, database), once a day a link. */
  | "data.link_stopped"
  | "check.down"
  | "check.slow"
  | "heartbeat.missed"
  | "deploy.vulnerable"
  | "alert.slo"
  | "alert.csp"
  /** Somebody sent a static site's form. */
  | "form.submitted"
  /** A rotated link's old credential still not revoked after an hour of tries. */
  | "link.revoke_failed"
  /** The addresses services connect out from changed (data: project, ips, was). */
  | "apps.egress_ips.changed"
  /** Every `audit.*` entry: who changed what (never paged). */
  | "audit";

/** A copy that follows its source (docs/apps/http-api.md, `CopyFollow`). */
export type CopyFollow = {
  /** The copy's job. */
  id: string;
  database: string;
  state: "copying" | "following" | "cutting_over" | "ending";
  /** The subscription's and the source's slot's name. */
  subscription: string;
  publication: string;
  made_publication: boolean;
  started_at: number;
  following_since: number | null;
  /** When it's ended as abandoned unless it's cut over or canceled. */
  ends_at: number | null;
  lag: {
    enabled: boolean;
    worker: boolean;
    received_lsn: string | null;
    applied_lsn: string | null;
    behind_bytes: number | null;
    last_message_at: number | null;
    apply_errors: number;
  } | null;
  /** What ending it couldn't do, with the SQL to run on the source. */
  said: string | null;
};

export type CutoverLeft = { name: string; place: "environment" | "service_folder" | "project_secrets" | "link" };
/** A cutover's answer: each step's outcome, in order, up to the first that failed. */
export type CopyCutover = {
  id: string;
  ok: boolean;
  /** Variables it took out, which led to the old database: also where a later step failed. The same name can stand in two places. */
  removed?: CutoverLeft[];
  /** Variables that still lead to the old database; null when they couldn't be read. */
  still_old?: CutoverLeft[] | null;
  steps: { step: "maintenance" | "caught_up" | "sequences" | "source_quiet" | "ended" | "redeployed" | "serving" | "put_back"; ok: boolean; said: string }[];
};

/** HTML of an environment's own the proxy puts in every page (Netlify's snippet injection). */
export interface Snippet {
  at: "head" | "body_end";
  html: string;
}

/** An entry of the event log (`GET /v1/apps/events`, a service's `…/activity`). */
export interface AppEvent {
  seq: number;
  at: number;
  kind: string;
  service: string;
  environment: string;
  deployment: string | null;
  data: Record<string, unknown>;
}

/** One setting an audit entry says changed (`data.changes`): its value before and after when
 *  it's plain, only its key when it can hold a secret or is long. */
export interface AuditChange {
  key: string;
  before?: unknown;
  after?: unknown;
}

/** What a project's audit log is narrowed to (`GET …/projects/{project}/activity`). */
export type ProjectActivityQuery = {
  service?: string;
  actor?: string;
  /** A kind without `audit.`; `drain` takes `drain.added` too. */
  action?: string;
  /** Older than this entry's `seq`: the next page back. */
  before?: number;
  /** 1–200, default 50. */
  limit?: number;
};

/** A project's log drain: where its services' runtime output is POSTed (NDJSON). */
export type DrainSource = "runtime" | "http" | "build" | "audit" | "traces" | "metrics";

export interface DrainSettings {
  sources?: DrainSource[];
  environments?: string[];
  services?: string[];
  previews?: boolean;
  /** `{name: value}`: a vendor's key (DD-API-KEY, Authorization); sealed. */
  headers?: Record<string, string>;
}

/** At home in another project, said only to who sees that one (anyone else, and where it's at home
 *  in none: `not_ours`), not on this project's canvas any more, or nothing has its id or name any more. */
export type DrainStop = "elsewhere" | "not_ours" | "off_canvas" | "gone";

export interface LogDrain {
  id: string;
  project: string;
  host: string;
  created_at: number;
  /** What it's sent: the instances' output, the requests (a line each), the builds. */
  sources: DrainSource[];
  /** Only these environments' (empty: every one). */
  environments: string[];
  /** Only these services' (ids; empty: every one). */
  services: string[];
  /** Preview environments' too, and a preview's services on roll's own runtime (in its `pv-`
   *  environment, with no service id, so never to a drain narrowed to services). */
  previews: boolean;
  /** The names of the headers it's sent with; their values are sealed, never shown. */
  headers: string[];
  /** How its lines go: roll's signed NDJSON, OpenTelemetry logs (OTLP/HTTP JSON), syslog (RFC 5424 over TLS), or NDJSON objects in an S3 bucket. */
  format: DrainFormat;
  /** A search drain's only: each environment's finished minutes (requests, latency, CPU, memory,
   *  instances) and each instance's go to its metrics data stream too. */
  metrics?: boolean;
  /** A search drain's metrics data stream (`metrics-roll.apps.otel-<namespace>`), once it has one. */
  metrics_stream?: string;
  /** A search drain's only: the roll search cluster it writes to (the `search` it was made with). */
  cluster?: string;
  /** A search drain's only: its logs data stream (`logs-roll.apps-<namespace>`). */
  stream?: string;
  /** A search drain's only: for how many days its streams keep what they get (absent: it was made before roll wrote that down). */
  retention_days?: number;
  /** Why it's sent nothing, where the server says so. */
  stopped?: DrainStop;
  /** Lines it never got since it was made, and when the last were counted (unix ms): ones that didn't go after three tries, and the oldest past what it holds. */
  dropped?: { lines: number; at: number };
  /** Only in the answer that made it. */
  secret?: string;
}

/** A static site's form that has kept submissions. */
export interface SiteForm {
  name: string;
  submissions: number;
  last_at: number;
}

/** What someone sent through a form: its fields as they came. */
export interface FormSubmission {
  id: string;
  created_at: number;
  fields: { name: string; value: string }[];
}

/** `search`: a drain into a roll search cluster (made with `search`, never asked for as a format). */
export type DrainFormat = "ndjson" | "otlp" | "syslog" | "s3" | "search";

/** A project's monthly spend limits (US dollars at roll's prices, the calendar month in UTC). */
export interface SpendLimits {
  alert_usd: number | null;
  hard_usd: number | null;
  month_usd: number;
  /** Past `hard_usd` this month: its services are stopped, nothing wakes or deploys. */
  capped: boolean;
}

export interface NotifyDelivery {
  id: string;
  event: number;
  kind: string;
  status: "pending" | "delivered" | "failed";
  attempts: number;
  code: number | null;
  error: string | null;
  at: number;
}

export type RunStatus = "running" | "succeeded" | "failed" | "skipped" | "timed_out" | "canceled";

export interface CronRun {
  id: string;
  deployment: string;
  status: RunStatus;
  exit_code: number | null;
  started_at: number;
  finished_at: number | null;
  /** Which try of its due time (1: the first; `run.retries` more may follow a failure). */
  attempt: number;
}

/** A one-off command in a fresh container of the active deployment (`roll apps run`). */
/** A volume's backup in object storage (`…/volume/backups`). */
export interface Backup {
  id: string;
  at: number;
  size: number;
}
/** A backup or a restore of a volume: it goes on by itself, one at a time (`Environment.volume_work`). */
export interface VolumeWork {
  id: string;
  kind: "backup" | "restore";
  /** Who asked for it; null for its own schedule's. */
  actor: string | null;
  /** The one it made (null until then), or the one it restores. */
  backup: string | null;
  /** The environment a restore's backup is of, when it's another. */
  from?: string;
  /** The backup a restore made of what was there. */
  before?: string;
  started_at: number;
  /** Null while it goes on. */
  finished_at: number | null;
  /** A restore whose files can't be put in place yet: nothing runs until they are, and roll keeps trying. */
  stuck?: { since: number; why: string };
  error?: string;
}

/** An environment's private network into the customer's own (docs/apps/http-api.md, `…/private-network`). */
export interface PrivateNetwork {
  kind: "wireguard" | "tailscale";
  /** roll://ENV/KEY: the WireGuard config's or Tailscale auth key's secret, never the value. */
  secret: string;
  /** A Tailscale node's control server when it isn't Tailscale's (Headscale). */
  login_server?: string | null;
  routes: { name: string; target: string }[];
  /** `running`, `failed: why`, or `waiting for a deploy`. */
  status: string;
}

/** A short-lived container to run commands in (docs/apps/http-api.md, `…/sandboxes`). */
export interface Sandbox {
  id: string;
  service: string;
  environment: string;
  image: string;
  cpu: number;
  memory_mb: number;
  /** It has the live deployment's variables and files. */
  variables: boolean;
  /** `none`: a network of its own (the internet, nothing of the project). */
  network: "none" | "environment";
  created_at: number;
  expires_at: number;
}

export interface SandboxRun {
  /** null: killed at its timeout. */
  exit_code: number | null;
  timed_out: boolean;
  stdout: string;
  stderr: string;
  /** A stream had more than 1 MiB: the rest was dropped. */
  truncated: boolean;
}

export interface Job {
  id: string;
  deployment: string;
  command: string;
  /** Containers it ran, each with ROLL_TASK_INDEX and ROLL_TASK_COUNT. */
  tasks?: number;
  /** Tries after a task's failure (0–5), each with ROLL_TASK_ATTEMPT. */
  retries?: number;
  /** Tasks running at once. */
  parallelism?: number;
  /** Who started it, as a deployment's: none for roll's own. */
  actor?: string;
  /** The schedule it's a run of, when it was due or run by hand. */
  schedule?: string;
  status: RunStatus;
  exit_code: number | null;
  started_at: number;
  finished_at: number | null;
}

// ── routes ──

const dep = (id: string, e: string, d: string) => `${env(id, e)}/deploys/${enc(d)}`;

/** Why roll apps refused, where a page acts on it (docs/apps/http-api.md, "Error codes": the
 *  same list, and apps-control's `Code`). A refusal with none says all it has in its status. */
export const APPS_ERROR_CODES = [
  "frozen",
  "held",
  "needs_approval",
  "paused",
  "spend_limit",
  "not_deployed",
  "image_gone",
  "stale",
  "name_taken",
  "domain_held",
  "dns_conflict",
  "move_blocked",
  "secrets_switch",
  "already_offered",
  "limit_reached",
  "idempotency_key_reused",
  "no_registry",
  "region_unavailable",
] as const;
export type AppsErrorCode = (typeof APPS_ERROR_CODES)[number];

/** Whether `e` is roll apps' refusal for that reason: its `code`, never its words. */
export function refused(e: unknown, code: AppsErrorCode): boolean {
  return e instanceof ApiError && e.code === code;
}

/** Where to ask for an approved reveal when `e` is roll secrets' `reveal_approval_required` or
 *  `lasting_approval_required` (roll apps answers them as secrets does, with the page to ask on as
 *  `link`), else null. */
export function approvalLink(e: unknown): string | null {
  if (!(e instanceof ApiError) || (e.code !== "reveal_approval_required" && e.code !== "lasting_approval_required")) return null;
  const link = (e.body as { link?: unknown } | undefined)?.link;
  return typeof link === "string" && link.startsWith("/dashboard/") ? link : null;
}

/** Whether rolld's gate refused `e` because roll apps is for roll's admins for now (a signed-in
 *  person who isn't one): its `code`, never its words. */
export function isOperatorOnly(e: unknown): boolean {
  return e instanceof ApiError && e.status === 403 && e.code === "operator_only";
}

/** A call made with `fetch` here (a body that isn't JSON) refuses as `call` does. */
function refusal(res: Response, data: { error?: string; code?: unknown } | null): ApiError {
  return new ApiError(data?.error ?? `${res.status} ${res.statusText}`.trim(), res.status, typeof data?.code === "string" ? data.code : undefined);
}

/** `fetch` that says how much of `body` is there: only this older way of asking does. Closing the tab asks first. */
const post = (to: string, init: RequestInit, body: Blob, sent: (share: number) => void) => {
  const stay = (e: BeforeUnloadEvent) => e.preventDefault();
  window.addEventListener("beforeunload", stay);
  return new Promise<Response>((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("POST", to);
    xhr.withCredentials = init.credentials === "include";
    new Headers(init.headers).forEach((v, k) => xhr.setRequestHeader(k, v));
    xhr.upload.onprogress = (e) => sent(e.total ? e.loaded / e.total : 0);
    xhr.onload = () => resolve(new Response(xhr.responseText || null, { status: xhr.status, statusText: xhr.statusText }));
    // Cloudflare turns away a body over 100 MB, in an answer a page can't read. `roll up` goes the same way.
    xhr.onerror = () => reject(body.size > 100e6 ? new Error(`it's ${Math.round(body.size / 1e6)} MB packed, and 100 MB is the most that goes at once. Connect a repository in Settings to deploy it from there.`) : new Unreachable());
    xhr.send(body);
  }).finally(() => window.removeEventListener("beforeunload", stay));
};

export interface LogQuery {
  tail?: number;
  /** Runtime logs only: unix ms. */
  since?: number;
}

/** Goes past a deploy freeze. */
const PAST = { "x-roll-override": "1" };

/** An older server has an alert under its project, and lets it be taken only: not over from somebody, nor given back. */
let onlyTaken = false;
export const canPassAlerts = () => !onlyTaken;
const older = (e: unknown) => noRoute(e) && (onlyTaken = true);

export const appsApi = {
  ...servicesApi,
  overview: () => call<Overview>("GET", "/v1/apps"),
  health: () => call<AppsHealth>("GET", "/v1/apps/health"),
  plan: (req: PlanRequest) => call<Plan>("POST", "/v1/apps/plan", req),
  quote: (run: Partial<Run>) => call<Quote>("POST", "/v1/apps/quote", { run }),
  /** The SSH listener's address and host key. */
  sshInfo,
  /** Where services may run here. */
  regions: () => call<Region[]>("GET", "/v1/apps/regions"),
  /** The addresses services connect out from. */
  egressIps: () => call<EgressIps>("GET", "/v1/apps/egress-ips"),
  /** The folders of a repo's or a Git URL's tree that build on their own (a monorepo's apps). */
  roots: (req: { repo: string } | { git: string; branch?: string; git_login?: { username: string; password: string } }) => call<{ roots: RootCandidate[] }>("POST", "/v1/apps/plan", { ...req, roots: true }),
  /** The project as roll.toml: `databases` names what its services link (`{"postgres:<id>": "db"}`). */
  /** The project's own preview domain (a wildcard its preview environments answer under). */
  statusPage: (project: string) => call<StatusPage>("GET", `/v1/apps/projects/${enc(project)}/status-page`),
  putStatusPage: (project: string, body: { title?: string; items?: StatusPage["items"] }) => call<StatusPage>("PUT", `/v1/apps/projects/${enc(project)}/status-page`, body),
  postIncident: (project: string, body: { title: string; state?: string; text: string; starts_at?: number; ends_at?: number }) => call<{ id: string }>("POST", `/v1/apps/projects/${enc(project)}/status-page/incidents`, body),
  incidents: (project: string) => call<{ incidents: Incident[] }>("GET", `/v1/apps/projects/${enc(project)}/status-page/incidents`).then((r) => r.incidents),
  updateIncident: (project: string, incident: string, body: { state: IncidentState; text: string }) => call<null>("POST", `/v1/apps/projects/${enc(project)}/status-page/incidents/${enc(incident)}/updates`, body),
  deleteStatusPage: (project: string) => call<void>("DELETE", `/v1/apps/projects/${enc(project)}/status-page`),
  silences: (id: string, e: string) => call<Silence[]>("GET", `${env(id, e)}/silences`),
  addSilence: (id: string, e: string, body: { until?: number; reason: string; alerts?: string[]; every?: Silence["every"] }) => call<Silence>("POST", `${env(id, e)}/silences`, body),
  endSilence: (id: string, e: string, sid: string) => call<null>("DELETE", `${env(id, e)}/silences/${enc(sid)}`),
  board: (project: string) => call<{ panels: BoardPanel[] }>("GET", `/v1/apps/projects/${enc(project)}/board`),
  traffic: (project: string, since: number) => call<ProjectTraffic>("GET", `/v1/apps/projects/${enc(project)}/traffic?since=${since}`),
  putBoard: (project: string, panels: BoardPanel[]) => call<{ panels: BoardPanel[] }>("PUT", `/v1/apps/projects/${enc(project)}/board`, { panels }),
  statusDomain: (project: string) => call<Domain>("GET", `/v1/apps/projects/${enc(project)}/status-page/domain`),
  setStatusDomain: (project: string, hostname: string) => call<Domain>("POST", `/v1/apps/projects/${enc(project)}/status-page/domain`, { hostname }),
  verifyStatusDomain: (project: string) => call<Domain>("POST", `/v1/apps/projects/${enc(project)}/status-page/domain/verify`),
  removeStatusDomain: (project: string) => call<null>("DELETE", `/v1/apps/projects/${enc(project)}/status-page/domain`),
  previewDomain: (project: string) => call<Domain>("GET", `/v1/apps/projects/${enc(project)}/preview-domain`),
  setPreviewDomain: (project: string, hostname: string) => call<Domain>("POST", `/v1/apps/projects/${enc(project)}/preview-domain`, { hostname }),
  verifyPreviewDomain: (project: string) => call<Domain>("POST", `/v1/apps/projects/${enc(project)}/preview-domain/verify`),
  removePreviewDomain: (project: string) => call<null>("DELETE", `/v1/apps/projects/${enc(project)}/preview-domain`),
  exportProject: (project: string, databases: Record<string, string>) => call<{ roll_toml: string; notes: string[] }>("POST", `/v1/apps/projects/${enc(project)}/export`, { databases }),
  /** A roll.toml or Compose file read as a project (nothing made). */
  importProject: (file: ImportFile | { repo: string; revision?: string } | { git: string; branch?: string }) => call<ProjectImport>("POST", "/v1/apps/import", file),

  /** Makes the service and places its card; a repo or an image source deploys to production at once. In its project's address, because `/v1/apps/services` takes one only from roll's own admins. */
  create: (body: NewService) =>
    call<Service>("POST", `/v1/apps/projects/${enc(body.project)}/services`, body).catch((e: unknown) => madeAnyway(e, () => servicesApi.services(body.project), (s) => s.name === body.name)),
  service: (id: string) => call<Service>("GET", svc(id)),
  update: (id: string, patch: ServicePatch) => call<Service>("PATCH", svc(id), patch),
  /** Deletes it until it's restored (48 hours); a deleted service's delete deletes it for good. */
  /** 204 (null) for a delete; a deleted service's is for good, and says what became of its roll secrets folders when it had any. */
  remove: (id: string) =>
    call<{ secrets: { deleted: string[]; kept: { environment: string; kept: string }[] } } | null>("DELETE", svc(id)),
  /** Move it to another project of the same owner (refused, naming them, while it's tied to its own). `switch`: it runs with that project's secrets from then on, which it's refused without while it gets any (`secrets_switch`). */
  move: (id: string, project: string, secrets?: "switch") => call<{ id: string; project: string; redeployed: { environment: string; deployment: string }[]; failed: { environment: string; error: string }[]; left_out?: string[] }>("POST", `${svc(id)}/move`, { project, secrets }),
  /** Offer it to a project of another owner, whose admin accepts it within 7 days. */
  offerTransfer: (id: string, project: string) => call<Transfer>("POST", `${svc(id)}/transfer`, { project }),
  serviceTransfers: (id: string) => call<Transfer[]>("GET", `${svc(id)}/transfers`),
  /** Offered to the project and from it. */
  projectTransfers: (project: string) => call<Transfer[]>("GET", `/v1/apps/projects/${enc(project)}/transfers`),
  acceptTransfer: (id: string) => call<TransferAccepted>("POST", `/v1/apps/transfers/${enc(id)}/accept`),
  /** Either side: the offerer cancels, the target declines. */
  cancelTransfer: (id: string) => call<Transfer>("POST", `/v1/apps/transfers/${enc(id)}/cancel`),
  deletedServices: (project?: string) => call<DeletedService[]>("GET", `/v1/apps/services${qs({ project, deleted: "true" })}`),
  restoreService: (id: string) => call<Service>("POST", `${svc(id)}/restore`),

  links: (id: string) => call<Link[]>("GET", `${svc(id)}/links`),
  /** `all`: every kind of event (its timeline), not only what people changed. */
  activity: (id: string, all = false, before?: number) => call<AppEvent[]>("GET", `${svc(id)}/activity${qs({ all: all || undefined, before })}`),
  /** A project's audit log: its own changes and every service's, newest first. */
  projectActivity: (project: string, q: ProjectActivityQuery = {}) => call<AppEvent[]>("GET", `/v1/apps/projects/${enc(project)}/activity${qs(q)}`),
  unlink: (id: string, kind: LinkKind, ref: string) => call<null>("DELETE", `${svc(id)}/links/${kind}/${enc(ref)}`),
  /** A new credential for the link, its environments redeployed with it; the old one is revoked once nothing runs with it. */
  rotateLink: (id: string, kind: LinkKind, ref: string, environment?: string) =>
    call<Rotation>("POST", `${svc(id)}/links/${kind}/${enc(ref)}/rotate`, environment ? { environment } : {}),

  environments: (id: string) => call<Environment[]>("GET", `${svc(id)}/environments`),
  environment: (id: string, e: string) => call<Environment>("GET", env(id, e)),
  notifyTargets: (project: string) => call<NotifyTarget[]>("GET", `/v1/apps/projects/${enc(project)}/notifications`),
  drains: (project: string) => call<LogDrain[]>("GET", `/v1/apps/projects/${enc(project)}/drains`),
  /** A drain to a URL, or (`bucket`) into a roll storage bucket on the project, an `s3` drain with a key roll mints for it. */
  addDrain: (project: string, body: ({ url: string; format?: DrainFormat } | { bucket: string; prefix?: string } | { search: string; namespace?: string; retention_days?: number; metrics?: boolean }) & DrainSettings) => call<LogDrain>("POST", `/v1/apps/projects/${enc(project)}/drains`, body),
  /** Its sources, filters and headers (given ones replace; `headers` replaces them all); its URL and secret stay.
   *  `metrics`: a search drain's minutes on or off (on, for one without a metrics data stream, makes it). */
  updateDrain: (project: string, id: string, body: DrainSettings & { metrics?: boolean }) => call<LogDrain>("PATCH", `/v1/apps/projects/${enc(project)}/drains/${enc(id)}`, body),
  /** One that's `stopped` goes into another cluster or bucket of the same kind, everything else kept (409 if it isn't stopped). */
  moveDrain: (project: string, id: string, into: { search: string } | { bucket: string }) => call<LogDrain>("PATCH", `/v1/apps/projects/${enc(project)}/drains/${enc(id)}`, into),
  testDrain: (project: string, id: string) => call<{ ok: boolean; code: number | null; error: string | null }>("POST", `/v1/apps/projects/${enc(project)}/drains/${enc(id)}/test`),
  /** A static site's forms with submissions kept. */
  forms: (id: string, e: string) => call<SiteForm[]>("GET", `${env(id, e)}/forms`),
  /** A form's submissions in the clear (a reveal), the newest first. */
  formSubmissions: (id: string, e: string, form: string, before?: string) => call<FormSubmission[]>("GET", `${env(id, e)}/forms/${encodeURIComponent(form)}/submissions${before ? `?before=${encodeURIComponent(before)}` : ""}`),
  deleteFormSubmission: (id: string, e: string, form: string, sub: string) => call<null>("DELETE", `${env(id, e)}/forms/${encodeURIComponent(form)}/submissions/${encodeURIComponent(sub)}`),
  removeDrain: (project: string, id: string) => call<null>("DELETE", `/v1/apps/projects/${enc(project)}/drains/${enc(id)}`),
  limits: (project: string) => call<SpendLimits>("GET", `/v1/apps/projects/${enc(project)}/limits`),
  /** The project's image signing rule: cosign public keys and whether image services must meet them. */
  /** `roll_key`: the public key that signs the project's builds' provenance. */
  signing: (project: string) => call<{ keys: string[]; required: boolean; roll_key: string }>("GET", `/v1/apps/projects/${enc(project)}/signing`),
  setSigning: (project: string, body: { keys: string[]; required?: boolean }) => call<{ keys: string[]; required: boolean; roll_key: string }>("PUT", `/v1/apps/projects/${enc(project)}/signing`, body),
  deleteSigning: (project: string) => call<void>("DELETE", `/v1/apps/projects/${enc(project)}/signing`),
  /** A month's use by service and environment (this one by default), most costly first. */
  projectUsage: (project: string, month?: string) => call<ProjectUsage>("GET", `/v1/apps/projects/${enc(project)}/usage${qs({ month })}`),
  setLimits: (project: string, body: { alert_usd: number | null; hard_usd: number | null }) => call<SpendLimits>("PUT", `/v1/apps/projects/${enc(project)}/limits`, body),
  /** PagerDuty takes its integration's `routing_key`, Opsgenie its `api_key` (sealed, never returned), each with a `region`. */
  /** A `chat` target: the project's events as cards in a channel of one of roll code's chat
   *  installs, with buttons a person presses to act as themselves. A person's call (the caller
   *  must administer the install; a token is refused). */
  bindChat: (project: string, body: { install: string; channel: string; events?: NotifyEvent[]; environments?: string[]; services?: string[]; previews?: boolean; escalate?: NotifyEscalation }) =>
    call<NotifyTarget>("POST", `/v1/apps/projects/${enc(project)}/chat`, body),
  addNotifyTarget: (project: string, body: { kind: NotifyTarget["kind"]; url?: string; routing_key?: string; api_key?: string; region?: "us" | "eu"; to?: NotifyEmailTo; events?: NotifyEvent[]; environments?: string[]; services?: string[]; previews?: boolean; escalate?: NotifyEscalation }) => call<NotifyTarget>("POST", `/v1/apps/projects/${enc(project)}/notifications`, body),
  /** Its events and filters, and an email target's `to` (given ones replace); its URL and secret stay. */
  updateNotifyTarget: (project: string, id: string, body: { events?: NotifyEvent[]; environments?: string[]; services?: string[]; previews?: boolean; escalate?: NotifyEscalation | null; to?: NotifyEmailTo }) =>
    call<NotifyTarget>("PATCH", `/v1/apps/projects/${enc(project)}/notifications/${enc(id)}`, body),
  /** A project's alerts, newest first: the open ones, or with `state` its history, a page of at
   *  most `limit` (100) opened before the alert whose `seq` is `before`. */
  alerts: (project: string, q: { state?: "open" | "closed" | "all"; before?: number; limit?: number } = {}) => call<OpenAlert[]>("GET", `/v1/apps/projects/${enc(project)}/alerts${qs(q)}`),
  alert: (project: string, id: string) => call<OpenAlert>("GET", `/v1/apps/projects/${enc(project)}/alerts/${enc(id)}`),
  /** Who took it first keeps it, unless `over` names them: 409 `stale` when somebody else has it by now. */
  ackAlert: async (a: Pick<OpenAlert, "id" | "service" | "environment">, project: string, over?: string) => {
    if (!onlyTaken)
      try {
        return await call<OpenAlert>("POST", `${env(a.service, a.environment)}/alerts/${enc(a.id)}/ack`, over ? { over } : undefined);
      } catch (e) {
        if (!older(e) || over) throw e;
      }
    return call<OpenAlert>("POST", `/v1/apps/projects/${enc(project)}/alerts/${enc(a.id)}/ack`);
  },
  /** Nobody has it any more, and its escalation starts again. */
  unackAlert: (a: Pick<OpenAlert, "id" | "service" | "environment">) =>
    call<OpenAlert>("DELETE", `${env(a.service, a.environment)}/alerts/${enc(a.id)}/ack`).catch((e: unknown) => {
      older(e);
      throw e;
    }),
  /** The signed-in person's own email from the project (400 for the operator: no person). */
  myNotifications: (project: string) => call<MyNotifications>("GET", `/v1/apps/projects/${enc(project)}/notifications/me`),
  /** Replaces it: `{}` is everything again. */
  setMyNotifications: (project: string, body: { none?: boolean; events?: NotifyEvent[]; environments?: string[] }) =>
    call<MyNotifications>("PUT", `/v1/apps/projects/${enc(project)}/notifications/me`, body),
  removeNotifyTarget: (project: string, id: string) => call<null>("DELETE", `/v1/apps/projects/${enc(project)}/notifications/${enc(id)}`),
  testNotifyTarget: (project: string, id: string) => call<{ ok: boolean; code: number | null; error: string | null }>("POST", `/v1/apps/projects/${enc(project)}/notifications/${enc(id)}/test`),
  notifyDeliveries: (project: string, id: string) => call<NotifyDelivery[]>("GET", `/v1/apps/projects/${enc(project)}/notifications/${enc(id)}/deliveries`),
  /** A delivered or failed one sent again from its first try (409 for a page resolved since). */
  redeliver: (project: string, id: string, delivery: string) =>
    call<NotifyDelivery>("POST", `/v1/apps/projects/${enc(project)}/notifications/${enc(id)}/deliveries/${enc(delivery)}/redeliver`),
  putRegistry: (id: string, body: { username: string; password: string; server?: string }) => call<Service>("PUT", `${svc(id)}/registry`, body),
  deleteRegistry: (id: string) => call<Service>("DELETE", `${svc(id)}/registry`),
  putGitLogin: (id: string, body: { username: string; password: string } | { username: string; secret: string }) => call<Service>("PUT", `${svc(id)}/git-login`, body),
  deleteGitLogin: (id: string) => call<Service>("DELETE", `${svc(id)}/git-login`),
  connectGitHub: (id: string) => call<Service>("PUT", `${svc(id)}/github`),
  disconnectGitHub: (id: string) => call<Service>("DELETE", `${svc(id)}/github`),
  putEnvironment: (id: string, e: string, body: EnvironmentPut) => call<Environment>("PUT", env(id, e), body),
  /** A one-use way into a sign-in-gated environment, as the signed-in person: the URL to go on to. */
  visit: (id: string, e: string, to: string, state: string) => call<{ url: string }>("POST", `${env(id, e)}/visit`, { to, state }),
  removeEnvironment: (id: string, e: string) => call<null>("DELETE", env(id, e)),

  /** `past`: also while its deploys are stopped (admin; the audit log keeps it). */
  deploy: (id: string, e: string, body: NewDeploy = {}, past = false) => call<DeployAnswer>("POST", `${env(id, e)}/deploys`, body, past ? PAST : undefined),
  /** Newest first, 100 at most; `before` (the last one's `created_at`): the page after it. */
  /** An environment's deploys, newest first, narrowed by state, who made them, or their message or commit (`q`). */
  deploys: (id: string, e: string, before?: number, f: DeployFilter = {}) => call<Deployment[]>("GET", `${env(id, e)}/deploys${qs({ before, ...f })}`),
  /** Every environment's deploys of a service, narrowed the same way. */
  serviceDeploys: (id: string, before?: number, f: DeployFilter = {}) => call<Deployment[]>("GET", `${svc(id)}/deploys${qs({ before, ...f })}`),
  deployment: (id: string, e: string, d: string) => call<Deployment>("GET", dep(id, e, d)),
  /** What a repo deployment brings over the live one (for the live one, the one before it). */
  commits: (id: string, e: string, d: string) => call<DeployCommits>("GET", `${dep(id, e, d)}/commits`),
  slo: (id: string, e: string) => call<SloReport>("GET", `${env(id, e)}/slo`),
  sbom: (id: string, e: string, d: string) => call<unknown>("GET", `${dep(id, e, d)}/sbom`),
  /** Its image's signed SLSA provenance (a DSSE envelope), when roll built it. */
  provenance: (id: string, e: string, d: string) => call<ProvenanceEnvelope>("GET", `${dep(id, e, d)}/provenance`),
  /** A failed deployment explained by its repo owner's model: kept, unless `again` asks anew (charged again). */
  explain: (id: string, e: string, d: string, again = false) => call<Explanation>("POST", `${dep(id, e, d)}/explain${qs({ again })}`),
  vulnerabilities: (id: string, e: string, d: string) => call<{ scan: ScanSummary | null; vulnerabilities: Vulnerability[] }>("GET", `${dep(id, e, d)}/vulnerabilities`),
  buildLog: (id: string, e: string, d: string, q: LogQuery = {}) => call<LogLine[]>("GET", `${dep(id, e, d)}/logs${qs({ tail: q.tail })}`),
  /** `keepVariables`: its image with the variables as they are now (after a rotated secret), not as they were then. */
  /** Keep a deployment from pruning (`on`), or let it go again. */
  /** A folder upload's files as deployed (kept until it's pruned). */
  source: (id: string, e: string, d: string) => call<{ files: { path: string; bytes: number; link?: string }[]; truncated: boolean }>("GET", `${dep(id, e, d)}/source`),
  /** A function's files as its newest upload in `e` has them (`GET …/function`), for its editor. */
  functionFiles: (id: string, e: string) => call<{ files: { path: string; text: string }[]; deployment: string | null }>("GET", `${env(id, e)}/function`),
  /** A request of your own to the environment, through roll past its gates (a function's "Send a request"; a path, never a host). */
  sendRequest: (id: string, e: string, ask: SendAsk) => call<SentAnswer>("POST", `${env(id, e)}/fetch`, ask),
  /** One of them: its text when it's UTF-8 and at most 1 MiB. */
  sourceFile: (id: string, e: string, d: string, path: string) => call<{ path: string; bytes: number; text?: string }>("GET", `${dep(id, e, d)}/source${qs({ path })}`),
  /** A static build's files as served, or one of them (`path`). */
  output: (id: string, e: string, d: string, path?: string) => call<{ files?: { path: string; bytes: number }[]; truncated?: boolean; path?: string; bytes?: number; text?: string }>("GET", `${dep(id, e, d)}/output${qs({ path })}`),
  pin: (id: string, e: string, d: string, on: boolean) => call<Deployment>(on ? "POST" : "DELETE", `${dep(id, e, d)}/pin`),
  rollback: (id: string, e: string, d: string, keepVariables = false, past = false) => call<Deployment>("POST", `${dep(id, e, d)}/rollback`, keepVariables ? { keep_variables: true } : undefined, past ? PAST : undefined),
  /** What a rollback to `d` with its data would rewind (`dry_run`): each database, the time it goes back to, whether the caller may. */
  rollbackPlan: (id: string, e: string, d: string) => call<DataRollbackPlan>("POST", `${dep(id, e, d)}/rollback`, { data: true, dry_run: true }),
  /** A rollback to `d` with its data: maintenance, each database rewound as the caller, the image, out of maintenance (it goes on in the background). */
  rollbackWithData: (id: string, e: string, d: string, keepVariables = false) => call<DataRollback>("POST", `${dep(id, e, d)}/rollback`, { data: true, ...(keepVariables ? { keep_variables: true } : {}) }),
  /** The environment's newest rollback with its data, as it goes. */
  dataRollback: (id: string, e: string) => call<DataRollback>("GET", `${env(id, e)}/data-rollback`),
  /** Back to the one live before what runs (the server walks back through rollbacks). */
  /** `from`: the deployment the caller saw live; a 409 once another is, or while a rollback is on its way. */
  rollbackPrevious: (id: string, e: string, from?: string) => call<Deployment>("POST", `${env(id, e)}/rollback`, from ? { from } : undefined),
  /** A person's approval of a deployment waiting at ready; the last one needed puts it live. */
  approve: (id: string, e: string, d: string) => call<{ deployment: string; approved_by: string[]; needed: number; live: string | null; waiting?: string }>("POST", `${dep(id, e, d)}/approve`),
  /** The live image again with the current variables and settings: no build, same revision. */
  redeploy: (id: string, e: string, body: { message?: string } = {}, past = false) => call<DeployAnswer>("POST", `${env(id, e)}/redeploy`, body, past ? PAST : undefined),
  pushStates: (id: string, e: string) => call<PushState[]>("GET", `${env(id, e)}/push`),
  /** A new `ROLL_CONFIG_URL` token (a leaked address): the old one reads until a deploy made after it is live. */
  rotateConfig: (id: string, e: string) => call<Environment>("POST", `${env(id, e)}/config/rotate`),
  /** A template's password changed in its server, the services that link it redeployed with it; the old one revoked once nothing that linked it before runs. */
  rotateTemplate: (id: string, e: string) => call<TemplateRotation>("POST", `${env(id, e)}/template/rotate`),
  /** `source`: a linked roll Postgres' (`pg:<ref>`: its tables and views in every schema but its own, read as you), else the template database's. */
  templateTables: (id: string, e: string, source?: `pg:${string}`) => call<TemplateTables>("GET", `${env(id, e)}/template/tables${qs({ source })}`),
  /** In `database` (a template's, when it isn't the app's), or a linked roll Postgres' (`source`) `schema` (`public` by default). */
  templateColumns: (id: string, e: string, table: string, at: { database?: string } | { source: `pg:${string}`; schema?: string } = {}) =>
    call<TemplateColumns>("GET", `${env(id, e)}/template/tables/${enc(table)}/columns${qs(at)}`),
  templateQuery: (id: string, e: string, ask: QueryAsk, limit?: number) => call<TemplateQuery>("POST", `${env(id, e)}/template/query`, { ...ask, limit }),
  /** `source`: a linked roll Postgres' (`pg:<ref>`), else the template database's. */
  savedQueries: (id: string, e: string, source?: `pg:${string}`) => call<SavedQuery[]>("GET", `${env(id, e)}/template/queries${qs({ source })}`),
  /** Your own last 50 runs there on `source`, newest first (403 `not_a_person` for a caller that's no person). */
  queryHistory: (id: string, e: string, source?: `pg:${string}`) => call<QueryRun[]>("GET", `${env(id, e)}/template/history${qs({ source })}`),
  clearQueryHistory: (id: string, e: string, source?: `pg:${string}`) => call<{ deleted: number }>("DELETE", `${env(id, e)}/template/history${qs({ source })}`),
  saveQuery: (id: string, e: string, name: string, query: string, source?: `pg:${string}`) => call<SavedQuery>("POST", `${env(id, e)}/template/queries`, { name, query, source }),
  /** Renamed, its text changed (checked and sealed again; its links run the new text), or both. */
  changeQuery: (id: string, e: string, q: string, change: { name?: string; query?: string }) => call<SavedQuery>("PATCH", `${env(id, e)}/template/queries/${enc(q)}`, change),
  deleteQuery: (id: string, e: string, q: string) => call<void>("DELETE", `${env(id, e)}/template/queries/${enc(q)}`),
  queryVersions: (id: string, e: string, q: string) => call<QueryVersion[]>("GET", `${env(id, e)}/template/queries/${enc(q)}/versions`),
  queryVersion: (id: string, e: string, q: string, v: string) => call<QueryVersion>("GET", `${env(id, e)}/template/queries/${enc(q)}/versions/${enc(v)}`),
  /** Its text back to that version's (the one it has kept as a version; its links run it from now). */
  restoreQueryVersion: (id: string, e: string, q: string, v: string) => call<SavedQuery>("POST", `${env(id, e)}/template/queries/${enc(q)}/versions/${enc(v)}/restore`),
  queryLinks: (id: string, e: string, q: string) => call<QueryLink[]>("GET", `${env(id, e)}/template/queries/${enc(q)}/links`),
  /** A new link, with its URL (shown once: only its hash is kept). */
  addQueryLink: async (id: string, e: string, q: string, opts: { days?: number; max_age?: number } = {}) => {
    const l = await call<QueryLink>("POST", `${env(id, e)}/template/queries/${enc(q)}/links`, opts);
    return { ...l, url: `${ROLL_API}${l.path}` };
  },
  deleteQueryLink: (id: string, e: string, q: string, link: string) => call<void>("DELETE", `${env(id, e)}/template/queries/${enc(q)}/links/${enc(link)}`),
  /**
   * The rows as a file (`format`): up to 50,000 rows and 50 MiB, streamed past its first MiB. A cut
   * CSV's last line starts `# roll: ` (answered whole, its `X-Roll-Cut` header says it too);
   * streamed, JSON's `cut` comes after its rows.
   */
  downloadQuery: async (id: string, e: string, ask: QueryAsk, format: "csv" | "json"): Promise<Blob> => {
    const res = await fetch(apiUrl(`${env(id, e)}/template/query`), withSession({ method: "POST", headers: { ...apiHeaders(), "content-type": "application/json" }, body: JSON.stringify({ ...ask, format }) }));
    onApiStatus(res.status);
    if (!res.ok) throw refusal(res, await res.json().catch(() => null));
    return res.blob();
  },
  /** `expect`: the deployment of `from` that was looked at; a 409 when `from` runs another now. */
  promote: (id: string, e: string, from: string, expect?: string) => call<Deployment>("POST", `${env(id, e)}/promote`, { from, ...(expect ? { expect } : {}) }),
  backups: (id: string, e: string) => call<Backup[]>("GET", `${env(id, e)}/volume/backups`),
  /** A new deploy hook (the old one stops working): its URL, shown once. */
  createHook: async (id: string, e: string) => `${ROLL_API}${(await call<{ path: string }>("POST", `${env(id, e)}/hook`)).path}`,
  removeHook: (id: string, e: string) => call<void>("DELETE", `${env(id, e)}/hook`),
  /** Answered once it's started, as `restore` is: the environment's `volume_work` says how it ended. */
  backUp: (id: string, e: string) => call<VolumeWork>("POST", `${env(id, e)}/volume/backups`),
  /** `from`: a backup of another environment of the service (seeding staging from production). */
  /** `b`: a backup's id, or `latest` (a preview's database seeded from its base's newest). */
  restore: (id: string, e: string, b: string, from?: string) => call<VolumeWork>("POST", `${env(id, e)}/volume/backups/${encodeURIComponent(b)}/restore`, from ? { from } : undefined),
  cancel: (id: string, e: string, d: string) => call<Deployment>("POST", `${dep(id, e, d)}/cancel`),
  /** What a person says to a manual rollout waiting for them. */
  /** `share`: the step the caller saw it held at; a 409 once it's at another. */
  rollout: (id: string, e: string, d: string, action: "advance" | "all" | "abort", share?: number) => call<{ deployment: string }>("POST", `${dep(id, e, d)}/rollout`, share === undefined ? { action } : { action, share }),

  restart: (id: string, e: string) => call<Environment>("POST", `${env(id, e)}/restart`),
  /** Just this one: a fresh instance answers before it leaves (a web service's), the others stay. */
  restartInstance: (id: string, e: string, name: string) => call<Environment>("POST", `${env(id, e)}/instances/${encodeURIComponent(name)}/restart`),
  sleep: (id: string, e: string) => call<Environment>("POST", `${env(id, e)}/sleep`),
  wake: (id: string, e: string) => call<Environment>("POST", `${env(id, e)}/wake`),

  variables: (id: string, e: string) => call<Variables>("GET", `${env(id, e)}/variables`),
  /** What the next deploy changes: its own variables by name, and run settings. */
  pending: (id: string, e: string) => call<Pending>("GET", `${env(id, e)}/pending`),
  /** The values in the clear (the `reveal` action). */
  reveal: (id: string, e: string) => call<Record<string, string>>("GET", `${env(id, e)}/variables/values`),
  /** `seal`: names set here or already set, sealed for good (a new value keeps them sealed). */
  setVariables: (
    id: string,
    e: string,
    change: { set?: Record<string, string>; unset?: string[]; seal?: string[]; files?: Record<string, string | null>; runtime_only?: Record<string, boolean>; copy_from?: string; copy?: string[] },
  ) => call<Variables>("PATCH", `${env(id, e)}/variables`, change),
  /** Its plain variables into the service's own roll secrets folder, as you (a change request where approval is needed). */
  moveVariables: (id: string, e: string) => call<VariablesMove>("POST", `${env(id, e)}/variables/move`),
  diff: (id: string, e: string, from: string) => call<EnvironmentDiff>("GET", `${env(id, e)}/diff${qs({ from })}`),

  logs: (id: string, e: string, q: LogQuery = {}) => call<LogLine[]>("GET", `${env(id, e)}/logs${qs({ tail: q.tail, since: q.since })}`),
  /** Lines that contain `q` (any case), back through the stored logs (7 days), newest last. */
  /** `truncated`: more matched than came back (the newest are shown). */
  searchLogs: (id: string, e: string, q: string, since?: number) => appsApi.readLogs(id, e, { q, since, tail: 2000 }),
  /**
   * Lines read back through the stored logs (7 days), newest last: `before` (unix ms) a time
   * window's end, `instance`, `deployment`, `stream` narrowing it, `q` a search. `truncated`: the
   * read stopped before it reached them all.
   */
  readLogs: async (
    id: string,
    e: string,
    q: { q?: string; where?: string; since?: number; before?: number; instance?: string; deployment?: string; stream?: string; level?: LogLevel; http?: boolean; by?: string; status?: string; min_ms?: number; tail?: number },
  ): Promise<{ lines: LogLine[]; truncated: boolean }> => {
    const res = await fetch(apiUrl(`${env(id, e)}/logs${qs({ ...q, http: q.http || undefined, tail: q.tail ?? 500 })}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
    onApiStatus(res.status);
    const data = await res.json().catch(() => null);
    if (!res.ok) throw refusal(res, data);
    return { lines: data as LogLine[], truncated: res.headers.get("x-roll-search-truncated") === "1" };
  },
  /** What's at `path` (absolute) in a running instance, as a tar (`GET …/files`, admin); the instance answering is `X-Roll-Instance`. */
  downloadFiles: async (id: string, e: string, path: string, instance?: string): Promise<{ tar: Blob; instance: string | null }> => {
    const res = await fetch(apiUrl(`${env(id, e)}/files${qs({ path, instance })}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
    onApiStatus(res.status);
    if (!res.ok) {
      const data = await res.json().catch(() => null);
      throw refusal(res, data);
    }
    return { tar: await res.blob(), instance: res.headers.get("x-roll-instance") };
  },
  /** A browser check's last failure: its screenshot (PNG) or Playwright trace (zip). */
  checkFailure: async (id: string, e: string, check: string, which: "screenshot" | "trace"): Promise<Blob> => {
    const res = await fetch(apiUrl(`${env(id, e)}/checks/${encodeURIComponent(check)}/${which}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
    onApiStatus(res.status);
    if (!res.ok) {
      const data = await res.json().catch(() => null);
      throw refusal(res, data);
    }
    return res.blob();
  },
  /** A tar written under the directory `path` in a running instance (`PUT …/files`, admin: what's written runs next). */
  uploadFiles: async (id: string, e: string, path: string, tar: Blob, instance?: string): Promise<{ instance: string; path: string }> => {
    const res = await fetch(apiUrl(`${env(id, e)}/files${qs({ path, instance })}`), withSession({ method: "PUT", headers: { ...apiHeaders(), "content-type": "application/x-tar" }, body: tar }));
    onApiStatus(res.status);
    const data = await res.json().catch(() => null);
    if (!res.ok) throw refusal(res, data);
    return data as { instance: string; path: string };
  },
  /** Drops kept answers (`POST …/cache/purge`): some paths (a trailing `*` a prefix), some tags, or (neither) all of them. */
  purgeCache: (id: string, e: string, body: { paths?: string[]; tags?: string[] }) => call<{ purged: number }>("POST", `${env(id, e)}/cache/purge`, body),
  /** A folder's bundle (`lib/bundle.ts`, what `roll up` sends) deployed to an upload service. */
  uploadDeploy: async (id: string, e: string, body: Blob, message?: string, past = false, /** How much of it is there, 0 to 1. */ sent?: (share: number) => void): Promise<Deployment> => {
    // Production asks for a recent sign-in: files are code from outside the service's source.
    return withReauth(async () => {
      const headers: Record<string, string> = { ...apiHeaders(), "content-type": "application/gzip", ...(past && PAST) };
      if (message) headers["x-roll-message"] = encodeURIComponent(message);
      const to = apiUrl(`${env(id, e)}/deploys`);
      const init = withSession({ method: "POST", headers, body });
      const res = await (sent ? post(to, init, body, sent) : fetch(to, init));
      onApiStatus(res.status);
      const data = await res.json().catch(() => null);
      if (!res.ok) throw refusal(res, data);
      return data as Deployment;
    });
  },
  metrics: (id: string, e: string, minutes = 60) => call<Metrics>("GET", `${env(id, e)}/metrics${qs({ minutes })}`),
  /** Who's signed in to a gated environment now, newest first. */
  visitors: (id: string, e: string) => call<Visitor[]>("GET", `${env(id, e)}/visitors`),
  /** End one visitor's session now. */
  endVisit: (id: string, e: string, visitor: string) => call<null>("DELETE", `${env(id, e)}/visitors/${enc(visitor)}`),
  advice: (id: string, e: string) => call<{ days: number; minutes: number; advice: Advice[] }>("GET", `${env(id, e)}/advice`),
  /** Errors and latency by route over the last `minutes` (5–60). */
  routes: (id: string, e: string, minutes = 60) => call<RouteStats>("GET", `${env(id, e)}/routes${qs({ minutes })}`),
  analytics: (id: string, e: string, minutes = 1440) => call<Analytics>("GET", `${env(id, e)}/analytics${qs({ minutes })}`),
  vitals: (id: string, e: string, minutes = 1440) => call<Vitals>("GET", `${env(id, e)}/vitals${qs({ minutes })}`),
  cspReports: (id: string, e: string, minutes = 1440) => call<CspReports>("GET", `${env(id, e)}/csp-reports${qs({ minutes })}`),
  setErrorState: (id: string, e: string, fingerprint: string, state: "open" | "resolved" | "muted") => call<{ fingerprint: string; state: string }>("PATCH", `${env(id, e)}/errors/${encodeURIComponent(fingerprint)}`, { state }),
  errors: (id: string, e: string, minutes = 1440) => call<{ minutes: number; groups: ErrorGroup[]; scanned: number; cut: boolean }>("GET", `${env(id, e)}/errors${qs({ minutes })}`),
  appMetrics: (id: string, e: string, minutes = 60) => call<AppMetrics>("GET", `${env(id, e)}/app-metrics${qs({ minutes })}`),
  traces: (id: string, e: string, minutes = 60) => call<{ minutes: number; traces: TraceSummary[]; cut: boolean }>("GET", `${env(id, e)}/traces${qs({ minutes })}`),
  /** The environment's merged profile (`run.profiling`): one deployment's, or all. */
  profiles: (id: string, e: string, type: ProfileType = "cpu", minutes = 60, deployment?: string) => call<Profiles>("GET", `${env(id, e)}/profiles${qs({ type, minutes, deployment })}`),
  trace: (id: string, e: string, trace: string) => call<{ trace: string; spans: Span[] }>("GET", `${env(id, e)}/traces/${enc(trace)}`),

  runs: (id: string, e: string) => call<CronRun[]>("GET", `${env(id, e)}/runs`),
  runNow: (id: string, e: string) => call<CronRun>("POST", `${env(id, e)}/runs`),
  run: (id: string, e: string, r: string) => call<CronRun>("GET", `${env(id, e)}/runs/${encodeURIComponent(r)}`),
  cancelRun: (id: string, e: string, r: string) => call<CronRun>("POST", `${env(id, e)}/runs/${encodeURIComponent(r)}/cancel`),
  jobs: (id: string, e: string) => call<Job[]>("GET", `${env(id, e)}/jobs`),
  startJob: (id: string, e: string, body: { command: string; timeout_s?: number; tasks?: number; retries?: number; parallelism?: number; cpu?: number; memory_mb?: number }) => call<Job>("POST", `${env(id, e)}/jobs`, body),
  /** Runs a schedule now, as the live deployment has it: its command as a job (`last`), or its path called (`calling`). */
  runSchedule: (id: string, e: string, name: string) => call<NonNullable<Environment["schedules"]>[number]>("POST", `${env(id, e)}/schedules/${enc(name)}/run`),
  job: (id: string, e: string, j: string) => call<Job>("GET", `${env(id, e)}/jobs/${encodeURIComponent(j)}`),
  cancelJob: (id: string, e: string, j: string) => call<Job>("POST", `${env(id, e)}/jobs/${encodeURIComponent(j)}/cancel`),
  /** A preview's failed, cancelled or skipped seed run again: now, or after the next deploy goes live (`now`). */
  seedAgain: (id: string, e: string) => call<PreviewSeedAgain>("POST", `${env(id, e)}/preview-seed`),
  privateNetwork: (id: string, e: string) => call<PrivateNetwork>("GET", `${env(id, e)}/private-network`),
  setPrivateNetwork: (id: string, e: string, body: { secret: string; routes: { name: string; target: string }[]; kind?: "wireguard" | "tailscale"; login_server?: string }) => call<PrivateNetwork>("PUT", `${env(id, e)}/private-network`, body),
  deletePrivateNetwork: (id: string, e: string) => call<void>("DELETE", `${env(id, e)}/private-network`),
  /** Copy a Postgres database into the linked one, or a Redis into the linked roll Redis (the source's URL says which); the answer is the job it runs as (docs/apps/http-api.md, `…/data/copy`). */
  dataCopy: (id: string, e: string, body: ({ from_var: string } | { from_secret_ref: string }) & { into_existing?: boolean; link?: string; follow?: boolean; publication?: string }) => call<Job>("POST", `${env(id, e)}/data/copy`, body),
  /** A copy that follows its source, and how far behind it the target is (`…/data/copy/{copy}`). */
  dataCopyFollow: (id: string, e: string, copy: string) => call<CopyFollow>("GET", `${env(id, e)}/data/copy/${encodeURIComponent(copy)}`),
  /** Move the environment onto the database the copy followed into; each step's outcome. */
  dataCopyCutover: (id: string, e: string, copy: string, body: { timeout_s?: number } = {}) => call<CopyCutover>("POST", `${env(id, e)}/data/copy/${encodeURIComponent(copy)}/cutover`, body),
  /** Stop a copy that follows its source: its subscription and the source's slot dropped. */
  dataCopyCancel: (id: string, e: string, copy: string, forget = false) =>
    call<{ id: string; ended: boolean; subscription?: string; source?: string; said?: string; forgotten?: boolean }>("DELETE", `${env(id, e)}/data/copy/${encodeURIComponent(copy)}${forget ? "?forget=1" : ""}`),
  sandboxes: (id: string, e: string) => call<Sandbox[]>("GET", `${env(id, e)}/sandboxes`),
  createSandbox: (id: string, e: string, body: { image?: string; ttl_s?: number; cpu?: number; memory_mb?: number; variables?: boolean; network?: "none" | "environment" }) => call<Sandbox>("POST", `${env(id, e)}/sandboxes`, body),
  sandboxExec: (id: string, e: string, s: string, body: { command: string; timeout_s?: number }) => call<SandboxRun>("POST", `${env(id, e)}/sandboxes/${encodeURIComponent(s)}/exec`, body),
  deleteSandbox: (id: string, e: string, s: string) => call<void>("DELETE", `${env(id, e)}/sandboxes/${encodeURIComponent(s)}`),

  /** A shell in a running instance over HTTP (a browser can't send the token on a WebSocket). */
  /** `instance`: that one (default: one that's running, or a woken one). */
  openShell: (id: string, e: string, body: { cols: number; rows: number; instance?: string; console?: boolean; command?: string; cpu?: number; memory_mb?: number; /** With `console`: another kept deployment's image and settings. */ deployment?: string }) => call<{ id: string }>("POST", `${env(id, e)}/shell/sessions`, body),
  /** The environment's last finished minute as Prometheus text, for a scraper with a token that may read it. */
  prometheusUrl: (id: string, e: string) => `${ROLL_API}${env(id, e)}/metrics?format=prometheus`,
  shellKeys: (id: string, e: string, sh: string, data: string) => call<null>("POST", `${env(id, e)}/shell/sessions/${encodeURIComponent(sh)}/keys`, { data }),
  resizeShell: (id: string, e: string, sh: string, size: { cols: number; rows: number }) => call<null>("POST", `${env(id, e)}/shell/sessions/${encodeURIComponent(sh)}/resize`, size),
  closeShell: (id: string, e: string, sh: string) => call<null>("DELETE", `${env(id, e)}/shell/sessions/${encodeURIComponent(sh)}`),

  domains: (id: string, e: string) => call<Domain[]>("GET", `${env(id, e)}/domains`),
  addDomain: (id: string, e: string, hostname: string) => call<Domain>("POST", `${env(id, e)}/domains`, { hostname }),
  verifyDomain: (id: string, e: string, host: string) => call<Domain>("POST", `${env(id, e)}/domains/${enc(host)}/verify`),
  claimDomain: (id: string, e: string, host: string) => call<{ claimed: false; txt: { name: string; value: string } } | { claimed: true; domain: Domain }>("POST", `${env(id, e)}/domains/${enc(host)}/claim`),
  configureDomain: (id: string, e: string, host: string, at: DnsAt, replace = false) => call<Domain>("POST", `${env(id, e)}/domains/${enc(host)}/configure`, { ...at, ...(replace ? { replace: true } : {}) }),
  removeDomain: (id: string, e: string, host: string) => call<null>("DELETE", `${env(id, e)}/domains/${enc(host)}`),
  redirectDomain: (id: string, e: string, host: string, to: string | null) => call<Domain>("PATCH", `${env(id, e)}/domains/${enc(host)}`, { redirect_to: to }),
  /** Send a custom domain to another of the app's ports (null: the service's own). */
  domainPort: (id: string, e: string, host: string, port: number | null) => call<Domain>("PATCH", `${env(id, e)}/domains/${enc(host)}`, { port }),
};

/**
 * Follows a log over server-sent events (`?follow=1`), with the operator token EventSource can't
 * send. `onReset` runs on every (re)connect: the stream starts again with the last `tail` lines,
 * so the caller drops what it had. Returns the function that stops it.
 */
/** A shell's screen over SSE: base64 chunks (the scrollback first, again after a reconnect: `onReset`), then `onClosed`. */
export function followShell(service: string, e: string, sh: string, opts: ScreenHandlers): () => void {
  return followScreen(`${ROLL_API}${env(service, e)}/shell/sessions/${encodeURIComponent(sh)}/screen`, operatorHeaders, opts);
}

/** An access line's text (`http` lines). */
export interface AccessLine {
  method: string;
  path: string;
  status: number;
  ms: number;
  bytes: number;
  /** Who asked: the address the fleet vouches for, the user agent, the host. */
  ip?: string | null;
  ua?: string;
  host?: string;
  instance?: string;
  request_id?: string;
  cold?: boolean;
  waited_ms?: number;
  /** With traces on, the proxy's span's trace: its waterfall opens from the line. */
  trace?: string;
  /** An answer roll gave itself, before any instance, and why. */
  by?: "allow_list" | "firewall" | "rate_limit" | "private" | "maintenance" | "wake" | "capped" | "paused" | "not_deployed" | "moving" | "unavailable";
}

type ChangeFollower = { onChange: () => void; onOpen?: (open: boolean) => void };

/** One `…/changes` stream a service, shared by everything on the page that follows it. */
const changeStreams = new Map<string, { followers: Set<ChangeFollower>; open: boolean; stop: () => void }>();

/** Follows a service's changes (`…/changes`): `onChange` for each tick, `onOpen` as the stream comes and goes. Followers of one service share
 *  one stream, which closes when the last stops. */
export function followChanges(service: string, opts: ChangeFollower): () => void {
  let s = changeStreams.get(service);
  if (!s) {
    const followers = new Set<ChangeFollower>();
    const shared = { followers, open: false, stop: () => {} };
    shared.stop = streamSse(`${ROLL_API}/v1/apps/services/${encodeURIComponent(service)}/changes`, {
      headers: operatorHeaders,
      onOpen: (open) => {
        shared.open = open;
        for (const f of [...followers]) f.onOpen?.(open);
      },
      // The next one who follows it asks afresh.
      onStopped: () => {
        if (changeStreams.get(service)?.followers === followers) changeStreams.delete(service);
      },
      onEvent: (e) => {
        if (e.event === "changed") for (const f of [...followers]) f.onChange();
      },
    });
    changeStreams.set(service, shared);
    s = shared;
  }
  const follower = { ...opts };
  s.followers.add(follower);
  if (s.open) follower.onOpen?.(true);
  const mine = s;
  return () => {
    mine.followers.delete(follower);
    if (mine.followers.size === 0 && changeStreams.get(service) === mine) {
      changeStreams.delete(service);
      mine.stop();
    }
  };
}

export function followLog(
  kind:
    | { runtime: { service: string; env: string; http?: boolean; narrow?: { instance?: string; deployment?: string; stream?: string; level?: string } } }
    | { build: { service: string; env: string; deployment: string } }
    | { job: { service: string; env: string; job: string } }
    | { run: { service: string; env: string; run: string } },
  opts: { tail?: number; onLine: (l: LogLine) => void; onReset: () => void; onOpen?: (open: boolean) => void; onEnd?: () => void; /** Refused twice: nothing more comes, and it isn't asked again. */ onStopped?: (status: number) => void },
): () => void {
  const path =
    "runtime" in kind
      ? `${env(kind.runtime.service, kind.runtime.env)}/logs`
      : "job" in kind
        ? `${env(kind.job.service, kind.job.env)}/jobs/${encodeURIComponent(kind.job.job)}/logs`
        : "run" in kind
          ? `${env(kind.run.service, kind.run.env)}/runs/${encodeURIComponent(kind.run.run)}/logs`
          : `${dep(kind.build.service, kind.build.env, kind.build.deployment)}/logs`;
  const http = "runtime" in kind && kind.runtime.http ? true : undefined;
  // The environment's log narrowed on the server (followed too): the last 500 lines of what's asked
  // for, not the last 500 lines thinned here.
  const narrow = "runtime" in kind ? (kind.runtime.narrow ?? {}) : {};
  const stop = streamSse(`${ROLL_API}${path}${qs({ follow: true, tail: opts.tail ?? 500, http, instance: narrow.instance || undefined, deployment: narrow.deployment || undefined, stream: narrow.stream || undefined, level: narrow.level || undefined })}`, {
    headers: operatorHeaders,
    onOpen: (open) => {
      if (open) opts.onReset();
      opts.onOpen?.(open);
    },
    onStopped: opts.onStopped,
    onEvent: (e) => {
      // A build's, a job's or a run's log ended: nothing more comes, so no reconnect (one would
      // read it all again).
      if (e.event === "end") {
        stop();
        opts.onEnd?.();
        return;
      }
      try {
        opts.onLine(JSON.parse(e.data) as LogLine);
      } catch {
        // Not a log line (a comment the parser kept): skip it.
      }
    },
  });
  return stop;
}

// ── how the dashboard shows them ──

export type Tone = "busy" | "ok" | "error" | "muted";

/** A deployment's own URL (`<id>--<slug>`), from its environment's: a web service's built deployment runs there, whatever is live. */
export function deploymentUrl(envUrl: string | null | undefined, deployment: string): string | null {
  if (!envUrl) return null;
  try {
    const u = new URL(envUrl);
    u.hostname = `${deployment.replace(/^dep_/, "")}--${u.hostname}`;
    return u.toString().replace(/\/$/, "");
  } catch {
    return null;
  }
}

const STEP_LABEL: Record<string, string> = { build: "Build", release_wait: "Waiting for release", pre_deploy: "Pre-deploy", rollout: "Rollout", live: "Live", failed: "Failed" };

/** A deployment's steps as label and duration: queued until the first, each until the next; the last (live, failed) has none. `now` closes a step still running. One that was ready and went live later, as after somebody's approval, has the time between as "Ready". */
export function stepDurations(d: Pick<Deployment, "created_at" | "steps"> & { finished_at?: number | null }, now = Date.now()): { label: string; ms: number | null }[] {
  const steps = d.steps ?? [];
  if (!steps.length) return [];
  const out: { label: string; ms: number | null }[] = [{ label: "Queued", ms: steps[0].at - d.created_at }];
  steps.forEach((s, i) => {
    const end = steps[i + 1]?.at ?? (s.step === "live" || s.step === "failed" ? null : now);
    const ready = d.finished_at && end && d.finished_at > s.at && d.finished_at < end ? d.finished_at : undefined;
    out.push({ label: STEP_LABEL[s.step] ?? (s.step.startsWith("canary_") ? `${s.step.slice(7)}% of requests` : s.step), ms: end === null ? null : (ready ?? end) - s.at });
    if (ready) out.push({ label: "Ready", ms: end! - ready });
  });
  return out;
}

const RUN: Record<RunStatus, { label: string; tone: Tone }> = {
  running: { label: "Running", tone: "busy" },
  succeeded: { label: "Succeeded", tone: "ok" },
  failed: { label: "Failed", tone: "error" },
  timed_out: { label: "Timed out", tone: "error" },
  canceled: { label: "Canceled", tone: "muted" },
  skipped: { label: "Skipped", tone: "muted" },
};

export const runStatus = (s: RunStatus) => RUN[s];

/** Still on its way: queued, building or rolling out. */
export const isPending = (s: DeployStatus) => deployStatus(s).tone === "busy";

export const TRIGGER_LABEL: Record<DeployTrigger, string> = {
  push: "Push",
  manual: "Manual",
  rollback: "Rollback",
  upload: "roll up",
  api: "API",
  settings: "Redeploy",
  promote: "Promote",
};

export const shortSha = (sha: string | null | undefined) => (sha ? sha.slice(0, 7) : "");

/** A build's signed provenance as the API answers it: a DSSE envelope, its in-toto statement base64 in `payload`. */
export interface ProvenanceEnvelope {
  payloadType: string;
  payload: string;
  signatures: { keyid: string; sig: string }[];
}

/** What a provenance statement says, as a person reads it (`roll apps provenance` prints the same). */
export interface Provenance {
  /** The image it's about: its name and digest. */
  subjects: { name: string; sha256: string }[];
  builder: string;
  buildType: string;
  /** Where the source came from (a repo, a Git URL, `roll up`), and the revision built. */
  source: string | null;
  revision: string | null;
  /** What the build resolved: the commit, each base image by digest. */
  from: { uri: string; digest: string }[];
  provider: string | null;
  framework: string | null;
  dockerfileSha256: string | null;
  /** The build variables' names, never their values. */
  variables: string[];
  startedOn: string | null;
  finishedOn: string | null;
  signatures: number;
}

/** The statement inside an envelope (SLSA v1, as `apps-control/src/provenance.rs` writes it); null when it isn't one. */
export function readProvenance(envelope: ProvenanceEnvelope): Provenance | null {
  let st: unknown;
  try {
    st = JSON.parse(new TextDecoder().decode(Uint8Array.from(atob(envelope.payload), (c) => c.charCodeAt(0))));
  } catch {
    return null;
  }
  const obj = (v: unknown): Record<string, unknown> => (v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : {});
  const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
  const text = (v: unknown): string | null => (typeof v === "string" && v ? v : null);
  const predicate = obj(obj(st).predicate);
  const def = obj(predicate.buildDefinition);
  const run = obj(predicate.runDetails);
  const external = obj(def.externalParameters);
  const internal = obj(def.internalParameters);
  const src = obj(external.source);
  const builder = text(obj(run.builder).id);
  if (!builder) return null;
  const digestOf = (v: unknown) => {
    const [algo, hex] = Object.entries(obj(v))[0] ?? [];
    return algo && typeof hex === "string" ? `${algo}:${hex}` : "";
  };
  const where = [text(src.repo) ?? text(src.url) ?? (src.kind === "upload" ? "roll up" : null), text(src.root)].filter(Boolean).join(" · ");
  return {
    subjects: list(obj(st).subject).map((s) => ({ name: text(obj(s).name) ?? "", sha256: text(obj(obj(s).digest).sha256) ?? "" })),
    builder,
    buildType: text(def.buildType) ?? "",
    source: where || null,
    revision: text(external.revision),
    from: list(def.resolvedDependencies).map((d) => ({ uri: text(obj(d).uri) ?? "", digest: digestOf(obj(d).digest) })),
    provider: text(internal.provider),
    framework: text(internal.framework),
    dockerfileSha256: text(internal.dockerfile_sha256),
    variables: list(internal.variables).filter((v): v is string => typeof v === "string"),
    startedOn: text(obj(run.metadata).startedOn),
    finishedOn: text(obj(run.metadata).finishedOn),
    signatures: envelope.signatures?.length ?? 0,
  };
}

/** `412 ms`, `3.2 s`, `2m 10s`. */
export function formatMs(ms: number | null | undefined) {
  if (ms == null) return "—";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`;
  const s = Math.round(ms / 1000);
  return `${Math.floor(s / 60)}m ${s % 60}s`;
}

/** Service and environment names (http-api.md): 1–32 of `[a-z0-9-]`, no `-` at either end. */
export const SERVICE_NAME = /^[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?$/;

/** Variable names as a shell takes them. */
export const VARIABLE_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;

export interface DeployWatch {
  /** `service:env` → the latest deployment's id and status, as last seen. */
  seen: Map<string, { id: string; status: DeployStatus }>;
}

/**
 * What the shared mark should do between two looks at the services: `deploying` while any
 * deploy is on its way, and how the ones that finished since `before` ended (an error wins).
 * A deploy seen for the first time already finished says nothing.
 */
export function deployChange(
  before: DeployWatch["seen"],
  services: Pick<Service, "id" | "environments">[],
): { pending: boolean; finished: "success" | "error" | null; seen: DeployWatch["seen"] } {
  const seen: DeployWatch["seen"] = new Map();
  let pending = false;
  let finished: "success" | "error" | null = null;
  for (const s of services)
    for (const e of s.environments) {
      if (!e.latest) continue;
      const key = `${s.id}:${e.name}`;
      seen.set(key, e.latest);
      if (isPending(e.latest.status)) {
        pending = true;
        continue;
      }
      const was = before.get(key);
      const wasPending = was && isPending(was.status);
      // The deploy that was pending ended, or a newer one came and went between two looks.
      if (wasPending || (was && was.id !== e.latest.id)) {
        const failed = deployStatus(e.latest.status).tone === "error";
        if (failed) finished = "error";
        else if (e.latest.status === "active" && finished === null) finished = "success";
      }
    }
  return { pending, finished, seen };
}

/** Where each platform's functions answer, to route them to their service. */
export const FUNCTION_ROUTES: Record<string, string> = { "netlify/functions": "/.netlify/functions/*", api: "/api/*" };

/**
 * A static site's functions, run (Netlify Functions, Vercel's `api/`): a service of them from the
 * same source (the `functions` builder), and the site's environment routing their paths to it.
 * Its environment of the same name answers, so the site's `env` must be one the new service has
 * (a new service has production).
 */
export async function runFunctions(siteId: string, env: string, dirs: string[]): Promise<Service> {
  const site = await appsApi.service(siteId);
  const fns = await appsApi.create({ project: site.project, name: `${site.name}-fn`.slice(0, 40), source: site.source, build: { ...site.build, builder: "functions" }, run: { port: 8080 }, functions_for: site.id });
  const current = await appsApi.environment(siteId, env);
  const wanted = dirs.map((d) => FUNCTION_ROUTES[d]).filter((p): p is string => !!p);
  const routes = [...(current.routes ?? []).filter((r) => !wanted.includes(r.path)), ...wanted.map((path) => ({ path, service: fns.name }))];
  await appsApi.putEnvironment(siteId, env, { routes });
  return fns;
}
