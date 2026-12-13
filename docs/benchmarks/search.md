# roll search vs Elasticsearch 9.5.5 and OpenSearch 3.9

`scripts/bench-search.sh` runs every benchmark here against roll search (`search-dev`, release
build, `--data-dir` so it persists like Elasticsearch) and Elasticsearch 9.5.5 (the official
image, 2 GiB heap, security off), each in a Docker container pinned to the **same CPU set and
memory limit**. Raw outputs are in `target/bench-search/` on the machine that ran them.

## Hardware and software

| | |
|---|---|
| CPU | Intel Xeon W-2295, 18 cores / 36 threads, 24.75 MiB L3 (one socket) |
| memory | 125 GiB |
| disk | md RAID (shared, busy) |
| OS | Debian 13, Linux 6.12, Docker 29.9.2 |
| targets | each `--cpuset-cpus 10-13,28-31` (4 cores, 8 hardware threads; `14-17,32-35` since round 2), `-m 4g` |
| Rally | elastic/rally 2.13.0 (`--pipeline=benchmark-only`), `--cpuset-cpus 6-9,24-27`, `-m 4g` |
| roll | rustc 1.99.1, `cargo build --release`, mimalloc |
| Elasticsearch | `docker.elastic.co/elasticsearch/elasticsearch:9.5.5`, `-Xms2g -Xmx2g` |

The machine is shared with many other build and test jobs: during these runs its 1-minute
load average was 40–49 on 36 threads, and every CPU, the pinned ones included, was 75–100%
busy. Absolute numbers are therefore slower and noisier than on an idle host. What keeps the
comparison fair is that both targets get the identical CPU set and memory and **run
alternately**: the micro suite alternates per workload, Rally per round (and who goes first
alternates between rounds), so drift over minutes hits both alike. Each table reports medians
over rounds with the min–max spread; trust a difference only where the spreads do not overlap.

## Methodology

- **Micro suite** (`scripts/bench-search.sh micro`, `scripts/bench-search.py`): one shard, 50,000
  generated documents (5-word `title`, 30-word `body` from a 5,000-word Zipf vocabulary, keyword
  `cat`, `long`, `double`, `date`), 3 rounds; each round recreates the index on both targets
  (bulk timed with bodies pre-serialized) and runs every query workload 200 times (after 30
  warm-up requests) on roll, then on Elasticsearch, before the next workload. Both answer the
  identical seeded query sequence. Plain aggregation rows repeat the same body, so both serve
  them from the shard request cache; `(no cache)` rows pass `request_cache=false`. The suite
  also reads each container's cgroup `cpu.stat`: server CPU time per request, which a busy
  host distorts much less than wall time.
- **Rally** (`scripts/bench-search.sh rally geonames 2`): the standard `geonames` track,
  default challenge (`append-no-conflicts`), `ingest_percentage:10` (1,103,000 documents,
  about 330 MB of JSON; 5 shards, 0 replicas as the track sets them), no target throughput (so
  service time is what each side can do), bulk warm-up shortened to 10 s (the track's 120 s is
  longer than the whole subset takes to index).
  `http_logs` (`scripts/bench-search.sh rally http_logs 2` with
  `RALLY_PARAMS=ingest_percentage:2 RALLY_INDICES='logs-*,reindexed-logs'`): the default
  challenge on the first 2% of the corpus (4,948,746 log lines: all of `logs-181998` and the
  first 2.24M of `logs-191998`; 5 shards each), every operation unthrottled (the script drops
  the track's hard-coded `target-throughput`s, which are sized for the full corpus). It adds
  what geonames lacks: time-series sorts with `search_after`, sorts on a keyword the documents
  don't have, `match_only_text`, ip fields, an hourly `date_histogram` and force-merged
  1-segment sorts. The other standard tracks ship as single 1–10 GB compressed files that Rally
  decompresses whole before indexing any subset; `RALLY_DOCS=<n>` (`bench-search.py
  rally-subset`) instead streams the first n documents of each large corpus once into the data
  directory and points the local track copy at them, so `nyc_taxis` (10M docs), `so` (3M),
  `noaa` (5M), `nested` (2M), `pmc` (100k), `so_vector` (200k), `dense_vector` (1M) and the whole
  `percolator` corpus run here (round 6).
- **Indexing** (`scripts/bench-search.sh ingest`, `bench-search.py ingest`): one Rally corpus
  file in 5,000-document bulks at 1, 8 and 32 clients against both targets, interleaved per
  round: throughput, per-bulk service time percentiles, the final refresh, and server CPU per
  document during the load and again after merges settle.
- **Footprint** (`scripts/bench-search.sh footprint`): RSS of the server process (largest
  `VmRSS` in the container's cgroup) idle and with a loaded, force-merged 50k-doc index; store
  bytes per document; cold start: roll unloads an idle cluster after 2 s
  (`--idle-unload-ms 2000`) and the next request wakes it from its data directory; Elasticsearch
  has no unload, so its cold start is a node restart until the first search answers.
- **Profiles**: `perf record --call-graph dwarf` from a privileged container (`perf` is not
  usable from the host shell) against a `search-dev` pinned to other CPUs, with the geonames
  subset loaded by a small script; A/B numbers in the tuning log are server CPU time per
  request (sum of the process's threads' `schedstat` run time) of two binaries loaded with the
  same data and measured interleaved.

## Size ceiling (2026-12-02)

How big can one cluster get on one roll node before something breaks or degrades badly? A
cluster lives on one node (the holder of its lease, docs/search/architecture.md "On the fleet"),
and so do all its shards. This section measures one shard as it grows under sustained bulk
indexing. It uses short runs at 1, 2, 4 and 8 GiB, and extrapolates the larger sizes from those
curves (it doesn't load one huge index).

### The answer

- **Nothing broke at the largest size measured.** One shard took 65.9M log documents (9.71 GiB
  stored) in 17 minutes on 4 cores. It indexed 40,000–100,000 documents a second, depending on
  other tenants' load, and 64,600 a second on average. No bulk failed and nothing was refused with
  a 429. `_count` equalled the acknowledged documents (65,945,000), and anonymous memory peaked at
  1.8 GiB.
- **Merging degrades first.** A persistent shard merges with one thread. At full indexing speed,
  segments pile up at about 4 a second: 592 at 1 GiB, 2,100 at 4 GiB and 4,406 at 9.7 GiB. Every
  query that walks the segments slows down with them. A top-10 match took 3.4 ms on a merged 4 GiB
  index, 123 ms with 2,100 segments, and 383 ms with 4,406. At a steady 20,000 documents a second,
  the one thread kept up (11–91 segments). A build with 4 merge threads kept up at full speed
  (21–172 segments up to 4 GiB). It spent more CPU a document on merges (84–105 µs, against
  60–72), so its peak indexing rate was 15–30% lower. Since then, persistent shards merge on
  more than one thread under a node budget ("Merge threads" below): at about 34,000
  documents a second, 14–50 segments past the first minute (21 at the 1 GiB checkpoint) against
  308–461 at the checkpoint on one thread.
- **Aggregations over every document grow linearly with the documents.** A `terms` or
  `date_histogram` over the whole shard costs 20–50 ns a document on one core, whatever the
  segment count. That is 0.25 s at 7M documents, 0.6–1.0 s at 28M and 2–2.6 s at 66M. On these
  documents, a 50 GB shard (about 340M) would take 7–17 s per full-range panel. That is the
  practical limit for a dashboard over one shard.
- **A takeover or a replaced node waits for the whole shard.** With the local cache empty, the
  first query came after downloading every segment: 0.8 s at 1 GiB, 2–5 s at 4 GiB, and 24 s at
  9.7 GiB with 4,406 segments. The object store was a directory on the same disk, so these are
  lower bounds: S3 is slower per byte and per object. A restart that keeps the local cache
  answered in 45–256 ms on merged indices, and in 1.8–6.5 s with 4,406 segments to open.
- **Memory doesn't limit the size.** Segments are memory-mapped files, so the page cache holds
  them and they aren't part of the process's heap. A shard being written held 0.85–1.85 GiB of
  anonymous memory at every size: indexing buffers and merges. What a loaded shard keeps on its
  heap for its segments was 3.5 MB at 1 GiB and 18 MB at 4 GiB with 11–172 segments, and 416 MB
  with 4,406 segments.
- **The WAL stays bounded.** A shard commits once it holds 64 MiB in memory or once its log is
  60 s old, so the WAL never holds more than about a minute of writes: 150–606 MiB at its peak in
  these runs. Crash recovery replays at most that.

### Compared with Elasticsearch's shard sizing

Elasticsearch and OpenSearch publish shard-size guidance:

- 10–50 GB per shard;
- under 200M documents per shard;
- historically about 20 shards per GB of JVM heap (Elasticsearch 8 replaced this with per-field
  heap costs).

roll has no heap rule. The limits that apply instead:

| limit | Elasticsearch / OpenSearch | roll, as measured |
| --- | --- | --- |
| shard size | 10–50 GB | measured to 9.7 GiB; nothing broke |
| what bounds a shard | heap, recovery time | full-range aggregation time (20–50 ns a document per shard), takeover download time, and with today's single merge thread, the indexing rate |
| memory | ~20 shards per GB of heap (older guidance) | 0.85–1.85 GiB while a shard is written; 3.5–18 MB of heap per merged GiB at rest; segments live in the page cache |
| sustained indexing | per node | one shard, 4 cores: 40,000–100,000 docs/s unthrottled, 60–72 µs of CPU a document including merges (84–105 µs with 4 merge threads); one merge thread keeps up at 20,000 docs/s, not at 40,000+ |

**The recommendation that follows:**

- Keep a shard under about 10 GiB (about 65M log documents like these). Use more shards beyond
  that: a search runs its shards in parallel.
- Sustained indexing past about 20,000 documents a second per shard needs merges on several
  threads ("Merge threads" below); on one node, several such shards share its merge pool.
- For a dashboard budget of a second, plan about 30M documents per shard for full-range
  aggregations.

These numbers come from one shard on a 4-core cgroup. Several shards and several tenants on the
same cores are measured below ("Several shards", "Several tenants", 2026-12-07); the runs on S3
wait for credentials ("On S3").

### Method

`scripts/bench-search-size.sh` (harness `scripts/bench-search-size.py`):

- **Server.** A release `search-dev` (`53d7e33019`) with `--data-dir`, so objects go to
  `<data>/objects`, a directory on the same disk. It runs in a `systemd-run --user` unit with an
  8 GiB memory limit, pinned to CPUs 14-17,32-35 (4 cores / 8 hardware threads, as in the rest of
  this page). The harness reads the unit's own cgroup (`memory.stat` anon and file, `cpu.stat`).
- **Clients.** 8 bulk clients pinned to CPUs 10-13,28-31, each sending 5,000-document `_bulk`
  requests (`create`, auto ids).
- **Documents.** `scripts/bench-search-ecs.py`'s access log, about 450 bytes of JSON each, with
  real-time timestamps, generated as they're sent. The index has one shard, no replica, the
  strict ECS mapping and default settings (refresh 1 s, request durability).
- **Every 5 s.** The harness records acknowledged documents, `_stats` (store, segments, merges,
  translog), the server's memory, the server's CPU, and the *foreign cores*: busy time on the
  server's 8 CPUs that wasn't the server.
- **The probe.** One query a second from the mix below runs throughout, so latency is also known
  while indexing runs.
- **Checkpoints.** When the store passes 1, 2, 4 and 8 GiB, indexing pauses. The mix runs for 10 s
  at 1 client and 10 s at 8 clients (`request_cache=false`), then indexing resumes.
- **At the end.** Cold starts: (a) two restarts on the same data directory, and (b) two starts
  with the local cache deleted. Each times the first and second query from the port opening.
  Then a *quiet* bench, which waits until no merge runs: a checkpoint's bench shares the CPUs
  with the merges that indexing left running.
- **The query mix.**
  - `text_match`: a top-10 `match` on `message`;
  - `filter_count`: two term filters with `track_total_hits` (about 0.08% of documents match);
  - `discover_60s`: the last 60 s sorted by `@timestamp` desc, 50 hits;
  - `agg_terms_all`: two `terms` over every document;
  - `agg_histo_all`: a 1-minute `date_histogram` with an `avg` over every document;
  - `agg_recent_5m`: a 10 s histogram with `terms` over the last 5 minutes. Because the data
    is minutes old, that is most of the index.

Three runs, one per configuration (the host was shared throughout, load 20–100):

| run | build | indexing | ran | size | load (1 min) | foreign cores on the server's 8 CPUs |
| --- | --- | --- | --- | --- | --- | --- |
| run1 | as shipped (1 merge thread) | as fast as it takes | 1,021 s | 65.9M docs, 9.71 GiB | 42–94 | 0.3–5.4 |
| run2b | experiment: 4 merge threads (`ROLL_EXP_MERGE_THREADS`, not in `main`) | as fast as it takes | 535 s | 28.4M docs, 4.0 GiB | 44–76 | 0–4.3 |
| run3 | as shipped | 20,000 docs/s | 361 s | 7.2M docs, 1.02 GiB | 20–77 | 1.3–6.1 |

Checks on every number:

- Every bulk and query returned 200. `_count` matched the acknowledged documents in every run,
  and the `terms` aggregation's buckets summed to the document count.
- **Limiter.** Indexing was CPU-bound. The server used 3–7.8 of its 8 threads, and the rate
  followed the foreign cores (100,000+ a second at under 1 foreign core, about 40,000 at 5).
  The clients weren't the limit: their generator does about 55,000 documents a second per
  process.
- **Repeats.** One run per configuration, so read the indexing rates as ranges with their load.
  The segment-count effect is 25–100×, far outside that noise.

### Growth (run1: as shipped, unthrottled)

| indexing s | docs | store | docs/s (last ~60 s) | segments | anon memory | foreign cores | load |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 66 | 3.0M | 0.44 GiB | 45,082 | 157 | 694 MiB | 3.5 | 65 |
| 188 | 11.6M | 1.70 GiB | 85,000 | 728 | 1,137 MiB | 0.5 | 73 |
| 309 | 21.4M | 3.16 GiB | 63,197 | 1,414 | 993 MiB | 4.1 | 59 |
| 431 | 29.3M | 4.31 GiB | 67,049 | 2,034 | 1,074 MiB | 2.7 | 73 |
| 553 | 39.3M | 5.79 GiB | 82,705 | 2,974 | 1,415 MiB | 0.9 | 53 |
| 675 | 49.2M | 7.25 GiB | 71,148 | 3,589 | 1,362 MiB | 4.1 | 54 |
| 798 | 56.2M | 8.26 GiB | 57,097 | 4,082 | 1,245 MiB | 4.9 | 77 |
| 922 | 61.5M | 9.05 GiB | 40,164 | 4,207 | 1,282 MiB | 5.4 | 94 |
| 1,021 | 65.9M | 9.71 GiB | 49,167 | 4,406 | 1,469 MiB | 3.1 | 82 |

- **Stored size.** 150–158 bytes a document (about a third of the JSON), the same in every run.
- **Bulk latency.** A 5,000-document bulk took 0.3–0.85 s at p50 per 2-minute window, and at most
  1.46 s at p99. It didn't grow with the index; it followed the foreign load.
- **run2b** (4 merge threads) indexed at 35,000–70,000 a second per minute, under similar foreign
  load (0–4.3 cores). Its 5-second peaks at no foreign load were 75,000–93,000, where run1's
  reached 113,000–122,000 at under half a core. It kept 21–52 segments to 2.5 GiB and 102–172 at
  3–4 GiB, with 3–4 merges running.
- **run3** (20,000 docs/s) stayed between 11 and 91 segments.

### Queries by size

p50 at 1 client, in ms; the last row is the whole mix's throughput at 8 clients.

| query | 1 GiB, 7.2M, 15 segments (run3, quiet) | 4 GiB, 28.4M, 27 segments (run2b, quiet) | 1 GiB, 7.1M, 592 segments (run1¹) | 4 GiB, 27.4M, 2,100 segments (run1¹) | 9.7 GiB, 65.9M, 4,413 segments (run1¹) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `text_match` | 2.4 | 3.4 | 46.6 | 123 | 383 |
| `filter_count` | 3.3 | 9.9 | 20.4 | 76 | 194 |
| `discover_60s` | 2.5 | -² | 4.8 | 8.7 | 31.6 |
| `agg_terms_all` | 245 | 583 | 207 | 850 | 2,003 |
| `agg_histo_all` | 362 | 1,040 | 298 | 1,340 | 2,624 |
| mix at 8 clients | 29.5 q/s | 6.6 q/s | 21.1 q/s | 7.9 q/s | 4.9 q/s |

¹ run1's checkpoints ran with one merge still going (1 of the 8 threads) and 2.7–4.8 foreign
cores; run1's segments never merged down, so those columns are what its users would see.
² The quiet bench ran minutes after the last write, so the 60 s window held 4 documents: no
number.

- **Selective queries at a stated latency.** At 8 clients on the merged indices, `text_match`,
  `filter_count` and `discover_60s` stayed at a p50 of 1–20 ms and a p99 of 10–40 ms. The mix's
  throughput is set by the full-range aggregations: at 8 clients they took 0.37–0.59 s at p50 at
  1 GiB, and 1.3–2.8 s at 4 GiB.
- **While indexing.** The probe saw much slower answers, because searches share the CPUs with
  indexing. At full speed (run1, run2b), even `text_match` took 0.3–0.6 s at p50 up to 8 GiB, and
  1.4 s past it with run1's backlog of segments.
  At 20,000 docs/s (run3) it took 91 ms at p50, where the same index answered in 2.4 ms with
  nothing writing (follow-up 2).

### Cold start at size

First and second query after the port opens; two starts each.

| index | segments | (a) restart, local cache kept: first | second | (b) local cache empty, all from the object store: first | second |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1.02 GiB, 7.2M (run3) | 15 | 45 / 57 ms | 3.4 ms | 741 / 842 ms | 3–4 ms |
| 3.98 GiB, 28.4M (run2b) | 27–44 | 256 / 56 ms | 3–4 ms | 1,950 / 5,046 ms | 3–4 ms |
| 9.71 GiB, 65.9M (run1) | 4,406 | 6,518 / 1,833 ms | 322–338 ms | 23,483 / 24,743 ms | 294–319 ms |

- **Merged indices.** (b) costs 0.5–1.25 s a GiB from a local directory: on S3, a 10 GiB shard
  would take tens of seconds, and a 50 GiB one minutes. "Cold start at size" (item 16) explains
  why: a shard waits for every segment before it opens.
- **Many segments.** With 4,406 segments it costs 2.4 s a GiB, and opening them costs seconds even
  from the local cache.
- **Restarts.** (a)'s restarts likely still had the segments in the page cache.

### Disk and object storage

- **Local disk.** It must hold the whole loaded shard: the cache never evicts a file a reader maps,
  so `--search-cache-bytes` (10 GiB) isn't a cap on a loaded index. Merged-away segments stay
  cached up to that budget: run2b's cache directory was 10.65 GiB for a 4 GiB index.
- **Object storage.** It holds the live segments, merged-away segments until garbage collection
  takes them, and the WAL inside the history window:
  - after run1's 19 minutes: 20 GB of segment objects (9,626, of which 4,406 were live) and
    5.1 GB of WAL for a 9.71 GiB index;
  - `search-dev` runs no garbage collection. On rolld, garbage collection runs hourly with an
    hour's grace, so a shard under sustained indexing keeps 1–2 hours of merge output in object
    storage beside its live size.

### What limits each, in short

| measure | what limits it | evidence |
| --- | --- | --- |
| largest index | nothing reached at 9.7 GiB; by extrapolation, aggregation latency and takeover time, not memory | anon flat at 0.85–1.85 GiB; aggregations linear; download time linear |
| documents and stored bytes | 150–158 B a document; local disk must hold the loaded shard | run1–3 |
| sustained indexing | CPU (60–72 µs a document with merges on one thread, about 105 with merges that keep up); beyond ~20,000 docs/s per shard, one merge thread falls behind | run1 vs run2b vs run3; "Merge threads" |
| queries at a latency | segment count while merges lag; full-range aggregations at 20–50 ns a document | the queries table |
| memory | not a limit at these sizes | 8 GiB cgroup never neared on anon |
| the WAL | not a limit: at most ~60 s of writes | peaks of 150–606 MiB |
| object-storage round trips | cold start and takeover: one download per segment before the first query | 0.8 s at 1 GiB to 24 s at 9.7 GiB from a local directory |
| heap breakers | not reached by this mix (aggregations of low cardinality); see follow-up 3 for containers | no 429 in any run |
| cold start | bytes and segment count | the cold start table |

### Follow-ups found

1. **Persistent shards merge on one thread.** `search-server/src/persist/mod.rs`'s
   `shard_config` sets `merge_threads: 1`. The shard's own default is `(cores / 2).clamp(1, 4)`,
   Elasticsearch's default, and `index.merge.scheduler.max_thread_count` isn't read. With 4
   threads, segments stayed at 21–172 at full speed instead of 2,100 at 4 GiB, for about 40%
   more CPU a document. It's a one-line change, but on a fleet merges are CPU a tenant doesn't
   pay for per request, so it needs a fairness decision: a node-wide merge pool, or threads sized
   to a cluster's plan. Done after this section: a node-wide pool with a fairness rule ("Merge
   threads" below).
2. **Searches wait behind indexing on a busy node.** Elasticsearch gives searches and writes
   separate thread pools. On roll, while a shard indexed at full speed, a top-10 match took
   0.3–0.6 s, and 91 ms at 20,000 docs/s, against 2.4 ms with nothing writing. Done since:
   "Searches ahead of bulk" below (at 20,000 docs/s, a p90 of 12–13 ms against 173).
3. **`search-dev`'s memory budget ignored the cgroup** (fixed since). The breakers' node budget
   was half of `/proc/meminfo`'s total, not the container's limit, so in an 8 GiB container they
   believed they had 62 GiB. The node's memory is now the lower of `MemTotal` and the lowest
   cgroup v2 `memory.max` from its own cgroup up, for `search-dev` and rolld alike (rolld's
   `--search-memory-mb` still overrides it).
4. **Still to measure:**
   - the cold start on S3 at 4–10 GiB;
   - several shards and several tenants on one node (`FairScheduler` hands out turns per request,
     not CPU): measured since ("Several shards", "Several tenants");
   - the indexing rate at which one merge thread stops keeping up (between 20,000 and 40,000
     docs/s here);
   - a high-cardinality aggregation against the request breaker;
   - Elasticsearch at the same sizes.

### Merge threads (2026-12-02)

Follow-up 1, built: a persistent shard with merges to do runs one on a thread of its own, and
each merge beside it takes a thread from the node's pool of `cores / 2`, at most
`clamp(cores / 2, 1, 4)` at once per shard. The pool is split evenly among payers, tenants,
clusters and shards with a merge running, merges reserve their memory first, and a merge's BP
and HNSW fan-out is borrowed from the same pool (docs/search/architecture.md, "Write path"). On
the server's 8 hardware threads that is a pool of 4 and up to 4 merges for the one shard.

These numbers were measured at 49f034736c, the first version of #1677. Its review round then
changed how merges take threads and memory: a merge's BP and HNSW fan-out now comes from the
pool (a merge on a pool thread runs BP on one thread, where each merge used up to 8 before),
merges reserve their memory first, and own threads are capped per node. The rerun on that
version is "#1677's final version" below.

The check is the size-ceiling harness at a small scale: one shard, unthrottled, to 1 GiB (about
4 minutes of indexing), a checkpoint bench at 1 GiB, cold starts and a quiet bench. It ran once
per arm, on one binary (`--merge-threads 0`: one thread per shard, as before). The arms ran
A, B, A, with the host at a load of 90–190 and 4–6 foreign cores busy on the server's 8 CPUs
throughout. The data directory was capped at 10 GB and deleted after each arm.

| | A1: 1 thread | B: the budget | A2: 1 thread |
| --- | ---: | ---: | ---: |
| documents, indexing time | 7.0M, 216 s | 7.3M, 213 s | 6.8M, 163 s |
| docs/s (acknowledged at the last sample ÷ its indexing seconds) | 32,477 | 34,225 | 41,963 |
| foreign cores (mean) | 5.7 | 4.3 | 5.0 |
| merges running | 1 | up to 4 | 1 |
| segments past 0.5 GiB | 173–314 | 28–50 | 150–453 |
| segments at the 1 GiB checkpoint | 308 | 21 | 461 |
| segments at the quiet bench | 173 | 18 | 217 |
| server CPU a document | 68 µs | 105 µs | 68 µs |
| `text_match` p50, 1 client, checkpoint / quiet | 43.9 / 31.4 ms | 7.1 / 3.9 ms | 52.0 / 28.7 ms |
| `filter_count` p50, 1 client, checkpoint / quiet | 33.9 / 16.4 ms | 8.1 / 7.1 ms | 31.7 / 13.9 ms |
| full-range aggregations p50, 1 client | 292–465 ms | 242–416 ms | 244–385 ms |

- **Segments.** With the budget, segments stayed between 14 and 50 at every sample and checkpoint
  past the first minute, the same as run2b's experiment (21–52 to 2.5 GiB). On one thread, they grew by
  70–120 a minute and never merged down: a shard only merges while it's written.
- **Selective queries** follow the segment count: 4–8× faster on the merged index.
  Full-range aggregations cost per document, not per segment, and didn't change.
- **CPU.** Merges that keep up cost more: 105 µs a document against 68 (run2b's 84–105 against
  60–72). That is the work one thread left undone. The indexing rate is within this host's
  noise: B indexed as fast as A1, under less foreign load, and A2 ran faster in bursts.
- **Merges aren't billed.** Neither that CPU nor merge memory is metered (README, "Metering and
  pricing"): about a third of indexing CPU is roll's cost when merges keep up. The fairness rule
  bounds how much of a node one person's indexing drives.
- **Memory.** B's anonymous memory peaked at 1,186 MiB, against 860 and 1,015 MiB on one thread:
  more merges hold memory at once. A merge's reservation is what bounds it now
  (architecture.md, "Write path").
- **Durability and correctness.** `_count` matched the acknowledged documents in every arm
  (7,055,000, 7,330,000 and 6,880,000), and no bulk or query failed. Merges commit as before: through the shard's flush and manifest.

**A merge's memory against its reservation (2026-12-04).** One forced merge of 2^18 documents
with a text-like vocabulary (a zipf over 20,000 words, 40–120 tokens a document, plus a title, a
tag and a number): two segments, 116 MiB on disk, into one, BP-reordered, in a debug build
(`search-index/tests`, #1677 round 2's `reservation_vs_rss_2_18` probe). The process's anonymous
memory grew by 118 MiB at its peak (sampled every 2 ms), and the merge reserved 120 MiB: 1.0×.
The first estimate (BP's budget at 12 bytes a posting of every term, BP's and the writer's
phases added) reserved 331 MiB, 2.8× the growth. Now BP's list is sized from the inputs'
frequent terms (doc freqs from their term dictionaries) and its budget is exact, and a merge
reserves the larger of BP's phase and the writer's, which run one after the other
(architecture.md, "Write path").

The same on a skewed forced merge (round 3, `reservation_vs_rss_skewed`): 260,000 such documents
in 24 segments (the first 200,000 in a few large ones, then 20 of 3,000) into one. The process
grew by 89–95 MiB at its peak, and the merge reserved 129 MiB: 1.4×. BP reordered it
(`merges.bp_skipped` 0). BP's estimate now sums each term's doc freqs across the merged term
dictionaries, as BP itself does; on one segment of 4,000 documents and nine of 400 with the same
50 terms it counted the 380,000 postings BP keeps exactly, where the per-segment count before
gave 200,000. A 2^18 merge measured again with these changes: 120 MiB reserved, a 122–123 MiB
peak (1.0×).

Not measured yet: the reservation of a vector merge's HNSW graph, which is estimated from its
`m`. Several tenants sharing one node's pool under load: "Several tenants" below (the unit tests
check the rule: `search_index::merge::budget`, two shards sharing a pool in
`search-index/tests/shard.rs`, and two payers on one node in `search-server/tests/persist.rs`).

### The scale runs (2026-12-07)

Short runs on `main` at `8149c5b7b3` plus this section's harness changes (`4d114f14e4`: no
change to the engine): #1677's merges on its final version, one cluster with 4 shards, and 4
tenants on one node. They use the same machine and pinning as the rest of this section:

- **Machine.** An Intel Xeon W-2295 (18 cores, 36 threads, 125 GiB). `search-dev` (release)
  ran in a `systemd-run --user` unit with 8 GiB, pinned to CPUs 14-17,32-35 (4 cores, 8
  threads). The clients ran on 10-13,28-31, under the host's lane locks b and c.
- **Object store.** `--data-dir` (a local directory). Each run's data directory was capped and
  deleted after the run.
- **Load.** The host was shared. Each table gives the 1-minute load and the foreign cores (busy
  time on the server's 8 CPUs that wasn't the server). Nothing artificial ran.

Raw outputs are in `~/.cache/rsearch/t3-0783bda0-scale/` on the machine that ran them.

#### #1677's final version

The "Merge threads" check again: one shard to 1 GiB, a checkpoint bench, then a quiet bench (no
cold starts). It ran unthrottled, as #1677's arms did. The host was quieter this time, so
unthrottled meant 100,000 documents a second instead of 34,000. It also ran twice paced at
34,000, #1677's rate. The second paced run added `--stats-file` (the node's merge budget every
second).

| | B, #1677's first version (49f034736c) | unthrottled | paced 34,000 (1) | paced 34,000 (2) |
| --- | ---: | ---: | ---: | ---: |
| documents, indexing time | 7.3M, 213 s | 7.0M, 70 s | 7.2M, 210 s | 7.2M, 210 s |
| docs/s | 34,225 | 100,000 | 33,881 | 34,071 |
| foreign cores (mean), load | 4.3, 90–190 | 0.08, 13–21 | 1.65, 20–39 | 1.8, 33–55 |
| merges running | up to 4 | up to 4 | up to 3 | up to 4 |
| segments past the first minute | 14–50 | 54–89 | **14–35, then 60–305 over the last 55 s** | 10–56 |
| segments at the 1 GiB checkpoint | 21 | 57 | **314** | 26 |
| segments at the quiet bench | 18 | 15 | 11 | 11 |
| server CPU a document | 105 µs | 75 µs | 97 µs | 98 µs |
| `text_match` p50, 1 client, checkpoint / quiet | 7.1 / 3.9 ms | 6.3 / 2.3 ms | **36.3** / 3.8 ms | 4.5 / 2.7 ms |
| `filter_count` p50, 1 client, checkpoint / quiet | 8.1 / 7.1 ms | 6.6 / 2.4 ms | 16.6 / 3.4 ms | 4.1 / 3.9 ms |
| anonymous memory, peak | 1,186 MiB | 1,091 MiB | 1,538 MiB | 970 MiB |

- **At full speed the pool keeps up.** At three times #1677's rate, segments stayed at 54–89
  with 4 merges running. Each document cost 75 µs of server CPU against 105, on a quiet host.
  Part of that difference is the quiet host (busy sibling threads make each thread's work
  slower). Part of it is that a merge on a pool thread now runs BP on one thread.
- **One large merge can stop all the others for about a minute.** In paced run (1), at 155 s
  (0.75 GiB), one merge started and was still the only one running 55 s later. Until then,
  a merge had finished about every 2 s; now `merges_total` stayed at 84. Segments grew from
  35 to 305, about 5 a second, which is the indexing rate. The server used 2.6–2.8 of its 8
  threads, so CPU wasn't what held the merges back. That merge also set the run's memory peak
  (1,538 MiB, at 155 s). The 1 GiB checkpoint caught the backlog: `text_match` took 36 ms instead
  of 6. Run (2) didn't hit this. Its largest merges came earlier, at 0.4 GiB, and reserved 483–512
  MiB of the node's 512 MiB merge memory (an eighth of the node's 4 GiB budget) while segments
  stayed at 22–49.
- **The cause is the memory rule.** A merge starts only if every running merge's reservation
  plus its own fits under the limit, unless no merge is running (`MergeBudget`, "Memory"). The
  only other rule that could hold back a pool merge is the pool share, and with one shard that
  share is the whole pool of 4. So one merge whose reservation fills the 512 MiB (BP's budget
  goes up to 768 MiB, plus 44 bytes a document) runs alone, and every small merge waits for it
  to finish. On a node with more memory the limit is higher, but so is the size of the largest
  merge. This is a backlog that clears, not unbounded growth: the quiet bench found 11 segments
  29 s after the writes stopped. Repro: `RATE=34000 CHECKPOINTS_GIB=1 SKIP_COLD=1 EXTRA="--stats-file …"`
  `scripts/bench-search-size.sh`, then read the stats file's `reserved` and `merging` while
  `_stats`' `merges.total` stops moving. Fixed: "Small merges beside a large one" below.
- `_count` matched the acknowledged documents in every run, and nothing failed.

#### Small merges beside a large one

The fix for the stall above. An eighth of the merge memory is now kept for small merges (those
reserving at most half of it), and a natural merge is planned to fit the other seven eighths
(architecture.md, "Write path"): BP is left out when its phase doesn't fit, and the spill
streams keep less in memory when the writer's doesn't. Large merges start only within those
seven eighths, or alone among large merges; small ones start in their own room whatever the
large ones hold. On this node that is 448 MiB for large merges and 64 MiB kept for merges of
32 MiB or less (a first-tier merge here reserves 12–35 MiB).

The same paced run, once, from `main` with #2133 plus this change (`640e37bc05`), against the
two paced runs above:

| | paced 34,000 (1), before | paced 34,000 (2), before | paced 34,000, after |
| --- | ---: | ---: | ---: |
| documents, indexing time | 7.2M, 210 s | 7.2M, 210 s | 7.2M, 210 s |
| docs/s | 33,881 | 34,071 | 34,071 |
| foreign cores (mean), load | 1.65, 20–39 | 1.8, 33–55 | 2.6, 30–157 |
| most reserved at once (limit 512 MiB) | not recorded | 511 MiB | 452 MiB |
| longest time with no merge finishing (5 s samples) | **55 s, to the end of indexing** | 5 s | 5 s |
| merges finished while indexing | 84 | 104 | 113 |
| segments past the first minute | **14–305** | 10–56 | 13–41 |
| segments at the 1 GiB checkpoint | **314** | 26 | 29 |
| `text_match` p50, 1 client, checkpoint / quiet | **36.3** / 3.8 ms | 4.5 / 2.7 ms | 4.6 / 1.7 ms |
| `filter_count` p50, 1 client, checkpoint / quiet | 16.6 / 3.4 ms | 4.1 / 3.9 ms | 5.1 / 2.5 ms |
| anonymous memory, peak | 1,538 MiB | 970 MiB | 1,108 MiB |
| merges written without BP to fit | 0 | 0 | 1 (5,190,470 documents) |

- **The merge that stalled run (1) ran beside the small ones.** Run (1)'s stall began at 155 s,
  when a merge of about 5.2M documents started. The after run reached the same merge at about
  170 s: 5,190,470 documents. Its BP phase (768 MiB of forward index, plus 44 bytes a
  document) didn't fit the 448 MiB, so it was planned without BP and reserved 399–415 MiB.
  While it ran, `merges_total` went from 90 to 113 and segments stayed at 18–30.
- **Within the limit.** The most reserved at any one-second check was 452 MiB: the large
  merges' 448 MiB at most, plus small ones. `_count` matched the 7,155,000 acknowledged
  documents, and nothing failed.
- **The reservations were the right size; the rule was the problem.** In run (1) the 5.2M-document
  merge grew the process's anonymous memory by about 830 MiB (707 → 1,537 MiB at 150–155 s):
  BP built its forward index to its 768 MiB budget. In run (2) the merge that reserved 482 MiB
  grew it by 300–330 MiB in the 5 s samples, which can miss BP's peak. #1677's probe measured
  1.0× on a 2^18-document merge sampled every 2 ms. The part that can overstate is the
  quarter of headroom on BP's list. That headroom is capacity that is never written, so it
  isn't resident: BP's part of a reservation is at most 1.25× what BP holds. It stays, because
  the merge's whole reservation measured 1.0×. So the stall came from one rule, not from an
  overestimate: one merge that the limit let run alone could hold the whole limit.
- **The cost: BP on the largest merges of a small node.** With a 4 GiB node budget, BP now
  reorders merges whose phase fits 448 MiB (about 2M of these documents), where before it
  went up to its own 768 MiB cap. At 1 GiB, the quiet bench found no loss (`text_match` 1.7 ms
  against 2.7–3.8). The share grows with the node: with an 8 GiB node budget it is 896 MiB,
  more than BP's cap. Since then BP's forward index is 4 bytes a posting, and BP fits merges
  of about 4.1M of these documents there ("BP's forward index at half the cost" below).
- **What the kept room doesn't cover.** A merge that can't be fitted (only HNSW graphs and doc
  maps can't) still runs alone among large merges, past the 448 MiB. Small merges still run
  beside it, and their room bounds what they add. BP's fan-out still borrows every free pool
  thread while it runs (up to about 10 s here, `lent` 4). That time is spent merging, not
  waiting, so it was left as it is.

Gate: the deterministic test `search_index::merge::budget::tests::small_merges_run_beside_a_large_one_within_the_limit`
(a large merge holds the most it may, or 510 of 512 MiB unfitted; small merges on its pool
threads and on another shard start and finish 100 times while it runs, within the limit, or
within the large one plus the room). It fails with #1677's rule put back. Raw outputs:
`~/.cache/rsearch/t3-77576928-merge/` on the machine that ran it.

#### BP's forward index at half the cost

The follow-up to "Small merges beside a large one". BP's forward index now costs 4 bytes a kept
posting in the reservation, instead of 10: 8 for the term-major list and its transposed copy,
plus a quarter of headroom on the list. BP used to build a term-major list of postings and
transpose it. Now it builds the document-major index directly in two passes over the merge's
postings. The first pass counts each document's kept postings. The second reads the kept terms'
postings again and writes each term id into place. It allocates the term ids once, at their exact
length. The permutation is the same, entry for entry
(`search_codec::bp::tests::the_two_pass_forward_index_is_the_transposed_one`, on a `MergeSource`
of three inputs, one with deletes, whose dictionary skips terms that BP then drops by their live
doc freq, with and without parent blocks).

**BP alone, first version against `main`.** This used `search-codec`'s `merge_bench`, BP only,
3 runs, pinned to 8 CPUs. Both binaries read the same segments: the access-log index of the
16 GB run below, 18.4 kept postings a document. The `main` binary had its postings hint set as a
shard sets it. Foreign load was 37–97:

| merge | kept postings | BP peak heap, `main` | first version | BP time, `main` | first version |
| --- | ---: | ---: | ---: | ---: | ---: |
| 2,468,100 docs | 45.4M | 436.7 MiB (10.09 B a posting) | 281.5 MiB (6.50) | 3.6–5.5 s | 3.8–5.8 s |
| 7,315,000 docs | 134.5M | 1,294 MiB (10.09) | 834 MiB (6.50) | 22.6–26.2 s | 14.7–22.3 s |

The first version held 4 bytes a kept posting plus 46 a document. #2169's review traced the 46:
- the term ids' offsets, 8 bytes a document;
- unit starts and order, 4 each;
- the main thread's bias scratch, 12;
- 18 more of bias scratch: each thread spawned at the top three levels kept its first partition's
  scratch for its whole life (N/2 + 2·N/4 + 4·N/8 units at 8 threads).

**BP alone, as merged.** BP now holds 4 bytes a kept posting plus 24 a document. The offsets are
`u32` (4 bytes). Each thread holds only its own part's bias scratch, 12 bytes a document for all
threads together. The term ids and offsets are freed before the reordering's doc map is built
(16 bytes a document). The per-thread term arrays (12 bytes a kept term a thread, at most a 170th
of the term ids at 8 threads) are counted as a 128th of BP's budget. This used a
fresh index from the same harness (its two largest segments; all 11), 3 runs, foreign load 20–36:

| merge | kept postings | BP peak heap | beside the term ids | BP time | forward index |
| --- | ---: | ---: | ---: | ---: | ---: |
| 3,502,919 docs | 64.4M | **326.0 MiB** | 24.0 B a doc | 7.6–8.6 s | 2.2–3.3 s |
| 7,170,000 docs | 131.9M | **667.2 MiB** | 24.0 B a doc | 14.6–15.7 s | 5.7–6.6 s |

- **The reservation counts what BP holds.** `merge_bytes` counts BP's phase as its budget (the
  term ids) and a 128th of it, plus 24 bytes a document, plus the 16 bytes a document of doc maps
  it always counted. It used to count 28 a document. `search-codec`'s `merge_bench.rs` has a
  test, not ignored, that checks the 24 at 1 and at 8 threads.
- **The forward index** column is `merge_bench`'s `ROLL_BENCH_FORWARD_ONLY`: both passes plus
  one partition's counts, with no swap iterations. The second pass decodes the same kept
  postings as the first, so it is at most half of that column: about 1.1–1.6 s of BP's 8 s on
  3.5M documents. That is the time the smaller index costs. An index kept on disk, as Lucene's
  `BPIndexReorderer` keeps it, reads it back on every iteration instead.

**What the merges BP now reorders pay.** With a 4 GiB node budget (448 MiB for a large merge),
every natural merge of about 2.06M to 4.1M of these documents now runs BP. Measured on the
3.5M-document merge above, BP adds 8.2–10.5 s, and the reordered write takes 43.0 s against
23.5 s for the plain merge. The merge takes about twice as long, and BP's fan-out borrows the
node's free pool threads while it runs. That is BP's price, not something this change adds. It
was measured and accepted for every BP merge in ["When to BP-reorder at merge time"](#when-to-bp-reorder-at-merge-time-2026-11-13-measured-nothing-adopted):
61.4 against 41.5 µs of settled CPU a document on the ECS log, for a 24× faster
`@timestamp`-desc sort. This change extends it to the largest merges of a small node.

**What fits.** With a 4 GiB node budget and these documents, BP's phase used to fit up to about
2.06M documents (228 bytes a document: 18.4 kept postings at 10 bytes, 28 more for BP and 16 of
doc maps). Now it fits up to about 4.1M (114 bytes a document: 18.4 at 4 bytes, 24 for BP and 16
of doc maps), twice as many. BP's own 768 MiB cap used to stop at about 80M kept postings (4.4M of
these documents); it now stops at about 200M (10.9M). A merge whose estimate is past the cap with
no deleted documents is no longer planned with BP: BP would only read its postings up to the cap
to find out (it is counted in `merges.bp_skipped` like any merge left out).

**The paced run** of "Small merges beside a large one" (34,000 docs/s to 1 GiB, one shard), from
`main` (`bbfa93a84b`) and this change's first version (BP at 46 bytes a document, so up to about
3.6M documents at 448 MiB), with the merges that were written without BP to fit (`_stats`'
`merges.bp_skipped`, from the shard's warnings):

| | before, 8 GB | after, 8 GB (1) | after, 8 GB (2) | after, 16 GB |
| --- | ---: | ---: | ---: | ---: |
| merge memory, of which large merges | 512, 448 MiB | 512, 448 MiB | 512, 448 MiB | 1,024, 896 MiB |
| documents | 7.2M | 7.3M | 7.2M | 7.3M |
| merges written without BP | **2: 3,452,536 and 2,226,196 docs** (the second again after the restart for the quiet bench) | 0 | 1: 4,715,000 docs | 0 |
| most reserved at once | 459 MiB | 407 MiB | 458 MiB | 403 MiB |
| anonymous memory, peak | 1,006 MiB | 943 MiB | 989 MiB | 1,010 MiB |
| foreign load (1-minute) | 30–75 | 9–14 | 47–62 | 24–38 |

The merge schedule differs from run to run (the largest merge was 2.5M documents in one, 4.7M in
another), and the runs' query latencies moved with the foreign load more than with anything else.
So the query speed was measured on one index instead.

**The largest merge's query speed, with and without BP.** The 16 GB run's index was force-merged
into one 7,315,000-document segment, once by each binary. The after binary reorders it (134.5M
kept postings, 513 MiB, within the cap). The before binary can't (past its 768 MiB cap) and wrote
it in merge order. Then the quiet bench (10 s at 1 and at 8 clients) ran on each, alternately,
twice, at a foreign load of 26–28. p50 in ms; the two rounds agreed within 0.1 ms or about 1%:

| query | 1 client, BP | without | 8 clients, BP | without |
| --- | ---: | ---: | ---: | ---: |
| `filter_count` | **1.5–1.6** | 1.9–2.0 | **2.4** | 2.8 |
| `text_match` | **0.9** | 1.0 | **1.3** | 1.5 |
| `agg_terms_all` | 111–112 | 112–114 | **244** | 254 |
| `agg_histo_all` | 180 | **172** | 362 | **344–346** |

- **On filters and term queries BP pays on the largest merges**: 15–20%, and 4% on a terms
  aggregation under load. The store is 1.4% smaller (1,079.7 against 1,094.6 MB).
- **A date histogram over every document is 5% slower with BP.** In merge order, the documents
  are close to time order; BP breaks that up, so `@timestamp`'s doc values are read less in order.
  An index sorted by time doesn't run BP at all.
- **Logs' time-relative queries weren't measured here.** `discover_60s` and `agg_recent_5m` match
  nothing in this bench (the documents are an hour old by then), and the mix has no
  newest-first sort. The earlier study measured both on the ECS log
  (["When to BP-reorder at merge time"](#when-to-bp-reorder-at-merge-time-2026-11-13-measured-nothing-adopted)):
  a range with a `date_histogram` took 2.18 ms with BP and 1.19 without, and a sort on
  `@timestamp` desc took 1.30 ms with BP and 31.2 without. BP stayed on for that sort.
- **The force merge took 77 s with BP and 42 s without.** That is BP's bisection and the
  reordered write, the price measured above, on the 8 server CPUs next to other work.

These ran on the first version, which reorders exactly as the merged one does; only its memory
differs.

Raw outputs: `~/.cache/rsearch/t3-26273d15-bp/` on the machine that ran it (`mb-*.log`, the
merged version's `mb-review.log`, `size/out/`, `ab/`).

#### Several shards

One cluster with one index of 4 shards on the same 8 threads. Indexing used the size ceiling's
harness (`SHARDS=4`, unthrottled to 2 GiB). Searches used "Searches ahead of bulk"'s probe
(`SHARDS=4`): a top-10 `match` probed 5 times a second, before, during and after 30 s of bulk
indexing, on 2M documents force-merged first.

Indexing, against the unthrottled one-shard run above (1 GiB):

| | 1 shard | 4 shards |
| --- | ---: | ---: |
| documents, indexing time | 7.0M, 70 s | 14.0M, 190 s |
| docs/s | 100,000 | 73,700 (48,700–146,000 a 5 s sample; 63,000 a minute past the first) |
| server threads busy (of 8), foreign cores | 7.55, 0.08 | 6.88, 1.05 (up to 1.6) |
| server CPU a document | 75 µs | 93 µs |
| merged bytes a document | 313 | 351 |
| segments past the first 30 s (all shards) | 54–89 | 88–327 |
| segments per shard | | 20–60, one shard up to 197 |
| `text_match` p50, 1 client, checkpoint / quiet | 6.3 / 2.3 ms (1 GiB) | 16.7 / 3.6 ms (1 GiB), 17.2 / 3.6 ms (2 GiB) |
| the WAL at its peak | 76 MiB | 2,789 MiB |
| anonymous memory, peak | 1,091 MiB | 1,893 MiB |

Probe, p50 / p90 / p99 in ms (`took` p99 is the server's own time). The load was 24–41:

| arm | idle | during bulk | `took` p99 | docs/s during the probe | segments after |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 shard, as fast as it takes | 2.4 / 4.7 | 12.5 / 27.7 / 45.6 | 30 | 89,795 | 48 |
| 4 shards, as fast as it takes | 2.4 / 5.2 | 27.5 / 51.5 / 79.5 | 60 | 93,477 | 85 |
| 1 shard, 20,000 docs/s | 1.8 / 3.1 | 3.9 / 8.6 / 16.4 | 8 | 18,806 | 9 |
| 4 shards, 20,000 docs/s | 3.2 / 4.5 | 4.5 / 8.7 / 15.9 | 10 | 18,808 | 36 |

- **Indexing doesn't scale with shards on the same cores.** One shard already kept 7.5 of the 8
  threads busy (8 bulk clients, and in `search-dev` the cluster's write pool has the host's 8
  threads). With 4 shards, each document cost about a quarter more CPU (93 µs against 75). Merges
  account for only some of that: 12% more bytes merged a document. Foreign load was higher
  during that run too, so the rate fell to 63,000–74,000. More shards pay off on more cores,
  which on roll means more nodes: a cluster's shards all live on one node.
- **Merges mostly keep up.** With 4 shards, the pool of 4 is split across the shards, so each
  merging shard gets about one pool thread beside its own. Shards stayed at 20–60 segments.
  Toward the end, one shard grew to 197 segments while the others stayed at 34–65, which looks
  like the same large-merge stall. It merged down to 55 by the end of the run and to 8 at the
  quiet bench. At 20,000 docs/s all 4 shards together stayed at 36 segments.
- **A top-10 search stays fast up to 20,000 docs/s: 4 shards answer like 1** (p99 16 ms). At
  full speed, a 4-shard search takes about twice as long as a 1-shard one (p50 27.5 against
  12.5 ms, p99 80 against 46). The server's own time doubles with it (`took` p99 60 against
  30), so the extra time is spent in the server, not before the request is read. Part of it was
  the search pool's queue: the 4-shard search's helper jobs waited behind `_bulk`'s work there
  (11–17 ms on average, measured later). Searches now go first ("Searches first on the pool" below). Even so, it's 80 ms
  at p99 with all 8 threads busy, where #1888 measured 0.7–1.2 s before its fix.
- **The WAL stays about a minute of writes, but with several shards it's the full minute.** A
  shard commits once it holds 64 MiB in memory or its log is 60 s old. One shard written at
  100,000 docs/s crossed 64 MiB every few seconds, so its WAL stayed at 21–76 MiB. Each of 4
  shards written at 16,000 docs/s stayed under 64 MiB, so all of them committed on age. The WAL
  then rose to 2.8 GiB before every commit (60 s at 63,000 docs/s), and crash recovery would
  replay up to that. This is the documented bound, as in Elasticsearch, whose translog flushes
  at 10 GB or after a time limit. It's not a lost write: `_count` matched the 14,050,000
  acknowledged documents.
- The cgroup's `memory.peak` reached the 8 GiB limit in every run. That is page cache (the
  segments and the WAL, reclaimable): anonymous memory peaked at 0.97–1.9 GiB.

#### Searches first on the pool

A search of several shards runs its shards' query phases on the search pool
(`search_index::search::pool`, one worker per core). `_bulk` uses the same pool to prepare
documents (`api/bulk_ahead.rs`) and, on an index of several shards, to apply each shard's items
(`api/bulk.rs`). A refresh broadcast to several shards uses it too, and so does a large response's
gzip. With `search-dev --stats-file` the pool counts each job's time in the queue by kind
(`pool::waits`), plus how many of a fan-out's indices its calling thread ran itself because no
worker had started them. Off, the counters cost one relaxed load a job.

**What it found.** With one queue in arrival order (as on `main`, measured with
`ROLL_PERF_POOL_FIFO`: `main` has no counters), a 4-shard top-10 search's helper jobs waited 11–17
ms on average while `_bulk` ran at full speed, behind bulk preparation's and bulk apply's helpers,
and the search's own thread ran 79–83% of the shards itself (25% when its 3 helpers start at
once). So the slices didn't only share the CPU: they queued behind bulk work and
the shards ran one after another. A 1-shard top-10 search queues no job: it runs on its own thread.

**The fix** (`pool.rs`):

- A search's slices and a response's gzip chunks are urgent: workers take them first. While other
  jobs wait, one other job goes after every 4 urgent ones (`OTHER_EVERY`), so neither kind waits
  forever.
- Other work reaches the pool only as a fan-out's helpers, and a fan-out's caller runs every index
  no helper started. So a helper only speeds its fan-out up: a helper of `_bulk` or a refresh runs
  one waiting urgent job between its indices, then goes back to its fan-out (a bulk-preparation
  index is a 32-document chunk, about a millisecond).
- A fan-out that ends takes its never-started helpers back out of the queue, so none pile up
  behind steady searches.
- A served job runs under its own request's CPU sink. A response's gzip has none, and gets a region
  of its own, so a `_bulk` request is never charged for another request's compression.
- The order is by kind, process-wide: tenants share both queues in arrival order. Under one
  tenant's search load, another tenant's explicit refresh of several shards (`_refresh`,
  `refresh=true`, `wait_for`) can run its shards one after another. Scheduled refreshes don't use
  the pool.
- The pool stays one thread per core, with nothing reserved for searches: an idle node lends all of
  them to `_bulk`. Bulk preparation didn't get a pool of its own: held to one thread per core in
  total, it would cap indexing even when nobody searches, and the queue's order removed the wait
  without that cost.

**Measured** (2026-12-08). `search-dev` (release) pinned as above, 4 shards, the probe of
"Searches ahead of bulk" with `_bulk` as fast as the node takes it. Three builds, each built after
touching its checkout's sources in the shared target: `main` (`730e86100d`, sha256 `74cb21fb…`),
the fix (`f0334d061f`, `4d206445…`) and the fix with `ROLL_PERF_POOL_FIFO` (one queue in arrival
order, as `main`, plus the take-back), interleaved, 3 runs each. Median [range]; the probe and
`took` in ms; docs/s during the 30 s of bulk; "wait" and "ran itself" are the search jobs' mean
queue time and the share of shards the search's own thread ran (`main` has no counters). Load
29–60:

| arm | build | wait | ran itself | probe p50 / p90 / p99 | `_bulk` `took` p50 | docs/s | searchers: per s, p99 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| probe only | `main` | | | 30.7 / 72.1 [47–73] / 306 | 283 | 105,768 [87,147–116,122] | |
| probe only | FIFO | 13.3 [12.2–15.5] | 83% | 28.9 / 58.8 / 285 | 280 | 102,787 [93,675–103,855] | |
| probe only | the fix | 3.7 [3.4–3.9] | 45% | 21.8 / 42.0 [40–43] / 248 | 284 | 102,395 [98,748–106,196] | |
| 8 more searchers | `main` | | | 42.7 / 81.6 / 268 | 390 [307–395] | 71,862 [69,429–96,317] | 202, 136 |
| 8 more searchers | FIFO | 9.6 [8.7–12.2] | 87% | 37.9 / 77.6 / 152 | 321 [305–406] | 94,053 [70,403–95,816] | 252, 100 |
| 8 more searchers | the fix | 5.0 [4.0–5.1] | 60% | 37.3 / 68.0 / 133 | 421 [380–533] | 70,739 [55,819–80,330] | 240, 115 |
| 16 more searchers, 1 run | `main` / FIFO / the fix | — / 9.7 / 4.9 | — / 87% / 64% | 57 / 52 / 48 p50 | 373 / 354 / 422 | 77,687 / 80,700 / 67,447 | 306 / 324 / 394 |

The 8-searcher arm's bulk numbers were the question, so the next window ran it again on one binary
of the fix (`7763a87a45`, `274d27b2…`) with switches for the rule, interleaved, 3 runs each, load
11–38: 1-in-4 (the default), 1-in-1, helpers that don't serve, both, and FIFO:

| setting | wait | ran itself | probe p90 | `_bulk` `took` p50 | docs/s | bulk preparation: wait, ran itself | searchers: per s, p99 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1-in-4, serving (kept) | 3.9 | 60% | 49.4 | 323 [316–338] | 94,016 [88,459–96,512] | 63.6, 49% | 313, 78 |
| 1-in-1, serving | 3.7 | 60% | 57.6 | 337 | 90,963 [89,168–97,065] | 61.2, 49% | 320, 83 |
| 1-in-4, no serving | 7.4 | 73% | 66.0 | 341 | 84,238 [54,598–96,827] | 57.4, 38% | 287, 90 |
| 1-in-1, no serving | 9.2 | 79% | 74.8 | 346 | 84,064 [62,232–98,851] | 52.6, 35% | 259, 104 |
| FIFO | 9.5 | 84% | 68.5 | 336 [287–351] | 85,800 [83,584–102,061] | 49.5, 33% | 244, 108 |

- **The wait is a third or less.** A search job waits 3.7–5.0 ms on average against 9.5–14.2 ms in
  arrival order, the spreads apart in every arm. The search's own thread runs 42–48% of the shards
  instead of 79–83% with the probe alone, and 58–64% instead of 81–89% beside 8–16 searchers. With the probe alone its p90 fell from 72 (`main`) and 59 (FIFO) to 42 ms,
  and its p50 from 29–31 to 22 ms.
- **Indexing next to many searches gives up CPU to them.** With 8–16 searchers keeping the node
  busy, serving moves CPU from bulk preparation to searches (its helpers wait 63–87 ms against
  42–59, and its caller runs 42–51% of the preparation against 32–33%): at the same server CPU,
  5–17% fewer docs/s for 14–29% more searches a second and a 24–28% lower searchers' p99 (CPU from
  the stats file's per-cluster `cpu_us`, runs paired by load). A search costs the same CPU as
  before (fit over all 21 runs: about 40 µs a document, 6.6 ms a search, every run within ±9%, no
  arm apart), so the fix wastes none, and searchers arriving at a fixed rate shouldn't cost
  indexing throughput (an inference; no run measured it). Without concurrent searchers docs/s is
  unchanged. The raw docs/s rows above also carry host noise: the fix's lowest run got 3.8 of the
  8 CPUs where FIFO's got 5.4, and FIFO ran last in every round of the tuning window. The ratio
  (1-in-1) changed nothing measurable; not serving gave part of bulk preparation back at the same
  exchange rate (no more docs/s per CPU) and halved the searches' gain, so the default stays 1-in-4
  with serving. Elasticsearch splits the CPU the same way, with separate search and write pools.
- **The tail.** The probe's p99 is no worse than `main`'s in any arm (248 against 306, 133 against
  268). The p99 of 150 probes is two samples, and runs of one build spread 77–345 ms.
- **Many searches, nothing writing** (16 searchers, 1M documents, 2 runs each): 3,187 against
  3,175 searches a second, p99 12.3 ms on both. Taking back never-started helpers costs nothing
  measurable there.
- **Two tenants** (`--tenants 2`, 2 runs each): `t1` indexing 4 shards with `refresh=wait_for`, `t2`
  running 8 searchers: 56,821 against 57,332 docs/s, `_bulk` p50 632 against 640 ms (client time,
  the wait included), refresh helpers waiting 0.28 ms, `t2`'s searchers p99 27.1 against 26.7 ms.
  Each tenant's pools are sized for one processor there, so the search pool stays short.
- **Large gzipped pages** (`t2` searching 1,000 hits a page with gzip while `t1` indexes at full
  speed, 1 run each): the response gzip's jobs wait 0.36 ms, about as long as searches (0.57). That
  a bulk helper serving `t2`'s gzip doesn't charge it to `t1` is
  `a_served_job_without_a_sink_is_not_charged_to_the_fanout`'s; the run is consistent with it (`t1`'s
  metered CPU 74.9 s against 76.8 s on `main`).
- **Quiet searches, counters off** (1M documents, 300 probes each, 5 runs a build): a 4-shard
  top-10 at p50 2.0–2.9 ms on `main` and 2.1–2.9 ms with the fix, a `size: 0` 1.8–2.6 and 2.1–2.5
  ms. One run with the counters on answered in 2.8 and 2.4 ms: their cost (two clock reads and a
  few relaxed adds a job) is below what these runs resolve.
- **Correctness.** Every run's `_count` matched the acknowledged documents, and no bulk job ran
  after a bulk stopped (no queue left behind).

`pool.rs`'s tests check the rules, each holding the pool's only worker on a channel, with no
timing: a search queued while a helper is inside a `_bulk` index starts at the helper's next
index, ahead of a refresh queued before it, then the helper goes back to the bulk; a fan-out that
ends takes back its never-started helpers; a refresh queued behind ten searches runs after exactly
4; a served job without a CPU sink isn't charged to the bulk's request. Each fails with its rule
taken out.

Raw outputs (`busy.jsonl` and `node-stats.jsonl` per run, `ab4.py`, the summaries) are in
`~/.cache/rsearch/t3-878a2dd3-wait/ab4` and `ab5` on the machine that ran them.

```sh
cargo build --release -p search-server --bin search-dev
scripts/bench-search-busy.sh target/release/search-dev ~/busy Q8 SHARDS=4 RATE=0 SEARCHERS=8
# EXTRA="--stats-file ~/busy/node-stats.jsonl" for the pool's queue time; QUIET=1, BULK_WORKERS=0,
# TENANTS=2 (with EXTRA="--tenants 2"), BULK_REFRESH, SEARCH_SIZE and SEARCH_GZIP for the other arms
```

#### Several tenants

`search-dev --tenants 4` serves 4 clusters, `t1`…`t4`, each its own payer, under rolld's node
limits (new in this change):

- `2 × cores` requests running node-wide, writes on half of them;
- each cluster's thread pools sized for one processor, so each cluster runs one write at a time,
  as on the fleet.

`scripts/bench-search-fairness.sh` gives each tenant a one-shard index of the same access log
and runs four phases:

1. **all.** Every tenant bulk-indexes as fast as the node takes it, for 90 s, with 4 clients
   each.
2. **idle.** Nothing writes, for 10 s.
3. **flood.** `t1` alone indexes with 8 clients, for 45 s.
4. **idle.** Nothing writes, for 10 s again.

A top-10 `match` is probed twice a second on every tenant throughout. The server's
`--stats-file` records the node's merge budget, with its peak in every second. The load was
25–51; the foreign cores averaged 0.33 in phase 1 and 2.3 in phase 3.

| phase | t1 | t2 | t3 | t4 |
| --- | ---: | ---: | ---: | ---: |
| all: docs/s | 24,097 | 24,373 | 24,483 | 24,538 |
| all: probe p50 / p90 / p99 ms | 10.8 / 22.6 / 50.7 | 11.1 / 27.1 / 281 | 12.1 / 25.3 / 55.5 | 11.4 / 28.0 / 270 |
| all: segments | 6–23 | 6–31 | 6–24 | 5–27 |
| idle: probe p50 / p99 ms | 3.9 / 7.0 | 7.4 / 33.4 | 5.6 / 8.5 | 4.9 / 8.6 |
| flood: docs/s | **47,142** | – | – | – |
| flood: probe p50 / p90 / p99 ms | 7.1 / 15.8 / 128 | 8.7 / 18.2 / 43.2 | 8.0 / 16.2 / 33.4 | 5.8 / 16.7 / 39.9 |

- **Writes are shared fairly.** Four tenants flooding at once got 24,100–24,500 docs/s each,
  within 2% of one another: 97,500 in all, the node's full rate with one shard ("#1677's final
  version" above). The server used 7.5 of its 8 threads.
- **A quiet tenant isn't slowed by a noisy one** (true of this run, where a flooding tenant
  wrote one bulk at a time; since "Writes on idle CPU" it uses the idle CPU, which its
  neighbours' searches then share). While `t1` flooded, the other three tenants'
  top-10 answered at a p50 of 5.8–8.7 ms and a p99 of 33–43 ms, against 3.9–7.4 ms and 7–33 ms
  with nothing writing. When every tenant indexed, its own searches took 11–12 ms at p50. Two
  of them had a p99 of 270–281 ms, and the server's own time was the same (`took` 262–275 ms),
  so the time was spent inside the search: a search that coincided with its own shard's
  refresh or merge.
- **One tenant alone gets about half the node.** Flooding alone with 8 clients, `t1` indexed
  47,000 docs/s, and the server used 3.8 of its 8 threads. A cluster on the fleet runs one
  write at a time (its write pool is sized for one processor). Bulk preparation fans out onto
  the shared pool, but each bulk's indexing is serial. So on this node one tenant's indexing
  tops out at about 47,000 docs/s, even with CPU free. Elasticsearch sizes the write pool from
  the node's processors. Here a node shared by several tenants gives each one processor's worth
  of write threads. Since then writes are work-conserving: "Writes on idle CPU" below.
- **Merge memory stayed within the node's limit.** The most reserved at any 100 ms check was
  532.5 MB, against a limit of 536.9 MB (512 MiB). Merges waited for memory (at most 1 shard
  waiting), up to 4 merged at once, and the pool lent all 4 threads. Anonymous memory peaked at
  1,455 MiB. With 4 tenants, no merge's reservation filled the limit alone, so the stall in
  "#1677's final version" didn't occur. Every tenant's `_count` matched its acknowledged
  documents (4,370,000 and 2,230,000–2,245,000), and nothing failed.

#### Writes on idle CPU (2026-12-09)

Decided (the user delegated it): **writes are work-conserving**. A cluster may index on the
node's idle CPU. When tenants compete, the node's `FairScheduler` hands out the writes' slots
round-robin by cluster, so shares stay even. A request's CPU is metered (#1604), its writes'
included, so a tenant pays for the indexing it asks for. The merges, buffer conversions and
refreshes that indexing causes aren't metered: 52-61% of the node's CPU while one tenant floods
it, against 52-59% before (the floods below; billed cores against the server's). Whether to bill
them is the open pricing question ("Billing" in docs/search/architecture.md). What protects
searches stays: writes take a slot of their own share before a running slot, and searches may
use any running slot.

**What it does.**

- The node's writes may hold `cores / 2` of its `2 × cores` running slots (two at least where
  half the slots allow it), granted round-robin by cluster. A cluster's `write` pool runs all but
  one of them (`ClusterConfig::write_processors`, 3 here), so from 2 vCPU no cluster holds the
  last one. On the fleet's 2-vCPU nodes that is a share of 2 and a cluster's 1, as on `main`:
  the gain starts at 6 cores.
- A write that waits on something outside the node (its tenant's inference endpoint, up to
  120 s) gives its pool slot, its write slot and its running slot back for the wait, and queues
  for them again after (below, "Waits on remote services"; this harness calls no endpoint, so
  its numbers don't move).
- Every pool reports the sizes Elasticsearch gives the cluster's one processor (`write`: size 1,
  queue 10,000; `active` at most that), so `_cat/thread_pool` and `_nodes` show nothing of the
  host.
- Merge threads and the background buffer conversions run at nice 10, so request threads win the
  CPU from them.
- A shard whose merges fall behind (more in flight than `max_merge_count`, its merge threads + 5)
  takes one index op at a time until they catch up, as Elasticsearch's `IndexThrottle` does.

**Is one shard serial?** No. A shard's index operations share its state lock and each takes a
buffer of its own. Seq_nos come from the shard, operations on one `_id` are serialized by its
version-map stripe, and a bulk applies each shard's items in request order (`api/bulk.rs`). None
of that depends on the pool size, and on a fleet a write is acknowledged once its WAL batch is
durable, fenced by the ownership markers, whatever else runs. So several bulks on one shard run
at once, and this harness's one-shard indices show the gain.
`fairness.rs`'s `concurrent_creates_on_one_shard_create_each_id_once` holds it: 8 bulks `create`
the same 500 ids at once, and each id is created once with a seq_no of its own.

**Measured (2026-12-10).** `scripts/bench-search-fairness.sh` as in "Several tenants" (4
tenants, `search-dev` pinned to 8 threads, clients on 8 others, under lane locks b and c). The
before arm is `main` as this branch merged it (`27dd44d7f3`), the after arm this branch (code
`541f9cfd12`), alternating. "Foreign" is busy time on the server's 8 threads that wasn't the
server: other sessions' unpinned builds. A phase with more than about 0.7 foreign cores is
**bold** and left out of the conclusions. The 10 s after the flood are the second idle phase. A
sixth run (after, pair 5) was stopped by the 60 GB disk guard.

Probe columns are pooled: t1's 90 probes in the flood (its p50 and the slowest, which is also
its p99 at 90 samples), the three others' about 270 (270-271), and all four tenants' about 720
(723-731) in the all-tenants phase.

| run | flood: t1 docs/s | threads busy | foreign | t1's top-10 p50 / max ms | t1's segments (end) | t1's p50 after | others' p50 / p99 / max ms | all: each (spread) | all: total | all: p50 / p99 / max ms | all: foreign | load |
| --- | ---: | ---: | ---: | --- | --- | ---: | --- | --- | ---: | --- | ---: | --- |
| before 1 | 65,043 | 4.13 | 0.15 | 5.9 / 17.6 | 16-43 (33) | 5.6 | 5.1 / 17.9 / 22.2 | 27,645-27,921 (1.0%) | 110,911 | 10.6 / 50.8 / 495.8 | 0.04 | 12-15 |
| after 1 | 92,097 | 7.46 | 0.00 | 11.5 / 37.3 | 59-91 (59) | 8.7 | 7.1 / 22.4 / 28.5 | 34,719-34,829 (0.3%) | 139,096 | 9.4 / 42.7 / 561.2 | 0.00 | 6-15 |
| before 2 | 53,583 | 4.69 | **1.07** | 6.0 / 21.8 | 15-39 (39) | 5.5 | 7.2 / 31.2 / 44.4 | 29,853-30,625 (2.6%) | 120,569 | 10.5 / 48.9 / 404.8 | 0.04 | 16-24 |
| after 2 | 82,323 | 6.73 | 0.51 | 10.7 / 61.0 | 31-107 (107) | 13.6 | 7.8 / 36.9 / 45.0 | 26,446-26,611 (0.6%) | 106,114 | 10.7 / 44.7 / 411.5 | 0.47 | 24-29 |
| before 3 | 54,932 | 4.31 | **1.12** | 5.7 / 19.0 | 13-26 (15) | 4.6 | 5.3 / 17.1 / 29.8 | 23,763-24,756 (4.1%) | 96,487 | 11.1 / 52.5 / 487.9 | 0.34 | 24-28 |
| after 3 | 73,220 | 7.46 | 0.24 | 14.7 / 409.6 | 43-83 (64) | 9.3 | 10.3 / 43.7 / 54.4 | 29,436-29,547 (0.4%) | 117,965 | 10.7 / 69.8 / 537.8 | 0.11 | 24-32 |
| before 4 | 41,156 | 3.56 | **2.95** | 5.8 / 329.4 | 11-22 (18) | 4.1 | 7.0 / 31.6 / 52.0 | 16,477-16,917 (2.6%) | 66,513 | 13.9 / 80.4 / 387.7 | **2.01** | 28-42 |
| after 4 | 75,843 | 7.73 | 0.03 | 11.3 / 39.6 | 38-64 (64) | 7.9 | 10.1 / 40.4 / 46.8 | 27,711-27,822 (0.4%) | 111,066 | 10.5 / 35.2 / 291.6 | 0.30 | 26-33 |
| before 5 | 39,346 | 4.29 | **2.82** | 9.1 / 247.4 | 17-37 (30) | 4.4 | 7.2 / 34.4 / 47.4 | 24,036-24,916 (3.6%) | 97,629 | 11.5 / 54.3 / 625.9 | 0.05 | 22-45 |

Only one before flood here was quiet. The first version's runs (below) add two more of the same
old behaviour, from `-E thread_pool.write.size=1` (one write at a time; that binary had no
throttle or nice either), 2026-12-09:

| run | flood: t1 docs/s | threads busy | foreign | t1's top-10 p50 / max ms | t1's segments (end) | t1's p50 after | others' p50 / p99 / max ms |
| --- | ---: | ---: | ---: | --- | --- | ---: | --- |
| one write, a | 54,825 | 4.29 | 0.37 | 5.7 / 19.7 | 13-29 (29) | 3.8 | 5.5 / 17.1 / 17.7 |
| one write, b | 66,124 | 4.14 | 0.20 | 7.0 / 15.6 | 17-64 (24) | 5.3 | 4.9 / 16.1 / 17.6 |
| first version, a | 78,265 | 7.23 | 0.57 | 12.0 / 39.8 | 32-61 (49) | 7.4 | 9.9 / 35.3 / 53.7 |
| first version, b | 96,292 | 6.40 | 0.46 | 26.8 / 223.8 | 63-529 (529) | 45.8 | 10.3 / 38.3 / 48.6 |
| first version, c | 96,303 | 6.57 | 0.68 | 35.4 / 168.2 | 78-456 (386) | 38.6 | 12.0 / 58.6 / 67.3 |

- **One tenant alone: 54,825-66,124 docs/s before, 73,220-92,097 now** (the quiet floods; the
  first version's 4 slots: 78,265-96,303). The node's threads went from 4.1-4.3 busy to 6.7-7.7.
  Part of the first version's extra rate was merging less: in its two fast runs one or two shards
  merged while three waited for merge memory, and t1's segments grew by about 10 a second to
  456-529. Here two to four shards merged and none waited for long. This is on 8 threads: on the
  fleet's 2-vCPU nodes the writes' share is 2 and a tenant alone still writes one at a time, as
  before (the share and a cluster's part of it are the same there as on `main`).
- **The flooding tenant's own searches** take 10.7-14.7 ms at p50, against 5.7-7.0 before and
  12.0-35.4 in the first version; its slowest of 90 was 37-61 ms (one run's was 410 ms, 406 of
  it in the server: a search that met its shard's refresh or a merge's install), against 16-20
  in the quiet befores (before 1 and one write, a and b) and 40-224 in the first version. Its segments stayed at 31-107 (11-64 before, up to 529
  in the first version), and its searches are back to 7.9-13.6 ms at p50 10 s after the flood
  (3.8-5.6 before, up to 45.8 in the first version).
- **A neighbour's searches while another floods** take 7.1-10.3 ms at p50 (1.4-2 times the
  4.9-5.5 ms before) and 22-44 ms at p99 (16-18 before; 35-59 in the first version), none over
  55 ms. They never wait for a slot; what's left is sharing the CPU the flooder now uses.
- **Four tenants stay fair:** each within 0.3-0.6% of the others, against 1.0-4.1% in the quiet
  before runs (1, 2, 3 and 5). Totals were 106,114-139,096 docs/s, against 96,487-120,569; the
  host's own spread between runs is about that size, so a difference smaller than it isn't ruled
  out. Probe latency is no worse: pooled p99 35-70 ms against 49-54 (three runs lower, one
  higher), p50 9.4-10.7 against 10.5-11.5, and the slowest probe of each run set by one search
  meeting a refresh or a merge's install either way.
- **The throttle didn't engage here.** One more flood of this branch with `search_index::shard`
  at debug logged no "now throttling indexing": with merges going, t1's shard never had more
  than `max_merge_count` (9) in flight. It's there for the starved case of the first version's
  two fast runs; `indexing_is_throttled_while_merges_fall_behind` holds the mechanism, and this
  harness didn't reproduce that case. "The indexing throttle on a starved shard" below does.
- **Nothing lost.** Every run's `_count` matched its acknowledged documents, with no errors.
- **The host.** The 1-minute load was 6-45. The before floods of runs 2-5 had 1.1-3 foreign
  cores and are left out; so is run 4's all-tenants phase.
- **H1** (reviews 1 and 2): `fairness.rs`'s `a_tenants_writes_waiting_on_its_endpoint_leave_a_write_slot`.
  A tenant's bulks into a `semantic_text` index wait on its own embeddings endpoint and hold all
  but one of the write slots; another tenant's write is served while they wait, on 4 running
  slots (a 2-vCPU node: 1 of 2) and on 16 (3 of 4). With the first version's 4 slots for one
  cluster, that write waited for the endpoint (3 s in review 1's probe); with a share of one on
  4 running slots (review 2), it would wait on every 2-vCPU node. Superseded by the waits below.

**Waits on remote services (2026-12-10).** Review 2's M1: a cluster never took the last write
slot, but two tenants whose writes waited on slow endpoints of their own held every write slot
together, on any node (before this branch it took `cores` such tenants), and every other
tenant's write then waited up to 120 s. No cap per cluster closes that, so the waits hold no
slot now: `search_es::thread_pool::remote` gives the request's pool slot and the node's slots
back around every call to an inference endpoint (and a remote `_reindex`'s pages, a by-query
throttle delay; a JWT realm's key fetch gives back only the node's), once every branch of the
request waits, and takes them again in admission order through the same queues, one take-back
at a time per request (docs/search/architecture.md, "Waits on remote services hold no slot").
`fairness.rs`'s `writes_waiting_on_endpoints_hold_no_slot`: two tenants send as many
`semantic_text` bulks each as the node has write slots, all held at their own endpoints; every
one of them reaches its endpoint (so none waits in its own pool), none holds a write slot or a
running slot, and a third tenant's writes are served meanwhile. On 4 running slots and on 16; with
`864cc1e50d`'s code the third tenant's write timed out after 10 s on 4 (the first case: the test
stops there). Review 1 of #2338 found that a request's concurrent branches (a by-query run's
slices, an embedding wave) could queue for the same slots twice, and on a 2-vCPU node two such
requests could hold both write slots waiting for more; and that a remote `_reindex` cancelled
mid-page went on with its slots out. Its probes are `thread_pool.rs`'s
`branches_give_slots_back_only_while_all_wait_and_take_them_back_once` and
`reindex_remote.rs`'s `a_reindex_cancelled_mid_page_takes_its_slots_back_before_it_goes_on`.
Not measured for throughput: a bulk's embeddings pay a queue's turn after a wait that didn't
end at its first poll, which on a node with free slots is one uncontended acquire each (pool,
share, running), and the flood harness above calls no endpoint.

**Why a quarter of the slots, not half.** A version before the first gave writes `cores` slots
(8 here), and a lone tenant used all 8. On the same harness, with 8 writes a tenant alone indexed
67,348 docs/s on 7.1 threads (the one quiet flood). When four tenants all wrote, the node used
the same CPU for fewer documents (96,165-96,744 docs/s against 101,931-102,122 with one write
each), and every tenant's probe p50 went from 9.4-12.0 ms to 17.0-27.2 ms. Four tenants writing
one bulk each already kept 7.7 of the 8 threads busy: a write keeps more than one hardware
thread busy (its own thread, its preparation fanned out on the shared pool, and the refreshes and
merges it causes), so more writes only queue on the CPU in front of searches.

Raw outputs: `~/.cache/rsearch/t3-e5e62714-writeidle/{work2,work}/` on the machine that ran them.

```sh
# before: main's search-dev; after: this one's (or -E thread_pool.write.size=1 for one write a cluster)
RUN=before scripts/bench-search-fairness.sh <main's search-dev> ~/tenants
RUN=after scripts/bench-search-fairness.sh target/release/search-dev ~/tenants
```

#### The indexing throttle on a starved shard (2026-12-13)

"Writes on idle CPU" never reached the throttle. This flood does, and `_stats` now reports it
(`indexing.is_throttled`, `throttle_time_in_millis`: docs/search/compatibility.md, "Operations").

**How.** The same harness with one tenant: `search-dev --tenants 1` pinned to 8 threads, t1
alone, 8 bulk clients for 60 s into its one-shard index, under lane locks b and c. The starved
arm passes `--merge-threads 0`: the node lends no merge thread, so the shard merges on its own
thread only, at nice 10, while three writes run. The harness records each sample's
`is_throttled` and `throttle_time_in_millis` since this change; a second loop read `_stats` once
a second. Code `6ba3e02c6e`, release build. One run of the default budget and two of the starved
one, each about 80 s. "Throttled, of 60 s" is how far `throttle_time_in_millis` moved between
the once-a-second reads inside the flood; the rates by second are from the same reads:

| run | flood docs/s | throttled, of 60 s | first throttled | throttle periods | docs/s in throttled / unthrottled seconds | segments (flood) | after the flood | t1's top-10 p50 / p99 ms | foreign | load |
| --- | ---: | ---: | ---: | ---: | --- | --- | --- | --- | ---: | --- |
| starved 1 | 63,407 | 37.0 s | at 20.3 s | 6 | 54,700 / 78,300 | 38-108 | off 3.4 s after; 41.1 s in all | 14.7 / 72.5 | **2.70** | 35-38 |
| starved 2 | 74,752 | 34.2 s | at 18.6 s | 20 | 62,200 / 87,800 | 23-115 | still on 5 s after; 39.8 s by then | 12.4 / 79.4 | **1.98** | 29-37 |
| default budget | 81,752 | 0.9 s | (two short periods) | 2 | - / 82,700 | 24-90 | off; 0.9 s in all | 12.9 / 49.4 | 0.54 | 29-43 |

- **It engages when merges starve.** On one merge thread the shard's segments grew by 3.5-4.2 a
  second (13 to 80 in 19 s, 2 to 78 in 18 s). After 19-20 s more than `max_merge_count` (9)
  merges were in flight and the throttle came on, for 34-37 s of the 40 that were left.
- **What it does.** Writes run one at a time: 54,700-62,200 docs/s in the seconds that were
  throttled throughout, against 78,300-87,800 in the same run's unthrottled seconds, about 30%
  less. That is an upper bound on the throttle's own cost: the unthrottled seconds are the
  first 18-20 s of each flood, at 13-80 segments, and the throttled ones the rest, at 77-118,
  so the 30% is the throttle and the pile-up together. The default run, never throttled then,
  also fell to 44,000-66,000 docs/s in the seconds it had 69-86 segments, against its 82,700.
  The segment count stopped climbing: it stayed between 77 and 118 for those 40 s. It
  didn't come down during the flood, though: one writer still outruns one merge thread (which
  keeps up at 20,000 docs/s: the summary table's "sustained indexing"), so the throttle bounds
  the pile-up and doesn't end it.
- **It flaps at the boundary.** It stops with exactly `max_merge_count` merges in flight and
  starts again with one more, as Elasticsearch 9.5.5 does (docs/search/architecture.md, "Priority
  and throttle"): 6 and 20 periods, some under a second. `throttle_time_in_millis` adds them up.
- **After the flood** the merges catch up on their one thread: the throttle went off 3.4 s
  after the last write in one run and was still on 5 s after in the other, with nobody writing
  and the time still counting (it is the throttle's time, not the writes').
- **With the default budget** (4 lent merge threads) the same flood was throttled for 0.9 s in
  two short periods and indexed 81,752 docs/s.
- **Nothing lost.** Every run's `_count` matched its acknowledged documents, with no errors.
- **The host.** Both starved runs had 2.0-2.7 foreign cores on the server's 8 threads (other
  sessions' builds; the server used 4.0-4.5 cores against 7.0 in the default run), so their
  flood rates aren't comparable with the default run's. The comparisons above are inside one run.

Raw outputs: `~/.cache/rsearch/throttle-stats/bench/` on the machine that ran them.

```sh
TENANTS=1 ALL_S=5 IDLE_S=5 FLOOD_S=60 EXTRA="--merge-threads 0" RUST_LOG=info,search_index::shard=debug \
  scripts/bench-search-fairness.sh target/release/search-dev ~/throttle
```

#### On S3

Not run. This host has no S3 credentials (`ROLL_E2E_S3_BUCKET` isn't set), and a local MinIO
would measure the local disk, not S3. The cold start at 4–10 GiB and the takeover download
wait for credentials (Next).

### Rerun

```sh
cargo build --release -p search-server --bin search-dev
# 60 GB free plus MAX_DATA_GIB are needed; the data directory is deleted at the end.
CAP_S=1020 MAX_DATA_GIB=30 scripts/bench-search-size.sh target/release/search-dev ~/size-ceiling
# a paced run: RATE=20000 CHECKPOINTS_GIB=1; on a shared host: LOCKS="<lane lock files>"
# several shards: SHARDS=4; no cold starts: SKIP_COLD=1; the node's merge budget every second:
# EXTRA="--stats-file <file>"
# several tenants (4 clusters under rolld's node limits; results in ~/tenants/out/tenants/):
TENANTS=4 scripts/bench-search-fairness.sh target/release/search-dev ~/tenants
```

The run writes `<work dir>/out/<RUN>/`:

- `samples.jsonl`: every sample, probe, checkpoint and bench;
- `bulk-*.log`: every bulk's latency;
- `coldstart.jsonl`;
- `summary.md`: the tables above (`bench-search-size.py summary <out>`).

## Searches ahead of bulk (2026-12-05)

The size ceiling's follow-up 2: on a shard indexing 20,000 documents a second, a top-10 `match`
took 91 ms at p50 where the same index answered in 2.4 ms with nothing writing. Elasticsearch
keeps searches apart from bulk work with separate `search`, `write` and `refresh` thread pools.

### What made searches slow

Three things, each found before anything changed:

1. **The search paid for the refresh.** roll had no refresh timer: a search on a shard whose
   writes were older than `index.refresh_interval` (1 s) refreshed it first, writing a second of
   buffered documents into a segment on the search's own thread. At 20,000 documents a second
   that is a 20,000-document segment, 90–400 ms. The size ceiling's probe ran once a second, so
   every probe paid it. **Deciding check:** the same paced bulk with `index.refresh_interval: -1`
   (arm B below): the probe's p90 fell from 173 ms to 12 ms and the server's `took` p99 from
   381 ms to 4 ms.
2. **`_bulk` ran on the reactor.** A bulk's indexing (hundreds of milliseconds) ran on the tokio
   worker that read the request. At full speed, 8 bulk clients held all 8 workers, and a search's
   request waited for one to be read: with the refresh fixed, the probe's p99 was 406 ms while
   the server's `took` p99 was 36 ms.
3. **Writes held the slots searches run in** (rolld only; `search-dev` sets no node-wide cap):
   the node's `FairScheduler` gives every request one of `2 × cores` running slots, round-robin
   by cluster. A cluster on the fleet runs one write at a time (its `write` pool is sized for
   one processor), so it's several tenants indexing at once that fill a node's slots; then a
   search, of one of those tenants or not, waits for its cluster's turn behind their bulks.
   `search-server/tests/fairness.rs`'s `searches_never_wait_behind_the_nodes_writes`
   reproduces it (2 slots, 5 tenants indexing).

Ruled out: lock contention between the writer and searchers (at 20,000 docs/s the server's
`took` stayed at 4–9 ms at p99 whenever no refresh ran in the search), the shared search pool (a top-10 `match` on one
shard runs on its own thread; only `function_score`/`script_score` and multi-shard requests fan
out onto the pool that bulk preparation also uses), and merges (#1677's pool kept 8–44 segments
in every arm).

### The fix

- **Scheduled refreshes on refresh threads** (`search_es::engine::refresh`): a shard searched
  in the last 30 s and written since its last refresh is refreshed `index.refresh_interval`
  after its first unrefreshed write, on up to `clamp(cores / 2, 1, 10)` threads started on
  demand (gone after 2 s with nothing scheduled). A search on such a shard reads what was
  published and never waits for a refresh; it refreshes itself only when the writes are due and
  no refresh is running (the threads fell behind). Search-idle shards keep the old behaviour:
  their next search refreshes and waits, and searches that come meanwhile wait for it (#1846).
  A shard nobody reads still does no work. A refresh's CPU is charged to the cluster that wrote
  or searched. Every refresh, scheduled or not, drops the shard's request cache when it changed
  the searcher (before this, no periodic refresh did: a cached size-0 search kept its count from
  before it). A refresh that fails or panics keeps its writes and is tried an interval later.
- **`_bulk` off the reactor** (`search_es::rest`, as searches and by-query runs already were).
- **Writes hold at most half the slots** (`search_server::Node`): the node's cap stays
  `2 × cores`; a write first takes a share of the writes' half (a second `FairScheduler`, round
  robin by cluster too), then its running slot. Searches and everything else may use any free
  slot, so they never wait behind writes, and writes can't take the whole node. (A quarter of
  the slots since "Writes on idle CPU", where one cluster may hold all of those.)

### Measured

`scripts/bench-search-busy.sh`: `search-dev` (release) pinned to the size ceiling's 8 CPUs
(14-17,32-35, 8 GiB), clients on 10-13,28-31. Each arm creates the size ceiling's ECS index (one
shard), indexes 2M documents, force-merges it to one segment, probes a top-10 `match` on
`message` 5 times a second for 10 s idle, for 30 s while 8 bulk clients send 5,000-document
`_bulk`s (paced to 20,000 docs/s, or as fast as the server takes them), and for 10 s idle again.
`took` is the server's own time for the search. The host was shared (load 64–189).

| arm | build | probe p50 | p90 | p99 | `took` p99 | docs/s during the probe | load |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| A: 20,000 docs/s, refresh 1 s | before | 5.4 ms | 173 ms | 392 ms | 381 ms | 18,643 | 79 → 68 |
| B: 20,000 docs/s, refresh off | before | 3.5 ms | 12.2 ms | 44.4 ms | 4 ms | 18,546 | 75 → 189 |
| A | refresh threads only | 4.9 ms | 12.3 ms | 31.4 ms | 7 ms | 18,737 | 155 → 97 |
| A | the fix | 5.5 ms | 12.9 ms | 34.2 ms | 9 ms | 18,791 | 89 → 76 |
| D: as fast as it takes, refresh 1 s | before | 17.3 ms | 367 ms | 762 ms | 482 ms | 41,119 | 189 → 144 |
| D | before (again) | 19.4 ms | 360 ms | 1,237 ms | 800 ms | 39,718 | 92 → 88 |
| D | refresh threads only | 23.3 ms | 192 ms | 406 ms | 36 ms | 52,436 | 97 → 84 |
| D | the fix | 20.7 ms | 97 ms | 307 ms | 49 ms | 35,293 | 64 → 89 |

The same index answered the probe in 1.9–8.3 ms at p50 with nothing writing, before each arm.

After review round 1 (2026-12-05), one interleaved pair of D on one load window, `main`
(`abe71fd5d9`) and the reviewed fix (`fcbbcca11c`), in the order run:

| arm | build | probe p50 | p90 | p99 | `took` p99 | docs/s during the probe | docs/s preloading (no probe) | load |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| D | before | 17.6 ms | 330 ms | 701 ms | 444 ms | 78,974 | 60,238 | 64 → 61 |
| D | the fix | 20.3 ms | 74.6 ms | 315 ms | 44 ms | 31,360 | 65,023 | 55 → 69 |
| D | before | 22.7 ms | 356 ms | 1,111 ms | 657 ms | 33,523 | 45,244 | 69 → 73 |
| D | the fix | 16.7 ms | 44.5 ms | 88.1 ms | 37 ms | 53,963 | 31,713 | 73 → 64 |

- **At 20,000 docs/s** the probe's p90 fell from 173 ms to 12–13 ms and its p99 from 392 ms to
  31–34 ms: the same as with refreshes switched off (arm B), so nothing the refresh did is left
  in a search. The size ceiling's 91 ms p50 was the case where every search paid a refresh (one
  probe a second); at 5 probes a second, one in five paid it, which is the p90.
- **At full speed** the fix cut the p90 from 330–367 ms to 45–97 ms and the p99 from 0.70–1.24 s
  to 0.09–0.32 s; the server's own time stayed at 36–49 ms at p99, against 444–800 ms before. What is left is CPU: 8 bulk handlers,
  bulk preparation on the pool, up to 4 merges and 4–6 foreign cores on 8 CPUs.
  Elasticsearch shares the CPU the same way; the pools only stop searches from queueing.
- **Bulk throughput.** Paced, 18,546–18,791 docs/s in every arm (the target was 20,000; the
  clients' pacing is the limit). At full speed these runs can't tell: one build's own runs
  spread 2.4× on this host (`main` indexed 33,523 and 78,974 docs/s in the interleaved pair,
  45,244 and 60,238 preloading), and the fix's fell inside the same range (31,360–53,963 during
  the probe, 31,713–65,023 preloading; 35,293 and 52,436 in the first runs). A cost or gain
  smaller than that spread isn't ruled out. Every bulk returned 200, and `_count` matched the
  acknowledged documents in every arm.
- **Guards.** These fail on `main` (`abe71fd5d9`):
  - `search-es`'s `a_searched_shard_refreshes_off_the_search_path` (a write is published with no
    search asking; a search during a running refresh doesn't wait for it);
  - `a_periodic_refresh_busts_the_request_cache` (on `main` a cached size-0 search kept its count
    from before a periodic refresh) and `a_clone_that_publishes_the_source_busts_its_request_cache`
    (clone, shrink, split, snapshots and `_forcemerge` publish through the same path now);
  - `search-server/tests/fairness.rs`'s `searches_never_wait_behind_the_nodes_writes`: 5 tenants
    indexing on 2 slots; on `main` a search waited 1.07–1.25 s, where one bulk alone took
    245–375 ms.

  New with the refresh threads (no counterpart on `main`): `a_refresh_that_panics_is_tried_again`,
  `search-index`'s `a_refresh_that_panics_mid_conversion_keeps_its_writes` (a panic while a
  buffer is written leaves it to the next refresh), and
  `an_interval_set_back_after_minus_one_schedules_held_writes`.

Several shards and tenants: "Several shards" and "Several tenants" above (2026-12-07; `SHARDS`
in this harness). A 4-shard top-10 search answers like a 1-shard one at 20,000 docs/s. At full
speed it takes about twice as long (p99 80 against 46 ms), with the server's own time doubled
too. Part of that was its shards queueing on the search pool behind `_bulk`'s work; searches
go first there now ("Searches first on the pool" above), and what's left is CPU.

```sh
cargo build --release -p search-server --bin search-dev
scripts/bench-search-busy.sh target/release/search-dev ~/busy A RATE=20000 -- D RATE=0
# arms: label then env (RATE, REFRESH, EXT_REFRESH_S, PRELOAD, BUSY_S, PROBE_HZ); results in ~/busy/busy.jsonl
```

## Round 13: nested and http_logs rerun, nested date histograms from the points tree (2026-11-19)

The Rally losses left in `docs/search/README.md` (Next, the Rally item) were on two tracks:
nested `nested-date-histo` 1.17x, the nested bulk p50 1.16x and nested
`randomized-sorted-term-queries` (fixed by #125, not rerun since), and http_logs'
`sort-size-desc-after-force-merge-1-seg` 1.12x and `scroll` 1.03x (both against OpenSearch,
Round 8). This round reruns both tracks at origin/main `8a328a7d2`, explains what still loses, and
fixes `nested-date-histo`. Raw outputs, the harness and the scripts are in
`~/.cache/rsearch/round13/` on the machine that ran them (`out/` the rerun, `out-final/` the
fix, `nested/` and `httplogs/` the off-lane counts).

**Harness.** Round 11's (`bench-search-rerun.sh`, its per-race cgroup CPU, document counts and
merge totals), lane b only (server CPUs `10,11,28,29`, Rally on `12,13,30,31`, under the lane's
lock), 4 GiB each, 3 rounds alternating roll and Elasticsearch 9.5.5 with the order rotating.
nested ran with `RALLY_DOCS=2000000` (5,608,974 Lucene documents). http_logs ran the same 4,948,746
documents as Round 8's `ingest_percentage:2`, without decompressing the 33 GB corpus:
Rally's 8 bulk clients each index their slice of `documents-181998` and the first 280,000 documents of
their slice of `documents-191998`, then stop at 2% of their bulks. A script (`http_logs_subset.py`)
streams those documents into two files and points the track at them. Every race of both engines
ended with all 4,948,746 documents. OpenSearch 3.9 raced http_logs 3 more times right after,
since Round 8's two http_logs losses were against it. Rally's error rate was 0 for every task of every race (OpenSearch's
`terms_enum`, an API it doesn't have, excepted).

**Load.** The 1-minute load was 23-84. Foreign load on the lane's server CPUs, in % of the 4
CPUs, per race:

| track | roll | Elasticsearch | OpenSearch |
|---|---|---|---|
| nested, rerun | 39, 45, 37 | 39, 49, 41 | |
| nested, with the fix | 44, 53, 34 | 31, 55, 50 | |
| http_logs | 37, 47, 54 | 52, 45, 52 | 41, 53, 37 |

**The rerun** (`8a328a7d2`), p50 ms or docs/s, median (min-max):

| track | task | roll | Elasticsearch | OpenSearch | roll / best other | Round 8-9 |
|---|---|---:|---:|---:|---:|---:|
| nested | `nested-date-histo` | 293.2 (262.7-309.0) | 227.3 (216.9-263.4) | | 1.29 (tie) | 1.17 (tie) |
| nested | `randomized-sorted-term-queries` | 4.05 (3.93-4.20) | 15.02 (14.78-22.81) | | 0.27 | 1.23 against OpenSearch's 10.21 |
| nested | `index-append`, p50 | 439.6 (429.4-446.1) | 375.3 (359.0-401.6) | | 1.17 | 1.16 (tie) |
| nested | `index-append`, docs/s | 41,980 (41,665-42,195) | 38,349 (17,222-40,179) | | 0.91 | 0.92 (tie) |
| http_logs | `scroll` | 465.3 (459.8-473.7) | 471.3 (448.5-552.6) | 424.9 (414.6-463.1) | 1.09 (tie) | 1.03 (tie) |
| http_logs | `sort-size-desc-after-force-merge-1-seg` | 6.27 (5.87-6.74) | 8.56 (8.30-9.05) | 6.10 (5.97-7.00) | 1.03 (tie) | 1.12 (tie) |
| http_logs | `index-append`, docs/s | 140,109 (114,988-143,037) | 96,152 (55,394-113,734) | 54,451 (51,142-88,983) | 0.69 | |

Every other nested task leads Elasticsearch (0.54-0.84). Every other http_logs task leads or ties the
better of the two (0.19-0.98), except `200s-in-range`: 7.28 against OpenSearch's 6.98 ms, 1.04 (tie;
Round 8 0.76, roll 6.45). The nested sorted query now leads: #125 holds under Rally. It
wasn't raced against OpenSearch again, as its 4.05 ms is under half of OpenSearch's Round 9 10.21.

**Why each one stood.**

- **`nested-date-histo`** is a `nested` aggregation on `answers` with a monthly `date_histogram`
  on `answers.date` under `match_all`: 3,608,974 nested documents into 93 buckets. Counted off-lane
  (`perf stat`, 30 queries on the 12 segments the load left): 1,623.8M instructions and 224-310
  ms of CPU per query, about 450 instructions per nested document. The profile: 36% in the date
  histogram's collect loop, 22% in the nested aggregator walking each parent's children one
  `next_set_bit` at a time, 16% in batch doc-value decoding, 9% in pushing each child to the
  sub-aggregations, 12% in counting. Elasticsearch does the same per-document work (its
  `NestedAggregator` walks the parent bit set the same way) but spreads a shard's segments over
  threads. roll searches a shard on one thread. Tuning the per-document loops bought 28% (below).
  Counting from the points tree removes the per-document work.
- **The nested bulk p50** is not a throughput loss. Elasticsearch's bulk latency is bimodal:
  p50 359-402 ms, p99 2,812-4,208 ms. roll's is 0.82-1.03 s at p99. roll indexed more documents
  per second in every round (mean 41.7-42.5k against 16.0-40.0k), so its mean service time is
  lower (0.48 s against 0.52 s at 4 clients), on 483-512 s of server CPU per race against
  Elasticsearch's 605-675.
- **http_logs `scroll`** (25 pages of 1,000 on `match_all`) is a tie in which roll does less work. Off-lane on the
  same CPUs and data, roll spends 280 ms of server CPU per scroll (614M instructions), OpenSearch
  484-499 ms. roll's profile: 33% in the query phase (top-docs collection 13%, sorting each
  shard's 1,000-hit queue 9%, merging the shards' hits 6%), about 37% rendering the hits (JSON
  writing, the per-hit response map with its SipHash keys, zstd, the allocator). Pages
  continue from each shard's last hit (`ScrollCursor`) and fetch on several threads. The rest of
  Rally's 18.6 ms per page is Rally parsing 212 KB pages (both engines return the same size).
  The ranges touch (roll 459.8-473.7, OpenSearch 414.6-463.1).
- **`sort-size-desc-after-force-merge-1-seg`** is a tie against OpenSearch (1.03), and roll is
  ahead of Elasticsearch (0.73).

**The fix: `nested { date_histogram }` from the points tree.** Under a query that matches every
root document, a top-level `nested` aggregation collects every document of its path: each
nested document sits before its root, and every root matches. A field of that path (no
deeper one) has its points on exactly those documents. So on a segment with no deletions, no
`_doc_count` values and one point per document, the histogram's buckets are range counts on the
field's points tree, the same `FilterRewrite::counting` a top-level `date_histogram` already
used. The `nested` bucket's count is its path's bit set's cardinality, and the segment is never
iterated. Two more things this needed:

- In an index with nested objects the shard query is `bool { must: match_all, filter: root
  docs }` (`DefaultSearchContext.buildFilteredQuery`), so `matches_all` was false, and roll's
  top-level points shortcuts never fired on nested indices. `BindCtx::matches_every_root`
  recognises that shape. Only this path uses it, so the other shortcuts are unchanged.
- A sub-aggregation that took a segment from its statistics is no longer handed that
  segment's documents (`Subs::flush`), as the top-level collector already did.

Elasticsearch has no such path: its `date_histogram` rewrite to a filter-by-filter `range` is
top-level only. Where the shortcut doesn't apply (any other query, deletions, a sub-aggregation
under the histogram), the collected path got cheaper too. The nested aggregator now reads each
parent's children a word of the bit set at a time and pushes a batch's children together. The
date histogram's single-valued loop tries the previous document's bucket before searching the
rounding points.

Instructions per query (`perf stat` off-lane, 30 queries; the A/B binary had the three parts
behind a run-time switch, so code placement was the same for every column):

| query | base `8a328a7d2` | A/B binary, all off (same-code control) | child walk + date loop | + points tree | this branch, no switch |
|---|---:|---:|---:|---:|---:|
| `nested-date-histo` | 1,623.8M | 1,661.6M | 1,191.8M | 21.1M | 21.1M |
| the same under `match` on a random `tag` (collected) | 66.1M | | | | 52.1M |

CPU per `nested-date-histo` query went from 224-326 ms to 4.4-5.0 ms. Responses are identical to
the base's for `nested-date-histo`, the `match` variant (100 queries) and the other nested tasks
(`sorted`, inner hits, `nested`: 100 each). `es_nested_date_histogram.json` (a REST fixture
captured from Elasticsearch 9.5.5) covers the counted path, a deleted document, a root field and
a deeper nested field under the `nested` aggregation, and a filtered query.

**Rally with the fix** (this branch, same harness, 3 alternating rounds):

| task | roll, rerun | roll, with the fix | Elasticsearch | roll / Elasticsearch |
|---|---:|---:|---:|---:|
| `nested-date-histo` | 293.2 (262.7-309.0) | 9.29 (8.87-12.66) | 324.5 (289.3-343.9) | 1.29 (tie) → 0.03 |
| `randomized-sorted-term-queries` | 4.05 (3.93-4.20) | 4.09 (3.70-4.28) | 18.77 (18.77-23.18) | 0.22 |
| `index-append`, docs/s | 41,980 (41,665-42,195) | 40,062 (31,901-42,296) | 37,661 (25,780-51,891) | 0.94 (tie) |
| `index-append`, p50 | 439.6 (429.4-446.1) | 448.7 (433.1-575.2) | 364.5 (289.1-417.5) | 1.23 (p99 roll 0.83-1.05 s, Elasticsearch 2.09-3.70 s) |

The other nested tasks moved within their ranges. Server CPU per nested race went from 483-512 s
to 309-331 s (Elasticsearch 586-679), and a roll race from 313-331 s to 222-247 s.

**Where roll still loses** on these tracks: nowhere with the ranges apart. The nested bulk p50
is a latency-shape difference: roll has the lower mean, the lower tail and the higher docs/s.
http_logs `scroll` (1.09 against OpenSearch) and `sort-size-desc-after-force-merge-1-seg` (1.03)
are ties.

## Round 12: knn beams sized to each segment (2026-11-19)

Round 10's one loss with the ranges apart was dense_vector `knn-search-100-1000_multiple_segments`:
2.30x Elasticsearch (14.23 against 6.19 ms p50). This round finds the cause and fixes it, then
reruns dense_vector under Rally. Raw outputs: `~/.cache/rsearch/knn-multiseg/` (A/Bs, recall,
profiles) and `~/.cache/rsearch/round12/` (Rally) on the machine that ran them.

**What limits the task.** The track indexes 250,000 96-dim float vectors (`int8_hnsw`, `m` 32,
2 shards) and searches the segments the load left (`k` 100, `num_candidates` 1,000; no
force-merge). Loaded outside Rally as Rally loads it (`vab.py load`), roll ends with 4 segments
per shard (65k, 25k, 10k, 25k docs) and Elasticsearch with 3 (41k, 59k, 25k).

- Each of roll's segments searched its graph with the whole 1,000-candidate beam: 42.1M
  instructions per query on 4 segments per shard against 16.5M on one, 2.5x the work for the same
  hits. A profile (`perf record`, 400 queries) put about 80% of it in the graph search
  (`search_layer` 40%, heap pops 10%, sorting the beam 9%, int8 scoring 21%) and about 6% in zstd
  reading the hits' `_id`.
- On lane b outside Rally, with each engine warmed by 2,000 queries per task first, the two
  engines spend about the same CPU per query: roll 15.7-17.5 ms on 4 segments (12.9-14.0 on 3),
  Elasticsearch 14.1-16.1. Elasticsearch's p50 was 6.7-10.3 ms against roll's 9.3-14.7: it spreads
  a query over the 4 hardware threads (both shards, their segments concurrently), roll over one
  thread per physical core (2). Roll's latency follows its CPU per query. (Without the warm-up,
  Elasticsearch spent 32-35 ms of CPU per query, much of it its JIT compiler: under Rally the
  earlier `knn` tasks warm it.)
- Elasticsearch 9.5.5 ships Lucene 10.5.1, whose `AbstractKnnVectorQuery` no longer shares a
  global minimum score between segments (`MultiLeafKnnCollector` is no longer
  `TopKnnCollectorManager`'s collector). It collects optimistically instead: each segment searches
  a beam of `num_candidates · p + 16 · √(num_candidates · p · (1 − p))`, where `p` is the
  segment's share of the shard's docs, and a segment whose whole beam is in the shard's best
  `num_candidates` is searched again. At `p` 0.2 that beam is 402 instead of 1,000.

**The change** (`search-index`'s `KnnQuery`, a `steers_precisely` accessor in `search-codec`):
over several segments, an unfiltered search of a field whose graph steers by float or 8-bit
scores gives each segment Lucene's beam, at a margin of 24 standard deviations instead of 16
(below), at least `k` and at most the full beam. A segment whose whole beam made the shard's best
`num_candidates` is searched again with the full beam, as Lucene does. One-bit (`bbq`) and 4-bit
fields, filtered searches, nested (`parent_filter`) searches, `per_segment` (OpenSearch) and
exact searches keep the full beam.

Instructions per query (perf stat, 300 queries, native server; one binary built with
`-Cllvm-args=-x86-branches-within-32B-boundaries`, the full beam and λ chosen by a temporary
switch at run time, so code placement is the same for every column):

| layout | task | full beam | λ 16 (Lucene) | λ 24 (adopted) | λ 32 |
|---|---|---:|---:|---:|---:|
| 4 segments per shard | `100-1000` | 43.70M | 25.68M | 29.38M | 32.40M |
| 4 segments per shard | `10-100` | 6.36M | 5.65M | 6.20M | 6.37M |
| 3 segments per shard | `100-1000` | 35.48M | 24.44M | 27.61M | 30.13M |
| 3 segments per shard | `10-100` | 5.20M | 5.08M | 5.20M | 5.21M |

Cycles moved with them (`100-1000` on 4 segments: 54.9M → 36.3M at λ 24).

**Recall.** Recall@k against numpy's exact top k, for each switch on the same binary and data:
Rally's own dense_vector queries (1,000 per task, `vab.py`) and the vectors lane's 1M × 384
corpus (200 queries; 12 segments `int8_hnsw`, 14 `hnsw`, 17 `bbq_hnsw`):

| corpus | query | full beam | λ 16 | λ 24 |
|---|---|---:|---:|---:|
| dense_vector, 4 segments | `100-1000` | 1.0 | 0.9999 | 1.0 |
| dense_vector, 4 segments | `10-100` | 0.9983 | 0.9981 | 0.9983 |
| dense_vector, 3 segments | `100-1000` | 1.0 | 1.0 | 1.0 |
| dense_vector, 3 segments | `10-100` | 0.9982 | 0.9981 | 0.9982 |
| 1M `int8_hnsw` | `knn` k 10 / 100 | 0.9695 | 0.9695 | 0.9695 |
| 1M `int8_hnsw` | `knn` k 100 / 1,000 | 0.9968 | 0.9968 | 0.9968 |
| 1M `hnsw` | `knn` k 10 / 100 | 0.991 | 0.9905 | 0.991 |
| 1M `hnsw` | `knn` k 100 / 1,000 | 0.9993 | 0.9993 | 0.9993 |

The filtered rows (10% and 1% filters, both `k`s) and every `bbq_hnsw` row are byte-identical to
the full beam: those searches don't narrow. At λ 24, 3 of dense_vector's 100,000 `100-1000` hits
changed (each a hit near rank 100 swapped for a slightly lower one: recall 0.99997, which rounds to
1.0) and 1 of the 1M `int8_hnsw` corpus's 20,000 `k` 100 hits. No margin short of the full beam
kept every hit (λ 32 still changed two of the 16 result files).

Lane b (server `10,11,28,29`, client `12,13,30,31`, 4 GiB, Docker), the same binary with the
full beam and with λ 24, 3 alternating rounds, 500 queries after 600 of warm-up; `:8` is 8
clients. Server CPU ms per query and p50 ms, median (min-max):

| layout | task | CPU, full beam | CPU, λ 24 | p50, full beam | p50, λ 24 |
|---|---|---:|---:|---:|---:|
| 4 segments | `100-1000` | 15.13 (14.66-15.24) | 11.08 (10.71-11.18) | 8.78 (8.50-8.87) | 7.60 (6.54-7.94) |
| 4 segments | `100-1000:8` | 15.51 (15.50-15.69) | 10.80 (10.46-10.80) | 31.30 (31.26-32.95) | 21.38 (20.56-22.57) |
| 4 segments | `10-100` | 3.10 (3.02-3.13) | 3.16 (3.10-3.25) | 2.28 (2.22-2.38) | 2.64 (2.34-3.16) |
| 3 segments | `100-1000` | 12.39 (12.13-12.97) | 10.04 (9.96-10.77) | 8.19 (7.84-8.86) | 6.38 (6.28-11.03) |
| 3 segments | `100-1000:8` | 12.69 (12.60-13.12) | 10.25 (10.17-10.50) | 25.93 (25.86-26.64) | 21.37 (20.47-32.47) |
| 3 segments | `10-100` | 2.58 (2.50-2.66) | 2.70 (2.65-2.81) | 2.23 (2.09-2.26) | 2.37 (2.35-2.96) |

The λ 24 rounds drew as much or more foreign load (1.5-3.0 cores on the 4 server CPUs against
1.6-1.9). `10-100` is a tie: at `num_candidates` 100 only the smallest segment narrows
(instructions −3% and 0%).

**Rally** (Round 10's harness and subsets, `RALLY_DOCS=1000000` on the float corpus, lane b under
its lock, 3 rounds alternating roll and Elasticsearch 9.5.5 with the order rotating). roll ran
the A/B's binary (this branch plus the temporary switches) set to λ 24, which takes the
committed code's path. Every task other than `script-score-query` and `knn-recall-*` had a
0% error rate on both engines. p50 ms, median (min-max):

| task | Round 10 roll | Round 12 roll | Round 10 Elasticsearch | Round 12 Elasticsearch | roll / Elasticsearch, Round 10 → 12 | at equal foreign load (×/÷ s.e.) | verdict |
|---|---:|---:|---:|---:|---:|---:|---|
| `index-append`, docs/s | 12.4k (9.0k-16.8k) | 14.2k (13.9k-15.9k) | 5.3k (4.4k-5.6k) | 4.9k (3.3k-5.4k) | 0.43 → 0.34 | - | roll faster |
| `10-100_multiple_segments` | 4.20 (3.25-5.08) | 2.91 (2.85-3.17) | 4.83 (3.60-6.23) | 4.38 (4.24-8.23) | 0.87 (tie) → 0.66 | 0.53 (1.26) | roll faster |
| `100-1000_multiple_segments` | 14.23 (8.20-19.60) | 6.13 (5.91-6.21) | 6.19 (5.65-7.49) | 6.35 (6.18-9.08) | 2.30 → 0.97 (tie) | 0.83 (1.13) | tie |
| `10-100` | 2.24 (2.08-2.42) | 2.36 (1.99-2.46) | 3.64 (3.18-4.40) | 3.70 (3.43-4.01) | 0.62 → 0.64 | 0.59 (1.06) | roll faster |
| `100-1000` | 6.22 (5.52-6.89) | 5.33 (5.01-5.75) | 5.56 (5.27-6.65) | 6.20 (5.57-6.31) | 1.12 (tie) → 0.86 (tie) | 0.87 (1.03) | tie |

Foreign load on the lane's server CPUs per race: roll 58, 42, 41%; Elasticsearch 52, 46, 33%.
roll drew more, and still tied. Server CPU per race: roll 236, 246, 225 s (Round 10: 269-286);
Elasticsearch 483, 350, 367. RSS at the end of a race: roll 241-251 MiB, Elasticsearch
1,624-2,761. The force-merged rows don't run this code (one segment per shard): their moves are
run-to-run variation.

**Measured, not adopted:**

- **Lucene's margin, λ 16**: 12% fewer instructions than λ 24 on `100-1000` (25.7M against
  29.4M), but recall dropped on two corpora (table above).
- **Narrowing filtered searches** (Lucene narrows them too): recall with the 1% filter fell from
  0.9015 to 0.8725 (`int8_hnsw`) and from 0.963 to 0.9145 (`hnsw`) at `k` 10 / 100, and the
  `int8_hnsw` 10% filter at `k` 100 / 1,000 from 0.9964 to 0.9939. A filtered graph search steps
  over rejected nodes, and a narrow beam strands it.
- **Narrowing one-bit fields**: Round 9's port showed the recall loss (0.9935 → 0.9895 at `k` 10 /
  100 on 1M `bbq_hnsw`).

**Where roll still loses** on dense_vector: nowhere with the ranges apart. The two
`100-1000` tasks are ties (0.97 and 0.86).

## nyc_taxis bulk indexing: `best_compression`'s buffer segments (2026-11-19)

Round 11 (below) had Elasticsearch 9.5.5 ahead of roll on nyc_taxis indexing: 1.03x docs/s (a tie)
and 1.04x bulk p50, 1.10 ×/÷ 1.05 at equal foreign load, with roll slower in 3 of 3 rounds. This
explains the number and fixes its largest cause.

**How it was measured.** The track's own bulk shape: the first 2,000,000 trips, 10,000 documents
per `_bulk`, the track's index body (1 shard, `index.codec: best_compression`,
`index.refresh_interval: 30s`, `index.translog.flush_threshold_size: 4g`; mapping: 9
`scaled_float`, 2 `double`, 1 `integer`, 2 `date`, 2 `geo_point`, 6 `keyword` and 1 `text` field
the documents don't use). `search-dev` (release, line tables) ran on lane b's server CPUs
`10,11,28,29`, a Python loader on `12,13,30,31`, under the lane lock, at 8 clients (the track's
count) and 1. Each run counted the server's user instructions and cycles over exactly the load
(`perf stat` from the privileged perf container), its CPU time, the lane's busy time minus the
server's own CPU ("foreign"), then refreshed and checked `_count` and six aggregations (three
sums, a terms, a monthly date histogram, geo bounds). It waited for merges to finish, recorded
the segments and store size, and timed 300 `_mget` calls of 10 random ids (random-document
fetch). Every run below ended with the same `_count` (2,000,000) and identical aggregation
results. Scripts and raw results: `~/.cache/rsearch/nycbulk/` on the machine that ran them.

**What limits the bulk p50.** The CPUs. In the first 8-client loads (Round 11's binary) the
lane's 4 server CPUs were 97% busy: roll's own 2.9-3.1 CPUs plus 0.7-1.0 of other sessions' work.
8 clients × 10,000 documents are in flight, so a bulk's p50 is about 80,000 documents divided by
the throughput. The WAL isn't it (its thread used 1.9 s of CPU over a 40 s load). Lowering CPU per
document lowers the p50.

**Where roll's CPU went** (Round 11's binary, `perf record -e instructions:u` over an 8-client load,
by thread and symbol):

| | share of the server's instructions |
|---|---:|
| zstd compressing stored fields | **40%**: 16% on request workers, 8% on flush threads (segments written from the indexing buffer), 16% on merge threads |
| merges (all of it, zstd included) | 26% |
| the rest of the request path (fast parser, conversion, the buffer's term, point and doc-value writers, the WAL) | 34% |

roll wrote `best_compression` stored fields at zstd level 6 in 16 KiB chunks with a per-segment
dictionary. Level 6 searches for matches lazily: on these documents it costs 12.7 µs per document
to compress, against 2.6 µs at level 1 (the zstd CLI, 200k documents in independent 16 KiB
chunks with a trained 16 KiB dictionary, one pinned CPU). Each document is compressed when its
buffer becomes a segment and again in every merge. roll cut 26-35 segments of 10-50k documents per
2M-document load, and merged them 4-8 times during it; Elasticsearch merged 0 times.

**What Elasticsearch does differently.** From its 9.5.5 jar: `best_compression` is
`Zstd814StoredFieldsFormat` BEST_COMPRESSION: zstd level **3** on blocks of **240 KiB** (at most
2,048 documents) with **no dictionary**, so Lucene's merges copy clean compressed chunks without
recompressing them. Its indexing buffer is 10% of the heap (about 205 MB here), shared by the
node's shards; Lucene writes stored fields to the segment's file as documents arrive (they take no
buffer memory), and Elasticsearch adds no version-map entry for an auto-id append. Its 5-9
segments of 40k-710k documents per load were cut by its refreshes and flushes, not by memory: one
segment held 710k documents from a buffer of about 205 MB.

roll's buffer, per document on this track (the median over 80 buffer writes of one load): stored
fields 564 B, doc values 482 B, points 260 B, version-map entries 189 B, terms 89 B; about 1.4 KB
against Lucene's under 290 B. With a 64 MiB budget per shard, and several concurrent buffers per
shard (the largest is written when the budget is crossed), segments came out at 10-50k documents.

**Three fixes, measured** on one binary with run-time switches (a same-code control; arms
alternating; 3 rounds; median (min-max) of instructions per document):

| clients | arm | instructions/doc | cycles/doc | settled store | `_mget` of 10 random ids, p50 / CPU per doc |
|---|---|---:|---:|---:|---:|
| 8 | level 6 everywhere (before) | 206.8k (205.9-208.7) | 182.5k | 350.1 MB | 1.0 ms / 90 µs |
| 8 | level 1 for buffer segments, merges level 6 | 149.4k (147.2-153.1) | 142.5k | 353.9 MB | 1.3 ms / 113 µs |
| 8 | Elasticsearch's shape (level 3, 240 KiB, 2,048 docs, no dictionary) | 147.2k (143.5-148.5) | 142.3k | 347.2 MB | **3.5 ms / 327 µs** |
| 8 | 256 MiB buffer budget | 173.2k (173.0-181.3) | 162.0k | 348.3 MB | 1.2 ms / 100 µs |
| 8 | level 1 for buffer segments + 256 MiB | 142.6k (141.0-143.7) | 137.4k | 350.9 MB | 1.2 ms / 113 µs |
| 1 | level 6 everywhere (before) | 231.0k (228.2-232.5) | 178.7k | 344.0 MB | 1.1 ms / 93 µs |
| 1 | level 1 for buffer segments | 190.4k (189.4-192.2) | 150.6k | 344.8 MB | 1.2 ms / 110 µs |
| 1 | Elasticsearch's shape | 174.3k (173.8-176.4) | 137.3k | 338.1 MB | **3.4 ms / 307 µs** |
| 1 | 256 MiB buffer budget | 164.2k (164.1-167.8) | 135.1k | 344.0 MB | 1.2 ms / 110 µs |
| 1 | level 1 for buffer segments + 256 MiB | 143.9k (142.6-146.8) | 122.0k | 345.9 MB | 1.1 ms / 93 µs |

- Elasticsearch's own codec saves as much at 8 clients (-29%) and more at 1 (-25%), and its store
  is 1% smaller, but a random document's fetch decompresses a 240 KiB block: 3.4x the `_mget` time
  and 3x its CPU. That is the fetch phase of every query on every track, so it isn't adopted.
- Level 1 for buffer segments keeps the fetch path and the store (merges rewrite those segments at
  level 6): **adopted**.
- A bigger buffer (fewer, larger segments: 24 cut instead of 36-41 at 8 clients, 0-1 merges
  instead of 4-8) saves 16% alone and 4% more on top of level 1 at 8 clients, but 25% on top of it
  at one client. Raising the per-shard budget costs memory on a multi-tenant node; the buffer
  numbers above say where a memory-neutral version comes from (stored fields written as they
  arrive, as Lucene does: 40% of the buffer). Not done here (the README's Next).

**The change** (`StoredOptions::best_compression_buffer`): under `best_compression`, a segment
written from the indexing buffer stores its fields at zstd level 1 with the same 16 KiB chunks and
dictionary; merges keep level 6. The default codec is unchanged (level 3 at 2 KiB chunks; level 1
saves less there and costs 1-4% of size). The built change against its parent (the parent's code in
the experiment binary, with no switch set), alternating, 3 rounds:

| clients | binary | instructions/doc | cycles/doc | CPU µs/doc | docs/s | bulk p50 ms | settled store |
|---|---|---:|---:|---:|---:|---:|---:|
| 8 | parent | 206.9k (206.8-208.2) | 180.3k | 59.5 (52.7-59.6) | 56,764 (55,261-65,746) | 1,283 (1,059-1,360) | 350.1 MB |
| 8 | change | **149.7k** (148.1-150.3), -28% | 140.7k, -22% | 42.1 (41.2-48.5) | 91,346 (77,836-94,878) | 859 (840-1,002) | 350.9 MB |
| 1 | parent | 226.5k (225.8-231.0) | 183.5k | 60.7 (59.8-63.5) | 45,295 (44,123-51,312) | 211 (196-220) | 344.0 MB |
| 1 | change | **191.8k** (189.4-193.7), -15% | 149.4k, -19% | 49.1 (47.8-52.2) | 57,619 (52,728-59,106) | 173 (166-187) | 344.7 MB |

The change's instruction counts match the switched experiment arm's (149.7k against 151.0k,
191.8k against 191.9k), so the gain is the work removed, not code placement.

**Rally.** nyc_taxis, `RALLY_DOCS=2000000`, Round 11's harness (`bench-search-rerun.sh`, lane b,
4 GiB each), roll with the change, roll at its parent and Elasticsearch 9.5.5 rotating over 3
rounds, one round per lane-lock hold. Every race ended with 2,000,000 documents; Rally's error
rate was 0 for every task. Foreign load per race, %: roll 45, 39, 76; parent 56, 47, 62;
Elasticsearch 59, 46, 51.

| | roll | roll's parent | Elasticsearch 9.5.5 | at equal foreign load: change / parent, change / Elasticsearch |
|---|---:|---:|---:|---:|
| `index` docs/s | **78,385** (58,385-78,706) | 60,058 (53,681-62,781) | 35,774 (28,299-37,898) | 1.19 (×/÷ 1.06), 2.14 (×/÷ 1.06) |
| `index` p50 ms | **995** (936-1,337) | 1,309 (995-1,357) | 1,170 (1,167-1,675) | 0.91 (×/÷ 1.10), 0.80 (×/÷ 1.10) |
| server CPU per race, s | **144** (141-163) | 156 (155-180) | 263 (252-263) | 0.92 (×/÷ 1.05), 0.57 (×/÷ 1.05) |
| store at the race's end | 350-355 MB | 351-356 MB | 317-408 MB | |

The query tasks didn't move beyond their spreads (medians, change against parent: `default_1k`
12.1 against 11.9 ms, `range` 5.2 against 5.7, `distance_amount_agg` 43.6 against 61.4 with roll's
round 2 at 76% foreign load, `default_no_target`, `autohisto_agg` and `date_histogram_agg` within
0.3 ms).
Elasticsearch indexed far slower than in Round 11 (35.8k against 62.2k docs/s, 252-263 s of CPU per
race against 182-208), at similar foreign load and with merges free to run (149-164 GB free, no
held-merge log lines): unexplained. Its races don't decide this change, so the comparison that
does is the parent's, run the same hour: +19% docs/s and -8% server CPU per race at equal foreign
load. The bulk p50 is 0.91 ×/÷ 1.10: lower in 2 of 3 rounds, within the noise.

**The ECS log, for the README's one-client item.** The same profile on `bench-search-ecs.py`'s 1M
documents at one client (the default codec) has zstd at only 11% of instructions. Merges take 32%,
and 14% of everything is BP reordering at merge time (`bp::Ctx::bisect`): that is the
"BP only for time-series and log indices" item, the next lever for that number.

## Round 11: noaa and nyc_taxis with merges flowing (2026-11-18, `769dd6744`)

Round 10 found that Elasticsearch 9.1+ runs no merge, force-merges included, while less than about
93.5 GB of this host's disk is free, and that 4 of Round 9's 6 noaa Elasticsearch races ran with
merges held. This round reruns noaa and nyc_taxis with the fixed harness
(`scripts/bench-search.sh` starts Elasticsearch with `indices.merge.disk.check_interval=0`, #268)
to check Round 9's claims. Everything else is Round 9's: `search-dev` built in release (line
tables), here at origin/main `769dd6744`; Round 8's `bench-search-rerun.sh` instrumentation (per-race
cgroup CPU and document counts) on main's script; noaa `RALLY_DOCS=5000000` over six rounds and
nyc_taxis `RALLY_DOCS=2000000` over three; roll, Elasticsearch 9.5.5 and OpenSearch 3.9 at 4 GiB
each, the order rotating every round; lane b only (server CPUs `10,11,28,29`, Rally on
`12,13,30,31`, under the lane's lock). Since `c2b47b251`, the code these tracks run changed only
by #156 (request field locations computed only for the messages that print them) and #241
(performance metrics and slow logs). Raw outputs, the harness and the scripts are in
`~/.cache/rsearch/round11/` on the machine that ran them (`out/` the races as run, `out-fix/` the
reruns, `out-final/` the set the tables use).

**Elasticsearch merged in every noaa race.** After each race the harness recorded the index's
merge totals and segments, the free disk, and every Elasticsearch log line about held merges
since the race began:

| | Round 9 Elasticsearch | Round 11 Elasticsearch | Round 11 OpenSearch | Round 11 roll |
|---|---|---|---|---|
| noaa merges per race | 6, 7, then 0, 0, 0, 0 | 5-7 in all 8 races (reruns included) | 6-10 | 27-29 |
| noaa segments at the end | 11-12, then 62-65 | 14-15 (the reruns 12) | 11-20 | 6-13 |
| nyc_taxis merges per race | 1, 0, 0 | 0 in all 4 races (rerun included) | 1-2 | 12 |
| nyc_taxis segments at the end | 4, 10, 9 | 8-9 | 7-11 | 5-8 |
| "insufficient disk space" log lines | (logs not kept) | 0 in every race | - | - |
| free disk at a race's end | 91-98% of the disk used | 54-398 GB | | |

- The container ran with the check off (`_cluster/settings?include_defaults=true` at the end:
  `indices.merge.disk.check_interval: 0`). Three Elasticsearch noaa races ended with 54, 73 and
  86 GB free, under the ~93.5 GB at which the check holds merges, and merged 7 times each.
- **nyc_taxis was not held in Round 9, so Round 10 was wrong about it.** With merges free to run,
  Elasticsearch's nyc_taxis races still made no merge and ended with 8-9 segments, as Round 9's
  races 1 and 2 did (0 merges, 9-10 segments), which Round 10 put down to the hold. This is
  Elasticsearch's merge policy at this index size: 9.5.5's default tiered policy keeps up to 8
  segments per tier (`index.merge.policy.segments_per_tier: 8.0` in a new index's defaults), and
  2M trips flush into about that many. Round 9's nyc_taxis numbers are therefore not suspect for
  the hold. noaa's are: its 0-merge races carried 62-65 segments, against 11-15 whenever merges
  ran.
- OpenSearch 3.9 has no such check. Its defaults (`_cluster/settings?include_defaults=true` on
  the same image) have no `indices.merge.disk.*` setting; the nearest, `node.auto_force_merge.*`,
  belongs to an automatic force-merge that is off (`cluster.auto_force_merge.enabled: false`). It
  merged in every race of both rounds.

**The work happened.** After every race the harness read the index's document count: every
engine ended every race, reruns included, with noaa's 5,000,000 documents and nyc_taxis'
2,000,000. Rally's error rate was 0 for every task of every race.

**Load.** The host's 1-minute load ran 18-144 between the first race and the last (median 47).
The lane was held first by a pg-engine table (its lock, 15:56-16:28), then busy with other
sessions' unpinned builds. A sampler of
lane b's server CPUs every 5 s, minus each race's own container CPU, gives the share other
processes took during the race ("foreign"), in %:

| track | roll | Elasticsearch | OpenSearch |
|---|---|---|---|
| noaa, rounds 0-5 | 38, 42, 49, 39, 40, 23 | 38, 46, 53, 55, 46, 34 (reruns 59, 52) | 29, 25, 52, 32, 40, 34 (rerun 21) |
| nyc_taxis, rounds 0-2 | 26, 48, 70 (rerun 60) | 29, 40, 63 (rerun 50) | 43, 43, 64 (rerun 65) |
| Round 9 noaa | 12-58 | 16-54 | 15-54 |
| Round 9 nyc_taxis | 53-69 | 50-75 | 44-67 |

Round 9's rule is to rerun any race above 50%. The reruns waited for the lane to be under 35% busy
for a minute, or 45 minutes at most. noaa's OpenSearch race 2 (52%) reran at 21% and replaces it.
noaa's Elasticsearch races 2 and 3 (53%, 55%) reran at 59% and 52%, so the originals stay.
nyc_taxis' round 2 (roll 70%, Elasticsearch 63%, OpenSearch 64%) reran at 60%, 50.2% and 65%, so
its originals stay too. The tables give medians over the races as run, with that one replacement.
A second column fits each task's log(p50), or log(docs/s), against the engine and the race's foreign cores
over every race, reruns included. That gives roll / Elasticsearch and roll / OpenSearch at equal
foreign load, with the standard error as a factor. Columns: median (min-max) over the rounds; roll /
best other (below 1, roll is faster or indexes more; "tie" where roll's range overlaps that
engine's).

`noaa` (`RALLY_DOCS=5000000`, 1 shard; six rounds; p50 ms, the bulk task's median docs/s first):

| task | Round 9 roll | Round 11 roll | Round 9 Elasticsearch | Round 11 Elasticsearch | Round 9 OpenSearch | Round 11 OpenSearch | roll / best, Round 9 → 11 | at equal foreign load: / Elasticsearch, / OpenSearch (×/÷ s.e.) | verdict |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| `index`, docs/s | 63974 (58662-89608) | 76291 (61437-96043) | 54918 (35218-82107) | 57594 (42431-74700) | 36892 (30261-55045) | 47006 (35867-48953) | 0.86 (tie) → 0.75 (tie) | 0.80 (1.11), 0.54 (1.11) | tie; ahead of Elasticsearch in 6 of 6 rounds (Round 9: 5 of 6); holds |
| `index`, p50 | 555.4 (423.5-672.4) | 502.5 (393.3-613.3) | 554.9 (416.2-697.8) | 548.1 (462.5-666.7) | 887.4 (632.0-987.5) | 723.2 (659.1-828.7) | 1.00 (tie) → 0.92 (tie) | 0.99 (1.06), 0.60 (1.06) | tie |
| `range_field_big_range` | 8.07 (5.79-10.95) | 6.96 (4.89-9.80) | 9.83 (8.60-15.46) | 9.93 (6.32-10.56) | 12.93 (10.80-15.43) | 10.26 (9.23-13.23) | 0.82 (tie) → 0.70 (tie) | 0.75 (1.14), 0.58 (1.14) | tie (ahead in 4 of 6 rounds) |
| `range_field_small_range` | 7.80 (5.90-10.01) | 6.40 (4.92-11.00) | 9.73 (7.96-11.70) | 7.72 (5.91-9.40) | 9.56 (8.47-10.55) | 8.70 (7.60-11.00) | 0.82 (tie) → 0.83 (tie) | 0.91 (1.14), 0.73 (1.13) | tie (4 of 6) |
| `range_field_conjunction_big_range_small_term_query` | 8.44 (5.58-11.63) | 6.43 (5.46-8.78) | 8.52 (7.22-11.27) | 7.50 (6.32-8.07) | 8.95 (8.32-9.73) | 8.84 (7.75-10.08) | 0.99 (tie) → 0.86 (tie) | 0.88 (1.10), 0.74 (1.10) | tie (4 of 6) |
| `range_field_conjunction_small_range_small_term_query` | 7.72 (5.68-13.57) | 6.69 (5.64-8.33) | 9.62 (8.31-11.99) | 7.68 (7.45-10.35) | 11.24 (10.81-12.19) | 10.08 (8.95-11.38) | 0.80 (tie) → 0.87 (tie) | 0.84 (1.08), 0.62 (1.07) | tie (4 of 6) |
| `range_field_conjunction_small_range_big_term_query` | 7.89 (6.27-13.18) | 7.50 (5.44-9.42) | 10.75 (8.26-14.43) | 9.03 (7.20-11.36) | 11.45 (10.49-11.74) | 10.25 (9.23-12.01) | 0.73 (tie) → 0.83 (tie) | 0.86 (1.08), 0.65 (1.08) | tie (5 of 6) |
| `range_field_conjunction_big_range_big_term_query` | 6.80 (6.32-11.92) | 7.38 (5.73-8.96) | 10.15 (8.61-13.31) | 12.24 (7.64-13.73) | 13.21 (12.04-15.04) | 11.39 (10.35-11.49) | 0.67 (tie) → 0.65 | 0.69 (1.09), 0.59 (1.09) | tie with Elasticsearch, ahead of OpenSearch with the ranges apart; faster than Elasticsearch in 6 of 6 rounds, as in Round 9; holds |
| `range_field_disjunction_small_range_small_term_query` | 8.57 (5.97-13.44) | 7.93 (5.91-9.99) | 10.97 (8.61-13.11) | 8.36 (6.88-13.20) | 10.49 (9.38-11.71) | 9.28 (8.54-10.21) | 0.82 (tie) → 0.95 (tie) | 0.87 (1.11), 0.78 (1.11) | tie (4 of 6) |
| `range_field_disjunction_big_range_small_term_query` | 11.59 (6.14-16.05) | 8.95 (6.03-11.83) | 10.96 (8.97-13.86) | 9.62 (7.44-11.90) | 13.42 (11.86-14.40) | 11.14 (10.42-12.31) | 1.06 (tie) → 0.93 (tie) | 0.96 (1.09), 0.73 (1.09) | tie (3 of 6): Round 9's 1.06 is now 0.93, even at equal load |

`nyc_taxis` (`RALLY_DOCS=2000000`, the first 2M trips, one shard; three rounds):

| task | Round 9 roll | Round 11 roll | Round 9 Elasticsearch | Round 11 Elasticsearch | Round 9 OpenSearch | Round 11 OpenSearch | roll / best, Round 9 → 11 | at equal foreign load: / Elasticsearch, / OpenSearch (×/÷ s.e.) | verdict |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| `index`, docs/s | 51508 (48524-61698) | 60683 (55370-60854) | 48392 (38695-61992) | 62232 (45641-63746) | 38285 (29354-49307) | 34709 (28041-34896) | 0.94 (tie) → 1.03 (tie) | 0.88 (1.20), 0.52 (1.20) | tie; ahead of Elasticsearch in 1 of 3 rounds: Round 9's median lead didn't hold |
| `index`, p50 | 1329 (1141-1335) | 1206 (1037-1492) | 1460 (1157-1669) | 1158 (916.6-1185) | 2086 (1704-2351) | 2076 (1903-2348) | 0.91 (tie) → 1.04 (tie) | 1.10 (1.05), 0.61 (1.05) | tie; slower than Elasticsearch in 3 of 3 rounds |
| `default_no_target` | 1.40 (1.36-1.45) | 1.49 (1.32-1.56) | 6.36 (5.85-6.65) | 8.62 (7.53-9.14) | 4.81 (4.18-4.92) | 7.35 (5.36-9.28) | 0.29 → 0.20 | 0.15 (1.19), 0.18 (1.19) | roll faster |
| `default_1k` | 10.79 (9.25-12.50) | 10.42 (10.17-12.15) | 15.42 (13.92-16.05) | 16.37 (15.29-16.53) | 16.86 (15.61-17.19) | 17.84 (16.71-20.63) | 0.70 → 0.64 | 0.62 (1.09), 0.56 (1.09) | roll faster |
| `range` | 6.26 (5.70-7.31) | 5.93 (4.83-5.94) | 7.93 (7.53-8.74) | 9.85 (8.39-10.50) | 5.93 (4.92-6.27) | 6.73 (6.11-8.68) | 1.05 (tie) → 0.88 | 0.54 (1.11), 0.79 (1.11) | roll faster: Round 9's 1.05 against OpenSearch is gone |
| `distance_amount_agg` | 58.99 (55.17-65.93) | 46.09 (37.63-69.07) | 118.2 (94.52-269.2) | 78.32 (69.13-129.3) | 141.3 (118.7-183.3) | 109.4 (80.08-131.1) | 0.50 → 0.59 | 0.53 (1.16), 0.41 (1.16) | roll faster (its worst round 69.07 against Elasticsearch's best 69.13); holds, by less |
| `autohisto_agg` | 6.58 (6.36-8.34) | 6.46 (5.70-8.42) | 41.09 (33.70-75.38) | 34.77 (26.45-54.02) | 7.58 (6.80-8.52) | 6.91 (6.49-9.25) | 0.87 (tie) → 0.93 (tie) | 0.20 (1.16), 0.93 (1.16) | tie with OpenSearch (ahead in 2 of 3 rounds), as in Round 9 |
| `date_histogram_agg` | 2.41 (2.40-2.43) | 2.41 (1.97-2.68) | 13.25 (6.94-14.96) | 12.95 (10.82-13.60) | 6.15 (5.69-6.33) | 6.58 (6.00-6.68) | 0.39 → 0.37 | 0.19 (1.05), 0.38 (1.05) | roll faster; holds |

**Round 9's claims, checked:**

- noaa `range_field_conjunction_big_range_big_term_query`, faster than Elasticsearch in all six
  round pairs: **held.** 7.38 ms against Elasticsearch's 12.24 and OpenSearch's 11.39 (0.60
  against Elasticsearch, a tie by range; 0.65 against OpenSearch, the ranges apart). roll was
  faster than Elasticsearch in 6 of 6 rounds, and 0.69 ×/÷ 1.09 at equal foreign load.
- noaa indexing, 0.86 (a tie, ahead in 5 of 6 round pairs): **held, by more.** 76.3k docs/s
  against Elasticsearch's 57.6k (0.75, a tie), ahead in 6 of 6, 0.80 ×/÷ 1.11 at equal load.
- noaa's other range-field queries, ahead in median but ties: **held.** All eight are ahead of
  both engines in median and at equal foreign load, and all are still ties by range. Round 9's one
  median loss there, `range_field_disjunction_big_range_small_term_query` at 1.06x Elasticsearch,
  is now 0.93 (a tie; 0.96 ×/÷ 1.09 at equal load): even.
- Round 10's worry that the held merges flattered roll on noaa: **not borne out.** With merges
  flowing, Elasticsearch's noaa medians are 12-24% faster than Round 9's on six of the eight query
  tasks, the same on `range_field_big_range`, and slower on
  `range_field_conjunction_big_range_big_term_query` (below). roll's medians fell by about as much
  (5-24% on seven of eight), so the ratios barely moved.
- nyc_taxis `distance_amount_agg`, 0.50 (59 against 118 ms): **held, by less.** 46.09 ms against
  Elasticsearch's 78.32 (0.59; the ranges are apart by 0.06 ms; 0.53 ×/÷ 1.16 at equal load).
  Elasticsearch's 118 ms was Round 9's load, not the hold (below).
- nyc_taxis `date_histogram_agg`, 0.39: **held** (0.37). `autohisto_agg`, a tie with OpenSearch
  (0.87): **still a tie** (0.93; ahead in 2 of 3 rounds; 0.93 ×/÷ 1.16 at equal load).
- nyc_taxis `range`, 1.05x OpenSearch, a tie on Round 9's list of losses: **gone.** 5.93 ms against
  OpenSearch's 6.73, the ranges apart (0.88; 0.79 ×/÷ 1.11 at equal load).
- nyc_taxis indexing, roll ahead of Elasticsearch in median docs/s (0.94, a tie): **didn't hold.**
  Elasticsearch now indexes more in median, 62.2k docs/s against roll's 60.7k (1.03, a tie; roll
  ahead in 1 of 3 rounds; 0.88 ×/÷ 1.20 at equal load, so undecided). Its bulk p50 is lower in
  all three rounds (1.04, a tie; 1.10 ×/÷ 1.05 at equal load).
- roll's server CPU per race below both others' on every track: **holds on nyc_taxis** (151 s
  against 205 and 267), **not clearly on noaa**, where the medians are 347 s against
  Elasticsearch's 360 and the ranges overlap.
- Round 10's statement that nyc_taxis' Elasticsearch races 1 and 2 ran with merges held:
  **wrong** (above).

**Numbers that moved:**

- **Elasticsearch's `distance_amount_agg`, 118.2 → 78.32 ms** (OpenSearch 141.3 → 109.4, roll
  58.99 → 46.09): this is load. Round 9's nyc_taxis races drew 44-75% foreign load; this round's
  first two rounds drew 26-48%. The task has the track's steepest load slope: log(p50) rises 0.43
  per foreign core across all three engines, about 1.5x per core. Elasticsearch searches a shard's
  segments concurrently on the same four CPUs the foreign work takes. Round 8 measured it at 81.07
  ms. roll's least-loaded race (26%) took 37.63 ms, the figure of #29's one-client A/B (37.8).
- **Elasticsearch's noaa query p50s** are mostly lower with merges flowing (see the claims above).
  Every race ended at 12-15 segments, where 4 of Round 9's 6 had 62-65. Round 9's held races took
  8.6-15.5 ms on these tasks, against 8.0-10.2 in its two merged races.
  `range_field_conjunction_big_range_big_term_query` went the other way, 10.15 → 12.24 ms. Its
  races spread from 7.64 to 13.73 ms with the same 14-15 segments, and the spread doesn't follow
  the foreign load (13.73 ms at 38%, 7.64 at 34%, 9.75 at 46%). Unexplained.
- **Indexing:** every engine indexed noaa faster in median docs/s (roll +19%, OpenSearch +27%,
  Elasticsearch +5%), and on nyc_taxis roll (+18%) and Elasticsearch (+29%) did, OpenSearch not
  (-9%). Neither reference's code changed. In Round 9 the disk was 91-98% full; here 54-398 GB was
  free at the races' ends. That may matter, but it wasn't measured. Unexplained.
- **Elasticsearch's and OpenSearch's nyc_taxis `default_no_target`** (6.36 → 8.62 and 4.81 → 7.35
  ms) and **`range`** (7.93 → 9.85 and 5.93 → 6.73) are slower, while roll's are flat or faster
  (1.40 → 1.49, 6.26 → 5.93). Elasticsearch's segment counts match Round 9's races 1 and 2 (8-10).
  These tasks barely follow the foreign load (slopes +0.06 and +0.08). Unexplained.
- **roll's noaa query p50s** are 5-24% lower in median on seven of eight tasks
  (`range_field_conjunction_big_range_big_term_query` +9%). #156 removed a scan of every request
  body, but nobody measured what it does for these queries. roll's races drew 23-49% foreign load
  here, against 12-58% in Round 9. Unexplained beyond that.

**Server CPU per race** (the container's CPU over the whole race, seconds, median (min-max)),
Round 9 → Round 11, and **RSS at the end of a race** (MiB):

| track | roll CPU | Elasticsearch CPU | OpenSearch CPU | roll RSS | Elasticsearch RSS | OpenSearch RSS |
|---|---:|---:|---:|---:|---:|---:|
| noaa (6 rounds) | 367 (285-398) → **347** (276-393) | 397 (343-468) → 360 (324-436) | 505 (410-613) → 455 (436-517) | **686-897** | 2,356-2,750 | 2,096-2,705 |
| nyc_taxis | 164 (163-184) → **151** (146-178) | 193 (185-217) → 205 (182-208) | 228 (207-245) → 267 (211-275) | **228-376** | 2,656-2,691 | 2,568-2,647 |

roll's noaa RSS at the end of a race is 686-897 MiB, against Round 9's 549-816: unexplained, not
investigated.

**Where roll still loses on these two tracks** (median above 1, ranked):

1. nyc_taxis `index` (the bulk task's p50): 1.04x Elasticsearch (1,206 against 1,158 ms, a tie).
   roll was slower in 3 of 3 rounds, and 1.10 ×/÷ 1.05 at equal foreign load, so it is likely
   real. Round 9: 0.91.
2. nyc_taxis `index` docs/s: 1.03x Elasticsearch (60.7k against 62.2k, a tie). roll was ahead in
   1 of 3 rounds; 0.88 ×/÷ 1.20 at equal load, so undecided. Round 9: 0.94.

Nothing else on these two tracks has a median above 1. The closest are noaa's
`range_field_disjunction_big_range_small_term_query` (0.93) and
`range_field_disjunction_small_range_small_term_query` (0.95), both ties. Across all tracks, with
the other tracks at their last rerun, the losses rank: dense_vector
`knn-search-100-1000_multiple_segments` 2.30x Elasticsearch (Round 10, the ranges apart); nested
`randomized-sorted-term-queries` 1.23x OpenSearch (Round 9; #125 fixes it, Rally rerun pending);
nested `nested-date-histo` 1.17x (tie); the nested bulk p50 1.16x (tie); http_logs
`sort-size-desc-after-force-merge-1-seg` 1.12x (Round 8, tie); these two nyc_taxis indexing rows;
http_logs `scroll` 1.03x and the pmc and so bulk p50s (Round 8, ties). Round 10's four so_vector
8-client ties that its fit puts above 1 stay undecided.

## Round 10: vectors (2026-11-18, `c1765cfae`)

This round reruns `so_vector` and `dense_vector` against Elasticsearch 9.5.5 at origin/main
`c1765cfae`. Since Round 9 (`807396e0b`), that adds #156 (request fields' source locations
computed only for the messages that print them) and #180 (knn CPU on merged segments).
`search-dev` is built in release (line tables). The harness, subsets and parameters are Round 9's
(`bench-search-rerun.sh`, so_vector `RALLY_DOCS=200000`, dense_vector `1000000` on the float
corpora, lane b: server `10,11,28,29`, Rally `12,13,30,31`, under the lane's lock, 4 GiB each,
roll and Elasticsearch alternating with the order rotating). There is one change: Elasticsearch
now starts with `indices.merge.disk.check_interval=0`, because its merges were being held (below).
The tracks' `knn-recall-*` and `script-score-*` tasks fail on both engines, as in Rounds 6-9, and
are left out. Raw outputs: `~/.cache/rsearch/vectors-r10/` on the machine that ran them
(`out-fix/` and `out-fix2/`; `out/` holds the discarded runs).

**Elasticsearch's merges were held by its merge disk check, in this round's first runs and in
Round 9.** The harness turns the allocation watermarks off
(`cluster.routing.allocation.disk.threshold_enabled=false`, a node setting passed at start;
`GET _cluster/settings?include_defaults=true&filter_path=**.disk*` returns `"false"`). No race log
or Rally log of either round has a watermark, flood-stage, `read_only_allow_delete` or
`cluster_block` line. But Elasticsearch 9.1+ has a second, separate check: its merge scheduler runs
no merge, force-merges included, while the available disk space is below
`indices.merge.disk.watermark.high` (95%, at most 100 GB of headroom: about 93.5 GB on this
1.87 TB disk), checked every 5 s (`indices.merge.disk.check_interval`). The shared disk was
91-97% used during both rounds (the cleanup timer's journal), so free space hovered around that
line. The evidence:

- This round's first runs (before the fix) had force-merges of 1,433 s and 3,763 s, against
  10-91 s otherwise. The one Elasticsearch log still readable (the containers are `--rm`)
  repeats "There are merge tasks enqueued but there's insufficient disk space available to
  execute them" (82 times, at 42-45 GB available).
- A private Elasticsearch 9.5.5 with the harness's settings, at 50 GB available: 40 refreshed
  bulks stayed at 41 segments, and a force-merge didn't finish in 120 s (26 of those warnings).
  With `indices.merge.disk.check_interval=0`, the index merged to 2 segments in the background,
  force-merged in 0.36 s, and logged no warnings.
- With the fix, every Elasticsearch race of both tracks merged (so_vector: 6 merges per race,
  against 4 in the first race after a container start before the fix), and force-merges took
  10-91 s.

`scripts/bench-search.sh` now starts Elasticsearch with `indices.merge.disk.check_interval=0`.
Every number below is from runs with it. This round's earlier runs are discarded.

**Round 9's Elasticsearch numbers taken under the hold.** All of Round 9's Elasticsearch races
ran with the check on. These show it held. Their Elasticsearch server logs weren't kept, so the
cause is inferred, not logged:

- Round 9 vectors: so_vector's first Elasticsearch race (4 merges against 6; force-merge
  1,315 s, ending 70 s after the cleanup timer freed 46 GB at 00:17; `default-match-all` 14 ms
  against 6 ms in the next race), and dense_vector's races 0 and 2 (force-merges of 320 s and
  730 s against 10 s). The force-merged tasks ran after the force-merge finished, on one segment
  per shard.
- Round 9 fixed tracks: in 4 of noaa's 6 Elasticsearch races (the first set's race 2 and all of
  the second set), 0 merges and 62-65 segments at the end, against 6-7 merges and 11-12 segments
  in races 0 and 1 of the first set. noaa has no force-merge, so those races searched about five
  times the segments; their p50s (8.6-15.5 ms) don't separate cleanly from the merged races'
  (8.6-10.2). In nyc_taxis' races 1 and 2, 0 merges and 9-10 segments, against 1 merge and 4
  segments in race 0. (Round 11 corrects this: with the check off, every nyc_taxis race made 0
  merges and ended with 8-9 segments. That is Elasticsearch's merge policy at this size, not the
  hold, so nyc_taxis wasn't held.) nested shows no sign (6-7 merges and 7-13 segments in every race). geonames
  merged 0-1 times in every race of Rounds 8 and 9 alike, so its numbers can't tell. OpenSearch
  has no such check.
- Round 8's merge counts (27-31 per race on these tracks) are not a baseline: its Elasticsearch
  indices were larger at the end (so_vector 2.43 GB and 43 segments, against 0.77 GB and 2), so
  those races ran a different load.

**The work happened.** A poller logged each engine's document count every 5 s: every race ended
with so_vector's 200,000 documents and dense_vector's 250,000 (200,000 loaded, then 50,000 by the
update task) on both engines. Every task other than `knn-recall-*` and `script-score-*` had a 0%
error rate in every race. (Rounds 8 and 9 counted documents under `<track>*`, which these tracks'
index, `vectors`, doesn't match: their count lines were empty.)

**Load.** The host's 1-minute load ran 14-86, and other sessions' unpinned builds and tests
(`rustc`, `tsc`, `cc1`, browsers) ran on the lane's CPUs throughout, even at load 21. The lane's
server CPUs, sampled every 5 s, minus the race's own container CPU, give each race's "foreign"
share, in %:

| track | roll | Elasticsearch |
|---|---|---|
| so_vector | 47, 21, 36 | 62, 50, 56 (reruns: 62, 68) |
| dense_vector, set 1 | 56, 82, 65 | 53, 59, 54 |
| dense_vector, set 2 | 40, 63, 45 | 57, 59, 60 |

Round 9's rule was to rerun a race above 50%. dense_vector ran a second whole set (gated on a
5-minute load under 25, which came at 04:04), and so_vector's two Elasticsearch races over 50% ran
again alone at 06:02. Neither came in under 50%. The tables therefore give medians over the races
as run (so_vector: the first set's 3 rounds; dense_vector: both sets, 6 rounds), and a ratio
adjusted for foreign load. For each task, a least-squares fit of log(p50) against the engine and
the race's foreign cores, over every race with the fix (so_vector 3 roll and 5 Elasticsearch
races, the reruns included; dense_vector 6 and 6), gives roll / Elasticsearch at equal foreign
load, with its standard error as a factor. "tie" is where the ranges overlap.

`dense_vector` (6 rounds each). The first row is the whole load's rate (200,000 / the bulk task's
time in Rally's log), as in Round 9:

| task | Round 9 roll | Round 10 roll | Round 9 Elasticsearch | Round 10 Elasticsearch | roll / Elasticsearch, Round 9 → 10 | at equal foreign load (×/÷ s.e.) | verdict |
|---|---:|---:|---:|---:|---:|---:|---|
| `index-append`, docs/s | 12.1k (10.4k-13.3k) | 12.4k (9.0k-16.8k) | 3.9k (3.4k-4.9k) | 5.3k (4.4k-5.6k) | 0.32 → 0.43 | - | roll faster |
| `10-100_multiple_segments` | 4.76 (4.00-5.75) | 4.20 (3.25-5.08) | 6.93 (4.34-12.72) | 4.83 (3.60-6.23) | 0.69 (tie) → 0.87 (tie) | 0.84 (1.13) | tie |
| `100-1000_multiple_segments` | 14.00 (12.97-15.50) | 14.23 (8.20-19.60) | 9.30 (6.54-16.56) | 6.19 (5.65-7.49) | 1.51 (tie) → 2.30 | 2.08 (1.16) | Elasticsearch faster |
| `10-100` | 2.92 (2.59-2.97) | 2.24 (2.08-2.42) | 3.55 (3.53-3.96) | 3.64 (3.18-4.40) | 0.82 → 0.62 | 0.61 (1.06) | roll faster |
| `100-1000` | 7.13 (6.88-7.37) | 6.22 (5.52-6.89) | 6.11 (5.94-6.22) | 5.56 (5.27-6.65) | 1.17 → 1.12 (tie) | 1.08 (1.05) | tie |

`so_vector` (3 rounds each; p50 ms, `index-append` docs/s first):

| task | Round 9 roll | Round 10 roll | Round 9 Elasticsearch | Round 10 Elasticsearch | roll / Elasticsearch, Round 9 → 10 | at equal foreign load (×/÷ s.e.) | verdict |
|---|---:|---:|---:|---:|---:|---:|---|
| `index-append`, docs/s | 1680 (1587-1890) | 1971 (1779-2181) | 914.4 (832.4-1397) | 1201 (1004-1354) | 0.54 → 0.61 | - | roll faster |
| `index-append`, p50 | 239.7 (206.5-241.6) | 190.7 (182.6-194.4) | 532.3 (395.9-600.3) | 504.2 (473.8-505.9) | 0.45 → 0.38 | - | roll faster |
| `default-match-all` | 5.32 (4.85-5.66) | 4.36 (3.68-4.60) | 14.39 (6.30-19.55) | 5.93 (5.73-8.10) | 0.37 → 0.74 | 0.59 (1.68) | roll faster |
| `default-match-all-multi-client` | 7.69 (7.65-9.83) | 5.31 (3.30-6.07) | 27.45 (9.51-31.00) | 14.22 (9.22-15.07) | 0.28 (tie) → 0.37 | 0.52 (1.47) | roll faster |
| `10-50-match-all` | 6.59 (6.57-7.39) | 5.71 (5.37-6.01) | 9.39 (6.48-10.85) | 6.56 (6.00-7.53) | 0.70 (tie) → 0.87 (tie) | 0.76 (1.34) | tie |
| `100-300-match-all` | 16.10 (14.78-19.86) | 13.38 (13.14-17.08) | 19.70 (15.36-24.87) | 13.51 (12.76-18.71) | 0.82 (tie) → 0.99 (tie) | 0.87 (1.36) | tie |
| `100-300-match-all-multi-client` | 45.51 (32.90-51.41) | 31.96 (27.49-36.94) | 54.40 (31.34-56.69) | 32.65 (30.30-33.61) | 0.84 (tie) → 0.98 (tie) | 1.23 (1.17) | tie |
| `10-50-acceptedAnswerId` | 9.05 (9.00-9.60) | 6.09 (5.40-6.31) | 11.10 (6.46-13.08) | 6.76 (6.47-7.16) | 0.81 (tie) → 0.90 | 0.83 (1.35) | roll faster |
| `10-50-java` | 9.76 (8.72-10.49) | 8.13 (5.74-8.16) | 11.12 (8.56-11.50) | 7.89 (7.31-9.33) | 0.88 (tie) → 1.03 (tie) | 0.91 (1.34) | tie |
| `10-50-css` | 9.57 (7.93-9.87) | 6.70 (5.36-7.50) | 8.43 (5.35-9.74) | 5.90 (4.30-6.63) | 1.13 (tie) → 1.13 (tie) | 1.05 (1.40) | tie |
| `10-50-concurrency` | 7.06 (6.10-8.20) | 3.32 (2.82-4.13) | 8.73 (5.40-9.44) | 4.86 (4.34-6.83) | 0.81 (tie) → 0.68 | 0.54 (1.40) | roll faster |
| `10-50-concurrency-multi-client` | 15.66 (9.62-20.97) | 2.91 (2.61-4.35) | 14.20 (7.23-21.30) | 7.87 (6.99-9.90) | 1.10 (tie) → 0.37 | 0.52 (1.40) | roll faster |
| `10-50-random-10-percent` | 6.73 (6.64-9.26) | 5.11 (4.38-6.24) | 9.15 (6.18-13.45) | 7.31 (5.91-9.58) | 0.74 (tie) → 0.70 (tie) | 0.54 (1.35) | tie |
| `10-50-random-10-percent-multi-client` | 17.60 (13.20-19.32) | 7.39 (7.13-13.04) | 22.90 (14.51-30.60) | 16.20 (12.00-30.02) | 0.77 (tie) → 0.46 (tie) | 0.43 (1.69) | tie |
| `default-random-20-percent` | 5.17 (5.11-7.45) | 4.39 (3.60-4.87) | 7.74 (5.98-8.88) | 7.03 (6.14-8.25) | 0.67 (tie) → 0.62 | 0.52 (1.23) | roll faster |
| `10-50-random-20-percent` | 7.44 (6.74-8.92) | 5.66 (4.51-6.36) | 8.15 (6.54-8.89) | 6.62 (6.34-9.94) | 0.91 (tie) → 0.86 (tie) | 0.58 (1.26) | tie |
| `100-300-random-10-percent` | 17.34 (16.00-18.72) | 13.36 (12.30-15.57) | 16.95 (15.23-17.90) | 13.16 (12.29-19.79) | 1.02 (tie) → 1.02 (tie) | 0.71 (1.27) | tie |
| `100-300-random-20-percent` | 18.80 (14.92-19.53) | 13.70 (12.42-15.72) | 14.54 (14.41-17.20) | 15.02 (11.59-17.94) | 1.29 (tie) → 0.91 (tie) | 0.94 (1.27) | tie |
| `default-match-all-force-merge` | 3.68 (3.21-3.99) | 2.52 (2.19-3.08) | 4.76 (4.59-7.99) | 4.47 (3.91-4.90) | 0.77 → 0.56 | 0.50 (1.22) | roll faster |
| `default-match-all-multi-client-force-merge` | 8.02 (5.68-9.33) | 3.45 (2.94-6.89) | 4.78 (4.02-13.23) | 6.59 (3.51-9.01) | 1.68 (tie) → 0.52 (tie) | 1.37 (1.57) | tie |
| `10-50-match-all-force-merge` | 5.38 (4.56-6.08) | 2.95 (2.82-3.26) | 4.81 (4.58-5.65) | 4.73 (4.33-5.01) | 1.12 (tie) → 0.62 | 0.59 (1.14) | roll faster |
| `100-300-match-all-force-merge` | 11.30 (10.55-11.33) | 8.39 (7.90-10.85) | 12.17 (11.52-14.04) | 14.05 (10.78-15.33) | 0.93 → 0.60 (tie) | 0.54 (1.21) | tie |
| `100-300-match-all-multi-client-force-merge` | 22.02 (22.02-22.64) | 14.29 (11.94-19.99) | 19.79 (19.52-31.51) | 21.28 (16.75-28.19) | 1.11 (tie) → 0.67 (tie) | 1.15 (1.33) | tie |
| `10-50-acceptedAnswerId-force-merge` | 5.75 (5.03-5.95) | 3.00 (2.89-3.82) | 5.08 (4.50-6.21) | 4.99 (4.80-5.13) | 1.13 (tie) → 0.60 | 0.58 (1.16) | roll faster |
| `10-50-java-force-merge` | 5.84 (5.65-7.37) | 4.98 (3.74-5.04) | 5.65 (5.24-6.73) | 5.11 (5.10-5.59) | 1.03 (tie) → 0.98 | 0.69 (1.13) | roll faster |
| `10-50-css-force-merge` | 6.71 (6.51-9.21) | 5.04 (4.47-5.44) | 5.58 (4.97-6.88) | 5.38 (5.22-5.43) | 1.20 (tie) → 0.94 (tie) | 0.83 (1.15) | tie |
| `10-50-concurrency-force-merge` | 7.60 (6.86-7.83) | 3.25 (2.56-3.52) | 5.23 (4.89-5.96) | 5.93 (5.20-6.02) | 1.45 → 0.55 | 0.44 (1.13) | roll faster |
| `10-50-concurrency-multi-client-force-merge` | 17.07 (11.73-18.62) | 3.78 (2.93-4.13) | 6.09 (6.09-9.69) | 6.78 (6.40-12.06) | 2.80 → 0.56 | 0.46 (1.51) | roll faster |
| `10-50-random-10-percent-force-merge` | 5.17 (5.02-7.14) | 3.02 (2.86-3.34) | 4.66 (4.32-4.75) | 4.79 (4.25-4.88) | 1.11 → 0.63 | 0.63 (1.19) | roll faster |
| `10-50-random-10-percent-multi-client-force-merge` | 13.40 (11.55-15.13) | 4.36 (2.77-6.45) | 5.79 (4.81-8.47) | 6.49 (3.86-8.92) | 2.32 → 0.67 (tie) | 1.48 (1.37) | tie |
| `default-random-20-percent-force-merge` | 4.31 (4.09-5.29) | 2.67 (2.53-2.96) | 4.63 (4.12-4.75) | 4.43 (3.77-5.49) | 0.93 (tie) → 0.60 | 0.72 (1.21) | roll faster |
| `10-50-random-20-percent-force-merge` | 6.11 (4.88-6.17) | 3.63 (3.02-3.70) | 4.90 (3.82-5.53) | 4.97 (3.88-5.66) | 1.25 (tie) → 0.73 | 0.67 (1.25) | roll faster |
| `100-300-random-10-percent-force-merge` | 12.03 (12.03-12.04) | 10.34 (8.86-10.91) | 11.10 (10.19-12.97) | 14.09 (11.56-15.00) | 1.08 (tie) → 0.73 | 0.66 (1.16) | roll faster |
| `100-300-random-20-percent-force-merge` | 9.86 (9.83-12.38) | 9.48 (8.65-9.94) | 11.97 (9.91-14.36) | 14.60 (12.42-15.58) | 0.82 (tie) → 0.65 | 0.67 (1.15) | roll faster |

The so_vector fit's standard errors are wide (×/÷ 1.13-1.69): roll has only three races, at 21-47%
foreign, and Elasticsearch five at 50-68%, so the fit leans on a short stretch of foreign load.
Where it and the medians disagree, the verdict stays a tie.

**Server CPU per race** (the container's CPU over the whole race, seconds, median (min-max)),
Round 9 → Round 10: so_vector roll 583 (537-594) → **473** (434-475), Elasticsearch 741 (514-793)
→ 541 (531-634); dense_vector roll 287 (283-289) → **273** (269-286), Elasticsearch 396
(347-536) → 338 (313-441). **RSS at the end of a race**: so_vector roll 815-824 MiB against
Elasticsearch's 3,338-3,347; dense_vector roll 234-278 against 1,780-2,662.

**Numbers that moved, explained:**

- **Elasticsearch's unmerged so_vector tasks are about twice as fast as in Round 9**
  (`default-match-all` 14.39 → 5.93 ms, `-multi-client` 27.45 → 14.22): Round 9's first
  Elasticsearch race ran under the merge hold (14 ms in that race against 6 in the next).
- **roll's `100-1000_multiple_segments` splits in two** (8.2-10.8 ms in three rounds, 17.7-19.6
  in the other three): the slow rounds ran while the lane was 94-100% busy during that task (roll's
  own two search threads are about half of it), and the fast ones at 55-87%. Ruled out: roll's
  segment layout (off the lane, 6-8 segments after the load gave 12.7-17.0 ms, not a 2x split)
  and background merges hidden from Rally's wait (after the load, `merges.current` stayed 0, the
  segments didn't change, and the server was idle for 90 s). In its unsaturated rounds roll still
  loses, at 8.2-10.8 ms against Elasticsearch's 5.65-7.49.
- **Elasticsearch's dense_vector `_multiple_segments` rows sit at the low end of Round 9's range**
  (`100-1000` 9.30 (6.54-16.56) → 6.19 (5.65-7.49)), so the task is now a loss with the ranges
  apart. Its Round 9 races merged as often as these (8 merges each), so this isn't the hold; Round
  9's spread came with 44-64% foreign load. Not further explained.
- **roll's `100-300-match-all-force-merge`** (11.30 → 8.39 ms) moved more than #180 explains (its
  A/B measured this task a tie). The same binary measured 11.15 ms in this round's discarded first
  set, so the move is run-to-run variation, not code.
- **roll's dense_vector RSS** is 234-278 MiB against Round 9's 184-231. Off the lane, Round 9's
  binary and this one end the same track at 333-359 and 313-362 MiB. About 179 MiB of that is
  mapped segment files (`RssFile`), and the anonymous part varies by about 50 MiB between runs of
  one binary. Not a code change.

The other moves match the A/Bs of #156 and #180: so_vector `concurrency` (force-merged, 8 clients)
17.07 → 3.78 ms, `random-10-percent` (force-merged, 8 clients) 13.40 → 4.36, `concurrency`
(unmerged, 8 clients) 15.66 → 2.91, and less CPU per race.

**Where roll still loses** (ranked; the first is the only one with the ranges apart):

1. dense_vector `knn-search-100-1000_multiple_segments`: 2.30x Elasticsearch (14.23 against 6.19
   ms; 2.08x at equal foreign load, ×/÷ 1.16; roll's unsaturated rounds 8.2-10.8 ms against
   5.65-7.49). roll's index has 3-4 segments per shard there, each searched with a 1,000-candidate
   beam.
2. Ties that the fit puts above 1, all on 8-client tasks: so_vector
   `random-10-percent-multi-client-force-merge` (median 0.67, fit 1.48 ×/÷ 1.37),
   `default-match-all-multi-client-force-merge` (0.52, fit 1.37 ×/÷ 1.57),
   `100-300-match-all-multi-client` (0.98, fit 1.23 ×/÷ 1.17) and
   `100-300-match-all-multi-client-force-merge` (0.67, fit 1.15 ×/÷ 1.33). The 8-client
   Elasticsearch races drew more foreign load (50-68%) than roll's (21-47%), and the fit's errors
   are wide, so these are undecided, not wins.
3. Ties with the median above 1: dense_vector `100-1000` (1.12, fit 1.08 ×/÷ 1.05), so_vector
   `10-50-css` (1.13, fit 1.05) and `10-50-java` (1.03, fit 0.91), `100-300-random-10-percent`
   (1.02, fit 0.71).

Round 9's three losses with the ranges apart on the force-merged index (`concurrency` 1.45x,
`concurrency-multi-client` 2.80x, `random-10-percent-multi-client` 2.32x) are gone: 0.55, 0.56 and
0.67 (tie). roll is faster with the ranges apart on 18 of the 36 search rows (17 ties) and indexes faster
on both tracks.

## knn on merged segments (2026-11-17)

Round 9's remaining vector losses were so_vector's 8-client tasks on the force-merged index
(`concurrency` 2.80x, `random-10-percent` 2.32x): with 8 clients on 2 cores, latency follows
server CPU per query. Profiles of one query (perf through `roll-perf-tools`, one segment per
shard, after #156's parser fix) found the CPU outside the graph:

- **`concurrency`** (434 matching docs, about 217 per shard; 14.7M instructions per query): 31%
  went to a filtered graph search that ran out of accepted nodes, and 31% to the exact search it
  then fell back to, which tested all 100k vectors of the segment through the filter (a call per
  vector) to score 217.
- **`random-10-percent`** (95% of the docs match; 5.2M): the graph search was 38%. Each request
  parsed its `knn` section five times (once for the request, twice per shard for names and
  `inner_hits` it didn't have), cloning a 768-number JSON array each time (18%), and
  `check_rulesets` looked for `ruleset_id` by comparing every 10-byte window of the body (3%).

Changes (`search-codec`, `search-index`, `search-es`):

- exact search over a filter scores only the filter's ordinals (same hits);
- a filter accepting at most `ef · ln(n)` vectors of a segment is searched exactly. That is the
  point where Lucene's own estimate of a filtered search's visits (`ln(n) · ef / selectivity`,
  `FilteredHnswGraphSearcher.bitSet`) reaches the whole graph. Hits change only to the exact
  ones;
- the shards no longer parse the `knn` sections again unless one has `_name` or `inner_hits`;
- `check_rulesets` searches with `memmem`.

Instructions per query (perf stat, 300 queries, native server; base `e76e90cd0` is origin/main
with #156; both builds with `-Cllvm-args=-x86-branches-within-32B-boundaries` so code placement
doesn't decide the comparison):

| track | task | base | change |
|---|---|---:|---:|
| so_vector, force-merged | `10-50-concurrency` | 14.74M | 2.88M |
| so_vector, force-merged | `10-50-random-10-percent` | 5.17M | 4.26M |
| so_vector, force-merged | `default-match-all` | 4.08M | 3.18M |
| so_vector, force-merged | `10-50-java` | 8.86M | 7.94M |
| so_vector, force-merged | `10-50-css` | 12.55M | 11.64M |
| so_vector, force-merged | `100-300-match-all` | 10.86M | 9.98M |
| dense_vector, force-merged | `10-100` | 2.53M | 2.40M |
| dense_vector, force-merged | `100-1000` | 16.64M | 16.51M |

Lane b (server `10,11,28,29`, client `12,13,30,31`, 4 GiB, Docker), two runs of 3 alternating
rounds, 300 queries after 100 of warm-up; `:8` is 8 clients. Each run also had the change's
binary with a switch restoring the old paths (same code placement), which measured like the
base. Server CPU ms per query and p50 ms, median (min-max):

| task | run | CPU, base | CPU, change | p50, base | p50, change |
|---|---|---:|---:|---:|---:|
| `10-50-concurrency:8` | 1 | 2.83 (2.77-3.15) | 1.05 (1.04-1.43) | 6.43 (6.40-6.94) | 2.75 (2.60-4.42) |
| `10-50-concurrency:8` | 2 | 3.51 (3.41-3.77) | 1.33 (1.16-1.37) | 8.70 (8.36-18.03) | 4.98 (3.63-5.42) |
| `10-50-concurrency` | 1 | 4.04 (3.70-4.13) | 1.72 (1.61-1.78) | 4.11 (3.93-4.23) | 2.06 (1.89-2.22) |
| `10-50-random-10-percent:8` | 1 | 1.41 (1.40-1.48) | 1.29 (1.28-1.36) | 3.61 (3.29-3.81) | 3.40 (2.83-4.33) |
| `10-50-random-10-percent:8` | 2 | 1.78 (1.65-1.87) | 1.67 (1.59-1.68) | 6.23 (3.98-8.31) | 5.21 (4.59-5.75) |
| `default-match-all:8` | 1 | 1.17 (1.14-1.18) | 0.99 (0.97-1.07) | 3.15 (3.02-3.46) | 3.31 (2.93-3.52) |
| `default-match-all:8` | 2 | 1.37 (1.33-1.39) | 1.20 (1.16-1.25) | 4.26 (3.78-4.31) | 4.00 (3.96-4.00) |
| `10-50-java` | 2 | 2.81 (2.75-2.98) | 2.72 (2.66-2.77) | 3.22 (3.07-3.37) | 3.15 (3.04-3.21) |
| `10-50-css` | 2 | 3.60 (3.46-3.78) | 3.54 (3.49-3.64) | 3.92 (3.88-4.16) | 4.04 (3.97-4.08) |
| `100-300-match-all` | 2 | 3.88 (3.83-3.98) | 3.79 (3.77-3.89) | 4.18 (4.17-4.33) | 4.28 (4.27-4.33) |
| dense_vector `10-100` | 2 | 1.54 (1.37-1.63) | 1.50 (1.35-1.53) | 1.87 (1.61-2.03) | 1.86 (1.58-1.89) |
| dense_vector `100-1000` | 2 | 6.70 (6.47-6.78) | 6.63 (6.21-6.74) | 7.43 (6.31-7.56) | 7.73 (5.98-7.75) |

Run 2 had a busier host. In run 1 dense_vector measured about 10% more CPU with the change's
binary, but the same binary with the old paths measured the same, and run 2 is a tie.
`concurrency:8`'s p50 (2.75-4.98 ms) is now below Elasticsearch's 6.09 ms from Round 9.

Hits are byte-identical to the base on every task of both tracks except `concurrency`, where 2
of 100 queries changed to the exact hits (recall 0.998 → 1.0). On the vectors lane's 1M x 384
corpus (7 segments, default options), recall is unchanged unfiltered (0.9515) and with the 10%
filter (0.9725, identical hits), and rises with the 1% filter (0.7975 → 0.813), whose segments
are now searched exactly.

**Measured, not adopted:** an AVX2 kernel for the one-bit estimate (`plane_dots`: `pshufb`
nibble counts, the four query planes weighted per byte, `psadbw`): identical estimates, 11-19%
fewer instructions on so_vector (`100-300-match-all` 10.0M → 8.1M), but on lane b it tied the
same binary with the scalar kernel (`random-10-percent:8` 1.63 against 1.61 ms CPU,
`100-300-match-all` 3.71 against 3.73).

**Where the rest goes:** dense_vector's force-merged `100-1000` spends about a quarter of its
16.5M instructions in zstd, decompressing stored-field chunks to read 100 hits' `_id`;
Elasticsearch's stored fields use LZ4.

## Round 9: the fixed tracks rerun (2026-11-16, `c2b47b251`)

Round 11 (above) reran noaa and nyc_taxis with Elasticsearch's merges flowing (4 of this round's 6
noaa Elasticsearch races ran with them held). For those two tracks, its numbers replace these.

PR #29 (`37bd17608`) fixed six of Round 8's losses, each measured by a script A/B (Round 8's
"Rally rerun pending" notes). This round reruns their four tracks under Rally. `search-dev` is
built in release (line tables) at `c2b47b251`, origin/main, which includes #29. The harness and
its parameters are Round 8's: the same `bench-search-rerun.sh`, the same track parameters and
subsets, lane b (server CPUs `10,11,28,29`, Rally on `12,13,30,31`, held under its lock), 4 GiB
each, three rounds with the order rotating every round. noaa ran six rounds, two sets of three
(see the load notes). Tables: Rally's p50 service time (ms), or the bulk task's median throughput,
median (min-max) over the rounds, and roll against the best of the other two (below 1: roll is
faster or indexes more; "tie" where the ranges overlap). Raw outputs: `~/.cache/rsearch/round9/`
on the machine that ran them.

**The six fixes under Rally** (Round 8 → Round 9, p50 ms unless noted):

| track | task | Round 8 roll | Round 9 roll | Round 9 Elasticsearch | Round 9 OpenSearch | roll / best, Round 8 → 9 | verdict |
|---|---|---:|---:|---:|---:|---:|---|
| noaa | `range_field_conjunction_big_range_big_term_query` | 49.40 (48.82-51.28) | 6.80 (6.32-11.92) | 10.15 (8.61-13.31) | 13.21 (12.04-15.04) | 5.12 → 0.67 (tie) | holds: roll faster than Elasticsearch in all six round pairs |
| noaa | `index` (docs/s) | 52,474 (50,723-54,088) | 63,974 (58,662-89,608) | 54,918 (35,218-82,107) | 36,892 (30,261-55,045) | 1.29 → 0.86 (tie) | holds: ahead in 5 of 6 round pairs; server CPU per race 441-479 s → 285-398 |
| nested | `randomized-nested-queries-with-inner-hits_default_big_size` | 49.25 (47.64-52.08) | 13.08 (11.24-20.63) | 25.16 (20.59-31.28) | 35.91 (30.80-36.16) | 2.25 → 0.52 (tie) | holds: faster in every round; the ranges touch only at roll's worst (20.63, at load 91) against Elasticsearch's best (20.59) |
| nested | `randomized-nested-queries-with-inner-hits_default` | 11.21 (11.02-12.98) | 7.58 (7.34-7.86) | 10.20 (8.85-12.73) | 14.48 (14.15-16.58) | 1.20 → 0.74 | holds |
| nyc_taxis | `distance_amount_agg` | 103.2 (97.59-139.9) | 58.99 (55.17-65.93) | 118.2 (94.52-269.2) | 141.3 (118.7-183.3) | 1.27 → 0.50 | holds; 0.73 even against Elasticsearch's Round 8 81.07 (its concurrent segments lost more to this round's load) |
| nyc_taxis | `date_histogram_agg` | 6.67 (5.60-7.03) | 2.41 (2.40-2.43) | 13.25 (6.94-14.96) | 6.15 (5.69-6.33) | 0.88 (tie) → 0.39 | holds: -64% |
| nyc_taxis | `autohisto_agg` | 9.04 (8.47-10.54) | 6.58 (6.36-8.34) | 41.09 (33.70-75.38) | 7.58 (6.80-8.52) | 1.19 (tie) → 0.87 (tie) | partly: -27%, ahead of OpenSearch in 2 of 3 rounds, still a tie |
| geonames | `desc_sort_population` | 5.59 (5.48-5.71) | 4.06 (3.27-5.62) | 6.30 (5.52-8.18) | 6.65 (6.16-7.52) | 1.07 (tie) → 0.64 (tie) | holds: faster than Elasticsearch in every round |
| geonames | `asc_sort_population` | 4.25 (3.46-4.29) | 3.28 (2.91-4.60) | 3.94 (3.74-4.71) | 4.68 (3.93-4.68) | 1.11 (tie) → 0.83 (tie) | holds in 2 of 3 rounds (round 0: 4.60 against 3.74) |
| geonames | `asc_sort_with_after_population` | 4.21 (3.74-4.86) | 4.72 (3.88-4.87) | 5.46 (5.15-5.81) | 4.87 (4.26-5.15) | 0.91 (tie) → 0.97 (tie) | a tie, as before |
| nested | `randomized-sorted-term-queries` (not fixed) | 13.85 (12.91-14.42) | 12.57 (11.94-14.67) | 16.12 (14.54-18.34) | 10.21 (8.50-11.74) | 1.62 → 1.23 | still loses to OpenSearch, ranges apart |

How the numbers were checked:

- **The work happened.** After every race the harness logged the index's document count: every
  engine indexed every document in every round (noaa 5,000,000; nested 5,608,974 Lucene documents
  for 2M parents; nyc_taxis 2,000,000; geonames 1,160,000). Rally's error rate was 0 for every task
  of every race on all three engines.
- **The load was heavier than Round 8's.** The host's 1-minute load ran 18-121 during the run
  (median 47; Round 8 17-53), from other sessions' unpinned builds and tests, which also landed on
  the lane's CPUs. A sampler of the lane's server CPUs every 5 s, minus each race's own container
  CPU, gives the share other processes took during the race ("foreign"), in %:

  | track | roll | Elasticsearch | OpenSearch |
  |---|---:|---:|---:|
  | noaa (6 rounds) | 12-58 | 16-54 | 15-54 |
  | nested | 28-39 | 29-38 | 42-51 |
  | nyc_taxis | 53-69 | 50-75 | 44-67 |
  | geonames | 39-41 | 41-45 | 26-40 |

  In noaa's first set roll's rounds 0 and 2 drew 54% and 49% foreign load and the others 12-28%,
  so noaa ran a second set of three. Across the six rounds every engine had rounds above and
  below 50%. A difference whose ranges overlap is a tie.
- **roll's range-field queries are slower than in Round 8's Rally run, and the code is not why.**
  roll's noaa range-field p50s rose from Round 8's 4.4-9.3 ms to 6.8-11.6 here, more than
  Elasticsearch's (7.0-9.6 → 8.5-11.0). A direct A/B of Round 8's binary (`83fac5982`) against
  this one, each loading the 5M documents with its own parser, 5 alternating rounds of 30
  requests on lane b (one client; 44-48 segments, because the loader's `_forcemerge` call was
  refused for an unknown parameter on both), found this binary faster on all eight queries with
  the same hit totals: `range_field_big_range` p50 7.27 → 4.69 ms (server CPU 14.6 → 8.2 ms per
  request), `range_field_disjunction_big_range_small_term_query` 8.94 → 5.84,
  `range_field_conjunction_big_range_big_term_query` 86.4 → 5.5. Under Rally's 8 clients, roll's
  two rounds with the least foreign load (12% and 27%) have them at 5.6-8.5 ms.
- **Server CPU.** roll's server CPU per race is lower than both others' on every track (below).
  geonames costs every engine 3-5% more CPU than in Round 8 (roll +4%, Elasticsearch +5%,
  OpenSearch +3%): the host's contention, not a change.

**Server CPU per race** (the container's CPU over the whole race), median (min-max), seconds, Round 8
→ Round 9; and **RSS at the end of a race**, MiB:

| track | roll CPU | Elasticsearch CPU | OpenSearch CPU | roll RSS | Elasticsearch RSS | OpenSearch RSS |
|---|---:|---:|---:|---:|---:|---:|
| noaa (6 rounds) | 478 (441-479) → **367** (285-398) | 369 (355-386) → 397 (343-468) | 481 (434-538) → 505 (410-613) | **549-816** | 2,535-2,747 | 2,271-2,678 |
| nested | 621 (615-633) → **497** (472-522) | 713 (581-762) → 620 (587-702) | 719 (707-845) → 724 (723-815) | **459-609** | 2,351-2,587 | 2,117-2,356 |
| nyc_taxis | 167 (164-173) → **164** (163-184) | 192 (189-256) → 193 (185-217) | 224 (222-253) → 228 (207-245) | **263-384** | 2,443-2,511 | 2,447-2,504 |
| geonames | 769 (746-802) → **799** (795-830) | 1,223 (1,131-1,252) → 1,287 (1,279-1,312) | 1,274 (1,230-1,356) → 1,313 (1,277-1,346) | **235-263** | 2,357-2,494 | 2,408-2,570 |

noaa's roll RSS at the end of a race is 549-816 MiB against Round 8's 537-635.

**Where roll loses** after Round 9 (roll / best of the other two above 1, ranked by how much; "tie"
where the ranges overlap). Tracks this round didn't rerun keep Round 8's numbers:

1. dense_vector `knn-search-100-1000_multiple_segments`: 2.09x Elasticsearch (Round 8, not rerun).
2. so_vector: 25 of its 32 `knn` tasks 1.03-1.92x Elasticsearch (Round 8, not rerun; segments
   are searched concurrently since `66d16fce6`).
3. nested `randomized-sorted-term-queries`: 1.23x OpenSearch (12.57 against 10.21, ranges apart;
   Elasticsearch 16.12). Round 8: 1.62x. Not one of #29's fixes.
4. nested `nested-date-histo`: 1.17x Elasticsearch (305 against 260, tie; Round 8 1.17x
   OpenSearch, tie).
5. nested `index-append` p50: 1.16x Elasticsearch (tie), with roll's docs/s ahead (0.92, tie).
6. http_logs `sort-size-desc-after-force-merge-1-seg`: 1.12x OpenSearch (Round 8, tie, not rerun).
7. noaa `range_field_disjunction_big_range_small_term_query`: 1.06x Elasticsearch (11.59 against
   10.96, tie; Round 8 roll led at 0.58; Round 11: 0.93, tie). roll was slower in its rounds under 49-58% foreign load
   and faster in the others. The A/B above has this binary at 5.84 ms against Round 8's 8.94.
   `range_field_conjunction_big_range_small_term_query` is 0.99 (tie).
8. nyc_taxis `range`: 1.05x OpenSearch (6.26 against 5.93, tie; Round 8 roll led at 0.72),
   in nyc_taxis' 53-69% foreign load. Round 11: 0.88, roll faster with the ranges apart.
9. http_logs `scroll` 1.03x OpenSearch, and the bulk p50s on pmc and so (Round 8, ties, not rerun).

Everything else on these four tracks roll leads. Every geonames task is ahead in median (seven of
them ties), and indexing leads Elasticsearch on all four tracks in median docs/s (geonames 1.53x;
noaa, nested and nyc_taxis are ties). Round 11 has Elasticsearch ahead on nyc_taxis' median docs/s
(1.03, a tie) and roll's bulk p50 slower in all three rounds (1.04, a tie).

`noaa` (`RALLY_DOCS=5000000`, 1 shard; six rounds):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index | docs/s | 63974 (58662-89608) | 54918 (35218-82107) | 36892 (30261-55045) | 0.86 (tie) |
| index | p50 ms | 555.4 (423.5-672.4) | 554.9 (416.2-697.8) | 887.4 (632.0-987.5) | 1.00 (tie) |
| range_field_big_range | p50 ms | 8.07 (5.79-10.95) | 9.83 (8.60-15.46) | 12.93 (10.80-15.43) | 0.82 (tie) |
| range_field_small_range | p50 ms | 7.80 (5.90-10.01) | 9.73 (7.96-11.70) | 9.56 (8.47-10.55) | 0.82 (tie) |
| range_field_conjunction_big_range_small_term_query | p50 ms | 8.44 (5.58-11.63) | 8.52 (7.22-11.27) | 8.95 (8.32-9.73) | 0.99 (tie) |
| range_field_conjunction_small_range_small_term_query | p50 ms | 7.72 (5.68-13.57) | 9.62 (8.31-11.99) | 11.24 (10.81-12.19) | 0.80 (tie) |
| range_field_conjunction_small_range_big_term_query | p50 ms | 7.89 (6.27-13.18) | 10.75 (8.26-14.43) | 11.45 (10.49-11.74) | 0.73 (tie) |
| range_field_conjunction_big_range_big_term_query | p50 ms | 6.80 (6.32-11.92) | 10.15 (8.61-13.31) | 13.21 (12.04-15.04) | 0.67 (tie) |
| range_field_disjunction_small_range_small_term_query | p50 ms | 8.57 (5.97-13.44) | 10.97 (8.61-13.11) | 10.49 (9.38-11.71) | 0.82 (tie) |
| range_field_disjunction_big_range_small_term_query | p50 ms | 11.59 (6.14-16.05) | 10.96 (8.97-13.86) | 13.42 (11.86-14.40) | 1.06 (tie) |

`nested` (`RALLY_DOCS=2000000`):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index-append | docs/s | 42512 (36230-47008) | 39234 (34296-45214) | 25326 (19740-27987) | 0.92 (tie) |
| index-append | p50 ms | 428.5 (372.7-503.6) | 370.5 (338.1-391.5) | 689.0 (558.9-701.7) | 1.16 (tie) |
| randomized-nested-queries | p50 ms | 7.14 (6.97-8.29) | 8.55 (7.16-10.21) | 14.82 (14.22-16.67) | 0.84 (tie) |
| randomized-term-queries | p50 ms | 2.18 (1.71-2.31) | 2.83 (2.73-3.65) | 3.92 (3.92-4.39) | 0.77 |
| randomized-sorted-term-queries | p50 ms | 12.57 (11.94-14.67) | 16.12 (14.54-18.34) | 10.21 (8.50-11.74) | 1.23 |
| match-all | p50 ms | 1.82 (1.59-2.07) | 3.22 (3.19-3.36) | 2.95 (2.47-3.04) | 0.62 |
| nested-date-histo | p50 ms | 305.1 (247.2-307.2) | 259.9 (251.0-271.2) | 295.1 (280.8-365.4) | 1.17 (tie) |
| randomized-nested-queries-with-inner-hits_default | p50 ms | 7.58 (7.34-7.86) | 10.20 (8.85-12.73) | 14.48 (14.15-16.58) | 0.74 |
| randomized-nested-queries-with-inner-hits_default_big_size | p50 ms | 13.08 (11.24-20.63) | 25.16 (20.59-31.28) | 35.91 (30.80-36.16) | 0.52 (tie) |

`nyc_taxis` (`RALLY_DOCS=2000000`: the first 2M trips, one shard):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index | docs/s | 51508 (48524-61698) | 48392 (38695-61992) | 38285 (29354-49307) | 0.94 (tie) |
| index | p50 ms | 1329 (1141-1335) | 1460 (1157-1669) | 2086 (1704-2351) | 0.91 (tie) |
| default_no_target | p50 ms | 1.40 (1.36-1.45) | 6.36 (5.85-6.65) | 4.81 (4.18-4.92) | 0.29 |
| default_1k | p50 ms | 10.79 (9.25-12.50) | 15.42 (13.92-16.05) | 16.86 (15.61-17.19) | 0.70 |
| range | p50 ms | 6.26 (5.70-7.31) | 7.93 (7.53-8.74) | 5.93 (4.92-6.27) | 1.05 (tie) |
| distance_amount_agg | p50 ms | 58.99 (55.17-65.93) | 118.2 (94.52-269.2) | 141.3 (118.7-183.3) | 0.50 |
| autohisto_agg | p50 ms | 6.58 (6.36-8.34) | 41.09 (33.70-75.38) | 7.58 (6.80-8.52) | 0.87 (tie) |
| date_histogram_agg | p50 ms | 2.41 (2.40-2.43) | 13.25 (6.94-14.96) | 6.15 (5.69-6.33) | 0.39 |

`geonames` (`ingest_percentage:10`: 1,160,000 documents, 5 shards):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index-append | docs/s | 57480 (49978-69228) | 37613 (34383-39952) | 37045 (33281-40546) | 0.65 |
| index-append | p50 ms | 800.2 (742.4-943.8) | 878.1 (778.9-928.0) | 1071 (907.1-1090) | 0.91 (tie) |
| index-stats | p50 ms | 1.69 (1.59-1.72) | 2.35 (2.28-2.41) | 2.55 (2.42-2.71) | 0.72 |
| node-stats | p50 ms | 1.72 (1.68-1.72) | 5.70 (5.42-6.12) | 4.02 (3.92-4.30) | 0.43 |
| default | p50 ms | 1.83 (1.59-2.02) | 3.34 (3.19-3.38) | 2.92 (2.76-2.94) | 0.63 |
| term | p50 ms | 1.09 (0.63-1.11) | 2.26 (2.23-2.63) | 1.96 (1.79-2.09) | 0.56 |
| phrase | p50 ms | 1.07 (0.83-1.50) | 2.13 (2.01-2.77) | 2.19 (2.11-2.29) | 0.50 |
| country_agg_uncached | p50 ms | 22.78 (16.75-24.43) | 28.57 (27.76-40.12) | 47.20 (45.02-54.15) | 0.80 |
| country_agg_cached | p50 ms | 1.24 (1.22-1.68) | 2.88 (2.84-3.75) | 2.75 (2.40-2.76) | 0.45 |
| scroll | p50 ms | 470.8 (450.3-486.5) | 536.9 (504.8-554.0) | 528.9 (488.3-532.7) | 0.89 |
| expression | p50 ms | 50.04 (49.92-57.24) | 93.78 (84.32-124.0) | 87.66 (82.32-92.09) | 0.57 |
| painless_static | p50 ms | 48.10 (47.21-49.24) | 115.6 (102.1-117.9) | 97.82 (93.83-109.3) | 0.49 |
| painless_dynamic | p50 ms | 49.31 (48.69-53.39) | 99.70 (84.37-103.9) | 106.9 (98.26-112.6) | 0.49 |
| decay_geo_gauss_function_score | p50 ms | 45.84 (43.78-52.54) | 91.67 (75.86-105.8) | 79.24 (78.22-82.49) | 0.58 |
| decay_geo_gauss_script_score | p50 ms | 67.16 (62.98-82.30) | 81.01 (79.78-105.6) | 94.09 (90.70-100.3) | 0.83 (tie) |
| field_value_function_score | p50 ms | 11.04 (9.61-12.86) | 34.38 (33.15-46.29) | 37.46 (34.97-41.43) | 0.32 |
| field_value_script_score | p50 ms | 29.94 (29.36-36.10) | 49.54 (44.87-93.88) | 58.16 (51.01-64.85) | 0.60 |
| large_terms | p50 ms | 118.6 (109.5-120.6) | 201.0 (195.1-289.2) | 191.0 (175.3-216.8) | 0.62 |
| large_filtered_terms | p50 ms | 141.6 (134.5-154.8) | 185.3 (167.1-232.9) | 178.2 (169.1-187.3) | 0.80 |
| large_prohibited_terms | p50 ms | 129.8 (108.6-151.7) | 161.7 (154.1-225.6) | 180.5 (164.3-201.1) | 0.80 |
| desc_sort_population | p50 ms | 4.06 (3.27-5.62) | 6.30 (5.52-8.18) | 6.65 (6.16-7.52) | 0.64 (tie) |
| desc_sort_population_can_match_shortcut | p50 ms | 3.57 (2.90-3.80) | 6.83 (6.31-7.14) | 8.55 (8.05-9.82) | 0.52 |
| desc_sort_population_no_can_match_shortcut | p50 ms | 3.71 (3.06-3.77) | 6.09 (5.66-6.64) | 8.66 (7.14-9.60) | 0.61 |
| asc_sort_population | p50 ms | 3.28 (2.91-4.60) | 3.94 (3.74-4.71) | 4.68 (3.93-4.68) | 0.83 (tie) |
| asc_sort_with_after_population | p50 ms | 4.72 (3.88-4.87) | 5.46 (5.15-5.81) | 4.87 (4.26-5.15) | 0.97 (tie) |
| desc_sort_geonameid | p50 ms | 4.95 (4.28-5.30) | 7.21 (5.52-8.00) | 9.35 (7.35-9.56) | 0.69 |
| desc_sort_with_after_geonameid | p50 ms | 2.29 (2.21-3.17) | 7.64 (6.92-10.11) | 7.51 (6.37-8.99) | 0.30 |
| asc_sort_geonameid | p50 ms | 3.92 (3.51-5.33) | 4.98 (4.75-5.57) | 5.42 (5.38-7.94) | 0.79 (tie) |
| asc_sort_with_after_geonameid | p50 ms | 2.05 (1.72-2.58) | 5.76 (5.73-6.07) | 5.21 (4.44-5.76) | 0.39 |
| sort_country_code_can_match_shortcut | p50 ms | 5.50 (5.44-7.67) | 6.84 (6.23-8.04) | 9.11 (6.97-9.58) | 0.80 (tie) |
| sort_country_code_no_can_match_shortcut | p50 ms | 5.44 (4.89-5.62) | 8.76 (5.84-10.68) | 8.80 (6.82-9.26) | 0.62 |

## Round 9: vectors (2026-11-16, `807396e0b`)

Round 9 (PR #119) reran the non-vector tracks. This round reruns the two vector tracks Round 8
lost most on, `so_vector` and `dense_vector`, at origin/main `807396e0b`. Since Round 8
(`83fac5982`) that adds `66d16fce6` (a knn query's segments searched concurrently, one thread
per physical core) and `8b2276c07` (prefetching during int8 graph construction). `search-dev` is
built in release (line tables). The harness, subsets and parameters are Round 8's:
`bench-search-rerun.sh` with `RALLY_DOCS=200000` (so_vector) and `1000000` (dense_vector, which
indexes 20% of it, then 5% more during the update phase) on the float corpora, lane b (server
`10,11,28,29`, Rally `12,13,30,31`, under the lane's lock), 4 GiB each, three rounds alternating
roll and Elasticsearch 9.5.5 with the order rotating. OpenSearch is left out, as in Round 8:
the tracks use Elasticsearch's `dense_vector` API (this round also didn't start an idle
OpenSearch container on the lane, `BENCH_OS=0`). The tracks' `knn-recall-*` and `script-score-*`
tasks fail on both engines with the tracks' parameters (as in Rounds 6 and 8) and are left out;
every other task ran with a 0% error rate on both engines in every race. Raw outputs:
`~/.cache/rsearch/vectors-r9/` on the machine that ran them.

Two races were rerun. so_vector's first roll race stopped at start-up (a Rally worker process
exited before any request), and Elasticsearch's third race stopped halfway when the session
running it restarted. Each was run again alone, so every engine has three complete races.

`dense_vector`. roll's load again ended inside the track's 40 s bulk warm-up, so Rally kept no
throughput sample; the first row is the whole load's rate from Rally's log for both:

| task | metric | roll | Elasticsearch | roll / Elasticsearch |
|---|---|---:|---:|---:|
| index-append | docs/s, whole load (200,000 / task time) | 12.1k (10.4k-13.3k) | 3.9k (3.4k-4.9k) | 0.32 |
| knn-search-10-100_multiple_segments | p50 ms | 4.76 (4.00-5.75) | 6.93 (4.34-12.72) | 0.69 (tie) |
| knn-search-100-1000_multiple_segments | p50 ms | 14.00 (12.97-15.50) | 9.30 (6.54-16.56) | 1.51 (tie) |
| knn-search-10-100 | p50 ms | 2.92 (2.59-2.97) | 3.55 (3.53-3.96) | 0.82 |
| knn-search-100-1000 | p50 ms | 7.13 (6.88-7.37) | 6.11 (5.94-6.22) | 1.17 |

`so_vector`:

| task | metric | roll | Elasticsearch | roll / Elasticsearch |
|---|---|---:|---:|---:|
| index-append | docs/s | 1680 (1587-1890) | 914.4 (832.4-1397) | 0.54 |
| index-append | p50 ms | 239.7 (206.5-241.6) | 532.3 (395.9-600.3) | 0.45 |
| knn-search-default-match-all | p50 ms | 5.32 (4.85-5.66) | 14.39 (6.30-19.55) | 0.37 |
| knn-search-default-match-all-multi-client | p50 ms | 7.69 (7.65-9.83) | 27.45 (9.51-31.00) | 0.28 (tie) |
| knn-search-10-50-match-all | p50 ms | 6.59 (6.57-7.39) | 9.39 (6.48-10.85) | 0.70 (tie) |
| knn-search-100-300-match-all | p50 ms | 16.10 (14.78-19.86) | 19.70 (15.36-24.87) | 0.82 (tie) |
| knn-search-100-300-match-all-multi-client | p50 ms | 45.51 (32.90-51.41) | 54.40 (31.34-56.69) | 0.84 (tie) |
| knn-search-10-50-acceptedAnswerId | p50 ms | 9.05 (9.00-9.60) | 11.10 (6.46-13.08) | 0.81 (tie) |
| knn-search-10-50-java | p50 ms | 9.76 (8.72-10.49) | 11.12 (8.56-11.50) | 0.88 (tie) |
| knn-search-10-50-css | p50 ms | 9.57 (7.93-9.87) | 8.43 (5.35-9.74) | 1.13 (tie) |
| knn-search-10-50-concurrency | p50 ms | 7.06 (6.10-8.20) | 8.73 (5.40-9.44) | 0.81 (tie) |
| knn-search-10-50-concurrency-multi-client | p50 ms | 15.66 (9.62-20.97) | 14.20 (7.23-21.30) | 1.10 (tie) |
| knn-search-10-50-random-10-percent | p50 ms | 6.73 (6.64-9.26) | 9.15 (6.18-13.45) | 0.74 (tie) |
| knn-search-10-50-random-10-percent-multi-client | p50 ms | 17.60 (13.20-19.32) | 22.90 (14.51-30.60) | 0.77 (tie) |
| knn-search-default-random-20-percent | p50 ms | 5.17 (5.11-7.45) | 7.74 (5.98-8.88) | 0.67 (tie) |
| knn-search-10-50-random-20-percent | p50 ms | 7.44 (6.74-8.92) | 8.15 (6.54-8.89) | 0.91 (tie) |
| knn-search-100-300-random-10-percent | p50 ms | 17.34 (16.00-18.72) | 16.95 (15.23-17.90) | 1.02 (tie) |
| knn-search-100-300-random-20-percent | p50 ms | 18.80 (14.92-19.53) | 14.54 (14.41-17.20) | 1.29 (tie) |
| knn-search-default-match-all-force-merge | p50 ms | 3.68 (3.21-3.99) | 4.76 (4.59-7.99) | 0.77 |
| knn-search-default-match-all-multi-client-force-merge | p50 ms | 8.02 (5.68-9.33) | 4.78 (4.02-13.23) | 1.68 (tie) |
| knn-search-10-50-match-all-force-merge | p50 ms | 5.38 (4.56-6.08) | 4.81 (4.58-5.65) | 1.12 (tie) |
| knn-search-100-300-match-all-force-merge | p50 ms | 11.30 (10.55-11.33) | 12.17 (11.52-14.04) | 0.93 |
| knn-search-100-300-match-all-multi-client-force-merge | p50 ms | 22.02 (22.02-22.64) | 19.79 (19.52-31.51) | 1.11 (tie) |
| knn-search-10-50-acceptedAnswerId-force-merge | p50 ms | 5.75 (5.03-5.95) | 5.08 (4.50-6.21) | 1.13 (tie) |
| knn-search-10-50-java-force-merge | p50 ms | 5.84 (5.65-7.37) | 5.65 (5.24-6.73) | 1.03 (tie) |
| knn-search-10-50-css-force-merge | p50 ms | 6.71 (6.51-9.21) | 5.58 (4.97-6.88) | 1.20 (tie) |
| knn-search-10-50-concurrency-force-merge | p50 ms | 7.60 (6.86-7.83) | 5.23 (4.89-5.96) | 1.45 |
| knn-search-10-50-concurrency-multi-client-force-merge | p50 ms | 17.07 (11.73-18.62) | 6.09 (6.09-9.69) | 2.80 |
| knn-search-10-50-random-10-percent-force-merge | p50 ms | 5.17 (5.02-7.14) | 4.66 (4.32-4.75) | 1.11 |
| knn-search-10-50-random-10-percent-multi-client-force-merge | p50 ms | 13.40 (11.55-15.13) | 5.79 (4.81-8.47) | 2.32 |
| knn-search-default-random-20-percent-force-merge | p50 ms | 4.31 (4.09-5.29) | 4.63 (4.12-4.75) | 0.93 (tie) |
| knn-search-10-50-random-20-percent-force-merge | p50 ms | 6.11 (4.88-6.17) | 4.90 (3.82-5.53) | 1.25 (tie) |
| knn-search-100-300-random-10-percent-force-merge | p50 ms | 12.03 (12.03-12.04) | 11.10 (10.19-12.97) | 1.08 (tie) |
| knn-search-100-300-random-20-percent-force-merge | p50 ms | 9.86 (9.83-12.38) | 11.97 (9.91-14.36) | 0.82 (tie) |

**Server CPU per race** (container CPU over the whole race, seconds, median (min-max)): so_vector
roll 583 (537-594) against Elasticsearch 741 (514-793); dense_vector roll 287 (283-289) against
396 (347-536). RSS at the end of a race: so_vector roll 808-827 MiB against 2,741-3,274;
dense_vector roll 184-231 against 1,748-2,520.

**Load.** The host's 1-minute load was 19-83 (other sessions' unpinned builds and tests, which
also run on the lane's CPUs). The lane's server CPUs sampled every 5 s, minus the race's own
container CPU, give the share other processes took during each race ("foreign"), in %:

| track | roll | Elasticsearch |
|---|---:|---:|
| so_vector | 31-54 | 33-70 |
| dense_vector | 66-78 | 44-64 |

dense_vector's roll races drew more foreign load than Elasticsearch's; its two `_multiple_segments`
rows are ties whose ranges are wide on both sides (Elasticsearch 6.5-16.6 ms).

**Ranked losses** (roll / Elasticsearch, ranges apart unless marked):

1. so_vector `knn-search-10-50-concurrency-multi-client-force-merge`: 2.80x (17.07 against 6.09
   ms).
2. so_vector `knn-search-10-50-random-10-percent-multi-client-force-merge`: 2.32x (13.40 against
   5.79).
3. so_vector `knn-search-10-50-concurrency-force-merge`: 1.45x (7.60 against 5.23).
4. dense_vector `knn-search-100-1000` (force-merged): 1.17x (7.13 against 6.11).
5. so_vector `knn-search-10-50-random-10-percent-force-merge`: 1.11x (5.17 against 4.66).
6. Ties (ranges overlap): so_vector `default-match-all-multi-client-force-merge` 1.68x,
   dense_vector `knn-search-100-1000_multiple_segments` 1.51x (Round 8: 2.09x, apart),
   so_vector `100-300-random-20-percent` 1.29x, `random-20-percent-force-merge` 1.25x,
   `css-force-merge` 1.20x, `css` 1.13x (Round 8: 1.92x, apart), seven more at 1.02-1.13x.

Round 8's so_vector `concurrency` (1.56x) and `random-10-percent` (1.42x) now lead (0.81x and
0.74x, ties), and roll leads so_vector's unfiltered default tasks (0.37x, 0.28x) and
`default-match-all-force-merge` (0.77x, apart). The losses left are mostly 8-client tasks on the
force-merged index: with 8 clients on 2 cores the server is saturated, so latency follows CPU per
query.

### Where the CPU per query went (2026-11-17)

Per-query work on Rally's own queries outside Rally: `vab.py` (in the raw outputs) loads each
track as Rally does (same mappings, bulk sizes and clients, ids = row numbers), sends the track's
`knn` bodies, and computes recall against exact top-k from numpy (a hit counts when its exact
score reaches the k-th exact score). Instructions per query come from `perf stat` on a native
server (exact to 0.1% even off-lane); timings from 3 alternating rounds on lane b in Docker
(4 GiB, 300 requests per task after 100 of warm-up; `:8` = 8 clients), against the base build
at the same commit.

**Request parsing rescanned the body** (fixed, #156). Every field `XParser::object` read
computed two source locations eagerly, each by scanning the raw body from its start; a body held
as a parsed value was first written out as JSON (768 floats formatted with `grisu`). A knn
section is parsed five times per two-shard request (the top level, and twice per shard), and its
`query_vector` is most of the body, so so_vector spent 8-15M instructions per query (36% of `css`,
half of `default-match-all`) locating fields no message used. The locations are now computed only
for the errors and deprecation warnings that print them; responses and messages are unchanged
(YAML suites: 0 regressions). Instructions per query, base → fix: so_vector `default-match-all`
16.5M → 8.3M, `10-50-match-all` 25.1M → 13.6M, `10-50-css` 40.9M → 26.2M, `100-300-match-all`
50.8M → 39.4M; dense_vector `10-100` 7.7M → 6.2M. Hits identical on every task of both tracks.
Lane b (`100-300-match-all` and dense_vector `100-1000` are ties: their per-query cost is the
graph search):

| track | task | p50 ms, base | p50 ms, fix | server CPU ms per query, base | fix |
|---|---|---:|---:|---:|---:|
| so_vector | `default-match-all` | 5.27 (5.19-5.30) | 3.42 (2.85-3.61) | 6.67 (6.66-7.00) | 3.60 (3.40-4.29) |
| so_vector | `10-50-match-all` | 6.32 (4.79-6.92) | 3.12 (2.72-4.74) | 8.46 (6.78-9.86) | 4.59 (3.67-5.92) |
| so_vector | `100-300-match-all` | 6.47 (5.98-7.58) | 6.47 (6.29-7.06) | 10.83 (10.79-12.84) | 10.71 (10.19-11.53) |
| so_vector | `10-50-acceptedAnswerId` | 8.04 (7.35-8.27) | 5.46 (5.17-5.75) | 11.48 (10.21-12.03) | 7.23 (6.79-7.85) |
| so_vector | `10-50-java` | 7.28 (6.97-7.44) | 5.09 (4.39-7.14) | 10.05 (9.70-11.33) | 8.51 (7.01-10.54) |
| so_vector | `10-50-css` | 6.89 (5.46-8.32) | 5.27 (4.50-5.77) | 10.56 (9.48-12.59) | 7.88 (7.08-8.39) |
| so_vector | `10-50-concurrency` | 5.58 (5.51-6.67) | 4.24 (4.04-4.29) | 8.17 (7.55-8.99) | 5.03 (4.99-5.44) |
| so_vector | `10-50-random-10-percent` | 6.97 (6.36-7.29) | 4.56 (2.92-4.67) | 9.61 (8.67-9.62) | 5.80 (4.78-5.92) |
| so_vector | `100-300-random-10-percent` | 8.75 (7.68-9.54) | 7.63 (7.63-7.96) | 14.79 (13.70-15.63) | 12.90 (12.22-13.48) |
| so_vector | `10-50-concurrency:8` | 11.97 (10.96-13.56) | 6.66 (6.08-6.93) | 5.77 (5.27-6.26) | 3.00 (2.99-3.22) |
| so_vector, force-merged | `10-50-match-all` | 4.82 (4.29-5.05) | 2.49 (2.48-2.50) | 4.63 (4.63-4.71) | 2.12 (2.11-2.16) |
| so_vector, force-merged | `10-50-css` | 6.97 (5.02-7.29) | 4.34 (4.33-4.38) | 6.71 (6.09-6.94) | 3.91 (3.88-3.93) |
| so_vector, force-merged | `10-50-concurrency` | 7.41 (6.16-7.68) | 4.73 (4.71-4.89) | 7.40 (7.17-7.86) | 4.30 (4.26-4.33) |
| so_vector, force-merged | `10-50-random-20-percent` | 4.67 (4.17-5.66) | 2.54 (2.54-2.57) | 5.09 (5.08-5.31) | 2.18 (2.16-2.22) |
| so_vector, force-merged | `100-300-random-10-percent` | 7.53 (6.16-8.10) | 4.88 (4.86-5.04) | 7.17 (6.94-7.41) | 4.42 (4.36-4.44) |
| so_vector, force-merged | `default-match-all:8` | 9.94 (6.09-11.23) | 5.67 (4.84-6.07) | 3.28 (2.93-3.38) | 1.49 (1.49-1.50) |
| so_vector, force-merged | `10-50-concurrency:8` | 20.10 (15.59-25.99) | 14.26 (13.68-14.45) | 7.16 (6.67-7.21) | 4.04 (4.01-4.09) |
| so_vector, force-merged | `10-50-random-10-percent:8` | 15.77 (10.30-19.80) | 7.62 (6.12-8.39) | 5.00 (4.65-5.09) | 1.94 (1.92-1.95) |
| dense_vector | `10-100` | 3.00 (2.97-3.15) | 2.01 (1.77-2.74) | 4.31 (4.10-4.46) | 2.75 (2.42-3.82) |
| dense_vector | `100-1000` | 8.24 (7.88-8.52) | 8.30 (7.42-8.68) | 15.30 (14.51-15.42) | 15.13 (13.86-15.72) |

**Not adopted:**

- **Lucene's per-segment beam** (`AbstractKnnVectorQuery`'s optimistic collection in Lucene
  10.5.1, which Elasticsearch 9.5.5 ships: each segment searches `num_candidates × its share of
  the shard + 16 standard deviations`, and a segment whose whole beam made the global top k is
  searched again). Ported with the beam capped at `num_candidates`: dense_vector
  `100-1000` on 4 segments per shard 44.0M → 26.0M instructions per query (-41%), so_vector
  `100-300-match-all` -22%, hits identical on both tracks' unfiltered tasks, 3 of 2,000 hits
  changed on two filtered ones. But on the vectors lane's 1M x 384 corpus (13 segments, k 10,
  `num_candidates` 100, `bbq_hnsw`) recall dropped: knn 0.9935 → 0.9895, 10% filter 0.9975 →
  0.994, 1% filter 0.856 → 0.833. Small segments get beams of 20-40, too narrow for one-bit
  estimates rescored after the search. A margin of 64 standard deviations keeps that recall, but
  then every segment of these layouts gets the whole `num_candidates`, which saves nothing.
- **An exact search over a filter's ordinals, exact search for filters no larger than the beam,
  and no sort of the unrescored beam** (Lucene searches exactly when the filter's cost is at most
  its k, which Elasticsearch sets to `num_candidates`; roll used `k`). Hits identical everywhere
  (both tracks and the 1M corpus), instructions down: so_vector `concurrency` -21%, dense_vector
  `100-1000` -8.6%. On lane b it measured no faster: flat on the unmerged index and +8-15% server
  CPU on force-merged unfiltered tasks whose code it doesn't change. Front-end counters show
  why: the same instructions (16.31M against 16.33M per query) took 8-12% more cycles, with
  10-17% more uops from the legacy decoder (the Cascade Lake jump-alignment erratum, "The bands'
  cost" below). The change waits for a build where code placement is controlled.

**Next for vectors:** rerun these two tracks once the parser fix is on main; the 8-client
force-merged losses should shrink with it (lane b: 2.6x less CPU per query on
`random-10-percent:8`). Then filtered search on the force-merged index (`concurrency` 1.45x, one
segment per shard, so one thread per shard), with the knn exact-path change above once code
placement can be controlled.

## Round 8: every Rally track again (2026-11-14, `83fac5982`)

The branch head `83fac5982` (sort by bands, `auto_date_histogram` counted from the points tree,
filtered k-NN as a bitset, `_source` stored without vectors, the direct document parser for
objects, arrays and scaled floats), `search-dev` built in release (line tables) in a clean
detached worktree. The harness and its parameters are Round 7's: `scripts/bench-search.sh rally
<track> 3`, all three targets in Docker on the same CPUs (`10,11,28,29`: 2 cores / 4 hardware
threads, lane b, held under its lock) and 4 GiB each, Elasticsearch 9.5.5 and OpenSearch 3.9 with
2 GiB heaps, roll on a fresh data directory every race, Rally 2.13.0 on `12,13,30,31`. Three
rounds per track, the order rotating every round (roll, Elasticsearch, OpenSearch; then
Elasticsearch first; then OpenSearch first). Tables: Rally's p50 service time (ms), or the bulk
task's median throughput, median (min-max) over the three rounds, and roll against the best of
the other two (below 1: roll is faster or indexes more). Raw outputs:
`~/.cache/rsearch/rally-rerun/` on the machine that ran them.

**Summary** (this round's Rally medians; footprint from Round 7's `bench-search.sh footprint`;
p50 service time in ms unless noted):

| measure | roll | Elasticsearch 9.5.5 | OpenSearch 3.9 |
|---|---:|---:|---:|
| RSS, idle node (Round 7) | **24 MiB** | 2,519 MiB | 2,517 MiB |
| RSS at the end of a Rally race | **202-529 MiB** | 2,218-2,706 MiB | 2,242-2,811 MiB |
| store bytes per document (force-merged; Round 7) | **199** | 263 | 262 |
| server CPU per race, geonames (s) | **769** | 1,223 | 1,274 |
| indexing, http_logs (docs/s) | **130k** | 95k | 82k |
| indexing, geonames (docs/s) | **67.7k** | 45.6k | 37.0k |
| indexing, so (docs/s) | **35.7k** | 27.7k | 26.2k |
| indexing, nyc_taxis (docs/s) | **61.3k** | 58.4k | 44.4k |
| http_logs `default` | **2.99** | 4.36 | 3.86 |
| http_logs `hourly_agg` | **7.34** | 147.3 | 17.5 |
| http_logs `desc_sort_timestamp` | **6.35** | 12.93 | 12.37 |
| http_logs `terms_enum` | **1.34** | 2.86 | (no API) |
| nyc_taxis `date_histogram_agg` | **6.67** | 11.79 | 7.57 |
| nyc_taxis `autohisto_agg` | 9.04 | 29.30 | **7.58** |
| nyc_taxis `distance_amount_agg` | 103.2 | **81.07** | 109.7 |
| nyc_taxis `range` | **5.31** | 8.34 | 7.37 |
| geonames `country_agg_uncached` | **18.96** | 29.37 | 43.53 |
| geonames `large_terms` | **98.62** | 163.0 | 163.6 |
| geonames `painless_static` | **46.31** | 95.57 | 107.5 |
| geonames `field_value_script_score` | **30.13** | 44.96 | 42.19 |
| geonames `decay_geo_gauss_script_score` | **63.29** | 78.73 | 80.53 |

How the numbers were checked:

- **The work happened.** After every race the harness logged the indices: every engine indexed
  every document in every round (nyc_taxis 2,000,000, so 1,000,000, http_logs 4,948,746,
  geonames 1,160,000); on the other tracks (whose indices the harness's name pattern missed) Rally
  recorded no bulk errors. Rally recorded no task errors except OpenSearch's `terms_enum` (below)
  and the vector tracks' recall and script-score tasks, which fail on every target.
- **Load.** The host ran other sessions' builds and benchmarks (1-minute load 17-53 on 36
  threads). A sampler of the lane's CPUs found the server CPUs 26-83% and the client CPUs
  38-79% busy before the first race had started (other sessions' unpinned processes, and
  OpenSearch's JVM starting), so a difference whose ranges overlap is a tie.
- **What limits roll.** Server CPU per race (the container's cgroup, indexing and every query)
  is lower for roll on every track (table below), and the slow tasks were measured
  directly on the server with CPU per request (below).

**Corrections to Round 7's tables**, found by this run:

- OpenSearch has no `_terms_enum` API ("no handler found"): every one of its `terms_enum`
  requests failed, in Round 7's races as in these (Rally's error rate 100%). Its 0.57 ms was the
  time to an error, not a win; roll leads Elasticsearch on `terms_enum` 1.34 ms to 2.86.
- `autohisto_agg` and `date_histogram_agg` cost more in Rally than the tuning log's A/Bs
  (`date_histogram_agg` 65.9 → 3.4 ms, `autohisto_agg` 27.8 → 3.0), which loaded 2M nyc_taxis
  documents with a script (segments of up to ~530k documents; Rally's 8 clients and the merges
  after them leave one of 0.8-0.9M). Server CPU per request (p50): on the index of a Rally race,
  `autohisto_agg` 10.6 ms and `date_histogram_agg` 7.0; the script's four segments of
  0.27-0.53M, 2.5 and 1.4 ms; those merged into one segment, 6.7 and 6.1 ms. The buckets were
  counted from the points tree on every segment; the segment was searched anyway. The `size: 0`
  hit count collected its first hits, building the range query's scorer (a doc set of the whole
  segment, so the cost grew with the segment), and a segment every aggregation had counted still
  built its scorer before its leaf asked to skip. Since `7584df9f3` the hit count takes the
  segments `Weight::count` knows whole (Elasticsearch's `PartialHitCountCollector`) and a fully
  counted segment ends the aggregations' leaf (`CollectionTerminated`), so neither builds a
  scorer. Server CPU per request against `4bb8289d9` (2M documents, lane b, 3 alternating
  rounds, identical aggregations and totals): one segment `date_histogram_agg` 6.5-7.2 → 1.1-1.25
  ms, `autohisto_agg` 6.5-7.1 → 2.2-2.3; two segments 2.2 → 1.05-1.3 and 3.1-3.4 → 2.05-2.8; as
  loaded 2.1-2.25 → 1.15-1.3 and 3.6-3.9 → 2.75-4.65. Round 9 under Rally: `date_histogram_agg`
  6.67 → 2.41 ms, `autohisto_agg` 9.04 → 6.58 (OpenSearch 7.58, still a tie). Round 11: 2.41 and
  6.46 ms (OpenSearch 6.58 and 6.91; `autohisto_agg` still a tie).
  Roll still leads Elasticsearch on both (9.0 against 29.3 ms, 6.7 against 11.8); OpenSearch's
  rewrite holds at 7.6 ms on both.
- `distance_amount_agg` (a 1-wide `histogram` with a `stats` sub-aggregation over 2M trips): Round
  7's "roll leads" set roll's best quiet run (83.9 ms) against Elasticsearch's earlier race
  (86.3). Run alternately, Elasticsearch leads, 81.1 ms to 103.2. Not a regression: the same query
  on the same 8-client load costs 149 ms of server CPU on `91e1ef318` (the last commit before
  Round 7's roll-only runs) and 153 on `83fac5982`, the same buckets. Roll runs it on one thread
  per shard (CPU = wall); Elasticsearch 9 splits the shard's segments across its search threads:
  on the same 2M documents (16 segments) it spends 308 ms of CPU in 186 ms of wall time, twice
  roll's CPU.

**Regressions against Round 7**, each found with release builds and measured on the server:

- **http_logs indexing: `dbe79f8f7`** ("semantic_text documents are embedded at index time").
  Rally's `index-append` fell from 162k docs/s (Round 7's roll-only run) to 130k. The same 1M
  `logs-181998` documents, 8 clients, 5 shards, server CPU per document over 3-8 interleaved
  rounds per pair: `91e1ef318` (before Round 7's roll-only runs) 26-28 µs, `83fac5982` 29-31. A
  bisect over the write-path commits put it at `dbe79f8f7` against its parent: 28.9-30.4 µs against
  24.5-27.8 (medians 29.6 and 27.3, +8%, identical aggregations); `4a1c20485`, `f31e5c9af` and
  `f40dd0264` measure as `91e1ef318`. The likely cost (from the diff, not profiled): every bulk
  item now runs `embed_ahead`, which resolves its index and walks the whole mapping with
  `semantic::fields` (a `String` per field path), and `bulk_ahead::prepare_one` walks it again,
  for every document of a mapping with no `semantic_text` field. The rest of the drop is the
  host: Round 7's 162k was a roll-only run; in this alternating run roll still leads
  Elasticsearch 130k to 95k. nyc_taxis and so are not affected (so: 118-121 µs per document at
  `83fac5982` against 122-125 at `91e1ef318`; nyc_taxis 48-50 against 74-78, the direct
  parser's scaled floats); noaa, whose mapping has 84 fields, pays more: +14% CPU per document
  at `dbe79f8f7` against its parent's code (the noaa table). Fixed after this run by `6c2834a3e`
  (a walk that stops at the first `semantic_text` field and builds nothing).
- **geonames population sorts: `5942eea08`** (top-k numeric sorts collect by bands). Rally's
  `desc_sort_population` sat at 5.5-5.7 ms (Round 7's roll runs: 3.3-5.0) and
  `asc_sort_population` rose against Elasticsearch's. The same 1.16M documents in one data
  directory opened by `ea811df7e` (the parent), `5942eea08` and `83fac5982`, server CPU per
  request, 60 interleaved requests each, identical hits: `desc_sort_population` 3.42 → 3.83 ms
  (+12%), `asc_sort_population` 2.89 → 3.34 (+16%), `asc_sort_with_after_population` 3.26 →
  3.63 (+11%); the head measures as `5942eea08`. The same change halves `desc_sort_geonameid`
  (9.23 → 4.48 ms; Rally 4.56 against Elasticsearch's 6.39), where the documents do arrive
  against the sort: the bands cost something on every sort whose values don't follow the doc
  order. With `_source: false` the head still costs 11% more than Round 7's binary, so it is the
  collection, not the fetch. Fixed after this run: the bands' per-hit accounting is now one
  comparison, the population sorts 7-10% cheaper than the head (tuning log, "The bands' cost").

**Where roll loses** (roll / best of the other two above 1, ranked by how much; "tie" where the
ranges overlap):

1. noaa `range_field_conjunction_big_range_big_term_query`: 5.12x Elasticsearch (49.4 ms against
   9.6; the other seven range-field queries lead, from Round 6's 3.5-12x losses). Leads since
   `96c8d2fc5`: the `station.country_code` term (a keyword, indexed without frequencies) bounded
   its score only over its own 128-doc block, so the block-max conjunction, led by the range's doc
   set in 64k-doc windows, never skipped and collected all 1,188,182 matches, where Elasticsearch
   stops at 10,001 (Lucene gives such a term one impact level over the whole term). After: p50
   2.5-2.7 ms against Elasticsearch 9.5.5's 13.3-14.5 on the same lane-b CPUs (was 50.4-57.5;
   server CPU 2.1 against 25.6-27.7 ms per request); noaa 5M merged to 8 segments (Elasticsearch
   13), 3 alternating rounds of 30 requests, `96c8d2fc5`'s code against its parent, identical
   responses. Round 9 under Rally: 6.80 ms (6.32-11.92) against Elasticsearch's 10.15, faster in
   all six round pairs (0.67). Round 11, with Elasticsearch's merges flowing: 7.38 ms against
   12.24, faster in all six again (0.60, a tie by range; 0.69 at equal foreign load).
2. nested `randomized-nested-queries-with-inner-hits_default_big_size`: 2.25x Elasticsearch (49.3
   against 21.9; Round 6: 2.3x); `..._default`: 1.20x (11.2 against 9.4). Leads since `7fe679918`
   (each hit's inner query runs over its own block, the block leading, so a range reads that
   block's doc values instead of collecting the whole segment's points per hit): `big_size` 12.9-13.1
   ms against Elasticsearch's 21.8-26.1 on the same CPUs (0.55x; server CPU per request 11.9-12.1 ms
   against 25.2-34.2), was 95.6-131.2 ms; `_default` 7.7-8.0 against 10.3-11.7 (0.71x). Rally's 2M
   documents loaded by script and merged to 7 segments (Rally's roll runs had 6-9), Rally's
   param sources with their seed, 3 alternating rounds on lane b (2 cores), responses identical
   before and after. Round 9 under Rally: `big_size` 13.08 ms (11.24-20.63) against
   Elasticsearch's 25.16 (0.52, faster in every round), `_default` 7.58 against 10.20 (0.74).
3. dense_vector `knn-search-100-1000_multiple_segments`: 2.09x Elasticsearch (13.7 against 6.5).
4. so_vector: 25 of its 32 `knn` tasks, 1.03-1.92x Elasticsearch (15 with the ranges apart; the
   `css` filter 1.92x, `concurrency` 1.5-1.8x, the 10%-random filters 1.2-1.6x; Round 6: 4-9x).
   The vector-speed item of docs/search/README.md's Next list holds the plan (since this run,
   `66d16fce6` searches a knn query's segments concurrently).
5. nested `randomized-sorted-term-queries`: 1.62x OpenSearch (13.9 against 8.5; Elasticsearch
   17.5; Round 9: 1.23x, 12.57 against 10.21). Leads since `664f44401`: every hit read all its
   children's values for the sort (about 900 instructions a parent; Lucene's
   `ToParentBlockJoinSortField` prunes nothing either). A parent sorts by one of its children's
   values (`min`, `max`), so it can only beat the queue's worst entry through a child that does:
   the children's points name those children, and their parents are the competitive docs. Once
   the count passes its 10,000 hits the term query skips the others; before that they are counted
   without reading their children. After: p50 3.5-4.3 ms against OpenSearch 3.9's 8.5-9.7 on the
   same lane-b CPUs (0.45x; server CPU per request 2.8-3.5 ms against 7.4-8.7), was 12.5-13.3
   (CPU 11.3-12.3); 58.3M → 6.2M instructions per request. Rally's 2M documents loaded by script
   and merged to 7 segments (OpenSearch 9), Rally's param source with its seed, 5 alternating
   rounds of 200 requests at host load 25-30, responses identical before and after; Rally rerun
   pending.
6. noaa indexing: Elasticsearch indexes 1.29x roll's docs/s (67.5k against 52.5k), on less CPU:
   the general document path for `double_range` and `dbe79f8f7`'s mapping walk (the noaa
   table's notes). Both fixed since: the walk by `6c2834a3e`, and the direct parser now takes
   noaa's documents (34% less server CPU per document; the noaa notes). Round 9 under Rally:
   roll 64.0k docs/s against Elasticsearch's 54.9k over six rounds (0.86, a tie; ahead in 5 of 6
   round pairs), roll's server CPU per race 441-479 s → 285-398 (Elasticsearch 343-468). Round 11:
   76.3k against 57.6k (0.75, a tie; ahead in 6 of 6), server CPU 276-393 s (Elasticsearch
   324-436).
7. nyc_taxis `distance_amount_agg`: 1.27x Elasticsearch (103.2 ms against 81.1; the ranges are
   apart). One thread per shard against Elasticsearch's concurrent segments (above). Roll leads
   since `0d1c0ece2`, still on one thread: the time was per-document overhead (a virtual `next`
   per match of the range's doc set, doc values decoded through per-doc positions, a float key
   and five array checks per value), not the lack of threads. Release build of `0d1c0ece2`
   against `6e98b91bc`, the same 2M trips in Rally's two merged segments, lane b, one client,
   5 alternating rounds, identical aggregations: 962M → 417M instructions per request, server
   CPU 107.5 → 42.5 ms (41.3-45.0), p50 102.3 → 37.8 ms (36.3-46.7); Elasticsearch 9.5.5 on the
   same CPUs 76.3-85.9 ms p50 at 213-243 ms of CPU. Round 9 under Rally (8 clients): 58.99 ms
   (55.17-65.93) against Elasticsearch's 118.2 (0.50; 0.73 against its Round 8 81.07). Round 11:
   46.09 ms against 78.32 (0.59; Round 9's 118 was the lane's load).
8. nyc_taxis `autohisto_agg`: 1.19x OpenSearch (9.0 against 7.6, tie). The counted segments were
   still searched for the hit count (above); not since `7584df9f3` (server CPU at one segment
   -69%, `date_histogram_agg` -83%). Round 9 under Rally: 6.58 ms against OpenSearch's 7.58 (0.87,
   still a tie: ahead in 2 of 3 rounds); `date_histogram_agg` 2.41 against 6.15 (0.39). Round 11:
   6.46 against 6.91 (0.93, a tie) and 2.41 against 6.58 (0.37).
9. nested `nested-date-histo`: 1.17x OpenSearch (324 against 277, tie; Elasticsearch 302; Round
   6: 2.6x).
10. http_logs `sort-size-desc-after-force-merge-1-seg`: 1.12x OpenSearch (6.37 against 5.69,
    tie).
11. geonames `asc_sort_population`: 1.11x Elasticsearch (4.25 against 3.83, tie), and
    `desc_sort_population`: 1.07x (5.59 against 5.25, tie). The bands' cost (above). Round 9
    under Rally, after the fix: `asc_sort_population` 3.28 ms against 3.94 (0.83, tie; ahead in 2
    of 3 rounds), `desc_sort_population` 4.06 against 6.30 (0.64, tie; ahead in every round).
12. The bulk tasks' p50 service time on nested (1.23x), pmc (1.06x), nyc_taxis and so (1.04x):
    ties, with roll's throughput ahead or tied.
13. http_logs `scroll`: 1.03x OpenSearch (456.9 against 442.4, tie; Elasticsearch 455.9).

Everything else in the tables roll leads, most by 1.3-4x (percolator, pmc and the term, match and
nested queries by up to 10x; percolator `ignore_me` by 300x). Indexing leads Elasticsearch by
1.05-2.6x in docs/s on every track but noaa (the top: dense_vector's whole-load rate; nyc_taxis
61.3k against 58.4k and pmc are ties, Elasticsearch's nyc_taxis rounds spreading 34.7k-73.8k),
on 0.63-0.95x its server CPU per race on the core tracks.

**Server CPU per race** (the container's CPU time over the whole race: indexing, merges and every
query task; Elasticsearch's and OpenSearch's include their JIT and GC), median (min-max) of 3, in
seconds; and **RSS at the end of a race** (largest `VmRSS` in the container), MiB:

| track | roll CPU | Elasticsearch CPU | OpenSearch CPU | roll RSS | Elasticsearch RSS | OpenSearch RSS |
|---|---:|---:|---:|---:|---:|---:|
| nyc_taxis | **167** (164-173) | 192 (189-256) | 224 (222-253) | **202-445** | 2,636-2,661 | 2,650-2,690 |
| so | **138** (136-139) | 145 (134-171) | 167 (164-170) | **371-529** | 2,484-2,706 | 2,693-2,811 |
| http_logs | **413** (409-422) | 656 (571-689) | 535 (497-561) | **325-327** | 2,218-2,452 | 2,242-2,378 |
| geonames | **769** (746-802) | 1,223 (1,131-1,252) | 1,274 (1,230-1,356) | **243-254** | 2,247-2,460 | 2,576-2,613 |

`nyc_taxis` (`RALLY_DOCS=2000000`: the first 2M trips, one shard):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index | docs/s | 61272 (61010-64533) | 58373 (34683-73808) | 44403 (30990-46660) | 0.95 (tie) |
| index | p50 ms | 1198 (1129-1205) | 1157 (1012-1428) | 1518 (1517-1560) | 1.04 (tie) |
| default_no_target | p50 ms | 1.46 (1.34-1.57) | 8.01 (7.61-9.78) | 6.73 (4.88-7.96) | 0.22 |
| default_1k | p50 ms | 11.72 (9.39-12.02) | 16.45 (16.23-17.38) | 18.29 (16.41-23.13) | 0.71 |
| range | p50 ms | 5.31 (4.81-5.46) | 8.34 (8.23-10.37) | 7.37 (5.79-7.49) | 0.72 |
| distance_amount_agg | p50 ms | 103.2 (97.59-139.9) | 81.07 (63.14-82.39) | 109.7 (76.31-140.7) | 1.27 |
| autohisto_agg | p50 ms | 9.04 (8.47-10.54) | 29.30 (22.55-30.18) | 7.58 (4.79-9.04) | 1.19 (tie) |
| date_histogram_agg | p50 ms | 6.67 (5.60-7.03) | 11.79 (9.23-14.14) | 7.57 (4.57-8.21) | 0.88 (tie) |

`so` (`RALLY_DOCS=1000000`: 1M posts, 5 shards; the track only indexes):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index-append | docs/s | 35731 (34108-35848) | 27661 (18509-32755) | 26201 (24005-26232) | 0.77 |
| index-append | p50 ms | 1359 (1303-1537) | 1304 (1179-1388) | 1560 (1452-1623) | 1.04 (tie) |

`http_logs` (`ingest_percentage:2`: 4,948,746 log lines in two 5-shard indices; every operation
unthrottled):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index-append | docs/s | 129978 (127869-139148) | 95333 (90392-108395) | 82403 (78527-92458) | 0.73 |
| index-append | p50 ms | 287.5 (278.2-291.3) | 338.1 (311.2-358.8) | 427.3 (394.3-442.3) | 0.85 |
| default | p50 ms | 2.99 (2.85-3.29) | 4.36 (4.24-6.61) | 3.86 (3.77-5.62) | 0.77 |
| term | p50 ms | 2.78 (1.73-2.79) | 5.17 (4.99-5.83) | 4.35 (4.02-4.52) | 0.64 |
| terms_enum | p50 ms | 1.34 (0.99-1.37) | 2.86 (2.84-2.99) | every request failed (no `_terms_enum` API) | 0.47 |
| range | p50 ms | 1.43 (1.32-1.44) | 2.98 (2.53-3.10) | 2.97 (2.74-2.97) | 0.48 |
| 200s-in-range | p50 ms | 6.45 (5.99-8.24) | 9.56 (8.69-10.95) | 8.51 (8.28-9.28) | 0.76 |
| 400s-in-range | p50 ms | 2.20 (1.99-2.58) | 6.12 (5.98-6.30) | 5.62 (5.55-5.77) | 0.39 |
| hourly_agg | p50 ms | 7.34 (6.46-7.86) | 147.3 (133.2-162.1) | 17.49 (9.87-20.00) | 0.42 |
| scroll | p50 ms | 456.9 (445.2-459.0) | 455.9 (441.9-516.4) | 442.4 (418.6-506.3) | 1.03 (tie) |
| desc_sort_timestamp | p50 ms | 6.35 (5.43-6.93) | 12.93 (11.90-21.20) | 12.37 (11.69-12.70) | 0.51 |
| asc_sort_timestamp | p50 ms | 6.38 (4.98-6.57) | 10.28 (10.04-12.24) | 7.16 (5.77-9.10) | 0.89 (tie) |
| desc_sort_with_after_timestamp | p50 ms | 3.26 (2.95-3.28) | 14.46 (13.02-23.29) | 6.46 (5.39-7.89) | 0.50 |
| asc_sort_with_after_timestamp | p50 ms | 1.75 (1.64-1.87) | 6.35 (5.93-6.68) | 4.28 (4.16-4.63) | 0.41 |
| desc_sort_timestamp_can_match_shortcut | p50 ms | 5.17 (4.45-7.67) | 16.14 (11.37-19.29) | 19.02 (17.61-20.65) | 0.32 |
| desc_sort_timestamp_no_can_match_shortcut | p50 ms | 5.95 (5.01-7.33) | 20.82 (17.44-25.39) | 23.44 (20.20-24.77) | 0.29 |
| sort_size_desc | p50 ms | 5.24 (5.21-9.32) | 8.64 (7.99-11.08) | 6.64 (6.44-10.32) | 0.79 (tie) |
| sort_size_asc | p50 ms | 5.12 (4.64-6.18) | 6.58 (6.33-7.51) | 6.15 (5.85-7.59) | 0.83 (tie) |
| sort_status_desc | p50 ms | 4.40 (4.18-5.44) | 7.52 (7.05-8.06) | 5.28 (5.15-7.12) | 0.83 (tie) |
| sort_status_asc | p50 ms | 4.26 (3.83-4.89) | 6.94 (6.67-7.26) | 6.38 (5.33-7.15) | 0.67 |
| sort_keyword_can_match_shortcut | p50 ms | 4.29 (3.87-4.89) | 6.79 (6.21-6.80) | 6.48 (6.36-6.89) | 0.66 |
| sort_keyword_no_can_match_shortcut | p50 ms | 4.05 (3.87-4.33) | 5.67 (5.34-5.96) | 6.13 (4.92-6.36) | 0.71 |
| sort_numeric_can_match_shortcut | p50 ms | 5.01 (4.93-7.81) | 9.16 (7.71-11.10) | 6.83 (6.60-7.85) | 0.73 (tie) |
| sort_numeric_no_can_match_shortcut | p50 ms | 5.42 (4.51-7.42) | 9.09 (7.35-9.60) | 7.18 (6.84-8.39) | 0.76 (tie) |
| desc-sort-timestamp-after-force-merge-1-seg | p50 ms | 5.42 (5.20-6.28) | 20.08 (12.07-22.26) | 11.70 (11.27-11.92) | 0.46 |
| asc-sort-timestamp-after-force-merge-1-seg | p50 ms | 6.94 (5.57-6.96) | 8.52 (6.73-9.70) | 7.22 (5.66-7.82) | 0.96 (tie) |
| desc-sort-with-after-timestamp-after-force-merge-1-seg | p50 ms | 3.43 (3.26-4.36) | 22.23 (17.81-22.23) | 5.94 (5.53-6.92) | 0.58 |
| asc-sort-with-after-timestamp-after-force-merge-1-seg | p50 ms | 1.84 (1.74-2.00) | 5.61 (5.09-6.57) | 4.06 (3.59-4.08) | 0.45 |
| sort-size-desc-after-force-merge-1-seg | p50 ms | 6.37 (5.46-6.37) | 8.66 (8.41-14.13) | 5.69 (5.34-6.06) | 1.12 (tie) |
| sort-size-asc-after-force-merge-1-seg | p50 ms | 4.79 (4.73-5.13) | 7.01 (5.49-7.99) | 5.91 (4.91-5.92) | 0.81 (tie) |
| sort-status-desc-after-force-merge-1-seg | p50 ms | 5.33 (4.70-5.37) | 5.96 (5.96-7.38) | 5.90 (5.58-6.49) | 0.90 |
| sort-status-asc-after-force-merge-1-seg | p50 ms | 4.72 (4.68-5.52) | 5.76 (5.11-6.26) | 5.65 (4.80-5.91) | 0.83 (tie) |

`geonames` (`ingest_percentage:10`: 1,160,000 documents, 5 shards):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index-append | docs/s | 67688 (59614-67801) | 45602 (36908-48614) | 37008 (32160-48037) | 0.67 |
| index-append | p50 ms | 695.4 (686.7-755.6) | 759.1 (677.2-1169) | 852.4 (817.3-1009) | 0.92 (tie) |
| index-stats | p50 ms | 1.56 (1.51-1.58) | 2.28 (2.21-2.54) | 2.52 (2.18-2.64) | 0.69 |
| node-stats | p50 ms | 1.44 (1.42-1.82) | 5.60 (5.35-6.53) | 3.82 (3.75-3.85) | 0.38 |
| default | p50 ms | 1.97 (1.42-2.52) | 3.61 (3.22-3.82) | 2.73 (2.50-3.30) | 0.72 (tie) |
| term | p50 ms | 0.66 (0.66-0.67) | 2.84 (2.01-2.96) | 1.87 (1.82-2.09) | 0.36 |
| phrase | p50 ms | 0.72 (0.68-0.91) | 2.49 (2.05-3.12) | 2.18 (1.94-2.27) | 0.33 |
| country_agg_uncached | p50 ms | 18.96 (18.29-23.99) | 29.37 (25.03-35.98) | 43.53 (39.63-85.80) | 0.65 |
| country_agg_cached | p50 ms | 1.21 (1.21-1.25) | 2.78 (2.59-3.16) | 2.70 (2.45-2.98) | 0.45 |
| scroll | p50 ms | 487.5 (446.5-501.4) | 627.5 (530.2-641.7) | 552.3 (491.0-582.1) | 0.88 (tie) |
| expression | p50 ms | 58.08 (50.44-68.26) | 81.10 (67.45-99.94) | 85.17 (75.30-88.57) | 0.72 (tie) |
| painless_static | p50 ms | 46.31 (44.02-47.51) | 95.57 (77.79-120.7) | 107.5 (79.41-173.0) | 0.48 |
| painless_dynamic | p50 ms | 44.86 (44.68-51.78) | 103.8 (86.41-162.1) | 93.16 (85.89-96.35) | 0.48 |
| decay_geo_gauss_function_score | p50 ms | 44.01 (42.25-44.29) | 79.52 (66.51-87.04) | 81.96 (72.05-89.39) | 0.55 |
| decay_geo_gauss_script_score | p50 ms | 63.29 (59.82-71.64) | 78.73 (65.87-97.99) | 80.53 (76.90-82.35) | 0.80 (tie) |
| field_value_function_score | p50 ms | 10.12 (9.40-10.61) | 30.26 (26.62-36.91) | 31.82 (30.12-34.44) | 0.33 |
| field_value_script_score | p50 ms | 30.13 (28.49-31.46) | 44.96 (40.41-56.76) | 42.19 (40.37-42.55) | 0.71 |
| large_terms | p50 ms | 98.62 (89.30-100.2) | 163.0 (140.5-171.6) | 163.6 (160.2-187.7) | 0.60 |
| large_filtered_terms | p50 ms | 120.7 (91.13-124.6) | 179.4 (148.7-210.1) | 163.5 (155.1-176.9) | 0.74 |
| large_prohibited_terms | p50 ms | 100.6 (91.38-125.4) | 163.9 (145.9-200.7) | 235.0 (174.2-251.5) | 0.61 |
| desc_sort_population | p50 ms | 5.59 (5.48-5.71) | 5.25 (5.00-7.24) | 6.71 (5.75-7.12) | 1.07 (tie) |
| desc_sort_population_can_match_shortcut | p50 ms | 3.23 (2.94-3.29) | 5.85 (5.40-6.63) | 7.10 (6.95-10.02) | 0.55 |
| desc_sort_population_no_can_match_shortcut | p50 ms | 3.26 (2.46-3.35) | 5.57 (5.15-5.90) | 8.90 (7.35-9.53) | 0.59 |
| asc_sort_population | p50 ms | 4.25 (3.46-4.29) | 3.83 (3.76-4.09) | 4.70 (4.46-4.83) | 1.11 (tie) |
| asc_sort_with_after_population | p50 ms | 4.21 (3.74-4.86) | 4.64 (4.13-4.91) | 4.86 (4.59-6.09) | 0.91 (tie) |
| desc_sort_geonameid | p50 ms | 4.56 (3.91-5.29) | 6.39 (6.13-7.85) | 8.08 (6.47-8.39) | 0.71 |
| desc_sort_with_after_geonameid | p50 ms | 2.18 (2.07-2.28) | 9.21 (6.75-12.23) | 5.82 (5.10-6.17) | 0.37 |
| asc_sort_geonameid | p50 ms | 4.56 (4.13-4.76) | 5.15 (4.64-5.82) | 5.00 (4.30-6.23) | 0.91 (tie) |
| asc_sort_with_after_geonameid | p50 ms | 1.94 (1.71-2.01) | 5.17 (4.24-8.83) | 4.96 (4.54-5.97) | 0.39 |
| sort_country_code_can_match_shortcut | p50 ms | 5.95 (5.56-6.22) | 6.32 (6.27-10.87) | 8.49 (7.38-12.34) | 0.94 |
| sort_country_code_no_can_match_shortcut | p50 ms | 5.44 (4.72-6.66) | 6.70 (6.01-9.43) | 7.41 (6.24-10.12) | 0.81 (tie) |

The other standard tracks (Round 6 ran them against Elasticsearch only, on 8 hardware
threads): subsets as in the methodology (`nested` 2M documents, `noaa` 5M, `pmc` 100k,
`so_vector` 200k, `dense_vector` 1M of which the track indexes 20%, the whole `percolator`
corpus), three rounds each, all three targets except the vector tracks: OpenSearch has no
`dense_vector` type (its vectors are `knn_vector`), so those are roll against Elasticsearch.
The vector tracks' `knn-recall-*` and `script-score-query*` tasks fail on both targets with the
tracks' parameters (as in Round 6) and are left out.

`percolator` (2M stored queries, 1 shard). Elasticsearch spends 12.8 s and OpenSearch 18.9 s on
every `percolator_with_content_ignore_me` request (roll 40.1 ms: it verifies each distinct
stored query once, Round 6's tuning log):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index | docs/s | 96986 (88340-104490) | 62213 (39050-66170) | 48639 (40690-73017) | 0.64 |
| index | p50 ms | 391.1 (360.3-420.6) | 435.1 (414.0-568.7) | 564.0 (392.9-628.4) | 0.90 (tie) |
| percolator_with_content_president_bush | p50 ms | 8.06 (7.60-8.57) | 16.12 (12.70-24.83) | 19.02 (13.26-42.19) | 0.50 |
| percolator_with_content_saddam_hussein | p50 ms | 3.17 (2.75-3.37) | 5.70 (5.27-5.98) | 5.72 (4.53-9.63) | 0.56 |
| percolator_with_content_hurricane_katrina | p50 ms | 6.72 (6.43-6.90) | 13.00 (10.80-13.11) | 15.11 (13.34-22.99) | 0.52 |
| percolator_with_content_google | p50 ms | 6.81 (6.69-6.93) | 68.87 (66.68-72.74) | 70.31 (67.52-106.3) | 0.10 |
| percolator_no_score_with_content_google | p50 ms | 6.60 (6.56-6.80) | 6.75 (6.64-8.28) | 7.68 (6.55-10.02) | 0.98 (tie) |
| percolator_with_highlighting | p50 ms | 5.62 (5.42-5.63) | 11.38 (10.16-13.91) | 16.83 (9.55-17.47) | 0.49 |
| percolator_with_content_ignore_me | p50 ms | 40.11 (38.57-40.33) | 12773 (11259-12939) | 18915 (18346-22366) | 0.00 |
| percolator_no_score_with_content_ignore_me | p50 ms | 8.32 (8.00-9.45) | 11.54 (9.41-14.88) | 10.02 (8.02-10.30) | 0.83 (tie) |

`nested` (`RALLY_DOCS=2000000`):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index-append | docs/s | 40984 (29347-50956) | 23621 (20674-36220) | 22235 (20272-32489) | 0.58 (tie) |
| index-append | p50 ms | 460.1 (361.4-567.0) | 375.1 (343.5-418.6) | 690.6 (524.6-718.8) | 1.23 (tie) |
| randomized-nested-queries | p50 ms | 7.19 (6.36-7.37) | 8.45 (8.12-8.57) | 10.71 (10.51-12.26) | 0.85 |
| randomized-term-queries | p50 ms | 1.76 (1.58-2.13) | 3.32 (3.09-3.45) | 3.17 (3.14-3.36) | 0.56 |
| randomized-sorted-term-queries | p50 ms | 13.85 (12.91-14.42) | 17.50 (15.51-22.96) | 8.54 (7.70-9.02) | 1.62 |
| match-all | p50 ms | 1.72 (1.65-1.78) | 3.55 (3.42-3.55) | 2.69 (2.66-3.03) | 0.64 |
| nested-date-histo | p50 ms | 324.2 (283.2-357.8) | 302.0 (255.2-372.1) | 277.1 (256.0-295.3) | 1.17 (tie) |
| randomized-nested-queries-with-inner-hits_default | p50 ms | 11.21 (11.02-12.98) | 9.36 (8.53-9.97) | 12.63 (11.56-12.87) | 1.20 |
| randomized-nested-queries-with-inner-hits_default_big_size | p50 ms | 49.25 (47.64-52.08) | 21.86 (21.73-25.75) | 30.31 (27.92-33.17) | 2.25 |

`noaa` (`RALLY_DOCS=5000000`, 1 shard). Indexing loses: noaa's two `double_range` fields have
no kind in the direct parser (`document/fast.rs` `kind_of`), so every document takes the general
path, as nyc_taxis' scaled floats did before `3735abaac`; and `dbe79f8f7`'s mapping walk per
bulk item (above) costs more on noaa's 84 fields: 1M documents, 8 clients, 6 interleaved rounds
on the build CPUs, 59.5-64.4 µs of server CPU per document on its parent's code against
67.8-77.3 (+14%; `83fac5982` 68.7-75.2), identical aggregations. Since then the direct parser
takes `double_range` and `float_range` objects of number bounds and `geo_point` objects of
`lat`/`lon` (noaa's `station.location`), so every noaa document takes it (20,000 of the corpus's
first 20,000, field for field the general path's): 1M documents, 8 clients, lane b, 6
alternating rounds against `729eda764` (with `6c2834a3e`), 64.4-75.0 µs of server CPU per
document (median 72.9) against 45.7-51.6 (median 48.2), -34% in every round, identical
aggregations (a range-field `within` and `intersects` filter, geo bounds, stats, max); docs/s
followed the host's load (28-81) more than the build.

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index | docs/s | 52474 (50723-54088) | 67494 (58102-69737) | 40912 (39408-50796) | 1.29 |
| index | p50 ms | 739.4 (694.9-767.1) | 487.6 (476.6-526.4) | 814.0 (725.8-839.6) | 1.52 |
| range_field_big_range | p50 ms | 4.53 (3.25-5.74) | 8.73 (7.28-12.06) | 12.15 (10.62-12.91) | 0.52 |
| range_field_small_range | p50 ms | 4.43 (3.15-6.48) | 7.75 (7.47-9.12) | 9.91 (9.51-10.19) | 0.57 |
| range_field_conjunction_big_range_small_term_query | p50 ms | 5.28 (4.21-6.68) | 7.01 (6.75-7.73) | 9.29 (9.14-9.31) | 0.75 |
| range_field_conjunction_small_range_small_term_query | p50 ms | 4.89 (4.00-6.37) | 8.55 (6.30-9.36) | 11.09 (10.92-13.16) | 0.57 (tie) |
| range_field_conjunction_small_range_big_term_query | p50 ms | 9.31 (8.00-11.85) | 9.53 (7.66-9.91) | 11.65 (10.46-11.70) | 0.98 (tie) |
| range_field_conjunction_big_range_big_term_query | p50 ms | 49.40 (48.82-51.28) | 9.64 (9.05-13.44) | 12.45 (11.96-14.65) | 5.12 |
| range_field_disjunction_small_range_small_term_query | p50 ms | 4.74 (4.03-6.66) | 9.56 (7.41-10.21) | 10.67 (9.30-12.72) | 0.50 |
| range_field_disjunction_big_range_small_term_query | p50 ms | 5.37 (3.97-7.37) | 9.32 (9.20-11.19) | 11.90 (10.31-13.29) | 0.58 |

`pmc` (`RALLY_DOCS=100000`: 100k articles, 5 shards):

| task | metric | roll | Elasticsearch | OpenSearch | roll / best |
|---|---|---:|---:|---:|---:|
| index-append | docs/s | 768.6 (753.6-870.5) | 730.2 (719.9-744.5) | 736.7 (690.8-777.9) | 0.96 (tie) |
| index-append | p50 ms | 4986 (4904-5338) | 4706 (4114-5057) | 5830 (5400-6607) | 1.06 (tie) |
| default | p50 ms | 4.88 (4.13-5.14) | 5.75 (5.32-6.21) | 9.78 (7.81-10.02) | 0.85 |
| term | p50 ms | 3.52 (3.23-4.38) | 6.35 (6.33-6.69) | 6.33 (6.05-7.59) | 0.56 |
| phrase | p50 ms | 3.91 (3.71-4.92) | 6.84 (6.63-7.49) | 7.55 (6.66-7.63) | 0.57 |
| articles_monthly_agg_uncached | p50 ms | 5.01 (3.54-5.12) | 9.11 (7.61-9.19) | 6.51 (6.49-6.80) | 0.77 |
| articles_monthly_agg_cached | p50 ms | 1.37 (1.35-1.59) | 3.35 (3.06-3.93) | 3.32 (3.31-3.39) | 0.41 |
| scroll | p50 ms | 503.9 (489.8-530.0) | 578.5 (547.9-683.8) | 677.2 (644.3-686.9) | 0.87 |

`so_vector` (`RALLY_DOCS=200000`, both targets' default index options):

| task | metric | roll | Elasticsearch | roll / best |
|---|---|---:|---:|---:|
| index-append | docs/s | 1995 (1716-2033) | 1268 (1202-1304) | 0.64 |
| index-append | p50 ms | 211.0 (188.6-229.5) | 399.7 (360.3-417.2) | 0.53 |
| knn-search-default-match-all | p50 ms | 5.74 (5.38-7.56) | 9.47 (5.98-13.11) | 0.61 (tie) |
| knn-search-default-match-all-multi-client | p50 ms | 9.21 (6.88-9.32) | 20.10 (9.74-40.45) | 0.46 |
| knn-search-10-50-match-all | p50 ms | 8.11 (6.99-9.75) | 6.82 (6.34-8.34) | 1.19 (tie) |
| knn-search-100-300-match-all | p50 ms | 19.15 (17.81-22.41) | 14.81 (12.55-15.80) | 1.29 |
| knn-search-100-300-match-all-multi-client | p50 ms | 33.67 (32.87-37.61) | 32.34 (30.04-37.01) | 1.04 (tie) |
| knn-search-10-50-acceptedAnswerId | p50 ms | 8.22 (8.19-10.13) | 8.00 (7.36-8.48) | 1.03 (tie) |
| knn-search-10-50-java | p50 ms | 11.29 (10.09-11.99) | 9.16 (7.79-9.65) | 1.23 |
| knn-search-10-50-css | p50 ms | 12.05 (10.26-13.42) | 6.28 (5.46-6.55) | 1.92 |
| knn-search-10-50-concurrency | p50 ms | 9.31 (7.76-9.77) | 5.96 (5.46-5.96) | 1.56 |
| knn-search-10-50-concurrency-multi-client | p50 ms | 11.66 (11.51-11.72) | 7.66 (5.31-9.13) | 1.52 |
| knn-search-10-50-random-10-percent | p50 ms | 9.85 (9.27-10.06) | 6.94 (6.62-6.96) | 1.42 |
| knn-search-10-50-random-10-percent-multi-client | p50 ms | 12.57 (12.48-17.53) | 16.22 (11.04-18.80) | 0.77 (tie) |
| knn-search-default-random-20-percent | p50 ms | 7.40 (6.43-7.88) | 6.84 (6.14-7.00) | 1.08 (tie) |
| knn-search-10-50-random-20-percent | p50 ms | 7.85 (7.47-8.18) | 6.88 (6.87-7.60) | 1.14 (tie) |
| knn-search-100-300-random-10-percent | p50 ms | 20.74 (19.32-22.58) | 13.97 (13.77-16.40) | 1.49 |
| knn-search-100-300-random-20-percent | p50 ms | 17.26 (16.96-19.21) | 14.39 (13.64-14.74) | 1.20 |
| knn-search-default-match-all-force-merge | p50 ms | 5.35 (4.83-5.41) | 5.04 (4.54-9.82) | 1.06 (tie) |
| knn-search-default-match-all-multi-client-force-merge | p50 ms | 4.58 (4.41-12.27) | 5.27 (4.80-12.28) | 0.87 (tie) |
| knn-search-10-50-match-all-force-merge | p50 ms | 6.09 (5.59-6.35) | 4.90 (4.44-5.18) | 1.24 |
| knn-search-100-300-match-all-force-merge | p50 ms | 13.04 (9.56-14.01) | 12.58 (12.32-14.27) | 1.04 (tie) |
| knn-search-100-300-match-all-multi-client-force-merge | p50 ms | 17.17 (15.16-17.68) | 19.31 (17.46-19.47) | 0.89 (tie) |
| knn-search-10-50-acceptedAnswerId-force-merge | p50 ms | 6.98 (5.08-7.01) | 4.80 (4.20-5.12) | 1.46 (tie) |
| knn-search-10-50-java-force-merge | p50 ms | 7.00 (5.91-7.23) | 5.76 (4.63-6.22) | 1.22 (tie) |
| knn-search-10-50-css-force-merge | p50 ms | 6.86 (6.38-8.97) | 5.71 (5.60-5.86) | 1.20 |
| knn-search-10-50-concurrency-force-merge | p50 ms | 9.43 (7.13-9.81) | 5.50 (4.65-6.56) | 1.71 |
| knn-search-10-50-concurrency-multi-client-force-merge | p50 ms | 10.92 (10.63-12.82) | 5.95 (5.51-9.20) | 1.83 |
| knn-search-10-50-random-10-percent-force-merge | p50 ms | 4.82 (4.11-7.04) | 5.02 (5.02-5.27) | 0.96 (tie) |
| knn-search-10-50-random-10-percent-multi-client-force-merge | p50 ms | 8.16 (7.17-8.56) | 4.96 (4.63-6.10) | 1.64 |
| knn-search-default-random-20-percent-force-merge | p50 ms | 4.39 (4.17-6.16) | 4.87 (4.37-5.13) | 0.90 (tie) |
| knn-search-10-50-random-20-percent-force-merge | p50 ms | 5.98 (5.77-6.91) | 4.55 (4.52-4.76) | 1.32 |
| knn-search-100-300-random-10-percent-force-merge | p50 ms | 14.20 (13.81-14.23) | 11.96 (11.39-13.40) | 1.19 |
| knn-search-100-300-random-20-percent-force-merge | p50 ms | 12.98 (10.95-14.60) | 11.53 (11.25-14.91) | 1.13 (tie) |

`dense_vector` (`RALLY_DOCS=1000000`; the track indexes 20%, 200k vectors, with one client).
roll's load ended inside the track's 40 s bulk warm-up in every round (13.8-16.0 s; the
harness's 10 s warm-up rewrite doesn't match this track's templated value), so Rally kept no
throughput sample for it; the first row is the whole load's rate from Rally's log for both:

| task | metric | roll | Elasticsearch | roll / best |
|---|---|---:|---:|---:|
| index-append | docs/s, whole load (200,000 / task time) | 14.4k (12.5k-14.5k) | 5.5k (4.5k-5.8k) | 0.38 |
| knn-search-10-100_multiple_segments | p50 ms | 4.52 (4.23-5.10) | 4.27 (4.25-4.42) | 1.06 (tie) |
| knn-search-100-1000_multiple_segments | p50 ms | 13.66 (13.15-15.07) | 6.54 (6.20-6.62) | 2.09 |
| knn-search-10-100 | p50 ms | 2.52 (2.46-2.90) | 3.73 (3.68-3.76) | 0.67 |
| knn-search-100-1000 | p50 ms | 6.25 (6.03-6.72) | 6.39 (5.86-6.62) | 0.98 (tie) |

## Round 7: roll, Elasticsearch 9.5.5 and OpenSearch 3.9 (2026-11-12)

The tree merged with `main` (`search-dev --release`). All three targets in Docker on the same
CPUs (`10,11,28,29`: 2 cores / 4 hardware threads; lane b of the host's benchmark lanes, held
under its lock) and 4 GiB each, Elasticsearch and OpenSearch with 2 GiB heaps; Rally on
`12,13,30,31`. The host was busy (1-minute load 29–48 on 36 threads, other sessions building and
benchmarking), so the tables give medians over rounds with their min–max, and the server CPU
per request, which load distorts less than wall time. Runs alternate between targets per
workload (micro) and per round (Rally), so drift hits all three alike. Raw outputs:
`~/.cache/rsearch/bench/` on the machine that ran them.

Round 8's summary, above, replaces this round's.

**Footprint** (`bench-search.sh footprint`):

| measure | roll | Elasticsearch 9.5.5 | OpenSearch 3.9 |
|---|---:|---:|---:|
| RSS, idle node (MiB) | **24** | 2,519 | 2,517 |
| RSS, one loaded 50k-doc index (MiB) | **46** | 2,591 | 2,579 |
| store bytes per document (force-merged) | **199** | 263 | 262 |
| cold start to the first search hit | **22.6 ms** (wake after idle unload; warm 16.8 ms) | 40.4 s (node restart) | 38.4 s (node restart) |
| RSS after idle unload (MiB) | 44 | - | - |

The 44 MiB after an unload is mostly the binary's code paged in by the work and memory the
allocator is still giving back: anonymous memory measured separately came back to 15.8 MiB
after three load/unload cycles, the same after each cycle (nothing kept per cluster).

**Micro suite** (`bench-search.sh micro --rounds 3`, 50,000 generated documents, one shard; 200
requests per workload after 30 warm-up ones, every target answering the same seeded sequence):

| workload | roll median (min-max) | es median (min-max) | os median (min-max) | roll p50 / p99 | es p50 / p99 | os p50 / p99 |
|---|---:|---:|---:|---:|---:|---:|
| bulk 50k docs, 1 client | 1.367 s (1.306-2.131) | 3.053 s (2.805-7.545) | 3.007 s (2.422-5.855) | - | - | - |
| match | 0.572 ms (0.555-0.860) | 3.083 ms (2.532-7.025) | 2.849 ms (2.571-6.630) | 0.570 / 3.422 | 3.045 / 12.173 | 2.696 / 12.187 |
| match_or_2 | 0.786 ms (0.760-0.981) | 3.593 ms (2.774-6.858) | 3.412 ms (2.647-7.004) | 0.752 / 2.427 | 3.383 / 13.199 | 3.281 / 13.165 |
| match_or_3 | 1.044 ms (1.019-1.174) | 3.921 ms (2.936-6.898) | 3.470 ms (3.166-6.441) | 1.017 / 2.596 | 3.682 / 12.962 | 3.503 / 14.035 |
| match_and_2 | 0.854 ms (0.748-0.858) | 3.022 ms (2.501-5.515) | 3.148 ms (2.600-5.126) | 0.679 / 2.007 | 3.074 / 10.828 | 3.118 / 10.284 |
| bool_filter_range | 0.577 ms (0.518-0.596) | 2.865 ms (2.125-5.458) | 3.040 ms (2.474-4.794) | 0.528 / 1.135 | 2.801 / 9.777 | 2.819 / 9.537 |
| terms_agg | 0.550 ms (0.392-0.573) | 2.325 ms (1.900-4.634) | 2.109 ms (1.851-5.096) | 0.501 / 0.826 | 2.399 / 8.671 | 2.093 / 10.705 |
| date_histogram | 0.511 ms (0.489-0.623) | 2.291 ms (2.102-4.098) | 1.990 ms (1.476-3.479) | 0.504 / 0.935 | 2.184 / 7.561 | 1.939 / 6.719 |
| sort_field | 0.584 ms (0.487-0.787) | 2.931 ms (2.452-4.132) | 3.204 ms (2.488-3.766) | 0.554 / 1.421 | 3.035 / 7.742 | 3.000 / 8.101 |
| sort_match_all | 1.256 ms (1.062-1.330) | 3.168 ms (3.151-4.191) | 3.040 ms (2.924-4.014) | 1.091 / 2.205 | 3.318 / 8.035 | 2.980 / 7.818 |
| range_count | 0.440 ms (0.421-0.457) | 1.818 ms (1.231-2.788) | 1.610 ms (1.055-2.377) | 0.411 / 1.146 | 1.667 / 8.395 | 1.541 / 5.055 |
| match_all_count | 0.349 ms (0.288-0.486) | 2.117 ms (1.398-2.334) | 1.696 ms (1.273-1.991) | 0.349 / 0.606 | 1.875 / 5.946 | 1.582 / 3.506 |
| terms_agg (no cache) | 3.640 ms (3.637-3.968) | 6.734 ms (6.480-7.779) | 7.288 ms (6.551-8.494) | 3.627 / 7.720 | 6.680 / 12.568 | 6.822 / 17.494 |
| date_histogram (no cache) | 3.499 ms (3.487-4.358) | 5.921 ms (5.866-6.603) | 3.514 ms (2.856-3.662) | 3.604 / 6.861 | 5.812 / 11.736 | 2.877 / 7.876 |
| range_count (no cache) | 0.469 ms (0.414-0.544) | 1.558 ms (1.408-2.618) | 2.184 ms (1.963-2.374) | 0.431 / 1.369 | 1.631 / 4.621 | 1.877 / 6.725 |
| match_all_count (no cache) | 0.398 ms (0.390-0.554) | 1.415 ms (0.901-2.253) | 1.071 ms (0.982-1.837) | 0.368 / 2.925 | 1.377 / 6.211 | 1.093 / 4.402 |
| get | 0.282 ms (0.205-0.292) | 1.283 ms (1.045-1.619) | 0.858 ms (0.658-1.091) | 0.254 / 0.502 | 1.106 / 5.730 | 0.637 / 4.872 |

Server CPU time per request (bulk: per load), median over rounds (min-max):

| workload | roll CPU | es CPU | os CPU |
|---|---:|---:|---:|
| bulk 50k docs, 1 client | 1.639 s (1.614-2.174) | 5.695 s (5.376-17.344) | 6.055 s (4.288-16.228) |
| match | 0.396 ms (0.394-0.478) | 7.912 ms (2.851-13.674) | 5.565 ms (2.400-12.278) |
| match_or_2 | 0.592 ms (0.568-0.789) | 8.234 ms (2.330-16.929) | 8.907 ms (3.617-18.001) |
| match_or_3 | 0.839 ms (0.837-0.881) | 5.429 ms (5.005-16.317) | 6.884 ms (6.151-11.926) |
| match_and_2 | 0.568 ms (0.568-0.606) | 5.912 ms (4.540-7.917) | 6.197 ms (5.633-9.828) |
| bool_filter_range | 0.368 ms (0.296-0.486) | 3.189 ms (3.031-13.031) | 4.777 ms (2.507-12.106) |
| terms_agg | 0.347 ms (0.297-0.387) | 4.014 ms (2.401-9.447) | 3.380 ms (2.252-8.670) |
| date_histogram | 0.322 ms (0.316-0.501) | 3.483 ms (3.420-8.902) | 3.774 ms (2.554-6.551) |
| sort_field | 0.402 ms (0.353-0.594) | 5.592 ms (4.767-9.504) | 4.657 ms (2.940-9.619) |
| sort_match_all | 1.041 ms (0.859-1.202) | 5.429 ms (4.770-7.119) | 5.533 ms (5.134-8.059) |
| range_count | 0.249 ms (0.233-0.267) | 2.229 ms (0.972-4.096) | 2.427 ms (0.996-5.057) |
| match_all_count | 0.214 ms (0.169-0.314) | 3.823 ms (0.990-4.443) | 2.176 ms (0.945-3.652) |
| terms_agg (no cache) | 3.299 ms (3.241-3.513) | 11.714 ms (9.603-21.484) | 14.051 ms (8.047-15.886) |
| date_histogram (no cache) | 3.142 ms (3.085-3.929) | 8.667 ms (6.854-8.873) | 7.452 ms (3.915-7.619) |
| range_count (no cache) | 0.296 ms (0.261-0.297) | 2.562 ms (1.439-4.986) | 2.839 ms (1.713-3.969) |
| match_all_count (no cache) | 0.216 ms (0.212-0.231) | 1.092 ms (0.661-3.796) | 1.353 ms (0.690-2.727) |
| get | 0.113 ms (0.094-0.127) | 1.463 ms (1.139-2.737) | 1.787 ms (0.695-2.022) |

roll wins every row: 1.7–6.3x Elasticsearch's median latency and 2.6–15x less server CPU per
request; bulk loads in 1.37 s against 3.05 s on 3.5x less CPU. The closest row is an uncached
`date_histogram`: roll's median (3.50 ms) and CPU (3.14 ms) are better than OpenSearch's (3.51 ms,
7.45 ms CPU), but OpenSearch's p50 is lower (2.88 against 3.60 ms).

**Rally.** This round's Rally races (two rounds per target, then roll-only reruns on newer
binaries) are superseded by Round 8, which reran every track with all three targets alternating,
three rounds each, and lists what these had wrong.

## Round 6: every Rally track, indexing, memory and cold start (perf-bench lane, 2026-10-28)

A busy host this time (1-minute load 30–58 on 36 threads, other lanes building): Rally ran
with both targets on `14-17,32-35` and Rally on `6-9,24-27` as before; the indexing and
footprint measurements used a second pair of containers on `10-13,28-31` (`BENCH_CPUS`), every
comparison interleaved. `base` is the tree at the start of the round, `r5` the tree after this
lane's indexing changes (both `search-dev --release`). Raw outputs:
`~/.cache/roll-search/perf-bench/out{,2}/` on the machine that ran them.

**Indexing** (`bench-search.sh ingest`, the first 1M documents of `http_logs`' `logs-181998`,
5 shards, 5,000-doc bulks, 3 rounds; CPU per document includes the merges that finish within
10 s of the load):

| clients | metric | roll `base` | roll `r5` | Elasticsearch 9.5.5 |
|---|---|---:|---:|---:|
| 1 | docs/s | 91.5k | 103.6k (102.3k–128.0k) | 89.4k (51.5k–116.3k) |
| 1 | bulk p50 / p99 ms | 48.3 / 241 | 47.1 / 93.5 | 55.9 / 117 |
| 8 | docs/s | 274k | 246k (232k–319k) | 192k (171k–289k) |
| 8 | bulk p50 / p99 ms | 134.5 / 252 | 157.3 / 274 | 188.9 / 427 |
| 32 | docs/s | 277k | 274k (237k–303k) | 227k (152k–243k) |
| 32 | bulk p50 / p99 ms | 508 / 1,021 | 545 / 1,013 | 660 / 898 |
| 8 | CPU µs/doc (settled) | 33.6 | 28.0 | 32.5 |
| 8 | final refresh ms | 444 | 259 | 209 |

The `base` column ran earlier on the quieter `14-17,32-35` pair against an Elasticsearch that
indexed at 288k (8 clients) and 316k (32 clients) there, so compare each column with its own
run: against the Elasticsearch of its run, `base` lost at 1 and 32 clients and on CPU per
document; `r5` wins every row but the final refresh. The same A/B on one pair of CPUs, `r4` →
`r5` (the fast-path and version-map rows below): 8 clients 225k → 293k docs/s, p50 174 → 133
ms, 36.2 → 26.6 µs/doc. Rally's `so` corpus (1M posts, text-heavy), 8 clients: roll `r5`
56.4k docs/s, p50 684 ms, 149 µs/doc against Elasticsearch's 32.0k, 1,015 ms, 191 µs/doc
(`base` lost this track in Rally: 34.2k vs 43.1k docs/s).

Tuning log (each row identical results: unit, oracle and REST-fixture tests, both YAML suites
with 0 regressions, the ES suite also with every bulk through the queued path):

| change | where | before | after |
|---|---|---:|---:|
| BP keeps each term's gain `log2(right) - log2(left)` current instead of computing both logarithms for every posting on every iteration (the same `f32` sums in the same order: a bit-identical doc map, tested against the old algorithm) | `search-codec` `bp.rs` | BP of 913k http_logs docs 3.26 s | 2.73 s |
| natural merges BP-reorder only results of at least 2^18 docs (Lucene's suggested `minNaturalMergeNumDocs`; forced merges still from 2^16): BP plus writing the reordered segment were about half of all merge CPU while indexing, and merges 56% of all CPU (http_logs, 8 clients) | `search-index` `shard/mod.rs` | 8 clients, settled CPU 48.4 µs/doc, 5 merges of 1M docs in 8.4 s | 38.5 µs/doc, merges without BP |
| one-dimensional points of 13–16 bytes (ip) are built from one sort by (value, doc) as integers instead of a median selection per tree level and a sort per leaf over `memcmp`ed slices (same bytes: a 1-d tree is the sorted points cut into leaves) | `search-codec` `points.rs` | `memcmp` from the points builder ~2.8% of bulk CPU | (in the rows below) |
| `_bulk` applies index items prepared ahead with the other items of their shard, the shards in parallel on the pool, as Elasticsearch runs a request's shard-level bulks; deletes, updates and anything not prepared first wait for the queued writes, so each shard sees request order (a 600-item mixed bulk equals the same items sent one at a time, item results and final versions, seq nos and sources) | `search-es` `api/bulk.rs`, `api/document.rs`, `api/bulk_ahead.rs` | 1 client 54.2k docs/s, p50 84.3 ms | 80.7k docs/s, 56.5 ms |
| `_refresh` (and `refresh=true` writes) refresh their shards in parallel instead of one after another | `search-es` `engine/mod.rs`, `write.rs` | final refresh after 1M docs 673 ms | 294 ms |
| the write that crosses the indexing buffer budget hands the buffer's conversion to a thread of its own (writers far over budget still wait: stall control) | `search-index` `shard/mod.rs` | 8 clients p99 364 ms | 239 ms |
| `ip` (from a string) and `match_only_text` take the bulk fast path: every http_logs document used to fall back to the JSON tree walk (`json::parse`, `json::locate`, `Walker`, an `IndexMap` per document) | `search-es` `document/fast.rs` | 8 clients 225k docs/s, 36.2 µs/doc | 293k docs/s, 26.6 µs/doc (with the next row) |
| version-map stripes hash ids with foldhash (randomly seeded per map) instead of SipHash | `search-index` `shard/mod.rs` | SipHash ~1% of bulk CPU | 0 |
| `percolate` verifies each distinct stored query once (stored queries deduplicated by their bytes per segment; a match applies to every document storing it) | `search-es` `search/percolate*.rs` | Rally `percolator_with_content_ignore_me` (2M stored queries, most of them one `match`) 5,903 ms, filter form 4,980 ms | 15.2 ms, 5.6 ms (Elasticsearch 4,618 and 8.6 ms) |

What indexing still spends (8 clients, `r5`): stored-fields zstd at level 3 with a trained
dictionary at every buffer conversion ~10% of all CPU (Elasticsearch's default stored-fields
codec is LZ4; handed to the fetch lane, which is changing that format), the allocator ~9%,
the term hash 2.6%, points 4.6%, the WAL's zstd 3%.

**Memory and cold start** (`r5` unless noted):

| measure | roll | Elasticsearch 9.5.5 |
|---|---:|---:|
| idle node, 10 min, a loaded 200k-doc index: CPU / syscalls / context switches (`perf stat`) | `base`: 58 ms / 4,790 / 2,409 (all from the purge governor's 4 Hz tick); `r5`: 0 ms / 0 / 0 | - |
| sustained load: 12 back-to-back loads of 1M docs with searches running | RSS 375–410 MiB between loads (no upward trend), 961 MiB peak, 384 MiB 30 s after | - |
| wake from object storage: a fresh node (empty cache) on MinIO, 12M http_logs docs (878 MB, 5 shards), launch to first search hit | p50 582 ms, max 650 ms (12 runs); 742–878 MB in the cache at the first hit; next search 13–32 ms | node restart 21 s (round 3) |
| RSS at the end of a Rally race (heaviest track per side) | 0.3–2.0 GiB | 1.9–3.5 GiB |
| `bench-search.sh footprint`: RSS idle node / one loaded 50k-doc index / after idle unload | 24 / 45 / 43 MiB | 2,584 / 2,675 MiB / - |
| `bench-search.sh footprint`: wake after idle unload (local cache) / warm request | 19.7 / 15.0 ms | node restart 30.6 s |
| store bytes per document, force-merged (micro corpus) | 199 (perf-fetch's 2 KiB stored chunks; was 192) | 263 |

The governor now parks once it has collected an idle process's memory (12 s idle) and the
first request wakes it, so an idle node makes no periodic system calls. The wake measurement
runs MinIO on the same host (no network latency): nearly the whole index is downloaded before
the first search answers, so on S3 the wake is bounded by object throughput (about 1.5 GB/s
here); opening shards on their headers and fetching only what the first query reads is the
next step for large indices.

**Rally, the other standard tracks**: superseded by Round 8, which reran `percolator`, `pmc`,
`nested`, `noaa`, `so_vector` and `dense_vector` against all three targets. This round's losses
there (k-NN 4-9x, `noaa` range fields 3.5-12x, nyc_taxis histograms 2.7-5.5x, nested aggregations
and inner hits 1.3-2.6x, the percolator's `ignore_me` 1.5x) went to the query lanes; the
percolator fix is in the table above.

## Final run (end of the phase 3–5 round, 2026-10-26)

The tree at the end of the round (every lane merged, plus the integration fix below), run once
nothing else was changing the code and the host was quiet: 1-minute load 1–3 on 36 threads,
instead of the 5–49 of the earlier runs. Same setup as rounds 2 and 3: both targets pinned to
`14-17,32-35` with `-m 4g`, Rally on `6-9,24-27`, runs interleaved, medians (min–max) over
rounds. roll = `final2`. Raw outputs: `target/bench-search/{micro-final2,rally-http_logs-final,
rally-geonames-final,footprint-final}*`.

On a quiet host the cores sleep between requests, so a sequential client's wall time includes
waking them (on both sides); server CPU per request is the steadier comparison.

**Micro suite** (5 rounds of 200 requests per workload; wall time per request, and server CPU
per request from the containers' cgroups):

| workload | roll wall | Elasticsearch wall | roll CPU | Elasticsearch CPU |
|---|---:|---:|---:|---:|
| bulk 50k docs, 1 client | 0.937 s (0.700-1.048) | 1.988 s (1.825-3.109) | 1.289 s | 3.507 s |
| match | 1.517 ms (0.778-1.650) | 2.465 ms (1.938-5.884) | 1.139 ms | 4.300 ms |
| match_or_2 | 2.139 ms (2.126-2.189) | 3.059 ms (2.694-4.546) | 1.699 ms | 3.614 ms |
| match_or_3 | 2.221 ms (2.097-2.272) | 3.201 ms (3.163-5.117) | 1.777 ms | 4.207 ms |
| match_and_2 | 1.799 ms (1.655-1.875) | 2.748 ms (2.369-4.202) | 1.399 ms | 3.643 ms |
| bool_filter_range | 0.567 ms (0.509-0.587) | 2.312 ms (1.765-3.201) | 0.401 ms | 2.834 ms |
| terms_agg | 0.498 ms (0.369-0.524) | 2.159 ms (1.585-3.607) | 0.347 ms | 2.363 ms |
| date_histogram | 0.499 ms (0.414-0.525) | 2.206 ms (1.766-2.779) | 0.343 ms | 2.579 ms |
| sort_field | 1.745 ms (1.697-1.850) | 2.828 ms (2.663-3.145) | 1.346 ms | 3.275 ms |
| sort_match_all | 1.852 ms (0.668-1.984) | 3.211 ms (3.034-4.030) | 1.441 ms | 3.776 ms |
| range_count | 0.394 ms (0.355-0.452) | 1.831 ms (1.545-2.227) | 0.263 ms | 1.321 ms |
| match_all_count | 0.379 ms (0.290-0.426) | 1.504 ms (1.378-2.081) | 0.249 ms | 1.943 ms |
| terms_agg (no cache) | 1.846 ms (1.789-2.046) | 7.781 ms (7.566-8.102) | 1.505 ms | 10.272 ms |
| date_histogram (no cache) | 2.118 ms (2.024-2.172) | 7.885 ms (7.645-8.548) | 1.744 ms | 8.089 ms |
| range_count (no cache) | 0.483 ms (0.468-0.514) | 1.606 ms (1.071-1.981) | 0.325 ms | 2.141 ms |
| match_all_count (no cache) | 0.299 ms (0.267-0.366) | 1.471 ms (0.931-1.750) | 0.215 ms | 1.069 ms |
| get | 0.365 ms (0.287-0.368) | 1.406 ms (1.103-1.542) | 0.176 ms | 1.303 ms |

roll wins every row: 1.4–4.9x in wall time and 2.1–7.8x in server CPU. Bulk is now 2.1x faster
(it was the thinnest margin in round 2, 2.48 vs 2.80 s), and uncached aggregations 3.7–4.2x.
Queries that fetch hits are where roll's lead is smallest (1.4–1.7x): see "Still open" below.

(This run's Rally tables are superseded by Round 8.)

**Footprint** (`scripts/bench-search.sh footprint`):

| measure | roll | Elasticsearch 9.5.5 |
|---|---:|---:|
| RSS, idle node | 24 MiB | 2,608 MiB |
| RSS, one loaded 50k-doc index | 65 MiB | 2,723 MiB |
| store bytes per document (force-merged) | 192 | 263 |
| data directory bytes per document (incl. WAL, metadata) | 485 | - |
| cold start to first search hit | 26.9 ms (wake after idle unload; warm request 21.6 ms) | 21,166 ms (node restart) |
| RSS after idle unload | 42 MiB | - |

**Integration fix found by this run.** On the quiet host, query rows of the micro suite
came out 0.3–0.6 ms slower than in round 2 while `get` was unchanged. An A/B of the round-2
binary (`r5l`) against later ones (same data, interleaved) placed the change between `r5l` and
`r8e`, and a profile of a `size: 0` search showed `std::thread::available_parallelism` at 28%
of its CPU: the standard library re-reads the cgroup's `cpu.max` and the mount table on every
call, and the search path had come to call it several times per request (shard query phases,
the parallel fetch check, the OpenSearch profile, gzip). It is now looked up once
(`search_index::search::pool::cores()`): server CPU of a `size: 0` search 0.50 → 0.24 ms (round
2: 0.34), of a 10-hit `match` 1.57 → 1.23 ms.

**Still open** (performance): two geonames script scores in this run's Rally races,
`decay_geo_gauss_script_score` (37.1 vs 34.7 ms) and `field_value_script_score` (21.8 vs 20.1);
both lead in Round 8. (Fetching hits decompressed a
whole 16 KiB zstd stored-fields chunk per hit, 36% of a 10-hit `match`'s CPU, and a 10-hit fetch
cost about 0.1 ms more CPU than in round 2: round 6 cut the server CPU of that `match` from 0.78
to 0.43 ms, below round 2's, see "Fetch phase (round 6)".)

## Micro suite (round 1 of the perf lane)

Per request, lower is better (bulk: per 50k-doc load). roll = `r4a` (the tree before this
round's tuning; the tuning below does not touch these paths except bulk merging).

| workload | roll median (min-max) | Elasticsearch median (min-max) | roll p50 / p99 | ES p50 / p99 |
|---|---:|---:|---:|---:|
| bulk 50k docs, 1 client | 2.001 s (1.738-2.442) | 3.202 s (2.310-5.262) | - | - |
| match | 1.142 ms (1.053-1.425) | 2.805 ms (1.888-10.127) | 1.139 / 2.023 | 2.718 / 19.979 |
| match_or_2 | 1.472 ms (1.340-1.866) | 2.858 ms (2.119-7.529) | 1.500 / 2.828 | 2.782 / 15.394 |
| match_or_3 | 1.693 ms (1.568-1.742) | 3.145 ms (2.341-5.762) | 1.680 / 2.436 | 3.168 / 10.768 |
| match_and_2 | 1.183 ms (1.125-1.212) | 2.621 ms (2.034-4.276) | 1.142 / 2.698 | 2.695 / 5.863 |
| bool_filter_range | 0.439 ms (0.402-0.504) | 3.577 ms (1.672-4.096) | 0.433 / 0.714 | 2.764 / 8.707 |
| terms_agg | 0.368 ms (0.366-0.524) | 2.140 ms (1.226-3.442) | 0.389 / 0.646 | 2.121 / 4.760 |
| date_histogram | 0.411 ms (0.395-0.428) | 1.971 ms (1.442-3.164) | 0.404 / 0.632 | 2.007 / 4.431 |
| sort_field | 1.061 ms (1.033-1.159) | 2.773 ms (1.903-3.766) | 1.075 / 1.408 | 2.631 / 6.521 |
| sort_match_all | 1.566 ms (1.498-1.598) | 2.980 ms (2.211-3.420) | 1.533 / 2.574 | 2.876 / 4.867 |
| range_count | 0.343 ms (0.305-0.448) | 1.106 ms (1.084-1.278) | 0.326 / 0.610 | 1.072 / 2.740 |
| match_all_count | 0.311 ms (0.284-0.460) | 1.130 ms (0.893-1.254) | 0.304 / 0.535 | 1.028 / 2.213 |
| terms_agg (no cache) | 3.662 ms (3.596-4.103) | 6.293 ms (6.208-11.541) | 3.961 / 4.918 | 6.409 / 29.141 |
| date_histogram (no cache) | 3.525 ms (3.504-4.002) | 5.446 ms (5.129-7.698) | 3.673 / 4.187 | 5.470 / 14.082 |
| range_count (no cache) | 0.426 ms (0.369-0.696) | 1.241 ms (0.828-2.097) | 0.418 / 0.808 | 1.069 / 4.621 |
| match_all_count (no cache) | 0.292 ms (0.276-0.370) | 1.006 ms (0.628-1.691) | 0.292 / 0.418 | 0.930 / 2.413 |
| get | 0.268 ms (0.258-0.272) | 0.740 ms (0.598-1.471) | 0.262 / 0.398 | 0.709 / 3.870 |

Server CPU per request: roll uses 2.8 s of CPU per 50k-doc bulk load against Elasticsearch's
7.8 s, and 0.15–3.4 ms per query against 2.2–13.3 ms (JIT, GC and background work included on
the JVM side). roll wins every row; the rows it lost in the previous round's ad-hoc run (bulk,
`match` with 2 terms, `sort_field`, `match_all_count` without cache) now win by 1.4–3.5x.

## Round 3 of the perf lane

Same setup as round 2: both targets pinned to `14-17,32-35` with `-m 4g`, Rally on
`6-9,24-27`, two rounds per track. roll = `r9c`, the tree at the end of the round. Its Rally
tables are superseded by Round 8; what the round changed, measured in Rally: geonames `scroll`
went from a 1.5x loss (806 vs 521 ms in `r8e`) to a 1.4x win (502 vs 686 ms): Rally scrolls
with `sort: ["_doc"]`, which now stops each segment once the page is full. On http_logs the two
tasks roll had lost, `sort_keyword_*` (34 vs 5 ms: the sort field is absent from these
documents) and `asc_sort_with_after_timestamp` (11 vs 4.7 ms, 24 vs 4.0 ms force-merged: the
bound lies after every value), went to 3.7 vs 5.8 ms and 1.8 vs 5.5 ms (2.1 vs 4.6 ms
force-merged).

## Round 2 of the perf lane

Targets pinned to the 8 hardware threads `14-17,32-35` (`BENCH_CPUS`), Rally on `6-9,24-27`,
same Docker limits as below. roll = `r5i` (this round's tuning, before the analyzer pool fix
that came after it). Rally geonames 10%: two roll races and three Elasticsearch races; the
Rally table is superseded by Round 8.

Against the previous round's run (`r4g`): Painless `painless_static` /
`painless_dynamic` 440 / 371 ms → 68 / 64 ms (Elasticsearch 66 / 62: even),
`decay_geo_gauss_script_score` 273 → 73 ms (Elasticsearch 58), `field_value_script_score` 66 → 44
ms (38), `expression` 112 → 61 ms (54), `field_value_function_score` 37 → 12.6 ms (Elasticsearch
25: roll 2x faster), `decay_geo_gauss_function_score` 77 → 35 ms (54), `large_terms` 145 → 103 ms
(126: roll ahead), `scroll` 1,463 → 1,234 ms (510: still 2.4x behind, see below). Indexing lost
this run: 48.6k docs/s against Elasticsearch's 89.2k (Elasticsearch ranged 33.7k–93.8k over its
races; last round it measured 51.3k against roll's 49.5k). A profile of the 8-client load found
a quarter of the indexing threads' context switches queued on one lock in every analyzer's chain
pool; with the pool sharded by thread (after this run, `r5l`) the same 8-client geonames load of
1.1M docs (5,000-doc bulks, data directory) went from 52.5k to 64.4k docs/s (median of 3,
interleaved), with server CPU 133 → 128 s per load against Elasticsearch's 85 s: roll still
spends ~50% more CPU per document while indexing, spread over JSON parsing, the document walk,
analysis, the in-memory term hash and segment flushes (no single hot spot left).

`scroll`: the server side of a 1,000-hit continuation page went from 23.6 to 11.8 ms
(Elasticsearch 6.5–11 ms on the same CPUs); the rest of Rally's 2.4x is client time spent on
roll's responses and mimalloc returning freed pages at once (`purge_delay` 0, for idle RSS):
with `ROLL_MI_PURGE_DELAY_MS=100` (a new opt-in) the same scroll used 18% less server CPU.

Micro suite (`r5k`, same pinning, 3 rounds; per request, lower is better):

| workload | roll median (min-max) | Elasticsearch median (min-max) |
|---|---:|---:|
| bulk 50k docs, 1 client | 2.477 s (2.021-2.736) | 2.798 s (2.508-2.948) |
| match | 1.081 ms (1.037-1.386) | 2.268 ms (1.438-2.640) |
| match_or_2 | 1.491 ms (1.363-1.913) | 2.575 ms (1.823-3.246) |
| match_or_3 | 1.887 ms (1.627-2.234) | 2.718 ms (2.438-3.457) |
| match_and_2 | 1.340 ms (1.090-1.415) | 2.482 ms (1.861-2.857) |
| bool_filter_range | 0.612 ms (0.489-0.672) | 2.118 ms (1.067-2.684) |
| terms_agg | 0.590 ms (0.542-0.701) | 1.494 ms (0.968-2.472) |
| date_histogram | 0.567 ms (0.477-0.722) | 1.932 ms (0.934-2.730) |
| sort_field | 1.382 ms (1.084-1.663) | 2.134 ms (1.470-2.959) |
| sort_match_all | 1.814 ms (1.532-1.982) | 2.557 ms (2.204-3.304) |
| range_count | 0.375 ms (0.345-0.593) | 1.023 ms (0.825-1.320) |
| match_all_count | 0.390 ms (0.364-0.505) | 0.970 ms (0.696-1.336) |
| terms_agg (no cache) | 3.816 ms (3.786-4.260) | 6.858 ms (6.237-8.347) |
| date_histogram (no cache) | 3.878 ms (3.544-3.955) | 6.337 ms (5.744-6.910) |
| range_count (no cache) | 0.548 ms (0.429-0.591) | 1.330 ms (0.811-1.913) |
| match_all_count (no cache) | 0.454 ms (0.360-0.503) | 1.113 ms (0.655-1.606) |
| get | 0.312 ms (0.276-0.363) | 0.863 ms (0.773-1.807) |

roll wins every row; bulk is the thinnest (2.48 vs 2.80 s per 50k docs, server CPU 3.1 vs 2.8 s).

## Indexing nyc_taxis (2026-11-13)

`scripts/bench-search.sh ingest --file …/nyc_taxis/documents-2000000.json --body <the track's
mapping, 1 shard> --docs 1000000 --clients 1,8 --rounds 3`: each target in Docker on the same 4
hardware threads (`10,11,28,29`) and 4 GiB, rotating, on a host at load 20-29. Median of 3 (min-max);
CPU per document is the container's CPU time over the documents (then after the refresh settles).
The run before this round's parser change had roll at 60-66k docs/s with 8 clients and 58-65 µs
per document, behind Elasticsearch: nyc_taxis' `scaled_float` fields kept every document off the
direct parser (tuning log).

| clients | target | docs/s | p50 bulk ms | p99 bulk ms | CPU µs/doc |
|---|---|---:|---:|---:|---:|
| 1 | roll | **66,319** (51,465-73,882) | **72.6** | **174.2** | 39.7 (35.5-41.3) |
| 1 | Elasticsearch 9.5.5 | 38,039 (29,139-43,840) | 123.3 | 226.7 | 34.9 (30.3-82.7) |
| 1 | OpenSearch 3.9 | 32,187 (26,741-33,275) | 147.5 | 301.1 | 40.1 (35.0-75.1) |
| 8 | roll | **90,195** (89,109-92,896) | **423.2** | **790.8** | **42.0** (39.9-42.9) |
| 8 | Elasticsearch 9.5.5 | 66,346 (61,663-78,655) | 510.6 | 1,257.9 | 51.6 (47.8-58.7) |
| 8 | OpenSearch 3.9 | 59,610 (49,214-64,886) | 641.4 | 1,200.7 | 62.5 (56.4-75.6) |

### An ECS access log

The same harness on `scripts/bench-search-ecs.py`'s corpus (1M documents, objects up to three
levels deep), at host load 28-36 (wider spreads):

| clients | target | docs/s | p50 bulk ms | p99 bulk ms | CPU µs/doc |
|---|---|---:|---:|---:|---:|
| 1 | roll | **51,478** (46,717-52,096) | **87.0** | **240.9** | 51.8 (49.4-56.4) |
| 1 | Elasticsearch 9.5.5 | 35,118 (32,638-35,277) | 129.2 | 317.6 | **34.6** (32.2-55.5) |
| 1 | OpenSearch 3.9 | 24,342 (22,421-27,141) | 183.5 | 393.7 | 53.8 (42.1-78.8) |
| 8 | roll | **74,523** (61,551-84,847) | **520.7** | **935.1** | **50.9** (45.1-59.1) |
| 8 | Elasticsearch 9.5.5 | 59,031 (51,791-72,111) | 608.5 | 1,434.1 | 57.3 (51.8-63.7) |
| 8 | OpenSearch 3.9 | 41,291 (34,073-44,665) | 921.7 | 1,647.7 | 91.0 (82.9-92.6) |

With one client Elasticsearch spends less CPU per document than roll (it waits on each request
longer); that is the next thing to look at.

## Footprint and cold start

`scripts/bench-search.sh footprint` (r4g, same pinning):

| measure | roll | Elasticsearch 9.5.5 |
|---|---:|---:|
| RSS, idle node | 23 MiB | 2,395 MiB |
| RSS, one loaded 50k-doc index | 42 MiB | 2,438 MiB |
| store bytes per document (force-merged) | 192 | 263 |
| data directory bytes per document (incl. WAL, metadata) | 485 | - |
| cold start to first search hit | 19.8 ms (wake after idle unload) | 35,661 ms (node restart) |
| RSS after idle unload | 40 MiB | - |

The cold-start figures are wall time of a `curl` from the host (process start included; the
same `curl` on the woken cluster took 15.0 ms on this loaded machine), so roll's wake costs
about 5 ms over a warm request. Elasticsearch cannot unload an index; its comparable cold
start is a node start (JVM, cluster state, shard recovery).

## Cold start at size (2026-11-27, item 16)

A one-off harness on lane b (server on CPUs 10,11,28,29; client and MinIO on 12,13,30,31; a
Python probe waits for the port without sending HTTP, then times the first and second request):
1,000,000 nyc_taxis documents (Rally's corpus; 173-177 MB stored, 3 to 10
segments depending on merges) in a `search-dev` whose objects are in MinIO in Docker on the same
host. Then:
- (a) a wake after idle unload, with the local cache;
- (b) a fresh node with an empty data directory, so everything comes from object storage (what a
  takeover on another node, or a replaced node, does).

Each case times the first request after the wake and the one after it, three runs, with the
node's own phase timings (`cluster load phases` at debug: claim, state, open, fix-ups, manifests,
segments, replay, and the MB read from object storage during the wake). Other sessions loaded the
host (1-minute load 32 to 100), so the spreads are wide. MinIO on the same host has far more
bandwidth and less latency than S3, so (b) is a lower bound.

| case | first query | second query | first write |
|---|---:|---:|---:|
| (a) local cache, wake after idle unload | 17.6 / 23.9 / 18.8 ms | 1.6-2.4 ms | 31.8 / 35.5 / 52.5 ms |
| (b) empty local disk, from object storage (7-10 segments) | 245 / 330 / 365 ms | 2.5-5.2 ms | 438 / 458 / 463 ms |
| (b), a later load with 3 segments, quieter host | 180 / 196 / 210 ms | 2.3-7.7 ms | 226 / 297 / 334 ms |

Where (b)'s wake goes: claiming, reading the state, opening the cluster and listing manifests
take about 20 ms together; opening the segments and the indices take the rest. The whole index
arrives before the wake ends.

What limits it: a waking shard waits for what its readers parse at open. On this numeric index
that is mostly every field's doc values (44 MB) and points (45 MB) of the 176 MB; stored fields
(72 MB) and postings were already lazy. Leaving doc values and points for first use isn't enough
on its own: the rest of what the open reads (term dictionaries, metadata, the internal fields'
values, about 4 MB a segment) is spread over every 8 MiB part of every segment, so fetching whole
parts for it fetches the whole file.

Tried, kept out (`feature/search-cold-start-at-size` has them):

- reads someone waits for on a lane of their own: in a unit test a reader's range came after
  0.6 MB of other downloads instead of 8.5 MB, but the wake didn't change;
- smaller parts (1 MiB, 256 KiB): the segments open sooner, the indices later (more round trips);
- doc values and points opened on first use, the ranges readers wait for fetched exactly (64 KiB
  units, nearby ones merged), a 256 KiB first read, and bulk downloads capped at two while a
  cluster wakes. Against the same build without any of it, on the 3-segment load:

  | (b) | before | after |
  |---|---:|---:|
  | first query | 180 / 196 / 210 ms | 160 / 153 / 179 ms (median -18%) |
  | first write | 297 / 226 / 334 ms | 118 / 154 / 196 ms (median -48%) |
  | wake | 176-225 ms | 86-160 ms |
  | MB read during the wake | ~173 | 53-129 |

  The first query, the measure that counts here, came out 18% faster: not enough for the
  correctness work lazy sections need (every query, aggregation and sort loading the doc values
  and points it touches before it runs, with a clean error when a download fails). After a short
  wake the first query still waits about 90 ms for its own ranges once the bulk downloads resume.

## Vector search (2026-11-14)

`scripts/bench-search-vectors.py` generates the corpus, computes the exact answers and drives
the three targets; `scripts/bench-search.sh start` starts them in Docker as for the other
rounds, here with `BENCH_CPUS=10,11,28,29` (2 cores, 4 hardware threads) and `BENCH_MEM=6g`
for each target (4 GiB left Elasticsearch and OpenSearch too little page cache for 1.5 GB of
float vectors beside their 2 GiB heaps). Clients ran on `12,13,30,31`; one target was under load
at a time, every target settled (under 2% of a CPU for 5 s) before the next one was measured,
and search rounds rotated the targets. The host's load average was 20–30 on 36 threads
throughout, so trust server CPU per request over wall time, and differences only where the
spreads (min–max over 3 rounds of 200 queries after 30 warm-up queries) don't overlap.

- **Corpus** (`bench-search-vectors.py gen`, seed 1): 1,000,000 documents with a 384-dim
  `dense_vector` `v`, a keyword `tag` (100 values, uniform), a date `ts` and a three-word text
  `title` drawn from its cluster's topic words. Vectors are a Gaussian mixture of 300 clusters of
  unequal weight, each spread mostly along 16 random directions of its own plus a little
  isotropic noise, normalized and rounded to 4 decimals (2.96 GB of JSON). 200 queries come
  from the same mixture (another seed). The truth is the exact cosine top 100 of every query,
  computed with numpy on the same float32 values the engines parse, for no filter, a 10% filter
  (`terms` on ten `tag` values) and a 1% filter (`term` on one).
- **Queries**, one client, `_source: false`, `k` 10, `num_candidates` 100 (OpenSearch:
  `k` 10, `method_parameters.ef_search` 100): `knn` (the top-level section), `knn` with the 10%
  and the 1% filter, and `rrf` of a `match` on `title` and the same `knn` (Elasticsearch and
  roll: the `rrf` retriever, `rank_window_size` 100; OpenSearch: a `hybrid` query through a
  search pipeline with the `score-ranker-processor` `rrf` technique). Recall@10 is against the
  exact truth (`rrf` has none).
- **Indexing**: all 1M documents in 2,000-doc bulks prepared in memory, 8 clients, then a
  refresh; server CPU per document from the container's cgroup. Then the target settles and the
  searches run on the segments the engine left; then `_forcemerge?max_num_segments=1` (timed),
  and the searches again.
- **Index settings** (one shard, no replicas, `m` 16 and `ef_construction` 100 everywhere):

| config | roll | Elasticsearch 9.5.5 | OpenSearch 3.9.0 (`index.knn: true`, `space_type: cosinesimil`) |
|---|---|---|---|
| default (no `index_options`) | `bbq_hnsw`, `rescore_vector.oversample` 3 (Elasticsearch's default at 384 dims) | the same | `knn_vector`: faiss HNSW, float32 |
| `hnsw` | float HNSW | float HNSW | faiss HNSW, float32 |
| `int8_hnsw` | `int8_hnsw` (confidence interval default), no rescore option | the same | Lucene engine HNSW with its `sq` encoder, `bits` 7 (Lucene's int7) |
| `bbq_hnsw` | = default | = default | `mode: on_disk`, `compression_level: 32x` (not run) |

Roll ran `49178a66c` (plus the sort lane's uncommitted work in the tree) for the three rounds
and `f00ed2095` for the rerun below, release builds. In the `hnsw` and `int8_hnsw` rounds roll's
container ran with `--idle-unload-ms 2000` (left over from the cold-start measurement): an
unloaded shard stops merging, so roll kept 60–64 segments there against 18 in the default
round, which inflates its unmerged filtered-search CPU in those two rounds; the footprint
rows marked † are after an unload.

Reproduce (numpy for `gen`; the rounds above used small driver loops around these commands):

```
python3 scripts/bench-search-vectors.py gen ~/.cache/rsearch/vectors/c1m
python3 scripts/bench-search-vectors.py body es default 384 > body.json     # or os; hnsw, int8_hnsw, bbq_hnsw
BENCH_CPUS=10,11,28,29 BENCH_MEM=6g scripts/bench-search.sh start
python3 scripts/bench-search-vectors.py ingest http://127.0.0.1:19801 ~/.cache/rsearch/vectors/c1m \
  --index vec --body body.json --clients 8 --cgroup /sys/fs/cgroup/system.slice/docker-<id>.scope
python3 scripts/bench-search-vectors.py search http://127.0.0.1:19801 ~/.cache/rsearch/vectors/c1m \
  --index vec --dialect es --kind knn_f10 --cgroup ...                    # knn, knn_f10, knn_f1, rrf
```

In short:

- **Indexing**: with quantized graphs roll indexes fastest and cheapest (`bbq_hnsw` 4,735 docs/s
  at 8 clients against 3,585 and 2,978, 787 µs of CPU per document against 1,088 and 1,109;
  one client 4,574 against 1,776 and 2,869; `int8_hnsw` 10% cheaper again since its graph
  construction prefetches codes). Float HNSW costs roll more CPU than Elasticsearch (1,250
  against 1,174 µs/doc).
- **Search on one segment**: roll uses the least CPU for `knn` (1.8–2.4 ms against 6.1–9.4 for
  Elasticsearch and 3.5–5.3 for OpenSearch) and `rrf` (2.8–3.3 against 8.4–14.1), at equal or
  better recall than Elasticsearch in most rows: roll rescores the whole beam with floats.
  Filtered `knn` was up to 1.4× Elasticsearch's CPU and is now at or below it (change below).
- **Search on the segments indexing left**: roll searched segments one after another, so
  filtered `knn` took 2–3× Elasticsearch's latency there. It now searches them concurrently (one
  thread per physical core): on 16 segments p50 4.3 / 7.0 / 11.7 ms for `knn` / 10% / 1%
  filter against Elasticsearch's 12.9 / 13.4 / 13.9 on its 33, at 5.8 / 11.4 / 18.1 ms of CPU
  against 16.8 / 16.1 / 19.6 ("What changed" below).
- **Footprint**: an idle roll node holds 34 MiB and answers the first `knn` 36 ms after a wake
  (213 ms with the page cache dropped), against 25–29 s for a node start of the others. roll's
  store was 56% larger than Elasticsearch's, all of it vectors kept in `_source`; since roll
  stores `_source` without them (below) it is 1.74 GB against Elasticsearch's 1.71.


### Default index options (roll and Elasticsearch: `bbq_hnsw`; OpenSearch: faiss HNSW float32)

#### Indexing and footprint

| measure | roll | Elasticsearch | OpenSearch |
|---|---:|---:|---:|
| docs/s, 1 client (first 200,000 docs) | 4,574 | 1,776 | 2,869 |
| server CPU µs/doc, 1 client | 675 | 686 | 544 |
| docs/s, 8 clients | 4,735 | 3,585 | 2,978 |
| server CPU µs/doc (load) | 787 | 1,088 | 1,109 |
| merges settling after the load (s) | 25 | 86 | 173 |
| segments after settling | 18 | 33 | 44 |
| peak RSS during ingest (MiB) | 2,316 | 3,675 | 4,674 |
| RSS after ingest (MiB) | 962 | 3,062 | 3,805 |
| RSS after the search rounds (MiB) | 2,181 | 2,827 | 5,420 |
| store bytes, not merged | 2,659,961,089 | 1,697,391,404 | 3,276,053,557 |
| force-merge (s) | 372 | 247 | 585 |
| peak RSS incl. force-merge (MiB) | 5,470 | 5,908 | 6,105 |
| store bytes, force-merged | 2,674,020,066 | 1,709,711,301 | 3,276,936,751 |
| RSS after merged search rounds (MiB) | 1,679 | 2,598 | 4,927 |
| JVM heap used after search rounds (MiB) | – | 866 | 863 |

#### Search, as indexed (not merged)

| query | measure | roll | Elasticsearch | OpenSearch |
|---|---|---:|---:|---:|
| knn | p50 ms | 21.7 (19.0–25.8) | 12.9 (8.4–13.6) | 15.2 (14.2–20.2) |
| knn | p99 ms | 27.8 (25.8–72.5) | 26.9 (21.5–48.3) | 25.7 (23.1–53.7) |
| knn | CPU ms/query | 19.78 (18.32–20.20) | 16.80 (11.54–28.25) | 21.52 (20.19–30.24) |
| knn | recall@10 | 0.988 | 0.843 | 0.988 |
| knn_f10 | p50 ms | 67.4 (62.0–74.3) | 13.4 (11.9–13.9) | 14.5 (13.4–17.2) |
| knn_f10 | p99 ms | 104.0 (77.4–104.7) | 26.2 (24.2–26.2) | 25.8 (20.6–44.0) |
| knn_f10 | CPU ms/query | 61.60 (58.68–68.38) | 16.14 (16.09–34.25) | 16.39 (13.98–33.45) |
| knn_f10 | recall@10 | 1.000 | 0.927 | 0.983 |
| knn_f1 | p50 ms | 41.2 (37.5–45.2) | 13.9 (13.2–15.9) | 102.2 (95.9–102.7) |
| knn_f1 | p99 ms | 62.1 (49.1–65.0) | 31.4 (27.4–46.3) | 249.3 (219.9–497.6) |
| knn_f1 | CPU ms/query | 37.48 (34.53–41.42) | 19.58 (19.13–35.25) | 33.58 (32.94–33.92) |
| knn_f1 | recall@10 | 0.910 | 0.772 | 1.000 |
| rrf | p50 ms | 21.0 (20.7–26.2) | 14.6 (12.3–17.5) | 21.8 (18.5–26.2) |
| rrf | p99 ms | 29.2 (28.1–40.0) | 25.4 (23.4–35.7) | 39.7 (29.6–51.2) |
| rrf | CPU ms/query | 19.36 (19.28–22.07) | 20.71 (18.80–41.89) | 24.80 (22.33–29.31) |

#### Search, force-merged to one segment

| query | measure | roll | Elasticsearch | OpenSearch |
|---|---|---:|---:|---:|
| knn | p50 ms | 2.5 (2.0–3.9) | 9.6 (4.4–10.9) | 4.5 (4.3–4.9) |
| knn | p99 ms | 4.8 (4.6–16.1) | 31.5 (13.4–51.2) | 10.5 (8.6–11.6) |
| knn | CPU ms/query | 1.89 (1.70–3.62) | 6.08 (5.70–7.35) | 4.94 (4.69–6.93) |
| knn | recall@10 | 0.824 | 0.757 | 0.919 |
| knn_f10 | p50 ms | 8.5 (6.6–8.8) | 5.0 (4.8–5.9) | 4.9 (4.7–5.0) |
| knn_f10 | p99 ms | 15.3 (15.2–15.8) | 14.5 (12.3–16.6) | 9.3 (8.0–13.8) |
| knn_f10 | CPU ms/query | 7.28 (6.79–8.10) | 5.29 (5.13–8.36) | 5.49 (4.57–8.28) |
| knn_f10 | recall@10 | 0.855 | 0.757 | 0.922 |
| knn_f1 | p50 ms | 9.2 (9.2–9.8) | 7.3 (7.0–8.3) | 5.3 (5.0–5.5) |
| knn_f1 | p99 ms | 16.6 (13.6–17.9) | 14.9 (12.0–15.7) | 15.1 (11.5–356.8) |
| knn_f1 | CPU ms/query | 8.11 (7.72–8.63) | 8.37 (6.59–10.62) | 6.73 (6.62–16.03) |
| knn_f1 | recall@10 | 0.686 | 0.788 | 0.806 |
| rrf | p50 ms | 3.8 (3.6–4.0) | 6.8 (6.5–6.9) | 6.0 (5.9–6.3) |
| rrf | p99 ms | 7.4 (7.1–9.6) | 14.0 (11.3–20.1) | 13.6 (11.9–13.8) |
| rrf | CPU ms/query | 3.18 (3.09–3.34) | 13.75 (9.62–16.22) | 8.25 (6.72–8.60) |

### `int8_hnsw` (OpenSearch: Lucene HNSW, `sq` 7 bits)
#### Indexing and footprint

| measure | roll | Elasticsearch | OpenSearch |
|---|---:|---:|---:|
| docs/s, 8 clients | 5,286 | 3,662 | 2,076 |
| server CPU µs/doc (load) | 718 | 1,072 | 1,891 |
| merges settling after the load (s) | 20 | 51 | 51 |
| segments after settling | 64 | 47 | 50 |
| peak RSS during ingest (MiB) | 2,918 | 3,953 | 5,766 |
| RSS after ingest (MiB) | 182 † | 2,843 | 2,522 |
| RSS after the search rounds (MiB) | 102 † | 3,050 | 2,968 |
| store bytes, not merged | 2,984,768,319 | 3,276,405,727 | 3,085,448,743 |
| force-merge (s) | 137 | 256 | 445 |
| peak RSS incl. force-merge (MiB) | 4,709 | 4,533 | 5,766 |
| store bytes, force-merged | 2,998,686,635 | 2,047,669,403 | 2,032,157,748 |
| RSS after merged search rounds (MiB) | 84 † | 3,015 | 2,926 |
| JVM heap used after search rounds (MiB) | – | 1,093 | 957 |

#### Search, as indexed (not merged)

| query | measure | roll | Elasticsearch | OpenSearch |
|---|---|---:|---:|---:|
| knn | p50 ms | 6.6 (5.4–24.2) | 6.9 (6.9–15.0) | 7.3 (7.2–19.2) |
| knn | p99 ms | 12.5 (9.1–54.9) | 13.1 (9.0–33.7) | 16.2 (11.8–193.6) |
| knn | CPU ms/query | 5.63 (4.95–79.76) | 17.49 (13.12–39.45) | 16.15 (14.28–28.90) |
| knn | recall@10 | 0.993 | 0.959 | 0.259 |
| knn_f10 | p50 ms | 23.6 (19.6–81.5) | 8.2 (8.1–10.9) | 15.7 (14.1–23.6) |
| knn_f10 | p99 ms | 39.2 (34.6–176.9) | 17.9 (15.8–29.1) | 30.9 (30.5–87.4) |
| knn_f10 | CPU ms/query | 22.93 (21.47–295.91) | 21.05 (19.41–37.36) | 46.02 (41.88–66.75) |
| knn_f10 | recall@10 | 0.998 | 0.951 | 0.466 |
| knn_f1 | p50 ms | 24.4 (23.9–37.4) | 9.3 (9.3–12.3) | 11.3 (10.3–12.8) |
| knn_f1 | p99 ms | 47.7 (43.2–80.2) | 20.4 (15.1–20.4) | 20.1 (19.3–24.4) |
| knn_f1 | CPU ms/query | 26.84 (26.39–112.84) | 21.64 (18.00–36.94) | 23.35 (22.86–28.91) |
| knn_f1 | recall@10 | 0.946 | 0.823 | 0.774 |
| rrf | p50 ms | 7.0 (6.2–24.9) | 9.8 (9.7–12.8) | 9.6 (9.1–10.4) |
| rrf | p99 ms | 11.4 (11.3–51.6) | 27.7 (17.8–37.3) | 14.9 (14.6–22.1) |
| rrf | CPU ms/query | 6.40 (5.98–62.00) | 22.82 (20.29–43.99) | 18.89 (18.68–25.98) |

#### Search, force-merged to one segment

| query | measure | roll | Elasticsearch | OpenSearch |
|---|---|---:|---:|---:|
| knn | p50 ms | 2.5 (2.4–3.7) | 5.3 (4.7–5.6) | 4.9 (4.9–9.3) |
| knn | p99 ms | 4.9 (4.6–66.8) | 8.7 (8.2–9.7) | 10.9 (8.2–21.9) |
| knn | CPU ms/query | 2.04 (1.85–3.71) | 6.27 (5.36–8.04) | 5.34 (4.86–7.12) |
| knn | recall@10 | 0.942 | 0.924 | 0.719 |
| knn_f10 | p50 ms | 5.8 (5.6–5.8) | 5.5 (5.5–5.8) | 8.6 (8.2–9.1) |
| knn_f10 | p99 ms | 13.7 (12.4–13.9) | 12.6 (10.9–14.5) | 16.1 (15.9–19.3) |
| knn_f10 | CPU ms/query | 5.56 (5.50–5.77) | 6.70 (5.04–8.58) | 11.25 (10.01–11.64) |
| knn_f10 | recall@10 | 0.908 | 0.871 | 0.829 |
| knn_f1 | p50 ms | 6.0 (5.9–6.1) | 8.3 (8.2–8.5) | 22.8 (22.5–23.2) |
| knn_f1 | p99 ms | 14.2 (12.5–15.2) | 12.1 (11.4–12.7) | 40.7 (40.0–66.9) |
| knn_f1 | CPU ms/query | 6.03 (5.68–6.03) | 8.97 (8.88–10.76) | 24.88 (22.57–29.21) |
| knn_f1 | recall@10 | 0.822 | 0.874 | 0.920 |
| rrf | p50 ms | 3.3 (3.0–3.6) | 7.3 (7.1–7.8) | 6.5 (6.1–7.3) |
| rrf | p99 ms | 7.0 (6.2–7.0) | 13.2 (12.8–13.4) | 12.0 (10.7–17.4) |
| rrf | CPU ms/query | 2.77 (2.72–3.02) | 14.11 (10.49–14.15) | 8.79 (8.04–9.38) |

OpenSearch's Lucene-engine rows (recall 0.26–0.47 before the merge) look like it took `k` as the
candidate count and ignored `method_parameters.ef_search`; they are as measured.

### `hnsw` (float32 everywhere)

#### Indexing and footprint

| measure | roll | Elasticsearch | OpenSearch |
|---|---:|---:|---:|
| docs/s, 8 clients | 3,104 | 3,312 | 3,007 |
| server CPU µs/doc (load) | 1,250 | 1,174 | 1,074 |
| merges settling after the load (s) | 40 | 97 | 173 |
| segments after settling | 60 | 30 | 46 |
| peak RSS during ingest (MiB) | 4,709 | 4,533 | 5,766 |
| RSS after ingest (MiB) | 427 † | 2,971 | 3,358 |
| RSS after the search rounds (MiB) | 55 † | 3,612 | 6,031 |
| store bytes, not merged | 2,593,431,615 | 1,635,510,662 | 3,275,795,512 |
| force-merge (s) | 667 | 463 | 612 |
| peak RSS incl. force-merge (MiB) | 5,288 | 5,319 | 6,045 |
| store bytes, force-merged | 2,610,193,618 | 1,647,653,338 | 3,276,890,045 |
| RSS after merged search rounds (MiB) | 38 † | 3,797 | 5,385 |
| JVM heap used after search rounds (MiB) | – | 1,196 | 296 |

#### Search, as indexed (not merged)

| query | measure | roll | Elasticsearch | OpenSearch |
|---|---|---:|---:|---:|
| knn | p50 ms | 9.2 (9.2–48.4) | 6.0 (5.5–34.4) | 10.6 (10.2–11.5) |
| knn | p99 ms | 16.9 (15.7–101.4) | 14.0 (11.4–107.3) | 17.5 (16.8–23.8) |
| knn | CPU ms/query | 9.35 (8.95–198.88) | 9.51 (9.34–34.02) | 17.74 (17.60–22.36) |
| knn | recall@10 | 1.000 | 0.986 | 0.991 |
| knn_f10 | p50 ms | 28.3 (27.0–93.1) | 7.6 (7.6–11.8) | 15.6 (14.4–16.2) |
| knn_f10 | p99 ms | 44.9 (41.0–197.3) | 19.0 (15.6–280.6) | 27.6 (22.9–28.7) |
| knn_f10 | CPU ms/query | 29.18 (27.59–389.94) | 14.57 (12.85–24.11) | 18.87 (15.18–22.48) |
| knn_f10 | recall@10 | 1.000 | 0.961 | 0.988 |
| knn_f1 | p50 ms | 29.9 (29.8–49.5) | 9.3 (8.1–15.7) | 47.0 (40.2–51.6) |
| knn_f1 | p99 ms | 49.1 (49.0–99.9) | 18.7 (14.6–49.4) | 106.2 (94.7–181.0) |
| knn_f1 | CPU ms/query | 31.75 (31.73–167.63) | 18.96 (16.48–24.35) | 17.36 (16.57–18.39) |
| knn_f1 | recall@10 | 0.960 | 0.796 | 1.000 |
| rrf | p50 ms | 9.8 (9.7–39.5) | 8.5 (7.9–10.1) | 13.8 (12.4–13.9) |
| rrf | p99 ms | 16.8 (16.0–100.8) | 21.1 (19.9–28.6) | 24.2 (23.1–25.6) |
| rrf | CPU ms/query | 9.53 (9.49–151.34) | 16.72 (15.61–18.28) | 22.57 (18.88–25.18) |

#### Search, force-merged to one segment

| query | measure | roll | Elasticsearch | OpenSearch |
|---|---|---:|---:|---:|
| knn | p50 ms | 3.0 (2.8–3.9) | 5.1 (4.2–78.2) | 3.7 (3.6–4.5) |
| knn | p99 ms | 7.7 (5.2–11.1) | 157.8 (130.8–206.4) | 8.0 (6.9–9.4) |
| knn | CPU ms/query | 2.44 (2.36–3.19) | 9.35 (4.98–16.88) | 3.52 (3.50–4.14) |
| knn | recall@10 | 0.953 | 0.939 | 0.948 |
| knn_f10 | p50 ms | 8.0 (7.2–8.8) | 4.9 (4.9–19.7) | 4.2 (4.1–4.2) |
| knn_f10 | p99 ms | 13.8 (13.6–17.7) | 12.3 (8.0–49.3) | 8.0 (7.6–9.9) |
| knn_f10 | CPU ms/query | 7.08 (6.99–7.79) | 4.12 (3.97–11.28) | 3.83 (3.23–5.08) |
| knn_f10 | recall@10 | 0.942 | 0.826 | 0.940 |
| knn_f1 | p50 ms | 8.1 (6.7–8.9) | 7.9 (7.9–10.2) | 4.8 (4.5–5.2) |
| knn_f1 | p99 ms | 14.8 (14.1–20.8) | 33.4 (12.7–376.9) | 12.4 (10.6–511.7) |
| knn_f1 | CPU ms/query | 7.61 (7.23–7.92) | 9.03 (8.52–16.56) | 6.33 (6.11–15.76) |
| knn_f1 | recall@10 | 0.851 | 0.897 | 0.831 |
| rrf | p50 ms | 3.8 (3.8–4.1) | 6.9 (6.3–7.0) | 5.6 (5.3–6.4) |
| rrf | p99 ms | 7.9 (7.2–8.7) | 10.9 (9.9–12.3) | 9.7 (8.9–13.0) |
| rrf | CPU ms/query | 3.33 (3.29–3.47) | 8.38 (8.21–8.64) | 5.25 (4.74–5.47) |

### Cold start

The default (`bbq_hnsw`) index force-merged. roll: the container restarted on the same data
directory with `--idle-unload-ms 2000`; each sample waits 4 s (the cluster unloads), then times
the first `knn` (the wake included) and a second one, `curl` wall time from the host, five
samples each with the data directory in the page cache and with it dropped first
(`posix_fadvise(DONTNEED)` on every file). Elasticsearch and OpenSearch cannot unload an index;
their cold start is a node restart until the first `knn` answers (two samples each).

| | roll, page cache warm | roll, page cache dropped | Elasticsearch (node restart) | OpenSearch (node restart) |
|---|---:|---:|---:|---:|
| first `knn` answer (ms) | 36 (22–194) | 213 (190–229) | 29,214 (28,962–29,214) | 25,133 (24,416–25,133) |
| second `knn` (ms) | 19 (11–106) | 99 (88–107) | 84–204 | 34–36 |
| RSS before the query (MiB) | 34 (unloaded) | 34 (unloaded) | – | – |
| RSS after both queries (MiB) | 118 | 119 | 2,520 (heap 216) | 4,134 (heap 248) |

A woken roll cluster maps its segments and faults in only what the query reads: 118 MiB after
two queries over a 2.7 GB index. With the page cache dropped the first query reads from the
(shared, busy) RAID: about 180 ms of random 4 KiB faults in the codes, the graph and the 100
float vectors it rescores, which is still two orders of magnitude below a node start.

### Footprint, in short

- **RSS.** Loaded and searched, roll's process holds 1.7–2.2 GiB in the default round, almost
  all of it file pages of its mapped segments (a woken node that has answered queries holds 13
  MiB of anonymous memory; right after a bulk load, segments not yet flushed are on the heap); Elasticsearch 2.6–3.1 GiB and OpenSearch 3.8–6.0 GiB, with 0.9–1.6 GiB of heap
  in use. Idle, roll unloads: 34 MiB. A force-merge of the 1M vectors peaks at 880 MiB of
  anonymous memory in roll (`RssAnon` sampled every 0.5 s on a native instance; the 5.3 GiB
  `VmHWM` above is mostly the mapped inputs, the spilled raw vectors and the output in the
  page cache).
- **Store.** In these rounds roll's index was 2.66–2.67 GB against Elasticsearch's 1.70 GB and
  OpenSearch's 3.28 GB (default config). The difference to Elasticsearch was the vectors kept
  in roll's stored `_source`: Elasticsearch 9 takes them out of `_source` at index time
  (`index.mapping.exclude_source_vectors`) and rebuilds them from the vector field when asked;
  roll stored them and hid them at fetch. They cost 967 bytes per document zstd-compressed
  (20,000 documents in 16 KiB chunks: 980 bytes per document with the vector, 13 without),
  0.97 GB here. roll now does as Elasticsearch does: 1.74 GB force-merged ("Storing vectors
  once" below). In object storage (the data directory's `objects/`) the bytes are the same plus
  segments that merges replaced, which the collector keeps for its one-hour grace period.

### What changed

| change | where | before | after |
|---|---|---:|---:|
| filtered k-NN reads its filter as a bitset over ordinals (`VectorsReader::ord_filter`): the filter's cardinality is a popcount of its words (was a cursor over every vector of the segment), and the graph search tests it inline (was a `dyn` closure per neighbor mapping the ordinal to a doc and checking live docs and the filter); bridges' adjacency rows are prefetched while the candidate's own neighbors are sorted out, and queued in a plain vector (was a `VecDeque`, whose `push_back` didn't inline). Hits and scores identical (all 600 responses compared byte for byte) | `search-codec` `vectors/mod.rs`, `vectors/hnsw.rs`; `search-index` `query/knn.rs` | 24 segments, server CPU per query, in two steps: the bitset, 10% filter 33.4 (32.6–33.6) ms and 1% filter 36.2 (34.6–37.1); then the prefetch and the queue, 23.8 (23.7–25.6) and 27.7 (27.7–30.1). One segment, release builds of the start and the end: 9.0 (8.7–12.7), 9.2 (9.1–9.7) | 26.2 (25.9–27.6) and 30.2 (30.1–31.3); then 22.9 (22.1–23.7) and 25.4 (25.2–26.8). One segment: 3.4 (3.4–3.6), 4.5 (4.4–4.6) |
| a `knn` searches its segments concurrently on the search pool, one task per segment (Lucene's `AbstractKnnVectorQuery` hands each leaf to the executor), largest first, with one thread per physical core of the process's CPUs: filters and parents are resolved on the request's thread, each segment's hits are a serial search's, and the merge breaks ties by doc as before. Hits and scores identical (every response of 3 rounds compared) | `search-index` `query/knn.rs`, `search/pool.rs` (`physical_cores`) | 16 segments, p50 ms: `knn` 5.45 (5.34–5.48), 10% filter 10.83 (10.60–11.19), 1% filter 13.93 (13.70–14.03); CPU ms 4.94, 11.05, 14.48 | 4.32 (4.32–4.55), 7.03 (6.77–7.57), 11.73 (8.84–12.03); CPU 5.75, 11.39, 18.14 |
| HNSW construction prefetches the scalar-quantized codes of each step's unvisited neighbors before scoring them, as search does (graphs identical, checked by hash) | `search-codec` `vectors/hnsw.rs`, `vectors/mod.rs` | `int8_hnsw`, 300k docs at 8 clients: 676 (630–727) µs CPU/doc with merges, 566–637 during the load, 6.1–6.9k docs/s; one thread, 50k graph: 196–252 µs/vector | 608 (590–624), 527–538, 7.2–7.4k; 153–187 (−17 to −26% in each of 7 rounds) |

The concurrent-segments row: the Docker harness above (server `10,11,28,29`, 6 GiB, client
`12,13,30,31`, cgroup CPU), release builds of `0f9cd3b88` and `66d16fce6` alternated over one
data directory (1M default-config docs at 8 clients, settled at 16 segments), 3 rounds of 200
queries after 30 warm-up, median (min–max). With every hyperthread (3 helpers on 4 CPUs) the
same change gave p50 3.9 / 5.9 / 7.9 ms but CPU 7.3 / 14.9 / 21.4: siblings share a core, so
the second thread on one adds CPU time, not speed. The prefetch row: release builds of
`66d16fce6` and `8b2276c07`, a fresh index per round, CPU over the load and the merges until
the container settled; the one-thread numbers come from `search-codec`'s ignored
`bench_build_graph` test on the corpus's first 50k vectors (same graph hash in every variant).

The bitset row's unmerged numbers are interleaved A/B runs of two builds on a native `search-dev` over the
same data directory (CPUs `0-5,18-23`, measured from `/proc/<pid>/stat`), so they are lower
than the Docker rows above; plain `knn` stayed at 2.0 ms on one segment.

Rerun in the Docker harness with `f00ed2095` (roll only, a fresh index of the same corpus, so
the graph differs: HNSW construction runs on several threads and isn't deterministic, and recall
moves both ways with it). Server CPU ms per query, median (min–max) of 3 rounds; Elasticsearch's
column repeats the default round above:

| query | segments | roll `49178a66c` | roll `f00ed2095` | Elasticsearch |
|---|---|---:|---:|---:|
| knn | 18 / 17 / 13 | 19.78 (18.32–20.20) | 16.59 (14.77–17.87) | 16.80 (11.54–28.25) |
| knn_f10 | 18 / 17 / 13 | 61.60 (58.68–68.38) | 41.13 (40.74–44.41) | 16.14 (16.09–34.25) |
| knn_f1 | 18 / 17 / 13 | 37.48 (34.53–41.42) | 24.36 (22.48–24.47) | 19.58 (19.13–35.25) |
| knn | 1 | 1.89 (1.70–3.62) | 1.83 (1.83–2.47) | 6.08 (5.70–7.35) |
| knn_f10 | 1 | 7.28 (6.79–8.10) | 2.98 (2.80–3.00) | 5.29 (5.13–8.36) |
| knn_f1 | 1 | 8.11 (7.72–8.63) | 4.03 (4.02–4.18) | 8.37 (6.59–10.62) |

(Recall@10 of the rerun: 0.995 / 0.998 / 0.888 not merged, 0.866 / 0.880 / 0.720 merged. Its
8-client load ran at 4,162 docs/s and 898 µs/doc against 4,735 and 787 in the first round; the
change touches no indexing code, and the lane's host load drifted between the two.)

### Storing vectors once (`_source` without them)

roll now stores `_source` without the values of indexed `dense_vector` fields outside `nested`
objects when `index.mapping.exclude_source_vectors` is true (Elasticsearch 9's default), and
patches them back from the vector field for the readers that need them, as Elasticsearch does
(`search-es` `engine/source_vectors.rs`): gets (realtime from the indexing buffer too),
`_update`, update by query, reindex, hits that show vectors or read them for `fields`, script
fields' `params._source`, `top_hits` and `inner_hits`, the knn `lookup` builder, and the
copies resize and snapshot restore make. Values print as Elasticsearch's: at the end of their
object (an array of objects: in its first object), a `cosine` field's floats normalized and
multiplied back by their magnitude, `bfloat16` rounded, `sparse_vector` features sorted and as
their postings keep them (checked against Elasticsearch 9.5.5 on 1,400 random cosine vectors of
3 to 384 dims, all identical; `tests/fixtures/docs/source_vectors.json`). Documents written
before keep their vectors in the stored source and read as before.

The same harness as the rounds above (one `search-dev` container on `10,11,28,29`, 6 GiB,
clients on `12,13,30,31`), roll only, default config: release builds of `370d29a04` (before)
and the same tree with only this change (after), each a fresh 1M load at 8 clients, settled,
force-merged to one segment. Fetch: `knn` (k 10, `num_candidates` 100) on the merged index,
200 queries after 30 warm-up queries, 3 rounds alternating the two builds; server CPU ms per
query, min–max:

| measure | before | after |
|---|---:|---:|
| store bytes, not merged | 2,670,866,087 | 1,724,865,995 |
| store bytes, force-merged | 2,673,566,106 | 1,740,417,321 (Elasticsearch: 1,709,711,301) |
| data directory (with objects merges replaced) | 13.3 GB | 10.1 GB |
| 1M docs at 8 clients: docs/s, CPU µs/doc | 4,026, 926.5 | 5,496, 703.2 |
| 200k docs at 8 clients, 2 runs: CPU µs/doc | 657.3, 642.3 | 660.9, 544.0 |
| force-merge: s, CPU s | 112, 213 | 105, 311 |
| fetch, `_source: false` | 2.04–2.34 | 2.13–2.70 |
| fetch, `_source` (vectors left out) | 7.42–8.70 | 1.92–2.11 |
| fetch, `exclude_vectors: false` (vectors shown) | 12.21–15.60 | 8.48–8.98 |

Indexing costs no more (a stored source a third the size, less to compress and merge; the
1M load was faster, the 200k runs overlap). Fetching `_source` got cheaper both ways: with
vectors hidden there are no 384 numbers to parse and drop per hit, and with vectors shown each
float is converted to its printed form once (the first version of the change converted it three
times and cost 12.5–16.9 ms there against 9.3–10.0 before; fixed before landing). The host was
busier during the fetch rounds than in the earlier ones, so compare the columns, not the rows
above. Recall@10 was 0.825 before and 0.863 after on the merged index: HNSW construction isn't
deterministic, the graph differs between loads.

### Measured, not adopted

| idea | result |
|---|---|
| Lucene's own filtered-search bookkeeping: mark every rejected neighbor visited when first seen and cap two-hop exploration at `m · 2 · multiplier` (roll explores up to twice that and lets a rejected node be reached again) | 24 segments: 10% filter 35 → 19.5 ms CPU, 1% filter 37.5 → 30.5, but recall 0.995 → 0.970 and 0.874 → 0.803 (23% fewer vectors scored). Still above Elasticsearch's 0.927 and 0.772, but lower recall at the same settings: not adopted |
| `MADV_RANDOM` on every mapped segment file (no readahead on faults) | page cache dropped, one segment: first `knn` after a wake 274–359 ms against 296–326 (no change), file RSS after three queries 55 MiB against 124, but a cold `match` query 157–197 ms against 85–137: not adopted. Advising only the vector sections would keep the RSS half without hurting text queries; it isn't worth it while RSS is page cache the kernel reclaims |
| rescore only the best `k · oversample` of each segment's beam with floats, as Elasticsearch does (roll rescores the whole beam of 100) | first measured as 30 rescored (CPU 4.2 → 2.1 ms, recall 0.856 → 0.427), but that run rescored 10: roll never applies the mapping's `index_options.rescore_vector.oversample` (3 by default for `bbq_hnsw`; Elasticsearch uses it when a query has no `rescore_vector`), so `k` stayed 10. Remeasured (one segment, 1M, 2 graphs each): rescoring 10, 50 or all 100 of the beam costs 2.0, 2.2–2.5 and 2.2–2.4 ms CPU: the float reads no longer matter for CPU, only for resident pages. Recall below |
| Elasticsearch's optimized scalar quantization for the one-bit records and the 4-bit query (per-vector intervals from a Lloyd-Max start, refined in closed form under the anisotropic loss with λ 0.1, Guo et al. 2020; same record layout) instead of a 2-means split and a min–max query | a better estimator: brute force over 1M, the true top 10 inside the top 30 by estimate 0.800 → 0.877, inside the top 100 0.971 → 0.995; on one graph searched with each (1M, built from exact distances) recall@10 with 30 rescored 0.616 → 0.681, all 100 0.743 → 0.771, 10% filter 0.768 → 0.762. But at roll's default (the whole beam rescored) the end result is mixed: 1M graphs built from each estimator, all 100 rescored, unfiltered 0.913 → 0.917, 10% filter 0.903 → 0.884 (lower in all three 1M comparisons, also the two Docker rounds: 0.883 → 0.852 and 0.884 → 0.877), 1% 0.723 → 0.731; on three 200k subsets 0.992 → 0.991. Rescoring 50 with it gives 0.984 against 0.992 for all 100 with the 2-means records. Not adopted (code on `wip/search-vectors2`): it pays only together with a narrower rescore, which saves no CPU now, and its graphs lose filtered recall at 1M |
| AVX-512 distance kernels (float `dot`/`l2sq` in the AVX2 kernels' exact summation order, so scores stay bit-identical, at half the instructions; VNNI `vpdpbusd` for the int8/int4 codes) | one-thread graph construction of 50k vectors, against AVX2 in the same round: float 1.12–1.22× the time (3 of 3 rounds), int8 1.04–1.15×. This Xeon (W-2295, Cascade Lake) lowers its clock for 512-bit work, and construction interleaves short kernels with scalar heap work; a cold 384-dim `dot` alone ran 310–434 ns against 420. Not adopted; CPUs without that penalty (Ice Lake and later, Zen 4) would need their own measurement |
| prefetch float vectors (all of each, or their first 2 or 4 cache lines) and one-bit records during HNSW construction | float 0.87–1.10×, 1.01–1.05×, 0.93–1.29× the time of no prefetch over 4 rounds; one-bit 0.89–1.11×: no consistent gain (only scalar codes kept it, above). `dot_f32` is 60% of a float ingest's CPU (perf, 200k docs), stalled on memory |

### Where roll still loses

- **Store bytes**: no longer: 1.74 GB against Elasticsearch's 1.71 since `_source` is stored
  without its vectors ("Storing vectors once"). Still kept in `_source`: vectors inside `nested`
  objects and `sparse_vector` values (Elasticsearch rebuilds those from the nested documents and
  the feature postings).
- **Float HNSW indexing**: 1,250 µs of CPU per document against Elasticsearch's 1,174 (3,104 vs
  3,312 docs/s); with quantized graphs roll is ahead (bbq 787 vs 1,088, int8 718 vs 1,072 and
  10% less since). 60% of it is `dot_f32` waiting on memory; AVX-512 kernels and prefetching
  measured slower or no better on this Cascade Lake (rows above).
- **Rescoring fewer candidates**: roll rescores the whole beam where Elasticsearch rescores
  `k · oversample`. Optimized scalar quantization ranks better but didn't keep recall at
  roll's default (rows above), and roll doesn't apply a mapping's default `rescore_vector`
  (no difference to hits while it rescores everything).
- **CPU on many segments**: searching segments concurrently costs 3–25% more CPU per query
  than one after another (16 segments, 2 cores), for 20–35% lower latency.

## Tuning log

Each change keeps results identical (unit/oracle tests, both YAML suites with 0 regressions).
Numbers: geonames subset (1.1M docs, 5 shards, force-merged), server CPU time per request
(wall time where noted), old and new binary loaded alike and measured interleaved.

| change | where | before | after |
|---|---|---:|---:|
| Painless doc-value accessors build their Java stack-trace frames only when they fail (they were `format!`ted on every `doc[...]` read) | `search-painless` `es/doc.rs` | `painless_dynamic` wall 659 ms, `painless_static` 640 ms | 397 ms, 464 ms |
| `def` member reads (`doc.location.lon`) cache the resolved getter per (class, name) instead of formatting `get<Name>` and hashing two lookups per document | `search-painless` `dynamic.rs`, `vm.rs` | `painless_dynamic` 1,836 ms, `painless_static` 2,430 ms | 1,318 ms, 1,697 ms |
| `terms` (TermInSet) lookups walk the dictionary with one forward cursor (`TermsReader::sorted_lookup`): sorted terms reuse the block, its header and the scan position instead of a floor search and a block rescan per term | `search-codec` `terms.rs`, `search-index` `query/multiterm.rs` | `large_terms` (45,586 terms) 930 ms (wall 290) | 265 ms (wall 115) |
| scroll continuation pages reuse the first page's exact total (Elasticsearch's `ScrollContext.totalHits`) instead of counting every match again, so collection stops once the page is full | `search-es` `search/contexts.rs` | `scroll` (25 pages of 1,000) wall 1,730 ms | 960 ms |
| the fetch phase keeps one stored-fields reader per segment: each hit used to open a fresh reader and decompress its whole 16 KiB chunk (up to 128 docs) again | `search-index` `SegmentCore::stored_document` | (with the above) zstd was 22% of scroll CPU | 1.4% |
| `_source` moves into the hit instead of being cloned when no `fields` option reads it again | `search-es` `search/hits.rs` | `Value::clone` 6% of scroll CPU | 0 |
| one-numeric-key sorts with `search_after` take the fast path too: a doc worse than the queue's bottom costs one value read and one comparison | `search-index` `collector/top_field.rs` | `asc_sort_with_after_geonameid` 14.8 ms, `desc_…` 33 ms | 12.1 ms, 30 ms |
| merges BP-reorder only segments of at least 65,536 docs (Lucene's `BPReorderingMergePolicy` default) instead of 16,384: while indexing, BP was 42% of merge CPU and merges 31% of all CPU, every merge level reordering the same docs again | `search-index` `shard/mod.rs` | see Rally `index-append` | |
| `_source` stored without indexed vectors (`index.mapping.exclude_source_vectors`), patched back from the vector field where a reader needs them; a hit converts each shown float once (vector search corpus, 1M × 384, "Storing vectors once") | `search-es` `engine/source_vectors.rs`, `search/hits.rs`, `write.rs`; `search-index` `Shard::get_with_vectors` | store 2.67 GB force-merged; fetch CPU 7.4–8.7 ms (vectors hidden), 12.2–15.6 (shown) | 1.74 GB; 1.9–2.1 ms, 8.5–9.0 |


Round 2 of this lane (geonames subset as above, roll pinned to the 8 hardware threads
`14-17,32-35` with an Elasticsearch 9.5.5 container on the same CPUs; old and new binary
loaded alike, measured interleaved; server CPU time per request, wall time where noted;
`r4h` is the tree at the start of the round):

| change | where | before | after |
|---|---|---:|---:|
| `function_score` and `script_score` score a block of the inner query's matches at a time: the inner scorer fills a batch, each function decodes the block's doc values in one batch (a contiguous run of a dense field decodes sequentially), the score mode and boost mode are chosen once per block, and logarithm modifiers reuse the previous doc's result for an equal input; a doc whose function fails is handed to the collector with a lazy score, so the per-doc path raises the exact error | `search-index` `query/function_score.rs` (`FsBulkScorer`, `SsBulkScorer`, `LeafScoreScript::score_block`) | `field_value_function_score` 95 ms (wall 22), `decay_geo_gauss_function_score` 187 ms | 30 ms (wall 7–10), 100–117 ms |
| decay functions on geo points measure from a precomputed origin (its radians and sloppy cosine once per query, bit-identical) and the sloppy-math tables are interleaved (`[cos, sin]`, `[asin, d1..d4]`: one cache line per lookup) | `search-index` `util/geo.rs` (`HaversinFrom`) | (in the row above) | |
| the Painless fast path (closures over unboxed values instead of the interpreter) covers geo points (`doc['f'].lat` / `.lon`, `getLat()`, `doc.f.lon`), `((List) doc.f).get(0)` and `decayGeo*`: all three geonames Painless scripts now specialize | `search-painless` `fast.rs`, `compile.rs`, `es/score.rs` | `painless_static` 1,265 ms (wall 296), `painless_dynamic` 1,050 ms (wall 244), `decay_geo_gauss_script_score` 825 ms (wall 193) | 248 ms (wall 58), 220 ms (wall 53), 287 ms (wall 67) |
| Painless `haversin` no longer evaluates `sin(73°)` three times per distance (the asin table bounds were functions calling `libm::sin`); the origin's half of the formula is computed once per binding | `search-painless` `es/score.rs` | `sin` + `rem_pio2` 8% of `decay_geo_gauss_script_score` | 0 |
| `SegmentReader` finds a field by a direct slot table instead of a binary search over 88-byte field infos (half the cost of every per-document doc-values read in scripts); script hosts keep each literal field's reader per segment; expressions read through those slots | `search-codec` `reader.rs`, `search-es` `search/scripts.rs`, `search-painless` `expression.rs` | `field_value_script_score` 200 ms, `expression` 325 ms | 150 ms, 200–240 ms |
| the response takes the hits instead of cloning them (`render_take`); the fetch phase of a page of 64 hits or more renders on pool threads, one unit per shard (and per ~page/threads hits), outcomes merged in page order so failures and skipped shards are exactly the serial loop's; each segment keeps a pool of stored-fields readers and hands out the one whose decompressed chunk holds the doc; doubles in `[1e-3, 1e7)` render without allocating | `search-es` `search/mod.rs`, `search/contexts.rs`, `json/write.rs`; `search-index` `SegmentCore::stored_document`; `search-codec` `StoredReader::holds` | scroll continuation page (1,000 hits), server side 23.6 ms; first page 15.5 ms | 11.8 ms (Elasticsearch 6.5–11 ms); 11.1 ms (Elasticsearch 11.0 ms) |
| every analyzer's pool of chain instances is sharded by thread: indexing threads took and returned a chain per analyzed value through one `Mutex` per analyzer, and an off-CPU profile of the 8-client bulk load showed 24% of all context switches queued there | `search-analysis` `analyzer.rs` (`ChainPool`) | 8-client geonames load (1.1M docs, data dir) 52.5k docs/s, 133 s CPU | 64.4k docs/s, 128 s CPU |
| boolean rewrites compare clause keys by type first and build a clause's Lucene string only against a clause of the same type; weights build their description strings only when an explanation asks; a `terms` query borrows the request's values instead of copying them per shard | `search-index` `query/boolean.rs`, `query/basic.rs`, `query/multiterm.rs`, `search/mod.rs` (`LazyDesc`); `search-es` `search/query.rs` | `large_terms` 250 ms (wall 96) | 186 ms (wall 83; Elasticsearch 120 ms wall, 330 ms CPU) |

Round 3 of this lane (same setup as round 2: geonames 1.1M docs, roll and an Elasticsearch
9.5.5 container both pinned to `14-17,32-35`, binaries measured interleaved; bulk rows are the
8-client load of all 1.1M docs in 5,000-doc bulks into a data directory, CPU per document
including the merges that finish after the load; Elasticsearch on the same load: 111–122k
docs/s, 59–71 µs/doc):

| change | where | before | after |
|---|---|---:|---:|
| bulk documents go from the request bytes straight to the parsed document (`document/fast.rs`: no intermediate JSON tree for plain documents; anything unusual falls back to the tree walk, differential tests against it), one mapping context and conversion plan per bulk chunk, conversion keeps one text buffer per document, `FieldTable` lookups hash with foldhash, the buffer keeps single-valued texts by reference, postings buffers are one array of structs and the term hash compares term bytes only on a tag match | `search-es` `document/fast.rs`, `api/bulk_ahead.rs`, `engine/convert.rs`, `engine/fields.rs`; `search-index` `buffer/` | 109–119 µs/doc | 81–88 µs/doc, 84–96k docs/s |
| BP reordering builds its forward index only from terms frequent enough to matter (`next_term_min_doc_freq` skips the rest using the input doc counts as a bound) and reads docs-only postings | `search-codec` `merge.rs`, `source.rs`, `bp.rs` | BP 42% of merge CPU | (in the row above) |
| a stored `_source` is spliced into compact `_search` / scroll output as its raw bytes (pretty, YAML, CBOR and `filter_path` responses still materialize the tree) | `search-es` `json/raw.rs`, `search/hits.rs` | scroll (25 × 1,000 hits, identity) wall 281–367 ms, CPU 590–790 ms | 147–179 ms, 310–390 ms (Elasticsearch 198–208 ms, 355–494 ms) |
| one-numeric-key sorts with `search_after` reject docs before the `after` value while the queue is still filling; the competitive iterator retries pruning a fixed number of docs after a bottom change instead of on every change | `search-index` `collector/top_field.rs` | `desc_sort_with_after_geonameid` wall 12.1 ms, `asc_…` 8.0 ms | 4.6 ms, 6.2 ms (Elasticsearch 8.0, 9.0) |
| bulk responses render every item straight into one raw JSON array instead of building a tree per item | `search-es` `write.rs` (`WriteOutcome::write_bulk_item`), `api/bulk.rs`, `json/raw.rs` | 78–84k docs/s, 88–92 µs/doc | 89–91k docs/s, 80–82 µs/doc |
| a purge governor runs mimalloc with a 100 ms purge delay while the process is busy and returns to 0 (with a forced collect on every worker) after 2.5 s / 12 s idle, so idle RSS is unchanged | `search-server` `process.rs` (`start_purge_governor`, started by both search-dev and rolld) | 89–101k docs/s, 78–84 µs/doc | 95–109k docs/s, 75–78 µs/doc; idle RSS after unload 289–343 vs 320–327 MiB |
| the Painless `decayGeo*` fast path reuses the script instance's class binding (no argument values per document) and squares as `x * x` (HotSpot's `Math.pow(x, 2)`) | `search-painless` `es/score.rs`, `fast.rs` | `decay_geo_gauss_script_score` wall 52 ms, CPU 222 ms | 43 ms, 191 ms (Elasticsearch 40, 212) |
| script scores decode the block's single-valued dense doc values in one run before evaluating each document (`DocHost::prefetch`, `ScoreLeaf::score_block`) | `search-es` `search/scripts.rs` | CPU `field_value_script_score` 148, `painless_static` 267, `expression` 218 ms | 117 (ES 114–139), 197 (ES 243–277), 147 (ES 187–204) ms |
| gzip responses (Rally's client asks for them): zlib-rs instead of miniz_oxide, level 2 (zlib-ng's level 3 is the slower `deflate_medium`; its level 2 is stock zlib's level 3 `deflate_fast`, which Netty uses: ratio 4.96 vs 5.01), and a response of 256 KiB or more is deflated in 128 KiB chunks on up to 4 pool threads (one gzip member, sync-flushed chunks, combined CRC) | `search-server` `http.rs` | scroll with gzip wall 351–503 ms, CPU 440–670 ms | 258–333 ms, 440–560 ms (Elasticsearch 300–347, 270–340) |
| exact totals (`track_total_hits: true`, every scroll's first page) over constant-score blocks count the rest of a block at once once the queue can't change; `_score` floats convert without formatting through a `String`; the raw-source splice scans strings with `memchr` | `search-index` `collector/top_docs.rs`; `search-es` `json/write.rs` (`java_float_value`), `json/raw.rs` | scroll first page 17–18 ms | 8–10 ms (Elasticsearch 9–10) |
| a sort whose first key is `_doc` ascending (Rally's `scroll` sends `sort: ["_doc"]`) stops a segment once the queue is full and the hit threshold passed, as Lucene's `DocComparator` does; with an exact total (a scroll's first page) a constant-score block past the queue's last doc is counted at once; a doc after every queued one is appended instead of binary-searched; docs before a `_doc` `search_after` are skipped on the first key | `search-index` `collector/top_field.rs` (`doc_first`) | `_doc` scroll (25 × 1,000 hits) wall 305–319 ms, CPU 1,090–1,120 ms; with gzip 493–601 ms, CPU 1,570–1,880 ms | 100–129 ms, 210–270 ms (Elasticsearch 174–176, 387–401); gzip 348–351 ms, 580–590 ms (Elasticsearch 415–420, 558–570) |
| a sort's first field with no value in a segment (absent, or unmapped with `unmapped_type`) and missing values last: once the queue is full the segment ends, as Lucene's comparators give it an empty competitive iterator (Rally `http_logs` sorts on `geoip.country_name`, which its documents don't have) | `search-index` `collector/top_field.rs` (`Pruner::absent`) | `sort_keyword_can_match_shortcut` (http_logs 4.95M docs, 10 shards) wall 30–32 ms | 3.0 ms (Elasticsearch 2.1–3.3) |
| competitive pruning starts on the doc that passes the hit threshold even when that doc sorts before `search_after` (it used to wait for the next doc that both passed the threshold and followed the bound: with a bound past every value, never) | `search-index` `collector/top_field.rs` | `asc_sort_with_after_timestamp` (bound after the newest value) wall 23.5 ms | 0.9 ms (Elasticsearch 1.8–2.9) |
| a point range over a segment where every doc has one value and most match starts from all docs and clears those outside (cells inside the range cost nothing: Lucene's inverse visitor); a constant-score scorer over a doc set ends once the collector's minimum competitive score passes its score (Lucene's `ConstantScoreScorer`), and `constant_score` forwards a sorted collector's competitive iterator | `search-index` `query/range.rs` (`InverseVisitor`), `query/basic.rs` (`SetScorer`, `ConstLeaf`), `util/bitset.rs` (`clear_range`) | `match: {status: 200}` (an integer term: a point range matching 87% of docs) wall 16.2 ms, `range` on `@timestamp` 9.1 ms | 3.0 ms (Elasticsearch 3.9), 4.5 ms (4.8) |
| sorted queue entries keep their natives with the segment they were computed in; an entry from an earlier segment is translated (one terms-dictionary lookup per keyword key) the first time a segment compares against it, and a competitive doc reuses the evicted entry's buffers, so it costs no allocation and no repeated lookups (was: every binary-search probe re-resolved the entry's keyword terms into a new vector, and every bottom change cloned the bottom's bytes). A keyword `missing` value a segment lacks gets its own slot between that segment's ordinals, so foreign values in the same gap order against it by their bytes (a correctness fix found by review) | `search-index` `collector/top_field.rs` (`Entry`, `translate`, `ORD_SCALE`) | geonames 1.1M (`r9c`, 8 pinned threads, median of 15): `name.raw` size 1000 53–71 ms, desc + exact total 46–55, `cc2.raw` missing `M` 41–44, with `search_after` 58–69, `country_code.raw` + `population` size 100 6.8–7.0 | `r10a`: 21–24, 20–29, 21–22, 22–24, 5.1–5.7 ms (identical hits) |

Round 6, query execution (perf-query lane). Collector rows: `cargo test -p search-index --release
--test bench bench_sorted_collectors -- --ignored` (300,000 docs in 3 segments, doc-values-only
fields so no competitive pruning helps; best of 7). Query rows: geonames 1.1M docs, 5 shards,
`search-dev` and a private Elasticsearch 9.5.5 container pinned to the same 8 hardware threads
(`0-3,18-21`, 4 GiB), measured interleaved on a saturated host (load 33–36 on 36 threads), so
server CPU per request is the number to compare; hits identical between the binaries (md5 of
totals, ids, scores, sort values and aggregations).

| change | where | before | after |
|---|---|---:|---:|
| the sorted queue keeps its entries in fixed slots and orders 4-byte slot numbers, so an insert moves at most `4 * n` bytes instead of 64-byte entries | `search-index` `collector/top_field.rs` | a sort whose every doc enters at the head: 438–507 ms (`size: 1000`), 79–108 ms (`size: 100`) | 69 ms, 46 ms |
| `collapse` keeps each group head's natives with its segment generation (translated once per segment, as the sorted queue does) instead of re-deriving them, with a keyword lookup and allocations, on every comparison; group keys are looked up borrowed (no allocation), an evicted group's buffers are reused, a head that improves moves by a binary search and a rotate of the range it crosses, and the maps hash with foldhash | `search-index` `collector/collapse.rs` | collapse by a 20k-value keyword, every doc a new head: 902 ms (`size: 1000`), 475 ms (`size: 100`); sorted by a keyword, `size: 1000`: 120 ms; two keys: 104 ms; geonames `collapse` on `country_code.raw` CPU 78 ms | 191 ms, 125 ms; 21–38 ms; 28 ms; 53 ms (Elasticsearch 68) |
| `cardinality` on ordinals hashes each segment's seen terms in one forward walk of the dictionary (`TermDictIter::seek_ord`) instead of decoding each term from its 16-term block's start | `search-aggs` `metrics/cardinality.rs`, `search-codec` `docvalues.rs` | geonames `cardinality` of `name.raw` CPU 305 ms (wall 71) | 94 ms (wall 22; Elasticsearch 176, wall 49) |
| `composite` whose sources all read keyword ordinals caches, per segment, the queue slot or the final rejection of each combination of ordinals; a doc with one value per source whose combination was seen costs an ordinal read per source and a table lookup (slots record the combination they are cached under, so a recycled slot is a miss) | `search-aggs` `bucket/composite.rs` (`OrdKeys`) | geonames `composite` (`country_code.raw` x `feature_class.raw`, `size: 1000`) CPU 291 ms (wall 68) | 100 ms (wall 27; Elasticsearch 153, wall 38) |
| top hits by score of a `function_score` / `script_score` query (no score bound, every match scored) search a shard in slices when the request has fewer shards than cores (up to `2 * cores / shards` slices of at least 50,000 docs); a search that runs on a pool worker (a shard of a parallel request) splits too, claiming slices with any free worker (`pool::help_each_index`) | `search-es` `search/mod.rs` (`sliced`), `search-index` `search/mod.rs`, `search/pool.rs` | geonames script scores, serial shards (`ROLL_PERF_SERIAL_SLICES=1`) | CPU unchanged (±2%), identical hits; wall 3–15% lower on the saturated host (`painless_static` 47.5 → 40.5 ms); a quiet-host run should show up to 8/5 on 5 shards and 8 threads |
| term dictionary intersections step a table DFA (`Automaton::as_dfa`) with inlined lookups instead of three virtual calls per byte | `search-codec` `automaton/`, `terms.rs` | geonames `wildcard` `*berg*` on `name.raw` CPU 117–127 ms | 84–86 ms (Elasticsearch 78–93); wall 20 vs 22 ms |
| batched doc-values reads of a sparse field rank a batch's docs in one pass (`DocSet::for_each_rank`: each block looked up once, a running count from word to word in dense blocks, a forward search in sparse ones) instead of a block lookup, a rank-table read and up to eight popcounts per doc | `search-codec` `docset.rs`, `docvalues.rs` (`batch_ranks`) | geonames `histogram` of `elevation` (sparse) with `avg` and `max` sub-aggregations CPU 60 ms (wall 19), `rank` 80% of it | 32 ms (wall 13; Elasticsearch 53, wall 16) |
| `significant_terms` on a keyword with ordinals maps each (owning bucket, segment ordinal) to its key once per segment: a seen term costs one hash probe instead of decoding the term and building and cloning its identity | `search-aggs` `bucket/significant.rs` (`SegOrds`) | geonames `significant_terms` of `feature_code.raw` under a `term` query CPU 30–32 ms (wall 12–20) | 12 ms (wall 5.2; Elasticsearch 13–18, wall 5.8–8.7) |
| a top-level `date_histogram` without sub-aggregations under a `match_all`, an `exists` or a range on its field (UTC, no offset) counts each bucket from the points tree on every segment without deletions or `_doc_count` values, collecting none of its documents (Elasticsearch's `FromDateRange` rewrite); the shard query now reaches the aggregations whenever it alone decides what is collected | `search-aggs` `filter_rewrite.rs` (`FilterRewrite::counting`), `bucket/histogram.rs`; `search-index` `query/range.rs` (`PointRangeQuery::count_points`); `search-es` `search/mod.rs` | nyc_taxis (2M docs, one shard, wall p50) `date_histogram_agg` 65.9 ms, `date_histogram_calendar_interval` 102.8, `date_histogram_fixed_interval` 98.7 | 3.4, 2.5, 2.5 ms (Elasticsearch in Rally: 11.3 ms for the first) |
| `auto_date_histogram` with one owning bucket rounds through the segment's prepared rounding array (re-prepared when it moves to a coarser rounding) with a per-slot bucket ordinal cache cleared on every rebucket, and decodes a batch's long doc values in one run | `search-aggs` `bucket/auto_histogram.rs` | nyc_taxis `autohisto_agg` 138.4 ms, `auto_date_histogram` 246.0 ms (wall p50) | 92.4, 156.2 ms |
| constant-score scorers (a point range's doc set, `constant_score` and filter-only `bool` wrappers) hand collectors that skip nothing blocks of 256 matches (`LeafCollector::collect_block`, as `match_all` did) instead of a call per doc through the multi-collector; a numeric `histogram` caches each key's bucket ordinal in a slot per key of the segment's value range (at most 4,096) instead of a hash lookup per value | `search-index` `search/mod.rs` (`Scorer::constant_score`, `DefaultBulkScorer`), `query/basic.rs`; `search-aggs` `bucket/histogram.rs` (`add_numeric`) | nyc_taxis `autohisto_agg` 90.6 ms, `auto_date_histogram` 159.2, `distance_amount_agg` 256.3, `date_histogram_calendar_interval` 2.75 (wall p50) | 64.9-74.1, 109.8, 194.3, 1.47 ms |
| a numeric `histogram` floors its keys without a libm call (baseline x86-64 has no rounding instruction; exact below 2^52, `f64::floor` otherwise), and `stats` adds a doc's single value in straight-line code (count, compensated sum, Java min and max) instead of the generic loop over a one-value slice | `search-aggs` `bucket/histogram.rs` (`floor`), `metrics/simple.rs` (`add_one`) | nyc_taxis `distance_amount_agg` 187.3 ms (wall p50) | 152.1 ms |
| the Painless fast path reads `doc['f'].value` of a numeric field straight from the block the script host decoded ahead (`Host::doc_long_at` / `doc_double_at`), not through the per-document doc-values buffer and its generation check; anything not decoded ahead (sparse fields, runtime fields, other kinds) takes the old path | `search-painless` `host.rs`, `fast.rs`; `search-es` `search/scripts.rs` (`DocHost::prefetched`) | geonames (force-merged, wall p50, loaded host) `field_value_script_score` 81.8 ms, `painless_static` 136.6, `painless_dynamic` 132.2 | 63.8, 116.3, 116.1 ms |
| ... and geo points (`doc['location'].lat` / `.lon`, `decayGeo*`'s point) the same way (`Host::doc_geo_at`) | `search-painless` `fast.rs`; `search-es` `search/scripts.rs` | geonames `painless_dynamic` 69.8 and 68.3 ms, `decay_geo_gauss_script_score` 76.9 and 83.4 (two runs with the binaries swapped between two force-merged copies; the host was loaded) | 56.8 and 61.9, 72.5 and 77.7 ms |
| `auto_date_histogram` with one owning bucket, no sub-aggregations, no `_doc_count` and one value per doc counts a value of a bucket already seen with a range check (the previous value's bucket first, then the prepared array's search) and an increment, in a loop over the decoded batch; anything else takes the general path | `search-aggs` `bucket/auto_histogram.rs`, `rounding.rs` (`PreparedRounding::holds`) | nyc_taxis `autohisto_agg` 53.6 ms, `auto_date_histogram` 86.2 (wall p50, both binaries with line tables) | 23.8, 28.2 ms |
| a segment sorted by the request's sort (an index sort: TSDB, logsdb) skips the docs sorting before `search_after` once the total hits passed their threshold: a binary search over their sort values finds the first doc after it (Lucene's competitive iterator past `track_total_hits`), so a deep page reads only its own docs; exact totals still count every match | `search-index` `collector/top_field.rs` (`skip_before`) | 1M nyc_taxis docs sorted by `dropoff_datetime` desc, force-merged, `size: 100` page 90% down with `search_after` (wall p50) | 36.8 -> 3.1 ms (exact totals: unchanged, 40.7 / 45.0) |
| a top-level `auto_date_histogram` on a `date` field without sub-aggregations, under a `match_all`, an `exists` or a range on its field (UTC), counts its buckets from the points tree when every segment can be and Elasticsearch's rounding is certain: the smallest and largest matching values come from a binary search of range counts, each rounding certainly fails (too many buckets, or the shortest span its mixed-rounding min and max could have is too long) or certainly holds, and only the rounding where it stops is counted (`target × maxInner` ranges or so); anything uncertain is collected. 1,500 random requests (1–3 segments, 1–2 shards, spans from seconds to centuries, `minimum_interval`) answer the same counted and collected | `search-aggs` `bucket/auto_histogram.rs` (`count_from_points`), `filter_rewrite.rs` (`count_ranges`, `extreme`) | nyc_taxis 2M docs, wall p50 of 60 interleaved: `autohisto_agg` 27.8 ms, `auto_date_histogram` 27.4 (23.9 and 34.4 in a second run) | 3.0 and 3.3 ms (2.9 and 3.2) |
| the direct document parser (`document::fast`, bytes to fields without the JSON tree, the dynamic-mapping pass and the token walker) takes `scaled_float`, `float` and `half_float` fields too, converting as the general path does (Java's `Math.round` for scaled values, a double narrowed to a float, half precision): nyc_taxis' 8 `scaled_float` fields had sent every one of its documents down the general path. Agreement tests on edge values (ties, past a long, past a float or a half float) | `search-es` `document/fast.rs`, `document/values.rs` (`scale`) | nyc_taxis 1M docs, 8 clients, server on 4 hardware threads (3 rounds, alternating): 62.3–62.8k docs/s, 63.2–64.0 µs CPU per doc | 89.5–96.7k docs/s, 40.6–41.8 µs (aggregations over every numeric, date and point field identical) |
| ... and in the opensearch dialect, which had never taken it: the agreement tests run under both dialects (the opensearch general path's field names, points and dates are the reference there) | `search-es` `document/fast.rs` | nyc_taxis on an opensearch-dialect node, as above: 63.2–65.0k docs/s, 60.3–62.8 µs CPU per doc | 96.3–102.1k docs/s, 38.2–39.7 µs (peak RSS while loading 1.1–1.3 GiB against 1.0–1.2; aggregations identical) |
| ... and the fields of plain objects (not nested, enabled, with sub-objects), walked in document order with their full names: a document with any object (`host.name`, `http.response.status_code`: ECS logs, Beats and Elastic Agent data) had gone down the general path whole. 200,000 random documents with one- and two-level objects agree with the general path in both dialects | `search-es` `document/fast.rs` (`Scope`, `FastPlan::object`) | a synthetic ECS access log (`scripts/bench-search-ecs.py`: 6 objects up to 3 levels deep, 13 leaves), 1M docs, 8 clients, as above: 46.4–50.6k docs/s, 79.5–85.7 µs CPU per doc | 77.9–89.0k docs/s, 43.9–50.5 µs (aggregations identical) |
| ... and arrays of plain objects (inner arrays flatten; each object counts toward `index.mapping.array_objects.limit`, past which the general path fails the document; a `null` or a value in the array stays with the general path): 200,000 random documents with arrays of one- and two-level objects agree in both dialects | `search-es` `document/fast.rs` (`FastPlan::object_array`) | the ECS log with 1-3 `related` objects per document (`scripts/bench-search-ecs.py --arrays`), 1M docs, 8 clients, as above: 35.4–37.2k docs/s, 107.3–112.2 µs CPU per doc | 57.3–72.7k docs/s, 53.8–64.8 µs (aggregations over the array's fields identical) |

### When to BP-reorder at merge time (2026-11-13): measured, nothing adopted

BP (`search-codec` `bp.rs`) costs a lot of indexing CPU on logs. It cost a third of the server's
CPU on the synthetic ECS access log with one client. Elasticsearch 9.5.5 never reorders regular
indices: no class in its distribution references `BPReorderingMergePolicy` or
`BPIndexReorderer`, which only `lucene-misc` ships. Each candidate policy below was measured
against today's (every inverted field, natural merges from 2^18 docs, forced from 2^16). It used
a temporary env switch in a local build, and none of them is in the tree.

The method: 1M docs into one shard; server on CPUs 10,11,28,29 and clients on 12,13,30,31;
modes alternated, with 2–3 rounds each. CPU per doc is "settled": the merges are counted until
the server has been idle for 4 s. The queries were measured on one force-merged segment, as
server CPU per request (the median of 100). Request and query caches were off. In every mode,
the totals, the aggregations and the sort values of every query were identical. Medians are
followed by the range in brackets. Raw outputs and scripts are in
`~/.cache/rsearch/bp-2026-11-13/` on the machine that ran them.

| | BP on (today) | BP off | text fields only |
|---|---:|---:|---:|
| ECS, 1 client: settled CPU µs/doc | 61.4 (55.0–63.8) | 41.5 (41.3–44.4) | 44.1 (39.7–44.4) |
| ECS: `_forcemerge` CPU s (bisection) | 9.6 (9.9) | 3.3 (0) | 4.6 (0.7) |
| ECS: store MB | 153.4 | 155.5 | 155.8 |
| ECS: range + `date_histogram` | 2.18 ms | 1.19 | 1.39 |
| ECS: `match` on `message` | 0.94 | 0.85 | 0.73 |
| ECS: **sort `@timestamp` desc, size 10** | **1.30** (1.18–1.47) | **31.2** (25.7–60.2) | **55.1** (27.9–56.7) |
| ECS: term + sort desc / range + sort desc | 1.08 / 7.51 | 2.15 / 13.7 | 2.73 / 11.1 |
| nyc_taxis, 8 clients: settled µs/doc (natural merges barely reach 2^18 at 1M docs) | 50.5 | 47.5 | |
| http_logs, 8 clients: settled µs/doc, store MB | 27.3, 77.6 | 25.6, 78.3 | |
| `so`, 8 clients: settled µs/doc | 145.7 (127.0–155.8) | 115.4 (107.0–138.9) | 119.1 (112.9–125.2) |
| `so`: `match` / `match` title / phrase on `body` | 2.11 / 2.77 / 1.48 ms | 2.39 / 2.29 / 1.07 | 1.40 / 1.95 / 1.00 |
| `so`: sort `creationDate` desc, size 10 | 0.86 | 19.9 | 1.50 |

BP's real search win on time-ordered data is a desc sort, not a smaller index or faster
postings. Docs arrive in ascending time order. With that order, `@timestamp` desc is the worst
case for the competitive iterator (Lucene's too). The first 10,000 hits it counts are the oldest
ones, so the queue's bottom rises only as the scan reaches newer docs, and almost nothing is
skipped. Scattering the docs puts recent values among the first hits, so pruning starts at once.
On ECS, the scattering comes from the keyword terms. BP over text fields only leaves the time
order mostly intact (the sort is even slower than with no BP at all). Turning BP off makes logs
24x slower on their most common query ("newest first") for 32% less indexing CPU. So off, text
fields only and forced merges only were not adopted.

Cheaper BP that keeps scattering the keywords, on ECS and `so` force-merged (2 rounds each):

| | ECS settled µs/doc | ECS sort desc | `so` settled µs/doc | `so` `match` / `match_and` / title |
|---|---:|---:|---:|---:|
| today | 59.1 | 0.84 ms | 145.5 | 1.49 / 0.64 / 1.98 ms |
| `max_doc_freq_ratio` 0.5 | 50.5 | 1.44 | 150.4 | 1.97 / 0.98 / 2.48 |
| `min_partition_size` 256 | 52.0 | 1.72 | 132.2 | 1.98 / 1.01 / 2.43 |
| `max_iters` 10 | 60.5 | 1.00 | 122.2 | 1.76 / 0.99 / 2.41 |

Each variant saves 10–15% on ECS, but costs `so`'s text queries 20–55% more CPU. Dropping terms
in more than half the docs also drops the frequent text terms. None was adopted.

What would make dropping BP on logs a win: a top-k sort that prunes well when docs are already
ordered by the sort field the other way. Such a sort would visit doc windows newest-first, or
take a threshold from the points tree, check it and widen it if too few docs match. With that
sort, BP over text fields only would save about 28% of indexing CPU on logs (ECS: 61.4 → 44.1
µs/doc). On `so`, text fields only also scored text queries better than every field did (above).
But a second session's "today" runs gave `match` 1.49 and title 1.98 ms, so that difference is
within the drift between sessions and is no reason by itself.
Built and measured on 2026-11-14: "Sorts against the doc order" below.

Measured and not adopted (2026-11-14): refreshed segments' stored fields at zstd level 1 (merges
keep level 3 and rewrite them). Stored-field compression at flush is about 11% of indexing CPU on
the ECS log, but over 6 alternating rounds (1M docs, 8 clients) the median CPU per document was
55.4 µs against 58.1 (spread ±10% per round) with segments 3-10% larger until merged: not a
measured win.

Measured and not adopted in round 6: slicing field sorts and queries with score bounds. Their
serial competitive pruning is so effective that slices only add work: on geonames
`desc_sort_geonameid` CPU 3.5 → 10.3 ms, `sort_country_code` 5.6 → 12.6 ms, a 1,000-hit
`name.raw` sort 137 → 359 ms, with longer wall times too.

Tried and reverted in round 3: an adaptive merge IO throttle modelled on Elasticsearch's merge
executor (no gain: total CPU per document unchanged); a custom open-addressing term hash with
term headers in the arena (warm lookups 38 → 59 ns, cold hits equal); a fixed 100 ms mimalloc
purge delay (+7–15% bulk throughput but 2.4x the RSS after an idle unload, which the governor
above avoids).

Earlier rounds (same lane): parallel bulk preparation with ordered per-shard apply
(`search-es` `api/bulk_ahead.rs`), query phases of a request's shards in parallel, `match_all`
top hits stopping once nothing can compete, numeric and keyword competitive pruning for sorts
(points tree / terms postings), `size: 0` counts from segment statistics, and scroll
continuation by last hit.

Vector search (2026-11-14; 1M × 384 `bbq_hnsw`, see "Vector search" for the setup; native
`search-dev` builds over the same data directory, measured interleaved, server CPU per query;
hits and scores compared byte for byte):

| change | where | before | after |
|---|---|---:|---:|
| filtered k-NN: the filter as a bitset over ordinals (cardinality by popcount, tested inline in the graph search), bridges' adjacency rows prefetched, a plain vector as the bridge queue | `search-codec` `vectors/mod.rs` (`OrdFilter`), `vectors/hnsw.rs`; `search-index` `query/knn.rs` | 24 segments: 10% filter 33.4 ms, 1% 36.2 (bitset: 26.2, 30.2); 1 segment: 9.0, 9.2 | 22.9, 25.4; 3.4, 4.5 |
| (not adopted) Lucene's visited marking and exploration cap in the filtered search | `vectors/hnsw.rs` | 10% filter 35 ms, recall 0.995; 1% 37.5 ms, 0.874 | 19.5 ms, 0.970; 30.5 ms, 0.803 |
| (not adopted) `MADV_RANDOM` on mapped segments | `search-store` `cache.rs` | cold wake, first `knn` 296–326 ms, cold `match` 85–137 ms | 274–359 ms, 157–197 ms |
| (not adopted) rescore only the best `k · oversample` per segment (that run rescored `k`, 10: the mapping's oversample isn't applied; rescoring 10, 50 or 100 now costs 2.0–2.5 ms either way) | `vectors/mod.rs` | 1 segment: 4.2 ms, recall 0.856 | 2.1 ms, 0.427 |
| `knn` segments searched concurrently, one thread per physical core (Docker harness, 16 segments, 3 alternating rounds; hits identical) | `search-index` `query/knn.rs`, `search/pool.rs` | p50 5.45 / 10.83 / 13.93 ms (`knn` / 10% / 1%), CPU 4.94 / 11.05 / 14.48 | 4.32 / 7.03 / 11.73, CPU 5.75 / 11.39 / 18.14 |
| HNSW construction prefetches scalar-quantized codes (graphs identical) | `search-codec` `vectors/hnsw.rs`, `vectors/mod.rs` | `int8_hnsw` 300k docs: 676 µs CPU/doc | 608 |
| (not adopted) AVX-512 float and VNNI kernels | `vectors/distance.rs` | one-thread construction, AVX2 | float 1.12–1.22×, int8 1.04–1.15× the time |
| (not adopted) optimized scalar quantization (one-bit records, 4-bit query) | `vectors/bbq.rs` | 1M, all rescored: 0.913 / 0.903 / 0.723 (none / 10% / 1%) | 0.917 / 0.884 / 0.731 |

### Sorts against the doc order (2026-11-14): adopted; BP over text fields only: not adopted

Logs arrive oldest first, and their most common query sorts `@timestamp` descending (Kibana's
Discover also asks for `track_total_hits: true`). Docs in ascending order are the competitive
pruning's worst case, Lucene's `NumericComparator`'s too: every doc beats the queue's worst
entry, so the competitive docs are all those still to come and nothing is skipped. Until now BP
saved that sort by scattering recent docs among the first hits (above).

What changed (`search-index` `collector/top_field.rs` `Band`, `search/mod.rs`
`LeafCollector::next_pass`, `search-codec` `points.rs` `rank_bound`):

- The collector takes a numeric first key's values in bands. A band starts in a segment once it
  counted 256 hits while the queue still changes (four queues' worth of the hits since the last
  power of two entered it; in random order about `n ln 2` do whatever the count), or when the hit
  count passes its threshold and the pruner found no competitive set. The points tree's split
  values name an edge with about twice the queue's expected hits past it, at the hits per doc
  since the segment's first hit, and past `search_after` and any range the query requires
  (`required_range`: the range of Kibana's time picker). Only docs inside the band compare
  against the queue; the pruner skips the others once the count passes its threshold. A
  single-valued field's pruner is also bounded by the required range.
- When the pass ends with the queue not full of hits inside the band, the docs outside it that
  were counted before the threshold passed (buffered, up to 65,536) are offered to the queue,
  and the segment runs again (`search_partitions` makes a new bulk scorer) from the doc where the
  pruner began to skip, for the next band; the fifth is unbounded. Later passes count nothing,
  so totals, hits and tie order are a single pass's. Only collectors that are run alone get
  passes: aggregations, `terminate_after`, post filters, profiles and concurrent partitions keep
  one pass.
- With exact totals the first pass still counts every hit, but only the band's compare.
- Exactness: `tests/sort_pruning.rs` (`sorts_against_doc_order_equal_exhaustive_sorts`: rising
  and falling values, ties, missing first and last, long, int, float and double, filters of every
  density, ranges on the sort field, `search_after`, a second key, deletes, several segments,
  every threshold up to exact totals; `ranges_on_multi_valued_sort_fields_equal_exhaustive_sorts`)
  against one-pass collection. They fail if the rescans, the deferred docs or the multi-valued
  guard are taken out. Every query below returned the same totals, hits (`_id`), sort values,
  scores and aggregations on both binaries.

Method: 1M docs per corpus, force-merged to one segment, for each BP mode (a local switch, as in
the section above). Base (d5328596d) and new ran at once on two copies of the same data
directory (servers on CPUs 10,11,28,29; clients on 12,13,30,31), with requests alternating
between them. Each cell is server CPU per request, the median of 100, then the median of 2
rounds with the servers restarted. Caches were off. An A/A run (one binary on both copies) agreed
within 2–6%. Queries: `sort_*` (size 10 on the time field), `_tth` (`track_total_hits: true`),
`range_sort` (the middle 10% of the time span, then sorted), `after_*` (`search_after` the middle
of the span, `track_total_hits: false`), `term_sort` and friends (a term or two, then sorted by
time), plus controls without sorts. Scripts and raw results (every iteration's, `iter-*.jsonl`)
are in `~/.cache/rsearch/sort-2026-11-14/` on the machine that ran them.

| ECS log, ms: base → new | BP on | BP off | text fields only |
|---|---:|---:|---:|
| `sort_desc` | 1.44 → 1.44 | 84.88 → 1.39 | 45.54 → 1.14 |
| `sort_asc` | 1.28 → 1.29 | 3.35 → 1.21 | 1.90 → 0.79 |
| `sort_desc_tth` | 39.24 → 37.98 | 84.81 → 36.02 | 46.89 → 20.36 |
| `range_sort` | 9.87 → 10.10 | 10.54 → 1.27 | 7.42 → 1.16 |
| `after_desc` | 2.71 → 0.80 | 29.12 → 0.66 | 27.22 → 0.56 |
| `term_sort` | 1.46 → 1.49 | 4.30 → 1.66 | 3.20 → 1.30 |
| `term_sort_rare` | 1.81 → 1.82 | 5.61 → 1.93 | 5.89 → 1.94 |
| `bool_sort` | 2.20 → 2.26 | 7.20 → 3.57 | 6.82 → 3.64 |
| `sort_bytes_desc` | 1.48 → 1.49 | 1.43 → 1.49 | 1.88 → 1.97 |
| `match` | 1.02 → 1.04 | 1.11 → 1.19 | 1.31 → 1.31 |

| nyc_taxis, ms: base → new | BP on | BP off | text fields only |
|---|---:|---:|---:|
| `sort_desc` | 9.72 → 1.23 | 13.84 → 0.90 | 19.52 → 1.07 |
| `sort_asc` | 4.09 → 1.03 | 8.07 → 1.12 | 1.44 → 1.60 |
| `sort_desc_tth` | 26.44 → 28.24 | 29.11 → 21.35 | 24.34 → 27.33 |
| `range_sort` | 5.55 → 5.76 | 7.69 → 2.24 | 6.47 → 1.89 |
| `range_sort_asc` | 5.40 → 1.73 | 5.79 → 1.61 | 5.29 → 5.28 |
| `after_desc` | 4.63 → 0.81 | 1.94 → 0.91 | 10.23 → 0.76 |
| `term_sort` | 14.72 → 1.44 | 9.95 → 1.00 | 14.06 → 1.02 |
| `desc_sort_tip_amount` | 10.33 → 1.15 | 1.91 → 1.99 | 1.89 → 1.96 |
| `asc_sort_passenger_count` | 0.94 → 0.94 | 1.05 → 1.06 | 1.08 → 1.11 |
| `term` | 1.08 → 1.16 | 0.76 → 0.77 | 1.08 → 1.10 |

| http_logs, ms: base → new | BP on | BP off | text fields only |
|---|---:|---:|---:|
| `sort_desc` | 2.54 → 1.45 | 22.27 → 1.46 | 24.36 → 1.08 |
| `sort_asc` | 1.13 → 1.19 | 18.17 → 1.02 | 1.96 → 2.14 |
| `sort_desc_tth` | 26.20 → 25.94 | 29.86 → 30.56 | 28.25 → 21.12 |
| `range_sort` | 6.22 → 1.90 | 9.03 → 1.93 | 7.35 → 1.81 |
| `after_desc` | 2.50 → 0.69 | 3.57 → 1.38 | 7.96 → 0.66 |
| `term_sort` | 2.92 → 1.97 | 23.16 → 1.85 | 27.03 → 1.69 |
| `term_sort_rare` | 1.01 → 1.03 | 0.94 → 0.95 | 1.04 → 1.06 |
| `sort_size_desc` | 1.44 → 1.55 | 1.48 → 1.54 | 1.20 → 1.25 |
| `match` | 1.07 → 1.12 | 1.08 → 1.12 | 0.99 → 1.03 |

| `so`, ms: base → new | BP on | BP off | text fields only |
|---|---:|---:|---:|
| `sort_desc` | 1.43 → 1.46 | 7.08 → 2.43 | 1.49 → 1.57 |
| `sort_asc` | 1.57 → 1.70 | 22.73 → 1.07 | 1.04 → 1.07 |
| `sort_desc_tth` | 22.21 → 24.18 | 27.23 → 28.97 | 31.74 → 33.74 |
| `range_sort` | 8.07 → 9.16 | 5.91 → 1.66 | 7.33 → 7.58 |
| `after_desc` | 1.61 → 0.66 | 14.28 → 0.71 | 2.29 → 0.79 |
| `term_sort` | 2.23 → 2.35 | 2.78 → 2.26 | 1.66 → 1.76 |
| `match_sort` | 5.32 → 5.50 | 5.65 → 5.39 | 4.88 → 5.35 |
| `match` | 2.34 → 2.34 | 2.54 → 2.44 | 1.86 → 1.93 |
| `match_title` | 2.42 → 2.43 | 1.67 → 1.67 | 1.88 → 1.93 |
| `bool_text_term` | 0.94 → 0.96 | 1.30 → 1.36 | 1.20 → 1.21 |

Most of the gain is on time-ordered data, and BP-reordered indices gain too: `search_after`,
`term_sort` on nyc_taxis and http_logs, a range on http_logs. Not neutral: in BP-reordered
indices (random time order, where no band starts), `range_sort` on `so` (+13%), and exact totals
on nyc_taxis and `so` (+7–9%; their spread across rounds is about as large). Every other
difference is within the spread across rounds.

Tried and not kept (each measured the same way):

- Starting the band when the count passes its threshold: the first 10,000 hits still each enter
  the queue (ECS BP off, `sort_desc` 2.9 against 1.3 ms).
- Starting at the segment's first doc with sixteen queues' worth of points: a wider band inserts
  more hits, and every insert re-derives the pruner's set from a leaf of the points tree
  (`after_desc` 0.61 → 0.94 ms); rare queries rescanned (http_logs `status: 404` + sort 0.95 →
  1.76).
- Starting when the queue fills: a range's hits lie together, so hits per doc from doc 0 sized
  its band too wide (ECS `range_sort` +11%).
- Gating on the share of all hits that entered the queue (half), then on the last 128 hits:
  force-merged segments are runs of merged segments, not one rising sequence, and the gates
  turned bands off where they won (nyc_taxis `sort_desc` 8.85 against 1.25 ms).
- Keeping a pruner set of up to 1,024 docs instead of deriving it again on every bottom: the
  pruner then never reached the empty set when the bottom hit the smallest value
  (`asc_sort_passenger_count` 1.07 → 1.28). Kept as sampling (every 32nd bottom) inside a band
  only.
- Rescanning instead of buffering the docs counted before the threshold: rare matches were
  scored twice (http_logs `term_sort_rare` with BP on 0.89 → 1.49).
- Visiting doc windows newest first: not built. It needs a scorer per window, and a range query
  builds its points bitset for each one.

BP over text fields only (`BpOptions::fields`), with the new sort: indexing gets cheaper on the
logs (settled CPU, medians of 12 ingests per mode; `so` 4–6):

| | BP on | text fields only |
|---|---:|---:|
| ECS µs/doc, `_forcemerge` CPU | 61.0, 9.6 s | 41.5, 3.6 s |
| nyc_taxis | 51.0, 8.6 s | 45.3, 3.9 s |
| http_logs | 32.3, 4.3 s | 28.7, 3.2 s |
| `so` | 152.6, 46.0 s | 148.8, 45.5 s |

Some sorts and keyword filters lose BP's clustering, beyond the spread across ingests (ms, new
sort, BP on → text fields only): ECS `bool_sort` (two keyword filters, sorted) 2.26 → 3.64,
`sort_bytes_desc` 1.49 → 1.97, `match` 1.04 → 1.31; nyc_taxis `sort_asc` 1.03 → 1.60,
`desc_sort_tip_amount` 1.15 → 1.96; http_logs `sort_asc` 1.19 → 2.14. The time sorts themselves
gain (ECS `range_sort` 10.1 → 1.2, exact totals 38.0 → 20.4). `so`'s text queries come out about
even across sessions (`match` 2.34 → 1.93, title 2.43 → 1.93 here; the reverse in another
session). A third less indexing CPU on ECS costs those queries, and `so` saves nothing: not
adopted. Applying it to log indices only (an index setting) would be the next thing to measure.

### The bands' cost (2026-11-15): adopted

Round 8 measured geonames `asc_sort_population` and `desc_sort_population` +11-16% server CPU
since the bands (`5942eea08`). Population isn't correlated with the doc order (98% of the values
are 0), so no band starts there: the cost was the bookkeeping a segment pays while a band still
may start. `band_stats` ran on every hit the first pass counted (the segment's hit count, its
first hit, the queue's inserts at each power of two, the check at 256 hits) until the count
passed its threshold, which in a match_all sort is the first 10,000 hits of every shard. Profiles
put it, with its call site, at about 5% of all samples, and `collect` at 2.9M → 4.1M cycles per
request against the parent. The every-32nd sampling and `SMALL_SET` were not involved: they apply
only inside a band (`Pruner::banded`).

What changed (`search-index` `collector/top_field.rs`): the statistics are read at a few counts
only, so they are taken there. The segment's hits are the total's growth since the segment began
(`seg_base`), and `collect` takes a slow path (`count_slow`) when the total reaches `slow_hit`:
the threshold's passing, the next count the statistics need (the first hit, each power of two,
the band check; none once bands were tried), or every hit of a count shared between concurrent
collectors. That one comparison replaces the threshold check, the relation update and the band
accounting on every hit, so a hit now costs less than before the bands. The threshold's passing
and the docs outside a band (`passed`, `outside_band`) moved out of `collect`, which is back to its
size before the bands (3.2 KB; 4.6 KB with them).

Instructions per request (`perf stat`, 2,000 requests of the 1.16M-document geonames load, 5
shards, 6-7 segments each; `asc` / `desc` population sorts):

| | `asc_sort_population` | `desc_sort_population` |
|---|---:|---:|
| `ea811df7e` (before the bands) | 12.60M | 14.65M |
| head (`6c2834a3e`) | 13.92M | 15.96M |
| statistics at their counts only | 13.33M | 15.36M |
| plus one comparison for the threshold too | 12.83M | 14.86M |
| plus the rare blocks out of `collect` (adopted) | 12.53M | 14.56M |

Server CPU per request on lane b, three binaries on copies of that data directory at once,
requests interleaved (order rotated), 150 per query per round, 6 rounds; the median of the
rounds' medians, ms, and the new binary against the head per round:

| geonames | `ea811df7e` | head | new | new / head |
|---|---:|---:|---:|---:|
| `desc_sort_population` | 5.88 | 6.73 | 6.24 | 0.93 (0.92-0.94) |
| `asc_sort_population` | 5.12 | 5.92 | 5.24 | 0.91 (0.87-0.93) |
| `asc_sort_with_after_population` | 5.19 | 6.11 | 5.74 | 0.92 (0.90-0.95) |
| `asc_sort_geonameid` | 5.04 | 5.73 | 5.21 | 0.91 (0.90-0.93) |
| `desc_sort_geonameid` (a band) | 14.63 | 6.27 | 6.31 | 0.99 (0.96-1.04) |

The bands' own cases, head against new in the same rounds (the method and queries of the section
above; 1M documents, 100 requests per query per round, 6 rounds): every sort query's median
ratio is 0.92-1.02, the median over all 57 queries 0.976. ECS `sort_desc` over natural
(time-ordered) segments 1.44 → 1.44 ms, nyc_taxis `sort_desc` 1.50 → 1.47 and `term_sort` 1.56 →
1.46, http_logs `range_sort` 7.21 → 6.88, ECS `after_desc` 0.76 → 0.76; exact totals 3-8% cheaper
(ECS natural segments 28.3 → 26.5, nyc_taxis 25.9 → 24.5). The controls that never use this
collector (`term`, `match`) moved 0.99-1.05: the noise floor. Every query returned the same
totals, hits, sort values and aggregations on every binary.

What's left of the gap to `ea811df7e` on this host (5-9% above it, with fewer instructions) is
code placement, not work. A binary of the same code with a switch that skips the bands at run
time measured within 2% of `ea811df7e` with the switch on, and +0-6% with bands on, in the same
rounds where the adopted code's twin measured +10-16%: same instructions, different layout.
`FastValues::get` and `LeafKey::native`, unchanged by any of this, start at 48 mod 64 in the fast
binaries and at 32 in the slow ones. The slow ones get 1.4-1.7M more uops per request from the
legacy decoder instead of the uop cache (`idq.mite_uops`), and more switch penalties. The Xeon
W-2295 is Cascade Lake, which has the jump-conditional-code erratum: a jump that crosses or ends
on a 32-byte boundary isn't cached as decoded uops. Any change to search-index's code size can
move those functions by 16 bytes either way. A build-wide fix (`-x86-branches-within-32B-boundaries`
or 32-byte function alignment) would be its own measurement.

Not kept: taking the statistics at their counts but keeping the threshold check and relation
update on every hit (13.33M instructions: 45% of the extra); it is the first half of the adopted
change. Starting the per-segment band check later (each later segment of a sort with a full queue
tries a band when it opens, rank and estimate over the points index): 0.13M instructions per
request with the bands skipped at run time, within the spread of the CPU numbers.

## Fetch phase (round 6, perf-fetch lane)

Profiles (`perf record --call-graph lbr` from the privileged `roll-perf-tools` container
against a pinned `search-dev`) of the micro suite's 10-hit `match` put 46% of its CPU in zstd
(`ZSTD_decompressSequences` alone 35%, table building another 10%): every hit decompressed its
whole 16 KiB stored-fields chunk, about 64 documents of this corpus, to read one.

**Stored-fields layout.** `cargo test --release -p search-codec --lib bench_stored -- --ignored
--nocapture` with `ROLL_STORED_CORPORA` set to the first 200,000 lines of Rally's geonames and
http_logs corpora, 1,000 pmc articles and the micro suite's 50,000 documents (each stored with
its `_id`; per document: stored bytes, then the time to read a random document; busy host,
the absolute times vary by up to 2x between runs, the ratios between rows don't):

| layout | geonames (338 B) | http_logs (144 B) | micro (251 B) | pmc (38 KB) |
|---|---:|---:|---:|---:|
| zstd 3, trained dictionary, 16 KiB chunks (before) | 66.1 B, 20.9 µs | 20.0 B, 17.7 µs | 86.9 B, 33.8 µs | 13,143 B, 63 µs |
| zstd 3, trained dictionary, 4 KiB chunks | 73.4 B, 7.5 µs | 22.2 B, 5.3 µs | 90.5 B, 8.6 µs | 13,190 B, 66 µs |
| zstd 3, trained dictionary, 2 KiB chunks (merges now) | 79.5 B, 4.0 µs | 24.1 B, 2.9 µs | 92.6 B, 5.0 µs | 13,191 B, 60 µs |
| zstd 3, trained dictionary, 1 KiB chunks | 89.0 B, 2.5 µs | 27.4 B, 1.9 µs | 96.4 B, 3.4 µs | 13,192 B, 82 µs |
| zstd 3, sampled dictionary, 2 KiB chunks (refreshes now) | 79.8 B, 4.3 µs | 24.4 B, 3.4 µs | 96.7 B, 6.4 µs | (none: 14,201 B) |
| zstd 3, no dictionary, 16 KiB chunks (refreshes before) | 67.1 B, 18.8 µs | 21.7 B, 20.1 µs | 89.8 B, 25.9 µs | 14,124 B, 64 µs |
| zstd 3, no dictionary, 2 KiB chunks | 102.3 B, 6.5 µs | 36.7 B, 7.0 µs | 106.4 B, 6.9 µs | 14,201 B, 57 µs |

An earlier run of the same corpora (without `_id`) measured the alternatives the assignment
named: LZ4 (`lz4_flex` block format with the segment dictionary's content as its prefix,
decompressing whole blocks; stopping at the document's end would halve the block cost) is
ratio 3.41–3.72 on geonames at 16–4 KiB blocks (zstd 2 KiB: 4.49), 4.65–5.09 on http_logs
(6.73) and 1.67–1.71 on the micro corpus (2.83), at 3–8.6 µs, 3.9–9 µs and 7–24 µs per random
document; one zstd frame per document with the dictionary costs 0.6–0.9 µs but stores 117
(geonames) and 51 (http_logs) bytes per document, 1.6x and 2.4x the 2 KiB chunks. A
dictionary of raw sampled documents without zstd's entropy tables decodes 2 KiB chunks no
faster than no dictionary; finalized with the tables (`ZDICT_finalizeDictionary`) it compresses
within 1–4% of a trained one and takes 4–9 ms instead of 30–130 ms (training on pmc's few large
samples takes 3.7–7 s; for documents averaging over 4 KiB no sampled dictionary is built: it
was 0.4 s and a worse ratio than none). Chunks are now 2 KiB with a dictionary in every
segment that has 64 KiB of samples: trained at merges, sampled at refreshes (which had none
before). The segment format is unchanged (chunk size is a writer choice), so segments written
before read as they are and shrink to the new chunks when merged.

**Micro suite** (roll `base` = the tree before this round's changes, `c` = after; both on
`14-17,32-35`, each loaded with the same 50,000 documents, 3 rounds of 300 requests,
interleaved; server CPU per request):

| workload | before | after |
|---|---:|---:|
| match | 0.782 ms | 0.433 ms |
| match_or_2 | 0.941 ms | 0.665 ms |
| match_or_3 | 1.131 ms | 0.781 ms |
| match_and_2 | 0.721 ms | 0.447 ms |
| sort_field | 0.731 ms | 0.368 ms |
| sort_match_all | 1.005 ms | 0.701 ms |
| get | 0.146 ms | 0.106 ms |
| terms_agg, range_count, bool_filter_range (no or few hits) | 0.290, 0.203, 0.248 ms | 0.273, 0.189, 0.268 ms |
| bulk 50k docs (4 rounds) | 1.945 s CPU, 1.98 s wall | 1.997 s CPU, 1.91 s wall |
| stored fields of the loaded index | 4.49 MB | 4.85 MB (store 9.61 → 9.97 MB) |

The same match with other fetch options (server CPU per request, two runs each):
`size: 100` 4.9–5.1 → 1.57 ms, `highlight` on `body` 0.96–1.16 → 0.62–0.64 ms, `fields: [n, cat,
title]` 0.78–0.80 → 0.44–0.45 ms, `docvalue_fields` 0.74 → 0.38–0.47 ms, `_source.includes`
0.83 → 0.39–0.50 ms.

| change | where | before | after |
|---|---|---:|---:|
| 2 KiB stored-fields chunks, a sampled (finalized) dictionary for refreshed segments | `search-codec` `stored.rs` (`CHUNK_BYTES`, `build_dictionary`, `StoredOptions::train`), `writer.rs`; `search-index` `shard/mod.rs` | zstd 46% of a 10-hit `match` | 15–18% |
| the unified highlighter segments ASCII text with its own UAX #29 word and sentence rules (class tables, a run fast path, no sentence scan without a terminator; checked against `unicode-segmentation` on every string of up to 4 symbols over a 25-symbol alphabet and 100,000 random ones), builds sentence boundaries only for values with matches and word boundaries only for sentences longer than `fragment_size`, and maps UTF-16 offsets of ASCII text as the identity | `search-index` `highlight/breaks.rs`, `unified.rs` | words + sentences of a 130-char value 7.0–7.9 µs (generic segmenter) | 1.2–1.6 µs |
| `_score` floats whose shortest digits end odd test for an exact decimal tie in `u128` instead of formatting 40 more digits (`java_float` ran for about half of all scores) | `search-es` `json/write.rs` (`is_decimal_tie`) | `java_float_value` 2.6–2.9% of a 10-hit fetch with `fields` / `docvalue_fields` | (only true ties) |
| runtime-field scopes share the per-mapping field set, slot table and shadowing set across shards (they were rebuilt per shard per search: O(runtime fields) string clones), evaluators in a slot array | `search-es` `search/runtime.rs` (`ScopeFields`) | | |

## aarch64 (Graviton)

`search-codec` has NEON kernels for float dot product / L2, int8 and uint8 (`sdot`/`udot` with
the Armv8.2 `dotprod` extension, widening multiplies without it), int4, BBQ bit-plane popcounts
and bit unpacking; NEON is baseline on aarch64, `dotprod` is detected at runtime.
`scripts/search-arm-test.sh` cross-compiles and runs the tests under qemu-user: with
`QEMU_CPU=max` (dotprod) 119 of 120 `search-codec` tests pass, including
`neon_paths_match_portable`; the one failure is a wall-clock bound (`huge_repetitions_fail_fast`
must finish in 5 s; it took 5.06 s emulated). With `QEMU_CPU=cortex-a72` (no dotprod) the
distance, bit-unpacking and BBQ tests pass (13 of 13). Round 3, `QEMU_CPU=max`: every
`search-codec` test passes under emulation (lib 122 of 122, integration 8 of 8, segment 14 of
14). `search-index` under emulation (`QEMU_CPU=max`, `CPUSET` keeps the container off the
benchmark CPUs): 21 test binaries, 183 tests pass, among them the bit-unpacking, BBQ and
vector-distance paths the queries use; one durability test that depends on wall-clock timing
(`tombstones_are_accounted_and_pruned_by_deletes`: 5,000 deletes must finish inside a 500 ms
`gc_deletes` window) fails under emulation only and was skipped there. No native Graviton
numbers yet. Round 6 (`QEMU_CPU=max`, with this round's BP and points changes): `search-codec` lib 124 of 124
(the wall-clock-bound `huge_repetitions_fail_fast` skipped), `es_fixtures` 8 of 8, `segment` 14
of 14. Native Graviton numbers are still pending (no arm64 hardware here).
