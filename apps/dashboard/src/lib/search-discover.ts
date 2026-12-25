/**
 * Discover (the cluster page's `discover` tab): Kibana's and OpenSearch Dashboards' first screen
 * for logs. A view (an index pattern, alias or data stream), its time field, a range, a query in
 * one of the cluster's languages, the chosen columns. Everything here is pure: the requests the
 * tab sends, what it reads from their answers, the query edits of the field sidebar's + and −,
 * and the view as the URL keeps it.
 */
import { formatJson, type MappedField, sortClause, type TableSort, timeFilter, type TimeRange } from "./search-docs";
import type { SavedSpec } from "./search-api";
import { openHref } from "@/components/resource/address";

/** The query languages: KQL and ES|QL on Elasticsearch-flavor clusters, DQL and PPL on OpenSearch ones. */
export type DiscoverMode = "kql" | "esql" | "dql" | "ppl";

export const MODES: Record<"elasticsearch" | "opensearch", { value: DiscoverMode; label: string }[]> = {
  elasticsearch: [
    { value: "kql", label: "KQL" },
    { value: "esql", label: "ES|QL" },
  ],
  opensearch: [
    { value: "dql", label: "DQL" },
    { value: "ppl", label: "PPL" },
  ],
};

/** Whether a mode's query is the search's filter (KQL, DQL), or a whole piped query (ES|QL, PPL). */
export const piped = (mode: DiscoverMode) => mode === "esql" || mode === "ppl";

/** A filter pill (Kibana's phrase filter): documents whose `field` is `value`, or with `negate`
 * the ones whose field isn't. Filters apply to KQL and DQL views; surrounding documents keep them
 * and drop the query, as Kibana's do. */
export interface DiscoverFilter {
  field: string;
  value: string | number | boolean;
  negate: boolean;
}

/** The filters a view keeps at most (the control plane's cap on a saved search's). */
export const MAX_FILTERS = 50;

/** A Discover view, as the URL holds it. */
export interface DiscoverState {
  view: string;
  /** The time field; `undefined` to pick one from the view's fields, `null` for none. */
  timeField: string | null | undefined;
  mode: DiscoverMode;
  query: string;
  /** Only KQL and DQL views apply them (a piped query has its own `WHERE`). */
  filters: DiscoverFilter[];
  range: TimeRange;
  columns: string[];
  sort: TableSort | null;
}

/** The documents a page of the table shows. */
export const DISCOVER_PAGE = 50;
/** The documents the field sidebar's top values are counted over (`sampler`'s `shard_size`). */
export const SAMPLE_SIZE = 500;
/** The rows a piped query (ES|QL, PPL) returns when it doesn't say. */
export const PIPED_LIMIT = 100;

export function initialState(flavor: "elasticsearch" | "opensearch"): DiscoverState {
  return { view: "", timeField: undefined, mode: MODES[flavor][0].value, query: "", filters: [], range: { last: "24h" }, columns: [], sort: null };
}

/** The filter KQL and DQL texts become: roll serves the `kql` query on both flavors (DQL is KQL's
 * syntax, which OpenSearch Dashboards compiles in the browser). An empty query matches everything. */
function textQuery(query: string): Record<string, unknown> {
  return query.trim() ? { kql: { query: query.trim() } } : { match_all: {} };
}

/** A filter pill's clause: `match_phrase`, as Kibana's phrase filters are. */
const phrase = (f: DiscoverFilter) => ({ match_phrase: { [f.field]: f.value } });

/** The filter pills as `bool` clauses: kept ones in `filter`, negated ones in `must_not`. */
function pills(filters: DiscoverFilter[], filter: Record<string, unknown>[]): Record<string, unknown> {
  const out = filters.filter((f) => !f.negate).map(phrase);
  const not = filters.filter((f) => f.negate).map(phrase);
  return { bool: { filter: [...filter, ...out], ...(not.length ? { must_not: not } : {}) } };
}

/** The query of a KQL or DQL view: its text, its filter pills and the time range, all filters
 * (no scoring), and `extra` filters after them (Live's and an export's bounds). */
