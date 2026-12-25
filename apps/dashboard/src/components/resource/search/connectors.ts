import { agoMs } from "@/lib/time";
import { inWords } from "../trace";
import { formatCount } from "@/lib/format-count";
import type { ConnectorLiveState, CrawlTest, PostgresLink } from "@/lib/search-api";

type Schedule = { enabled: boolean; interval: string | null };
export type Connector = {
  id: string;
  name?: string | null;
  service_type?: string;
  index_name?: string;
  is_native?: boolean;
  status?: string | null;
  error?: string | null;
  last_sync_status?: string | null;
  last_sync_error?: string | null;
  last_synced?: string | null;
  last_indexed_document_count?: number | null;
  scheduling?: { full?: Schedule; incremental?: Schedule };
  configuration?: Record<string, { sensitive?: boolean; value?: unknown }>;
};
export type Job = {
  id: string;
  status: string;
  job_type: string;
  indexed_document_count: number | null;
  deleted_document_count: number | null;
  created_at: string | null;
  started_at?: string | null;
  completed_at?: string | null;
  error?: string | null;
  metadata?: Record<string, unknown>;
};

/** Without what's secret in it: one that a service of the person's own runs answers its values as they are. */
export const bare = (c: Connector): Connector => (c.configuration ? { ...c, configuration: Object.fromEntries(Object.entries(c.configuration).map(([k, f]) => [k, f?.sensitive ? { sensitive: true, value: f.value ? "set" : "" } : f])) } : c);
/** One of roll's own Postgres as its own route answers it, which also a developer may read. */
export const linked = (l: PostgresLink): Connector => ({
  ...l,
  service_type: "roll_postgres",
  is_native: true,
  scheduling: l.schedule,
  configuration: Object.fromEntries((["project", "branch", "schema", "table", "query", "key_column", "incremental_column"] as const).map((k) => [k, { value: l[k] ?? "" }])),
});
export const valueOf = (c: Connector, key: string) => {
  const v = c.configuration?.[key]?.value;
  return v == null ? "" : Array.isArray(v) ? v.join(", ") : String(v);
};

/** Those roll reads itself. Any other is run by a service of the person's own. */
const ROLLS = ["roll_postgres", "roll_stream", "roll_web_crawler", "postgresql", "s3"];
export const rolls = (c: Connector) => c.is_native === true && ROLLS.includes(c.service_type ?? "");

