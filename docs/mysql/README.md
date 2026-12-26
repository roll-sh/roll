# roll mysql

Serverless MySQL: an engine of roll's own in Rust that speaks MySQL 8.4's protocol and SQL. A database
is made in a moment, costs what it stores while nobody uses it, and can go back to any moment of its
last days.

It isn't on roll.sh yet: it waits for a security review of its own.

```sh
roll mysql create shop            # prints DATABASE_URL
mysql "$DATABASE_URL"             # any MySQL client
roll mysql query shop "SELECT COUNT(*) FROM users" --read-only
roll mysql branch shop try-it     # a copy, now or --at 2h; nothing is copied
roll mysql restore shop --at 15m  # back to what it held then; undelete brings today's back
```

- **Connecting**: any MySQL client or driver, over TLS. [http-api.md](http-api.md) has the examples
  and the whole contract.
- **Agents**: roll's MCP server has it all as `mysql_…` tools (docs/mcp.md).
- **roll apps and roll secrets**: a link gives a service a `DATABASE_URL` with a user of its own,
  which goes with the link.

## How it's put together

[docs/databases/README.md](../databases/README.md) is the design it shares with roll sqlite. Its own
crates:

| Crate | What it does |
| --- | --- |
| `kv-store` | an MVCC store on object storage, with InnoDB's locks |
| `mysql-parser`, `mysql-types` | MySQL's SQL and its values |
| `mysql-engine` | catalog, planner and executor |
| `mysql-proto`, `mysql-server` | the protocol, connections, and sessions asleep |
| `mysql-control` | the catalog, users, `/v1/mysql` |
| `tenant-control` | what it shares with roll sqlite: the trash, branches, restore, usage, leases |

What `mysql-control` decides:

- **Users live in roll's catalog, not in the database**, so that a wrong password is refused without
  waking it. `CREATE USER` and `GRANT` in SQL are errors that say so.
- **Passwords are roll's own**, 170 random bits. Only `SHA256(SHA256(password))` is kept, what
  `caching_sha2_password` checks a login with, so a lost one is replaced, never read.
- A branch starts with a user and password of its own and none of its parent's; a restore keeps
  today's users.
- Ids, the trash, restoring and usage are as [roll sqlite's](../sqlite/README.md#how-its-put-together).

## What a statement costs

`cargo run --release -p mysql-server --example bench`, on a shared 4 vCPU cloud machine with the client in the same
process and object storage in memory (26 December 2026). The machine is noisy: a ping alone was 70 µs in one run and
240 µs in another, so compare within a run, not between them.

| Medians of one run | Through the socket | In the engine alone |
| --- | --- | --- |
| `COM_PING` | 70 µs | |
| `SELECT 1 + 1` | 113 µs | 15 µs |
| a row by its primary key, of 100,000 | 188 µs (3,400/s) | 38 µs, 3 of them the parser |
| the same prepared | 193 µs | 39 µs: it is parsed and planned again each time |
| an insert, one connection | 52 ms (20/s) | |
| inserts, 64 connections | 52 ms (1,100/s) | |
| an insert, the log without its gap | 0.5 ms | 0.2 ms |

A point read's time goes mostly to the network: the server makes one read and one write per statement. Timed inside the
server in a slower run (430 to 590 µs a read), the statement took 65 to 70 µs, more than alone because the task has just
been woken, and the write of its answer 80 to 90 µs; the rest was the kernel and the client. An insert's time is the
log's: at most one upload every 50 ms, which all connections of the node share. Real object storage adds its own time to
write an object, which isn't in these numbers.

## Tests

`pnpm test:mysql`. The control plane's are in `mysql-control/tests/api.rs`.
