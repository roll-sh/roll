import { pieces, scriptOf, statements } from "@/lib/sql-console";
import type { Dialect, Refused } from "./dialect";
import { calledOf, type Table } from "./tables";

/** What an editor needs to know of SQL: its words, what could come next, and where the database got lost. No React. */

export type Token = { text: string; from: number; kind: "key" | "value" | "note" | "name" | "plain" };
const KINDS = { note: "note", text: "value", number: "value", code: "plain" } as const;
export const tokens = (d: Dialect, sql: string): Token[] =>
  pieces(sql, d.syntax).map(({ text, from, kind }) => ({ text, from, kind: kind === "name" ? (d.keys.has(text.toLowerCase()) ? "key" : "name") : KINDS[kind] }));

/** The tables a statement names, by what it calls them. */
function named(d: Dialect, sql: string, tables: readonly Table[]) {
  const by = new Map<string, Table>();
  const fold = (name: string) => (d.anyCase ? name.toLowerCase() : name);
  const words = tokens(d, sql).filter((t) => t.kind !== "note" && t.text.trim());
  words.forEach((t, i) => {
    if (!/^(from|join|update|into)$/i.test(t.text)) return;
    let [schema, name, next] = [d.home, words[i + 1], i + 2];
    if (words[next]?.text === ".") [schema, name, next] = [d.bare(name.text), words[next + 1], next + 2];
    if (name?.kind !== "name") return;
    const table = tables.find((x) => fold(x.schema) === fold(schema) && fold(x.name) === fold(d.bare(name.text)));
    if (!table) return;
    by.set(fold(table.name), table);
    if (/^as$/i.test(words[next]?.text ?? "")) next++;
    if (words[next]?.kind === "name") by.set(fold(d.bare(words[next].text)), table);
  });
  return by;
}

