import type { NosqlSchema } from "@/lib/nosql-api";
import { KEYWORDS, referencedTables, shellCommand, splitStatements, stripComments, TYPES } from "@/lib/nosql-cql";

/** What an editor needs to know of CQL: its words, what it changes, and where the database got lost. No React. */
const keys = new Set([...KEYWORDS, ...TYPES].map((k) => k.toLowerCase()));

export type Token = { text: string; from: number; kind: "key" | "value" | "note" | "name" | "plain" };
const PIECES: readonly (readonly [Token["kind"], RegExp])[] = [
  ["note", /--[^\n]*|\/\/[^\n]*|\/\*[\s\S]*?(?:\*\/|$)/y],
  ["value", /\$\$[\s\S]*?(?:\$\$|$)|'(?:[^']|'')*'?|\b\d+(?:\.\d+)?(?![\w-])/y],
  ["name", /"(?:[^"]|"")*"?|[A-Za-z_]\w*/y],
  ["plain", /\s+|[\s\S]/y],
];
export function tokens(cql: string): Token[] {
  const out: Token[] = [];
  for (let at = 0; at < cql.length; ) {
    for (const [kind, is] of PIECES) {
      is.lastIndex = at;
      const text = is.exec(cql)?.[0];
      if (!text) continue;
      out.push({ text, from: at, kind: kind === "name" && keys.has(text.toLowerCase()) ? "key" : kind });
      at += text.length;
      break;
    }
  }
  return out;
}

const head = (statement: string) => stripComments(statement).trim();
/** Nothing in it can change what's stored. What it doesn't know counts as a change. */
export const onlyReads = (cql: string) => splitStatements(cql).every((s) => /^(select|describe|desc|use|list)\b/i.test(head(s)) || shellCommand(s) !== null);

const lists = new Intl.ListFormat("en-US");
const NAME = String.raw`((?:"[^"]+"|\w+)(?:\s*\.\s*(?:"[^"]+"|\w+))?)`;
const THING = String.raw`(table|columnfamily|keyspace|materialized\s+view|(?:custom\s+)?index|type|function|aggregate|role|user|trigger|service\s+level)`;
const is = (pattern: string) => new RegExp(`^${pattern}`, "i");
const low = (thing: string) => thing.toLowerCase().replace(/\s+/g, " ");
/** What one statement does, and whether what it takes away was somebody's. The first that fits is it. */
const DOES: readonly (readonly [RegExp, (...parts: string[]) => string, harm?: true])[] = [
  [is(String.raw`insert\s+into\s+${NAME}`), (name) => `write to ${name}`],
  [is(String.raw`update\s+${NAME}`), (name) => `write to ${name}`],
  [is(String.raw`delete\b[\s\S]*?\bfrom\s+${NAME}`), (name) => `delete from ${name}`],
  [is(String.raw`truncate\s+(?:table\s+)?${NAME}`), (name) => `delete every row of ${name}`, true],
  [is(String.raw`drop\s+${THING}\s+(?:if\s+exists\s+)?${NAME}`), (thing, name) => `drop the ${low(thing)} ${name}${low(thing) === "keyspace" ? " with every table in it" : ""}`, true],
  [is(String.raw`(?:drop|truncate)\b`), () => "drop something", true],
  [is(String.raw`alter\s+(?:table|columnfamily)\s+(?:if\s+exists\s+)?${NAME}\s+drop\s+(?:if\s+exists\s+)?\(?([^;)]+)`), (name, columns) => `drop ${columns.trim()} from every row of ${name}`, true],
  [is(String.raw`alter\s+${THING}\s+(?:if\s+exists\s+)?${NAME}`), (thing, name) => `change the ${low(thing)} ${name}`],
  [is(String.raw`create\s+(?:custom\s+)?index\b[\s\S]*?\bon\s+${NAME}`), (name) => `make an index on ${name}`],
  [is(String.raw`create\s+(?:or\s+replace\s+)?${THING}\s+(?:if\s+not\s+exists\s+)?${NAME}`), (thing, name) => `make the ${low(thing)} ${name}`],
  [is(String.raw`(?:grant|revoke)\b`), () => "change who may do what"],
];
/** A statement with nothing of what's in its texts and notes, so no word in those is taken for one of its own. */
export const bare = (statement: string) => tokens(statement).map((t) => (t.kind === "note" ? " " : t.kind === "value" ? "?" : t.text)).join("").trim();
const inside = (statement: string) => (/^begin\b/i.test(statement) ? statement.replace(/^begin\s+(?:\w+\s+)?batch\b(?:\s+using\s+timestamp\s+\S+)?|\bapply\s+batch\b/gi, "").split(/;|(?=\b(?:insert\s+into|update|delete)\b)/i).map((s) => s.trim()).filter(Boolean) : [statement]);

