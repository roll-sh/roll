# roll sqlite

Serverless SQLite: real SQLite (the public-domain library), as many small databases as you like, over
HTTP. A database is made in a moment, costs what it stores while nobody uses it, and can go back to
any moment of its last days.

It isn't on roll.sh yet: it waits for a security review of its own. A rolld of your own runs it when
`ROLL_PRODUCTS` names `sqlite`: no other setting starts it.

```sh
roll sqlite create shop            # prints DATABASE_URL and DATABASE_AUTH_TOKEN
roll sqlite query shop "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT)"
roll sqlite query shop "INSERT INTO users (email) VALUES (?)" ada@example.com
roll sqlite branch shop try-it     # a copy, now or --at 2h; nothing is copied
roll sqlite restore shop --at 15m  # back to what it held then; undelete brings today's back
roll sqlite shell shop
```

- **Connecting**: a libSQL client (`@libsql/client`, Drizzle, Prisma's adapter, Go's) with the URL and a
  token, or `curl` with plain JSON. [clients.md](clients.md) has what each client needs, and
  [http-api.md](http-api.md) the whole contract.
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
  A WebSocket's opening handshake may come without one, since libSQL's clients say it in their first message. It
  takes nothing that counts for the database or its account, but does take the database's lease.
- **Deleting** moves a database to the trash for 7 days. One being made is in the trash until its
  data is stored, so what a crash leaves half made is purged like any deleted one.
- **Restoring in place** makes a branch of the moment and swaps the two databases' data in one
  transaction of the catalog. What it held before is a deleted database of its own.
- **Usage** is counted in memory for databases in use, and written once a minute for those only. A
  node that crashes takes what it hadn't written with it: up to a minute of rows and queries that
  nobody is billed for. (What was committed is safe: it was stored before it was acknowledged.)
- **Going to sleep** happens in steps, so that what costs most goes first
  (`sqlite-control/src/engine.rs`):

  | After the last request | What goes | What it held, and what a request pays then |
  | --- | --- | --- |
  | 3 s (`PROCESS_IDLE`) | the database's process | SQLite's memory; another process is forked |
  | 10 s (`IDLE`), and once its layers are merged | the open store | its caches and place in memory; a wake-up from object storage |
  | 10 s after the node last started a process (`warm`) | the process they are forked from | a few MB a node; rolld starts it again |

  A node merges the layers of a few databases at a time, so when a hundred fall asleep together the
  last ones' stores stay open longer. Their processes don't wait for that.

## On a fleet

A database is served by the node that holds its lease, `sqlite:db:<id>`. Any node takes a request and
forwards it there. The lease is taken by the first request that needs the data, and given back 30
seconds after the database closed. Two nodes that both believe they own one can't both commit
(docs/databases/README.md, "What must hold", 6).

## Tests

`pnpm test:sqlite`. The control plane's are in `sqlite-control/tests/api.rs`, what holds whichever
way a request comes in, on two nodes, is in its `ways.rs`, other people's clients are in
`sqlite-server/tests/clients.rs`, and `tenant-control` tests what it shares.
