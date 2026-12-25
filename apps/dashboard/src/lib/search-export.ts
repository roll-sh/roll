/**
 * Discover's export: a KQL or DQL view's documents as CSV or NDJSON, its visible columns, read a
 * page at a time and written as each page comes, at most [`EXPORT_MAX_ROWS`].
 *
 * Pages go through the same per-index search route as the table (read on the view, so a caller
 * who can see Discover can export it; the console's point in time is the cluster admin's). They
 * follow each other with `search_after` on the table's order, then the time field, then `_doc`,
 * the sort values sent back as the cluster's own text (a `date_nanos` past 2^53 stays exact).
 *
 * The range is pinned on the cluster's clock, never the browser's: the first page reads the view's
 * own range (`now-15m` up to `now`) and resolves the same date math in a `date_range` aggregation;
 * later pages read between those two numbers, so documents written meanwhile don't shift the pages.
 *
 * Without a point in time `_doc` is per shard and a merge renumbers it, so a strict page edge can
 * skip or repeat documents that tie on the values before it. Each page starts at its edge
 * inclusively (`_doc` -1: every tie again) and drops the ties already written; a page that is all
 * written ties goes on past them (from one below the last `_doc`, so the same number on another
 * shard isn't skipped). A view without a time field pages by `from` (then `_doc`), to the
 * cluster's 10,000.
 */
import { formatJson, sourceCells, type TableSort } from "./search-docs";
import { edgeAfter, tieOf, timeValue, viewQuery, type DiscoverState } from "./search-discover";
import { hitKey } from "./search-tail";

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
  _routing?: string;
  /** `_source` as the answer's own text. */
  source?: string;
  /** The `sort` array as the answer's own text. */
  sortText?: string;
  fields?: Record<string, unknown[]>;
}

/** A page's answer: its hits, and the parsed response (the first page's `pin` aggregation). */
export interface ExportPage {
  hits: ExportHit[];
  value?: unknown;
}

type View = Pick<DiscoverState, "view" | "query" | "filters" | "range" | "timeField" | "columns" | "sort">;

/** The range every page after the first reads, as the cluster resolved it (epoch milliseconds). */
export interface ExportPin {
  gte?: number;
  lte: number;
}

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
 * The body of a page: after `after` (a sort text; `null` for the first page), or at `from` for a
 * view without a time field. With no `pin` yet, the view's own range up to `now`, and (for a range
 * up to now) the `pin` aggregation that says what the cluster took those to be; with one, its
 * numbers.
 */
export function exportBody(s: View, pin: ExportPin | null, page: { after: string | null; from: number }, size = EXPORT_PAGE): Record<string, unknown> | string {
  const tf = s.timeField;
  const source = s.columns.length ? s.columns : true;
  if (!tf) {
    const sort = [...(s.sort ? [{ [s.sort.field]: { order: s.sort.order, missing: "_last" } }] : []), "_doc"];
    return { query: viewQuery(s), from: page.from, size, _source: source, sort, track_total_hits: false };
  }
  const relative = !("gte" in s.range);
  const query = pin
    ? viewQuery({ ...s, range: { last: null } }, [{ range: { [tf]: { ...(pin.gte !== undefined ? { gte: pin.gte } : {}), lte: pin.lte, format: "epoch_millis" } } }])
    : viewQuery(s, relative ? [{ range: { [tf]: { lte: "now" } } }] : []);
  const last = "last" in s.range ? s.range.last : null;
  const aggs = !pin && relative ? { aggs: { pin: { date_range: { field: tf, format: "epoch_millis", ranges: [{ ...(last ? { from: `now-${last}` } : {}), to: "now" }] } } } } : {};
  const body = { query, size, sort: exportSort(s.sort, tf), _source: source, fields: timeValue(tf), track_total_hits: false, ...aggs };
  if (page.after === null) return body;
  // `search_after` goes first, so the first `"search_after":0` in the text is its own; a function,
  // so a `$` in the sort text is never read as a replacement pattern.
  return JSON.stringify({ search_after: 0, ...body }).replace('"search_after":0', () => `"search_after":${page.after}`);
}