export function viewQuery(s: Pick<DiscoverState, "query" | "filters" | "range" | "timeField">, extra: Record<string, unknown>[] = []): Record<string, unknown> {
  const range = s.timeField ? timeFilter(s.timeField, s.range) : null;
  return pills(s.filters, [textQuery(s.query), ...(range ? [range] : []), ...extra]);
}

/** The view's filters with one more: a pill on the same field and value is replaced (its
 * `negate` flips, as Kibana's + and − do), past [`MAX_FILTERS`] none is added. */
export function addFilter(filters: DiscoverFilter[], f: DiscoverFilter): DiscoverFilter[] {
  const same = (x: DiscoverFilter) => x.field === f.field && x.value === f.value;
  if (filters.some(same)) return filters.map((x) => (same(x) ? f : x));
  return filters.length >= MAX_FILTERS ? filters : [...filters, f];
}

/** `POST /<view>/_search` of a KQL or DQL view: a page newest first (or by a column), and on the
 * first page the documents over time (`auto_date_histogram`, its buckets in `zone`). */
export function searchBody(s: DiscoverState, from = 0, size = DISCOVER_PAGE, zone = "UTC"): Record<string, unknown> {
  const sort = sortClause(s.sort) ?? (s.timeField ? [{ [s.timeField]: { order: "desc", unmapped_type: "date" } }] : undefined);
  return {
    query: viewQuery(s),
    from,
    size,
    track_total_hits: true,
    ...(sort ? { sort } : {}),
    ...(s.timeField ? { fields: timeValue(s.timeField) } : {}),
    ...(s.timeField && from === 0 ? { aggs: { over_time: { auto_date_histogram: { field: s.timeField, buckets: 60, time_zone: zone } } } } : {}),
  };
}

/** The top values of one field over a sample of the view's matching documents (about
 * [`SAMPLE_SIZE`] a shard: `sampler` keeps each shard's best, which are all equal under filters). */
export function sampleBody(s: Pick<DiscoverState, "query" | "filters" | "range" | "timeField">, field: string, size = 5): Record<string, unknown> {
  return { size: 0, query: viewQuery(s), aggs: { sample: { sampler: { shard_size: SAMPLE_SIZE }, aggs: { top: { terms: { field, size } } } } } };
}

/** A field's top values from [`sampleBody`]'s answer, and how many documents were sampled. */
export function topValues(resp: unknown): { sampled: number; values: { value: string | number | boolean; count: number }[] } {
  type Bucket = { key: string | number | boolean; key_as_string?: string; doc_count: number };
  const sample = (resp as { aggregations?: { sample?: { doc_count?: number; top?: { buckets?: Bucket[] } } } } | null)?.aggregations?.sample;
  return {
    sampled: sample?.doc_count ?? 0,
    values: (sample?.top?.buckets ?? []).map((b) => ({ value: b.key_as_string ?? b.key, count: b.doc_count })),
  };
}

/** The bounds of a range at `now` (milliseconds), for languages that take times written out. */
export function rangeBounds(range: TimeRange, now: number): { gte?: number; lt?: number } {
  if ("gte" in range) return { gte: range.gte, lt: range.lt };
  if (!range.last) return {};
  const m = /^(\d+)([smhd])$/.exec(range.last);
  if (!m) return {};
  const unit = { s: 1_000, m: 60_000, h: 3_600_000, d: 86_400_000 }[m[2] as "s" | "m" | "h" | "d"];
  return { gte: now - Number(m[1]) * unit };
}

/** An ES|QL or PPL identifier, in backquotes (a backquote doubled). */
const quoted = (name: string) => `\`${name.replace(/`/g, "``")}\``;

/** The query after the view's own lines, without a leading `|`. */
const tail = (query: string) => query.trim().replace(/^\|\s*/, "");

/**
 * The ES|QL of a view: `FROM <view> | WHERE <time range> | <query>`, the query being what the
 * user typed after it (the newest [`PIPED_LIMIT`] rows when it's empty).
 */
