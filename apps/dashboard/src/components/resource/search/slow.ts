import { slowEntry, type KindSummary, type SearchMetrics, type SlowLogLine, type SlowPhase } from "@/lib/search-performance";

/** What a cluster wrote down as slow, as the page shows it: no React, nothing asked for. */
export type Once = { id: string; at: number; ms: number; /** How many documents matched. */ finds: string; /** What the app calls itself in it. */ from: string; /** What was asked, or the document that was written. Only once somebody asked for it. */ source: string; /** Of the document that was written. */ doc: string; routing: string };
/** The same search, whatever it looked for, however often it was slow. Without the text, those of one index. */
export type Slow = { id: string; phase: SlowPhase; index: string; longest: number; last: number; each: Once[] };

const UNITS: Record<string, number> = { nanos: 1e-6, micros: 1e-3, ms: 1, s: 1000, m: 60_000, h: 3_600_000, d: 86_400_000 };
/** "129.9micros" as milliseconds. Nothing for what isn't a time, or is -1, which means off. */
export function msOf(time: string | undefined): number | undefined {
  const [, n, unit] = /^(\d+(?:\.\d+)?)(nanos|micros|ms|s|m|h|d)$/.exec(time?.trim() ?? "") ?? [];
  return unit ? Number(n) * UNITS[unit] : undefined;
}

/** What a search is made of, without what it looks for. One that was cut off is told by what's left of it. */
export function shapeOf(source: string): string {
  const bare = (v: unknown): unknown => {
    if (Array.isArray(v)) return [...new Set(v.map((x) => JSON.stringify(bare(x))))].map((s) => JSON.parse(s));
    if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, bare(x)]));
    return "?";
  };
  try {
    return JSON.stringify(bare(JSON.parse(source)));
  } catch {
    return [...source.matchAll(/"((?:\\.|[^"\\])*)"\s*:/g)].map((m) => m[1]).join(" ");
  }
}

export function slowOf(lines: readonly SlowLogLine[], index?: string): Slow[] {
  const found = new Map<string, Slow>();
  const met = new Map<string, number>();
  for (const e of lines.map(slowEntry)) {
    if (index && e.index !== index) continue;
    // They have no name of their own: the same with and without its text.
    const same = [e.at, e.index, e.shard, e.phase, e.took].join(" ");
    met.set(same, (met.get(same) ?? 0) + 1);
    const once: Once = { id: `${same} ${met.get(same)}`, at: e.at / 1000, ms: msOf(e.took) ?? e.tookMs, finds: (e.totalHits ?? "").replace(/ hits?$/, ""), from: e.phase === "index" ? "" : (e.id ?? ""), source: e.source, doc: e.phase === "index" ? (e.id ?? "") : "", routing: e.routing ?? "" };
    // What was written is a document, so there's nothing of it to go by.
    const key = [e.phase, e.index, e.phase === "index" ? "" : shapeOf(e.source)].join("\n");
    const s = found.get(key) ?? { id: once.id, phase: e.phase, index: e.index, longest: -1, last: 0, each: [] };
    s.each.push(once);
    if (once.ms > s.longest) Object.assign(s, { longest: once.ms, id: once.id });
    s.last = Math.max(s.last, once.at);
    found.set(key, s);
  }
  for (const s of found.values()) s.each.sort((a, b) => b.at - a.at);
  return [...found.values()].sort((a, b) => b.longest - a.longest);
}

/** A search on one line, without the marks that are only there for a program. */
export function lineOf(source: string): string {
  const say = (v: unknown, deep = true): string => {
    if (Array.isArray(v)) return `[${v.map((x) => say(x)).join(", ")}]`;
    if (!v || typeof v !== "object") return JSON.stringify(v);
    const all = Object.entries(v).map(([k, x]) => `${/^[\w.@-]+$/.test(k) ? k : JSON.stringify(k)}: ${say(x)}`).join(", ");
    return !deep ? all : all ? `{ ${all} }` : "{}";
  };
  try {
    return say(JSON.parse(source), false) || "Everything";
  } catch {
    return source.replace(/\s+/g, " ").slice(0, 400);
  }
}

