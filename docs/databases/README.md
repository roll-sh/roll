# roll sqlite and roll mysql: the design they share

Two serverless databases for people and their agents, on the same fleet as roll's other products:

- **roll sqlite**: real SQLite (the public-domain library), many small databases, over HTTP.
- **roll mysql**: an engine of roll's own in Rust that speaks MySQL 8.4's protocol and SQL.

Neither is on roll.sh yet (`ROLL_PRODUCTS` in `deploy/cloud/aws/roll-cloud.yaml` names neither): each
waits for a security review of its own.

## What must hold

1. **An idle database costs its stored bytes and nothing else.** No process, thread, timer, lease,
   memory or request to object storage exists for it on any node: a row in the catalog, objects in the
   bucket. Its files may stay in a node's bounded disk cache, evicted by use.
2. **An idle node makes no request to object storage** for these products.
3. **Writes cost by the node, not by the database.** Every database of both products on a node shares
   one log and so one upload; ten thousand databases that write now and then cost as one that does.
4. **An acknowledged commit is in object storage.** It survives the loss of the node and its disk.
5. **A woken database reads what the query needs**, not itself: at most three round trips to object
   storage in sequence before the first row of a point read, whatever the database's size.
6. **Two nodes that both believe they own a database can't both commit to it**, whatever their
   leases say. Storage decides (create-only log segments, compare-and-swapped manifests).
7. **Nothing a tenant sends sizes an allocation, runs without a bound, or reaches another tenant.**

Each has a test that measures it: "The budget" below.

### The budget

| What | Bound | Test |
| --- | --- | --- |
| 10,000 databases made, used once and idle | under 2 MB of memory over an empty node, no request to object storage in 60 s | `sqlite-control/tests/idle.rs`, `mysql-control/tests/idle.rs` |
| A connection of a sleeping mysql database | stays open, under 16 KB, and keeps nothing loaded | `mysql-server/tests/idle.rs` |
| First point read of a sleeping database | at most 3 sequential round trips, under 25 ms of our own time | the same files |
| Commits by 100 databases in one second | at most the uploads one busy database makes | `tenant-log/tests/cost.rs` |

## The layers

```text
 roll sqlite                                     roll mysql
 sqlite-control  /v1/sqlite, catalog, cluster    mysql-control  /v1/mysql, catalog, cluster
 sqlite-server   HTTP: Hrana (libSQL), /query    mysql-server   connections, routing, sessions asleep
 sqlite-worker   SQLite in a confined process    mysql-engine   catalog, binder, planner, executor
 sqlite-store    pages, layers, snapshots        mysql-parser · mysql-types · mysql-proto
        │                                        kv-store       MVCC LSM, InnoDB's locks
        └───────────────┬────────────────────────────┘
                    tenant-log      one log a node, manifests, fencing, branches, restore, GC
                    pg_storage::Objects            object storage (S3, or a directory)
```

- `tenant-control` is what the two control planes share: the catalog, the trash, branches, restore,
  usage and leases. It knows neither product: each is a `tenant_control::Engine` to it.
- `tenant-log` knows neither product: payloads and a manifest's `state` are bytes to it.
- A crate depends only on those under it. The two products don't depend on each other.
- No crate here depends on `pg-engine`: its store writes to local disk only (2026-12-26), and its
  own agents are changing it.

### tenant-log

A **tenant** is one database (`sqlite/<id>`, `mysql/<id>`). The node's one `Log` takes frames from
every open tenant, and uploads what came while the previous upload ran as one zstd segment,
create-only. There is no fixed interval: the first commit after a pause goes up at once, and
`min_gap` spaces uploads under load, which bounds their price whatever the traffic. A segment holds
about `flush_bytes`, filled by the tenants in turns, so one that loads much doesn't hold the others up.

```text
dblog/seg/<node>.<random>/<seq>.zst     segments: frames of many tenants, or a fence
dblog/idx/<node>.<random>/<seq>.zst     what 256 segments hold, by tenant
dblog/t/<tenant>/manifest.json          what the tenant is: state, frames after it, history, owner
dblog/t/<tenant>/o/…                    the product's own immutable objects (layers, SSTs)
dblog/t/<tenant>/h/…                    the log's own: frames and states kept for the tenant
dblog/t/<tenant>/b/<child>              a branch was made from it
```

