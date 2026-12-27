# Clients of roll sqlite

Any client that speaks libSQL's remote protocol connects with a database's URL and a token
([http-api.md](http-api.md), "Connecting"). These are tried on every change, each with a program that does what applications do:
migrations, transactions, blobs, 64-bit integers, errors, many requests at once
(`crates/sqlite-server/tests/clients.rs`, `pnpm test:sqlite`). Others weren't tried.

| Client | Version tried | Over |
| --- | --- | --- |
| `@libsql/client` | 0.18.0 | HTTP and WebSocket |
| Drizzle (`drizzle-orm/libsql`) | 0.45.4 | HTTP and WebSocket |
| Prisma (`@prisma/adapter-libsql`) | 7.10.1 | HTTP |
| Go: `github.com/tursodatabase/libsql-client-go/libsql` | `v0.0.0-20260528064733-9d5d30a29a60` | HTTP |
| Python: `turso_serverless` | 0.1.0 | HTTP |
| Python: `libsql` | 0.1.11 | HTTP |

What holds for all of them:

- **Transactions**: one that reads and then writes begins as a writer (`BEGIN IMMEDIATE`; `"write"` in JavaScript). A plain
  `BEGIN` takes the write lock at its first write, which is `SQLITE_BUSY` if somebody wrote since it read. A transaction that
  is left alone is rolled back, after 5 seconds if it has the write lock and 10 if not, and its next statement says that its
  stream isn't there any more.
- **A connection that nobody used for 10 seconds** goes on as if nothing had happened, unless something was open or set on it: a
  transaction, a temporary table, a setting (`PRAGMA foreign_keys = OFF`). That's an error then, never a connection without it.
- **An error for `BEGIN` means a new connection**, also if it's the network's. If only the answer was lost, some clients go on as
  before it, and what follows runs outside the transaction.
- **No embedded replicas**: a client that keeps a copy of the database in a file and syncs it (`syncUrl` in JavaScript,
  `sync_url` or `turso.sync` in Python) needs a protocol that roll doesn't have. Connect to the URL itself. For a copy to read
  from, `GET /v1/sqlite/databases/{id}/dump` answers with a SQLite file.
- **`uncertain`** (a 500, "whether they are kept isn't known"): look before you do it again.

## JavaScript

- An integer over 2^53 is an error of the client's unless `intMode` is `"bigint"` or `"string"`.

## Prisma

```ts
const adapter = new PrismaLibSql({ url: process.env.DATABASE_URL!, authToken: process.env.DATABASE_AUTH_TOKEN, intMode: "bigint" });
const db = new PrismaClient({ adapter });
```

- **`intMode: "bigint"`** if the schema has a `BigInt`: without it a value over 2^53 is an error.
- **Migrations**: `prisma migrate deploy` and `db push` don't reach a libSQL server. Let Prisma write the SQL and import it,
  which does all of it or nothing:

  ```sh
  npx prisma migrate diff --from-empty --to-schema prisma/schema.prisma --script > migration.sql
  curl "https://<the database's address>/import" -H "Authorization: Bearer $DATABASE_AUTH_TOKEN" \
    -H "Content-Type: application/sql" --data-binary @migration.sql
  ```

  Prisma 7 writes an empty file and reports no error if `prisma.config.ts` has no `datasource.url`. Any will do, such as
  `file:unused.db`: it isn't opened.
- **Errors**: a unique or foreign key constraint is `P2039` with SQLite's words ("UNIQUE constraint failed: User.email"), not
  `P2002` or `P2003`. Prisma goes by a number that the libSQL client only has for local files.

## Go

```go
connector, err := libsql.NewConnector(os.Getenv("DATABASE_URL"), libsql.WithAuthToken(os.Getenv("DATABASE_AUTH_TOKEN")))
db := sql.OpenDB(connector)
db.SetMaxOpenConns(16)
```

- **`libsql://` or `https://`, not `wss://`.** Over a WebSocket the client reports a connection that broke as
  `driver.ErrBadConn`, and `database/sql` then runs the statement again by itself. If the network fails after an `INSERT` ran
  and before its answer came, the row is there twice. roll answers what runs before it ends a WebSocket, but it can't keep a
  network from failing.
- **`SetMaxOpenConns`** below 32: a database has 32 connections, and the pool should wait rather than the server.
- **Transactions**: `db.Begin` sends a plain `BEGIN`. For one that reads and then writes take a `db.Conn` and run
  `BEGIN IMMEDIATE` and `COMMIT` on it.
- **Several statements in one `Exec` aren't a transaction**: what ran before an error stays. Write `BEGIN` and `COMMIT` around
  them, or import a migration as above.
- **Errors** have SQLite's words and no code: look for "UNIQUE constraint failed".

## Python

```python
import os, turso_serverless

db = turso_serverless.connect(os.environ["DATABASE_URL"], auth_token=os.environ["DATABASE_AUTH_TOKEN"])
db.execute("INSERT INTO users (email) VALUES (?)", ("ada@example.com",))
db.commit()
```

Both follow Python's `sqlite3`: an `INSERT`, `UPDATE` or `DELETE` begins a transaction, which needs `commit()`.
`isolation_level=None` turns that off. For a transaction that reads and then writes, turn it off and run `BEGIN IMMEDIATE`
yourself. Neither sends a statement again by itself after a broken connection: it raises, and whether the statement ran isn't
known. One connection is for one thread.

- **`turso_serverless`** is the one to start with: plain Python without dependencies, exact integers, and `sqlite3`'s
  exceptions (`IntegrityError`). It opens a new connection for each statement. It has no time limit of its own: set
  `socket.setdefaulttimeout(60)`.
- After an error that ended a transaction ("the stream isn't there any more"), its `commit()` does nothing and raises nothing.
  Begin the transaction again from its first statement.
- **`libsql`** is what most programs have. It's written in Rust, and:
  - **Integers over 32 bits are sent as floats**, so one over 2^53 is rounded without an error. Pass it as text, `str(n)`: in an
    `INTEGER` column it's stored exactly. What it reads is exact.
  - `Connection.executescript` doesn't raise its errors. `db.cursor().executescript(…)` does.
  - Errors are `ValueError`s with SQLite's words in them, never `libsql.Error`.
  - It takes no named parameters, and its cursors can't be iterated: use `fetchall()`.
  - It keeps Python's global lock while it waits, so threads run one statement at a time, and one that waits for another thread's
    transaction waits in vain: of 4 threads with a transaction each, 3 failed. Use processes, started with `spawn`.
  - Within a transaction, read an answer to its end before the next statement. After an error that ended a transaction, connect
    again.

`libsql-client` is archived. `sqlalchemy-libsql` had its last release in May 2025 and stands on `libsql-experimental`, which
`libsql` replaced; it wasn't tried.
