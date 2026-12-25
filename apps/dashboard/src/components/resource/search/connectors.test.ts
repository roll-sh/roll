import { expect, it } from "vitest";
import { bare, changedBy, choices, failure, free, fromOf, leftOut, linked, often, partsOf, plainly, stateOf, wakesIt, type Connector, type Job } from "./connectors";

const NOW = Date.parse("2026-12-24T12:00:00Z");
const daily = { full: { enabled: true, interval: "0 0 3 * * ?" } };
const c = (more: Partial<Connector> = {}): Connector => ({ id: "shop", service_type: "postgresql", is_native: true, status: "connected", last_sync_status: "completed", last_synced: "2026-12-24T11:56:00Z", scheduling: daily, ...more });
const j = (more: Partial<Job> = {}): Job => ({ id: "1", status: "completed", job_type: "full", indexed_document_count: 1200, deleted_document_count: 0, created_at: null, ...more });

it("keeps no secret of a connector, also of one that answers it", () => {
  expect(JSON.stringify(bare(c({ configuration: { password: { sensitive: true, value: "hunter2" }, host: { value: "db" } } })))).not.toContain("hunter2");
});

it("says what one is doing, and why it isn't", () => {
  expect(stateOf(c(), j(), undefined, NOW)).toEqual({ says: "Read 4m ago" });
  expect(stateOf(c(), j({ status: "in_progress" }), undefined, NOW)).toEqual({ says: "Reading, 1,200 so far", busy: true });
  expect(stateOf(c({ configuration: { password: { sensitive: true, value: "" } }, status: "needs_configuration" }), undefined, undefined, NOW)).toEqual({ says: "Its password is missing", bad: true });
  const wrong = j({ status: "error", error: "no route to host" });
  expect(stateOf(c(), wrong, undefined, NOW).bad).toBe(true);
  expect(failure(c(), wrong, undefined)).toBe("no route to host");
  // One that failed before and has read since is well again.
  expect(failure(c({ last_sync_status: "completed", last_sync_error: "old" }), j(), undefined)).toBe("");
});

it("tells one that's paused, and one that's behind", () => {
  const off = { enabled: false, interval: "0 0/15 * * * ?" };
  const link = linked({ id: "p", name: null, index_name: "content-p", project: "proj_1", branch: "dev", schema: "public", table: "products", query: null, key_column: null, incremental_column: null, paused: true, schedule: { incremental: off, full: off }, status: "connected", last_sync_status: "completed", last_sync_error: null, last_synced: null, last_indexed_document_count: null, last_deleted_document_count: null });
  expect(stateOf(link, undefined, undefined, NOW)).toEqual({ says: "Paused", off: true });
  // Also when what it read last went wrong: it doesn't try again.
  expect(stateOf({ ...link, last_sync_status: "error" }, j({ status: "error" }), undefined, NOW)).toEqual({ says: "Paused", off: true });
  expect(stateOf(c({ scheduling: {} }), undefined, undefined, NOW)).toEqual({ says: "Only by hand, read 4m ago", off: true });
  expect(fromOf(link, () => "main")).toBe("Table products of main, branch dev");
  expect(stateOf(c(), undefined, { connector: "shop", state: "lagging", indexed: null, error: null, last_synced: null, every_ms: null, null_keys: 0 }, NOW)).toEqual({ says: "Behind, read 4m ago", bad: true });
});

it("believes a run that ended over the cluster's older word, and a newer word over the run", () => {
  const live = (last_synced: number) => ({ connector: "shop", state: "syncing" as const, indexed: 900, error: null, last_synced, every_ms: null, null_keys: 0 });
  const done = j({ completed_at: "2026-12-24T11:56:00Z" });
  expect(stateOf(c(), done, live(NOW - 3_600_000), NOW)).toEqual({ says: "Read 4m ago" });
  expect(stateOf(c(), done, live(NOW - 240_000), NOW).busy).toBe(true);
});

it("names where each reads", () => {
  const v = (o: Record<string, string>) => Object.fromEntries(Object.entries(o).map(([k, value]) => [k, { value }]));
  const name = (_: string, id: string) => id;
  expect(fromOf(c({ configuration: v({ host: "db.example.com", database: "crm", tables: "*" }) }), name)).toBe("Every table of crm at db.example.com");
  expect(fromOf(c({ service_type: "roll_web_crawler", configuration: v({ urls: "https://docs.example.com/" }) }), name)).toBe("docs.example.com");
  expect(fromOf(c({ service_type: "s3", configuration: v({ buckets: "a, b" }) }), name)).toBe("2 buckets");
  expect(fromOf(c({ service_type: "sharepoint", is_native: false }), name)).toContain("your own service");
});

