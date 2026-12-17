/**
 * Completion in the Data tab's query box (Supabase's SQL editor; docs/apps/README.md, "Data tab"):
 * what's being typed at the caret (`context`), then what to offer there (`candidates`). Pure: the
 * box reads a table's columns once per tab (`…/template/tables/{table}/columns`) and hands them in.
 * A linked roll Postgres' SQL (`postgres`) reads as MySQL's but for its quoting (`"name"`, no `#`
 * comment, no backslash escape), and names a table outside `public` as `schema.table`.
 */
import type { TemplateTable } from "./apps-api";

export type Dialect = "mysql" | "mongodb" | "postgres";
type Sql = Exclude<Dialect, "mongodb">;

/** A table as the text names it: `t`, `` `db`.`t` ``, `"schema"."t"`, or a MongoDB query's collection. */
export interface TableRef {
  database?: string;
  name: string;
}

/** What the caret is in, and what fits there. */
export interface Context {
  /** What's typed of the name so far; accepting replaces the text from `from` to the caret. */
  prefix: string;
  from: number;
  /** Opens as soon as it's typed into, before a letter: after `t.`, or an opening quote. */
  eager: boolean;
  /** How a name goes in: bare (quoted when it must be), inside backquotes (MySQL) or double quotes (Postgres), or inside a JSON string. */
  quote: "sql" | "backtick" | "dquote" | "json";
  /** Tables (collections) offered: every one, one database's (after `db.`), or none. */
  tables: boolean | { database: string };
  /** The tables whose columns (fields) are offered. */
  columnsOf: TableRef[];
  /** Words offered beside the names, and what they are. */
  words: readonly string[];
  wordKind: "keyword" | "operator";
}

export interface Candidate {
  label: string;
  /** What it is, shown muted beside it: table, view, collection, column, field, keyword, operator. */
  kind: string;
  /** The text that replaces the prefix. */
  insert: string;
}

export const MYSQL_KEYWORDS = [
  "SELECT", "FROM", "WHERE", "AND", "OR", "NOT", "IN", "IS", "NULL", "LIKE", "BETWEEN", "EXISTS", "AS", "DISTINCT",
  "JOIN", "INNER", "LEFT", "RIGHT", "CROSS", "OUTER", "ON", "USING", "GROUP", "BY", "HAVING", "ORDER", "ASC", "DESC",
  "LIMIT", "OFFSET", "UNION", "ALL", "WITH", "RECURSIVE", "CASE", "WHEN", "THEN", "ELSE", "END", "SHOW", "TABLES",
  "COLUMNS", "DATABASES", "INDEX", "DESCRIBE", "EXPLAIN", "ANALYZE", "TABLE", "VALUES", "OVER", "PARTITION", "WINDOW",
  "COUNT", "SUM", "AVG", "MIN", "MAX", "COALESCE", "IFNULL", "CAST", "CONVERT", "CONCAT", "LENGTH", "LOWER", "UPPER",
  "SUBSTRING", "TRIM", "NOW", "DATE", "DATE_FORMAT", "TIMESTAMPDIFF", "INTERVAL", "JSON_EXTRACT", "TRUE", "FALSE",
] as const;

/** Postgres' words the box offers: MySQL's that Postgres shares, and its own. */
export const POSTGRES_KEYWORDS = [
  ...MYSQL_KEYWORDS.filter((w) => !["SHOW", "TABLES", "COLUMNS", "DATABASES", "INDEX", "DESCRIBE", "IFNULL", "CONVERT", "DATE_FORMAT", "TIMESTAMPDIFF", "JSON_EXTRACT"].includes(w)),
  "ILIKE", "SIMILAR", "FETCH", "FIRST", "NEXT", "ROWS", "ONLY", "NULLS", "LAST", "LATERAL", "FILTER", "EXTRACT",
  "DATE_TRUNC", "STRING_AGG", "ARRAY_AGG", "JSONB_AGG", "CURRENT_DATE", "CURRENT_TIMESTAMP",
] as const;

/** MongoDB's query operators, then a pipeline's stages and accumulators (never `$out` or `$merge`: the tab reads). */
export const MONGO_OPERATORS = [
  "$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$nin", "$and", "$or", "$nor", "$not", "$exists", "$type",
  "$regex", "$options", "$expr", "$elemMatch", "$size", "$all", "$mod", "$text", "$search",
  "$match", "$project", "$group", "$sort", "$limit", "$skip", "$unwind", "$lookup", "$count", "$addFields", "$set",
  "$unset", "$facet", "$bucket", "$sortByCount", "$replaceRoot", "$sample",
  "$sum", "$avg", "$min", "$max", "$first", "$last", "$push", "$addToSet",
] as const;