export function esqlText(s: Pick<DiscoverState, "view" | "timeField" | "range" | "query">, now: number): string {
  const lines = [`FROM ${s.view}`];
  const b = s.timeField ? rangeBounds(s.range, now) : {};
  const iso = (ms: number) => `TO_DATETIME("${new Date(ms).toISOString()}")`;
  const conds = [b.gte !== undefined ? `${quoted(s.timeField!)} >= ${iso(b.gte)}` : null, b.lt !== undefined ? `${quoted(s.timeField!)} < ${iso(b.lt)}` : null].filter(Boolean);
  if (conds.length) lines.push(`WHERE ${conds.join(" AND ")}`);
  const rest = tail(s.query);
  if (rest) lines.push(rest);
  else lines.push(...(s.timeField ? [`SORT ${quoted(s.timeField)} DESC`] : []), `LIMIT ${PIPED_LIMIT}`);
  return lines.join("\n| ");
}

/** The PPL of a view: `source=<view> | where <time range> | <query>` (the newest
 * [`PIPED_LIMIT`] rows when the query is empty). PPL's timestamps are `yyyy-MM-dd HH:mm:ss`, UTC. */
export function pplText(s: Pick<DiscoverState, "view" | "timeField" | "range" | "query">, now: number): string {
  const parts = [`source=${s.view}`];
  const b = s.timeField ? rangeBounds(s.range, now) : {};
  const ts = (ms: number) => `'${new Date(ms).toISOString().replace("T", " ").slice(0, 19)}'`;
  const conds = [b.gte !== undefined ? `${quoted(s.timeField!)} >= ${ts(b.gte)}` : null, b.lt !== undefined ? `${quoted(s.timeField!)} < ${ts(b.lt)}` : null].filter(Boolean);
  if (conds.length) parts.push(`where ${conds.join(" and ")}`);
  const rest = tail(s.query);
  if (rest) parts.push(rest);
  else parts.push(...(s.timeField ? [`sort - ${quoted(s.timeField)}`] : []), `head ${PIPED_LIMIT}`);
  return parts.join(" | ");
}

/** The table of an ES|QL (`columns`, `values`) or PPL (`schema`, `datarows`) answer. */
export function pipedTable(resp: unknown): { columns: string[]; types: string[]; rows: unknown[][] } {
  const r = (resp ?? {}) as { columns?: { name: string; type: string }[]; values?: unknown[][]; schema?: { name: string; type: string }[]; datarows?: unknown[][] };
  const cols = r.columns ?? r.schema ?? [];
  return { columns: cols.map((c) => c.name), types: cols.map((c) => c.type), rows: r.values ?? r.datarows ?? [] };
}

/** A request Discover sends, as the console takes it. A body that is text is sent as written
 * (`search_after` with sort values kept exactly as the cluster sent them). */
export interface EsRequest {
  method: "POST";
  path: string;
  body: Record<string, unknown> | string;
}

/** A request as the console takes it: `METHOD path`, then its body. */
export const requestText = (r: EsRequest) => `${r.method} ${r.path}\n${typeof r.body === "string" ? formatJson(r.body) : JSON.stringify(r.body, null, 2)}`;

/** `POST /<view>/_search` with `body`. The commas between several stay: a project's people may only send a path that hides nothing. */
export const viewSearch = (view: string, body: Record<string, unknown> | string): EsRequest => ({ method: "POST", path: `/${encodeURIComponent(view).replace(/%2C/g, ",")}/_search`, body });

/** The request a view sends. */
export function viewRequest(s: DiscoverState, now: number, from = 0, zone = "UTC"): EsRequest {
  if (s.mode === "esql") return { method: "POST", path: "/_query", body: { query: esqlText(s, now) } };
  if (s.mode === "ppl") return { method: "POST", path: "/_plugins/_ppl", body: { query: pplText(s, now) } };
  return viewSearch(s.view, searchBody(s, from, DISCOVER_PAGE, zone));
}

/** What the sidebar's sample and a field's chart count over: in KQL and DQL the view's query and
 * filters, in ES|QL and PPL the range alone (their query isn't a filter). */
export const countedOver = (s: DiscoverState): Pick<DiscoverState, "query" | "filters" | "range" | "timeField"> =>
  piped(s.mode) ? { query: "", filters: [], range: s.range, timeField: s.timeField } : s;

