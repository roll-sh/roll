import { pieces } from "@/lib/sql-console";
import type { PgStatements } from "@/lib/roll-api";
import { lasted } from "../trace";
import { tokens } from "../sql/words";
import { postgres } from "./dialect";

/** What ran on a compute and what runs on it now. The numbers come without the text, which is asked for apart. No React. */

/** A statement with its values left out, however they're written. `$1` and names stay. */
export const masked = (sql: string) =>
  pieces(sql)
    .map((p) => (p.kind === "text" ? "'…'" : p.kind === "number" && !p.text.startsWith("$") ? "…" : p.kind === "note" ? (/^\/\*, \.\.\. \*\/$/.test(p.text) ? p.text : " ") : p.text))
    .join("")
    .trim();

type Answer = Pick<PgStatements, "columns" | "rows">;
const named = ({ columns, rows }: Answer) => rows.map((r) => (name: string) => r[columns.indexOf(name)] ?? null);
const num = (v: string | null) => (v === null ? null : Number(v));

export type Slow = {
  /** The same for everybody who looks. Null for one that could hold a password. */
  id: string | null;
  /** Null for one that's gone since. */
  role: string | null;
  calls: number;
  mean: number;
  total: number;
  rows: number;
  /** Percent of what it read that was in memory. Null where it read nothing. */
  cached: number | null;
};
export const slowOf = (answer: Answer): Slow[] =>
  named(answer).map((of) => ({
    id: of("id"),
    role: of("role") === "a dropped role's query" ? null : of("role"),
    calls: Number(of("calls")),
    mean: Number(of("mean_ms")),
    total: Number(of("total_ms")),
    rows: Number(of("rows")),
    cached: num(of("cache_hit_pct")),
  }));

export type Text = {
  /** Without its values. */
  sql: string;
  /** As it was sent. */
  said: string;
  /** Nothing masked and nothing cut off, so it can be explained. */
  whole: boolean;
};
/** The server sends this much of a slow statement. */
const SLOW_CUT = 500;
function textOf(said: string, most = Infinity): Text {
  const sql = masked(said);
  const cut = said.length >= most;
  return { sql: cut ? sql + " …" : sql, said, whole: !cut && sql === said.trim() };
}
/** What each slow statement says, by its id. */
export const slowTexts = (answer: Answer) => new Map(named(answer).flatMap((of) => (of("id") && of("query") ? [[of("id")!, textOf(of("query")!, SLOW_CUT)] as const] : [])));

export type Session = {
  pid: string;
  /** When its statement began (unix ms): with `pid` that's this statement and no other. */
  since: string;
  /** Not one of roll's own. */
  ours: boolean;
  user: string;
  app: string | null;
  /** `left`: a transaction it began and says nothing in, so it keeps its locks. */
  does: "runs" | "left" | "rests";
  /** Sessions it waits for. */
  waits: readonly string[];
  /** Seconds, when it was read: of its transaction and of its statement. */
  open: number;
  ran: number;
};
export const runOf = (s: Pick<Session, "pid" | "since">) => s.pid + ":" + s.since;
export const sessionsOf = (answer: Answer): Session[] =>
  named(answer).map((of) => {
    const state = of("state") ?? "";
    return {
      pid: of("pid") ?? "",
      since: of("query_start") ?? "",
      ours: of("ours") === "t",
      user: of("user") ?? "",
      app: of("app") || null,
      does: state === "active" ? "runs" : state.startsWith("idle in transaction") ? "left" : "rests",
      waits: (of("blocked_by") ?? "").replace(/[{}]/g, "").split(",").filter(Boolean),
      open: Number(of("transaction_s") ?? 0),
      ran: Number(of("query_s") ?? 0),
    };
  });
/** What each session runs, by `runOf`. Null for one that holds a password, which the server keeps. */
export const runTexts = (answer: Answer) =>
  new Map(
    named(answer).flatMap((of) => {
      const said = of("query");
      if (!said || of("ours") !== "t") return [];
      return [[runOf({ pid: of("pid") ?? "", since: of("query_start") ?? "" }), said.startsWith("[not shown") ? null : textOf(said)] as const];
    }),
  );
/** Those that do something, and whoever keeps them waiting. roll's own only when it's that. */
export function busy(all: readonly Session[]) {
  const holds = (s: Session) => all.filter((o) => o.waits.includes(s.pid));
  return all
    .filter((s) => (s.does !== "rests" && s.ours) || holds(s).length)
    .map((s) => ({ ...s, holds: holds(s) }))
    .sort((a, z) => z.holds.length - a.holds.length || (z.does === "left" ? z.open : z.ran) - (a.does === "left" ? a.open : a.ran));
}
export type Busy = ReturnType<typeof busy>[number];

/** "0.4 s", "41 s", "3m". */
export const long = (s: number) => (s < 10 ? s.toFixed(1) + " s" : s < 60 ? Math.round(s) + " s" : lasted(s));
/** "0.94 ms", "215 ms", "1.1 s". */
export const ms = (n: number) => (n < 0.005 ? "<0.01 ms" : n < 10 ? String(Number(n.toFixed(2))) + " ms" : n < 1000 ? Math.round(n) + " ms" : long(n / 1000));

const CLAUSES = /^(from|where|group|order|having|limit|offset|values|set|returning|union|intersect|except|on|left|right|inner|join)$/i;
/** One clause a line, for a statement that came on one. */
export function laid(sql: string) {
  if (sql.includes("\n")) return sql;
  const all = tokens(postgres, sql);
  let depth = 0;
  let last = "";
  return all
    .map((t) => {
      if (t.text === "(") depth++;
      if (t.text === ")") depth--;
      const starts = !depth && t.kind === "key" && CLAUSES.test(t.text) && !(/^join$/i.test(t.text) && /^(left|right|inner|outer|cross|full)$/i.test(last)) && !/^on$/i.test(t.text);
      if (t.text.trim()) last = t.text;
      return starts && t.from ? "\n" + t.text : t.text;
    })
    .join("")
    .replace(/[ \t]+\n/g, "\n");
}

/** Stops what a session does, or closes it, when it's still doing what somebody saw: another statement since then isn't touched. */
export function stopSql(s: Session, since: number) {
  const [does, from, seen] = s.does === "left" ? ["pg_terminate_backend", "xact_start", s.open] : ["pg_cancel_backend", "query_start", s.ran];
  const least = Math.max(0, seen + since - 1).toFixed(1);
  return `select pg_catalog.${does}(pid) from pg_catalog.pg_stat_activity where pid = ${Number(s.pid)} and (${from} is null or ${from} <= pg_catalog.now() - interval '${least} seconds')`;
}