/** What a MongoDB query object takes at its top level (the route's `find` and `aggregate` shapes). */
const MONGO_KEYS = ["find", "filter", "projection", "sort", "skip", "limit", "aggregate", "pipeline", "database"] as const;

/** The words after which a table's name comes. */
const TABLE_WORDS = new Set(["FROM", "JOIN", "TABLE", "DESCRIBE", "DESC", "EXPLAIN", "INTO", "UPDATE"]);
const KEYWORDS: Record<Sql, ReadonlySet<string>> = { mysql: new Set(MYSQL_KEYWORDS), postgres: new Set(POSTGRES_KEYWORDS) };
const WORD = /[\p{L}\p{N}_$]/u;

interface Tok {
  kind: "word" | "quoted" | "punct";
  text: string;
  start: number;
  end: number;
  /** A word that's one of the dialect's keywords: never a name. */
  keyword?: boolean;
}

/**
 * SQL's text as tokens (words, quoted names, punctuation), strings and comments left out, and what
 * the caret is inside: a string or comment (nothing is offered), a quoted name (its start), or
 * neither. MySQL quotes a name in backquotes, takes `"` for a string, `\` escapes in one and `#`
 * starts a comment; Postgres quotes a name in `"` and has none of the rest.
 */
function sqlTokens(dialect: Sql, text: string, caret: number): { toks: Tok[]; inside: "dead" | number | null } {
  const ident = dialect === "mysql" ? "`" : '"';
  const toks: Tok[] = [];
  let inside: "dead" | number | null = null;
  let i = 0;
  while (i < text.length) {
    const c = text[i];
    const start = i;
    if (c === "'" || c === ident || (dialect === "mysql" && c === '"')) {
      i++;
      let name = "";
      while (i < text.length) {
        if (dialect === "mysql" && c !== ident && text[i] === "\\") i += 2;
        else if (text[i] === c && text[i + 1] === c) {
          name += c;
          i += 2;
        } else if (text[i] === c) break;
        else name += text[i++];
      }
      const closed = i < text.length;
      if (closed) i++;
      if (start < caret && (closed ? caret < i : caret <= text.length)) inside = c === ident ? start : "dead";
      if (c === ident) toks.push({ kind: "quoted", text: name, start, end: i });
    } else if ((dialect === "mysql" && c === "#") || (c === "-" && text[i + 1] === "-" && (dialect === "postgres" || i + 2 >= text.length || /\s/.test(text[i + 2])))) {
      while (i < text.length && text[i] !== "\n") i++;
      if (start < caret && caret <= i) inside = "dead";
    } else if (c === "/" && text[i + 1] === "*") {
      const close = text.indexOf("*/", i + 2);
      i = close < 0 ? text.length : close + 2;
      if (start < caret && (close < 0 ? caret <= i : caret < i)) inside = "dead";
    } else if (WORD.test(c)) {
      while (i < text.length && WORD.test(text[i])) i++;
      const word = text.slice(start, i);
      toks.push({ kind: "word", text: word, start, end: i, keyword: KEYWORDS[dialect].has(word.toUpperCase()) });
    } else {
      i++;
      if (!/\s/.test(c)) toks.push({ kind: "punct", text: c, start, end: i });
    }
  }
  return { toks, inside };
}

const isName = (t: Tok | undefined) => !!t && (t.kind === "quoted" || (t.kind === "word" && !t.keyword));

/** The tables a statement names after `FROM` or `JOIN` (`[db.]t [AS] alias`), keyed by what refers to each. */
function sqlTables(toks: Tok[]): Map<string, TableRef> {
  const named = new Map<string, TableRef>();
  for (let i = 0; i < toks.length; i++) {
    const w = toks[i].kind === "word" ? toks[i].text.toUpperCase() : "";
    if (w !== "FROM" && w !== "JOIN") continue;
    let j = i + 1;
    // A list after FROM: `FROM a, b x`.
    for (;;) {
      if (!isName(toks[j])) break;
      let ref: TableRef = { name: toks[j].text };
      if (toks[j + 1]?.text === "." && isName(toks[j + 2])) {
        ref = { database: toks[j].text, name: toks[j + 2].text };
        j += 2;
      }
      j++;
      named.set(ref.name.toLowerCase(), ref);
      if (toks[j]?.kind === "word" && toks[j].text.toUpperCase() === "AS") j++;
      if (isName(toks[j])) named.set(toks[j++].text.toLowerCase(), ref);
      if (w === "FROM" && toks[j]?.text === ",") j++;
      else break;
    }
  }
  return named;
}