- A manifest holds the product's `state` (opaque), `covered` (the log position `state` includes),
  the segments that hold later frames, and `refs`: every object it needs, a branch's parent's
  included. Garbage collection deletes only what no manifest's `refs` or segments name, after a
  quarantine.
- **Opening** a tenant swaps its manifest (compare-and-swap, the epoch goes up), fences it in the log
  its last owner wrote, and returns the frames after `covered`. A former owner's next manifest
  write or segment fails; what it hasn't acknowledged is an error to its clients, never a silent
  loss. The fence is an object at the log's next number that names the tenant: the old owner drops
  it and goes on in the same log with its others. The argument is in `tenant-log/src/lib.rs`.
- Opening one that was closed takes two round trips (its manifest, the swap). `Log::open_with` hands
  the state over after the first, for the product to start on the third.
- **Closing** writes a manifest that names no segment (frames `state` doesn't cover go into it up to
  32 KiB packed, into an object beyond), and forgets the tenant. **Advancing** does the same with the
  frames kept as history. So segments are needed by open tenants only, whatever the retention.
- **Branch and restore** copy a manifest at a position: no data is copied. History is kept for the
  tenant's retention.

### What a node gives away

roll sqlite's rule: **everything a client or a worker can make rolld hold is counted against one budget, by
whoever holds it, until it's let go; every wait has one deadline that nothing extends.** A budget
(`sqlite_worker::Budget`) has three bounds, for the node, an owner and a database. Over a bound the answer
is 503 `busy` with `Retry-After`, before anything runs. Nothing is kept for a database that holds nothing.

| Budget | Node | Owner | Database | Where |
| --- | ---: | ---: | ---: | --- |
| Bytes that clients sent: bodies, values, queued messages, stored SQL | 1 GiB | 128 MiB | 64 MiB | `sqlite_worker::Config::memory` |
| Bytes of answers, until the client has them, by how large the answer is: up to 256 KiB | 256 MiB | 64 MiB | 32 MiB | `answers[0]` |
| … up to 4 MiB | 256 MiB | 32 MiB | 16 MiB | `answers[1]` |
| … larger | 513 MiB (16) | 64 MiB (2) | 64 MiB (2) | `answers[2]` |
| Bytes between rolld and workers: pages, copies of SQL | 256 MiB | 64 MiB | 32 MiB | `moving` |
| Workers: databases in use | 512 | 64 | 4 (1 and those just ending) | `workers` |
| Requests being served, until their answer is read | 4,096 | 256 | 128 | `sqlite_server::Config::requests` |
| Streams of Hrana over HTTP, those between two requests too | 8,192 | 1,024 | 1,024 | `streams` |
| WebSockets | 50,000 | 5,000 | 5,000 | `sockets` |
| WebSockets that haven't said who they are | 2,000 | | | `strangers`: 16 KB each; one more ends the oldest |

- **A few owners don't fill a node.** The more an owner holds, the less of the node is open to them. Who holds
  more than a sixteenth of their share can fill it to one half, who holds more than a 256th to three quarters,
  and the last quarter is for the rest. If each takes all it gets, 4 owners end the room for those with more
  than 8 MiB of requests, 32 more for those with more than 512 KiB, and 512 more until a small request is
  refused (`a_few_owners_never_fill_a_node`).
- **An answer has room before it's made.** 256 KiB when its statement starts, or it's `busy` and nothing ran.
  Before it grows beyond that it waits in turn for room of the next size, no longer than the statement may run;
  without it only its own connection ends. Who waits holds only what is smaller, so nobody waits for each other:
  requests, then answers from small to large, then what moves.
- **One way in.** `sqlite_server::Intake::enter` gives a request its place, reads its body counted and in time,
  and keeps the place until the answer is read. The server's routes do the same by themselves; whatever reads a
  request before them, or serves these databases beside them, goes through it.
