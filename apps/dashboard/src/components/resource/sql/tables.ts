import type { Dialect } from "./dialect";

/** What a database holds, and the SQL for some of a table's rows. No React. */

export type Table = {
  /** What tells it from the others: a name can repeat across schemas. */
  id: string;
  /** Empty where the database has none. */
  schema: string;
  name: string;
  kind: "table" | "view";
  /** About how many; null where nobody counted. */
  rows: number | null;
  /** Null while something holds it, as a migration does. Left out where the database doesn't say. */
  bytes?: number | null;
  /** Each column's name and type, in order. The list has the first hundred. */
  columns: readonly (readonly [name: string, type: string])[];
  column_count: number;
  /** Its primary key's columns, in the key's order. */
  key: readonly string[];
};
export const HELD = "Something holds it right now, as a migration does, so its size can't be read";
/** As people call it, and as the address has it. */
export const calledOf = ({ home }: Pick<Dialect, "home">, t: Pick<Table, "schema" | "name">) => (t.schema === home ? t.name : `${t.schema}.${t.name}`);
export const columnsOf = (columns: readonly { name: string; type: string }[]): Table["columns"] => columns.map(({ name, type }) => [name, type] as const);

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

/** How a statement names a table and its columns: exactly, or as somebody types it. */
type Names = { table: (t: Table) => string; column: (name: string) => string; exact: boolean };
const exact = (d: Dialect): Names => ({ table: (t) => (t.schema ? d.ident(t.schema) + "." : "") + d.ident(t.name), column: (name) => `t.${d.ident(name)}`, exact: true });
const typed = (d: Dialect): Names => ({ table: (t) => (t.schema === d.home ? "" : d.word(t.schema) + ".") + d.word(t.name), column: d.word, exact: false });

const compare: Partial<Record<Op, string>> = { "=": "=", ">": ">", "<": "<", "≥": ">=", "≤": "<=" };
function condition(d: Dialect, t: Table, { column, op, value }: Filter, names: Names) {
  const c = names.column(column);
  const type = t.columns.find(([name]) => name === column)?.[1] ?? "";
  if (op === "is null" || op === "is not null") return `${c} ${op}`;
  if (op === "contains") return d.contains(c, value);
  if (op === "≠") return d.differs(c, value, type);
  return `${c} ${compare[op]} ${d.literal(value, type)}`;
}
/** Rows past which a table is only sorted by what has an index: anything else reads all of it. */
export const SORTABLE = 1_000_000;

/** What reads as "when": the first column that's a time, one that says it was made before any other. */
const time = (t: Table) => {
  const all = t.columns.filter(([, type]) => /^(timestamp|datetime)/i.test(type)).map(([name]) => name);
  return all.find((name) => /creat|insert|placed|made/i.test(name)) ?? all[0];
};
/** How a table is sorted until somebody says: newest first. By its key where that counts up; a uuid or a name says nothing about when, so by its time, where that's quick without an index. */
export function usualSort(t: Table): Sort | null {
  const key = t.columns.find(([name]) => name === t.key[0]);
  const at = t.kind === "table" && (t.bytes ?? Infinity) <= QUICK && !/^((big|small|medium|tiny)?int(eger)?|timestamp|date(time)?)\b/i.test(key?.[1] ?? "") && time(t);
  return at ? { column: at, desc: true } : key ? { column: key[0], desc: true } : null;
}
/** Bytes a table can have and still be sorted by anything in no time. */
const QUICK = 64 << 20;

function restOf(d: Dialect, t: Table, { term, filters, sort }: View, names: Names) {
  const find = term.trim();
  const any = find && d.anywhere("t", t.columns.map(([name]) => names.column(name)), find);
  const where = [...filters.map((f) => condition(d, t, f, names)), ...(any ? [any] : [])];
  const usual = usualSort(t);
  const order = (sort.length ? sort : usual && usual.column !== t.key[0] ? [usual] : t.key.map((column) => ({ column, desc: true }))).map(({ column, desc }) => {
    // An index reads backwards only as it is: it would sort the whole table again.
    const last = desc && !t.key.includes(column) && t.rows !== null && t.rows <= SORTABLE;
    return names.column(column) + (desc ? " desc" : "") + ((last && d.last) || "");
  });
  // Only the search for it in the whole row needs the table's short name.
  return [`from ${names.table(t)}${names.exact || any.startsWith("t::") ? " t" : ""}`, ...(where.length ? [`where ${where.join("\n  and ")}`] : []), ...(order.length ? [`order by ${order.join(", ")}`] : [])];
}
/** A table's rows as its cells show them, in the order of `t.columns`. */
export function rowsSql(d: Dialect, t: Table, view: View, limit: number) {
  const cells = t.columns.map(([name, type]) => `${d.cell(`t.${d.ident(name)}`, type, CELL + 1)} as ${d.ident(name)}`);
  return [`select ${cells.join(", ") || "1"}`, ...restOf(d, t, view, exact(d)), `limit ${limit}`].join("\n");
}
/** One row with its values whole, found by its key. */
export function rowSql(d: Dialect, t: Table, key: readonly string[]) {
  const names = exact(d);
  const cells = t.columns.map(([name, type]) => `${d.cell(names.column(name), type, WHOLE)} as ${d.ident(name)}`);
  const where = t.key.map((column, i) => condition(d, t, { column, op: "=", value: key[i] }, names));
  return `select ${cells.join(", ")}\nfrom ${names.table(t)} t\nwhere ${where.join(" and ")}\nlimit 1`;
}
/** The same as somebody would type it, to go on from in SQL. */
export const writtenSql = (d: Dialect, t: Table, view: View) => ["select *", ...restOf(d, t, view, typed(d)), "limit 100;"].join("\n");
