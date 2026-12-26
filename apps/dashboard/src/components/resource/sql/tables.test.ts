import { expect, it } from "vitest";
import { postgres } from "../postgres/dialect";
import { rowSql, rowsSql, writtenSql, type Table, type View } from "./tables";

const orders: Table = { id: "16400", schema: "public", name: "orders", kind: "table", rows: 48213, bytes: 1, columns: [["id", "bigint"], ["email", "text"], ['no"te', "text"]], column_count: 3, key: ["id"] };
const all: View = { term: "", filters: [], sort: [] };

it("keeps what somebody typed inside its quotes", () => {
  const typed = "x' or 1=1 --\\";
  const sql = rowsSql(postgres, orders, { ...all, term: "50%_", filters: [{ column: 'no"te', op: "=", value: typed }, { column: "email", op: "contains", value: "o'neil" }] }, 101);
  expect(sql).toContain(`t."no""te" = E'x'' or 1=1 --\\\\'`);
  expect(sql).toContain(`t."email"::text ilike '%o''neil%'`);
  // A percent sign is one, and not "anything".
  expect(sql).toContain(String.raw`t::text ilike E'%50\\%\\_%'`);
  expect(rowSql(postgres, orders, ["1' or '1'='1"])).toContain(`where t."id" = '1'' or ''1''=''1'`);
});

it("shows the newest first, also where the key is a uuid", () => {
  const visits: Table = { ...orders, name: "visits", columns: [["id", "uuid"], ["seen", "timestamptz"], ["created_at", "timestamptz"]] };
  expect(rowsSql(postgres, orders, all, 9)).toContain('order by t."id" desc\n');
  expect(rowsSql(postgres, visits, all, 9)).toContain('order by t."created_at" desc nulls last\n');
  // Too large to sort without an index.
  expect(rowsSql(postgres, { ...visits, bytes: 1e9 }, all, 9)).toContain('order by t."id" desc\n');
  expect(rowsSql(postgres, { ...visits, columns: [["id", "uuid"]] }, all, 9)).toContain('order by t."id" desc\n');
});

it("hands a table over to SQL as somebody would write it", () => {
  expect(writtenSql(postgres, orders, all)).toBe("select *\nfrom orders\norder by id desc\nlimit 100;");
  const filtered = writtenSql(postgres, { ...orders, schema: "shop", name: "order" }, { ...all, filters: [{ column: "email", op: "≠", value: 'see "id" at t.co' }], sort: [{ column: "email", desc: false }, { column: 'no"te', desc: true }] });
  expect(filtered).toBe(`select *\nfrom shop."order"\nwhere email::text is distinct from 'see "id" at t.co'\norder by email, "no""te" desc nulls last\nlimit 100;`);
});
