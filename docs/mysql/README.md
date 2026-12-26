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

## Tests

`pnpm test:mysql`. The control plane's are in `mysql-control/tests/api.rs`.
