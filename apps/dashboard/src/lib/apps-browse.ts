import type { Browse, BrowseFilter, BrowseOp, BrowseSort, TemplateField } from "./apps-api";

/** The rows a page of the Data tab's table browser holds. */
export const PAGE = 100;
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
  { op: "before", label: "before" },
  { op: "after", label: "after" },
  { op: "is_true", label: "is true" },
  { op: "is_false", label: "is false" },
  { op: "has_key", label: "has key" },
];

/** Whether `op` compares with a value. */
export const takesValue = (op: BrowseOp) => !["is_null", "not_null", "is_true", "is_false"].includes(op);

/** What a column holds, as its filters see it. */
export type FieldKind = "bool" | "date" | "timestamp" | "json" | "number" | "text";

const KINDS: [RegExp, FieldKind][] = [
  [/^(bool|boolean|tinyint\(1\))$/, "bool"],
  [/^date$/, "date"],
  [/^(datetime|timestamp)\b/, "timestamp"],
  [/^(jsonb?|object)$/, "json"],
  [/^(tinyint|smallint|mediumint|int|integer|bigint|long|decimal|numeric|real|double|float|year)\b/, "number"],
];

/**
 * A column's kind from its type (MySQL's `column_type`, Postgres' `format_type`, MongoDB's BSON
 * types with `|` between, which must all be one kind): text when it's none of the others. A
 * MongoDB `date` is a moment, a SQL one a day.
 */
export function kindOf(f: TemplateField, template?: string): FieldKind {
  const kinds = f.type
    .toLowerCase()
    .split("|")
    .map((t) => KINDS.find(([re]) => re.test(t.trim()))?.[1] ?? "text")
    .map((k) => (k === "date" && template === "mongodb" ? "timestamp" : k));
  return kinds.every((k) => k === kinds[0]) ? kinds[0] : "text";
}

const BY_KIND: Record<FieldKind, BrowseOp[]> = {
  bool: ["is_true", "is_false"],
  date: ["before", "after", "eq"],
  timestamp: ["before", "after", "eq"],
  json: ["has_key", "contains"],
  number: ["eq", "ne", "lt", "gt"],
  text: ["eq", "ne", "contains"],
};

/** The filters a column takes: by its kind (a nullable one's null checks too), or every one but the typed ones when its type isn't known. */
export function opsFor(f: TemplateField | undefined, template?: string): BrowseOp[] {
  if (!f) return ["eq", "ne", "lt", "gt", "contains", "is_null", "not_null"];
  return [...BY_KIND[kindOf(f, template)], ...(f.nullable ? (["is_null", "not_null"] as const) : [])];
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