/** A KQL (and DQL) field name, its special characters escaped. */
function kqlField(name: string): string {
  return name.replace(/[\\():<>"*{}\s]/g, (c) => `\\${c}`);
}

/** A KQL (and DQL) quoted value. */
function kqlValue(v: string | number | boolean): string {
  return `"${String(v).replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
}

/**
 * The field sidebar's + and − on a piped query (KQL and DQL get a filter pill, [`addFilter`]):
 * the query with documents whose `field` is `value` kept (or left out, `exclude`), as a
 * `WHERE`/`where` line. Given KQL or DQL, `and field: "value"` (`not` before it to leave out),
 * the query so far in parentheses.
 */
export function withFilter(mode: DiscoverMode, query: string, field: string, value: string | number | boolean, exclude: boolean): string {
  const q = query.trim();
  if (mode === "esql" || mode === "ppl") {
    // The backslash and the quote; ES|QL also reads `\n`, `\r` and `\t` (a log line's breaks and
    // tabs), where PPL takes them raw and keeps any other backslash as written.
    const breaks = mode === "esql" ? /[\\\n\r\t]/g : /\\/g;
    const esc = (t: string, q: string) => t.replace(breaks, (c) => ({ "\\": "\\\\", "\n": "\\n", "\r": "\\r", "\t": "\\t" })[c]!).replaceAll(q, `\\${q}`);
    const v = typeof value === "string" ? `"${esc(value, '"')}"` : String(value);
    const pplV = typeof value === "string" ? `'${esc(value, "'")}'` : String(value);
    const line = mode === "esql" ? `WHERE ${quoted(field)} ${exclude ? "!=" : "=="} ${v}` : `where ${quoted(field)} ${exclude ? "!=" : "="} ${pplV}`;
    return q ? `${q}\n| ${line}` : line;
  }
  const clause = `${exclude ? "not " : ""}${kqlField(field)}: ${kqlValue(value)}`;
  return q ? `(${q}) and ${clause}` : clause;
}

/** One field of the view, from `_field_caps`. */
export interface ViewField extends MappedField {
  aggregatable: boolean;
  /** The view's indices map it as more than one type. */
  conflict: boolean;
  /** Every type the view's indices map it as (`type` is the first by name). */
  types: string[];
}

/** The view's fields from `_field_caps` (metadata fields left out), sorted by name. A field mapped
 * as several types takes the first and is marked. */
export function viewFields(caps: unknown): ViewField[] {
  const fields = (caps as { fields?: Record<string, Record<string, { type?: string; aggregatable?: boolean; metadata_field?: boolean }>> } | null)?.fields ?? {};
  const out: ViewField[] = [];
  for (const [name, byType] of Object.entries(fields)) {
    const types = Object.entries(byType).filter(([t, c]) => !c.metadata_field && t !== "object" && t !== "nested" && t !== "unmapped");
    if (name.startsWith("_") || types.length === 0) continue;
    out.push({ name, type: types[0][0], types: types.map(([t]) => t), aggregatable: types.every(([, c]) => c.aggregatable === true), conflict: types.length > 1 });
  }
  return out.sort((a, b) => a.name.localeCompare(b.name));
}

/** The field a field's top values are counted on: itself when it aggregates, else its keyword
 * multi-field (`message.keyword`), else `null`. */
export function valuesField(fields: ViewField[], name: string): string | null {
  const own = fields.find((f) => f.name === name);
  if (own?.aggregatable) return name;
  const sub = fields.find((f) => f.name === `${name}.keyword` && f.aggregatable);
  return sub ? sub.name : null;
}

/** The time fields a view may be browsed by: its date fields. */
export const dateFields = (fields: ViewField[]) => fields.filter((f) => f.type === "date" || f.type === "date_nanos").map((f) => f.name);

/** The view as the URL's hash keeps it:
 * `#discover?saved=…&view=…&tf=…&mode=…&q=…&f=…&range=…&col=…&sort=…&live=1`, `saved` the saved
 * search it was opened from, each `f` a filter pill as JSON (`[field, value, negate]`) and `live`
 * Live mode on ([`hashLive`]). */
export function stateToHash(s: DiscoverState, saved?: string | null, live = false): string {
  const p = new URLSearchParams();
  if (saved) p.set("saved", saved);
  if (s.view) p.set("view", s.view);
  if (s.timeField !== undefined) p.set("tf", s.timeField ?? "-");
  p.set("mode", s.mode);
  if (s.query) p.set("q", s.query);
  for (const f of s.filters) p.append("f", JSON.stringify([f.field, f.value, f.negate]));
  p.set("range", "gte" in s.range ? `${s.range.gte}-${s.range.lt}` : (s.range.last ?? "all"));
  for (const c of s.columns) p.append("col", c);
  if (s.sort) p.set("sort", `${s.sort.column}:${s.sort.field}:${s.sort.order}`);
  if (live) p.set("live", "1");
  return `#discover?${p.toString()}`;
}

/** Whether the URL opens the view in Live mode (`live=1`). */
export function hashLive(hash: string): boolean {
  const at = hash.indexOf("?");
  return hash.startsWith("#discover") && at >= 0 && new URLSearchParams(hash.slice(at + 1)).get("live") === "1";
}

/** A service's lines as a roll apps search drain writes them (crates/apps-control/src/drains.rs,
 * `ecs_doc`): ECS documents in `logs-roll.apps-<namespace>`, the service's id in
 * `roll.service_id`, its environment in `service.environment` and the deployment in
 * `roll.deployment` (all keywords, `ecs@mappings`). */
export interface AppLogs {
  cluster: string;
  /** The drain's data stream, or `logs-roll.apps-*` when its namespace isn't known. */
  stream: string;
  service: string;
  environment?: string;
  deployment?: string;
}

/** Discover on an app's logs (the service page's "Discover" link): its drain's data stream,
 * filtered to the service (and environment and deployment), the last 15 minutes, in Live mode. */
export function appLogsHref(a: AppLogs): string {
  const pill = (field: string, value: string): DiscoverFilter => ({ field, value, negate: false });
  const filters = [pill("roll.service_id", a.service), ...(a.environment ? [pill("service.environment", a.environment)] : []), ...(a.deployment ? [pill("roll.deployment", a.deployment)] : [])];
  const s: DiscoverState = { view: a.stream, timeField: "@timestamp", mode: "kql", query: "", filters, range: { last: "15m" }, columns: ["log.level", "message"], sort: null };
  return openHref(`search:${a.cluster}`, { place: "discover" }) + stateToHash(s, null, true);
}

/** [`stateToHash`] read back, what it doesn't hold (or holds wrongly) taken from `base`. */
export function hashToState(hash: string, base: DiscoverState, modes: DiscoverMode[]): DiscoverState {
  const at = hash.indexOf("?");
  if (!hash.startsWith("#discover") || at < 0) return base;
  const p = new URLSearchParams(hash.slice(at + 1));
  const tf = p.get("tf");
  const mode = p.get("mode") as DiscoverMode | null;
  const r = p.get("range");
  let range: TimeRange = base.range;
  const abs = r ? /^(\d+)-(\d+)$/.exec(r) : null;
  if (abs && Number(abs[1]) < Number(abs[2])) range = { gte: Number(abs[1]), lt: Number(abs[2]) };
  else if (r === "all") range = { last: null };
  else if (r && /^\d+[smhd]$/.test(r)) range = { last: r };
  const sort = p.get("sort")?.split(":");
  const filters = p.getAll("f").flatMap((t): DiscoverFilter[] => {
    try {
      const [field, value, negate] = JSON.parse(t) as unknown[];
      const ok = typeof field === "string" && field !== "" && ["string", "number", "boolean"].includes(typeof value) && typeof negate === "boolean";
      return ok ? [{ field, value: value as DiscoverFilter["value"], negate }] : [];
    } catch {
      return [];
    }
  });
  return {
    view: p.get("view") ?? base.view,
    timeField: tf === null ? base.timeField : tf === "-" ? null : tf,
    mode: mode && modes.includes(mode) ? mode : base.mode,
    query: p.get("q") ?? base.query,
    // A piped query has no pills, whatever a hand-edited URL says.
    filters: piped(mode && modes.includes(mode) ? mode : base.mode) ? [] : p.has("f") ? filters.slice(0, MAX_FILTERS) : base.filters,
    range,
    columns: p.getAll("col").length ? p.getAll("col") : base.columns,
    sort: sort && sort.length === 3 && (sort[2] === "asc" || sort[2] === "desc") ? { column: sort[0], field: sort[1], order: sort[2] } : base.sort,
  };
}

/** The URL's saved search (`#discover?saved=<id>`), and whether the URL holds a view of its own
 * (an opened search's edits): with none, the saved search's own view opens. */
export function hashSaved(hash: string): { id: string; ownView: boolean } | null {
  const at = hash.indexOf("?");
  if (!hash.startsWith("#discover") || at < 0) return null;
  const p = new URLSearchParams(hash.slice(at + 1));
  const id = p.get("saved");
  return id ? { id, ownView: p.has("view") } : null;
}

// ---- Saved searches (kept by roll's control plane: `crates/search-control/src/saved.rs`).

/** A view as a saved search keeps it (an undecided time field is none). */
export function toSpec(s: DiscoverState): SavedSpec {
  return { view: s.view, time_field: s.timeField ?? null, mode: s.mode, query: s.query, filters: s.filters, range: s.range, columns: s.columns, sort: s.sort };
}

/** A saved search opened as a view; a mode this cluster's flavor hasn't falls back on its first,
 * and a piped one has no filter pills (the control plane refuses them there). */
export function fromSpec(spec: SavedSpec, modes: DiscoverMode[]): DiscoverState {
  const mode = modes.includes(spec.mode) ? spec.mode : modes[0];
  return {
    view: spec.view,
    timeField: spec.time_field,
    mode,
    query: spec.query,
    filters: piped(mode) ? [] : (spec.filters ?? []),
    range: spec.range,
    columns: spec.columns,
    sort: spec.sort,
  };
}

/** JSON with every object's keys sorted, so two specs compare by what they hold. */
const canonical = (v: unknown): string =>
  Array.isArray(v)
    ? `[${v.map(canonical).join(",")}]`
    : v && typeof v === "object"
      ? `{${Object.keys(v)
          .sort()
          .map((k) => `${JSON.stringify(k)}:${canonical((v as Record<string, unknown>)[k])}`)
          .join(",")}}`
      : JSON.stringify(v ?? null);

/** Whether a view differs from the saved search it was opened from. */
export const edited = (s: DiscoverState, spec: SavedSpec) => canonical(toSpec(s)) !== canonical(spec);

// ---- Surrounding documents (Kibana's "View surrounding documents").

/** The order around an anchor: the time field, then `_doc` (Kibana's default tiebreaker), both
 * the same way. Sort values of `_doc` are per shard, so documents of one millisecond on different
 * shards keep a stable but arbitrary order (a "more" that ends between two such documents of one
 * time and one `_doc` number can skip the second). When any of the view's indices map the time
 * field as `date_nanos`, it sorts as nanoseconds (`numeric_type`, as Kibana's do), so `date` and
 * `date_nanos` indices order as one. */
const contextSort = (tf: string, order: "asc" | "desc", nanos: boolean) => [
  { [tf]: { order, unmapped_type: "date", ...(nanos ? { numeric_type: "date_nanos" } : {}) } },
  { _doc: { order } },
];

/** The time field as epoch milliseconds in each hit's `fields`, whatever its format in `_source`. */
export const timeValue = (tf: string) => [{ field: tf, format: "epoch_millis" }];

/** `POST /<index>/_search` for the anchor itself (by id on its own index): its source, its time,
 * and its sort values for `search_after`. */
export function anchorBody(tf: string, id: string, nanos = false): Record<string, unknown> {
  return { size: 1, query: { ids: { values: [id] } }, sort: contextSort(tf, "desc", nanos), fields: timeValue(tf), track_total_hits: false };
}

/**
 * The body of `POST /<view>/_search` for `size` more documents on one side of an anchor, after
 * `after` (the raw `sort` array of the last document on that side, or the anchor's): `newer`
 * ascending (shown reversed above it), `older` descending. As in Kibana, the query and the range
 * don't apply and the filter pills do, and documents without a time value are left out (they'd
 * sort last both ways). It's text: the sort values go back exactly as the cluster
 * sent them (a `date_nanos` value is past 2^53, which a JavaScript number would round).
 */
export function surroundingBody(s: Pick<DiscoverState, "filters">, tf: string, after: string, side: "newer" | "older", size: number, nanos = false): string {
  // `search_after` goes first, so the first `"search_after":0` in the text is its own (a pill on a
  // field of that name comes later).
  const body = { search_after: 0, size, query: pills(s.filters, [{ exists: { field: tf } }]), sort: contextSort(tf, side === "newer" ? "asc" : "desc", nanos), fields: timeValue(tf), track_total_hits: false };
  // A function, so a `$` in the sort text is never read as a replacement pattern.
  return JSON.stringify(body).replace('"search_after":0', () => `"search_after":${after}`);
}

/**
 * A sort text whose last value is `_doc`, with that value replaced by `doc` (or, given a function,
 * by what it makes of the value): `search_after` from it reads documents that tie on the values
 * before it again (an export's page edges: without a point in time `_doc` is per shard and a merge
 * renumbers it, so a strict edge can skip or repeat ties; the caller drops the ones it has).
 * `null` when the text doesn't end in a number.
 */
export function edgeAfter(sortText: string, doc: number | ((last: number) => number)): string | null {
  const m = /,\s*(-?\d+)\s*\]\s*$/.exec(sortText);
  return m ? `${sortText.slice(0, m.index)},${typeof doc === "function" ? doc(Number(m[1])) : doc}]` : null;
}

