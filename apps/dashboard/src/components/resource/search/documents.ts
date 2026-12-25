import { sortClause, timeFilter, type MappedField, type TableSort, type TimeRange } from "@/lib/search-docs";

/** Documents asked for at once. */
export const PAGE = 50;
export type Asked = { words: string; sort: TableSort | null; /** The field an index is gone through by, where it has one. */ time: string | null; range: TimeRange };

/** The search a page of documents is. In time, the newest come first, and the first page counts them over it. */
export function searchFor({ words, sort, time, range }: Asked, from: number) {
  const typed = words.trim();
  const text = typed ? { query_string: { query: typed } } : { match_all: {} };
  const filter = time ? timeFilter(time, range) : null;
  const order = sortClause(sort) ?? (time ? [{ [time]: "desc" }] : undefined);
  return {
    query: filter ? { bool: { must: [text], filter: [filter] } } : text,
    from,
    size: PAGE,
    track_total_hits: true,
    // With it, a change says which one it's of: somebody else's in between isn't written over.
    seq_no_primary_term: true,
    ...(order && { sort: order }),
    ...(time && from === 0 && { aggs: { over_time: { auto_date_histogram: { field: time, buckets: 60 } } } }),
  };
}

/** The same search as somebody would write it in the console. */
export function searchText(index: string, asked: Asked) {
  const { query, sort } = searchFor(asked, 0);
  return `GET /${encodeURIComponent(index)}/_search\n${JSON.stringify({ query, ...(sort && { sort }), size: 20 }, null, 2)}`;
}

const NUMBERS: Record<string, string> = { long: "bigint", integer: "int", short: "smallint", byte: "tinyint", half_float: "float", scaled_float: "float", unsigned_long: "bigint", date_nanos: "timestamp", object: "json", nested: "json", flattened: "json" };
/** A field's type as the grid knows types. */
export const cellType = (type: string | undefined) => (type ? (NUMBERS[type] ?? type) : "");

/** What can be a column: neither an object nor another way of indexing its field, which no document holds by itself. */
export function leaves(fields: readonly MappedField[]) {
  const types = new Map(fields.map((f) => [f.name, f.type]));
  const box = (t: string | undefined) => t === undefined || t === "object" || t === "nested";
  const other = (name: string) => {
    for (let i = name.lastIndexOf("."); i > 0; i = name.lastIndexOf(".", i - 1)) if (!box(types.get(name.slice(0, i)))) return true;
    return false;
  };
  return fields.filter((f) => !box(f.type) && !other(f.name)).map((f) => f.name);
}

/** A value as somebody reads it: a list of words as words, and a vector as how long it is. */
export function read(value: string) {
  // A list of objects stays as it is, and can be long.
  if (value[0] !== "[" || value[1] === "{") return value;
  let list: unknown[];
  try {
    list = JSON.parse(value) as unknown[];
  } catch {
    return value;
  }
  if (list.length && list.every((v) => typeof v === "string")) return list.join(", ");
  return list.length > 24 && list.every((v) => typeof v === "number") ? `${list.length} numbers` : value;
}
