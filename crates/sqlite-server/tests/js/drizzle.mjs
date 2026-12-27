// Drizzle on @libsql/client: node drizzle.mjs <url> <token>
import assert from "node:assert/strict";
import { createClient } from "@libsql/client";
import { eq, sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/libsql";
import { integer, sqliteTable, text } from "drizzle-orm/sqlite-core";

const [url, authToken] = process.argv.slice(2);
const db = drizzle(createClient({ url, authToken }));
const users = sqliteTable("users", { id: integer().primaryKey(), name: text().notNull(), born: integer({ mode: "timestamp" }) });

await db.run(sql`CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, born INTEGER)`);
const [ann] = await db.insert(users).values({ name: "Ann", born: new Date(86400000) }).returning();
assert.deepEqual(ann, { id: 1, name: "Ann", born: new Date(86400000) });
await db.transaction(async (tx) => {
  await tx.update(users).set({ name: "Anna" }).where(eq(users.id, 1));
  await tx.insert(users).values({ name: "Bo" });
});
await assert.rejects(db.transaction(async (tx) => {
  await tx.delete(users);
  throw new Error("no");
}), /no/);
assert.deepEqual((await db.select({ name: users.name }).from(users).orderBy(users.id)).map((r) => r.name), ["Anna", "Bo"]);
const [all, count] = await db.batch([db.select().from(users), db.select({ n: sql`count(*)` }).from(users)]);
assert.equal(all.length, 2);
assert.equal(count[0].n, 2);
process.exit(0);
