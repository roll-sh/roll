// What applications do with @libsql/client: node client.mjs <url> <token>
import assert from "node:assert/strict";
import { createClient } from "@libsql/client";

const [url, authToken] = process.argv.slice(2);
const db = createClient({ url, authToken, intMode: "bigint", tls: false });

await db.executeMultiple("CREATE TABLE users(id INTEGER PRIMARY KEY, email TEXT UNIQUE, photo BLOB, score REAL); CREATE TABLE log(n)");
const photo = new Uint8Array([0, 1, 254, 255]);
const put = await db.execute({ sql: "INSERT INTO users(email, photo, score) VALUES (?, ?, ?)", args: ["a@example.com", photo, 1.5] });
assert.equal(put.lastInsertRowid, 1n);
assert.equal(put.rowsAffected, 1);
await db.execute({ sql: "INSERT INTO users(id, email) VALUES (:id, @email)", args: { id: 9223372036854775807n, email: null } });

const all = await db.execute("SELECT * FROM users ORDER BY id");
assert.deepEqual(all.columns, ["id", "email", "photo", "score"]);
assert.deepEqual(all.columnTypes, ["INTEGER", "TEXT", "BLOB", "REAL"]);
assert.equal(all.rows[0].email, "a@example.com");
assert.deepEqual(new Uint8Array(all.rows[0].photo), photo);
assert.equal(all.rows[0].score, 1.5);
assert.equal(all.rows[1].id, 9223372036854775807n);
assert.equal(all.rows[1].photo, null);

// A batch is a transaction.
const [one, two] = await db.batch(["INSERT INTO log VALUES (1)", { sql: "SELECT n + ? AS n FROM log", args: [41n] }], "write");
assert.equal(one.rowsAffected, 1);
assert.equal(two.rows[0].n, 42n);
await assert.rejects(db.batch(["INSERT INTO log VALUES (2)", "INSERT INTO users(email) VALUES ('a@example.com')"], "write"), (e) => {
  assert.match(e.message, /UNIQUE constraint failed: users.email/);
  assert.match(e.code, /^SQLITE_CONSTRAINT/);
  return true;
});
assert.equal((await db.execute("SELECT count(*) AS n FROM log")).rows[0].n, 1n);

// Interactive transactions, one after the other's end.
const tx = await db.transaction("write");
await tx.execute("INSERT INTO log VALUES (3)");
assert.equal((await tx.execute("SELECT count(*) AS n FROM log")).rows[0].n, 2n);
assert.equal((await db.execute("SELECT count(*) AS n FROM log")).rows[0].n, 1n);
await tx.commit();
const undone = await db.transaction("write");
await undone.execute("DELETE FROM log");
await undone.rollback();
assert.equal((await db.execute("SELECT count(*) AS n FROM log")).rows[0].n, 2n);

// Many at once.
await Promise.all(Array.from({ length: 40 }, (_, i) => db.execute({ sql: "INSERT INTO log VALUES (?)", args: [i] })));
assert.equal((await db.execute("SELECT count(*) AS n FROM log")).rows[0].n, 42n);
await db.migrate(["CREATE TABLE later(n)"]);
db.close();
