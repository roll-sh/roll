import type { GridColumn, GridRow } from "../grid";
import { columnsOf, formatJson, jsonSpans, sourceCells, type JsonSpan } from "@/lib/search-docs";
import { read as readable } from "./documents";

/** An answer as rows, where it has any. No number is read, so none loses a digit. */
export type Table = { columns: readonly GridColumn[]; rows: readonly GridRow[]; /** "documents", "rows": what they are. */ of: string; /** As many as there are, where that's more. */ total?: number; /** It stops counting there. */ atLeast?: boolean };

/** Of an answer that was cut off, what came whole: up to the last item of the list it was cut in. */
export function wholeOf(text: string): string {
  const open: { end: string; comma: number }[] = [];
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '"') {
      while (++i < text.length && text[i] !== '"') if (text[i] === "\\") i++;
    } else if (c === "{" || c === "[") open.push({ end: c === "{" ? "}" : "]", comma: 0 });
    else if (c === "}" || c === "]") open.pop();
    else if (c === "," && open.length) open.at(-1)!.comma = i;
  }
  const list = open.findIndex((o) => o.end === "]");
  const at = open[list]?.comma ? list : open.slice(0, list < 0 ? undefined : list).findLastIndex((o) => o.comma);
  if (at < 0) return text;
  const ends = open.slice(0, at + 1).map((o) => o.end);
  return text.slice(0, open[at].comma) + ends.reverse().join("");
}

export function tableOf(text: string): Table | null {
  let root: JsonSpan;
  try {
    root = jsonSpans(text);
  } catch {
    return null;
  }
  const at = (s: JsonSpan | undefined, ...keys: string[]) => keys.reduce((o, k) => o?.entries?.find(([n]) => n === k)?.[1], s);
  const raw = (s: JsonSpan) => text.slice(s.start, s.end);
  const value = (s: JsonSpan | undefined): string | null => (!s || raw(s) === "null" ? null : s.kind === "string" ? (JSON.parse(raw(s)) as string) : readable(formatJson(raw(s), 0)));
  /** Objects as rows, with whatever any of them has as a column. */
  const objects = (all: readonly JsonSpan[], first: readonly string[], of: string): Table => {
    const cells = all.map((o) => new Map([...sourceCells(raw(o))].map(([k, v]) => [k, v === "null" ? null : readable(v)])));
    const names = [...first.filter((f) => cells.some((c) => c.get(f) != null)), ...columnsOf(cells.map((c) => c.keys()), Infinity).filter((n) => !first.includes(n))];
    return { columns: names.map((name) => ({ name })), rows: cells.map((c) => names.map((n) => c.get(n) ?? null)), of };
  };

  const hits = at(root, "hits", "hits")?.items;
  if (hits?.length) {
    const several = new Set(hits.map((h) => value(at(h, "_index")))).size > 1;
    const cells = hits.map((h) => {
      const source = at(h, "_source") ?? at(h, "fields");
      return sourceCells(source && raw(source));
    });
    const scored = hits.some((h) => value(at(h, "_score")) !== null);
    const names = columnsOf(cells.map((c) => c.keys()), Infinity);
    const total = at(root, "hits", "total", "value");
    return {
      columns: [{ name: "_id", key: true }, ...(several ? [{ name: "_index" }] : []), ...(scored ? [{ name: "_score", type: "float" }] : []), ...names.map((name) => ({ name }))],
      rows: hits.map((h, i) => [value(at(h, "_id")), ...(several ? [value(at(h, "_index"))] : []), ...(scored ? [value(at(h, "_score"))] : []), ...names.map((n) => (cells[i].has(n) && cells[i].get(n) !== "null" ? readable(cells[i].get(n)!) : null))]),
      of: "documents",
      total: total && Number(raw(total)),
      atLeast: value(at(root, "hits", "total", "relation")) === "gte",
    };
  }

  // The first count by something, or what was worked out over everything.
  const aggs = at(root, "aggregations")?.entries;
  const counted = aggs?.find(([, a]) => at(a, "buckets"));
  if (counted) {
    const box = at(counted[1], "buckets")!;
    const all: (readonly [string | null, JsonSpan])[] = box.items ? box.items.map((b) => [value(at(b, "key_as_string") ?? at(b, "key")), b]) : box.entries!;
    const inner = [...new Set(all.flatMap(([, b]) => b.entries!.filter(([, v]) => at(v, "value")).map(([k]) => k)))];
    return { columns: [{ name: counted[0], key: true }, { name: "documents", type: "bigint" }, ...inner.map((name) => ({ name, type: "double" }))], rows: all.map(([k, b]) => [k, value(at(b, "doc_count")), ...inner.map((n) => value(at(b, n, "value")))]), of: "groups" };
  }
  const single = aggs?.filter(([, a]) => at(a, "value"));
  if (single?.length) return { columns: single.map(([name]) => ({ name, type: "double" })), rows: [single.map(([, a]) => value(at(a, "value")))], of: "rows" };

  // ES|QL, SQL, and OpenSearch's SQL.
  const heads = (at(root, "columns") ?? at(root, "schema"))?.items;
  const rows = (at(root, "values") ?? at(root, "rows") ?? at(root, "datarows"))?.items;
  if (heads?.length && rows) return { columns: heads.map((c) => ({ name: value(at(c, "name")) ?? "", type: types[value(at(c, "type")) ?? ""] ?? value(at(c, "type")) ?? "" })), rows: rows.map((r) => (r.items ?? []).map(value)), of: "rows" };

  if (root.items?.length && root.items.every((i) => i.kind === "object")) return objects(root.items, ["index", "name", "id"], "rows");
  return null;
}
const types: Record<string, string> = { long: "bigint", integer: "int", unsigned_long: "bigint", counter_long: "bigint", date: "timestamp", datetime: "timestamp", date_nanos: "timestamp", keyword: "text" };
