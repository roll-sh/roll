import type { Browse, BrowseFilter, BrowseOp, BrowseSort } from "./apps-api";

/** The rows a page of the Data tab's table browser holds. */
export const PAGE = 100;
export const MAX_SORTS = 3;
export const MAX_FILTERS = 10;

/**
 * A table open in the Data tab's browser: where it is (`pg`, a linked roll Postgres' ref; `db` the
 * template's database or the Postgres' schema), its sort, its filters (all must match) and its page
 * (from 1). The URL holds it (`viewToSearch`), so a view can be sent.
 */
export interface TableView {
  pg?: string;
  db: string;
  table: string;
  sort: BrowseSort[];
  filters: BrowseFilter[];
  page: number;
}

export const OPS: { op: BrowseOp; label: string }[] = [
  { op: "eq", label: "=" },
  { op: "ne", label: "≠" },
  { op: "lt", label: "<" },
  { op: "gt", label: ">" },
  { op: "contains", label: "contains" },
  { op: "is_null", label: "is null" },
  { op: "not_null", label: "is not null" },
];

/** Whether `op` compares with a value. */
export const takesValue = (op: BrowseOp) => op !== "is_null" && op !== "not_null";

/** The view's search params (merged into the page's own): the table, then what isn't its default. */
export function viewToSearch(v: TableView): Record<string, string> {
  const out: Record<string, string> = { table: v.table, db: v.db };
  if (v.pg) out.pg = v.pg;
  // Each name and value is encoded inside, so `,` and `:` only ever separate.
  if (v.sort.length) out.sort = v.sort.map((s) => encodeURIComponent(s.column) + (s.desc ? ":desc" : "")).join(",");
  if (v.filters.length) out.where = v.filters.map((f) => [encodeURIComponent(f.column), f.op, ...(takesValue(f.op) ? [encodeURIComponent(f.value ?? "")] : [])].join(":")).join(",");
  if (v.page > 1) out.page = String(v.page);
  return out;
}

const decode = (s: string) => {
  try {
    return decodeURIComponent(s);
  } catch {
    return null;
  }
};

/** The view a page's search params hold, or none; what doesn't read as one is left out. */
export function viewFromSearch(s: Partial<Record<string, string>>): TableView | null {
  if (!s.table || s.db === undefined) return null;
  const sort = (s.sort ?? "")
    .split(",")
    .filter(Boolean)
    .map((x) => {
      const [c, d] = x.split(":");
      const column = decode(c);
      return column ? { column, ...(d === "desc" ? { desc: true } : {}) } : null;
    })
    .filter((x): x is BrowseSort => x !== null)
    .slice(0, MAX_SORTS);
  const filters = (s.where ?? "")
    .split(",")
    .filter(Boolean)
    .map((x): BrowseFilter | null => {
      const [c, op, v] = x.split(":");
      const column = decode(c);
      const known = OPS.find((o) => o.op === op)?.op;
      if (!column || !known) return null;
      if (!takesValue(known)) return { column, op: known };
      const value = decode(v ?? "");
      return value === null ? null : { column, op: known, value };
    })
    .filter((x): x is BrowseFilter => x !== null)
    .slice(0, MAX_FILTERS);
  const page = Number.parseInt(s.page ?? "1", 10);
  return { table: s.table, db: s.db, ...(s.pg ? { pg: s.pg } : {}), sort, filters, page: Number.isFinite(page) && page >= 1 ? Math.min(page, 10_001) : 1 };
}

/** What the browser asks `…/template/query` for: the view's page (`whole`: from its first row, a download's). */
export function browseOf(v: TableView, whole = false): Browse {
  return {
    table: v.table,
    ...(v.pg ? { schema: v.db } : { database: v.db }),
    sort: v.sort,
    filters: v.filters,
    offset: whole ? 0 : (v.page - 1) * PAGE,
  };
}

/**
 * The view sorted by a click on `column`'s header: ascending, then descending, then off. Alone,
 * unless `add` (Shift): then beside the others, up to three. Back to its first page.
 */
export function sortedBy(v: TableView, column: string, add: boolean): TableView {
  const was = v.sort.find((s) => s.column === column);
  const next: BrowseSort | null = !was ? { column } : !was.desc ? { column, desc: true } : null;
  let sort: BrowseSort[];
  if (!add) sort = next ? [next] : [];
  else if (was) sort = v.sort.flatMap((s) => (s.column === column ? (next ? [next] : []) : [s]));
  else sort = [...v.sort, { column }].slice(-MAX_SORTS);
  return { ...v, sort, page: 1 };
}
