import type { PgSchemaTable } from "@/lib/roll-api";
import { calledOf as calledIn, type Table } from "../sql/tables";

/** Postgres' tables, types and names as people write them. No React. What every database's tables have is in `sql/tables.ts`. */

/** The schema whose tables go by their name alone. */
export const home = "public";
/** As people call it, and as the address has it. */
export const calledOf = (t: Pick<Table, "schema" | "name">) => calledIn({ home }, t);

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
export const ownType = (type: string) => !/^(big|small)?int\b|^(big|small)?serial|^(text|varchar|char|"char"|name|numeric|real|float8|money|bool|uuid|bytea|date|interval|time|timetz|timestamp|timestamptz|jsonb?|xml|inet|cidr|macaddr8?|bit|point|line|lseg|box|path|polygon|circle|tsvector|tsquery|oid|reg\w+|pg_lsn|\w+range)\b|\[\]$/.test(type);

/** An identifier, quoted as Postgres quotes one. */
export const ident = (name: string) => `"${name.replaceAll('"', '""')}"`;
/** Text as SQL takes it. A backslash is one however the database's own settings read it. */
export const literal = (s: string) => (s.includes("\\") ? `E'${s.replaceAll("\\", "\\\\").replaceAll("'", "''")}'` : `'${s.replaceAll("'", "''")}'`);
/** Names Postgres reads as its own words where a column or a table can stand. */
const reserved = new Set(
  "all analyse analyze and any array as asc asymmetric authorization binary both case cast check collate collation column concurrently constraint create cross current_catalog current_date current_role current_schema current_time current_timestamp current_user default deferrable desc distinct do else end except false fetch for foreign freeze from full grant group having ilike in initially inner intersect into is isnull join lateral leading left like limit localtime localtimestamp natural not notnull null offset on only or order outer overlaps placing primary references returning right select session_user similar some symmetric system_user table tablesample then to trailing true union unique user using variadic verbose when where window with".split(" "),
);
/** A name as somebody types it: in quotes only when it has to be. */
export const word = (name: string) => (/^[a-z_][a-z0-9_]*$/.test(name) && !reserved.has(name) ? name : ident(name));
