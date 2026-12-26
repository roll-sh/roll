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
| Commits by 100 busy databases in one second (after the first two of a wake) | at most the uploads one busy database makes | `tenant-log/tests/cost.rs` |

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
The gap holds on average: a node that was quiet has up to 5,000 uploads to spare, 2,500 of them for one
tenant, and spends them only when everybody who was in the last upload waits again, since then
waiting gathers nobody. So a client that commits row after row goes at the speed of storage for a while.

```text
dblog/seg/<node>.<random>/<seq>.zst     segments: frames of many tenants, or a fence
dblog/idx/<node>.<random>/<seq>.zst     what 256 segments hold, by tenant
dblog/t/<tenant>/manifest.json          what the tenant is: state, frames after it, history, owner
dblog/t/<tenant>/o/…                    the product's own immutable objects (layers, SSTs)
dblog/t/<tenant>/h/…                    the log's own: frames and states kept for the tenant
dblog/t/<tenant>/b/<child>              a branch was made from it
```

- A manifest holds the product's `state` (opaque), `covered` (the log position `state` includes),
  the frames after it, what history keeps, and which log may hold more, if any. Every write of it is
  a compare-and-swap, and that alone decides who may commit.
- **Opening** a tenant that sleeps reads its manifest and writes nothing. The handle is a reader
  until its first write makes it the owner, or fails because another node wrote first. **Its answers
  are only as current as the node's lease: the product answers, reads and commits alike, only while
  it still holds it** (`tenant-control/src/cluster.rs`). `Log::fence` takes a tenant from whoever has
  it without a lease to go by.
- **The first two commits of a wake** are written into the manifest, one PUT each; from the third on
  the manifest names the node's log and frames go there. A tenant of a dead node whose manifest names
  a log is fenced in it: an object at the log's next number names the tenant, the old owner drops it
  if it still lives, and goes on in the same log with its others. The argument is in
  `tenant-log/src/lib.rs`.
- **Closing** writes nothing if the manifest has everything and names no log (`Tenant::rests`).
  Otherwise it takes the log's name out, with the frames `state` doesn't cover in the manifest up to
  32 KiB packed, or in an object. **Advancing** does the same with the frames kept as history. So
  segments are needed by open tenants only, whatever the retention.
- **Garbage collection** reads notes: who stops needing an object says so in the log first. A pass
  looks at tenants that changed or are open, never at those that sleep.
- **Branch and restore** copy a manifest at a position: no data is copied. History is kept for the
  tenant's retention.

### What a node gives away

roll sqlite's rule: **everything a client or a worker can make rolld hold is counted against one budget, by
whoever holds it, until it's let go; every wait has one deadline that nothing extends.** A budget
(`sqlite_worker::Budget`) has three bounds, so that neither one database nor one owner with many of
them takes what others need. Over a bound the answer is 503 `busy` with `Retry-After`, before anything
runs. Nothing is kept for a database that holds nothing.

| Budget | Node | Owner | Database | Where |
| --- | ---: | ---: | ---: | --- |
| Bytes in rolld: bodies, values, queued messages, rows, answers not read yet | 1 GiB | 512 MiB | 256 MiB | `sqlite_worker::Config::memory` |
| Workers: databases in use | 512 | 128 | 4 (1 and those just ending) | `sqlite_worker::Config::workers` |
| Requests being served | 1,024 | 256 | 128 | `sqlite_server::Config::requests` |
| Streams of Hrana over HTTP, those between two requests too | 8,192 | 2,048 | 1,024 | `streams` |
| WebSockets | 50,000 | 10,000 | 5,000 | `sockets` |
| WebSockets that haven't said who they are | 2,000 | | | `strangers`: 16 KB each |

The owner is what `sqlite_server::Database::owner` and `Db::open_of` say, the same in both; without it each database is its
own.

| One of them | Bound |
| --- | --- |
| Request body, WebSocket message | 32 MiB, of which values take at most 64 MiB in memory |
| Answer, its column names and errors counted | 32 MiB (`/query` cuts it short and says so); a row 48 MiB |
| Queue of a WebSocket | 32 MiB and one message, then it isn't read |
| Worker (`Limits`) | 32 connections, SQLite's heap 128 MiB, page cache 32 MiB, a statement 4 MiB, a value 16 MiB, a transaction 4 GiB |

| Wait | Until |
| --- | --- |
| Hello on a WebSocket | 10 s after it opened |
| A request's body, or a WebSocket's message | 30 s after it began |
| A statement | 30 s; then it's told to stop, and 2 s later its worker is ended: a function that runs on in one step (a long LIKE) hears nothing else |
| All statements of a request, or a cursor | 120 s |
| The write lock in an interactive transaction | 5 s without a request, 30 s in all, within a request too |
| A write that waits for the one before it | 5 s |
| A piece of an answer that a client doesn't read | 30 s |
| Object storage's acknowledgement | 30 s, then the answer is that it isn't known |
| Import of SQL (it holds the write lock) | 5 min |
| Import of a SQLite file, a dump | 1 h |