/** What it does to what's stored, as a sentence goes on: "drops the table shop.carts". `lost` is what a question asks about: only what takes something away for all, "drop the table shop.carts". `yes` is the button that says so. */
export function does(cql: string): { all: string; lost: string; yes: string } {
  const found = splitStatements(cql)
    .filter((s) => !onlyReads(s))
    .flatMap((s) => inside(bare(s)))
    .map((s) => {
      for (const [fits, say, harm] of DOES) {
        const parts = fits.exec(s);
        if (parts) return { says: say(...parts.slice(1)), harm };
      }
      return { says: "may change something", harm: undefined };
    });
  const third = (says: string) => (says.startsWith("may ") ? says : says.replace(/^\w+/, "$&s"));
  const lost = new Set(found.filter((f) => f.harm).map((f) => f.says));
  return { all: lists.format(new Set(found.map((f) => third(f.says)))), lost: lists.format(lost), yes: lost.size > 1 ? "Run them" : [...lost][0]?.startsWith("delete") ? "Delete them" : "Drop it" };
}

/** Where in a statement the database got lost: it says a line and a column, or names a word that's there once. */
export function lostAt(statement: string, message: string): { from: number; to: number } | null {
  const all = tokens(statement).filter((t) => t.kind !== "note" && t.text.trim());
  const [, line, column] = /\bline (\d+):(\d+)/.exec(message) ?? [];
  if (line) {
    const at = statement.split("\n").slice(0, Number(line) - 1).reduce((n, l) => n + l.length + 1, 0) + Number(column);
    const t = all.find((t) => t.from <= at && at < t.from + t.text.length);
    return t ? { from: t.from, to: t.from + t.text.length } : { from: statement.trimEnd().length, to: statement.trimEnd().length };
  }
  const name = /(?:unconfigured table|undefined column name|unknown identifier|unknown type)\s+"?([\w.]+)"?/i.exec(message)?.[1].split(".").at(-1);
  const found = name ? all.filter((t) => t.text.replace(/"/g, "").toLowerCase() === name.toLowerCase()) : [];
  return found.length === 1 ? { from: found[0].from, to: found[0].from + found[0].text.length } : null;
}

/** What a database said without its own "line 1:0": that counts from the statement's first line, and the page says the editor's. */
export const withoutPlace = (message: string) => message.replace(/\bline \d+:\d+:?\s*/g, "").trim();

type Columns = readonly { name: string; type: string }[];
type Rows = readonly (readonly (string | null)[])[];
const isNumber = (type: string) => /^(tinyint|smallint|int|bigint|varint|counter|decimal|double|float)$/.test(type);
const runs = (v: string) => /^[=+\-@\t\r]/.test(v);
/** Some of its text would be run as a formula by a spreadsheet, so in the file it isn't quite what's stored. */
export const marked = (columns: Columns, rows: Rows) => rows.some((r) => r.some((v, i) => v !== null && !isNumber(columns[i].type) && runs(v)));
/** Rows as a file for a spreadsheet: text that one would run as a formula gets a "'" before it, a number doesn't. */
export function csvOf(columns: Columns, rows: Rows): string {
  const field = (v: string | null, number = false) => {
    const safe = v === null ? "" : !number && runs(v) ? `'${v}` : v;
    return /[",\r\n]/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe;
  };
  const numbers = columns.map((c) => isNumber(c.type));
  // The mark at the start is how Excel knows it's UTF-8.
  return "\uFEFF" + [columns.map((c) => field(c.name)), ...rows.map((r) => r.map((v, i) => field(v, numbers[i])))].map((r) => r.join(",") + "\r\n").join("");
}

/** The keyspaces with the table a statement names without saying where it is. */
export function spacesFor(statement: string, message: string, schema: NosqlSchema | undefined): string[] {
  if (!schema || !/no keyspace has been specified|unconfigured table/i.test(message)) return [];
  const [named] = referencedTables(statement, " ").filter((t) => t.ks === " ");
  return named ? schema.keyspaces.filter((k) => [...k.tables, ...k.views].some((t) => t.name === named.table)).map((k) => k.name) : [];
}