export type Next = { text: string; /** Beside it: a column's table, or what it is. */ of: string };
/** What the word at `at` could become, best first, and where that word starts. */
export function complete(d: Dialect, sql: string, at: number, tables: readonly Table[]): { from: number; all: readonly Next[] } | null {
  const inside = tokens(d, sql).find((t) => t.from < at && at <= t.from + t.text.length);
  if (inside && (inside.kind === "note" || inside.kind === "value")) return null;
  const [, owner, typed] = /(?:\b([A-Za-z_]\w*)\.)?((?:[A-Za-z_]\w*)?)$/.exec(sql.slice(0, at))!;
  if (!typed && !owner) return null;
  const from = at - typed.length;
  const here = named(d, sql, tables);
  const columns = (t: Table): Next[] => t.columns.map(([name]) => ({ text: d.word(name), of: t.name }));
  const all: Next[] = [];
  const table = (t: Table): Next => ({ text: t.schema === d.home || owner ? d.word(t.name) : `${d.word(t.schema)}.${d.word(t.name)}`, of: t.kind === "view" ? "view" : "table" });
  if (owner) {
    const of = here.get(owner.toLowerCase());
    all.push(...(of ? columns(of) : tables.filter((t) => t.schema === owner.toLowerCase()).map(table)));
  } else {
    const wants = /\b(from|join|into|update|table|truncate)\s+$/i.test(sql.slice(0, from));
    if (!wants) all.push(...[...new Set(here.values())].flatMap(columns));
    all.push(...tables.map(table));
    if (!wants) {
      const loud = typed.length > 1 && typed === typed.toUpperCase();
      all.push(...[...d.keys, ...d.functions].map((k) => ({ text: loud ? k.toUpperCase() : k, of: "" })));
      if (!here.size) all.push(...tables.flatMap(columns));
    }
  }
  const start = typed.toLowerCase();
  const said = new Set<string>();
  const fits = all.filter(({ text }) => {
    const t = text.toLowerCase();
    return t.replace(/^["`]/, "").startsWith(start) && !said.has(t) && said.add(t);
  });
  // The word is whole already.
  if (!fits.length || fits.some((f) => f.text.toLowerCase() === start)) return null;
  return { from, all: fits.slice(0, 8) };
}

/** Where in it the database got lost, when its message names a word that's there once: it doesn't say the place itself. */
export function lostAt(d: Dialect, sql: string, message: string, statement?: number): { from: number; to: number } | null {
  const said = d.lost(message);
  if (!said) return null;
  const own = statement === undefined ? undefined : scriptOf(sql, d.syntax).find((s) => s.from === statement);
  const [start, end] = own ? [own.from, own.from + own.sql.length] : [0, sql.trimEnd().length];
  if (said === "end") return { from: end, to: end };
  const last = said.split(".").at(-1)!.toLowerCase();
  const found = tokens(d, sql).filter((t) => t.from >= start && t.from < end && t.kind !== "note" && d.bare(t.text.replace(/^'|'$/g, "")).toLowerCase() === last);
  return found.length === 1 ? { from: found[0].from, to: found[0].from + found[0].text.length } : null;
}

function apart(a: string, b: string) {
  let row = Array.from({ length: b.length + 1 }, (_, i) => i);
  for (let i = 1; i <= a.length; i++) {
    const next = [i];
    for (let j = 1; j <= b.length; j++) next[j] = Math.min(row[j] + 1, next[j - 1] + 1, row[j - 1] + Number(a[i - 1] !== b[j - 1]));
    row = next;
  }
  return row[b.length];
}
/** A table or a column that was probably meant instead of the one the database doesn't know. */
export function meant(d: Dialect, sql: string, { what }: Refused, at: { from: number; to: number } | null, tables: readonly Table[]): string | null {
  if (!at || (what !== "table" && what !== "column")) return null;
  const wrong = d.bare(sql.slice(at.from, at.to));
  const names = what === "table" ? tables.map((t) => [t.name, calledOf(d, t)] as const) : [...new Set(named(d, sql, tables).values())].flatMap((t) => t.columns.map(([c]) => [c, d.word(c)] as const));
  const [best] = names.map(([name, text]) => ({ text, far: apart(wrong, name.toLowerCase()) })).sort((a, b) => a.far - b.far);
  return best && best.far > 0 && best.far <= Math.min(3, Math.ceil(wrong.length / 3)) ? best.text : null;
}

/**
 * What became of each statement of a script, which is one transaction. One `begin` without a `commit` and none of it
 * is kept, nor what ran before it in the same script; a `rollback` takes back everything since the last commit.
 */
export function fates(d: Dialect, sql: string): ("kept" | "open" | "back")[] {
  const all = statements(sql, d.syntax).map((s) => tokens(d, s).filter((t) => t.kind !== "note" && t.text.trim()).map((t) => t.text.toLowerCase()));
  const said = all.map(() => "kept" as ReturnType<typeof fates>[number]);
  let [since, open] = [0, false];
  all.forEach(([verb, ...rest], i) => {
    if (verb === "begin" || (verb === "start" && rest[0] === "transaction")) open = true;
    const back = verb === "abort" || (verb === "rollback" && !rest.includes("to"));
    if (!back && verb !== "commit" && verb !== "end") return;
    said.fill(back ? "back" : "kept", since, i + 1);
    [since, open] = [i + 1, false];
  });
  return open ? said.fill("open", since) : said;
}

const NAME = /^(?:only\s+)?((?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|[\w$\u0080-\uffff]+)(?:\s*\.\s*(?:"(?:[^"]|"")*"|`(?:[^`]|``)*`|[\w$\u0080-\uffff]+))?)/i;
export type Goes = { /** The table, as it's written. */ of: string; /** What finds the rows, "where …". Empty when it's all of them. */ finds: string; /** SQL that counts them. */ count: string };
/** The rows that one statement deletes. Nothing for a script, or where more than its own table decides. */
export function goes(d: Dialect, sql: string): Goes | null {
  const all = statements(sql, d.syntax);
  if (all.length !== 1) return null;
  const [s] = all;
  let depth = 0;
  /** Its own words, not those in brackets. */
  const words = tokens(d, s).filter((t) => {
    if (t.kind === "value" || !t.text.trim()) return false;
    if (t.text === ")") depth--;
    const own = !depth;
    if (t.text === "(") depth++;
    return own;
  });
  const said = words.map((t) => t.text.toLowerCase());
  const cut = (from: string, ...ends: string[]) => {
    const start = said.indexOf(from);
    const end = said.findIndex((w, i) => i > start && ends.includes(w));
    return start < 0 ? "" : s.slice(words[start].from + from.length, words[end]?.from).trim();
  };
  const empties = said[0] === "truncate";
  if (empties ? said.includes(",") || said.includes("cascade") : said[0] !== "delete" || said[1] !== "from" || said.includes("using")) return null;
  const table = empties ? cut(said[1] === "table" ? "table" : "truncate", "restart", "continue", "restrict") : cut("from", "where", "returning");
  const of = NAME.exec(table)?.[1];
  if (!of) return null;
  const finds = empties ? "" : cut("where", "returning");
  return { of, finds: finds && "where " + finds, count: `select count(*) from ${table}${finds && " where " + finds}` };
}
/** Whether it runs, asked with what's known: how many rows go, what finds them, and what can bring them back. */
export function asks(d: Dialect, sql: string, branch: string, { rows, back }: { /** How many it finds. */ rows?: number | null; /** How long backups can bring it back, as "7 days"; null when nothing can. */ back?: string | null }) {
  const it = goes(d, sql);
  if (!it) {
    const does = changes(d, sql);
    // What it only adds takes nothing away.
    const loses = !does || /\b(deletes|changes|drops|alters)\b/.test(does);
    const after = !loses || back === undefined ? "" : back ? ` For ${back}, backups can bring back what was there.` : " What was there can't be brought back.";
    return { says: `Run it on ${branch}? ${does ? `It ${does}.` : "It can change what's stored there."}${after}` };
  }
  const [n, them] = rows === 1 ? ["1 row", "it"] : [`${rows?.toLocaleString("en-US")} rows`, "them"];
  const title = !rows ? (it.finds ? `Delete the rows of ${it.of} this finds?` : `Delete every row of ${it.of}?`) : `Delete ${it.finds || rows === 1 ? "" : "all "}${n} of ${it.of}?`;
  const after = rows === 0 ? "There are none right now." : back === undefined ? "" : back ? `Backups can bring ${them} back for ${back}.` : `${rows === 1 ? "It" : "They"} can't be brought back.`;
  return { says: `${title} ${after}`.trim(), finds: it.finds.replace(/\s+/g, " ") };
}

const lists = new Intl.ListFormat("en-US");
/** What it changes, as a question says it: "deletes every row of orders and drops the table coupons". Empty where nothing says. */
export function changes(d: Dialect, sql: string): string {
  const said = statements(sql, d.syntax).flatMap((s) => {
    if (d.onlyReads(s)) return [];
    const words = tokens(d, s).filter((t) => t.kind !== "note" && t.kind !== "value" && t.text.trim());
    const at = words.findIndex((t) => /^(insert|update|delete|merge|truncate|drop|create|alter)$/i.test(t.text));
    if (at < 0) return [];
    const verb = words[at].text.toLowerCase();
    const rest = words.slice(at + 1);
    const every = !words.some((t) => /^where$/i.test(t.text));
    /** The first name after its verb, with its schema. */
    const name = (() => {
      const i = rest.findIndex((t) => t.kind === "name");
      if (i < 0) return "";
      return rest[i + 1]?.text === "." && rest[i + 2] ? `${rest[i].text}.${rest[i + 2].text}` : rest[i].text;
    })();
    if (verb === "insert") return [`adds rows to ${name}`];
    if (verb === "update") return [`changes ${every ? "every row" : "rows"} of ${name}`];
    if (verb === "delete") return [`deletes ${every ? "every row" : "rows"} of ${name}`];
    if (verb === "merge") return [`changes rows of ${name}`];
    if (verb === "truncate") return [`deletes every row of ${name}`];
    const thing = rest.find((t) => !/^(or|replace|unique|materialized|recursive|temp|temporary|if|not|exists|unlogged)$/i.test(t.text))?.text.toLowerCase();
    return [`${{ drop: "drops", create: "creates", alter: "alters" }[verb]}${thing && thing !== name ? ` the ${thing}` : ""}${name ? " " + name : ""}`];
  });
  return lists.format(new Set(said));
}