- **Tasks.** A worker has all its threads from its start, 37 of them: the filter that keeps a tenant's code from
  making threads can't let through only some, and one thread's right to make them is every thread's that shares its
  memory. So there are at most as many workers as three quarters of the tasks the system allows rolld make
  (the control groups' `pids.max`, `RLIMIT_NPROC`, the kernel's). 512 need 25,300; systemd's default for a
  service (`TasksMax`, 15 % of the kernel's) can be 4,915, which is 99. rolld says so in its log.

The owner is what `sqlite_server::Database::owner` and `Db::open_of` say, the same in both; without it each
database is its own.

| One of them | Bound |
| --- | --- |
| Request body, WebSocket message | 32 MiB, and its values and statements 24 MiB more in memory |
| Answer, its column names and errors counted | 32 MiB (`/query` cuts it short and says so), a row too |
| Queue of a WebSocket | 32 MiB and one message, then it isn't read |
| Worker (`Limits`) | 32 connections, SQLite's heap 128 MiB, page cache 32 MiB, a statement 4 MiB, a value 16 MiB, a transaction 4 GiB |

| Wait | Until |
| --- | --- |
| Hello on a WebSocket | 10 s after it opened |
| A request's body, or a WebSocket's message | 30 s after it began |
| A WebSocket that stored SQL and asks for nothing | 60 s, then it's closed. Others may be silent |
| A statement | 30 s; then it's told to stop, and 2 s later its worker is ended: a function that runs on in one step (a long LIKE) hears nothing else |
| All statements of a request, or a cursor | 120 s |
| The write lock in an interactive transaction | 5 s without a request, 30 s in all, within a request too |
| A write that waits for the one before it | 5 s |
| An answer that a client reads slowly | 30 s for a piece of 64 KiB, 120 s for all of it |
| Object storage's acknowledgement | 30 s, then the answer is that it isn't known |
| Import of SQL (it holds the write lock) | 5 min until its commit, which then runs to its end |
| Import of a SQLite file, a dump | 1 h |

A worker is never believed: rolld counts its rows as it decodes them and ends one that says more than
the answer may take, that commits for a read-only request, or that doesn't stop. What it says a request cost is
billed up to 1,000 rows for each microsecond the request took, more than SQLite can read. It can make no thread,
process, file or connection, and when the node's memory ends the kernel picks a worker, not rolld.
An imported SQLite file is looked at by SQLite in such a worker before it's committed (whole up to
256 MiB, its schema beyond).

### kv-store

One ordered map with versions for each mysql database: a memtable fed by the log, and immutable tables in
levels (`level 0` a run a flush, then one run a level, ten times as large each).

- **A version is a log position.** A commit is one frame; it takes effect in memory when it's in the
  log's queue, so that others can go on with the rows it had locked, and it's acknowledged, and seen by
  plain reads, when it's stored. A branch or restore at a position has exactly the commits up to it.
- **Small things live in the manifest**: tables up to 16 KiB, and the indexes of others while they fit in
  128 KiB. A small database is one object. Indexes that aren't there are fetched while the tenant is
  being taken over, so the first row takes three round trips (up to 64 tables, about 2 GB stored; one
  more beyond).
- **A transaction over 8 MiB** spills to sorted files on the node. At commit they are merged into
  tables and uploaded, the manifest refers to them (`Tenant::advance_kept`), and then a small frame
  names them.
- **Locks are InnoDB's**, in memory: `tests/locks/recorded.txt` is what a real 8.4.13 answered to
  66 scenarios, and the test compares. Known to differ: less is locked where InnoDB's locks come
  from deleted index entries (REPLACE, and gaps inherited from a rolled back insert).
- A transaction nobody uses for ten minutes is rolled back (`StoreOptions::tx_idle`): it would keep the
  database awake, and old versions of its rows.

### What a write costs

S3 Standard asks $0.005 per 1,000 PUTs and $0.0004 per 1,000 GETs (us-east-1). A node that commits
without a break uploads at most `1000 / min_gap` times a second; every commit of the gap shares it.
The products must report their requests to object storage (`Log::stats`), and the benchmarks print
dollars per million commits at 1, 100 and 10,000 active databases.