it("says what looking that often costs a cluster that sleeps", () => {
  const [minute, hour] = ["0 * * * * ?", "0 0 * * * ?"];
  expect(wakesIt("roll_stream", minute, 300)).toBe("It wakes this cluster only when there's something new, but a busy topic keeps it awake most of the day, and awake time is paid for.");
  expect(wakesIt("roll_stream", hour, 300)).toBe("It wakes this cluster only when there's something new, and then for 5 minutes. On a busy topic that's every hour.");
  expect(wakesIt("roll_postgres", hour, 300)).toBe("Every look wakes the database, and this cluster for 5 minutes.");
  expect(wakesIt("s3", hour, 3600)).toBe("Looking that often keeps this cluster awake most of the day, which is paid for.");
  // One that never sleeps isn't woken.
  expect([wakesIt("roll_stream", minute, 0), wakesIt("roll_postgres", hour, 0), wakesIt("s3", hour, 0)]).toEqual(["", "Every look wakes the database.", ""]);
});

it("keeps a schedule it doesn't know among the choices", () => {
  expect(choices("roll_postgres", "incremental", "0 0/7 * * * ?")[0]).toEqual(["0 0/7 * * * ?", "On a schedule of its own"]);
  expect(often("")).toBe("Only by hand");
});

it("says what a run left out", () => {
  expect(leftOut(j({ metadata: { dead_lettered_count: 1, dead_letter_index: "content-orders-dead-letter" } }))).toEqual(["1 record isn't a JSON object or doesn't fit the index. It's kept in content-orders-dead-letter, with why."]);
  expect(leftOut(j({ metadata: { failed_document_count: 0 } }))).toEqual([]);
});

it("puts what stops a run into words, and leaves what it doesn't know", () => {
  expect(plainly("listing bucket [files] failed: SignatureDoesNotMatch (403): The request signature we calculated does not match")).toBe("The secret key doesn't go with this access key.");
  expect(plainly("listing bucket [files] failed: RequestFailed: error sending request for url (http://x/): client error (Connect): tcp connect error")).toMatch(/^Nothing answers there/);
  expect(plainly("connecting to [db.example.com] failed: Connection refused (os error 111)")).toMatch(/^db\.example\.com doesn't answer/);
  expect(plainly("[orders] has no such column [at]")).toBe("[orders] has no such column [at]");
});

it("says when a website wasn't there, which the server calls completed", () => {
  const crawl = (metadata: Record<string, unknown>) => j({ status: "completed", metadata: { checked_url_count: 5, robots_disallowed_count: 1, kept_document_count: 4, ...metadata } });
  expect(stateOf(c({}), crawl({ fetched_page_count: 0 }), undefined)).toEqual({ says: "The site didn't answer", bad: true });
  expect(failure(c({}), crawl({ fetched_page_count: 0 }), undefined)).toBe("The site didn't answer, so nothing was read. The 4 pages from before stay as they were.");
  // Nothing changed there, or it's closed to robots: both are answers.
  expect(failure(c({}), crawl({ fetched_page_count: 0, not_modified_count: 4 }), undefined)).toBe("");
  expect(failure(c({}), crawl({ fetched_page_count: 0, robots_disallowed_count: 5 }), undefined)).toBe("");
});

it("takes a pasted connection string apart, and finds the column that tells changes", () => {
  expect(partsOf("postgres://app:p%40ss@db.example.com/shop?sslmode=require")).toEqual({ host: "db.example.com", port: "5432", database: "shop", username: "app", password: "p@ss" });
  expect(partsOf("db.example.com")).toBeNull();
  expect(changedBy([{ name: "created_at", type: "timestamp with time zone" }, { name: "updated_at", type: "timestamp with time zone" }])).toBe("updated_at");
  expect(changedBy([{ name: "updated_by", type: "text" }])).toBe("");
});

it("finds a free name", () => expect(free("docs", (n) => ["docs", "docs-2"].includes(n))).toBe("docs-3"));
