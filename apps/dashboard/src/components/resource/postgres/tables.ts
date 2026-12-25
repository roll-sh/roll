import type { PgSchemaTable } from "@/lib/roll-api";

/** What a database holds, and the SQL for some of a table's rows. No React. */

/** An identifier, quoted as Postgres quotes one. */
const ident = (name: string) => `"${name.replaceAll('"', '""')}"`;

export type Table = {
  /** Its oid: a name can repeat across schemas. */
  id: string;
  schema: string;
  name: string;
  kind: "table" | "view";
  /** The planner's estimate; null where it was never analysed. */
  rows: number | null;
  /** Null while something holds it, as a migration does. */
  bytes: number | null;
  /** Each column's name and type, in order. The list has the first hundred. */
  columns: readonly (readonly [name: string, type: string])[];
  column_count: number;
  /** Its primary key's columns, in the key's order. */
  key: readonly string[];
};
export const HELD = "Something holds it right now, as a migration does, so its size can't be read";
/** As people call it, and as the address has it. */
export const calledOf = (t: Pick<Table, "schema" | "name">) => (t.schema === "public" ? t.name : `${t.schema}.${t.name}`);

const SHORT: readonly (readonly [RegExp, string])[] = [
  [/^timestamp(\(\d+\))? with time zone/, "timestamptz$1"],
  [/^timestamp(\(\d+\))? without time zone/, "timestamp$1"],
  [/^time(\(\d+\))? with time zone/, "timetz$1"],
  [/^time(\(\d+\))? without time zone/, "time$1"],
  [/^character varying/, "varchar"],
  [/^character\(/, "char("],
  [/^double precision/, "float8"],
  [/^integer/, "int"],
  [/^boolean/, "bool"],
  [/^public\./, ""],
];
/** A type as people write it: `timestamp with time zone` is `timestamptz`. */
export const shortType = (type: string) => SHORT.reduce((t, [long, short]) => t.replace(long, short), type);

export const columnsOf = (columns: readonly { name: string; type: string }[]): Table["columns"] => columns.map(({ name, type }) => [name, shortType(type)] as const);
/** As the pages read them: a view that keeps its rows is one too, and types are short. */
export const tablesOf = (tables: readonly PgSchemaTable[]): Table[] => tables.map((t) => ({ ...t, kind: t.kind.endsWith("view") ? "view" : "table", columns: columnsOf(t.columns) }));

/** Types that aren't Postgres' own: one of them can be an enum, whose words a filter offers. */
export const ownType = (type: string) => !/^(big|small)?int\b|^(big|small)?serial|^(text|varchar|char|"char"|name|numeric|real|float8|money|bool|uuid|bytea|date|interval|time|timetz|timestamp|timestamptz|jsonb?|xml|inet|cidr|macaddr8?|bit|point|line|lseg|box|path|polygon|circle|tsvector|tsquery|oid|reg\w+|pg_lsn|\w+range)\b|\[\]$/.test(type);

export const OPS = ["=", "≠", ">", "<", "≥", "≤", "contains", "is null", "is not null"] as const;
export type Op = (typeof OPS)[number];
export type Filter = { column: string; op: Op; value: string };
export type Sort = { column: string; desc: boolean };
/** `sort`: by which columns, the first one first. By none it's as usual. */
export type View = { term: string; filters: readonly Filter[]; sort: readonly Sort[] };

/** Characters of a value that are read for its cell: a column can hold megabytes. One more says there's more. */
export const CELL = 200;
/** Of one that was opened. */
export const WHOLE = 200_000;

/** Text as SQL takes it. A backslash is one however the database's own settings read it. */
export const literal = (s: string) => (s.includes("\\") ? `E'${s.replaceAll("\\", "\\\\").replaceAll("'", "''")}'` : `'${s.replaceAll("'", "''")}'`);
const like = (s: string) => literal(`%${s.replace(/[\\%_]/g, "\\$&")}%`);
const compare: Partial<Record<Op, string>> = { "=": "=", ">": ">", "<": "<", "≥": ">=", "≤": "<=" };

/** How a statement names a table and its columns: exactly, or as somebody types it. */
type Names = { table: (t: Table) => string; column: (name: string) => string };
const exact: Names = { table: (t) => `${ident(t.schema)}.${ident(t.name)}`, column: (name) => `t.${ident(name)}` };
/** A name as somebody types it: in quotes only when it has to be. */
export const word = (name: string) => (/^[a-z_][a-z0-9_]*$/.test(name) && !reserved.has(name) ? name : ident(name));
const typed: Names = { table: (t) => (t.schema === "public" ? "" : word(t.schema) + ".") + word(t.name), column: word };

function condition({ column, op, value }: Filter, names: Names) {
  const c = names.column(column);
  if (op === "is null" || op === "is not null") return `${c} ${op}`;
  if (op === "contains") return `${c}::text ilike ${like(value)}`;
  // One without a value is different too.
  if (op === "≠") return `${c}::text is distinct from ${literal(value)}`;
  return `${c} ${compare[op]} ${literal(value)}`;
}
/** Rows past which a table is only sorted by what has an index: anything else reads all of it. */
export const SORTABLE = 1_000_000;

/** What reads as "when": the first column that's a time, one that says it was made before any other. */
const time = (t: Table) => {
  const all = t.columns.filter(([, type]) => /^timestamp/.test(type)).map(([name]) => name);
  return all.find((name) => /creat|insert|placed|made/i.test(name)) ?? all[0];
};
/** How a table is sorted until somebody says: newest first. By its key where that counts up; a uuid or a name says nothing about when, so by its time, where that's quick without an index. */
export function usualSort(t: Table): Sort | null {
  const key = t.columns.find(([name]) => name === t.key[0]);
  const at = t.kind === "table" && (t.bytes ?? Infinity) <= QUICK && !/^((big|small)?int|timestamp|date)\b/.test(key?.[1] ?? "") && time(t);
  return at ? { column: at, desc: true } : key ? { column: key[0], desc: true } : null;
}
/** Bytes a table can have and still be sorted by anything in no time. */
const QUICK = 64 << 20;

function restOf(t: Table, { term, filters, sort }: View, names: Names) {
  const where = [...filters.map((f) => condition(f, names)), ...(term.trim() ? [`t::text ilike ${like(term.trim())}`] : [])];
  const usual = usualSort(t);
  const order = (sort.length ? sort : usual && usual.column !== t.key[0] ? [usual] : t.key.map((column) => ({ column, desc: true }))).map(({ column, desc }) => {
    // An index reads backwards only as it is: "nulls last" would sort the whole table again.
    const last = desc && !t.key.includes(column) && t.rows !== null && t.rows <= SORTABLE;
    return names.column(column) + (desc ? " desc" : "") + (last ? " nulls last" : "");
  });
  return [`from ${names.table(t)}${names === exact || term.trim() ? " t" : ""}`, ...(where.length ? [`where ${where.join("\n  and ")}`] : []), ...(order.length ? [`order by ${order.join(", ")}`] : [])];
}
/** A table's rows as its cells show them, in the order of `t.columns`. */
export function rowsSql(t: Table, view: View, limit: number) {
  const cells = t.columns.map(([name]) => `left(t.${ident(name)}::text, ${CELL + 1}) as ${ident(name)}`);
  return [`select ${cells.join(", ") || "1"}`, ...restOf(t, view, exact), `limit ${limit}`].join("\n");
}
/** One row with its values whole, found by its key. */
export function rowSql(t: Table, key: readonly string[]) {
  const cells = t.columns.map(([name]) => `left(t.${ident(name)}::text, ${WHOLE}) as ${ident(name)}`);
  const where = t.key.map((column, i) => `${exact.column(column)} = ${literal(key[i])}`);
  return `select ${cells.join(", ")}\nfrom ${exact.table(t)} t\nwhere ${where.join(" and ")}\nlimit 1`;
}
/** The same as somebody would type it, to go on from in SQL. */
export const writtenSql = (t: Table, view: View) => ["select *", ...restOf(t, view, typed), "limit 100;"].join("\n");
/** Names Postgres reads as its own words where a column or a table can stand. */
const reserved = new Set(
  "all analyse analyze and any array as asc asymmetric authorization binary both case cast check collate collation column concurrently constraint create cross current_catalog current_date current_role current_schema current_time current_timestamp current_user default deferrable desc distinct do else end except false fetch for foreign freeze from full grant group having ilike in initially inner intersect into is isnull join lateral leading left like limit localtime localtimestamp natural not notnull null offset on only or order outer overlaps placing primary references returning right select session_user similar some symmetric system_user table tablesample then to trailing true union unique user using variadic verbose when where window with".split(" "),
);
