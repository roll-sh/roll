import { expect, it } from "vitest";
import type { SavedQuery, TemplateTable } from "@/lib/apps-api";
import { askFor, browseOf, changes, likeIt, shownOf, takesAll, written } from "./stored";

const orders: TemplateTable = { database: "app", name: "order", kind: "table", rows: 3 } as TemplateTable;

it("knows a query that would change what's stored, and doesn't take a name for one", () => {
  expect(changes("mysql", "-- tidy up\n  delete from orders")).toBe("DELETE");
  expect(changes("mysql", "select `delete` from orders")).toBeUndefined();
  expect(changes("mongodb", '{"delete": "orders", "deletes": []}')).toBe("delete");
  expect(changes("mongodb", '{"aggregate": "orders", "pipeline": [{"$out": "copy"}]}')).toBe("$out");
  expect(changes("mongodb", '{"find": "orders", "filter": {"update": true}}')).toBeUndefined();
});

it("says when a link would show columns that are added later", () => {
  expect(takesAll("mysql", "select o.* from orders o")).toBe(true);
  expect(takesAll("mysql", "select day, count(*) from orders group by day")).toBe(false);
  expect(takesAll("mongodb", '{"find": "orders"}')).toBe(true);
  expect(takesAll("mongodb", '{"find": "orders", "projection": {"total": 1}}')).toBe(false);
});

it("shows MongoDB's own values as the plain things they are, long numbers to the last digit", () => {
  expect(shownOf({ $oid: "6b2c" })).toBe("6b2c");
  expect(shownOf({ $numberLong: "9007199254740993" })).toBe("9007199254740993");
  expect(shownOf({ total: { $numberDecimal: "2.50" } })).toBe('{"total":"2.50"}');
  expect(shownOf(null)).toBeNull();
});

it("writes a table's filter so that a value stays a value", () => {
  const filters = [{ column: "name", op: "eq", value: "x' OR 1=1 -- \\" }] as const;
  expect(written("mysql", orders, false, [{ column: "id", desc: true }], filters)).toBe("SELECT * FROM `order`\nWHERE name = 'x'' OR 1=1 -- \\\\'\nORDER BY id DESC\nLIMIT 100;");
  expect(browseOf(orders, [], filters, 100)).toEqual({ table: "order", database: "app", sort: [], filters: [...filters], offset: 100 });
});

it("writes the order of several columns so that the first one counts most", () => {
  const sort = [{ column: "status", desc: false }, { column: "order", desc: true }];
  expect(written("mysql", orders, false, sort, [])).toBe("SELECT * FROM `order`\nORDER BY status, `order` DESC\nLIMIT 100;");
  // The server puts an object's names in the order of the alphabet, and a list stays as it is.
  const mongo = written("mongodb", orders, false, sort, []);
  expect(mongo).toContain('"sort": [\n    ["status", 1],\n    ["order", -1]\n  ]');
  expect(JSON.parse(mongo).sort).toEqual([["status", 1], ["order", -1]]);
  expect(JSON.parse(written("mongodb", orders, false, sort.slice(1), [])).sort).toEqual({ order: -1 });
});

it("offers what a cell can be asked for, and nothing for a whole object", () => {
  const field = (type: string) => ({ name: "c", type, nullable: true, primary_key: false });
  expect(likeIt(field("varchar(20)"), "mysql", "paid").map((a) => a.filter.op)).toEqual(["eq", "ne"]);
  expect(likeIt(field("varchar(20)"), "mysql", null).map((a) => a.filter.op)).toEqual(["is_null", "not_null"]);
  expect(likeIt(field("object"), "mongodb", "{}")).toEqual([]);
});

it("runs what's in the box once a saved query was changed, and not what was saved", () => {
  const saved = { id: "sq_1", name: "Paid", query: "select * from orders where paid" } as SavedQuery;
  expect(askFor(saved.query, saved, undefined)).toEqual({ saved: "sq_1" });
  expect(askFor("select * from orders", saved, undefined)).toEqual({ query: "select * from orders" });
});