const several = (list: string, one: string, many: string) => {
  const all = list.split(",").map((s) => s.trim()).filter(Boolean);
  return all.length > 1 ? `${all.length} ${many}` : `${one}${all[0] ?? ""}`;
};
/** Where it reads, in a few words. `named` is what the project calls one of its things. */
export function fromOf(c: Connector, named: (kind: string, id: string) => string) {
  const v = (k: string) => valueOf(c, k);
  switch (c.service_type) {
    case "roll_postgres":
      return `${v("table") ? `Table ${v("schema") && v("schema") !== "public" ? v("schema") + "." : ""}${v("table")}` : "A query"} of ${named("postgres", v("project"))}${v("branch") && v("branch") !== "main" ? `, branch ${v("branch")}` : ""}`;
    case "roll_stream":
      return `Topic ${v("topic")} of ${named("stream", v("stream"))}`;
    case "roll_web_crawler":
      return several(v("urls").replace(/https?:\/\//g, "").replace(/\/(?=,|$)/g, ""), "", "websites") || "A website";
    case "postgresql":
      return v("host") ? `${v("tables") === "*" ? "Every table" : several(v("tables"), "Table ", "tables")} of ${v("database")} at ${v("host")}` : "A Postgres database";
    case "s3":
      return several(v("buckets"), "Bucket ", "buckets");
    default:
      return c.service_type ? `${c.service_type}, read by your own service` : "Your own service";
  }
}

// `suspended`: the cluster went to another server, which goes on with it.
const RUNNING = ["pending", "suspended", "in_progress", "canceling"];
export const running = (j: Pick<Job, "status"> | null | undefined) => !!j && RUNNING.includes(j.status);
export type State = { says: string; bad?: true; busy?: true; /** It doesn't read by itself. */ off?: true };
const counted = (n: number | null | undefined) => (n ? `, ${formatCount(n)} so far` : "");
const countOf = (job: Job | undefined, k: string) => (typeof job?.metadata?.[k] === "number" ? (job.metadata[k] as number) : 0);
/** A website that wasn't there: the crawl ends well for the server, with no page read and those from before kept. */
export const silent = (job: Job | undefined) =>
  job?.status === "completed" && job.metadata?.fetched_page_count === 0 && !countOf(job, "not_modified_count") && countOf(job, "checked_url_count") > countOf(job, "robots_disallowed_count");
/** What one is doing, or why it isn't. */
export function stateOf(c: Connector, job: Job | undefined, live: ConnectorLiveState | undefined, now = Date.now()): State {
  const last = c.last_synced ? Date.parse(c.last_synced) : 0;
  const read = last ? `Read ${agoMs(last, now)}` : "Not read yet";
  if (rolls(c) && c.status === "needs_configuration") return { says: valueOf(c, "password") || !c.configuration?.password ? "Its settings are missing" : "Its password is missing", bad: true };
  // The cluster's own word comes a little later than the run's: one it hasn't heard the end of is over.
  const over = job?.status === "completed" && !!job.completed_at && Date.parse(job.completed_at) > (live?.last_synced ?? 0) + 1000;
  if (!over && (live?.state === "copying" || live?.state === "syncing")) return { says: `Reading${counted(live.indexed)}`, busy: true };
  if (job && running(job)) return { says: job.status === "canceling" ? "Stopping" : job.status === "in_progress" ? `Reading${counted(job.indexed_document_count)}` : "Waiting to read", busy: true };
  // Before what went wrong last: nothing is tried again until somebody says so.
  if (live?.state === "paused" || (c.service_type === "roll_postgres" && !byItself(c))) return { says: last ? `Paused, read ${agoMs(last, now)}` : "Paused", off: true };
  if (live?.state === "failed" || (job?.status ?? c.last_sync_status) === "error" || (c.status === "error" && c.error)) return { says: "Couldn't read", bad: true };
  if (silent(job)) return { says: "The site didn't answer", bad: true };
  if (live?.state === "lagging") return { says: `Behind, ${read.toLowerCase()}`, bad: true };
  if (job?.status === "canceled") return { says: "The last read was stopped", ...(rolls(c) && !byItself(c) && { off: true as const }) };
  if (rolls(c) && !byItself(c)) return { says: `Only by hand, ${read.toLowerCase()}`, off: true };
  return { says: read };
}
/** What an S3 store has against a key, or that there's none. Nothing where it's about something else. */
export function storeSays(said: string, bucket: string) {
  if (/SignatureDoesNotMatch/.test(said)) return "The secret key doesn't go with this access key.";
  if (/InvalidAccessKeyId/.test(said)) return "The bucket's store doesn't know this access key.";
  if (/NoSuchBucket/.test(said)) return `There's no bucket called ${bucket} there.`;
  if (/AccessDenied/.test(said)) return `This key doesn't open ${bucket}, or there's no bucket of that name.`;
  return /\(Connect\)|timed out/.test(said) ? "Nothing answers there. Look whether the address is right." : "";
}
/** What stopped a run, for whoever typed the key or the address. What isn't known stays as the server has it. */
export function plainly(said: string) {
  const [, bucket] = /listing bucket \[(.*?)\] failed/i.exec(said) ?? [];
  const [, host] = /connecting to \[(.*?)\] failed/i.exec(said) ?? [];
  const [, nowhere] = /^\[(.*?)\] doesn't resolve/.exec(said) ?? [];
  const [, database] = /database "(.*?)" does not exist/.exec(said) ?? [];
  if (nowhere) return `There's no server called ${nowhere}. Look whether the host is right.`;
  if (/password authentication failed/.test(said)) return "Postgres doesn't take this user and password.";
  if (database) return `There's no database called ${database} there.`;
  if (host && /server sent a message/.test(said)) return `What answers at ${host} isn't a Postgres. Look whether the port is right.`;
  if (host && /refused|timed out|unreachable/i.test(said)) return `${host} doesn't answer. Look whether the host and the port are right, and that it can be reached from outside.`;
  return (bucket && storeSays(said, bucket)) || said;
}
/** Why it couldn't, as the last run or the connector itself has it. */
export const failure = (c: Connector, job: Job | undefined, live: ConnectorLiveState | undefined) => plainly(live?.error || (job ? job.status === "error" && job.error : c.last_sync_status === "error" && c.last_sync_error) || (c.status === "error" && c.error) || "") || (silent(job) && nothingRead(job)) || "";
const nothingRead = (job: Job | undefined) => {
  const kept = countOf(job, "kept_document_count");
  return `The site didn't answer, so nothing was read.${kept ? ` ${kept === 1 ? "The page from before stays as it was" : `The ${formatCount(kept)} pages from before stay as they were`}.` : ""}`;
};

/** Quartz's words for how often, and ours. */
const OFTEN: Record<string, string> = {
  "0 * * * * ?": "Every minute",
  "0 0/5 * * * ?": "Every 5 minutes",
  "0 0/15 * * * ?": "Every 15 minutes",
  "0 0 * * * ?": "Every hour",
  "0 0 0/6 * * ?": "Every 6 hours",
  "0 0 3 * * ?": "Every day",
  "0 0 3 ? * SUN": "Every week",
  "0 0 3 1 * ?": "Every month",
};
const [MINUTE, FIVE, QUARTER, HOUR, SIX, DAY, WEEK, MONTH] = Object.keys(OFTEN) as [string, string, string, string, string, string, string, string];
export const HOURLY = HOUR;
export const DAILY = DAY;
export const EACH_MINUTE = MINUTE;
type Kind = "full" | "incremental";
/** When one reads by itself; "" when it doesn't. */
export const oftenOf = (c: Connector, kind: Kind) => (c.scheduling?.[kind]?.enabled ? (c.scheduling[kind]!.interval ?? "") : "");
const byItself = (c: Connector) => !!(oftenOf(c, "incremental") || oftenOf(c, "full"));
/** How long each of ours is, in seconds. */
const LASTS: Record<string, number> = { [MINUTE]: 60, [FIVE]: 300, [QUARTER]: 900, [HOUR]: 3600, [SIX]: 21_600, [DAY]: 86_400, [WEEK]: 604_800, [MONTH]: 2_592_000 };
/**
 * What looking for changes that often costs a cluster that falls asleep after `idle` seconds. A stream is asked
 * from outside and wakes it only for new records, at most once a minute; any other look wakes it each time.
 * It then stays awake until it's been idle that long.
 */
export function wakesIt(service: string | undefined, cron: string, idle: number) {
  if (!cron) return "";
  const whole = !(LASTS[cron]! > idle);
  if (service === "roll_stream") return !idle ? "" : `It wakes this cluster only when there's something new, ${whole ? "but a busy topic keeps it awake most of the day, and awake time is paid for" : `and then for ${inWords(idle)}. On a busy topic that's ${often(cron).toLowerCase()}`}.`;
  const base = service === "roll_postgres" ? "Every look wakes the database" : "";
  if (!idle) return base && `${base}.`;
  if (whole) return `${base ? `${base}, and l` : "L"}ooking that often keeps this cluster awake most of the day, which is paid for.`;
  return `${base ? `${base}, and` : "Every look wakes"} this cluster for ${inWords(idle)}.`;
}
export const often = (cron: string) => (cron ? (OFTEN[cron] ?? "On a schedule of its own") : "Only by hand");
/** What can be chosen for one, with what it has now. */
export function choices(service: string, kind: Kind, has?: string): [string, string][] {
  const all = kind === "full" ? [DAY, WEEK, MONTH] : service === "roll_stream" ? [MINUTE, FIVE, QUARTER, HOUR] : [FIVE, QUARTER, HOUR, SIX];
  return [...(has && !all.includes(has) ? [has] : []), ...all].map((c) => [c, often(c)]);
}

/** What a run left out, each with what it means. */
export function leftOut(job: Job | undefined): string[] {
  const m = job?.metadata ?? {};
  const n = (k: string) => (typeof m[k] === "number" ? (m[k] as number) : 0);
  const s = (k: string) => (typeof m[k] === "string" ? (m[k] as string) : "");
  const of = (count: number, one: string, many: string) => (count === 1 ? `1 ${one}` : `${formatCount(count)} ${many}`);
  if (silent(job)) return [];
  const names = Array.isArray(m.skipped_tables) ? (m.skipped_tables as string[]) : [];
  return [
    n("dead_lettered_count") && `${of(n("dead_lettered_count"), "record isn't a JSON object or doesn't", "records aren't JSON objects or don't")} fit the index. ${n("dead_lettered_count") === 1 ? "It's" : "They're"} kept in ${s("dead_letter_index") || "an index of their own"}, with why.`,
    n("skipped_table_count") && `${of(n("skipped_table_count"), "table has", "tables have")} no primary key, so nothing tells ${n("skipped_table_count") === 1 ? "its" : "their"} rows apart${names.length ? `: ${names.slice(0, 5).join(", ")}${n("skipped_table_count") > 5 ? " and more" : ""}` : ""}.`,
    n("null_key_row_count") && `${of(n("null_key_row_count"), "row has", "rows have")} nothing in the column that tells them apart.`,
    n("unreadable_object_count") && `${of(n("unreadable_object_count"), "file is", "files are")} there by name only: what's in ${n("unreadable_object_count") === 1 ? "it" : "them"} couldn't be read.`,
    n("robots_disallowed_count") && `${of(n("robots_disallowed_count"), "page is", "pages are")} closed to robots by the site.`,
    n("kept_document_count") && `${of(n("kept_document_count"), "page", "pages")} couldn't be read this time, and ${n("kept_document_count") === 1 ? "stays as it was" : "stay as they were"}.`,
    s("limit_reached") && (s("limit_reached").endsWith("url_count") ? "It stopped at the most pages it may read, so some may be missing." : "It ran out of time before it had read everything, so some pages may be missing."),
    n("failed_document_count") && `${of(n("failed_document_count"), "document didn't", "documents didn't")} fit the index.${s("last_failed_document") ? ` The last: ${s("last_failed_document")}` : ""}`,
  ].filter((t): t is string => !!t);
}

/** What an index is called that something is read into: a managed connector's begins so, as Elasticsearch has it. */
export const BEGINS = "content-";
export const slug = (text: string) =>
  text
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60);
export const isIndexName = (rest: string) => /^[a-z0-9][a-z0-9._-]*$/.test(rest);
/** The first of a name, name-2 and so on that's free. */
export function free(name: string, taken: (n: string) => boolean) {
  const as = name || "connector";
  for (let i = 1; ; i++) {
    const n = i === 1 ? as : `${as}-${i}`;
    if (!taken(n)) return n;
  }
}

/** A connection string's parts, for what's pasted. Nothing for any other text. */
export function partsOf(text: string) {
  if (!/^postgres(ql)?:\/\//i.test(text.trim())) return null;
  try {
    const u = new URL(text.trim());
    return { host: u.hostname, port: u.port || "5432", database: decodeURIComponent(u.pathname.slice(1)), username: decodeURIComponent(u.username), password: decodeURIComponent(u.password) };
  } catch {
    return null;
  }
}

/** The column that most likely says when a row changed. */
export const changedBy = (columns: readonly { name: string; type: string }[]) => columns.find((c) => /^(timestamp|date)/.test(c.type) && /^(updated|modified|changed|last_(updated|modified|changed))(_?(at|on|time|date))?$/i.test(c.name))?.name ?? "";
/** Those that can: a time, or a number that only grows. */
export const canTell = (c: { type: string }) => /^(timestamp|date|bigint|integer|smallint|numeric)/.test(c.type);

const VERDICTS: Record<string, string> = {
  allowed: "can be read",
  out_of_domain: "is on another site",
  url_limit: "is longer than an address may be",
  blocked: "is at an address roll doesn't reach",
  crawl_rule: "is left out by a rule",
  robots_disallowed: "is closed to robots by the site's robots.txt",
  robots_unreachable: "doesn't answer, or its robots.txt ends in an error. Look whether the address is right",
  origin_skipped: "is left out this time",
};
/** What a first look at an address found. */
export function lookedAt(t: CrawlTest) {
  const links = t.links ?? [];
  const reads = links.filter((l) => l.verdict === "allowed").length;
  const unsure = links.filter((l) => l.verdict === "robots_not_read").length;
  const verdict = t.verdict.replace(/^redirected_/, "");
  // Typed without its www, or moved: where it leads is the address to take.
  const led = verdict !== t.verdict && t.redirects?.at(-1)?.to;
  const ok = t.verdict === "allowed" && t.indexed !== false;
  return {
    ok,
    why: ok ? "" : t.error || (t.verdict === "allowed" ? `It can be read, but isn't kept: ${t.reason ?? "the page asks for that"}.` : `${led ? `It leads to ${led}, which` : "It"} ${VERDICTS[verdict] ?? verdict.replace(/_/g, " ")}${t.rule ? ` (${t.rule})` : ""}.${led && verdict === "out_of_domain" ? " Take that address instead." : ""}`),
    links: links.length ? `${formatCount(links.length + (t.links_not_shown ?? 0))} links on it, ${formatCount(reads + unsure)}${t.links_not_shown ? " or more" : ""} of them to read` : "No links on it",
    slow: t.robots?.crawl_delay ? `The site asks robots to wait ${t.robots.crawl_delay} seconds between pages, and roll does.` : "",
  };
}
