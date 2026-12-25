import { cellText, columnsOf, hitTexts, sourceCells, visibleColumns, type TimeRange } from "@/lib/search-docs";
import { esRaw } from "@/lib/search-api";
import { localTime, piped, valuesField, viewSearch, type DiscoverFilter, type DiscoverState, type ViewField } from "@/lib/search-discover";
import type { Hit } from "./documents-view";

export type Found = Hit & { /** Its place in the order, as the engine wrote it. */ sortText?: string; /** Its time in milliseconds, however the document writes it. */ fields?: Record<string, unknown[]> };
type Answer = { took: number; hits: { total?: { value: number; relation: string }; hits: Omit<Found, "source" | "sortText">[] } };

/** Documents of what's looked at, their text as it's stored. */
export async function searchHits(cluster: string, view: string, body: Record<string, unknown> | string) {
  const { value, text } = await esRaw<Answer>(cluster, "POST", viewSearch(view, body).path, body);
  const texts = hitTexts(text);
  return { value, took: value.took, total: value.hits.total, hits: value.hits.hits.map((h, i): Found => ({ ...h, source: texts[i]?.source, sortText: texts[i]?.sort })) };
}
/** A document's values by field, taken apart once however often more are read below it. */
export function cellsOf(h: Found): ReadonlyMap<string, string> {
  const had = taken.get(h);
  if (had) return had;
  const cells = sourceCells(h.source);
  taken.set(h, cells);
  return cells;
}
const taken = new WeakMap<Found, ReadonlyMap<string, string>>();

export type Search = (body: Record<string, unknown> | string) => ReturnType<typeof searchHits>;

/** What decides which documents are read. Which columns they're shown in doesn't. */
export const askedOf = ({ columns: _, ...s }: DiscoverState) => JSON.stringify(s);

const SAID = /(^|\.)(message|msg|body|title|name)$/i;
const LEVEL = /(^|\.)(level|severity|severity_text|status)$/i;
const SERVICE = [/(^|\.)service([._]name)?$/i, /(^|\.)(app|application|component|container[._]name)$/i, /(^|\.)host([._]?name)?$/i];
/** What a line of a log says, and gets the room that's left. */
export const messageOf = (names: readonly string[]) => names.find((n) => /(^|\.)(message|msg|event\.original)$/i.test(n)) ?? (names.some((n) => LEVEL.test(n)) ? names.find((n) => /(^|\.)body(\.text)?$/i.test(n)) : undefined);
/**
 * The columns until somebody picks others. A log is read by how bad it is, who says it and what it says; where there's
 * little room what it says comes first. Anything else shows what most documents have.
 */
export function usualColumns(cells: readonly ReadonlyMap<string, string>[], time: string | null | undefined, picked: string[], narrow = false) {
  if (picked.length) return picked;
  const paths = columnsOf(cells.slice(0, 200).map((m) => m.keys()), Infinity).filter((n) => n !== time);
  const message = time ? messageOf(paths) : undefined;
  if (message) {
    const who = SERVICE.map((is) => paths.find((n) => is.test(n))).find(Boolean);
    const before = [paths.find((n) => LEVEL.test(n)), who].filter((n) => n !== undefined);
    return narrow ? [message, ...before] : [...before, message];
  }
  const rank = (n: string) => (LEVEL.test(n) ? 0 : SAID.test(n) ? 1 : 2);
  return visibleColumns(null, [...paths].sort((a, b) => rank(a) - rank(b)));
}

/** A dot stands only before what isn't fine: a level from warning on, an answer from 500 on. */
export function markOf(name: string): (value: string) => "warn" | "bad" | undefined {
  if (/(^|\.)(level|severity|severity_text)$/i.test(name)) return levelMark;
  return /(^|[._])(status|status_?code)$/i.test(name) ? statusMark : noMark;
}
const noMark = () => undefined;
// Some loggers write numbers: 40 is a warning, 50 an error.
const levelMark = (v: string) => (/^(warn|warning|4\d)$/i.test(v) ? "warn" : /^(err|error|severe|fatal|crit|critical|alert|emerg|emergency|panic|[56]\d)$/i.test(v) ? "bad" : undefined);
const statusMark = (v: string) => (/^(5\d\d|error|failed|failure)$/i.test(v) ? "bad" : undefined);

/** A moment in the zone the page shows, however the engine writes it: with a T and a Z, or PPL's plain UTC. Another way of writing a date stays as it is. */
export const inZone = (v: string, zone: string) => (/^\d{4}-\d\d-\d\d[T ]\d\d:\d\d/.test(v) ? localTime(v.replace(" ", "T"), zone) : v);
export const isMoment = (type: string | undefined) => !!type && ["date", "date_nanos", "timestamp", "datetime"].includes(type);

export const timeOfHit = (h: Found, time: string, cells: ReadonlyMap<string, string>, zone: string) => localTime(h.fields?.[time]?.[0] ?? cells.get(time) ?? null, zone) || null;

/** A value short enough to look for, and the field that finds it. Nothing for a list or a whole text. */
export function findable(fields: readonly ViewField[], name: string, value: string) {
  const field = valuesField([...fields], name);
  return field && value !== "" && value !== "null" && value.length <= 256 && !/^[[{]/.test(value) ? field : undefined;
}
export const saidOf = (f: DiscoverFilter) => [f.field.replace(/\.keyword$/, ""), f.negate ? "isn't" : "is", cellText(f.value, 60)] as const;

export const rangeWords = (r: TimeRange) => ("gte" in r ? "in this time" : r.last ? `in the last ${({ "15m": "15 minutes", "1h": "hour", "24h": "24 hours", "7d": "7 days", "30d": "30 days" } as Record<string, string>)[r.last] ?? r.last}` : "");
/** Whether anything but all of it is asked for. */
export const narrowed = (s: DiscoverState) => !piped(s.mode) && (!!s.query.trim() || !!s.filters.length || "gte" in s.range || !!s.range.last);

export const share = (n: number, of: number) => {
  const p = of ? (100 * n) / of : 0;
  return p > 0 && p < 1 ? `${p.toFixed(1)}%` : `${Math.round(p)}%`;
};
