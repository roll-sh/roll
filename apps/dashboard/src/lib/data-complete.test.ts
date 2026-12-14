import { describe, expect, it } from "vitest";
import type { TemplateTable } from "./apps-api";
import { candidates, context, type Dialect } from "./data-complete";

const tables: TemplateTable[] = [
  { database: "app", name: "users", kind: "table", rows: 3 },
  { database: "app", name: "orders", kind: "table", rows: 9 },
  { database: "app", name: "user stats", kind: "view", rows: null },
];
const columns: Record<string, string[]> = { "app/users": ["id", "email", "username"], "app/orders": ["id", "user_id", "total"] };

/** What's offered with the caret at `|`. */
function at(dialect: Dialect, marked: string) {
  const caret = marked.indexOf("|");
  const ctx = context(dialect, marked.replace("|", ""), caret);
  return ctx && candidates(dialect, ctx, tables, (t) => columns[`${t.database}/${t.name}`]).map((c) => `${c.kind} ${c.insert}`);
}

describe("completion's context", () => {
  it("offers tables after FROM, a table's columns after `t.` or an alias, and the statement's columns elsewhere", () => {
    expect(at("mysql", "SELECT * FROM us|")).toEqual(["table users", "view `user stats`"]);
    expect(at("mysql", "SELECT o.| FROM orders o")).toEqual(["column id", "column user_id", "column total"]);
    expect(at("mysql", "SELECT users.em|")).toEqual(["column email"]);
    // Prefix first, then substring: `username` holds "name".
    expect(at("mysql", "SELECT na| FROM users")).toEqual(["column username"]);
    expect(at("mysql", "sel|")).toEqual(["keyword SELECT"]);
  });

  it("offers a collection's fields and operators in a MongoDB filter, and collections for find", () => {
    expect(at("mongodb", '{"find": "users", "filter": {"em|')).toEqual(["field email"]);
    expect(at("mongodb", '{"find": "users", "filter": {"total": {"$ex|')).toEqual(["operator $exists", "operator $expr"]);
    expect(at("mongodb", '{"find": "ord|')).toEqual(["collection orders"]);
  });

  it("offers nothing inside a string's value or a comment", () => {
    expect(at("mysql", "SELECT * FROM users WHERE email = 'us|")).toBeNull();
    expect(at("mysql", "SELECT 1 -- fr|")).toBeNull();
    expect(at("mongodb", '{"find": "users", "filter": {"email": "us|"}}')).toBeNull();
  });
});
