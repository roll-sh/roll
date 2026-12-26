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

- `tenant-log` knows neither product: payloads and a manifest's `state` are bytes to it.
- A crate depends only on those under it. The two products don't depend on each other.
- No crate here depends on `pg-engine`: its store writes to local disk only (2026-12-26), and its
  own agents are changing it.

### tenant-log

A **tenant** is one database (`sqlite/<id>`, `mysql/<id>`). The node's one `Log` takes frames from
every open tenant, and uploads what came while the previous upload ran as one zstd segment,
create-only. There is no fixed interval: the first commit after a pause goes up at once, and
`min_gap` spaces uploads under load, which bounds their price whatever the traffic.

```text
dblog/seg/<node>.<random>/<seq>.zst     segments: frames of many tenants
dblog/t/<tenant>/manifest.json          what the tenant is: state, segments after it, fence
dblog/t/<tenant>/o/…                    the product's own immutable objects (layers, SSTs)
```

- A manifest holds the product's `state` (opaque), `covered` (the log position `state` includes),
  the segments that hold later frames, and `refs`: every object it needs, a branch's parent's
  included. Garbage collection deletes only what no manifest's `refs` or segments name, after a
  quarantine.
- **Opening** a tenant swaps its manifest (compare-and-swap, `fence + 1`), fences the log its last
  owner wrote, and returns the frames after `covered`. A former owner's next manifest write or
  segment fails; what it hasn't acknowledged is an error to its clients, never a silent loss.
- **Closing** writes a manifest whose log is empty or short, and forgets the tenant.
- **Branch and restore** copy a manifest at a position: no data is copied. History is kept for the
  tenant's retention.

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

## Rules for the code

- Rust edition 2024; dependencies in the root `Cargo.toml`; crypto from `roll-crypto`, TLS providers
  from `roll_tls::provider`. No `cargo fmt`: match the lines around you.
- MySQL and MariaDB are GPL: **nobody reads their source** (server, clients, tests, `sql_yacc.yy`),
  also not from memory. Behaviour comes from the reference manual and from asking a real server
  (8.4.13). SQLite is in the public domain. libSQL and Turso are MIT; mvSQLite is Apache-2.0.
- Unsupported SQL is an error that says so, never a wrong answer.
- Every length or count from a peer is bounded by the bytes present.
- Tests: one for each behaviour people rely on; answers compared with the real SQLite or MySQL.
