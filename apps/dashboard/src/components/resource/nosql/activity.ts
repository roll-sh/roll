import type { NosqlActivity } from "@/lib/nosql-api";
import { bare } from "./cql-words";

/** What a database says about its clients, its slow queries and its warnings, as a page shows it. No React. */
type Row = Readonly<Record<string, unknown>>;
const text = (v: unknown) => (typeof v === "string" ? v : "");
const plain = (v: unknown) => (text(v) === "null" ? "" : text(v));

/** One app on one machine: its driver opens a connection for each of the database's cores. */
export type Client = { driver: string; version: string; user: string; from: string; keyspaces: string[]; open: number; bare: boolean };
export function clientsOf(rows: readonly Row[]): Client[] {
  const found = new Map<string, Client>();
  for (const r of rows) {
    const from = text(r.address).replace(/:\d+$/, "").replace(/^\[|\]$/g, "");
    const [driver, version, user, keyspace] = [plain(r.driver_name), plain(r.driver_version), plain(r.username), plain(r.keyspace)];
    const key = [driver, version, user, from].join("\n");
    const c = found.get(key) ?? { driver, version, user, from, keyspaces: [], open: 0, bare: false };
    c.open++;
    c.bare ||= r.ssl_enabled === false;
    if (keyspace && !c.keyspaces.includes(keyspace)) c.keyspaces.push(keyspace);
    found.set(key, c);
  }
  return [...found.values()].sort((a, b) => b.open - a.open || a.driver.localeCompare(b.driver));
}

type Once = { id: string; at: number; ms: number; user: string; from: string };
/** The same statement, whatever its values, however often it was slow. Before that's known, those on the same tables. */
export type Slow = { id: string; /** The statement without its values, where the server gives it. */ shape: string; tables: string[]; longest: number; last: number; each: Once[] };
/** A time as the database writes it: seconds since 1970, 0 when it can't be read. */
const at = (v: unknown) => (typeof v === "number" ? v : Date.parse(text(v).replace(" ", "T"))) / 1000 || 0;
const tablesIn = (v: unknown) => (Array.isArray(v) ? v.map(text) : [...text(v).matchAll(/[\w$]+\.[\w$]+/g)].map((m) => m[0])).filter(Boolean);
/** Reading this page asks the database too, and with a low threshold that's slow as well. It's nobody's query. */
const OWN = new Set(["system.clients", "system_traces.node_slow_log", "system_traces.sessions"]);
export const theirs = (rows: readonly Row[]) => rows.filter((r) => !tablesIn(r.table_names).some((t) => OWN.has(t)));
export function slowOf(rows: readonly Row[], texts?: Texts): Slow[] {
  const found = new Map<string, Slow>();
  for (const r of theirs(rows)) {
    const once = { id: text(r.session_id), at: at(r.date), ms: Number(r.duration) / 1000 || 0, user: plain(r.username), from: text(r.source_ip) };
    const [shape, tables] = [text(r.shape), tablesIn(r.table_names)];
    const key = shape || bare(texts?.get(once.id)?.cql ?? "") || tables.join(" ") || once.id;
    const s = found.get(key) ?? { id: once.id, shape, tables, longest: 0, last: 0, each: [] };
    s.each.push(once);
    if (once.ms > s.longest) Object.assign(s, { longest: once.ms, id: once.id });
    s.last = Math.max(s.last, once.at);
    found.set(key, s);
  }
  for (const s of found.values()) s.each.sort((a, b) => b.at - a.at);
  return [...found.values()].sort((a, b) => b.longest - a.longest);
}

/**
 * An answer without what the statements say. A server that knows `text=false` leaves that out itself
 * (nosql-control `activity`, the same fields); one that doesn't sends it unasked, and what the page
 * keeps never has it.
 */
export const unsaid = (a: NosqlActivity): NosqlActivity => ({
  ...a,
  slow_queries: a.slow_queries.map((r) => ({ ...r, command: null, parameters: null })),
  warnings: a.warnings.map((w) => ({ ...(w as Row), statement: null, warning: null })),
});

export type Warning = { at: number; user: string; statement: string; says: string };
export const warningsOf = (rows: readonly unknown[]): Warning[] => (rows as Row[]).map((w) => ({ at: Number(w.at_ms) / 1000 || 0, user: text(w.role), statement: text(w.statement), says: text(w.warning) }));

/** What the slow ones said, by the id of each. Only ever kept by whoever asked for it. */
export type Texts = ReadonlyMap<string, { cql: string; values: string[] }>;
export const textsOf = (a: NosqlActivity): Texts =>
  new Map(
    (a.slow_queries as Row[]).map((r) => {
      const values = r.parameters && typeof r.parameters === "object" ? Object.entries(r.parameters).filter(([k]) => /^(param\[|bound_var_)/.test(k)) : [];
      return [text(r.session_id), { cql: text(r.command), values: values.map(([, v]) => String(v)) }];
    }),
  );

/** Why a statement is slow however little it's asked for, and what's done about it. Nothing where it doesn't show in the statement. */
export function because(statement: string): string {
  const cql = bare(statement).replace(/\s+/g, " ");
  if (!/^select\b/i.test(cql)) return "";
  if (/\ballow filtering\b/i.test(cql)) {
    const column = /\bwhere\s+"?(\w+)/i.exec(cql)?.[1];
    return `ALLOW FILTERING reads rows and throws away those that don't fit. ${column ? `An index on ${column}, or a table that's looked up by it,` : "An index, or a table that's looked up by it,"} reads only the ones asked for.`;
  }
  if (/\bwhere\b/i.test(cql)) return "";
  if (/^select count\s*\(/i.test(cql)) return "It reads every row to count them. A number that's kept up to date while writing answers at once.";
  return /\blimit\b/i.test(cql) ? "" : "It has no WHERE, so it reads the whole table.";
}