/** A sort text without its last value (`_doc`): what ties share. */
export const tieOf = (sortText: string) => sortText.replace(/,\s*-?\d+\s*\]\s*$/, "]");

/** How many more surrounding documents a click loads. */
export const CONTEXT_STEP = 5;

// ---- Visualizing a field.

/** How a field is drawn: its top values, its numbers' spread, or its dates over time. */
export type FieldChart = "terms" | "number" | "date";

const NUMERIC = new Set(["long", "integer", "short", "byte", "double", "float", "half_float", "scaled_float", "unsigned_long"]);

/** The chart a field gets (on the field the values come from), or `null` when it doesn't aggregate. */
export function chartOf(fields: ViewField[], name: string): { kind: FieldChart; field: string } | null {
  const f = fields.find((x) => x.name === name);
  if (!f) return null;
  if (f.type === "date" || f.type === "date_nanos") return f.aggregatable ? { kind: "date", field: name } : null;
  if (NUMERIC.has(f.type)) return f.aggregatable ? { kind: "number", field: name } : null;
  const on = valuesField(fields, name);
  return on ? { kind: "terms", field: on } : null;
}

/** The bars a chart draws. */
export const CHART_BARS = { terms: 10, number: 30, date: 40 } as const;

/**
 * One request for a field's chart over the view's whole query and range (not the sidebar's
 * sample): the bars (`terms`, `variable_width_histogram` for numbers, `auto_date_histogram` for
 * dates, in `zone`), with the distinct values (`cardinality`, approximate past 3,000), the
 * documents without a value (`missing`), for numbers and dates `min` and `max`, and for numbers
 * `avg`. All cheap: one pass over doc values, no scripts.
 */
