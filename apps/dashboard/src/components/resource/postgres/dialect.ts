import { inside, type Dialect } from "../sql/dialect";
import { onlyReads } from "./only-reads";
import { home, ident, literal, ownType, shortType, word } from "./tables";

/** Postgres' own SQL. Its names and types are in `tables.ts`. */

const KEYS =
  "select from where and or not null is in like ilike between exists case when then else end as on using join left right inner full cross lateral group by having order asc desc nulls first last limit offset union intersect except all any distinct with recursive insert into values update set delete returning conflict do nothing create table index unique concurrently view materialized function schema type extension sequence if primary key references foreign constraint check default generated always identity alter add column rename to drop cascade truncate begin commit rollback explain analyze grant revoke true false interval cast filter over partition window rows range show".split(
    " ",
  );
const FUNCTIONS = "count sum avg min max now coalesce date_trunc extract lower upper length round string_agg array_agg jsonb_build_object jsonb_agg row_number generate_series to_char nullif greatest least".split(" ");

export const postgres: Dialect = {
  name: "Postgres",
  syntax: "postgres",
  keys: new Set(KEYS),
  functions: FUNCTIONS,
  home,
  ident,
  word,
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