function sqlContext(dialect: Sql, text: string, caret: number): Context | null {
  const { toks, inside } = sqlTokens(dialect, text, caret);
  if (inside === "dead") return null;
  let from = caret;
  let quote: Context["quote"] = "sql";
  if (typeof inside === "number") {
    from = inside + 1;
    quote = dialect === "mysql" ? "backtick" : "dquote";
  } else while (from > 0 && WORD.test(text[from - 1])) from--;
  const prefix = text.slice(from, caret);
  const head = quote === "backtick" ? from - 1 : from;
  const before = toks.filter((t) => t.end <= head);
  const last = before.at(-1);
  const base = { prefix, from, quote, words: [] as readonly string[], wordKind: "keyword" as const };
  if (last?.text === "." && last.end === head) {
    // `x.`: a table's (or an alias's) columns, or a database's tables.
    const q = before.at(-2);
    if (!isName(q)) return null;
    const named = sqlTables(toks);
    const ref = named.get(q!.text.toLowerCase());
    if (ref) return { ...base, eager: true, tables: false, columnsOf: [ref] };
    return { ...base, eager: true, tables: { database: q!.text }, columnsOf: [{ name: q!.text }] };
  }
  if (last?.kind === "word" && TABLE_WORDS.has(last.text.toUpperCase())) return { ...base, eager: false, tables: true, columnsOf: [] };
  return { ...base, eager: false, tables: true, columnsOf: [...new Set(sqlTables(toks).values())], words: dialect === "mysql" ? MYSQL_KEYWORDS : POSTGRES_KEYWORDS };
}

/**
 * Where the caret is in a MongoDB query's JSON: inside a string that's a key (its depth) or a value
 * (the key it's for), or neither. A query is short, so it's read from the start each time.
 */
function mongoContext(text: string, caret: number): Context | null {
  // Each open object: the key it's on (for its value) and whether a key comes next.
  const stack: { obj: boolean; key: string; wantsKey: boolean }[] = [];
  let i = 0;
  while (i < caret) {
    const c = text[i];
    if (c === '"') {
      const start = i++;
      let s = "";
      while (i < text.length && text[i] !== '"') {
        if (text[i] === "\\") i++;
        s += text[i++] ?? "";
      }
      const top = stack.at(-1);
      const isKey = !!top?.obj && top.wantsKey;
      if (caret <= i) {
        // The caret is in this string.
        const from = start + 1;
        const prefix = text.slice(from, caret);
        if (prefix.includes("\\")) return null;
        const base = { prefix, from, eager: true, quote: "json" as const, tables: false as const, columnsOf: [] as TableRef[], words: [] as readonly string[], wordKind: "keyword" as const };
        const ref = mongoCollection(text);
        if (isKey) {
          if (stack.length === 1) return { ...base, words: MONGO_KEYS };
          const ops = { words: MONGO_OPERATORS, wordKind: "operator" as const };
          // A field, or an operator once a `$` is typed (either, before anything is).
          if (prefix.startsWith("$")) return { ...base, ...ops };
          return { ...base, columnsOf: ref ? [ref] : [], ...(prefix === "" ? ops : {}) };
        }
        const key = top?.key;
        if ((stack.length === 1 && (key === "find" || key === "aggregate")) || (stack.length > 1 && key === "from")) {
          const db = text.match(/"database"\s*:\s*"([^"\\]*)"/)?.[1];
          return { ...base, tables: db ? { database: db } : true };
        }
        return null;
      }
      i++;
      if (isKey && top) {
        top.key = s;
        top.wantsKey = false;
      }
      continue;
    }
    if (c === "{") stack.push({ obj: true, key: "", wantsKey: true });
    else if (c === "[") stack.push({ obj: false, key: "", wantsKey: false });
    else if (c === "}" || c === "]") stack.pop();
    else if (c === ",") {
      const top = stack.at(-1);
      if (top?.obj) top.wantsKey = true;
    }
    i++;
  }
  return null;
}

/** The collection a MongoDB query reads (`find` or `aggregate`), in its `database` when it names one. */
function mongoCollection(text: string): TableRef | null {
  const name = text.match(/"(?:find|aggregate)"\s*:\s*"([^"\\]+)"/)?.[1];
  if (!name) return null;
  const database = text.match(/"database"\s*:\s*"([^"\\]+)"/)?.[1];
  return database ? { database, name } : { name };
}

