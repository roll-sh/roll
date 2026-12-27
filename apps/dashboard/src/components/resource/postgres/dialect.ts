import type { PgSchemaTable } from "@/lib/roll-api";
import { inside, type Dialect } from "../sql/dialect";
import { calledOf as calledIn, type Table } from "../sql/tables";
import { onlyReads } from "./only-reads";

/** Postgres' own SQL, and its types as people write them. */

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

/** As the pages read them: a view that keeps its rows is one too, and types are short. */
export const tablesOf = (tables: readonly PgSchemaTable[]): Table[] => tables.map((t) => ({ ...t, kind: t.kind.endsWith("view") ? "view" : "table", columns: t.columns.map(({ name, type }) => [name, shortType(type)] as const) }));

/** Types that aren't Postgres' own: one of them can be an enum, whose words a filter offers. */
const ownType = (type: string) => !/^(big|small)?int\b|^(big|small)?serial|^(text|varchar|char|"char"|name|numeric|real|float8|money|bool|uuid|bytea|date|interval|time|timetz|timestamp|timestamptz|jsonb?|xml|inet|cidr|macaddr8?|bit|point|line|lseg|box|path|polygon|circle|tsvector|tsquery|oid|reg\w+|pg_lsn|\w+range)\b|\[\]$/.test(type);

const KEYS =
  "select from where and or not null is in like ilike between exists case when then else end as on using join left right inner full cross lateral group by having order asc desc nulls first last limit offset union intersect except all any distinct with recursive insert into values update set delete returning conflict do nothing create table index unique concurrently view materialized function schema type extension sequence if primary key references foreign constraint check default generated always identity alter add column rename to drop cascade truncate begin commit rollback explain analyze grant revoke true false interval cast filter over partition window rows range show".split(
    " ",
  );
const FUNCTIONS = "count sum avg min max now coalesce date_trunc extract lower upper length round string_agg array_agg jsonb_build_object jsonb_agg row_number generate_series to_char nullif greatest least".split(" ");
/** Names Postgres reads as its own words where a column or a table can stand. */
const reserved = new Set(
  "all analyse analyze and any array as asc asymmetric authorization binary both case cast check collate collation column concurrently constraint create cross current_catalog current_date current_role current_schema current_time current_timestamp current_user default deferrable desc distinct do else end except false fetch for foreign freeze from full grant group having ilike in initially inner intersect into is isnull join lateral leading left like limit localtime localtimestamp natural not notnull null offset on only or order outer overlaps placing primary references returning right select session_user similar some symmetric system_user table tablesample then to trailing true union unique user using variadic verbose when where window with".split(" "),
);

/** An identifier, quoted as Postgres quotes one. */
const ident = (name: string) => `"${name.replaceAll('"', '""')}"`;
/** Text as SQL takes it. A backslash is one however the database's own settings read it. */
const literal = (s: string) => (s.includes("\\") ? `E'${s.replaceAll("\\", "\\\\").replaceAll("'", "''")}'` : `'${s.replaceAll("'", "''")}'`);

export const postgres: Dialect = {
  name: "Postgres",
  syntax: "postgres",
  keys: new Set(KEYS),
  functions: FUNCTIONS,
  home: "public",
  ident,
  word: (name) => (/^[a-z_][a-z0-9_]*$/.test(name) && !reserved.has(name) ? name : ident(name)),
  bare: (name) => (name.startsWith('"') ? name.slice(1, -1).replaceAll('""', '"') : name.toLowerCase()),
  literal,
  cell: (c, _type, most) => `left(${c}::text, ${most})`,
  contains: (c, value) => `${c}::text ilike ${literal(inside(value))}`,
  differs: (c, value) => `${c}::text is distinct from ${literal(value)}`,
  anywhere: (row, _columns, value) => `${row}::text ilike ${literal(inside(value))}`,
  last: " nulls last",
  // `'new'::public.order_status` is `'new'`.
  gets: (sql) => (/^nextval\(/.test(sql) ? "Counts up" : `Default ${shortType(sql.replace(/^('(?:[^']|'')*')::[\w ."]+$/, "$1"))}`),
  orderless: /^(json|point|xml|box|path|polygon|circle|line|lseg)$/,
  ownType,
  onlyReads,
  lost: (message) => (/at end of input/i.test(message) ? "end" : (/"([^"]+)"/.exec(message)?.[1] ?? /column ([\w.]+) does not exist/i.exec(message)?.[1])),
  first: "create table products (\n  id bigint generated always as identity primary key,\n  name text not null,\n  created_at timestamptz not null default now()\n);",
};
/** What a table goes by on the page, and a name as somebody types it: for the places that are Postgres' own. */
export const calledOf = (t: Pick<Table, "schema" | "name">) => calledIn(postgres, t);
export const word = postgres.word;
