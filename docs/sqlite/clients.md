# Clients of roll sqlite

Any client that speaks libSQL's remote protocol connects with a database's URL and a token
([http-api.md](http-api.md), "Connecting"). These are tried on every change, each with a program that does what applications do:
migrations, transactions, blobs, 64-bit integers, errors, many requests at once
(`crates/sqlite-server/tests/clients.rs`, `pnpm test:sqlite`). Others, such as the Python client, weren't tried.

| Client | Version tried | Over |
| --- | --- | --- |
| `@libsql/client` | 0.18.0 | HTTP and WebSocket |
| Drizzle (`drizzle-orm/libsql`) | 0.45.4 | HTTP and WebSocket |
| Prisma (`@prisma/adapter-libsql`) | 7.10.1 | HTTP |
| Go: `github.com/tursodatabase/libsql-client-go/libsql` | `v0.0.0-20260528064733-9d5d30a29a60` | HTTP |

What holds for all of them:

- **Transactions**: one that reads and then writes begins as a writer (`BEGIN IMMEDIATE`; `"write"` in JavaScript). A plain
  `BEGIN` takes the write lock at its first write, which is `SQLITE_BUSY` if somebody wrote since it read. A transaction that
  is left alone is rolled back, after 5 seconds if it has the write lock and 10 if not, and its next statement says that its
  stream isn't there any more.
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