export function chartBody(s: Pick<DiscoverState, "query" | "filters" | "range" | "timeField">, kind: FieldChart, field: string, zone = "UTC"): Record<string, unknown> {
  const bars =
    kind === "terms"
      ? { terms: { field, size: CHART_BARS.terms } }
      : kind === "number"
        ? { variable_width_histogram: { field, buckets: CHART_BARS.number } }
        : { auto_date_histogram: { field, buckets: CHART_BARS.date, time_zone: zone } };
  const extent = kind === "terms" ? {} : { low: { min: { field } }, high: { max: { field } }, ...(kind === "number" ? { mean: { avg: { field } } } : {}) };
  return { size: 0, track_total_hits: true, query: viewQuery(s), aggs: { bars, distinct: { cardinality: { field } }, missing: { missing: { field } }, ...extent } };
}

/** A chart's bar: its label (a value, or where a range of numbers or dates starts), its bounds
 * for numbers and dates, and its documents. */
export interface ChartBar {
  key: string | number | boolean;
  from?: number;
  to?: number;
  count: number;
}

/** What [`chartBody`]'s answer says. */
export interface ChartData {
  bars: ChartBar[];
  /** The documents the query and range match. */
  total: number;
  /** In the top values (`terms` only): the documents with another value. */
  other: number;
  distinct: number | null;
  missing: number | null;
  min: number | null;
  max: number | null;
  /** Numbers only. */
  avg: number | null;
}

