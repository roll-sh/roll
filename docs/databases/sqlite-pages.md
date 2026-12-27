# roll sqlite: how pages are stored, and what that costs

`crates/sqlite-store` keeps SQLite's 4 KiB pages in object storage, on `tenant-log`. How it works is in the crate's documentation (`src/lib.rs`, and each module's own). This page has what it was measured to cost, and what a caller must know.

## What a caller must know

- **Tell a client only what is durable.** `Writer::commit` lets the next writer in at once, so a writer may read a commit that isn't in object storage yet. Before an answer goes out, wait for `Db::durable` of the version it was read or written at. A snapshot from `Db::snapshot` is always of a durable version.
- **Before closing a database nobody uses, wait for `Db::settled`.** Requests go on being served meanwhile. After a large import it lets the merges finish; without it the next wake-up reads an index for each of many layers. A node that goes down calls `Db::close_soon` instead.
- **When `Db::lost` resolves, or an operation answers `Fenced` or a failed write, drop the `Db`** and open the database again. The same after a `close` that failed: the log has everything acknowledged.
  A state (a flush, a merge, the layers of a large transaction) that couldn't be stored ends the open database too, whatever the error was: it may be stored and only the answer lost, and then what it let go of may be deleted at any moment (`tests/back.rs`). A state that waits for its turn meanwhile isn't stored any more. See "When storage is away".
- **Don't hold a snapshot for a day.** What it reads is kept for the log's quarantine (24 hours) after a merge replaced it, not longer.
- A restore is a branch at a moment that takes the old database's place in the catalog.
- The disk cache's directory belongs to one process.

## Measured

2026-12-26, `cargo run --release -p sqlite-store --example cost`, on a 4 vCPU cloud machine. Object storage is a model in memory: 25 ms to the first byte of every request and 90 MB/s for each. Time is virtual, so round trips are exact. It hasn't been run against real S3.

**The first point read of a sleeping database** (page 1, then from a table's root to the row's leaf), with every cache empty. Two of the round trips are `tenant-log` reading the manifest and taking the database over:

| database | round trips | ms | requests | KB read | our own time | the next wake-up, another row |
| --- | --- | --- | --- | --- | --- | --- |
| 40 KB | 2 | 52 | 1 GET, 1 PUT | 43 | 1.1 ms | 52 ms, 1 GET, 1 PUT |
| 1 MB | 2 | 56 | 2 GET, 1 PUT | 420 | 0.7 ms | 56 ms, 2 GET, 1 PUT |
| 100 MB | 3 | 79 | 3 GET, 1 PUT | 164 | 2.1 ms | 79 ms, 4 GET, 1 PUT |
| 1 GB | 3 | 82 | 6 GET, 1 PUT | 1,523 | 4.2 ms | 82 ms, 7 GET, 1 PUT |
| 5 GB | 3 | 82 | 22 GET, 1 PUT | 8,020 | 8.2 ms | 82 ms, 23 GET, 1 PUT |

A session that only read costs one more PUT at its close. "Our own time" is one run of each, with two other measurements running beside it.

**A scan of a sleeping database.** sqlite-worker's `how_long_a_wake_up_takes` (real SQLite in its process, a table of 60,000 rows whose pages lie between an index's, 11 MB, 30 ms a request, release build, the same machine):

| | time | requests |
| --- | --- | --- |
| each run of pages asked for after the last came (before) | 1.2 to 2.8 s | 22 to 96 GET, mostly over 80 |
| read ahead | 0.2 to 1.4 s, mostly under 0.7 s | 10 to 18 GET |

Of that, waiting for object storage is about 0.2 s: in virtual time a like scan of 4,000 pages takes under seven round trips and 14 GETs. The rest is the machine's: without any latency the first scan of a process took 0.3 to 1 s there and the second 0.1 s. A scan is followed through the b-tree's inner pages, 16 pages ahead at first and up to 2,048 (8 MiB), in requests of up to 512 pages. On their way at once is at most a quarter of the node's page memory, and for one database a quarter of that (64 and 16 MiB by default). The first point read makes no more requests than before (3 to 6 GET).

**What a small commit uploads.** The pages real SQLite changes in a table of 100,000 rows with an index, 400 commits of each kind, each uploaded alone:

| commit | pages changed | whole pages | LZ4 pages | our frame | our upload |
| --- | --- | --- | --- | --- | --- |
| update one row's counter | 2.0 | 8,192 B | 4,112 B | 17 B | 155 B |
| insert a row (table and index) | 3.2 | 12,922 B | 5,704 B | 905 B | 787 B |
| delete a row | 3.0 | 12,298 B | 7,060 B | 415 B | 532 B |
| change a row's text | 2.0 | 8,171 B | 4,104 B | 164 B | 282 B |

"Whole pages" is what a store of pages uploads without compression, "LZ4 pages" with it, page by page. Both are computed from the same pages, not measured on LiteFS or Litestream.

**Storage and requests over time.** 60,000 commits of two pages each to a 40 MB database (which compresses to 17 MB), after garbage collection:

| history kept | stored before | stored after | requests for layers and manifests, per 1,000 commits | $ per million commits | $ with the log's uploads |
| --- | --- | --- | --- | --- | --- |
| none | 16.8 MB | 16.3 MB | 0.7 PUT, 13.8 GET | 0.009 | 0.059 |
| a day | 33.6 MB | 35.9 MB | 0.7 PUT, 15.0 GET | 0.010 | 0.060 |

A branch adds about 2 KB.

How many commits share an upload of the log is up to the node's traffic, so the last column assumes one for every 100. A large import takes its size twice while the history before it is kept: the layers it was committed in, and the parts they were merged into.

## When storage is away

2026-12-27, `tests/store.rs`, `a_state_that_isnt_stored_ends_the_open_database_and_costs_no_commit` (virtual time), and requests through sqlite-control on one node, 20 s long with its log's `answer` at 5 s instead of 60.

- **A state is tried six times, with 1.6 s of pauses in all**, each try with the storage client's own retries (up to ten, or three minutes). So an outage that the client rides out ends nothing. Where every request is refused at once, the database was given up 1.8 s after the commit that made the flush due. Before 2026-12-27 it went on, until a commit that waited for the same manifest gave up after 60 s.
- **No acknowledged commit is lost, and none is said to have failed that may be stored.** The log decides: a commit that waits hears that it's stored, or `Unknown`. A large transaction whose layers couldn't be named isn't in the log yet, so that one did fail.
- **Only databases with a state on its way are given up.** Another one on the same node was read all the time.
- **Nothing is opened again by itself.** An open that fails costs one or two requests, one open at a time for a database, and is made only for a request of a client: 951 GETs for 951 refused requests, as many as before.
- **The price: what memory could still serve fails sooner.** While nothing can be read, a database that was given up can't be opened, so its reads fail until storage is back. If only the manifest can't be written, a node of its own opens it again and its readers noticed nothing (570 of 570 answered). In a cluster the open that follows claims the database, which writes the manifest, so there reads wait for that too.

## Limits

- A database holds at most 100 GiB. A transaction may be larger than memory: it writes its pages to layers of its own from 4 MiB on.
- Three round trips to the first row hold while the inner pages of the b-trees fit in 8 MiB compressed, about 5 GB of tables as measured above (an estimate for others: long keys in indexes take more). Beyond that a page that no wake-up has read lately may take one more.
