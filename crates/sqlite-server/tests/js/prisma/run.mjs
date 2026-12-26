// What applications do with Prisma and its libSQL adapter: node run.mjs <url> <token>, in a directory with `prisma generate`'s
// client, and the schema's SQL in migration.sql.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { PrismaLibSql } from "@prisma/adapter-libsql";
import prisma from "./generated/index.js";

const [url, authToken] = process.argv.slice(2);
// Prisma's own `migrate` doesn't reach a libSQL server, so its SQL goes in through /import: all of it or nothing.
const into = await fetch(new URL("/import", url.replace(/^libsql:/, "https:")), {
  method: "POST",
  headers: { authorization: `Bearer ${authToken}`, "content-type": "application/sql" },
  body: await readFile(new URL("migration.sql", import.meta.url)),
});
assert.equal(into.status, 200, await into.clone().text());

const { PrismaClient, Prisma } = prisma;
// (Without `intMode` a number over 2^53 is an error of the client's.)
const db = new PrismaClient({ adapter: new PrismaLibSql({ url, authToken, intMode: "bigint" }) });

const born = new Date("1815-12-10T01:02:03.456Z");
const photo = new Uint8Array([0, 1, 254, 255]);
const ada = await db.user.create({
  data: { email: "ada@example.com", visits: 9223372036854775807n, balance: "12.34", score: 0.1, photo, meta: { a: [1, null, "é"] }, born, posts: { create: [{ title: "one", tags: { create: [{ name: "x" }, { name: "y" }] } }, { title: "two" }] } },
  include: { posts: { include: { tags: true }, orderBy: { title: "asc" } } },
});
assert.deepEqual([ada.id, ada.visits, ada.balance.toString(), ada.score, [...ada.photo], ada.meta, ada.active, ada.born], [1, 9223372036854775807n, "12.34", 0.1, [...photo], { a: [1, null, "é"] }, true, born]);
assert.deepEqual(ada.posts.map((p) => [p.title, p.tags.length]), [["one", 2], ["two", 0]]);
assert.equal((await db.user.createMany({ data: [{ email: "b@example.com" }, { email: "c@example.com", active: false }] })).count, 2);
const found = await db.user.findMany({ where: { OR: [{ active: false }, { posts: { some: { title: { contains: "on" } } } }], born: { gte: born } }, include: { _count: { select: { posts: true } } }, orderBy: { id: "asc" } });
assert.deepEqual(found.map((u) => [u.email, u._count.posts]), [["ada@example.com", 2], ["c@example.com", 0]]);
assert.equal((await db.user.upsert({ where: { email: "b@example.com" }, update: { visits: { increment: 5 } }, create: { email: "b@example.com" } })).visits, 5n);
assert.deepEqual((await db.user.groupBy({ by: ["active"], _count: true, orderBy: { active: "asc" } })).map((g) => g._count), [1, 2]);

// Transactions: a list, and a function; what fails leaves nothing.
await db.$transaction([db.user.update({ where: { id: 1 }, data: { score: 2 } }), db.post.deleteMany({ where: { title: "two" } })]);
assert.equal(await db.post.count(), 1);
const add = async (tx, title) => tx.post.create({ data: { title, authorId: 1 } });
await db.$transaction(async (tx) => {
  await add(tx, "three");
  assert.equal(await tx.post.count(), 2);
});
await assert.rejects(db.$transaction(async (tx) => {
  await tx.post.deleteMany();
  throw new Error("no");
}), /no/);
assert.equal(await db.post.count(), 2);

// Errors.
const failed = async (what) => what.then(() => assert.fail("it worked"), (e) => e);
const twice = await failed(db.user.create({ data: { email: "ada@example.com" } }));
console.log("unique:", twice.code, twice.message.split("\n").at(-1));
const orphan = await failed(db.post.create({ data: { title: "x", authorId: 99 } }));
console.log("foreign key:", orphan.code, orphan.message.split("\n").at(-1));
assert.match(twice.message, /UNIQUE constraint failed: User.email|Unique constraint failed/);
assert.match(orphan.message, /FOREIGN KEY constraint failed|Foreign key constraint/);
assert.equal((await failed(db.user.findUniqueOrThrow({ where: { id: 99 } }))).code, "P2025");

// SQL of one's own, and many at once.
assert.deepEqual(await db.$queryRaw`SELECT id, visits FROM User WHERE email = ${"ada@example.com"}`, [{ id: 1, visits: 9223372036854775807n }]);
await Promise.all(Array.from({ length: 50 }, (_, i) => add(db, `many ${i}`)));
assert.equal(await db.post.count({ where: { title: { startsWith: "many" } } }), 50);
assert.equal(await db.$executeRaw`DELETE FROM User WHERE id = 1`, 1);
assert.equal(await db.post.count(), 0);
await db.$disconnect();
assert.ok(Prisma);