/** Every key in a search with what's under it and the name it stands under. */
function* within(v: unknown, under = ""): Generator<[key: string, value: unknown, under: string]> {
  if (Array.isArray(v)) for (const x of v) yield* within(x, under);
  else if (v && typeof v === "object")
    for (const [k, x] of Object.entries(v)) {
      yield [k, x, under];
      yield* within(x, k);
    }
}
const leading = (v: unknown) => typeof v === "string" && /(?:^|[\s:(])[*?](?=[\p{L}\p{N}])/u.test(v);
const only = (v: unknown): [string, unknown] => (Object.entries((v ?? {}) as object)[0] as [string, unknown]) ?? ["", undefined];

/** Why it takes long however often it's asked, and what's done about it. Nothing where that doesn't show. */
export function because(phase: SlowPhase, source: string): string {
  if (phase === "fetch") return "It had found them already: the time went into reading the documents it brings back. Asking for fewer with size, or only for the fields you show with _source, is quicker.";
  if (phase === "index") return "The time goes into cutting up its text and filing each of its fields, so a large document or one with many fields takes longer. A field nobody searches in can be left out with \"index\": false.";
  let asked: Record<string, unknown>;
  try {
    asked = JSON.parse(source) as Record<string, unknown>;
  } catch {
    return "";
  }
  // Those are only worked out for what it brings back.
  const all = [...within({ ...asked, script_fields: undefined })];
  for (const [k, v] of all) {
    if (k === "wildcard") {
      const [field, how] = only(v);
      if (leading(typeof how === "object" ? ((how as { value?: unknown; wildcard?: unknown })?.value ?? (how as { wildcard?: unknown })?.wildcard) : how)) return `It looks for words by how they end, so it goes through every word in ${field}. Kept in a field of the type wildcard, they're found without that.`;
    }
    if (k === "query_string" && leading((v as { query?: unknown })?.query)) return "It looks for words by how they end, so it goes through every word there is. A field of the type wildcard finds them without that, and \"allow_leading_wildcard\": false turns such a search down.";
  }
  const regexp = all.find(([k, v]) => k === "regexp" && v && typeof v === "object");
  if (regexp) return `A regular expression is tried on the words in ${only(regexp[1])[0]} one after the other. A prefix, or a field that already holds the part you look for, is quicker.`;
  if (all.some(([k]) => k === "script_score" || k === "_script" || k === "script")) return "Its script runs once for every document that matches. A value that's worked out while writing, in a field of its own, is only looked up.";
  const from = Number(asked.from) || 0;
  if (from >= 1000) return `It skips ${from.toLocaleString("en-US")} documents, and to skip them it has to find and order them first. search_after goes on from the last one instead.`;
  const size = Number(asked.size ?? 10);
  if (size >= 1000) return `It asks for ${size.toLocaleString("en-US")} documents at once. A page of results needs a few dozen, and search_after reads the rest in turns.`;
  if (asked.aggs || asked.aggregations) {
    const most = Math.max(0, ...all.map(([k, v, under]) => (k === "size" && /^(?:terms|composite|significant_terms|multi_terms)$/.test(under) ? Number(v) || 0 : 0)));
    if (most >= 1000) return `It counts and orders up to ${most.toLocaleString("en-US")} groups. Fewer with size, or composite in turns, takes less.`;
    if (!asked.query || only(asked.query)[0] === "match_all") return size ? "It counts over every document in the index. A query, on a time for one, leaves fewer to go through, and with \"size\": 0 its answer is kept for the next one who asks." : "It counts over every document in the index. A query, on a time for one, leaves fewer to go through.";
  }
  const many = Math.max(0, ...all.map(([k, v, under]) => (under === "terms" && k !== "boost" && Array.isArray(v) ? v.length : 0)));
  if (many >= 200) return `It looks for ${many.toLocaleString("en-US")} values at once. A field that says what they have in common is one.`;
  return "";
}

/** The same search for the console, or the document that was written, to look at: written again it would undo what came after. Nothing when only its beginning was kept. */
export function again(s: Slow, o: Once): string | undefined {
  const at = `/${encodeURIComponent(s.index)}`;
  if (s.phase === "index") return o.doc ? `GET ${at}/_doc/${encodeURIComponent(o.doc)}${o.routing ? `?routing=${encodeURIComponent(o.routing)}` : ""}\n` : undefined;
  try {
    return `GET ${at}/_search\n${JSON.stringify(JSON.parse(o.source || "{}"), null, 2)}\n`;
  } catch {
    return;
  }
}

const LEVELS = ["warn", "info", "debug", "trace"] as const;
const PHASES = { search: ["search.slowlog.threshold.query", "search.slowlog.threshold.fetch"], write: ["indexing.slowlog.threshold.index"] } as const;
export type Kind = keyof typeof PHASES;
/** From how many milliseconds on an index writes down what's slow, of what `GET /<index>` answers. Nothing where it doesn't. */
export function limitOf(text: string, kind: Kind): number | undefined {
  const said = JSON.parse(text) as Record<string, { settings?: { index?: Record<string, unknown> } }>;
  const index = said[Object.keys(said).sort().at(-1)!]?.settings?.index ?? {};
  const get = (path: string) => (index[path] ?? path.split(".").reduce<unknown>((at, part) => (at as Record<string, unknown> | undefined)?.[part], index)) as string | undefined;
  const set = PHASES[kind].flatMap((p) => LEVELS.map((l) => msOf(get(`${p}.${l}`)))).filter((ms) => ms !== undefined);
  return set.length ? Math.min(...set) : undefined;
}
/** The settings that say so: one limit, whatever was there before. */
export const limitTo = (kind: Kind, ms: number | undefined) => Object.fromEntries(PHASES[kind].flatMap((p) => LEVELS.map((l) => [`index.${p}.${l}`, l === "warn" && ms !== undefined ? `${ms}ms` : null])));

export const RANGES = [["1h", "Last hour"], ["24h", "Last 24 hours"], ["14d", "Last 14 days"]] as const;
/** What was asked of it in all, by kind. Nothing of a kind nobody asked for. */
export const kindsOf = (m: SearchMetrics) => ([["Searches", m.totals.search], ["Writes", m.totals.index], ["Everything else", m.totals.other]] as const).filter(([, k]) => k.requests + k.rejected > 0) as (readonly [string, KindSummary])[];