`cargo run -p tenant-log --example cost`, on a modelled S3 (25 ms ± 10 a request, virtual time, so
without the CPU's part; 2026-12-26):

| databases | each commits every | commits/s | p50 | p99 | uploads/s | $ a million commits |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | at once | 20 | 50 ms | 63 ms | 20.1 | 5.01 |
| 1 | 10 s | 0.1 | 24 ms | 31 ms | 0.1 | 5.00 |
| 100 | at once | 2,005 | 50 ms | 63 ms | 20.1 | 0.050 |
| 100 | 10 s | 10 | 30 ms | 76 ms | 9.1 | 4.53 |
| 10,000 | 1 s | 9,550 | 50 ms | 79 ms | 20.1 | 0.011 |
| 10,000 | 60 s | 170 | 50 ms | 79 ms | 20.1 | 0.59 |

A wake for one commit and back to sleep is three PUTs and a GET: $15.40 a million. 2,000 databases taken from a node
that died at once take 127 ms and share one fence. If 2 in 100 uploads take 250 ms, p99 is about
165 ms: a slow segment is sent a second time after 100 ms (277 ms without).

## Rules for the code

- Rust edition 2024; dependencies in the root `Cargo.toml`; crypto from `roll-crypto`, TLS providers
  from `roll_tls::provider`. No `cargo fmt`: match the lines around you.
- MySQL and MariaDB are GPL: **nobody reads their source** (server, clients, tests, `sql_yacc.yy`),
  also not from memory. Behaviour comes from the reference manual and from asking a real server
  (8.4.13). SQLite is in the public domain. libSQL and Turso are MIT; mvSQLite is Apache-2.0.
- Unsupported SQL is an error that says so, never a wrong answer.
- Every length or count from a peer is bounded by the bytes present.
- Tests: one for each behaviour people rely on; answers compared with the real SQLite or MySQL.

## What it costs, and proposed prices

**The prices are proposed, not decided.** They are `tenant_control::PRICING`, and every answer that
carries them says `"proposed": true`. Nothing is billed yet: the products count usage by database and
day, and don't report it to billing.

| | Proposed | What roll pays for it (us-east-1, list) |
| --- | --- | --- |
| Storage | $0.25 per GB-month | S3 Standard $0.023 per GB-month |
| Rows written | $1.00 per million | the log's uploads, and merging |
| Rows read | $0.001 per million | CPU, and reads that miss the caches |

- **Storage.** A GB of data is more than a GB stored: its history, and layers not merged yet. At twice
  the data, a GB costs roll $0.046 a month, so the price covers it 5 times.
- **Rows written.** Uploads are shared by the node, at most `1000 / min_gap` = 20 a second, so a node
  that commits without a break pays 20 × 3,600 × 730 × $0.005 / 1,000 = **$263 a month**, whatever
  the traffic. 100 rows a second across all its databases (263 million a month) bring that in.
- **What loses money** is one database alone on a node that commits one row at a time, slower than the
  gap: a commit is then an upload of its own, $5.00 per million for $1.00. At most it loses 80% of the
  $263 above. If that turns out to be common, count a commit as at least 5 rows written.
- **Waking** a database is 2 writes of its manifest, one upload of the log and about 4 reads:
  3 × $0.005 / 1,000 + 4 × $0.0004 / 1,000 = $0.0166 per thousand. Not charged. One woken every
  minute of a month costs $0.73, which is why a free database needs a limit on wakes before it's
  offered.
- **Rows read.** A core that scans a million rows a second costs about $0.04 an hour, $0.000011 per
  million; the rest is for reads from object storage: at 100 rows a block, a million rows read one
  block at a time is 10,000 GETs, $0.004. That case costs more than its price. Caches and scans in
  order (many blocks a request) are what keep it rare; it has to be measured before the price is
  decided.

This is arithmetic from the design. `tenant-log`'s cost example prints what is really uploaded.