A worker is never believed: rolld counts its rows as it decodes them and ends one that says more than
the answer may take, that commits for a read-only request, or that doesn't stop. It can make no thread,
process, file or connection, and when the node's memory ends the kernel picks a worker, not rolld.
An imported SQLite file is looked at by SQLite in such a worker before it's committed (whole up to
256 MiB, its schema beyond).

### kv-store

One ordered map with versions for each mysql database: a memtable fed by the log, and immutable tables in
levels (`level 0` a run a flush, then one run a level, ten times as large each).

- **A version is a log position.** A commit is one frame; it takes effect in memory when it's in the
  log's queue, and its locks go then, so that a contended row isn't held for an upload. A branch or
  restore at a position has exactly the commits up to it.
- **What a transaction may know of before it's stored**: a plain read sees what is stored, and what the
  transaction was let to by a lock. Whatever ends a transaction (COMMIT, ROLLBACK, the error of a
  deadlock) is answered when all it saw is stored; its own commit comes after that in the log
  anyway. So a client is never told of a row, or of its absence, that a crash could take back,
  except in the middle of a transaction that the crash ends too.
- **Tables a job works on are its alone** (`Tree::claimed`), chosen and claimed in one step. A dropped
  range is forgotten when no table, claimed ones included, may still have its rows.
- **Small things live in the manifest**: tables up to 16 KiB, and the indexes of others while they fit in
  128 KiB. A small database is one object. Indexes that aren't there are fetched while the tenant is
  being taken over, so the first row takes three round trips (up to 64 tables, about 2 GB stored; one
  more beyond).
- **A transaction over 8 MiB** spills to sorted files on the node. At commit they are merged into
  tables and uploaded, the manifest refers to them (`Tenant::advance_kept`), and then a small frame
  names them.
- **Locks are InnoDB's**, in memory: `tests/locks/recorded.txt` is what a real 8.4.13 answered to
  84 scenarios, and the test compares. Known to differ: less is locked where InnoDB's locks come
  from deleted index entries (REPLACE, and gaps inherited from a rolled back insert).
  A scan reads, and then locks: the step that gives a lock checks again that nobody has written or
  committed anything where the scan found nothing (`Ask::relies_on`).
- A transaction nobody uses for ten minutes is rolled back (`StoreOptions::tx_idle`): it would keep the
  database awake, and old versions of its rows.

### What a write costs

S3 Standard asks $0.005 per 1,000 PUTs and $0.0004 per 1,000 GETs (us-east-1). A node that commits
without a break uploads at most `1000 / min_gap` times a second; every commit of the gap shares it.

The most a node can spend on its log, whatever its tenants do, with `min_gap` at 50 ms:

| In | Uploads | |
| --- | ---: | ---: |
| an hour | 72,000 and the 5,000 to spare | $0.39 |
| a month (30 days) | 51,840,000 and the 5,000 | $259.23 |

Not in that, because they go by what tenants do and not by time: one upload for every 4 MB when more
than that waits (`flush_bytes`: $1.31 for a TB), the manifest once or twice in a wake that commits,
again when it enters and leaves the log and with every state, and the products' own objects.

One tenant that writes for hours keeps the node from getting its uploads back, but never takes the
last 2,500: whoever comes then still has a full share. Two such tenants at once do take them all. The
others are then gathered every 50 ms, as everybody was before, until one of the two pauses: a node
gets back 20 uploads for every second that nobody uploads.

The products must report their requests to object storage (`Log::stats`), and the benchmarks print
dollars per million commits at 1, 100 and 10,000 active databases.

`cargo run -p tenant-log --example cost`, on a modelled S3 (25 ms ± 10 a request, virtual time, so
without the CPU's part; 2026-12-26). What one wake costs, alone on its node:

| A database wakes, … and sleeps | $ a million | PUTs |
| --- | ---: | ---: |
| reads | 0.40 | 0 |
| commits once | 5.40 | 1 |
| commits twice, one after the other | 10.40 | 2 |
| three times | 20.40 | 4 |
| five times | 30.40 | 6 |
| twenty times | 105.40 | 21 |

From the third commit on they go through the node's log, which on a busy node all databases share.
Databases that stay awake:

| databases | each commits every | commits/s | p50 | p99 | uploads/s | $ a million commits |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | at once | 20 | 50 ms | 63 ms | 20.1 | 5.01 |
| 1 | 10 s | 0.1 | 24 ms | 31 ms | 0.1 | 5.00 |
| 100 | at once | 2,005 | 50 ms | 63 ms | 20.1 | 0.050 |
| 100 | 10 s | 10 | 31 ms | 77 ms | 8.8 | 4.43 |
| 10,000 | 1 s | 9,536 | 50 ms | 79 ms | 20.1 | 0.011 |
| 10,000 | 60 s | 171 | 51 ms | 79 ms | 20.1 | 0.59 |

One client that waits for each commit: 100 in 2.6 s, 500 in 13 s, 5,000 in 238 s (a tenant's share
lasts for about 500; from then on 20 a second).

500 databases taken from a node that died take 148 ms: a read and a swap each, and one fence for
all. If 2 in 100 uploads take 250 ms, p99 is about 165 ms: a slow one is sent a second time after
100 ms (277 ms without). Faster storage for the log: [express-log.md](express-log.md).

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
