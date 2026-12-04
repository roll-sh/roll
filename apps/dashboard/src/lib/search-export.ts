/**
 * Discover's export: a KQL or DQL view's documents as CSV or NDJSON, its visible columns, read a
 * page at a time and written as each page comes, at most [`EXPORT_MAX_ROWS`].
 *
 * Pages go through the same per-index search route as the table (read on the view, so a caller
 * who can see Discover can export it; the console's point in time is the cluster admin's). They
 * follow each other with `search_after` on the table's order, then the time field, then `_doc`,
 * the sort values sent back as the cluster's own text (a `date_nanos` past 2^53 stays exact).
 * The range is pinned when the export starts (`lt` its start), so documents written meanwhile
 * don't shift the pages. Without a point in time `_doc` is per shard: two documents of one time
 * and one `_doc` number on different shards can lose the second at a page's edge (as Surrounding
 * documents can). A view without a time field pages by `from`, to the cluster's 10,000.
 */
import { formatJson, sourceCells, type TableSort } from "./search-docs";
import { rangeBounds, timeValue, viewQuery, type DiscoverState } from "./search-discover";

export type ExportFormat = "csv" | "ndjson";

/** The most rows one export writes (said in the UI). */
export const EXPORT_MAX_ROWS = 100_000;
/** Rows a page reads. */
export const EXPORT_PAGE = 500;
/** How far `from` pages go (`index.max_result_window`'s default). */
export const EXPORT_FROM_MAX = 10_000;

/** What the export reads of each hit. */
export interface ExportHit {
  _index: string;
  _id: string;
  /** `_source` as the answer's own text. */
  source?: string;
  /** The `sort` array as the answer's own text. */
  sortText?: string;
  fields?: Record<string, unknown[]>;
}

type View = Pick<DiscoverState, "view" | "query" | "filters" | "range" | "timeField" | "columns" | "sort">;

/** The columns a file has: the time field (UTC, ISO 8601), then the chosen columns, or the
 * whole document (`_source`) when none is chosen. */
export function exportColumns(s: Pick<View, "timeField" | "columns">): string[] {
  return [...(s.timeField ? [s.timeField] : []), ...(s.columns.length ? s.columns : ["_source"])];
}

/** The order pages follow: the table's column (when sorted), the time field newest first, `_doc`. */
function exportSort(sort: TableSort | null, tf: string): unknown[] {
  return [...(sort ? [{ [sort.field]: { order: sort.order, missing: "_last" } }] : []), { [tf]: { order: "desc", unmapped_type: "date" } }, "_doc"];
}

/**
 * The body of the page after `after` (the last hit's sort text; `null`: the first page). A view
 * without a time field takes `from` instead. The range is the one the export started with, ending
 * at `started`.
 */
export function exportBody(s: View, started: number, page: { after: string | null; from: number }, size = EXPORT_PAGE): Record<string, unknown> | string {
  const tf = s.timeField;
  const b = tf ? rangeBounds(s.range, started) : {};
  const bound = tf ? [{ range: { [tf]: { ...(b.gte !== undefined ? { gte: b.gte } : {}), lt: b.lt ?? started, format: "epoch_millis" } } }] : [];
  // The pinned bound replaces the view's own (`now-15m` would move).
  const query = viewQuery({ ...s, range: { last: null } }, bound);
  const source = s.columns.length ? s.columns : true;
  if (!tf) return { query, from: page.from, size, _source: source, track_total_hits: false, ...(s.sort ? { sort: [{ [s.sort.field]: { order: s.sort.order, missing: "_last" } }] } : {}) };
  const body = { query, size, sort: exportSort(s.sort, tf), _source: source, fields: timeValue(tf), track_total_hits: false };
  if (page.after === null) return body;
  // `search_after` goes first, so the first `"search_after":0` in the text is its own; a function,
  // so a `$` in the sort text is never read as a replacement pattern.
  return JSON.stringify({ search_after: 0, ...body }).replace('"search_after":0', () => `"search_after":${page.after}`);
}

