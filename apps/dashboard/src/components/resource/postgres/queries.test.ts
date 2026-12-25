import { expect, it } from "vitest";
import { busy, laid, masked, runOf, runTexts, sessionsOf, slowTexts } from "./queries";

it("leaves every value out of a statement, however it's written", () => {
  for (const sql of [
    "select * from people where email = 'SECRET'",
    "select * from people where email = 'it''s SECRET' and n = 1",
    "select E'\\'SECRET', $a$ SECRET $a$, $$SECRET$$, U&'SECRET', X'5ec7e7'",
    "select 1 -- SECRET\n, 2 /* SECRET /* SECRET */ SECRET */",
    // Cut in the middle by the server.
    "update people set note = 'SECR",
    "update people set note = 'SECRET that goes on",
  ])
    expect(masked(sql)).not.toMatch(/SECR|5ec7/);
  expect(masked("select * from orders where id = 48190 and total > 9.5 limit $1")).toBe("select * from orders where id = … and total > … limit $1");
  expect(masked('update "Order 7" set a1 = $2 where id in ($1 /*, ... */)')).toBe('update "Order 7" set a1 = $2 where id in ($1 /*, ... */)');
});

const columns = ["pid", "user", "app", "client", "state", "waiting_on", "blocked_by", "transaction_s", "query_s", "query", "query_start", "ours"];
it("shows what runs and what holds it up, not what rests or what's roll's own", () => {
  const answer = {
    columns,
    rows: [
      ["1", "app", "web", null, "active", "Lock:tuple", "{2}", "5", "5", "update a set b = 'x'", "1766000000000", "t"],
      ["2", "app", "admin", null, "idle in transaction", null, "{}", "60", "59", "alter role a password [not shown: it could hold a password]", "1766000000001", "t"],
      ["3", "app", "web", null, "idle", null, "{}", null, "9", "commit", "1766000000002", "t"],
      ["4", "roll", null, null, "active", null, "{}", "0", "0", "[not shown: another role's statement]", "1766000000003", "f"],
    ],
  };
  const all = sessionsOf(answer);
  expect(busy(all).map((s) => [s.pid, s.does, s.waits, s.holds.map((h) => h.pid)])).toEqual([
    ["2", "left", [], ["1"]],
    ["1", "runs", ["2"], []],
  ]);
  expect(runTexts(answer).get(runOf(all[0]))).toMatchObject({ sql: "update a set b = '…'", said: "update a set b = 'x'" });
  expect(runTexts(answer).has(runOf(all[3]))).toBe(false);
});

it("explains only a statement that came whole", () => {
  const row = (sql: string) => slowTexts({ columns: ["query", "id"], rows: [[sql, "a1"]] }).get("a1")!;
  expect(row("select * from a where b = $1").whole).toBe(true);
  expect(row("set work_mem = '64MB'").whole).toBe(false);
  expect(row("select " + "a, ".repeat(200)).whole).toBe(false);
});

it("puts a clause on each line", () => {
  expect(laid("select a from b left join c on c.id = b.id where d in (select 1 from e) order by a")).toBe("select a\nfrom b\nleft join c on c.id = b.id\nwhere d in (select 1 from e)\norder by a");
});
