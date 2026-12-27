import { expect, it } from "vitest";
import { ADVICE, covers, foundIn, judge, type Counter, type Facts, type Found, type Index } from "./advice";

const DAY = 86_400;
const NOW = 1_798_400_000;
const index = (name: string, columns: readonly string[], more: Partial<Index> = {}): Index => ({ name, method: "btree", bytes: 50e6, reads: 0, unique: false, ready: true, partition: false, pinned: false, part: 0, filled: false, worked: 0, keys: columns.map((c) => [c, "1978", "0", 0, false] as const), also: [], ...more });
const table = (more: Partial<Facts> = {}): Facts => ({ schema: "public", name: "orders", view: false, partition: false, rows: 50_000, bytes: 90e6, live: 50_000, dead: 0, uses: 9000, cleaned: null, off: false, key: true, id: true, indexes: [], links: [], ...more });
const read = (tables: readonly Facts[], { days = 30, counters = [] }: { days?: number; counters?: readonly Counter[] } = {}) => judge({ now: NOW, since: NOW - days * DAY, total: tables.length, tables, counters } satisfies Found);
const items = (said: ReturnType<typeof judge>) => said.advice.flatMap((a) => a.items.map((i) => ({ kind: a.kind, ...i })));
const kinds = (...args: Parameters<typeof read>) => items(read(...args)).map((i) => i.kind);

it("calls an index unused only when nothing stands on it and somebody works with its table", () => {
  const says = (more: Partial<Index>, t: Partial<Facts> = {}) => kinds([table({ indexes: [index("i", ["note"], more)], ...t })]);
  expect(says({})).toEqual(["unread"]);
  for (const spared of [{ unique: true }, { pinned: true }, { partition: true }, { ready: false }, { reads: 1 }, { bytes: 90_000 }, { bytes: null }]) expect(says(spared)).toEqual([]);
  // A branch nobody works on has read none of its indexes.
  expect(says({}, { uses: 3 })).toEqual([]);
  // Without it, the link it serves would be the next thing to fix.
  expect(says({}, { links: [{ schema: "public", name: "notes", columns: ["note"] }] })).toEqual([]);
});

it("says from when on unused indexes can be told, while Postgres hasn't counted for a week", () => {
  const all = [table({ indexes: [index("i", ["note"])] })];
  const young = read(all, { days: 2 });
  expect(young.advice).toEqual([]);
  expect(young.later).toBe(NOW + 5 * DAY);
  expect(read(all).later).toBeNull();
});

it("calls an index needless only when another one does all it does", () => {
  const short = index("short", ["email"]);
  const long = index("long", ["email", "placed_at"]);
  expect(covers(long, short)).toBe(true);
  expect(covers(short, long)).toBe(false);
  expect(covers(index("other", ["placed_at", "email"]), short)).toBe(false);
  // Sorted another way, for some rows only, worked out, of another kind, or with columns the other lacks.
  for (const more of [{ keys: [["email", "1978", "0", 3, false]] }, { keys: [["email", "10042", "0", 0, false]] }, { keys: [["email", "1978", "100", 0, false]] }, { part: 1 }, { worked: 1 }, { method: "hash" }, { also: ["note"] }] as Partial<Index>[]) expect(covers(long, { ...short, ...more })).toBe(false);
  // One that keeps values apart isn't replaced by one that doesn't, nor by one that keeps more of them apart.
  const unique = index("unique", ["email"], { unique: true });
  expect(covers(long, unique)).toBe(false);
  expect(covers({ ...long, unique: true }, unique)).toBe(false);
  expect(covers(unique, short)).toBe(true);
});

it("never lets both of two indexes go", () => {
  const twins = [index("a", ["email"], { reads: 5 }), index("b", ["email"], { reads: 900 })];
  const [one, ...rest] = items(read([table({ indexes: twins })]));
  expect(rest).toEqual([]);
  expect(one.fix).toBe("drop index concurrently public.a;");
  const key = index("orders_email_key", ["email"], { unique: true, pinned: true });
  expect(items(read([table({ indexes: [key, index("c", ["email"], { reads: 5 })] })])).map((i) => i.part)).toEqual(["c"]);
});

it("misses an index on a link only where its table is large and none begins with its columns", () => {
  const links = [{ schema: "public", name: "customers", columns: ["customer_id"] }];
  const says = (more: Partial<Facts>) => kinds([table({ links, ...more })]);
  const used = { reads: 9 };
  expect(says({})).toEqual(["link"]);
  expect(says({ rows: 200, bytes: 90_000 })).toEqual([]);
  expect(says({ indexes: [index("i", ["customer_id", "placed_at"], used)] })).toEqual([]);
  expect(says({ indexes: [index("i", ["placed_at", "customer_id"], used)] })).toEqual(["link"]);
  expect(says({ indexes: [index("i", ["customer_id"], { ...used, part: 1 })] })).toEqual(["link"]);
  expect(says({ indexes: [index("i", ["customer_id"], { ...used, part: 1, filled: true })] })).toEqual([]);
});

it("quotes names in what it writes, and lets none of them end a note", () => {
  const odd = table({ schema: "My shop", name: 'or"ders\ndrop table x;', key: false, links: [{ schema: "public", name: "c", columns: ["Customer"] }] });
  const [link, key] = items(read([odd])).map((i) => i.fix);
  expect(link).toBe('create index concurrently "or""ders\ndrop table x;_Customer_idx" on "My shop"."or""ders\ndrop table x;" ("Customer");');
  expect(key.split("\n")[0]).toMatch(/^-- .*drop table x;.*none\.$/);
  expect(key).toContain('\nalter table "My shop"."or""ders\ndrop table x;" add primary key (id);');
});

it("puts numbers that nearly run out first, by the column's own end", () => {
  const counter = (last: number): Counter => ({ schema: "public", name: "orders", column: "id", type: "int4", counter: { schema: "public", name: "orders_id_seq", type: "int8" }, most: "9223372036854775807", last: String(last), unread: false });
  const links = [{ schema: "public", name: "customers", columns: ["customer_id"] }];
  expect(kinds([table({ links })], { counters: [counter(2_000_000_000)] })).toEqual(["ends", "link"]);
  expect(kinds([table({ links })], { counters: [counter(1_400_000_000)] })).toEqual(["link", "ends"]);
  expect(kinds([table()], { counters: [counter(1_000_000_000), { ...counter(0), last: null, unread: true }] })).toEqual([]);
});

it("reads what Postgres answers, and asks for it in one statement that only reads", () => {
  expect(foundIn([["about", '{"now":2,"since":null,"total":1}'], ["table", '{"name":"a"}'], ["counter", null]])).toEqual({ now: 2, since: null, total: 1, tables: [{ name: "a" }], counters: [] });
  expect(ADVICE).not.toContain(";");
});