export function chartData(kind: FieldChart, resp: unknown): ChartData {
  type B = { key: string | number | boolean; key_as_string?: string; doc_count: number; min?: number; max?: number };
  type A = { buckets?: B[]; sum_other_doc_count?: number; value?: number | null; doc_count?: number; interval?: string };
  const r = (resp ?? {}) as { hits?: { total?: { value?: number } }; aggregations?: Record<string, A> };
  const a = r.aggregations ?? {};
  const buckets = a.bars?.buckets ?? [];
  const step = kind === "date" && buckets.length > 1 ? Number(buckets[1].key) - Number(buckets[0].key) : 0;
  const bars = buckets.map((b, i): ChartBar => {
    if (kind === "terms") return { key: b.key_as_string ?? b.key, count: b.doc_count };
    if (kind === "number") return { key: b.key, from: b.min ?? Number(b.key), to: b.max ?? Number(b.key), count: b.doc_count };
    const from = Number(b.key);
    return { key: from, from, to: Number(buckets[i + 1]?.key ?? from + (step || 1)), count: b.doc_count };
  });
  return {
    bars,
    total: r.hits?.total?.value ?? 0,
    other: a.bars?.sum_other_doc_count ?? 0,
    distinct: a.distinct?.value ?? null,
    missing: a.missing?.doc_count ?? null,
    min: a.low?.value ?? null,
    max: a.high?.value ?? null,
    avg: a.mean?.value ?? null,
  };
}

