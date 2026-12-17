import { describe, expect, it } from "vitest";
import { parseSearch, stringifySearch } from "./search";
import { browseOf, sortedBy, type TableView, viewFromSearch, viewToSearch } from "./apps-browse";

describe("the Data tab's table browser in the URL", () => {
  it("keeps a view's table, sort, filters and page through a link, whatever its names and values hold", () => {
    const v: TableView = {
      pg: "prj_1",
      db: "sales",
      table: "a,b:c",
      sort: [{ column: "created at", desc: true }, { column: "id:x" }],
      filters: [
        { column: "note", op: "contains", value: "50%, off: a=b&c" },
        { column: "deleted_at", op: "is_null" },
        { column: "plan", op: "eq", value: "" },
      ],
      page: 3,
    };
    const url = stringifySearch({ tab: "data", ...viewToSearch(v) });
    expect(viewFromSearch(parseSearch(url.slice(1)))).toEqual(v);
    expect(browseOf(v)).toEqual({ table: "a,b:c", schema: "sales", sort: v.sort, filters: v.filters, offset: 200 });
    expect(browseOf({ ...v, pg: undefined }, true)).toMatchObject({ database: "sales", offset: 0 });
    // A first page and no sort add nothing; what doesn't read as a view is left out.
    expect(viewToSearch({ db: "app", table: "users", sort: [], filters: [], page: 1 })).toEqual({ table: "users", db: "app" });
    expect(viewFromSearch({ table: "users", db: "app", where: "a:drop:1,b:gt:2", page: "-4" })).toEqual({ table: "users", db: "app", sort: [], filters: [{ column: "b", op: "gt", value: "2" }], page: 1 });
    expect(viewFromSearch({ tab: "data" })).toBeNull();
  });

  it("sorts by a header's click: ascending, descending, off; with Shift beside the others", () => {
    const v: TableView = { db: "app", table: "t", sort: [], filters: [], page: 4 };
    const a = sortedBy(v, "id", false);
    expect([a.sort, a.page]).toEqual([[{ column: "id" }], 1]);
    expect(sortedBy(a, "id", false).sort).toEqual([{ column: "id", desc: true }]);
    expect(sortedBy(sortedBy(a, "id", false), "id", false).sort).toEqual([]);
    expect(sortedBy(a, "at", true).sort).toEqual([{ column: "id" }, { column: "at" }]);
    expect(sortedBy(a, "at", false).sort).toEqual([{ column: "at" }]);
  });
});