/** The first page's `pin` aggregation as numbers, or `null` when it has none. */
export function pinOf(value: unknown): ExportPin | null {
  const b = (value as { aggregations?: { pin?: { buckets?: { from?: number; to?: number }[] } } } | null)?.aggregations?.pin?.buckets?.[0];
  return b && typeof b.to === "number" ? { ...(typeof b.from === "number" ? { gte: b.from } : {}), lte: b.to } : null;
}

/**
 * The export's pages: each search's hits as they come (ties already written dropped), until a
 * short page, the cap, or (by `from`) the cluster's window. `stop()` is asked between pages (a
 * cancel).
 */
export async function* exportPages(s: View, search: (body: Record<string, unknown> | string) => Promise<ExportPage>, opts: { max?: number; page?: number; stop?: () => boolean } = {}): AsyncGenerator<ExportHit[]> {
  const max = opts.max ?? EXPORT_MAX_ROWS;
  const size = opts.page ?? EXPORT_PAGE;
  let pin: ExportPin | null = null;
  // The last hit written, and the ones written that tie with it.
  let last: string | null = null;
  let tie = new Set<string>();
  let strict = false;
  let from = 0;
  let rows = 0;
  while (rows < max && !opts.stop?.()) {
    if (!s.timeField && from >= EXPORT_FROM_MAX) return;
    const want = Math.min(size, max - rows, s.timeField ? Infinity : EXPORT_FROM_MAX - from);
    // Strictly after the last hit's `_doc` would skip documents of the same number on other shards
    // (`search_after` goes to each with the same values): one below it re-reads those few, which
    // the ties written drop.
    const after = last === null ? null : strict ? (edgeAfter(last, (d) => d - 1) ?? last) : (edgeAfter(last, -1) ?? last);
    // Room for the ties re-read past the edge, so the new rows still fill a page.
    const ask = strict ? want + Math.min(tie.size, size) : want;
    const r = await search(exportBody(s, pin, { after, from }, ask));
    if (last === null) pin = pinOf(r.value);
    const hits = r.hits.filter((h) => !tie.has(hitKey(h))).slice(0, max - rows);
    if (hits.length === 0) {
      // Only ties already written: on strictly after them, once.
      if (r.hits.length < ask || strict || !s.timeField) return;
      strict = true;
      continue;
    }
    strict = false;
    rows += hits.length;
    yield hits;
    if (r.hits.length < ask) return;
    from += r.hits.length;
    const end = hits[hits.length - 1].sortText ?? null;
    if (s.timeField && end === null) return;
    if (end !== null) {
      const t = tieOf(end);
      if (last === null || tieOf(last) !== t) tie = new Set();
      for (const h of hits) if (h.sortText && tieOf(h.sortText) === t) tie.add(hitKey(h));
    }
    last = end;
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

/** The file's start: a CSV header after a UTF-8 byte order mark (so Excel reads it as UTF-8);
 * NDJSON has none. A header may start with `@` (ECS's `@timestamp`), unless it reads as a call. */
export function exportHeader(format: ExportFormat, columns: string[]): string {
  return format === "csv" ? `\uFEFF${columns.map((c) => csvField(c, /^([=+\-\t\r]|@.*\()/)).join(",")}\r\n` : "";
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

/** The file's name: the view, when the export started (UTC, the browser's clock), the format. */
export function exportName(view: string, started: number, format: ExportFormat): string {
  const safe = view.replace(/[^A-Za-z0-9._-]+/g, "_").slice(0, 80) || "discover";
  return `${safe}-${new Date(started).toISOString().slice(0, 19).replace(/:/g, "")}Z.${format}`;
}