// ---- Times in the viewer's zone.

/** The viewer's time zone, shown next to the times (`Europe/Budapest`). */
export function viewerZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
}

/** Where the viewer's choice of zone is kept (this browser only): `utc`, or the viewer's own. */
const ZONE_KEY = "roll.search.discover.zone";

/** The zone times are shown in: UTC when the viewer chose it, else theirs. */
export function shownZone(): string {
  try {
    if (localStorage.getItem(ZONE_KEY) === "utc") return "UTC";
  } catch {
    // Storage blocked: the viewer's zone.
  }
  return viewerZone();
}

/** Keeps the viewer's choice: UTC, or their own zone. */
export function keepZone(utc: boolean) {
  try {
    if (utc) localStorage.setItem(ZONE_KEY, "utc");
    else localStorage.removeItem(ZONE_KEY);
  } catch {
    // Storage blocked: the choice lasts until the page is left.
  }
}

/** A time (epoch milliseconds, or ISO text: without an offset it's UTC, as Elasticsearch reads it)
 * in `zone`, to the millisecond: `2026-11-26 13:59:00.000`. Anything else is shown as it is. */
export function localTime(v: unknown, zone = viewerZone()): string {
  const iso = (t: string) => (/T\d\d:\d\d(:\d\d(\.\d+)?)?$/.test(t) ? `${t}Z` : t);
  const ms = typeof v === "number" ? v : typeof v === "string" && v.trim() ? (/^-?\d+(\.\d+)?$/.test(v.trim()) ? Number(v) : Date.parse(iso(v.trim()))) : NaN;
  if (!Number.isFinite(ms) || Math.abs(ms) > 8.64e15) return v == null ? "" : String(v);
  const p = Object.fromEntries(
    new Intl.DateTimeFormat("en-CA", { timeZone: zone, year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" })
      .formatToParts(new Date(ms))
      .map((x) => [x.type, x.value]),
  );
  const milli = String(Math.floor(((ms % 1000) + 1000) % 1000)).padStart(3, "0");
  return `${p.year}-${p.month}-${p.day} ${p.hour}:${p.minute}:${p.second}.${milli}`;
}
