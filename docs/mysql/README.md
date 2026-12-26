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

## Views and stored programs

Views, triggers, procedures and functions are made and run as MySQL does it, and are kept as text beside the
settings they were made with (`sql_mode`, character sets, their own database). They run with those, whoever
uses them.

- **A view** whose rows are its tables' rows becomes part of the query: an index serves a condition on it, and
  rows are changed through it, `WITH CHECK OPTION` checked on each. Any other view is a query of its own.
- **Triggers and functions** are part of the statement that runs them, and can't end its transaction. A
  procedure's statements are the session's own.
- `KILL QUERY` ends a program between any two steps, and no handler catches that. At most 300 programs run
  inside each other.
- **What a user may do doesn't change inside a program**: `SQL SECURITY DEFINER` only decides `CURRENT_USER()`.
  A user who only reads writes nothing through one, and can't `CALL`.

What differs from MySQL:

- **Events are kept and shown, and never run.** `CREATE EVENT` needs `DISABLE`: a schedule would have to wake a
  sleeping database, so an enabled one is an error that says so.
- `?` for an OUT parameter is an error in a prepared
  `CALL`; use `@variables`.
- An INSERT through a join view `WITH CHECK OPTION` is an error.

In a release build on the machine below, a trigger that sets a column adds about 10 µs to a row, a function call
takes 17 µs, and a turn of a `WHILE` loop with one `SET` 17 µs.

## Moving a database in and out

A dump loads as it is, with the `mysql` client; nothing in it has to be edited:

```sh
mysqldump --single-transaction --routines --events --triggers --databases shop > shop.sql   # where it is now
mysql "$DATABASE_URL" < shop.sql                                                             # here
```

`mysqldump` of 5.7, 8.0 and 8.4, MariaDB's `mariadb-dump`, phpMyAdmin's export and mydumper's files are loaded by
`crates/mysql-engine/tests/dumps.rs`, and what is there then is compared with the real MySQL 8.4.13 after the same
dump. What such files say that is a server's own matter is taken and changes nothing:

- **`SET sql_log_bin`, `gtid_purged`, `gtid_next`**: there is no binary log. They keep their own values.
- **`DEFINER=…`** needs no such user here, and gives nobody more rights than they have.
- **`ENGINE=MyISAM`**, `DISABLE KEYS` and the like: every table is the one kind there is.
- **An enabled event** of a dump is kept as `DISABLED`, with a warning: see above.
- **MariaDB's own**: its `uca1400` collations become MySQL's `0900` ones, and the values it writes for generated
  columns are compared with what is computed. Its first line, about a sandbox mode, is for its own client: other
  `mysql` clients may stop at it, so leave it out (`tail -n +2`).

**A file of rows** (CSV, `mysqldump --tab`, `mysqlimport --local`) goes in with `LOAD DATA LOCAL INFILE`, in one
transaction: `mysql --local-infile=1`, or the driver's own switch for it. As in MySQL, LOCAL takes a value that
doesn't fit or a duplicate with a warning, as `INSERT IGNORE` does; read `SHOW WARNINGS`. There are no files on the
server: `LOAD DATA` without LOCAL and `SELECT … INTO OUTFILE` are errors.

**When the connection drops**, the client says at which line (`ERROR 2013 … at line 188`). Every statement before
that line is there; the one on it is there whole or not at all. Loading the same file again from its start is always
right, because a dump drops each table before it makes it.

The other way, `mysqldump`, `mariadb-dump` and `mydumper` dump from here as from any server, and
`crates/mysql-engine/tests/dumps/out.sh` loads what they made into the real MySQL and asks both the same questions.

## Partitions

`PARTITION BY` RANGE, LIST, HASH, KEY and their COLUMNS and LINEAR forms, partitions within partitions, and ALTER
TABLE's changes of them work as MySQL's. A partition is the first part of every key of its table, so that:

- a query reads only the partitions its conditions leave, in the table and in every index;
- `DROP`, `TRUNCATE PARTITION` and dropping a table cost the same whatever is in them; `ADD` and `COALESCE PARTITION`
  of a HASH or KEY table write all of its rows again, as does `REORGANIZE` those of its partitions, and `EXCHANGE
  PARTITION` those of both sides;
- a partitioned table has no foreign keys and no FULLTEXT index, as in MySQL.

`REORGANIZE PARTITION` of a LIST table that leaves out a value some row has is an error; MySQL drops such rows and says
nothing. KEY has a hash of its own: which partition a row is in may be another than in MySQL. Answers don't depend on it, but
`SELECT … PARTITION (p0)` of a KEY table does.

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
