import type { Browse, BrowseFilter, BrowseOp, QueryAsk, SavedQuery, ServiceTemplate, TemplateField, TemplateTable } from "@/lib/apps-api";
import { kindOf, OPS, takesValue } from "@/lib/apps-browse";
import { candidates, context, MYSQL_KEYWORDS, needs, POSTGRES_KEYWORDS, type Dialect } from "@/lib/data-complete";
import type { GridSort } from "../grid";
import type { Offer } from "../nosql/editor";
import type { Token } from "../nosql/cql-words";

/** What a database made from a template holds, and what reads it. No React. */

export type Kind = ServiceTemplate;
/** Where a read runs: in the template's own database, or in a roll Postgres the service links. */
export type Source = `pg:${string}` | undefined;

type Words = { all: string; one: string; row: string; rows: string; columns: string };
export const WORDS: Record<Kind, Words> = {
  mysql: { all: "Tables", one: "table", row: "row", rows: "rows", columns: "Columns" },
  mongodb: { all: "Collections", one: "collection", row: "document", rows: "documents", columns: "Fields" },
  rabbitmq: { all: "Queues", one: "queue", row: "message", rows: "messages", columns: "" },
};

/** A table as the address has it. */
export const keyOf = (t: Pick<TemplateTable, "database" | "name">) => `${t.database}/${t.name}`;
/** As people call it: with its database in front only where there's more than one. */
export const calledIn = (all: readonly TemplateTable[]) => {
  const several = all.some((t) => t.database !== all[0].database);
  return (t: Pick<TemplateTable, "database" | "name">) => (several ? `${t.database}.${t.name}` : t.name);
};

/** MongoDB's own way of writing an id, a moment or a long number in JSON, as the plain thing it is. */
function plain(v: unknown): unknown {
  if (v === null || typeof v !== "object") return v;
  if (Array.isArray(v)) return v.map(plain);
  const all = Object.entries(v);
  const [key, said] = all[0] ?? [];
  if (all.length === 1 && typeof said === "string" && /^\$(oid|date|uuid|numberDecimal|numberLong|numberInt|numberDouble)$/.test(key)) return said;
  if (all.length === 1 && key === "$date") return new Date(Number((said as { $numberLong?: string }).$numberLong ?? said)).toISOString();
  return Object.fromEntries(all.map(([k, x]) => [k, plain(x)]));
}
/** A value as a cell shows it, and as a filter would look for it. */
export function shownOf(v: unknown): string | null {
  const p = plain(v);
  if (p === null || p === undefined) return null;
  return typeof p === "object" ? JSON.stringify(p) : String(p);
}
export const shownRows = (rows: readonly unknown[][]) => rows.map((r) => r.map(shownOf));

