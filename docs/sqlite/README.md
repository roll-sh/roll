# roll sqlite

Serverless SQLite: real SQLite (the public-domain library), as many small databases as you like, over
HTTP. A database is made in a moment, costs what it stores while nobody uses it, and can go back to
any moment of its last days.

It isn't on roll.sh yet: it waits for a security review of its own. A rolld of your own runs it.

```sh
roll sqlite create shop            # prints DATABASE_URL and DATABASE_AUTH_TOKEN
roll sqlite query shop "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT)"
roll sqlite query shop "INSERT INTO users (email) VALUES (?)" ada@example.com
roll sqlite branch shop try-it     # a copy, now or --at 2h; nothing is copied
roll sqlite restore shop --at 15m  # back to what it held then; undelete brings today's back
roll sqlite shell shop
```

- **Connecting**: any libSQL client (`@libsql/client`, Drizzle, Prisma's adapter, the Python and Go
  clients) with the URL and a token, or `curl` with plain JSON. [http-api.md](http-api.md) has the
  examples and the whole contract.
- **Agents**: roll's MCP server has it all as `sqlite_…` tools (docs/mcp.md): create, describe the
  schema, query, change, branch, restore, tokens.
- **roll apps and roll secrets**: a link gives a service `DATABASE_URL` and a `DATABASE_AUTH_TOKEN`
  of its own, which goes with the link.

## How it's put together

[docs/databases/README.md](../databases/README.md) is the design it shares with roll mysql. Its own
crates:

| Crate | What it does |
| --- | --- |
| `sqlite-store` | pages on object storage: layers, snapshots, branches, caches |
| `sqlite-worker` | SQLite in a confined process for one database |
| `sqlite-server` | the data API: libSQL's Hrana, `/query`, dump and import |
| `sqlite-control` | the catalog, tokens, `/v1/sqlite`, and the way to a database's owner |
| `tenant-control` | what it shares with roll mysql: the trash, branches, restore, usage, leases |

What `sqlite-control` decides:

- **A database is named by its id.** Two may have the same name, so nobody learns from an error that
  someone else has a name, and an agent never waits for one to be free.
- **Tokens** are 170 random bits, stored hashed, and looked up on every request: a revoked one is
  refused from the next request on. A request without a live token takes no lease and wakes nothing.
- **Deleting** moves a database to the trash for 7 days. One being made is in the trash until its
  data is stored, so what a crash leaves half made is purged like any deleted one.
- **Restoring in place** makes a branch of the moment and swaps the two databases' data in one
  transaction of the catalog. What it held before is a deleted database of its own.
- **Usage** is counted in memory for databases in use, and written once a minute for those only.

## On a fleet

A database is served by the node that holds its lease, `sqlite:db:<id>`. Any node takes a request and
forwards it there. The lease is taken by the first request that needs the data, and given back 30
seconds after the database closed. Two nodes that both believe they own one can't both commit
(docs/databases/README.md, "What must hold", 6).

## Tests

`pnpm test:sqlite`. The control plane's are in `sqlite-control/tests/api.rs`,
`tenant-control` tests what it shares.
