# roll sqlite and roll mysql: the design they share

Two serverless databases for people and their agents, on the same fleet as roll's other products:

- **roll sqlite**: real SQLite (the public-domain library), many small databases, over HTTP.
- **roll mysql**: an engine of roll's own in Rust that speaks MySQL 8.4's protocol and SQL.

**Neither is released.** A rolld runs one only when `ROLL_PRODUCTS` names it, unlike every other product
(`Product::UNRELEASED` in `crates/rolld/src/products.rs`), and a node without them binds, makes, asks and
times nothing for them. What to settle before that changes: [switching-on.md](switching-on.md).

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

**Measured for roll sqlite** (2026-12-26, a 4 vCPU cloud machine under gVisor, object storage in a
local directory). `ROLL_IDLE_DATABASES=10000 ROLL_IDLE_SECONDS=60` with `sqlite-control/tests/idle.rs`
counts every byte the process allocated, and every request to object storage:

| Databases made, used once and asleep | Bytes still held | Requests to object storage in 60 s |
| ---: | ---: | ---: |
| 1,000 | 2,333 to 3,608 (three runs) | none in 5 s |
| 10,000 | 19,156 | none |

What is left doesn't belong to a database: the rooms of the log's map of open databases and of the
catalog's prepared statements, which depend on how many were open at once. `ROLL_IDLE_WHO=1` lists who
allocated what is held.

A whole rolld (the `fleet` build, roll sqlite and roll mysql on) that had 10,000 roll sqlite databases,
beside one started at the same time that never had any, from 100 s after the last one was used:

| | never had one | had 10,000 |
| --- | ---: | ---: |
| Resident memory, at the start | 611 MB | 604 MB |
| Resident memory, asleep | 606 MB | 614 MB |
| Processor time in 60 s | 1.3 s | 1.5 s |
| Child processes | 0 | 0 |

The same with 200 databases: 12 MB more, and 0.9 s against 1.2 s. So both differences are the two
processes' own, not the databases'. (The processor time is the rest of rolld's: a node of only roll
sqlite takes 10 ms in 60 s, and after 3,000 databases none from the tenth second on.) The first answer of
one that slept took 205 ms (the median of 20, worst 1.7 s), a process for its SQLite included; what
object storage adds is in [sqlite-pages.md](sqlite-pages.md).

**Measured for roll mysql** (2026-12-27, the same machine), whose clients hold connections open for days.
`mysql-control/tests/idle.rs` with 10,000 databases, 1,000 connections and 60 s, the clients in a process of
their own:

| | Bytes held | Requests to object storage in 60 s | Processor time in 60 s |
| --- | ---: | ---: | ---: |
| 10,000 databases made, used once and asleep | 8,917 | none | 40 ms |
| and 1,000 connections open and idle, each to a database of its own | 6,848 a connection | none | 20 ms |
| 1,000 connections closed again (1,200 databases) | 3,751 | | |

Nothing is loaded for an open connection. On a node of a cluster no lease is held either, 30 to 40 s after the
last use; 3,000 databases left 2,643 bytes there. A client with `autocommit = 0` that reads once and forgets
its transaction keeps its database loaded until the limit (`StoreOptions::tx_idle`, 10 minutes), then it sleeps,
and the client's next statement runs without an error.

A whole rolld with 10,000 roll mysql databases, beside one that never had any:

| | never had one | had 10,000 | with 1,000 connections open |
| --- | ---: | ---: | ---: |
| Resident memory | 606 MB | 611 MB | 624 MB (the other 606) |
| Processor time in 60 s | 2.9 s | 3.3 s | 1.8 s (the other 2.2) |
| Databases loaded | | 0 | 0, from 15 s after their last statement |

100 clients that forgot a transaction there: 100 databases loaded a minute later, none 639 s after they read.

**The first answer after sleep**, from that rolld, object storage in a local directory (median of 20, worst):

| | median | worst |
| --- | ---: | ---: |
| roll mysql, an open connection | 11 ms | 68 ms |
| roll mysql, a new connection (four rounds) | 8 to 22 ms | 2.6 s |
| roll mysql, the console | 15 ms | 170 ms |
| roll sqlite, the console | 170 ms | 373 ms |

roll sqlite's is gVisor's price for starting a process ("Where roll sqlite's first answer goes", below). One more round of 20 new connections to roll mysql, the first after
10,000 databases, had a median of 202 ms; it didn't come back.

### Where roll sqlite's first answer goes

2026-12-27, `SELECT a FROM t` over the console for a database that slept, medians. On Linux: the dev server's own
kernel, 4 CPUs of it in a systemd unit, with a load of about 50 beside it. On gVisor: a cloud machine for builds.

| a whole rolld (`fleet` build) | Linux | gVisor |
| --- | ---: | ---: |
| with a nursery (a database was started in the last 10 s) | 5.4 ms | 75 ms |
| without one | 29 ms | 264 ms |
| roll mysql, for comparison | 1.6 ms | 15 ms |
| roll sqlite, once awake | 0.7 ms | |