/** What's being typed at `caret` in `text`, and what fits there; null where nothing is offered (a string's value, a comment). */
export function context(dialect: Dialect, text: string, caret: number): Context | null {
  return dialect === "mongodb" ? mongoContext(text, caret) : sqlContext(dialect, text, caret);
}

/** The table `ref` names: in its database (schema) when it says one, else `public`'s (Postgres' search path), else the first of that name. */
export function resolve(ref: TableRef, tables: readonly TemplateTable[]): TemplateTable | undefined {
  const n = ref.name.toLowerCase();
  const named = tables.filter((t) => t.name.toLowerCase() === n);
  if (ref.database !== undefined) return named.find((t) => t.database.toLowerCase() === ref.database!.toLowerCase());
  return named.find((t) => t.database === "public") ?? named[0];
}

/** The tables whose columns `ctx` offers (the box reads those it hasn't yet). */
export function needs(ctx: Context | null, tables: readonly TemplateTable[]): TemplateTable[] {
  return (ctx?.columnsOf ?? []).map((r) => resolve(r, tables)).filter((t): t is TemplateTable => !!t);
}

/** The key a table's columns are kept under. */
export const tableKey = (t: TemplateTable) => `${t.database}/${t.name}`;

const BARE = /^[A-Za-z_$][\w$]*$/;
/** A name Postgres reads as it is unquoted: it folds the rest to lower case. */
const PG_BARE = /^[a-z_][a-z0-9_$]*$/;

/**
 * What to offer at `ctx`: the columns of the tables it names, the tables, then the words; those
 * starting with what's typed first, then names holding it (a word only by its start: `na` isn't
 * `ANALYZE`), never one already typed in full.
 */
export function candidates(dialect: Dialect, ctx: Context, tables: readonly TemplateTable[], columns: (t: TemplateTable) => readonly string[] | undefined, most = 50): Candidate[] {
  const put = (name: string) => {
    if (ctx.quote === "json") return JSON.stringify(name).slice(1, -1);
    if (ctx.quote === "backtick") return name.replaceAll("`", "``");
    if (ctx.quote === "dquote") return name.replaceAll('"', '""');
    if (dialect === "postgres") return PG_BARE.test(name) && !KEYWORDS.postgres.has(name.toUpperCase()) ? name : '"' + name.replaceAll('"', '""') + '"';
    return BARE.test(name) && !KEYWORDS.mysql.has(name.toUpperCase()) ? name : "`" + name.replaceAll("`", "``") + "`";
  };
  // Postgres finds `public`'s tables unqualified; another schema's goes in as `schema.table`
  // (inside an opened `"`, closing and reopening it around the dot).
  const qualified = (t: TemplateTable) =>
    dialect !== "postgres" || ctx.tables !== true || t.database === "public" ? null : { label: `${t.database}.${t.name}`, insert: ctx.quote === "dquote" ? `${put(t.database)}"."${put(t.name)}` : `${put(t.database)}.${put(t.name)}` };
  const tableKind = (t: TemplateTable) => (t.kind === "view" || t.kind === "materialized_view" ? "view" : dialect === "mongodb" ? "collection" : "table");
  const all: Candidate[] = [];
  const seen = new Set<string>();
  const add = (label: string, kind: string, insert = put(label)) => {
    if (seen.has(`${kind}\0${label}`)) return;
    seen.add(`${kind}\0${label}`);
    all.push({ label, kind, insert });
  };
  for (const t of needs(ctx, tables)) for (const c of columns(t) ?? []) add(c, dialect === "mongodb" ? "field" : "column");
  if (ctx.tables) {
    const db = typeof ctx.tables === "object" ? ctx.tables.database.toLowerCase() : null;
    for (const t of tables) {
      if (db !== null && t.database.toLowerCase() !== db) continue;
      const q = qualified(t);
      if (q) add(q.label, tableKind(t), q.insert);
      else add(t.name, tableKind(t));
    }
  }
  for (const w of ctx.words) add(w, ctx.wordKind, w);
  const p = ctx.prefix.toLowerCase();
  const starts: Candidate[] = [];
  const holds: Candidate[] = [];
  for (const c of all) {
    const l = c.label.toLowerCase();
    if (l === p) continue;
    if (l.startsWith(p)) starts.push(c);
    else if (c.kind !== ctx.wordKind && l.includes(p)) holds.push(c);
  }
  return [...starts, ...holds].slice(0, most);
}