/** JSON on lines of its own; nothing for anything else. */
export function laidOut(value: string): string | null {
  if (!/^\s*[[{]/.test(value)) return null;
  try {
    return JSON.stringify(JSON.parse(value), null, 2);
  } catch {
    return null;
  }
}

/** MySQL has no yes or no of its own: a `tinyint(1)` is one, and is shown as one. MongoDB's words for a whole object and a long number are its own too. */
export const typeOf = (f: TemplateField | undefined) => (f ? (/^tinyint\(1\)/.test(f.type) ? "bool" : f.type.replace(/^(object|array)$/, "json").replace(/^(long|mediumint)\b/, "bigint")) : "");
export const cellOf = (f: TemplateField | undefined, v: string | null) => (v !== null && f && /^tinyint\(1\)/.test(f.type) ? (v === "0" ? "false" : "true") : v);

/** Rows a table can have and still be sorted by something that isn't its key without anybody asking. */
const QUICK = 200_000;
/** How a table is read until somebody says: newest first, where something says what's new. */
export function usualSort(template: Kind, fields: readonly TemplateField[], rows: number | null): GridSort | null {
  const key = fields.find((f) => f.primary_key);
  // The server refuses what it doesn't find, and an empty collection has no fields. A view can be without this one.
  if (template === "mongodb") return fields.some((f) => f.name === "_id") ? { column: "_id", desc: true } : null;
  if (key && /^(\w*int|date|timestamp)\b/.test(key.type)) return { column: key.name, desc: true };
  const times = fields.filter((f) => /^(datetime|timestamp)/.test(f.type));
  const made = times.find((f) => /creat|insert|placed|made/i.test(f.name)) ?? times[0];
  if (made && rows !== null && rows <= QUICK) return { column: made.name, desc: true };
  return key ? { column: key.name, desc: false } : null;
}
export const browseOf = (t: TemplateTable, sort: readonly GridSort[], filters: readonly BrowseFilter[], offset: number): Browse => ({ table: t.name, database: t.database, sort: [...sort], filters: [...filters], offset });

/** What a filter says, in the words the page has for it. */
export const opName = (op: BrowseOp) => ({ eq: "is", ne: "isn't", lt: "is less than", gt: "is more than", is_null: "is null", not_null: "isn't null", is_true: "is yes", is_false: "is no", has_key: "has the key" })[op as string] ?? OPS.find((o) => o.op === op)!.label;
export const sayFilter = (f: BrowseFilter) => ({ column: f.column, op: opName(f.op), value: takesValue(f.op) ? f.value || "nothing" : "" });

/** A moment as a filter takes it: its own digits, without a zone. */
const moment = (v: string) => /^\d{4}-\d\d-\d\d(?:[ T]\d\d:\d\d(?::\d\d(?:\.\d{1,6})?)?)?/.exec(v)?.[0].replace(" ", "T");
/** What a cell can be asked for: rows like it, or rows after it. A whole object can't be. */
export function likeIt(f: TemplateField | undefined, template: Kind, value: string | null): readonly { name: string; filter: BrowseFilter }[] {
  if (!f) return [];
  const ask = (name: string, op: BrowseOp, v?: string) => ({ name, filter: { column: f.name, op, ...(v !== undefined && { value: v }) } });
  if (value === null) return [ask("Only {rows} without one", "is_null"), ask("Only {rows} with one", "not_null")];
  switch (kindOf(f, template)) {
    case "bool":
      return [ask("Only {rows} with this", /^(1|true)$/.test(value) ? "is_true" : "is_false")];
    case "date":
    case "timestamp": {
      const at = moment(value);
      return at ? [ask("Only {rows} after this", "after", at), ask("Only {rows} before this", "before", at)] : [];
    }
    case "json":
      return [];
    default:
      return /^array\b/.test(f.type) || value.length > 1000 ? [] : [ask("Only {rows} with this", "eq", value), ask("{Rows} without this", "ne", value)];
  }
}
export const inWords = (says: string, { rows }: Words) => says.replace("{rows}", rows).replace("{Rows}", rows[0].toUpperCase() + rows.slice(1));

/** The table's rows as somebody would type it, to go on from. */
export function written(template: Kind, t: TemplateTable, several: boolean, sort: readonly GridSort[], filters: readonly BrowseFilter[]): string {
  if (template === "mongodb") {
    const only = Object.fromEntries(filters.filter((f) => f.op === "eq").map((f) => [f.column, f.value ?? ""]));
    const by = sort.map((s) => [s.column, s.desc ? -1 : 1] as const);
    // An object's names have no order on their way to the server, so several are a list, each on a line of its own.
    const asked = { ...(several && { database: t.database }), find: t.name, filter: only, ...(by.length && { sort: by.length > 1 ? by : Object.fromEntries(by) }), limit: 100 };
    return JSON.stringify(asked, null, 2).replace(/\[\s+("(?:\\.|[^"\\])*"),\s+(-?1)\s+\]/g, "[$1, $2]");
  }
  const name = (n: string) => (/^[A-Za-z_]\w*$/.test(n) && !KEYS.mysql.has(n.toUpperCase()) ? n : "`" + n.replaceAll("`", "``") + "`");
  const text = (v = "") => (/^-?\d+(\.\d+)?$/.test(v) ? v : `'${v.replaceAll("\\", "\\\\").replaceAll("'", "''")}'`);
  const says = (f: BrowseFilter) => {
    const c = name(f.column);
    if (f.op === "contains") return `${c} LIKE ${text(`%${f.value ?? ""}%`)}`;
    if (f.op === "has_key") return `JSON_CONTAINS_PATH(${c}, 'one', ${text(`$."${f.value ?? ""}"`)})`;
    const to = { eq: "=", ne: "<>", lt: "<", gt: ">", before: "<", after: ">" }[f.op as string];
    return to ? `${c} ${to} ${text(f.value?.replace("T", " "))}` : `${c} ${{ is_null: "IS NULL", not_null: "IS NOT NULL", is_true: "= 1", is_false: "= 0" }[f.op as string]}`;
  };
  return [`SELECT * FROM ${several ? name(t.database) + "." : ""}${name(t.name)}`, ...(filters.length ? ["WHERE " + filters.map(says).join("\n  AND ")] : []), ...(sort.length ? ["ORDER BY " + sort.map((s) => name(s.column) + (s.desc ? " DESC" : "")).join(", ")] : []), "LIMIT 100;"].join("\n");
}

const KEYS = { mysql: new Set<string>(MYSQL_KEYWORDS), postgres: new Set<string>(POSTGRES_KEYWORDS) };
const PIECES: Record<"sql" | "json", readonly (readonly [Token["kind"], RegExp])[]> = {
  sql: [
    ["note", /--[^\n]*|#[^\n]*|\/\*[\s\S]*?(?:\*\/|$)/y],
    ["value", /'(?:[^'\\]|''|\\[\s\S])*'?|\b\d+(?:\.\d+)?\b/y],
    ["name", /`(?:[^`]|``)*`?|"(?:[^"]|"")*"?|[A-Za-z_]\w*/y],
    ["plain", /\s+|[\s\S]/y],
  ],
  json: [
    ["key", /"\$(?:\\.|[^"\\\n])*"?|"(?:find|aggregate|pipeline|filter|sort|limit|skip|projection|database)"(?=\s*:)/y],
    ["name", /"(?:\\.|[^"\\\n])*"(?=\s*:)/y],
    ["value", /"(?:\\.|[^"\\\n])*"?|-?\b\d+(?:\.\d+)?\b|\b(?:true|false|null)\b/y],
    ["plain", /\s+|[\s\S]/y],
  ],
};
/** All of a query in pieces, by what they are. */
export function wordsOf(dialect: Dialect, text: string): Token[] {
  const pieces = PIECES[dialect === "mongodb" ? "json" : "sql"];
  const out: Token[] = [];
  for (let at = 0; at < text.length; )
    for (const [kind, is] of pieces) {
      is.lastIndex = at;
      const word = is.exec(text)?.[0];
      // Only MySQL has notes that begin with a #.
      if (!word || (kind === "note" && word[0] === "#" && dialect !== "mysql")) continue;
      out.push({ text: word, from: at, kind: kind === "name" && dialect !== "mongodb" && KEYS[dialect].has(word.toUpperCase()) ? "key" : kind });
      at += word.length;
      break;
    }
  return out;
}

/** What could come next, and the tables whose columns that takes. */
export function nextOf(dialect: Dialect, text: string, at: number, asked: boolean, tables: readonly TemplateTable[], columns: (t: TemplateTable) => readonly string[] | undefined): { offer: Offer | null; needs: readonly TemplateTable[] } {
  const ctx = context(dialect, text, at);
  if (!ctx) return { offer: null, needs: [] };
  const of = needs(ctx, tables);
  if (!asked && !ctx.eager && !ctx.prefix) return { offer: null, needs: of };
  const items = candidates(dialect, ctx, tables, columns, 8).map((c) => ({
    name: c.label,
    kind: c.kind,
    note: c.kind === "keyword" ? "" : c.kind,
    take: () => ({ text: text.slice(0, ctx.from) + c.insert + text.slice(at), at: ctx.from + c.insert.length }),
  }));
  return { offer: items.length ? { from: ctx.from, items } : null, needs: of };
}

/** Run by its id while its text is the saved one, so that's what's written down of it. */
export const askFor = (text: string, saved: SavedQuery | undefined, source: Source): QueryAsk => ({ ...(saved?.query === text ? { saved: saved.id } : { query: text }), ...(source && { source }) });
/** To begin with, where nothing is saved and nothing ran. */
export const beginWith = (dialect: Dialect, t: TemplateTable, several: boolean) => (dialect === "mongodb" ? `{"find": ${JSON.stringify(t.name)}, "sort": {"_id": -1}, "limit": 100}` : dialect === "mysql" ? written("mysql", t, several, [], []).replaceAll("\n", " ") : `select * from ${t.database === "public" ? "" : t.database + "."}${t.name} limit 100;`);

export const AGES: readonly (readonly [number, string])[] = [
  [0, "Always read again"],
  [60, "Up to a minute old"],
  [300, "Up to 5 minutes old"],
  [3600, "Up to an hour old"],
  [86_400, "Up to a day old"],
];
/** The columns by name, for a sentence. */
export const inARow = (names: readonly string[]) => new Intl.ListFormat("en-GB").format(names.length > 9 ? [...names.slice(0, 8), `${names.length - 8} more`] : names);
/** It takes every column there is, so one that's added later is in it too. */
export function takesAll(dialect: Dialect, query: string) {
  if (dialect !== "mongodb") return /(\bselect\s+(all\s+|distinct\s+)?|,\s*|\.\s*)\*/i.test(query) || /^\s*table\b/i.test(query);
  try {
    const q = JSON.parse(query) as { projection?: Record<string, unknown> };
    return !Object.values(q.projection ?? {}).some((v) => v === 1 || v === true);
  } catch {
    return true;
  }
}
/** The word it starts with, where that one changes what's stored. Everything here only reads: the server refuses the others too. */
export function changes(dialect: Dialect, query: string) {
  if (dialect === "mongodb") return /^\s*\{\s*"(insert|update|delete|drop|create|findAndModify)"\s*:/.exec(query)?.[1] ?? /"(\$out|\$merge)"\s*:/.exec(query)?.[1];
  const word = /^(?:\s|--[^\n]*(?:\n|$)|#[^\n]*(?:\n|$)|\/\*[\s\S]*?\*\/)*([a-z]+)/i.exec(query)?.[1].toUpperCase();
  return word && ["INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE", "TRUNCATE", "DROP", "ALTER", "CREATE", "RENAME", "GRANT", "REVOKE", "CALL", "LOAD", "SET", "LOCK"].includes(word) ? word : undefined;
}
export const DAYS: readonly (readonly [number, string])[] = [
  [1, "1 day"],
  [7, "7 days"],
  [30, "30 days"],
  [90, "90 days"],
];