Step by step, in a small test program (its nursery starts faster than rolld's), with a nursery:

| | Linux | gVisor |
| --- | ---: | ---: |
| the catalog's row | 0.1 ms | 0.7 ms |
| the manifest, and the store open (the first pages come with it) | 0.3 ms | 1.4 ms |
| the worker forked | 0.4 ms | 9 ms |
| **its 36 threads made** | **1.8 ms** | **31 ms** |
| seccomp | 0.3 ms | 1.1 ms |
| SQLite open, set up, its first page | 0.6 ms | 5 ms |
| the statement, a page, the answer | 0.2 ms | 4 ms |
| all | 3.9 ms | 56 ms |

Without a nursery about 7.5 ms come before that on Linux (95 ms on gVisor): the program starts, and tries out a
worker, threads and all, before it says that it's ready. No lease is in these: the node was alone. Object
storage was a local directory.

What would shorten it, none of it built. On Linux the nursery holds about 16 MB, and a worker that served a query 2.6 MB.

- **A worker ready ahead, while there is a nursery.** Workers are nobody's until rolld names a database, after all of
  the above but SQLite's part. It would save about 2.5 ms of the 3.9 for at most 2.6 MB, and nothing would be there on
  an idle node: it goes with the nursery.
- **The same on an idle node** would save most of the 29 ms, for two processes and about 18 MB for good. That breaks
  "What must hold", 1.
- **The worker that was tried out becomes the first one**, instead of ending: one fork and 36 threads less without a nursery.
- **Fewer threads**: they're half of a start. They are all made before seccomp, one for each connection allowed (32) and four.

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
The gap holds on average: a node that was quiet has up to 500 uploads to spare, 250 of them for one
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
- **A database that closes asks the catalog nothing**: its clients wait meanwhile. It weighs what it stores by the history it is to
  keep (`Tenant::keeps`), which it's told when it opens, by every look at the catalog's row, and at once by whoever changes it on
  its node. A change on another node it hears within a minute; one that closes before that is weighed again at its next close.
- **Databases that are opened at the same time share their questions to the catalog** (`tenant-control/src/together.rs`), as all do that a
  node takes over: one for their rows, and one for what their accounts may do, while storage is read. Who pays was asked for by the
  client's login or waking. An opening waits two seconds at most for what its account may do (`Control::room_soon`): then it goes by what
  was said last of it, and the answer holds as soon as it's there.
- **A node that takes a database over claims it** (`Log::open_claiming`): one write of the manifest, after
  which it's the node before that is refused, not this one. It does so unless nobody had the database, so an
  ordinary wake still writes nothing.
  **"Nobody had it" is said by the lease** (`Guard::unheld`): there was none when this node took it, which means that the
  node before had closed the database and given it up. A lease that was handed over says less, as the old holder closes
  only after it lost it. So does one that ran out, and one whose taking wasn't answered. The first open that
  succeeded settles it for as long as the node keeps the lease; a close that failed unsettles it again. Such a
  lease is given back only after 10 minutes without use, not 30 seconds (`tenant-control/src/cluster.rs` has why).
  A claim isn't absolute: a node that stands still in the middle of an open can still claim after its lease ran out, and
  throw the rightful owner out once. No acknowledged commit is lost, and the owner claims again at its next open.
  Without a cluster nothing is claimed. If roll runs on a single node that is killed and started again at
  once, no acknowledged commit is lost, but one whose client got no answer, or `uncertain`, can appear a
  moment after a read that didn't show it.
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
  What it can't be sure of it leaves alone: [garbage.md](garbage.md) is for whoever hears of that.
- **Branch and restore** copy a manifest at a position: no data is copied. What the log has between that manifest and the moment is put in
  order by the first open, which the control plane does itself in the background (`tenant-control/src/restoring.rs`): the catalog has a
  mark for it, written with the swap or the branch, that any open takes away and every node looks for every ten seconds. History is kept for the
  tenant's retention.
- **History costs about what was written, not what merges rewrote.** It has the whole log, and states to begin from. Each state keeps the
  objects it's made of, up to all of them, as a product may have made them all anew since. So a state only stays once the log since the last
  one takes half as much as the state does, and is at least 32 MB (unpacked) or a 64th of all: then all but the oldest hold at most twice what was
  written. What a large commit wrote beside the log counts like log, and stays with the last state for whoever replays that commit
  (`Tenant::advance_ahead`). So it does if the commit then never came, as a client went away or a node died in the middle of it: these objects are
  history for as long as that state is, and no leak. At the latest a state stays
  - after 512 MB of log (roll mysql) or 128 MB (roll sqlite, `Tenant::replays_at_most`): that is the most that going back to a moment replays,
    about half a minute and, for small changes all over a large database, three quarters of one;
  - once the last one is older than the history goes back. So what was deleted is gone for good after twice that at most.

  Going back replays that log when the branch is first opened, and writes tables or layers as it goes: only a few times what a flush takes is
  in memory. A takeover begins at the newest state and replays little, as ever.

### What a node gives away

The rule of both products: **everything a client or a worker can make rolld hold is counted against one budget, by
whoever holds it, until it's let go; every wait has one deadline that nothing extends**, but a statement's time by what it waited for its turn (below). A budget
(crate `budget`) has three bounds, for the node, an owner and a database. Over a bound roll sqlite's answer
is 503 `busy` with `Retry-After`, before anything runs; roll mysql's budgets and errors are in
[docs/mysql](../mysql/README.md#what-a-node-gives-away), and this table is roll sqlite's. Nothing is kept for a database that holds nothing.

| Budget | Node | Owner | Database | Where |
| --- | ---: | ---: | ---: | --- |
| Bytes in rolld for clients, all together | 1 GiB | 512 MiB | 256 MiB | `sqlite_worker::Config::memory`, which `Room` splits: |
| … what they sent: bodies, values, queued messages, stored SQL | 388 MiB | 97 MiB | 64 MiB | the rest |
| … answers up to 128 KiB, until the client has them | 128 MiB | 32 MiB | 32 MiB | an eighth |
| … answers up to 4 MiB | 128 MiB | 32 MiB | 16 MiB | an eighth |
| … answers up to 12 MiB | 5 | 1 | 1 | a quarter together with the next, and three of it at least |
| … larger answers, up to 32 MiB | 6 | 1 | 1 | the rest of that quarter: one with 4 GB, four with 8 |
| … between rolld and workers: pages, copies of SQL | 128 MiB | 32 MiB | 16 MiB | an eighth |
| Workers: databases in use | 512 | 64 | 4 (1 and those just ending) | `workers` |
| Bytes in the workers: 8 MiB each, and what they asked for | 2 GiB | 1 GiB | 272 MiB | `held`; of a plan its part, and no less than 80 MiB |
| Requests being served, until their answer is read | 4,096 | 256 | 128 | `sqlite_server::Config::requests` |
| Streams of Hrana over HTTP, those between two requests too | 8,192 | 1,024 | 1,024 | `streams` |
| WebSockets | 50,000 | 5,000 | 5,000 | `sockets`: with 4 GB 5,000 and 1,260. One that rests holds 15 KB, with a stream open 28 KB (measured without TLS) |
| WebSockets that haven't said who they are | 2,000 | | | `strangers`: 16 KB each, for 10 s; one more ends the oldest |

- **A few owners don't fill a node.** The more an owner holds, the less of the node is open to them. Who holds
  more than a sixteenth of their share can fill it to one half, who holds more than a 256th to three quarters,
  and the last quarter is for the rest. An owner has one of the largest answers at a time. How many owners it
  takes, if each has all it gets, until one more is refused (`a_few_owners_never_fill_a_node`):

  | Memory of the node | A request of 16 MiB | then 1 MiB | then 64 KiB | Answers up to 128 KiB | up to 4 MiB | up to 12 MiB | up to 32 MiB |
  | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
  | 4 GB | 1 | 9 | 130 | 86 | 6 | 3 | 1 |
  | 8 GB | 2 | 17 | 252 | 180 | 8 | 3 | 4 |
  | 16 GB | 2 | 17 | 260 | 274 | 11 | 5 | 6 |

  **On a node of 4 GB** one owner can keep the others from sending 16 MiB at once, or from reading it.
- **Who computes, when several want to** (`sqlite-worker/src/turns.rs`, places from `budget::cores`). A worker is a
  process with a thread for each statement, and the kernel shares the cores by threads: an owner with many statements at
  work would have nearly all of it. So rolld looks at a worker every 5 ms while it has statements for longer than that.
  - **Places.** One that works a quarter of the time or more needs places, of which the node has as many as cores: one for
    each of its statements, at most all of them. When somebody waits who had less since anybody waits, first by owner for
    their plan, then by database, it gives one back. The places are the same for both products: an owner's work in
    roll mysql counts here, and the other way round.
  - **How.** With fewer places than statements, or beside others of whom that is true, it's bound to as many cores. With none
    it stands still (`SIGSTOP`) until its next turn. rolld signals it by a handle of the process (a pidfd), so no signal can
    reach another. Nothing of this asks the worker anything: it holds for one that a tenant's code is in too.
  - **Little work** needs no place, but all of it counts for its owner. One who had much lately needs a place for any of it, for
    as long as a statement runs: many databases that each do a little don't get around it.
  - **Without a statement** a worker stands still. Whatever a tenant's code would do there, nobody asked for.
  - **An owner who has been the only one** for ten seconds takes no turns: the kernel shares among their databases.
- **Within a database**, long statements take turns as well, so that a short one doesn't wait behind them
  (`sqlite-worker/src/worker/turns.rs`). After its first 5 ms a statement goes on only as one of as many as the database has
  cores, for 5 ms at a time. It has no turn while it waits for pages, for the write lock or for its client, and whoever stood in
  line for a second has one all the same. That is the worker's own doing. If it doesn't keep to it, that costs nobody but its own
  database.

  Measured on Linux 7.0 (GitHub's machines, 2026-12-28, `sqlite-worker/tests/turns.rs`, two to four runs each): a query of B's
  that works for some tens of milliseconds, beside databases of A. In multiples of the time it takes alone on the same machine,
  p50:

  | | 8 databases with 4 long statements each: without turns | with | 31 that each do a little: without | with |
  | --- | ---: | ---: | ---: | ---: |
  | arm64, two cores | 7 to 10 | 1.1 | 15 to 17 | 1.4 |
  | arm64, four cores | 4 to 7 | 1.1 | 1.8 | 1.5 |
  | x86-64, two threads | 7 to 17 | 1.1 to 1.7 | 12 to 29 | 1.4 to 1.8 |
  | x86-64, four threads | 7 to 14 | 1.6 | 2.8 | 2.1 |

  (Two threads of one core are each slower when both are busy: there it can't be much better.) A small query of B's has a p99 of 2
  to 8 ms, and of up to 15 ms beside statements that are in each other's way.

  `SELECT 1` of A's, beside 28 long statements in its own database, on two cores, p99: 1 to 4 ms if nobody else is there, 8 to 31 ms
  beside another owner with as many, 22 to 32 ms beside three, and 26 to 40 ms beside eight (p50 up to 6, longest 59). On four cores
  it's 15 to 19 ms beside eight. That is the price of turns, for it stands still with its database until its next turn: without them it's
  2 to 13 ms.

  What else it costs: nothing while an owner is alone (1.99 of 2 cores, 3.98 of 4). While others are there A has 1.7 to 1.9 of 2 cores,
  or 3.3 to 3.5 of 4, beside somebody who asks for little, and with 31 small databases 1.3 to 1.5 of 2. A small statement takes about 2 %
  longer. The fleet's own machines weren't measured ([sqlite-on.md](sqlite-on.md), step 4).

  **No core is kept for rolld.** A real rolld on two cores, with 32 long statements of eight owners at work, small requests, p50 and p99:

  | | idle | full, without turns | full, with turns |
  | --- | ---: | ---: | ---: |
  | `/healthz`, a new connection each time | 0.1 to 0.5, 1.0 ms | 0.8 to 2.8, 5 to 9 ms | 1.0 to 1.2, 5 to 6 ms |
  | its own API, roll redis, roll mysql | 0.0 to 0.8, 1.2 ms | 0.7 to 2.5, 3 to 7 ms | 0.6 to 1.5, 3 to 4 ms |

  The longest answer of `/healthz` took 8 ms with turns and 11 ms without. The workers run at a lower priority than rolld (`nice` 5), and rolld
  itself took a tenth of a core at most.
- **What waits for its turn keeps what it has.** 28 statements that sort a million rows each held 36 to 177 MB in their worker, all
  together, and 28 that count held 5 MB. It's never more than the worker's `Limits` (168 MB, and some for its threads), the same as while they work.
  A reader keeps its version of the database meanwhile, which costs memory and holds nobody up: the writer goes on, and what is replaced
  in storage is deleted a day later. A statement can keep it for 60 s instead of 30. A transaction that only reads could always
  keep it for as long as its client went on asking.
  - **Standing still is no work and takes nothing off a statement's time**, which ends later by that, but never later than
    after its time twice. The same goes for the 30 s that the statements of one `/query` have together. It does count for the 120 s of a
    request, for the write lock's 30 s and for the 5 s that a write waits for it.
  - **Nobody stays stopped.** If whatever looks after a worker ends in rolld, the worker goes on; if rolld ends, it ends too, killed or
    not. One that stands still can be asked for its clock and be ended.
  - **roll itself waits for none.** Closing, restoring, branching and handing over need nothing from a worker, nor does a commit once the
    worker has handed its pages over. Until then a commit is the owner's work, in turn as any other. So are an answer to a client and
    the check of an imported file.
  - roll mysql isn't in it yet. Its statements are to take their places from the same count, so that an owner has one share
    of a node, not one in each product.
- **An answer has room before it's made.** 128 KiB when its statement starts, or it's `busy` and nothing ran.
  Before it grows beyond that it waits in turn for room of the next size, no longer than the statement may run;
  without it only its own connection ends. Who waits holds only what is smaller, so nobody waits for each other:
  requests, then answers from small to large, then what moves. And of the smaller room that large answers leave,
  those who wait have at most half, so that small answers don't wait for large ones (`Room::waiting`).
- **Large answers have to be read at a megabyte a second**, after the 30 seconds that any client may pause. So the
  largest is over after 62 s, and its place somebody else's.
- **One way in.** `sqlite_server::Intake::enter` gives a request its place, reads its body counted and in time, and keeps the
  place until the answer is read. A route `Takes` the whole body, up to a size (a longer one is refused, at once if it says
  so), or, for an import, a stream that is counted as it passes. The server's routes do the same by themselves; whatever reads
  a request before them, or serves these databases beside them, goes through it.

**A client may do again what it's told wasn't done**, and some do by themselves. So "try again" (`busy`, `unavailable`) is
only said of what didn't run:

- Once a commit was handed to the log, its error is `uncertain` (500, no `Retry-After`): it may be stored, also if another
  node has the database now.
- Once something of a request was committed, an error is about one statement and leaves the others' results in the answer; it
  says `NOT_RUN` where it would have said `busy` (`sqlite_server::stream`, `Stream::failed`: every error goes through there).
- What is told of a commit comes from the commit, not from something read after it.
- A stream asks `sqlite_server::Database::lease` just before each answer, or piece of a cursor's, goes out: if this node didn't
  have the same lease since the stream's first connection, it says `uncertain`, and a WebSocket is closed (1012).
- A WebSocket that roll ends, for whatever reason, answers first what was asked for on it (`hrana/ws.rs`, `End`).
  So do all of them when rolld stops: `Server::close_sockets` goes before anything that ends the program. It has
  5 to 10 seconds there, less than a statement may take: a longer one is cut, and its client hears nothing of it.
- A WebSocket whose database another node has by now, because it said nothing for a while, is closed (1012) at its
  next request, of which nothing ran.
- What a database was before a restore answers nobody, also on a node that still has it open and believes it may:
  every request reads in the catalog where the data is (`sqlite_control::engine`, `One`).
- An answer that breaks off looks broken: its last piece is never sent as the last one.

**The owner is who pays**: the account (a person or an org) whose project is the database's home, asked when the
database is opened (`tenant_control::Control::payer`), and about every minute while it's in
use. So a thousand databases of one account share one part of the
node. The account's plan gives it a quarter of the owner's column (`free`), half (`pro`) or all of it, and never less
than one database may have. A database that no account pays for, such as the operator's, is its own owner.

**The bytes and the workers are for a large node; rolld sizes them by its memory** (`rolld/src/databases.rs`, `Room`): both
products together may hold up to 42% of it, whatever clients ask. Beside what is in the table roll mysql has a
32nd of the memory (128 MB to 1 GB) to write tables in: flushes, merges and large transactions wait for their part of it.

| Memory of the node | Bytes for clients: node, owner, database | Workers: node, owner | Bytes in them: node, owner, database | Each cache (roll sqlite's pages and its unflushed commits, roll mysql's blocks and its) | roll mysql, sessions asleep apart: node, owner, database | … asleep |
| --- | --- | --- | --- | --- | --- | --- |
| 4 GB (the fleet's `t4g.medium`, `c7g.large`) | 316, 158, 128 MB | 59, 14 | 475, 272, 272 MB | 79 MB | 237, 96, 96 MB | 59 MB |
| 8 GB | 666, 333, 166 MB | 125, 31 | 1,000, 500, 272 MB | 166 MB | 500, 125, 96 MB | 125 MB |
| 16 GB | 1,024, 512, 256 MB | 250, 62 | 2,000, 1,000, 272 MB | 256 MB | 1,000, 250, 125 MB | 250 MB |

**What is left, and what gives way first.** With everything above in use at once, 40% of a node of 8 GB is theirs (36% of 16 GB), and
42% while uploads hang (work that takes over 5 seconds makes room for others, up to half as much again); rolld's test `what_a_node_gives_away_fits_it` holds that under 42%. The rest, 5 GB of 8, is for rolld's other products, the
tenant log (one for both products: 64 MB on its way, and 64 MB kept for flushes and closings), the kernel and its cache of files. Nothing reserves it: the bounds
are on what the two databases take, not on what others do. When it gets tight, in this order:

1. **Work goes to disk**: a statement's sorts and groups and a transaction's changes, once a quarter of their database's part is
   left. That is slower, and nothing fails.
2. **Work waits**: loads for their turn to write tables, commits of a database that is far behind with that (in roll sqlite also while
   commits that aren't in layers yet fill their part: of it an owner has half, and a database 64 MB at most), requests for room for a larger answer.
3. **Work is refused, before it begins**: `busy` in roll sqlite, error 1041 in roll mysql. Only the one that asks, and those who hold
   most first.
4. **The kernel ends a process**, if all of that was not enough: a worker of roll sqlite before rolld (`oom_score_adj`). Its
   database is opened anew, and what was acknowledged is in object storage.

The caches don't shrink: they are bounded, not elastic.

**What others leave free can be less than these bounds** (`budget::free`, `rolld/src/databases.rs`, `free`). On a node of 4 GB with everything in use they would take
1.3 GB beside the other products', and while a release swaps rolld for the next one there are two of these. So before roll mysql's memory is given away, rolld looks at how much of the node is
free, and keeps back

- **room for a second rolld**: 1 GB, or what this one holds of its own (without its program's file) and 64 MB if that's more, and what the budgets give away when nothing is free: 128 MB for roll mysql, 64 for roll sqlite. The supervisor asks for just that before it starts a release beside this one, so the databases are never in its way.
  While the next one runs beside it it's what that one still lacks of 1 GB, and 256 MB. For the next one itself, while the one before leaves, and where no supervisor is, it's 256 MB;
- **what never asks**: the caches, roll sqlite's commits in memory, sleeping sessions, the log, and what writes tables, up to their bounds. That is work that frees memory, so it mustn't wait for any.

It goes by the instance's memory or the container's limit, whichever leaves less. The files' cache counts as free, but for what isn't on disk yet. It's read when somebody asks for memory, ten times a second at most, and never
otherwise. What is left then is the node's bound for everybody: statements go to disk earlier, who waits hears within 50 ms of memory that others gave back, and who fits goes past one who doesn't.
Small statements get in all the same, 64 MB of them, and as much is never taken away from the others. roll sqlite goes by the same for what its clients send and for its workers.

**A worker holds what is counted for it, and asks before it takes more** (`sqlite-worker/src/worker/memory.rs`). It begins with 8 MB, what one of a small database takes. SQLite's heap, the pages it keeps, large requests
and large rows all count. When that isn't enough it says so to rolld, which answers at its next look at the worker, within 5 ms: with at least twice as much if that is there, else with what is needed, else with no. So
nothing is promised that isn't taken off what's free. On a node of 4 GB of the fleet that is
little: from some 35 small databases in use at a time down to 8, which there is always room for. It depends on what rolld and the dashboard hold: 1,270 to 1,610 MB as means of six hours on 1 January 2027, and
up to 2,580 in a release, which leaves room for the 8 alone (reckoned, with 350 MB for the system, which nobody has measured). One more database waits for up to 5 s then, and is told to try again; nobody who is
there is sent away for it. Large answers are in rolld's own part and don't need any of it.

- **After a no** the worker drops the pages it keeps, and asks again for up to a second. That's a request's only second of waiting, and after one has waited in vain the others of the database don't. Then the statement ends with `SQLITE_BUSY`: it can be tried again. If
  SQLite rolled back a transaction that was open, it's `SQLITE_ABORT_ROLLBACK`: the transaction has to be begun again. What is more than the database may ever have ends with `SQLITE_NOMEM`, at once.
  A commit that waits longer than 5 s for storage ends in the same two ways.
- **When the node has nothing left**, the workers that nobody uses end at once instead of after 3 s, and a new one waits for room up to 5 s. Nobody's statement is ended for somebody else's.
- **What was needed once goes back** with a later request's end, a second or more after it, when nothing else of the database runs; after a no at once. What
  the process really has is counted until it has given it to the system, as far as there is room: an allocator keeps some. A database that nobody asks anything keeps what it has until its worker ends.
- **A worker that isn't itself any more** asks for nothing. rolld reads from the kernel what its process really has, every 5 ms while it works, and ends one that has more than one and a half times what it was ever given, and 64 MB, for 200 ms (or 192 MB more than that, at once). What others hold makes no difference to that. Its `RLIMIT_DATA` is for the time until that look: it counts addresses, 2 GB of them, for an allocator sets many aside.

Of roll mysql's memory a plan's
part counts for one database too, down to 32 MB: with 8 GB a `free` account has 32 MB in all, `pro` 62, the whole 125. The
disk caches are 2 GB each (`ROLL_SQLITE_CACHE_MB`, `ROLL_MYSQL_CACHE_MB`)
of a node's 30 GB; `ROLL_MYSQL_SCRATCH_MB` (4 GB) bounds large transactions, the same again sorts and temporary
results, and half of it cursors.

**Before a token is known**: rolld's own port of roll sqlite takes 64 connections from one network (an IPv4 address, an
IPv6 /64) that haven't shown one, and waits 30 seconds for a request's headers. The edge has the same wait for headers
and no such limit by address, for any product's HTTP.

| One of them | Bound |
| --- | --- |
| Request body, WebSocket message | 32 MiB, and its values and statements 24 MiB more in memory |
| Answer, its column names and errors counted | 32 MiB, on a small node less: see above (`/query` cuts it short and says so), a row too |
| Queue of a WebSocket | 32 MiB and one message, then it isn't read |
| Worker (`Limits`) | 32 connections, SQLite's heap 128 MiB, page cache 32 MiB, a statement 4 MiB, a value 16 MiB, a transaction 4 GiB |

| Wait | Until |
| --- | --- |
| Hello on a WebSocket | 10 s after it opened |
| A request's body, or a WebSocket's message | 30 s after it began |
| A WebSocket that stored SQL and asks for nothing | 60 s, then it's closed. Others may be silent |
| A statement | 30 s, without what it waits for its turn on the cores (at most as long again); then it's told to stop, and 2 s later its worker is ended: a function that runs on in one step (a long LIKE) hears nothing else |
| All statements of a request, or a cursor | 120 s |
| An UPDATE or DELETE, and the open transaction before it | some 120 MB of pages that were there before (60 MB of a `free` account on a node of 4 GB): SQLite keeps them in its memory for a rollback, and ends with `SQLITE_NOMEM` beyond. New rows don't count |
| The write lock in an interactive transaction | 5 s without a request, 30 s in all, within a request too |
| A write that waits for the one before it | 5 s |
| An answer that a client reads slowly | 30 s for a piece of 64 KiB; 30 s and a second for each megabyte for all of it |
| Object storage's acknowledgement | 30 s, then the answer is that it isn't known |
| Import of SQL (it holds the write lock) | 5 min until its commit, which then runs to its end |
| Import of a SQLite file, a dump | 1 h |

A worker is never believed: rolld counts its rows as it decodes them and ends one that says more than
the answer may take, that commits for a read-only request, or that doesn't stop. What it says a request cost is
billed up to 1,000 rows for each microsecond the request took, more than SQLite can read. Its working time it isn't asked: rolld has it
from the kernel, by the clock of the worker's process, whose number the nursery says (that one never runs a tenant's SQL). Where a system
doesn't have that clock, the time that statements took counts instead, and the log says so once. It can make no thread,
process, file or connection, and when the node's memory ends the kernel picks a worker, not rolld.
An imported SQLite file is looked at by SQLite in such a worker before it's committed (whole up to
256 MiB, its schema beyond).

### What a node needs

- **Threads.** A worker is one process with 37 threads (one for each connection it may have, and a few), made
  when it starts: the filter that keeps a tenant's code from making threads can't let through only some, and one
  thread's right to make them is every thread's that shares its memory. rolld starts no more workers than three
  quarters of the tasks the system allows it make (`pids.max` of its control groups, `RLIMIT_NPROC`, the
  kernel's), and says so in its log: systemd's default `TasksMax` can be 4,915, which is 99 workers. A node needs `37 × workers` beside rolld's own: 2,200 on the
  fleet's 4 GB nodes (59 workers), 19,000 with the 512 of a large one. What bounds them is the container's pids
  limit, its user's `nproc`, and the kernel's `threads-max`, which grows with memory (about 31,000 at 4 GB). The
  fleet's task (deploy/cloud/aws/roll-cloud.yaml) sets no pids limit, and only `nofile` among its ulimits. A
  container elsewhere needs the room: Docker's `--pids-limit`, Kubernetes' `podPidsLimit`.
- **Its user.** The fleet's image runs rolld as `roll` (uid 10001). Workers then stay that user, and it is seccomp
  that keeps them from files, processes and the network. A rolld that runs as root starts workers that become
  `nobody`, which takes `CAP_SETUID` and `CAP_SETGID`: as root without them **no worker starts**, and every request
  that needs SQL answers 503 `unavailable`. Give it a user of its own instead.
- **Memory.** See the table above; when it ends, the kernel ends a worker first (`oom_score_adj`), not rolld.

This is read from the template, the image and the code. It hasn't been tried on an instance of the fleet.

### More than three nodes hold

The service adds a node by processor time, memory, connections, and by what the two products lack:

- **Their need isn't in the node's memory.** They take only what others leave, so customers may wait on a node that looks half empty. So rolld counts `DatabasesNodeFull`, and the template's rule
  (`NodeDatabasesScaling`) adds one node when that was over 10 s in each of three minutes running, on average over the nodes.
- **One account alone can't bring it about.** What it may have is its plan's, and who is at their own bound isn't counted; on a node with only 64 MB left an account with more may still be refused alone, and that isn't
  counted either. At least two have to lack memory in the same minute. And as it's the average of all nodes, one full node of three has to be so for half of each minute. Several accounts can bring it about together:
  `MaxNodes` (4) is the bound then. (A database of which this node doesn't know yet who pays is an owner of its own, so for a moment one account may count as two.)
- **Connections** have a bound by the node's memory, 10,134 with 4 GB. A client whose database is at another node takes a place at both. So the template's target is 4,000 flows a node while one of the two products is on
  (`DatabaseConnectionsPerNode`), not the 20,000 of before: it has to be reached before clients hear 1040.
- **Until it helps** it takes some six to fifteen minutes by the parts: three minutes over the mark, then an instance that starts, and rolld on it. (Not tried for this rule. On 10 December 2026 a node had no
  instance yet after eleven minutes.) Then it takes over the databases that are opened, or
  that have rested for 30 s, a quarter of them. One that works without a pause stays where it is, and so does what waits there.
- **Back to three** when every rule has been well below its mark for 15 minutes: the node hands its databases over as at a deploy.
- **What it costs:** a `t4g.medium` is $0.0336 an hour, about $0.81 a day, with its disk and address some $1 a day for as long as it's there. The metric and its alarms are about a dollar a month
  (to be checked against the bill). Without need it costs nothing more.

### What to watch

rolld writes these metrics once a minute (namespace `RollCloud`, dimension `service` = `rolld`; docs/cloud/README.md):

- **`StoreWait`**: how long the oldest write has been waiting for object storage, in ms. Some milliseconds are
  ordinary. From about 10,000 on, this node can't store commits: clients wait, and are then told that nobody
  knows what became of theirs.
- **`DatabasesNodeFull`**: for how many ms of the minute somebody waited for memory or was refused because this node had none, though their
  own plan left them some. It's 0 when it was one account alone. Sorts that go to disk earlier because the node has little left aren't in it: they're slower, and nobody waits. The fleet grows by it ("More than three nodes hold").
- **`GarbageStoppedHours`**: for how long something hasn't been collected ([garbage.md](garbage.md)). A pass that
  failed because of storage counts from its first failure, so only a day of it is worth waking anybody for.
- **`Restoring`** and **`RestoringMinutes`**: how many restored databases aren't ready yet, and how long the one has waited that has waited longest. A minute is ordinary.
  After an hour something is wrong with it: its id is in the log, in "getting a restored database ready failed" or "restored databases still aren't ready".
- **What roll mysql told its clients** in the last minute, on this node (where roll mysql is on, as all that follow):
  `MysqlNoPlace` (1040, too many connections), `MysqlNoMemory` (1041) and `MysqlFailed` (1105 and 1030: the database or its users
  couldn't be read just now, storage failed under a statement, or what should never happen did). What a client raises itself, with
  `SIGNAL … SET MYSQL_ERRNO = 1105` say, isn't counted. The first two may be one account at its own bound, which is as it
  should be, or the node, and **the node refuses long before it's full**: whoever holds much themselves from half of it on, others from
  three quarters on, and who asks for some 100 MB at once from a third on. So a `MysqlMemory` of 50 may be the node already. A query
  over HTTP isn't counted.
- **`MysqlMemory`** and **`MysqlUnflushed`**, in percent: how much is taken of what clients may hold of the node's memory, and
  of what commits may take until they are in tables. While the second stays over 75, large commits wait for storage, and near 100 all do;
  up to 50 is ordinary, as only then a node writes out more than it has to. (What is kept only to spare, tables' definitions and compiled
  triggers that nobody uses, isn't in the first: it goes before anybody is refused.)
- **`MysqlOpen`**: databases that are loaded. Without use it's 0.
- **`MysqlWrong`**, **`MysqlBraked`** and **`MysqlGuessedFrom`**: wrong passwords, logins that waited or were refused because of them, and from
  how many networks one user's came within a day. Many from one network are braked, and need nobody. Over some 50 networks somebody guesses
  with many addresses, which the brake doesn't stop. The line `mysql: a network waits after too many wrong passwords for a user` has the database.
- **`MysqlOldPassword`**: somewhere a worker goes on with a password that was changed. It hurts nobody, and doesn't get in.
- **`MysqlHeld`** and **`MysqlReady`**, in ms, each the worst of the minute: how long a command had a thread of rolld's without a break,
  and how long one that could have gone on had none. Over some 100 the first says that roll mysql keeps others waiting, and the second
  that something does, whichever product it is: a request of roll's that holds a thread says so itself (`held_ms`, docs/cloud/README.md).

All of these come from each node and have no dimension that says which: look at the `Maximum` of a wait or a percentage, as an average
hides one full node. The line in the log has the `node`.

**Pauses** of roll mysql are lines of the log, with `db` and `ms`: `mysql: a move held a database's clients up`, for a move to another
node that nobody could begin anything in for over 100 ms (the next node's part isn't in it), and `mysql: database loaded`, for what
the first to come to a sleeping database waited.

**Slow commands** are lines too: `mysql: a command was slow`, for one that took over a second or had its thread for over 100 ms without
a break, with `db`, the connection's `id`, `what` it was (`query`, `execute`, `sleep` for a session that was put to sleep, …) and where
its time went: `place_ms` it waited for its account's turn on the node's cores, `computed_ms`, `commit_ms` until its commit was stored (and there was room
for it among what isn't in tables yet), `memory_ms` until there was memory for it,
`ready_ms` it was woken and no thread came to it, or no processor came to its thread, and `other_ms` for the rest (a lock, the disk, a client that reads slowly, or that it
went on after a rest). `held_ms` is its longest step, without what it did aside, and `busy_in` the
operator of its plan (`scan`, `sort`, `hash join`, …, or `other` outside of them) that worked longest without a pause or another one, `busy_ms`. Never what it asked. A node writes 30 a minute of those that
held a thread and 30 of the others, and then how many it left out (`left_out`). What the line doesn't say:

- **The time begins when the command is first looked at.** If it lay on the socket because something held the thread, that is in none of
  the numbers, and the client measured more. Then somebody else's `held_ms` is from that moment.
- **A command has its line when it's over.** One that still runs, or hangs, is in neither the lines nor the metrics.

And in the log, **"what is stored of it is damaged"**, an error line of a database that can't be opened (`tenant_log::is_damage`: an
object that is missing, a manifest that can't be read, a gap in the log). Its clients hear 503, "try again", as in an outage, and
trying again doesn't help. **One database that can't be opened for more than ten minutes while others can is damage, not an
outage**, whatever the line says.

**Proposed alarms.** They aren't in `deploy/cloud/aws/roll-alerts.yaml`, which deploys, until the products are on
the fleet:

```yaml
  DatabaseStoreAlarm:
    Type: AWS::CloudWatch::Alarm
    Properties:
      AlarmName: !Sub ${Cloud}-databases-store
      AlarmDescription: A node hasn't been able to store commits of roll sqlite or roll mysql for two minutes. All nodes at once is S3; one alone is that node.
      Namespace: RollCloud
      MetricName: StoreWait
      Dimensions: [{ Name: service, Value: rolld }]
      Statistic: Maximum
      Period: 60
      EvaluationPeriods: 2
      Threshold: 10000
      ComparisonOperator: GreaterThanThreshold
      TreatMissingData: notBreaching
      AlarmActions: [!Ref TopicArn]
      OKActions: [!Ref TopicArn]
  DatabaseGarbageAlarm:
    Type: AWS::CloudWatch::Alarm
    Properties:
      AlarmName: !Sub ${Cloud}-databases-garbage
      AlarmDescription: Garbage of roll sqlite or roll mysql hasn't been collected for a day (docs/databases/garbage.md). Storage grows; no hurry of hours.
      Namespace: RollCloud
      MetricName: GarbageStoppedHours
      Dimensions: [{ Name: service, Value: rolld }]
      Statistic: Maximum
      Period: 3600
      EvaluationPeriods: 1
      Threshold: 24
      ComparisonOperator: GreaterThanOrEqualToThreshold
      TreatMissingData: notBreaching
      AlarmActions: [!Ref TopicArn]
```

**The balancer's `/healthz` says nothing of it, on purpose.** It speaks for every product of the node. When S3 is
down all nodes would fail it together, and the fleet would replace nodes that are well. And it wouldn't help
one node that is cut off alone: a database is served by whoever has its lease, whichever node the client's
connection came in on, so what would have to go is the lease. Nothing gives it up for this yet.

### kv-store

One ordered map with versions for each mysql database: a memtable fed by the log, and immutable tables in
levels (`level 0` a run a flush, then one run a level, ten times as large each).

- **A version is a log position.** A commit is one frame; it takes effect in memory when it's in the
  log's queue, and its locks go then, so that a contended row isn't held for an upload. A branch or
  restore at a position has exactly the commits up to it.
- **What a transaction may know of before it's stored**: a plain read sees what is stored, and what the
  transaction was let to by a lock. Whatever ends a transaction (COMMIT, ROLLBACK, the error of a
  deadlock) is answered when all it saw is stored; its own commit comes after that in the log
  anyway. If that is lost (another node took the database over), the answer is that the connection
  ends, never what the statement had found. So a client is not told of a row, or of its absence, that
  a crash could take back. The exceptions: in the middle of a transaction, which the crash ends too,
  and at READ UNCOMMITTED, which reads what nobody has committed.
- **Tables a job works on are its alone** (`Tree::claimed`), chosen and claimed in one step. A dropped
  range is forgotten when no table, claimed ones included, may still have its rows.
- **A table stays what it is when nothing falls into it** from above, between its first and its last key, and a merge writes around
  it. So rows that come in order are written out, go down once, and stay, though every commit also writes the table's counter, whose key
  lies before all rows. A table under half the full size (`STAYS` in `tree.rs`) is always written anew with what lies beside it: at most
  one of those lies between two that stay.
- **A branch leaves what it shares with its parent where it is until it has written about as much itself** as the merge would write
  anew of that, which is the branch's own from then on, for what it may store and for its bill. Until then its own runs in level 0 are
  merged among themselves, one with those newer than it once they have an eighth of it together (`NEAR`): a few more runs to read than
  in other databases. A restored database is such a branch too. The ranges of dropped tables, which a whole database carries out at
  once, are remembered where they cut through the parent's tables, up to 32 of them.
- **A deletion is an entry of its own**, newer than the row. It may only go in a merge that has nothing older below it, and that is
  asked for everything the merge reads (`Job::has_below`): the tables of the level it goes into reach further than those that come
  down, and have deletions there, too. Were one dropped too early, the row would be back. `kv-store/tests/levels.rs` builds that case,
  and the random model (`tests/model.rs`) has databases in three levels for it, in one of three seeds or in all with `KV_DEEP=1`.
  Afterwards it can't be seen in the tables. `CHECK TABLE` finds what disagrees between a table and its indexes, and so a row or an
  entry that is back alone, but not a row that is back with all of its entries, nor one of a table without other indexes.
- **Small things live in the manifest**: tables up to 16 KiB, and the indexes of others while they fit in
  128 KiB. A small database is one object. Indexes that aren't there are fetched while the tenant is
  being taken over, so the first row takes three round trips (up to 64 tables, about 2 GB stored; one
  more beyond).
- **A transaction over 8 MiB** spills to sorted files on the node. At commit they are merged into
  tables and uploaded, the manifest refers to them (`Tenant::advance_ahead`), and then a small frame
  names them. What takes as long as there are rows (packing those files, letting go of locks, the commit or rollback of more
  than 500) is done on a thread beside the statements', and the locks 500 at a time: a large `UPDATE` holds nobody else up
  for it, and its owner's share of the cores has that time counted. Its values from 32 KB on are in files beside those, packed as object storage gets them: merging leaves them
  where they are, and the commit takes them up one at a time (`LargeWriter::bring`). A file is gone with the last who may
  read it, and all of them count for `spill_bytes` and `spill_bytes_all`. A disk that is full is error 1021.
  **These files aren't encrypted**, nor are those in which a statement keeps its rows: only rolld's own user can read them.
- **Locks are InnoDB's**, in memory: `tests/locks/recorded.txt` is what a real 8.4.13 answered to
  84 scenarios, and the test compares. Known to differ: less is locked where InnoDB's locks come
  from deleted index entries (REPLACE, and gaps inherited from a rolled back insert).
  A scan reads, and then locks: the step that gives a lock checks again that nobody has written or
  committed anything where the scan found nothing (`Ask::relies_on`).
- **What the store takes of a node's memory is a sum of what it's given** (`StoreOptions`), however many databases
  load at once (`kv-store/tests/memory.rs`): its cache, commits that aren't in tables yet up to twice `memtables_bytes` (below),
  and `work_bytes` for whatever writes tables. A flush takes what it writes of that, a merge or a large
  transaction's commit up to two tables and 32 MB. Each takes its most before it begins, and waits for it in
  turn; commits go on meanwhile. One that takes over 5 seconds, because its uploads hang, steps aside for the next, and
  such work may hold half of `work_bytes` more. Open transactions and locks count for the clients' budget
  ([docs/mysql](../mysql/README.md#what-a-node-gives-away)), and so do large values that are read: the statement is
  asked for the room before (`TxOptions::reads`), and the log has up to 64 MB on its way.
  rolld gives 2 × 166 MB and 250 MB on a node of 8 GB (`rolld/src/databases.rs`, `Room`).
- **A commit takes its room in memory before it is made** (`kv-store/src/unflushed.rs`), until its rows are in tables: of
  the node's twice `memtables_bytes`, an owner may have an eighth. When storage is behind, a transaction waits up to 10
  seconds before its first lock or change, and up to 30 at its commit, but no longer than 2 there when somebody waits for
  one of its locks or a table it used; for room in the log (64 MB on its way for all databases) up to 10. KILL ends each
  of these waits. Then it is rolled back with error 1041, which says so: that is how it's meant when more is committed at
  once than storage takes in that time. Nothing of it is stored, and it can be sent again. (On a slow node that can happen to a
  commit because of what other databases committed before.) An owner whose tables storage doesn't take fills only their own part: three of
  them leave half of the room for others' large commits, six none, and small commits still go on. What that costs, on a
  node of 8 GB with the largest commits that stay in memory, 7.5 MB each and one after the other (30 December 2026, in turns
  with a build without the bound): next to nothing, 8.7 s for 8.5 for an owner alone, and 40 at once were as fast, also while
  three more hung, with 120 MB of such rows in memory at most and not 240 to 470. What a long reader keeps of rows that are
  written out isn't counted, nor are the 1,000 rows a statement's plan looks at by itself.
- **What one database can take from the others of its node** is bounded: 16 GiB of 64 for its large
  transactions on disk, 64 MiB for its locks, keys included, and 64 MiB of commits that aren't in
  tables yet, after which its own commits wait (above). So one whose uploads hang holds up only its
  owner's. A merge that takes
  longer than half a minute gives its turn to the next, up to four for each turn: if that many
  databases' uploads hang at once, the others' tables aren't merged until the storage client gives up
  (30 seconds for the log and manifests, three minutes for tables), and reads get slower, but nobody waits.
- A transaction nobody uses for ten minutes is rolled back (`StoreOptions::tx_idle`): it would keep the
  database awake, and old versions of its rows.

### When storage is away in a cluster

The catalog and the leases are another system and go on. Tried on 2026-12-27, for both products: in one process with three nodes
(`tests/outage.rs` of sqlite-control and mysql-control: refused at once, 6 to 60 s, the first writes landing without an answer), and
three rolld on one machine, whose S3 answered 503 for 45 to 60 s, took requests and stayed silent for as long, and did what it was
asked without ever saying so (10 times) for as long again.

- **What is open is read from memory as before**: 400 to 540 reads of each product in each of these times, and MySQL's client
  logged in anew 100 times. A read that needs storage waits, 30 s at most, and is then `uncertain`.
- **A write waits, and then nobody knows**: 30 s in roll sqlite and 40 s in roll mysql's console, then `uncertain`
  (error 1053 on a connection, once the log's `answer` is over, 60 s). No commit that was confirmed was lost, and none that was said not to be done was there.
- **After such a commit the database is given up**, and one that isn't open can't be opened: 503 `busy`, which may be tried again,
  and error 1105, "try again", for MySQL's clients. That comes after up to 13 s where storage answers 503, as the storage
  client tries by itself first, and after 30 s where it's silent. Making a database is a 500: it may be there.
- **A node may leave meanwhile.** What it had is opened on another one as soon as storage is back.
- **It ends by itself.** Every database was written again within 1.6 s with the three rolld, and within 9 s in the tests, where
  a node's log pauses for up to 5 s between two tries. That doesn't grow with the outage.
- **Nobody storms it.** A node tries at most 4 segments of its log at a time, each twice, with the storage client's own 10
  repeats: up to 25 requests a second where they are refused at once, whatever its clients do. Beside that comes one opening at a
  time for each database that somebody asks for. With no client three nodes made one or two requests a second for what was
  still to be stored, and none otherwise.
- **Not tried**: storage that fails for some requests or some nodes only, storage that is merely slow, and the catalog away at
  the same time.

### What a write costs

S3 Standard asks $0.005 per 1,000 PUTs and $0.0004 per 1,000 GETs (us-east-1). A node that commits
without a break uploads at most `1000 / min_gap` times a second; every commit of the gap shares it.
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

### Users of roll mysql

[mysql-users.md](mysql-users.md): who logs in and how, where passwords are and are not, who may do
what, and what each crate does for it.

## Rules for the code

- Rust edition 2024; dependencies in the root `Cargo.toml`; crypto from `roll-crypto`, TLS providers
  from `roll_tls::provider`. No `cargo fmt`: match the lines around you.
- MySQL and MariaDB are GPL: **nobody reads their source** (server, clients, tests, `sql_yacc.yy`),
  also not from memory. Behaviour comes from the reference manual and from asking a real server
  (8.4.13). SQLite is in the public domain. libSQL and Turso are MIT; mvSQLite is Apache-2.0.
- Unsupported SQL is an error that says so, never a wrong answer.
- Every length or count from a peer is bounded by the bytes present.
- Tests: one for each behaviour people rely on; answers compared with the real SQLite or MySQL.

## What a release may write

In every deploy old and new nodes run side by side, and a deploy can be taken back. So a release must be able to read what
the next one stored.

- **What is stored or sent between nodes has a version. A release first learns to read a new one, and only a later release
  writes it.** A version that a node doesn't know is refused with an error that says so (`tenant_log::Newer`): it isn't guessed
  at, and nothing of it is written back. Clients hear that the database can't be opened just now, and nobody that it is damaged.
- **A connection that goes from node to node** speaks a new version only once every node understands it, and until then both
  are accepted. (`Resume::decode` takes only the one there is today. Whoever makes another teaches it both first.)
- **Who changes the manifest of a database that somebody else owns leaves its version as it is** (a change of retention, a
  branch made of it, the garbage collection). With a higher one an older node that serves the database would give it up, though
  nobody has taken it over.
- **A new field, a new kind of a thing or a new name for one is a new version too.** So is a new session variable, or a new
  value of one that has a list: a sleeping session takes it along to other nodes.
- **What has been written stays readable for good.** A branch, a restore or a database that sleeps for a year may lead to it.
- **Other keys for the same rows are a new format.** A collation's weights, how a value is made into a key, which partition a
  row is in, the words of a FULLTEXT index, and what the expression of a functional index, of an indexed generated column or
  of a partition answers: if one changes, an index doesn't find its rows, or takes the same value twice.

Which version says what:

| Number | It covers | None means |
| --- | --- | --- |
| `v` in a tenant's manifest (`tenant-log`, `manifest::KNOWS`) | the manifest, and the segments, indexes, lists and stored states it leads to. A node that doesn't know it refuses before it takes the database over. A release that writes a new segment or index raises it for every tenant whose frames are in there, **and in every manifest that lets go of keys which are noted there**, a deleted tenant's too: a note also says how long a key has to stay, and a node that can't read it deletes the key too early unless the manifest stops it | 1 |
| `v` in an index of the log, and in the garbage collection's book | itself: both are read without a manifest | 1 |
| `format` in kv-store's state | tables, their indexes and filters, and large values | |
| the kind of an entry in kv-store's log: 0-2, 16, 17. The next one that is free is **18** | itself. A database that never flushed has nothing but its log, so what the state's number announces needs a new kind there too. **3 is kept for a fourth kind of value**: a table's entry has only two bits for that, so it would be 3 in the log and in tables, with a new `format` | |
| `v` in sqlite-store's state, and the kind of a commit in its log (1, 2) | layers and their indexes; the commit. New layers need both, as kind 2 names layers | |
| `v` in front of each of MySQL's definitions, from 2 on: `{"v":2,"is":…}` (`mysql-engine`, `catalog/store.rs`) | itself, and how its table's rows and keys are written | 1 |
| `rules` in an index's and a partitioning's definition (`catalog::RULES`) | the rules its keys were made by, those of the last point above | 1 |
| `VERSION` of a connection between nodes (`mysql-server`, `resume.rs`) | all that is sent with it, the sleeping session too | |

There is no number for a whole MySQL database. A release that needs one can bring it in with a kind of entry of its own: every
node since this rule refuses that. An index whose `rules` are lower than the rules in force has to be built anew before it is used;
nothing does that yet. **Until it does, whoever repairs a function that an index or a partition may be made with has to say in the
release which indexes to drop and add again.** (`ALTER TABLE … FORCE` and `OPTIMIZE TABLE` rebuild nothing here.) So an index
over a number as a text, `KEY ((CONCAT(d)))`, that was made on a test installation before 30 December 2026 has to be dropped and
added again: some long ones are other texts now.

**Before a release writes the first higher number**, these have to be done. Nothing needs them until then:

- **For `v` in a manifest, an index or the collection's book:** garbage that stays because a newer release wrote it raises no alarm
  today, not even if nothing is collected at all ([garbage.md](garbage.md)). After a deploy that is taken back for good it would grow
  unseen. It has to count as stopped (`GarbageStoppedHours`) once it has lasted some days.
- **For a newer log:** the test of a key that a branch lets go of later than its parent did, noted in a log that an older node can't
  read (`tenant-log/tests/newer.rs`, `a_key_stays_while_a_newer_release_has_a_branch_that_may_need_it`, says what's missing).
- **For another form of the lists under `h/`:** the collection also follows lists that are garbage already, without their manifest,
  and would call one it can't read damaged.
- **For another `VERSION` of a connection:** `Resume::decode` has to take both.

**Fences never change**: the segment `TLS1` with nothing but `fences`, each with its two fields. They have to stop an owner of
any release there ever was.

In the control planes' tables, which nodes of both releases use at once, columns are only added, and may be NULL or have a
default.

Tests keep this. `crates/<crate>/formats/` has what each version looks like, written by the first release that wrote it, and
those files never change. Today's code has to write the same bytes and read every one of them (`crates/kept-formats`,
`cargo test -p <crate> formats`). A new version gets a new file, with `ROLL_FORMATS=record`. `scripts/kept-formats.mjs` holds those
files against main, in the merge gate too: none is changed or deleted, and a version is only written once main has its file, so
once a release may read it.

## Who pays for what is stored

Every stored byte is on one database's bill, or on none for a while; never on two.

- **What a database made itself and still needs**, its history included, is on its own bill, also while it lies
  in the trash. A close says how much that is, without a request.
- **What a branch shares with its parent** is the parent's. A branch pays only for what it wrote.
- **After a restore** the database is a branch of what it was, and that lies in the trash as a deleted database of
  the same owner: its bytes move there with it, on the day of the restore. A size goes with the data and not with the
  database that had it: if the old data closes only later, what that says is on the bill of the one in the trash, and on
  nobody's once that is purged. What clients did (queries, rows, commits) stays with the database they asked.
- **What was made by one that doesn't need it any more** (it was purged, or let go of it) and is kept only for its
  branches is on *their* bill: each object on the oldest of those that need it, at any depth. Nothing is split: a
  part of an object would change on somebody's bill whenever somebody else's branch comes or goes.

The last is worked out by the collection of garbage, which reads who needs what anyway (`Collected::kept`,
`Catalog::keep`), once the time of what was let go of is over: a day later, about. Until then those bytes are on no
bill, as everything that was just deleted. When the payer goes too, the next collection finds the next oldest. A
database that sleeps costs nothing for it: no request and no timer; its bill has a new line on the day its share
changes. It's the same in roll sqlite and roll mysql, whose stores both keep their objects by `tenant-log`'s
manifests.

## What an account may have

Its plan's, for each product by itself: a full roll mysql is in nobody's way in roll sqlite
(`crates/tenant-control/src/limits.rs`).

| plan | roll sqlite: databases | stored | roll mysql: databases | stored |
| --- | --- | --- | --- | --- |
| free | 100 | 500 MB | 10 | 500 MB |
| pro | 1,000 | 50 GB | 100 | 50 GB |
| team | 10,000 | 500 GB | 1,000 | 500 GB |
| scale | 100,000 | 5 TB | 10,000 | 5 TB |
| enterprise | by contract | by contract | by contract | by contract |

**Decided** by the user on 2026-12-27, for both. roll mysql has fewer databases, as nobody makes one there for each of
their agents or users, and the same storage, as it costs the same.

**Without billing** every account has the limits of the plan that `ROLL_DATABASES_PLAN` names (`--databases-plan`), in both products; without
that setting nothing is limited, as on a rolld of one's own. The fleet sets `free` until billing is on, and then each account's own plan
decides. Nothing else of a plan holds then: there are no prices and no cap, and nobody is told to change a plan they don't have
(`usage` has `plan: null`). An account has that plan's part of a node, as with billing, and roll's own the whole of one account's share
once the node has heard that they are. On roll.sh whoever needs more than that writes to team@roll.sh. (The refusals
don't say so: a rolld of one's own gives the same ones.)

roll's own accounts have no limit, with billing and without: an admin's, the org that has roll's own names, an org that the operator made
(`Orgs::internal` in `crates/rolld/src/billing.rs`), and the operator's projects. A person can't make a database without a project.

- **Both count databases that aren't deleted**, so deleting one helps at once. With those in the trash there may be
  three times as many (proposed).
- **Stored** is their data as it is now, so deleting data helps, and soon ("When there is room again", below). Neither their
  history counts, which is there for days whatever is deleted, nor what a branch shares with where it came from. It is known when a
  database closes; while it is open, what it has grown by since then counts.
- **All of it together** (history, and the trash) may be ten times as much stored, three times on the free plan. Past that
  **new databases and branches are refused** until some of it is over, and nothing else: no write, no restore. What is in
  the trash stays for all of its days, and history for as long as it was set to. The refusal says what helps at once: less history
  (`history_days`), a database deleted for good, or a larger plan.
  - **A free account gets there with one import that nearly fills it** if its rows come in random order of their key (UUIDs, say): what
    each part of it replaced is history for a while. 500 MB stored came to 1.6 GB like that, and with rows in order to about 1 GB. Such
    an account makes no new branch until its history has aged, or is set shorter.
- **At twice that, nothing is written** (`HARD`; decided 2026-12-27: 6 times the storage on the free plan, 20 times on the
  paid ones). That a database doesn't grow is no bound for its history: what is updated in place makes it too. SQLite answers
  `SQLITE_READONLY`, MySQL 1290, both with what helps. Reads, dumps, restores, deleting databases and all settings go on,
  and a transaction that has written already goes on to its end. An open database learns it within a minute, as with the
  storage limit, and one that never closes is weighed by the manifest it has in memory.
  - Three ways out count at once: a shorter history (`history_days`), deleting a database for good
    (`DELETE …/databases/{id}/trash`), and a larger plan (within a minute). The space of the first two is free only after
    a collection of garbage.
  - Otherwise it ends by itself as history gets old and databases leave the trash.
  - **What a shorter history made free stays free**: a database counts with what it is to keep, open or closed, and not
    with what its manifest still has. A database that was deleted for good can still be needed by its branches: what
    they need of it is on their bill from a later collection on.
  - **After a change to a smaller plan the larger one's bound holds for seven days more** (decided 2026-12-27; `GRACE_MS`), so no
    app stops from one minute to the next. `usage` and the page say from the first day when writing stops
    (`stops_from_ms`). The days begin when it's first seen: within a minute if a database is in use, and otherwise when
    one is next used or looked at. A bound of a larger plan ends on its own day, whatever plans come after it. The
    limits of the smaller plan (how many databases, how much they store) hold at once, and they refuse no delete. A database that
    moves to an account on a smaller plan gets no seven days: that account's own bound holds.
  - From the first bound on, a database's page and its `usage` say how near it is, and **who pays is mailed** (`notice.rs`): the
    person, or the org's owners and admins, within an hour, and once in seven days at most for as long as it is so. The mail says
    what stops at how many bytes, or from which day after a change to a smaller plan, and what helps. Where no mail is set up
    (`ROLL_ACCOUNTS_MAIL_FROM`) nobody is mailed. An account that nobody uses or looks at isn't found, and nothing happens to it either.
    The seven days begin when the mail service confirmed the mail. One that failed, had no answer, or whose node ended meanwhile
    is sent again an hour later, and after three such tries once a day: rather two mails than none. For an org it's enough that
    one of its people was mailed; no further one is begun after 15 seconds, and the log names who was left out. Housekeeping
    waits five minutes and a half at most for all mails of a product.
- **Not switched on: a shorter history past that bound** (`Cuts::NOW` in `crates/tenant-control/src/history.rs`). What is
  cut is gone for good, and it is somebody's way back, so it is switched on only when a review has read it again **and** a
  mail goes out on the first of the seven days, to the person or to the org's owners and admins. The mail above goes out
  on that day, but says nothing of history yet: it has to, before this is switched on. Neither is a condition for switching the products on. The first two rules are decided (2026-12-27), the others
  proposed:
  - **The last day always stays**, for every plan, whatever is stored.
  - **Seven days pass first**, from when the account was found past its bound: because its plan got smaller, or because it
    stores more by itself. From the first day a database says when its history gets shorter and how far it goes back
    then (`shorter`). If there is room again before, nothing happened.
  - Then all of its databases go back 14 days at most, or 7, 5, 3, 2 or 1: the first with which the account is below its
    bound. If none gets it there, nothing is cut.
  - A database in the trash keeps its whole history for its seven days.
  - Once there is room, or somebody else pays, a database keeps as much as it is set to again. What was cut doesn't come
    back.
- SQLite keeps the pages of what was deleted for what comes next, and is as large as before: the same database goes on
  in them. `VACUUM` gives them back to the account's others.
- Past either, a new database or a branch is refused with 409 `limit_reached`, which says which limit and which
  plan. A restore makes no database that counts, and going back to before what filled a database is a way out: only
  the trash, where it puts what was there, can refuse it.
- Past the storage, the account's databases **don't grow**: roll sqlite answers `SQLITE_FULL`, "the database may not
  grow any further", MySQL 1114, "The table is full". Reads, deletes and drops go on, and so does everything after enough was deleted
  (below). An open database is told how many bytes are left, when it's opened and about every minute, or every 15 seconds while there are
  none, and a statement that comes to that end fails with
  the same error and is undone, whoever else has a transaction open. What is left is the account's: each of its open databases may use
  it up until they are told again, so several together can go past it, each by as much as was left. At worst an account on the free plan
  fills ten roll mysql databases in the same minute: that's ten times 500 MB, if they are written that fast. Then it is refused until it
  stores less than it may again, whichever node its databases are on or move to, and error 1114 says how much it is over. A large statement
  that was refused counts until its transaction is over, or idle for ten minutes: until then others may be refused too early. (Not
  bound by this, but by what an account may have with its history: a branch that writes over what it shares with its parent. Its size stays.)
- An account's limits hold for a database from its first statement. If its project went to another account while a MySQL database slept,
  and nobody has heard of that when it's opened, the old account's hold for up to about a minute and a half more, never none
  (`Stored::room` in `mysql-control/src/engine.rs`).

### When there is room again

An account that is full and makes room can write again **within 90 seconds**, in all of its databases that are open, without doing
anything else. What takes that long is that its databases hear of it: every 15 seconds while the account is full and they're in use, on
each node (`SOON` in `crates/tenant-control/src/control.rs`).

- **Dropping or emptying a table, or deleting a database**, makes room at once, with the next time it's counted. An `ALTER TABLE` that
  writes the table anew doesn't: it needs room for the new one first, and is refused. What is in the trash
  doesn't count towards what is stored; it does towards the number of databases and towards all of it together (above).
- **roll sqlite**: what was deleted is free in the same database at once. The account's others get it with `VACUUM`, which also works
  while the account is full.
- **roll mysql: deleted rows** lie in the database's files until they are written anew without them (`crates/kv-store/src/freeing.rs`).
  While a database is full that is done ahead of time, a second after the deletion, and only where it's worth it: **once about 2 % of
  what the files hold is deleted**. Less than that adds up, over any number of statements and also when the database moves to another
  node, which looks for it once somebody is refused in that database there: the 90 seconds begin then. Error 1114 says how much too much there is, and why there is no room yet: too little was deleted, or an open transaction still reads what was (what it sees
  stays for it, until it ends).
  - Who fills and deletes again and again has at most 1 GB written anew for that at once, on a node and for all of the account's
    databases together, and as much more in an hour (`StoreOptions::freeing_bytes`). After that it may take **up to an hour** until
    what was deleted makes room, and longer in an account of many gigabytes, which has more to write anew. The error says that too, and the node's log once. An account that is always full and deletes a little
    each time meets this: with 500 MB of log lines, say, of which it deletes the oldest again and again, it has room soon about twice,
    and from then on about every half hour. It helps to delete more at a time, or to keep below what the account may store.
  - An `UPDATE` that makes rows smaller isn't counted as a deletion: what it frees comes with the merges that are due by themselves.
  - Large values (over 32 KB) lie together in files of their own. What is left of such a file is moved by the same rule.
  - In a branch, and after a restore, what it shares with where it came from doesn't count as the account's, so deleting it makes no
    room, and nothing of it is written anew for that. Error 1114 says so.
  - It's done for one account at a time on a node, in turns, beside the merges that are due by themselves.
  - A database whose last client left meanwhile goes to sleep only once it's done, 90 seconds later at most (`AT_WORK` in
    `crates/mysql-server/src/node.rs`). One that moves to another node moves at once, and goes on there.
  - Going back to before a deletion works as ever: what was written anew replaces nothing in the history.

## Bills and the spend cap

**Nothing is charged, and no spend cap holds for these databases, while there are no prices.** They are one table,
`PRICES` in `crates/tenant-control/src/billing.rs`, and it is empty: no answer, page or bill says what anything costs.
What an account may have (above) is what bounds it until then: both products may start free within that, before they are
charged for (decided 2026-12-27).

**What everybody uses is recorded from the first day**, so that it can be said later what a price would have brought in.
The record is `usage_days` in each product's catalog: a database has a row for a day on which it did something, or on
which what it stores or who pays for it changed. A row holds until the next one, so a database that sleeps has none, and
costs nothing for it.

- **What**: queries, rows read, rows written, commits, wakes, working time, and the bytes on its bill (above). While a database is open,
  what it grew by is an estimate, taken once a minute while it's used, and its next close says the number.
- **A query over HTTP that is asked of the next owner** because its database moved (`run_on_owner`) is counted by both: as two queries, and
  with the rows that the first had read.
- **A database that sleeps** gets smaller while its history grows old. The collection of garbage says so (`Collected::shorter`),
  and its bill follows from that day on.
- **Who paid**: the account when the day ended. A database that goes to another project is on that one's bill from that
  day on, also while it sleeps. When a whole project goes to somebody else, it's seen at the database's next use, or by
  the next daily pass.
- **One that is gone for good** stays on the bills of its days: its rows are kept for 400 days, with nothing stored from
  the day it went.
- `Catalog::used_on(day)` adds up a day by account. That is one query, and any day that is recorded can be asked for.

Once there are prices, housekeeping writes each day that ended to billing, from the day they came (never what was used
before): an account's stored bytes, rows read and rows written, one line each, whose key makes a second try harmless
(`Control::bill`, once a day on one node, asking the catalog and never object storage). They are at list price then, on
the summary and the statements beside every other product's ([docs/billing.md](../billing.md)).

**At its spend cap** an account's databases have, from then on:

- No new database and no branch: 402 `spend_cap_reached`, as everywhere in roll.
- No growth: writes that need room are refused as they are past the storage limit, with the same error.
- Everything else goes on: reads, exports, deletes and going back to an earlier moment. **That reads go on is
  decided** (2026-12-27), so that nobody is locked out of their own data. It costs roll something, which is bounded by an
  account's share of a node.
- Nothing is deleted, and what is used beyond the cap isn't charged that month: overage stops at the cap. Raising it, or
  a new month, opens everything within a minute.

Not there yet: the page of a database doesn't say that its account is at the cap, and an account's page of usage has these
two products only once there are prices.

## What it costs, and proposed prices

**The prices are proposed, not decided**, and are here only: the code has none, and nothing is charged (above).

| | Proposed | What roll pays for it (us-east-1, list) |
| --- | --- | --- |
| Storage | $0.25 per GB-month | S3 Standard $0.023 per GB-month |
| Rows written | $1.00 per million | the log's uploads, and merging |
| Rows read | $0.001 per million | CPU, and reads that miss the caches |

- **A row** is a row of a table or an entry of an index that a statement read or wrote, whether or not
  it was in the answer, and also when it was taken back. Both products count so, and the answers of
  `query` say it for each statement.
- **Storage.** A GB of data is more than a GB stored: its history, and layers not merged yet. At twice
  the data, a GB costs roll $0.046 a month, so the price covers it 5 times.
- **Rows written.** Uploads are shared by the node, at most `1000 / min_gap` = 20 a second, so a node
  that commits without a break pays 20 × 3,600 × 730 × $0.005 / 1,000 = **$263 a month**, whatever
  the traffic. 100 rows a second across all its databases (263 million a month) bring that in.
- **What loses money** is a lone commit: one that shares its upload with nobody costs $5.00 per
  million, for the $1.00 of its one row. Databases that commit together share it, and it's cents. The
  loss is bounded: a node uploads at most 20 times a second, the $263 above.
- **Waking** a database with one write is 3 PUTs today, $15 per million (`tenant-log` is to bring that
  to 1, and a wake that only reads to none). It isn't charged. One woken every minute of a month
  costs $0.66, which is why a free database needs a limit on wakes before it's offered.
- **What decides it.** Usage counts `commits`, `wakes` and working time (`work_ms`) beside rows, by database and day, so that the
  prices can be set on real numbers: a price for each commit or wake, or rows only.
- **Working time is counted and has no price**, as nothing has one yet. It is the processor time that a database's statements had on
  roll's nodes: from the command as it was read to the answer's rows, also of a statement that failed, was stopped, or whose
  client left. No waiting is in it (for a lock, storage, the client, a turn), and nothing roll does by itself: opening and closing,
  merges, uploads. Both products mean the same by it. TLS, the login, and for roll sqlite what rolld does beside SQLite's process
  aren't in it. For roll mysql neither are rolling back what a connection leaves open when it ends, and compressing an answer.
- **To be settled before working time gets a price:** roll mysql bills the first piece of a command, until it first gives its
  thread back, by the clock on the wall, and what comes after by the processor's. On a node with more to do than processors a
  piece may wait in the middle, and that wait is billed: commands of 4 ms were told as five to six times what they had beside three
  times as many busy threads as processors, and commands of 40 ms in eight pieces as about twice (debug build, one machine, a clock of
  10 ms). To read the processor's clock from the start would cost point reads 2 to 3% (28
  December 2026, x86-64 and arm64).
- **Once rows have a price, working time needs one too.** A long function over few rows reads next to nothing and works for half a
  minute. And where roll can't learn how many rows a request read (roll sqlite's, whose process had to be ended), its working time is
  all there is.
- **Rows read.** A core that scans a million rows a second costs about $0.04 an hour, $0.000011 per
  million; the rest is for reads from object storage: at 100 rows a block, a million rows read one
  block at a time is 10,000 GETs, $0.004. That case costs more than its price. Caches and scans in
  order (many blocks a request) are what keep it rare; it has to be measured before the price is
  decided.

This is arithmetic from the design. `tenant-log`'s cost example prints what is really uploaded.