/**
 * The export's pages: each search's hits as they come, until a short page, the cap, or (by
 * `from`) the cluster's window. `stop()` is asked between pages (a cancel).
 */
export async function* exportPages(s: View, search: (body: Record<string, unknown> | string) => Promise<ExportHit[]>, opts: { started: number; max?: number; page?: number; stop?: () => boolean }): AsyncGenerator<ExportHit[]> {
  const max = opts.max ?? EXPORT_MAX_ROWS;
  const size = opts.page ?? EXPORT_PAGE;
  let after: string | null = null;
  let from = 0;
  let rows = 0;
  while (rows < max && !opts.stop?.()) {
    if (!s.timeField && from >= EXPORT_FROM_MAX) return;
    const want = Math.min(size, max - rows, s.timeField ? Infinity : EXPORT_FROM_MAX - from);
    const hits = await search(exportBody(s, opts.started, { after, from }, want));
    if (hits.length === 0) return;
    rows += hits.length;
    yield hits;
    if (hits.length < want) return;
    from += hits.length;
    after = hits[hits.length - 1].sortText ?? null;
    if (s.timeField && after === null) return;
  }
}

/** What starts a formula in a spreadsheet (OWASP's CSV injection list). */
const FORMULA = /^[=+\-@\t\r]/;

/** A CSV field (RFC 4180): quoted when it holds a comma, quote or line break. Text that starts
 * as a formula would gets a leading `'`, so a spreadsheet shows it rather than runs it; a number
 * (`guard` null) is written as it is, and a header may start with `@` (ECS's `@timestamp`). */
export function csvField(v: string, guard: RegExp | null = FORMULA): string {
  const safe = guard?.test(v) ? `'${v}` : v;
  return /[",\r\n]/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe;
}

/** A leaf's JSON text as a CSV field: a string decoded (and guarded), anything else as written. */
const csvLeaf = (raw: string | undefined) => (raw === undefined ? "" : raw.startsWith('"') ? csvField(JSON.parse(raw) as string) : csvField(raw, null));

/** A hit's time as ISO 8601 in UTC, or empty. */
function isoTime(h: ExportHit, tf: string): string {
  const t = Number(h.fields?.[tf]?.[0]);
  return Number.isFinite(t) ? new Date(Math.floor(t)).toISOString() : "";
}

/** The file's first line: a CSV header (NDJSON has none). */
export function exportHeader(format: ExportFormat, columns: string[]): string {
  return format === "csv" ? `${columns.map((c) => csvField(c, /^[=+\-\t\r]/)).join(",")}\r\n` : "";
}

/**
 * One hit as a line of the file. CSV: the time, then each column's value (a string as it is, any
 * other value as its JSON), or the document as one line of JSON. NDJSON: an object of the time and
 * the columns (values as the document has them), or the document itself, on one line.
 */
export function exportLine(format: ExportFormat, h: ExportHit, s: Pick<View, "timeField" | "columns">): string {
  const tf = s.timeField;
  const doc = h.source === undefined ? "{}" : formatJson(h.source, 0);
  const raw = s.columns.length ? sourceCells(h.source, true) : null;
  if (format === "csv") {
    const values = [...(tf ? [csvField(isoTime(h, tf))] : []), ...(raw ? s.columns.map((c) => csvLeaf(raw.get(c))) : [csvField(doc)])];
    return `${values.join(",")}\r\n`;
  }
  if (!raw) return `${doc}\n`;
  const parts = [...(tf ? [`${JSON.stringify(tf)}:${JSON.stringify(isoTime(h, tf))}`] : [])];
  for (const c of s.columns) if (c !== tf && raw.has(c)) parts.push(`${JSON.stringify(c)}:${raw.get(c)}`);
  return `{${parts.join(",")}}\n`;
}

/** The file's name: the view, the export's start (UTC), the format. */
export function exportName(view: string, started: number, format: ExportFormat): string {
  const safe = view.replace(/[^A-Za-z0-9._-]+/g, "_").slice(0, 80) || "discover";
  return `${safe}-${new Date(started).toISOString().slice(0, 19).replace(/:/g, "")}Z.${format}`;
}
