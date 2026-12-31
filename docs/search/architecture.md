# roll search — architecture

roll search is an Elasticsearch-compatible search engine written in Rust from scratch. Clients
speak the Elasticsearch REST API to it (or the OpenSearch dialect of it): the official clients,
searchkick, Laravel Scout, Spring Data, django-elasticsearch-dsl and Rally work unchanged, and
switch by changing the URL. It is built for what Elasticsearch is worst at: many small clusters
(one per app, branch and preview environment) that cost nothing while idle, wake in milliseconds,
branch instantly and keep their data on object storage.

## Goals

- **Compatibility.** The Elasticsearch 9.x REST API, accepting `compatible-with=7|8|9`, and the
  OpenSearch 2.x/3.x dialect. Measured by Elastic's own YAML REST suites, the official clients and
  a differential suite against a real Elasticsearch in Docker (see [testing](#testing)).
- **Zero idle cost.** A cluster nobody calls holds no memory, runs no task and costs only its
  stored bytes. A node with no loaded cluster runs no timer at all.
- **Faster than Elasticsearch** on the same hardware: query latency at or below Lucene (block-max
  pruning, SIMD decoding, document reordering on merge), higher indexing throughput (group-commit
  WAL instead of a per-request translog fsync, no JVM), a fraction of the memory, and cold starts
  in milliseconds instead of tens of seconds. Measured with Rally against Elasticsearch 9 in Docker
  ([docs/benchmarks/search.md](../benchmarks/search.md)).
- **Branching.** A branch of a cluster is a manifest copy. Segments are immutable objects shared
  by the parent and every branch, so a preview environment gets production-shaped indexes without
  reindexing.

## Shape

```
          clients (Elasticsearch / OpenSearch REST, official clients, Rally)
                                   │  HTTP/1.1 + TLS, Basic / ApiKey / Bearer (OTLP also over gRPC, HTTP/2)
                    ┌──────────────┴──────────────┐
                    │ search-server (node)        │  tenants → clusters, auth, wake-on-request,
                    │  search-es: REST semantics  │  idle unload, quotas
                    └──────────────┬──────────────┘
          ┌────────────────────────┼─────────────────────────────┐
          │ search-index           │ search-aggs  search-painless │
          │ writer · reader · queries · scoring · collectors      │
          │ search-codec: segment format    search-analysis       │
          └────────────────────────┬─────────────────────────────┘
                                   │ WAL group commit · segment upload · manifests
                         ┌─────────┴─────────┐
                         │ search-store       │  local disk = cache (byte budget)
                         └─────────┬─────────┘
                                   │ pg_storage::Objects
                          S3 (or a local directory)
```

## Crates

| crate             | role |
| ----------------- | ---- |
| `search-analysis` | char filters, tokenizers, token filters, analyzers and normalizers with Elasticsearch's names, settings and output (`_analyze` is byte-for-byte comparable) |
| `search-codec`    | the immutable segment format: term dictionary, postings with block-max impacts, norms, doc values, points (BKD), stored fields, vectors (HNSW + quantization), live docs |
| `search-index`    | one shard's engine: in-memory indexing buffer, refresh, segment flush and merges, deletes and updates, the query/weight/scorer model, BM25, collectors, highlighting |
| `search-aggs`     | aggregations over doc values: buckets, metrics, pipelines, with Elasticsearch's semantics and response shapes |
| `search-painless` | the Painless scripting language: parser, type checker, compiler to a compact bytecode, VM, and the script contexts Elasticsearch exposes |
| `search-lucene`   | readers for the Lucene 9 and 10 files of an Elasticsearch snapshot (segment infos, compound files, field infos, stored fields, live docs, numeric doc values, flat vectors), as hostile input, for restoring Elasticsearch's snapshots |
| `search-store`    | durability and storage: the write-ahead log (group commit to object storage), segment upload, per-shard manifests, the local cache, branching and garbage collection |
| `search-es`       | Elasticsearch semantics: mappings, settings, index templates, aliases, the Query DSL, the document and search APIs, `_cat`, cluster and node APIs, errors with Elasticsearch's types and texts |
| `search-embed`    | the built-in embedding model, multilingual-e5-small: XLM-RoBERTa tokenizer, BERT encoder, mean pooling and normalization on the CPU (`gemm`, one thread per worker), reading two files; no other I/O |
| `search-server`   | the node: HTTP listener, tenants (clusters), authentication, wake-on-request, idle unload, request limits, TLS, the embedding pool (`embed.rs`: weights fetched once and checked, fair turns per cluster, CPU metered) |
| `search-control`  | the roll API (`/v1/search/...`) for the dashboard and CLI: clusters, credentials, branches, usage, metering and pricing |
| `search-yaml`     | a runner for Elasticsearch's YAML REST test format, usable against any URL (roll or a real Elasticsearch) |
| `rolld`           | runs everything on one node (`crates/rolld/src/search.rs`) |

`search-analysis`, `search-codec`, `search-painless`, `search-embed` and `search-lucene` depend on
nothing else in roll search. `search-index` builds on codec and analysis; `search-aggs` on index; `search-es` on
all of them but `search-embed` (it sees the node's model through
`xpack::inference::local::Embedder`); `search-server` on es, store and embed; `search-control` on
server.

## Data model

- **Cluster** — the tenant. One per app, branch or preview environment. It has its own indexes,
  aliases, templates, settings, credentials and a URL. It reports itself in `GET /` with its own
  `cluster_name` and `cluster_uuid`. Its dialect (`elasticsearch` or `opensearch`) is a cluster
  setting.
- **Index** → **shards** (`index.number_of_shards`, default 1). Documents are routed exactly like
  Elasticsearch (`murmur3(_routing or _id)` with the routing factor), so `_routing`, `preference`
  and per-shard scoring behave the same. Replicas are accepted and reported (as unassigned on a
  single node, matching a one-node Elasticsearch) but not materialized: durability comes from the
  WAL and object storage, not copies.
- **Shard** → **segments**. A segment is one immutable object. Deletes and updates mark documents
  in a small per-segment live-docs object written next to it (new generation per commit).
- **Sequence numbers.** Every operation on a shard gets a `_seq_no` and the shard's
  `_primary_term`; documents carry `_version`. Optimistic concurrency (`if_seq_no`,
  `if_primary_term`, `version_type=external|external_gte`) works as in Elasticsearch.

## Write path

1. `_bulk`/`_doc` requests are parsed, mapped (dynamic mapping updates the index mapping exactly
   as Elasticsearch does) and analyzed.
2. The operation is appended to the cluster's WAL. The WAL is group-committed: every shard of
   every cluster on the node shares one append stream, committed to local disk (fsync) as soon as
   a request waits for one of its records (back to back with the previous commit, so concurrent
   writers share an fsync and a bulk request is one commit), records nobody waits for within
   `wal_flush` (5 ms) or 4 MiB, and, in the background, shipped to object storage. A request returns once
   its records are durable on local disk (`index.translog.durability: request`, the default) or
   immediately (`async`). With `--search-sync-objects` the ack waits for object storage instead,
   for nodes with ephemeral disks.

   A shard joins the WAL at its first write after a wake, or at its index's creation. Until then
   its writes queue, and the first request to finish attaches the shard (object-storage I/O)
   and appends the queue: one drain at a time (`ClusterData::drain_pending`). A request that
   finds a drain running waits for it before it's acknowledged, because the drain may hold its
   write. A request with nothing queued and no drain running pays one atomic load.

   The cost is right after a wake, or after an index is created. A write then waits for at
   most one or two attach round-trips: the drain running when it finished, then the one for
   writes that queued meanwhile. That includes writes to shards already attached.

   A full commit appends a shard's queued writes before it uploads segments, and a drain
   waiting for those writes goes on as soon as they're appended. It doesn't wait for the
   uploads.
3. The document goes into the shard's in-memory buffer (a writable segment: hash-based term
   dictionary, growable postings) and the live version map (`_id → seq_no, version, location`),
   which serves realtime `GET`.
4. **Refresh** turns the buffer into an immutable in-memory segment and opens a new reader. It
   runs on `_refresh`, `?refresh=true|wait_for`, or every `index.refresh_interval` — but only for
   shards that were searched in the last `index.search.idle.after` (30 s), as in Elasticsearch's
   search-idle mode. A shard nobody searches does no periodic work. Scheduled refreshes run on
   refresh threads of their own (`search_es::engine::refresh`, Elasticsearch's `refresh` pool:
   up to `clamp(cores / 2, 1, 10)`, started on demand), so a search on a searched shard reads
   the searcher already published and never pays for or waits on a refresh. A search on a
   search-idle shard refreshes it first, and searches that come while that refresh runs wait for
   it, as Elasticsearch's searches on a search-idle shard wait for its pending refresh: none
   reads the searcher from before it.

   Searches stay ahead of bulk work on a busy node the way Elasticsearch's separate `search` and
   `write` pools keep them apart: `_bulk` runs off the reactor's workers (as searches do), and
   writes hold at most a quarter of the node's running slots (`NodeConfig::max_running`,
   `2 × cores` in all, so `cores / 2` writes at once), half on 2–3 cores (two at least where
   half the slots allow it, so a 2-vCPU node keeps 2 of its 4). A write takes one of the writes' slots
   before its running slot; searches and everything else may use any free slot. So a node indexing as fast as its clients send
   neither stalls a search's request nor makes it wait for writes' turns, and writes can't take
   the whole node (docs/benchmarks/search.md, "Searches ahead of bulk").

   **Thread pools on a shared node.** A cluster on the fleet reports one processor
   (`allocated_processors` 1, synthetic node stats), and every pool reports the sizes
   Elasticsearch gives one processor (`write`: 1, queue 10,000), so `_cat/thread_pool` and
   `_nodes` show nothing of the host. Its `write` pool runs more than that: all but one of the
   writes' share of the node's slots (`ClusterConfig::write_processors`, `cores / 2 - 1`, at
   least one), so writes are work-conserving. A cluster alone indexes on the node's idle CPU
   (from 6 cores up: on the fleet's 2-vCPU nodes the share is 2 and a cluster runs 1, as before);
   when several write, the writes' `FairScheduler` hands the share out round-robin by cluster,
   so each gets an even part; and from 2 vCPU the last slot is never one cluster's (on 1 vCPU
   the share is one slot, as before). The
   share is `cores / 2`, not `cores`, because a write keeps more than one hardware thread busy
   (its own, its preparation fanned out on the shared pool, the refreshes and merges it causes):
   measured, four tenants with one write each already kept 7.7 of 8 threads busy, and letting
   writes take `cores` slots only queued more of them on the CPU in front of searches (the
   probe's p50 went from about 11 to 17-27 ms, for no more documents). A request's CPU is
   metered, its writes' included; the merges, buffer conversions and refreshes they cause aren't
   (about half of a flood's CPU; "Billing" below). `thread_pool.write.size` still sets both what
   the pool runs and what it reports. Several bulks on one shard run at once (the shard's writes
   share its state lock and each takes a buffer of its own; seq_nos come from the shard,
   operations on one `_id` are serialized by its version-map stripe, and a bulk's items to one
   shard apply in order), so the gain shows on one-shard indices too; a shard whose merges fall
   behind drops back to one writer (6, "Priority and throttle") (docs/benchmarks/search.md,
   "Writes on idle CPU").

   **Waits on remote services hold no slot.** A request that waits on something outside the
   node gives back its pool slot, its running slot and a write's slot of the share for the
   wait, and takes them again after, in the order and through the queues it was admitted by:
   its pool's FIFO, then the share's and the running slots' round-robin by cluster
   (`search_es::thread_pool::remote`; the node's side is `NodeSlots`, implemented by its
   request lease). The waits are every call to an inference endpoint (a `semantic_text`
   write's embeddings, up to `roll.inference.max_timeout`, 120 s; an `inference` or
   `text_embedding` ingest processor; a search's query embedding; `_inference` itself, the
   rate limiter's wait included; a non-streamed chat answer's whole read of the model's stream,
   one wait for the answer, its chunks' small decode outside the slots as a streamed answer's), a
   `_reindex` from a remote cluster's pages, and a by-query run's throttle delay. A JWT realm's key fetch (and the wait for another request's fetch of
   the same keys) gives back the node's slots but keeps the request's pool slot, which is its
   cluster's own and taken before authentication. So tenants whose endpoints are slow hold no
   node slot at all, however many there are: before, two of them held every write slot of any
   node (each cluster may take all but one).

   CPU work stays inside the slots. A request with branches running at once (a by-query run's
   slices, a bulk's embedding calls in one wave: `thread_pool::join_branches`, nested too: a
   slice's own wave) gives them back only while every branch waits, and a branch whose wait
   ends takes them back before it goes on, one take-back at a time per request, so a request
   never queues twice for the same slot. A fan-out's last branch to end is its caller going on,
   so nothing is given back for it. A fan-out of a request that isn't `join_branches` would give
   the slots back while its other branches run (and then its own branch's CPU too); a debug
   build fails such a wait (more waits than branches), and none exists today.
   A wait answered at its first poll (a cached answer) gives nothing back, so fast endpoints
   pay no queue turn. A wait dropped before its end (a cancelled or timed-out remote
   `_reindex`, chat's retrieval timeout, an alerting monitor's `_execute` limit) leaves the slots
   owed, and the code that goes on takes them back first (`thread_pool::settle`); a debug build
   fails a request that ends owed. The embeddings are applied, mapped and indexed after the slots are
   back, and a bulk's items to one shard still apply in order. Elasticsearch's bulk inference
   filter likewise calls the endpoints before the write reaches its `write` pool. A request
   coming back from a wait queues in its pool like any other and counts in its `queue` (and
   toward `queue_size`), but it's never refused; the pool's task time counts only the spans a
   slot was held. An internal call (`rest::handle` inside a handler) runs inside its caller's
   slots: its waits and fan-outs are the caller's own, and a pool slot it takes is given back and
   taken back with the caller's. Every pool slot comes back first (in a fixed order: `search`,
   `write`, `get`, `analyze`), then the node's, as the server admits a request; an internal call
   that has to queue for its pool queues as a remote wait, holding none of its caller's slots
   while every branch of the request waits (a branch that queues while a sibling runs keeps the
   node's slot until every branch waits: held by running work, not a cycle). The fixed order
   holds at take-back. At an internal call's admission it holds only because an internal call
   takes no pool ranked above one its request holds (a write's enrich reload: `write`, then a
   `_search`; a debug build fails one that does), since the slot it's granted is held while the
   request takes back the rest. So, while every branch waits, a request never holds a node-wide
   slot while it queues in its cluster's pools: before, a
   `_search` taking back its `search` slot then the node's, and a chat answer or watch
   `_execute` taking back the node's then its internal `_search`'s `search` slot, could each
   hold what the other queued for and stall every running slot of the node. An internal call (EQL's point in time and
   pages, SQL's and MVT's `_search`) whose request holds a slot of the same pool already runs on
   that slot instead of admitting again, so
   callers holding every slot never wait on their own internal calls. Such a call counts as no
   task of its own (the pool's `active`, `completed` and task time count its caller once), and
   internal calls a request makes in parallel branches share its one slot. The rule that keeps it free of deadlock: nothing held across such a wait (a
   lock, a turn) is what another request waits for while it holds slots, so a wait for another
   request's remote wait is inside the wait too. A cluster's `max_in_flight` still bounds how
   many of its requests wait at once.

   **A write whose client goes completes**, as Elasticsearch's does: Elasticsearch cancels
   only searches when their connection closes (`RestCancellableNodeClient`), and runs every
   other request it received to its end. So a `_bulk`, a single-document write (`_doc`,
   `_create`, `_update`, a delete), a by-query run, an index's creation or mapping, a `_flush`
   or a snapshot taken with `wait_for_completion` lands whole. Once the node has the whole
   request, a write runs on a task of its own holding its lease
   (`search_server::node::Lease::acquire_and_serve`): dropping the connection drops only the
   wait for the answer. The lease keeps the request in flight until the write ends and is
   durable, so its cluster's `max_in_flight` permit stays taken and no unload runs under it.
   While it waits on an endpoint it holds no pool or node slot, as above. What it holds is the
   permit, the task and the endpoint call, and it takes the slots back for the work after.
   A call to an inference endpoint completes too, as Elasticsearch lets it answer. Searches (and
   an async search's submit) still stop with their client, as on Elasticsearch. So does a
   `POST` known to only read: its listed action reads (`indices:data/read/…`, `…:monitor/…`;
   never an action guessed from the API's name; `search_es::rest::on_disconnect`). Stopping it
   changes nothing a client can see, and anything not known to read completes. A
   write whose client went away has no connection left, so a graceful stop's HTTP drain doesn't
   wait for it: `Node::shutdown` does, up to its deadline, then unloads by force.
5. **Flush** writes refreshed segments to the local cache and object storage, writes the shard
   manifest (the commit point: segments, live-docs generations, max seq_no, mapping version) and
   trims the WAL. It runs when the WAL holds `index.translog.flush_threshold_size` (512 MiB) for
   the shard, on `_flush`, and before a cluster unloads.
6. **Merges** (tiered policy, Lucene's defaults) run in the background only while a shard is
   being written. Merged segments are reordered (bipartite graph partitioning) when
   `index.sort` is not set, which shrinks postings and speeds up queries.
   - **Threads.** A persistent shard with merges to do runs one on its *own* thread. At most
     `cores - cores / 2` shards hold one at once on a node; a shard past that waits for the next
     to free up. Merges beside a shard's own one (up to `clamp(cores / 2, 1, 4)` at once per
     shard, Elasticsearch's `max_thread_count` default) each take a *pool* thread from the
     node's `cores / 2` (`search_index::merge::budget`; `--merge-threads` on search-dev, 0 for one
     merge thread per shard). A pool thread takes the shard's smallest queued merge and the own
     thread the oldest, so pool threads turn over quickly and a max-sized merge runs on the own
     thread. When the own merge ends first, a pool merge becomes the own one and its pool thread
     goes back. A merge's fan-out (BP reordering's and HNSW graph building's threads, up to 8)
     beyond its own thread is borrowed from the pool too, and a merge on a pool thread fans out
     to none. Forced merges run on their request's thread (below). So a node runs at most
     `cores + max(1, cores / 8)` merge threads: Elasticsearch 9.1's merge pool of `cores` plus its
     `force_merge` pool. Workers start only when merges queue up and the budget would run one,
     so a shard indexed slowly merges on one thread.
   - **Priority and throttle.** Merge threads and the background buffer conversions
     (`search-flush`) run at nice 10 (`search_index::cpu::background_priority`, once at thread
     start; their fan-out inherits it), so request threads win the CPU when both want it; a
     thread that can't lower itself logs it and runs on. Forced merges run on their request's
     thread and keep its priority. A shard written faster than it merges is throttled as
     Elasticsearch's `InternalEngine` does (`EngineThreadPoolMergeScheduler`, `IndexThrottle`):
     with more merges in flight (queued or running) than `max_merge_count` (the shard's merge
     threads + 5), its index and delete ops run one at a time until no more than that are left
     (9.5.5 stops there, not one below); replay isn't throttled. Elasticsearch 9.1+ also waits
     until its merges' I/O rate limit has risen to its maximum before it throttles, while
     `index.merge.scheduler.auto_throttle` is true (its default; with it false the count alone
     decides there too); roll's merges have no I/O rate limit, so the count alone decides. The shard keeps a clock of it
     (`Shard::indexing_throttle`): `_stats` and `_nodes/stats` report `indexing.is_throttled`
     for the shard and for every total it is part of, and `throttle_time_in_millis` as the
     wall-clock time the throttle has been on, the running period included, whether or not a
     write waited; a response reads each shard's clock once (`engine::ThrottleReadings`), so
     its totals are the sums of its shards' also while the clock runs (compatibility.md, "Operations"; measured in docs/benchmarks/search.md, "The
     indexing throttle on a starved shard"). The time is kept with the shard's other indexing
     counters across an unload.
   - **Fairness.** The pool is split evenly, rounding up, at each level of payer → tenant →
     cluster → shard among those with a merge running. The payer is the person a cluster counts
     toward (its owner, else who made it in a project; per-person caps and usage count the
     same), the tenant its project, else that person; the operator's clusters are payers of
     their own. With two people merging, neither holds more than half the pool, however many
     projects and clusters each has. Own threads past the node's cap go to the waiter whose payer
     holds the fewest; forced-merge slots too, and among payers holding equally few, to the one
     granted a slot longest ago, so payers take turns however many calls one has queued. A share is checked when a merge or fan-out starts
     and never taken away mid-merge: when a second person starts merging, the first one's pool
     threads stop after their current merge, so a newcomer waits at most one (pool merges being
     the small ones).
   - **Memory.** A merge reserves what it may hold before it starts
     (`search_index::merge::budget::merge_bytes`), and BP is held to its part:
     - when it BP-reorders (2^18 documents and more), BP's forward index: the postings BP will
       keep (those of terms in 4,096 documents or more) are counted from the inputs' term
       dictionaries merged term by term (doc freqs, no postings; deleted documents count, so the
       count is never low), and BP's RAM budget is set to 4 bytes each. BP builds its forward
       index in two passes over the postings: it counts each document's kept postings, then
       writes the term ids straight into each document's row, so it allocates one `u32` a kept
       posting, once, at its exact length. Past the budget, the merge is written in its merge
       order and counted in `_stats`
       (`merges.bp_skipped`, roll's own, shown once it happens). Capped at 768 MiB (a merge
       whose estimate is past it with no deleted documents isn't planned with BP); plus a 128th of
       the budget (each thread's per-term arrays) and 24 bytes a document (offsets, unit starts
       and order, and one bias scratch across BP's threads);
     - the writer: up to 64 MiB in each of the five spill streams a segment writer grows side by
       side, never more than the data it writes, and for vector fields the HNSW graph (about
       `8m + 52` bytes a vector);
     - BP frees its forward index before the writer starts, so a merge reserves the larger of the
       two, plus 16 bytes a document of doc maps that both phases hold.

     Merges share an eighth of the node's memory budget, and an eighth of that is kept for
     *small* merges (those reserving at most half of it: a written shard's first-tier merges),
     so a large merge never stops the small ones that keep the segment count down:
     - a natural merge is planned to fit the rest (`MergeBudget::largest`, seven eighths): BP is
       left out when its phase doesn't fit (written in its merge order and counted in
       `merges.bp_skipped`, as when BP outgrows its budget), then its spill streams keep less in
       memory (1 MiB each at least). Only HNSW graphs and doc maps can leave it over;
     - a large merge starts only while it fits in that share beside the large and forced merges
       running and the small ones past their room, or alone among large merges (one always may);
     - a small merge starts while it fits in the small merges' room, or in what the large ones
       leave of theirs.

     So natural merges hold at most the eighth, except one large merge alone past its share,
     beside which small ones hold at most their room. A shard refused waits like one refused an
     own thread. Forced merges always start (their slots bound them) and count against the large
     merges' share. The reservations count against the node's memory budget, so its unloads see
     them, and an unload stops them (below). Measured on a merge of 2^18 documents:
     docs/benchmarks/search.md, "Merge threads"; the stall the kept room ends: "The scale runs".
   - **Unloads** stop a cluster's merges without waiting: none starts, running ones abort at
     their next write or BP check and give back their threads and memory, and nothing they
     produce is installed or left behind; the unload commits the segments as they are. A merge
     creates its file under the shard's merge lock after checking the stop flag, so none
     recreates a staging directory an unload removed. The same happens when the last handle to a
     shard drops, and a shard gone while waiting for a thread leaves the wait list (a shard opened
     again at its place, after `_close` and `_open`, waits anew).
   - **Failures.** A merge that fails (an error, or a panic, which fails it alone) removes its
     partial file and gives back its threads and memory, and its segments sit out of natural
     merges while the shard's other merges go on. Each segment waits by its own count of failures
     (1 s, doubling up to 17 min), and the segments of one failed merge come back by bisection:
     those failed fewer times than the most-failed first, or with no difference, the lower half;
     a segment a whole wait past its deadline comes back anyway (so once merges stop failing,
     everything merges again). The healthy ones merge without a bad one, which keeps failing and
     waits longer each time. Each failure logs one line and counts in `_stats` (`merges.failed` and
     `merges.last_failure`, roll's own, shown only once a merge failed).
   - **`_forcemerge`** waits for one of the node's `max(1, cores / 8)` forced-merge slots
     (Elasticsearch's `force_merge` pool), handed out fairly by payer, only when there is
     something to merge (otherwise it answers at once) and before it claims any segment. It waits
     and merges off the async runtime's workers (`block_in_place`), so it never stalls other
     requests, and reserves its memory and borrows its fan-out like any merge.
   - **Billing.** Merges aren't metered: their CPU and memory are roll's cost (about a third of
     indexing CPU when merges keep up: 105 µs a document against 68 on one thread,
     docs/benchmarks/search.md, "Merge threads"). Neither are the background buffer conversions
     and refreshes: together with merges, 43-61% of a node's CPU while one tenant floods it
     (docs/benchmarks/search.md, "Writes on idle CPU"). The fairness rule bounds how much of a
     node any one person's indexing drives. Whether to bill them is a pricing decision still open.
   - **Durability** is unchanged: a merge installs its segment under the shard's writer lock, and
     only a flush's commit (segments, live docs and the checkpoint captured in one critical
     section) makes it durable in the manifest.

## Read path

- A searcher is a point-in-time set of segments plus live docs. Searches across shards run in
  parallel on a bounded pool: query phase per shard (top-k plus aggregation partials), reduce,
  fetch phase (`_source`, stored fields, highlighting, `docvalue_fields`, `fields`, inner hits).
- Segments are read through `search-codec` readers over memory-mapped files in the local cache.
  A shard opening on a node where its segments aren't cached fetches them from object storage in
  parallel first; small segments are fetched whole, and large segments' term dictionaries and
  skip data come first so a query can start before the postings finish downloading.
- Scoring is Lucene's BM25 (`k1 = 1.2`, `b = 0.75`, the same norm encoding and idf), so scores
  and orderings match Elasticsearch to the float. Top-k disjunctions use block-max MaxScore and
  WAND; conjunctions use block-max skipping; `track_total_hits` defaults to 10 000 as in
  Elasticsearch, which lets the pruning work.
- Field sorts prune with the first key's points tree or terms (Lucene's competitive iterators).
  Docs that arrive against the sort (logs indexed oldest first, sorted `@timestamp` desc) would
  each beat the queue's worst entry, so a numeric first key is collected in bands of its values:
  the points tree names an edge with about twice the queue's expected matches past it, only docs
  inside it compare against the queue, the pruner skips the rest once the count passes its
  threshold, and the segment runs again for the next band if this one came up short. Later
  passes count nothing, so hits, ties and totals are a single pass's (`search-index`
  `collector/top_field.rs`, `Band`).

## Language analysis data

The analysis plugins' data ships inside the binary and is read in place: a table nobody uses is
never paged in, and none of it is decoded onto the heap at startup.

| data | used by | size | licence |
| ---- | ------- | ---: | ------- |
| Apache Commons Codec 1.15's Beider-Morse rules and Daitch-Mokotoff rules (`phonetic/data/`) | `phonetic` (parsed on first use per name type) | 234 KB | Apache-2.0 |
| Lucene's Polish stemmer table `stemmer_20000.tbl`, converted by `tools/gen_stempel.py` | `polish_stem`, `polish` | 763 KB | Apache-2.0 |
| Lucene's Polish stop words (from Carrot2) | `polish_stop`, `polish` | 2 KB | BSD |
| `morfologik-ukrainian-search` 3.7.5's `ukrainian.dict` (from dict_uk; GPL/LGPL, CC BY-NC-SA 4.0 or Apache-2.0, used under Apache-2.0) | `ukrainian` | 6.6 MB | Apache-2.0 |
| Lucene's Ukrainian stop words | `ukrainian` | 16 KB | Apache-2.0 |
| Lucene 10.5.1's Kuromoji dictionaries (built from IPADIC mecab-ipadic-2.7.0-20070801), packed by `examples/gen_cjk_dicts.rs` (`kuromoji/ipadic.dict`) | `kuromoji_tokenizer` and the `kuromoji` filters and analyzers | 3.9 MB | IPADIC licence (NAIST), Apache-2.0 |
| Lucene 10.5.1's Nori dictionaries (built from mecab-ko-dic 2.1.1-20180720), packed the same way (`nori/mecab-ko-dic.dict`) | `nori_tokenizer` and the `nori` filters and analyzer | 6.1 MB | Apache-2.0 |
| Lucene 10.5.1's smartcn dictionaries (`coredict.mem`, `bigramdict.mem`, derived from ICTCLAS) (`smartcn/hhmm.dict`) | `smartcn_tokenizer`, `smartcn` | 2.8 MB | Apache-2.0 |
| Lucene's Japanese stop words and stop tags, romaji map and Chinese stop words | `ja_stop`, `kuromoji_part_of_speech`, `kuromoji_completion`, `smartcn_stop` | 23 KB | Apache-2.0 |
| ICU4J 77.1's normalization data (`nfc`, `nfkc`, `nfkc_cf`, `nfkc_scf`, `uts46` `.nrm`) and Lucene's `utr30.nrm` (`icu/data/`) | `icu_normalizer`, `icu_folding`, `icu_analyzer`, the CJK engine's NFKC | 321 KB | Unicode-3.0; Apache-2.0 |
| ICU4J 77.1's root word break rules (`word.brk`) and Lucene's `Default.brk` | `icu_tokenizer` | 46 KB | Unicode-3.0; Apache-2.0 |
| ICU4J 77.1's dictionaries `thaidict`, `laodict`, `khmerdict`, `burmesedict`, `cjdict` | `icu_tokenizer` (Thai, Lao, Khmer, Burmese, Chinese and Japanese runs; Korean runs use `cjdict` too) | 3.0 MB | Unicode-3.0 |
| ICU4X 2.3's compiled collation data (`icu_collator_data`) | `icu_collation`, `icu_collation_keyword` | compiled in (1.9 MB with the ported code) | Unicode-3.0 |

Measured on release `search-dev` builds (2026-11-14): `analysis-phonetic`, `-stempel` and
`-ukrainian` add 7.9 MB to the binary and `analysis-icu` 5.3 MB; an idle node's resident set is
the same with and without them (25.9 to 26.7 MiB across builds); the first use of every
phonetic encoder, the `polish` and the `ukrainian` analyzers adds 4.1 MiB (mostly the
Beider-Morse rules, parsed once per name type), and of every ICU component 2.6 MiB.

The code that reads them ports Apache Commons Codec (Apache-2.0), Lucene's Egothor stemmer
(Apache-2.0), Morfologik 2.1.1 (BSD) and ICU4J 77.1's `Normalizer2Impl`, `RuleBasedBreakIterator`,
dictionary break engines, `BytesTrie`, `CharsTrie` and `CodePointTrie` (Unicode-3.0). New crates:
`icu_collator`, `icu_locale_core`, `icu_collections` and `icu_properties` (with its `unstable`
`UnicodeSet` parser) from ICU4X 2.3, all Unicode-3.0.

The three CJK dictionaries are zstd-compressed (12.8 MB of the binary) and decompressed once per
process on first use, into memory every index and cluster on the node shares: a node that never
analyzes Japanese, Korean or Chinese text keeps its resident set (24 MiB idle for `search-dev`,
unchanged), and the first use adds about 24 MiB (Japanese), 38 MiB (Korean) and 5 MiB (Chinese).
`tools/cjk_dicts.sh` regenerates them from Lucene's jars: its `DumpDicts.java` reads out what only
Lucene can (the FSTs, smartcn's serialized tables), the FSTs are rebuilt with the `fst` crate
(MIT/Unlicense) and the connection costs are stored with duplicate rows and columns folded
(mecab-ko-dic's 3,822 × 2,693 matrix has 1,902 × 1,908 distinct values: 7.3 MB in memory instead of
20.6); every other Lucene dictionary file is kept byte for byte. The analyzers port Lucene's
`org.apache.lucene.analysis.morph`, `.ja`, `.ko` and `.cn.smart` packages (Apache-2.0).

## Idle cost

- **A cluster** with no request for `--search-idle-unload` seconds (300) is unloaded: the node
  waits for its WAL to be durable, flushes any unflushed shard, drops its readers, buffers and
  caches, and keeps only a directory entry. The next request wakes it: read its metadata, open
  shard manifests (a few small objects), memory-map cached segments. Waking a small cluster takes
  a few milliseconds when its segments are in the local cache and one object-store round trip per
  segment when they are not.
- **A node** with no loaded cluster runs no background loop: refresh, merge, WAL and metering
  timers exist only while a cluster that needs them is loaded. `rolld` returns freed memory to
  the OS (mimalloc collect on park).
- **Background jobs** (a started transform's triggers, OpenSearch ISM jobs) run on the cluster's
  job scheduler while it is loaded, and keep their schedule in the cluster state. When a cluster
  unloads, its earliest due time goes in the catalog (`search_clusters.wake_at`); every
  `job_wake_interval` (15 s) the node a due cluster's lease is placed on loads it, the scheduler
  runs what came due, and the idle unload puts it back to sleep, billed as loaded time. A wake
  refused because the cluster is moving between nodes leaves it due for the next look; one that
  fails is tried again a minute later. A cluster without jobs is never woken: the only standing cost is one catalog query per node.
- **Search analytics** (README, "Search analytics") cost a search one relaxed load while no index
  has them on. Recorded buckets wait on the cluster (`search_es::analytics`) for the 60 s metering
  pass, which already runs, with the request metrics and slow logs (`Node::take_observations`);
  an unloading cluster hands them to the node's carry-over, so a sleeping cluster holds and
  writes nothing.
- **Local disk** is a cache with a byte budget (`--search-cache-bytes`). Evicting a segment is
  always safe: every segment in a manifest is already in object storage.
- **The embedding model** (multilingual-e5-small, `search_server::embed`) is fetched on the first
  input any cluster sends the node, loaded then, and dropped after `--search-embed-idle` seconds
  (300) without inputs; its workers sleep on a condition variable. A node whose clusters don't
  embed never fetches or holds it.
- **The audit log** (README, "Audit log") writes nothing for a cluster nothing happens to: a
  node's flusher runs only while entries wait (5 s batches, one object each, under
  `search/c/<cluster>/audit/`), reading it never wakes the cluster, and a wrong cluster password
  is recorded without waking it.

## Branching

`branch(parent, child, at?)`: flush the parent's shards, then write the child's cluster metadata
and shard manifests pointing at the parent's segments and live-docs generations. Nothing is
copied: live-docs objects are immutable and uniquely keyed, so a side that deletes afterwards
writes a new generation and the other keeps reading its own. Point-in-time
branches (`at`) replay the parent's WAL up to that time into new segments for the child. Garbage
collection deletes a segment object only when no manifest of any cluster references it.

The branch's row takes the name before anything is written under it, hidden from every lookup
(`deleting`, with its own name in `stored_as`) and claimed as a delete claims its cluster
([Deleting and restoring](#deleting-and-restoring)). It's shown once the copy is whole, in one write
that checks the claim and the owner's caps. So two that want one name never write over each other,
and whoever doesn't get it clears nothing there. A branch that fails goes at once with what it
copied; one whose node died goes with the sweep, once the claim lapsed.

Branches nest: a branch of a branch is the same manifest copy, its `parent_id` the middle branch,
and deleting any cluster in the line leaves the others working (their manifests and pins are their
own). A point-in-time branch replays its parent's WAL, so an `at` before a change the parent made
to itself (roll previews' masking, which rewrites masked documents and expunges the originals)
rebuilds the state before it: copy a masked branch without `at`, after the masking finished.

How far back `at` reaches is the parent's own window (`history_s`, else `--search-history`, at
most `--search-history-max`): its owner keeps its replaced commit points and states that long
(`Store::set_history_window`, set from the cluster's spec as it loads and changes), and garbage
collection keeps their WAL ranges and deleted shards' history by each cluster's window, read from
the catalog before every pass. A node that writes a cluster it hasn't been told about keeps the
default; the window only ever decides how much history is kept, never what a commit point holds.
A window that grows keeps more only from then on: the catalog's `history_from` and the store's
oldest retained state (`Store::history_floor_ms`) bound `at`, so a moment the shorter window
pruned is refused rather than read as empty. The store's floor sees cluster states only; a shard's
history (an older commit point's WAL, a deleted index's tombstoned history) is kept by every node
pruning by the fleet's largest window (`Store::set_node_windows`, from `search_node_history`), so
`history_from` holds for it too.

**Resetting in place to a moment** (`Control::reset_at`, README "Backups and history") is a
point-in-time branch and a reset from a copy, run as one operation on the cluster's owner under
its lease: the cluster is locked out and unloaded; its undo copy is branched from it as it is
(a catalog row, `expires_at` set); a point-in-time copy of it at `at` is branched under a name no
cluster can have (`reset_<id>_<ms>`: `_` isn't allowed in names; the reset is marked on the
cluster's row first, with that time, so what a crash leaves is found and removed, by the purge
sweep under the cluster's lease and operation); `Store::begin_reset` reads
that copy and records the reset (its own copies of the commit points, cut where the copy's WAL
ranges were cut, at `at`, so nothing written later replays); the point-in-time copy is deleted;
the cluster's next load carries the reset out through the manifests' compare-and-swap. Security
and settings come from the cluster's current state (`search_es::branch::reset_state`), its
indices from the copy. A failure before the record changes nothing and removes the undo copy.

## Deleting and restoring

A cluster's storage is keyed by its name (`search/c/<name>/`), and a deleted cluster's name is
free for its own tenant once the delete is done, so a delete moves the storage aside (`search-control` `Control::delete`):

1. **Delete.** The cluster is claimed by this delete (`claim`, renewed while it runs), hidden,
   locked out and unloaded (flushed). Its storage
   is branched to a name no cluster can have, `deleted_<id>_<random>` (new commit points naming
   the same segments, plus its pins and state; nothing is copied). Then, in one catalog
   transaction, its row becomes deleted, with `deleted_name`, `deleted_at` and `purge_at`
   (`--search-deleted-retention-days`, 7), if the claim still holds. Then the commit points under
   the old name are removed, and only then does the row's `name` take the kept name, which frees
   the real one. It's held from other tenants for 90 days (`search_held_names`: the project's it
   was, else its owner's or maker's, else the operator's; a branch's is its parent's project's), and
   a branch that takes it lets the hold go only once it's finished. Nothing made, branched or restored under it, on whichever node, can go with
   them. The row flip is the commit point: before it the cluster still exists and the copy is
   removed; after it, leftovers under the old name keep the name taken until the sweep below
   has cleared them. With a window of 0 nothing is copied: the row flips, due to be purged, and
   the purge follows at once. So a hidden row that isn't deleted has lost nothing yet: when the
   node died there, a sweep shows the cluster again as it was (`Control::sweep_hidden`), once the
   claim lapsed and no node has its lease. It says so (`delete_stopped`), and its storage costs
   nothing for the time it was hidden.
2. **Meanwhile** the row and its storage log stay, so the kept bytes are billed as storage;
   lookups, lists, wakes and the always-on loop see only live rows. Branches keep working: they
   name segments, not the parent.
3. **Restore** (`POST …/{id}/restore`) claims the row in one transaction (`claim`, `claimed_at`)
   and reserves the name it restores to in `name`, so no create takes it meanwhile; it fails
   with 409 when another cluster has it. It branches the kept copy back to the name, flips the
   row live (only if its claim still holds), then removes the kept copy. Under another name the
   password and API keys stay: the name is only the user, the key id's suffix and the host label.
   A restored cluster's point-in-time history starts at the restore (`restored_at`).
   **Keys revoked meanwhile stay revoked.** The restore brings the cluster's security back as
   it was, so a key revoked while the cluster was deleted (roll secrets or roll apps unlinking:
   `DELETE …/{id}/keys/{key}`, `Control::revoke_link`) would work again. So that route, on a
   deleted cluster its caller may see, keeps the revoke with the row (`search_revokes`, checked
   against the row in the same transaction, at most 1,000 per cluster) and answers 204; the
   restore applies them right after the row goes live, before it answers, and forgets each once
   done. One that fails stays, and the purge sweep retries it every 10 minutes. This was chosen
   over invalidating every link key at the restore: that would also kill the keys still linked,
   whose managed values roll secrets keeps until their next rotation, and a user's own data
   keys. It fails safe the same way: the route answers 204 only once the revoke is committed,
   otherwise an error that roll secrets' sweeper retries (as for a live cluster).
4. **Purge.** After `purge_at` a sweep (every 10 minutes; on a fleet one node at a time,
   `singleton:search-purge`, as garbage collection is placed) claims each due row the same way,
   removes the kept copy with `Store::delete_cluster` (commit points, state and pins; segments
   only through garbage collection, which keeps whatever a branch's manifests name), then the
   row and its usage, only if its claim still holds.

Restore and purge never run on one cluster at once: each needs the claim, taken by a
conditional update in a serializable catalog transaction shared by every node, and each
finishes only while its claim holds. A claim lapses after 15 minutes (its node died). While
the work runs its node renews the claim every minute; when the claim is somebody else's, or no
renewal worked for 5 minutes, it stops, asked before each object it deletes or writes too, and
clears nothing more (`search-control/src/claims.rs`). So one that hung never touches what a second
one made live. A
delete or a restore that crashed leaves storage only under the name its row still reserves. The
sweep clears it once the claim lapsed and frees the name (`Control::clear_left_names`), and so does
a restore before it copies.

## Multi-tenancy and authentication

A request finds its cluster by, in order: Basic auth username (`<cluster>` with the cluster's
password, or `<user>@<cluster>`), `Authorization: ApiKey base64(id:secret)` where the id names the
cluster, `Authorization: Bearer <cluster>_<secret>`, or the TLS SNI/`Host` label under the node's
domain (`<cluster>.search.<domain>`). Secrets are compared in constant time. Each cluster has
request-rate and in-flight byte budgets so one tenant can't starve the node. Every cluster's
in-flight body bytes are charged to the node's budget too (`--search-max-in-flight-body-mb`,
4 GiB by default), so one person's many clusters can't hold more bodies than the node allows all
of them; a body past either budget gets Elasticsearch's indexing-pressure 429.

One memory account per request: what a request holds is charged as it is built to the
cluster's `request` breaker, and through it (a parent budget, `search_aggs::memory`) to the
node's budget, `Node::request_memory`, which only the operator sets. It is one budget with what
the loaded clusters hold resident: `--search-memory-mb` (else half of the host's memory, or of its cgroup's `memory.max` when
lower) covers
both, the reaper telling the budget what residents hold, so requests get what residents leave.
The node shares that room fairly (a cluster over its share grows only while an eighth stays
free) and refuses as Elasticsearch's `[parent]` breaker, in the cluster's own numbers; the
`request` breaker refuses as `[request]`. Both are a 429 `circuit_breaking_exception`. The tenant sets `indices.breaker.request.limit` (`-1` even), but
its effective limit is held to `--search-request-memory-max` (node setting
`roll.breaker.request.max_limit`, by default a quarter of the node's budget), so a few busy
tenants can't add up past the host. Aggregations (shard collection and reduces, composite and
`terms` included, so transforms and rollups too), buffered `_msearch` responses, snapshot
transfers and ES|QL all charge it; ES|QL charges each page of rows, group table and aggregate
state, sort buffer, join and lookup table and its result as they grow, from what they allocate,
and gives each back when it drops (`xpack/esql/memory.rs`), and its functions build strings
and multi-values through one bounded builder (`functions::Built`); kept async results and
cross-cluster contexts stay charged while they live. Requests can't be evicted, so past
`--search-memory-mb` in residents plus requests, idle clusters unload to make room for both;
a wake counts the newcomer's resident memory at once.

The embedding model is the node's, shared by its clusters (`search_server::embed`): a bounded
pool of workers (a third of the CPUs by default, optionally pinned); inputs cut to the bounded
start their 512 tokens come from and queued per cluster in jobs of about 1,024 tokens; turns by
owner first (the catalog's owner, in `ClusterSpec::owner`; clusters with no owner, the
operator's, share one turn), then by cluster, and within a cluster searches before ingest; a
caller that goes away cancels its jobs not yet started; queue caps per
cluster (inputs, bytes) and per node (bytes, tokens) answered with Elasticsearch's 429
(`es_rejected_execution_exception`); a cap on inputs per call; the model, a load in progress, the
queued inputs and the running jobs counted against the node's memory budget; and each job's
thread CPU time metered to its cluster. One detached task fetches, checks and loads the model
however many callers wait or give up, and a failed load is answered from a backoff (30 s,
doubling to 10 minutes) instead of being tried again by every call. The weights come only from the operator (a pinned URL or
a directory), checked by SHA-256.

APIs built on other APIs (EQL, ES|QL, SQL, PPL, graph, vector tiles, `terms_enum`, transforms'
preview, rollup search, downsampling, search applications, …) make their inner requests as
the client (`xpack::internal::as_caller`, set for every x-pack and opensearch-dialect API at
dispatch): those requests are authorized, and read under document and field level security,
as the client; only work on the cluster's own system indices uses `call_system`. Background
work runs as the user who set it up (`as_principal`): a watch as its user, a rollup job as its
creator, a transform as the user who put or last updated it. A superuser's requests and jobs
run with the cluster's authority, as before.

Secrets a cluster stores for later use are sealed in its state (`search-es` `seal.rs`): a
watch's HTTP passwords, headers (all but `Content-Type`, `Content-Length`, `Content-Encoding`,
`Accept`/`Accept-*`, `User-Agent`, `Cache-Control` and `If-*`), URLs (path and params: webhook
URLs carry their token in the path) and bodies that name a credential at their top level
(`routing_key`, `token`, `secret`, `password`, an API key), connector secrets, Fleet secrets,
inference endpoints' keys, and notification accounts' secure settings (Slack URLs, PagerDuty
keys, SMTP passwords: Elasticsearch's and OpenSearch's keystore settings, taken through
`PUT _cluster/settings` and kept apart from the other settings, each bound to its own name too:
`notify/secure.rs`). AES-256-GCM under a key derived from the deployment's `ROLL_SECRET_KEY` (rolld;
search-dev reads the same variable), a fresh nonce per value, and as associated data the
value's kind bound to the cluster's id in the catalog (`<kind>:<cluster id>`, plus the entry's id
for connector and Fleet secrets). The binding is per cluster (and per entry for those two), not
per field: a value moved to another slot of the same cluster's state opens there, which only the
cluster itself can do (clients can't give a sealed value). Snapshot repositories' credentials are
sealed under their kind alone, by design: they're the deployment's, restored with the cluster.
They travel sealed through cluster states and snapshots, and
are opened only to send a request or to answer that secret's own read API; a node with another
key, or another cluster, can't open them, and the error names neither the value nor the key.
`GET _watcher/watch`, `_execute` answers, the malformed-URL error and the watch records kept in
`.watcher-history-*` show each of a watch's secrets as `::es_redacted::`; a redacted value given
back on an update keeps the stored one only while the request goes to the same scheme, host
(lower case, punycode, no trailing dot) and port. Records written before that are index data a
branch copies, so a role's grant of `*` (an app's link, a preview's data key) doesn't reach
`.watcher-history-*`: only a grant that names a dot index (`.watch*`, `.watcher-history-*`, as
Elasticsearch's watcher roles do) or allows restricted indices does, through an alias over those
indices too, and `_has_privileges` answers the same. The by-query APIs narrow their wildcards to
the indices the caller may act on (as Elasticsearch's replaceable requests do), so
`expand_wildcards=all` doesn't take them past this, and the other APIs check their wildcards as
the request expands them. With no key, passwords, credential headers and secret stores' values are refused, unless
the node opts in for local development (`--search-allow-unsealed-secrets`): then they are stored
as given, as Elasticsearch does without `xpack.watcher.encrypt_sensitive_data`; a watch's URL is
kept as given there.

**Branches don't get their parent's secrets.** A branch's people aren't necessarily the
parent's (a branch-scoped token, the branch's own password, a preview's data key), and its
state is a copy of the parent's, so nothing sealed for the parent opens there. On a new branch's
first load (`branch::mark_inherited`) the connector and Fleet secret stores' entries are removed,
and inference endpoints' keys and inherited watches' secrets are replaced with a value that
never opens: using one answers 400 "this branch doesn't have the parent's …; set it on the
branch", before anything is sent. An inference endpoint the branch inherited answers "this
branch doesn't have the parent's provider key; set it on the branch" until the branch updates it
with a key of its own; a roll secret's `search-inference` sync names the parent and doesn't
reach the branch (a branch is no trusted copy to give a provider key to). A write on the branch
that changes such a field's text fails the same way, unless it says `X-Roll-Unembedded: drop`
(roll previews' masking sends it): then the new text is kept unembedded and the field's earlier
chunks and embeddings are dropped (they embed the old text, the real values a mask hides), so the
field doesn't match semantically on the branch. The header does nothing on a cluster that isn't a
branch or for an endpoint that can embed. `_update_by_query`, like `_update`, drops a
`semantic_text` field's embeddings when its script changes the field's text. A watch the branch
puts again is its own. The node is told on every load that a cluster is a branch
(`ClusterConfig::parent`), so branches made before marking, or marked before this rule, get the
same as they open (`seal::seal_leftovers`: on a branch, a secret that doesn't open as the
branch's own is taken out if it's byte for byte one of the parent's, in its current state or its
oldest kept one (sealing draws a fresh nonce, so an equal sealed value was copied), and sealed to
the branch otherwise, as one it made itself; if either state can't be read, every one is taken
out. The gap: a value the parent had when the branch was made, but replaced (rotated or deleted)
before its oldest kept state, is in neither state, so such a branch keeps it as its own. Branches
marked since binding never have that gap: their first load replaces everything they inherited. The ids taken out are logged. On any other cluster, one sealed before secrets were bound
to their cluster is sealed again, bound to it; should that fail, values under the bare kind
still open until the next load). A point-in-time branch so never keeps a key the parent
has since rotated or deleted. ES|QL data sources still refuse S3 secrets, as
Elasticsearch does without cluster state encryption. Users' passwords are hashes and API keys
are kept as hashes, never sealed.

A cluster's own admin password, which roll's control plane keeps in its catalog
(`search_clusters.password`), is sealed in the same way and bound to its row: the associated
data is `search_cluster_password:<cluster id>`. It is opened only as the row is read, to give
the node the cluster's credentials and to return the password once, on create and on rotation. A
branch or a rotation seals a password under its own row's id; a restore keeps the cluster's id
and so its seal. It can't be a hash: it's revealed to the cluster's people (`POST
/v1/search/clusters/{id}/password`), given to the node in the cluster's spec, and roll calls the
cluster with it. A password is never stored in the clear. With no `ROLL_SECRET_KEY`, a single
node seals passwords under a key of its own, made once at `<home>/search/key` (48 random
characters, mode 0600) and read back on later starts (it goes wherever `search.db` goes, backups
included: the catalog's passwords don't open without it); once the node is given
`ROLL_SECRET_KEY`, that key only opens what it sealed, and the catalog seals those passwords
again with the deployment's key as it opens. A fleet, whose catalog is the shared system
database, refuses to start search without `ROLL_SECRET_KEY`, since every node opens every
cluster's password. Rows an earlier version wrote in the clear are sealed as the catalog opens,
in one write that leaves nothing of them behind (`code_sql::Db::write_erasing`: on SQLite the
freed pages are zeroed and the WAL is checkpointed and truncated; on Postgres it's an ordinary
write, and the old row versions go when vacuum reuses their pages). A row an older node writes
in the clear later is sealed the same way the first time it's read. A sealed password that the
node can't open fails that read: the error names the cluster, but neither the value nor the key.
`Debug` output of a cluster, a node's credentials and a presented `Authorization` header prints
`<redacted>` in place of the secret.

### Key rotation

After the deployment key rotates (docs/secrets.md, "Key rotation"), the previous key
(`ROLL_SECRET_KEY_PREVIOUS`) still opens what it sealed, and search seals all of it again with the
new key (`search-control` `reseal.rs`). When the previous key can go is docs/secrets.md's to
say. Only a node that seals with the new key does this: one where an older key opens and no next
key is set. Search keeps sealed values in two places, and each gets a pass that fits it.

- **The catalog.** Clusters' passwords, remotes' credentials, export targets' headers and alert
  rules' webhook secrets go through roll-keyring's shared sweep (`roll_keyring::reseal`). It takes
  pages of 250 rows in one write each, and replaces each value only while it's still the one read;
  a pass that moved anything is confirmed by another, and only a pass that moves nothing counts.
  Each write leaves nothing of the values it replaced in the SQLite file (`write_erasing`). It
  keeps a cursor per current key in `search_reseal`. Every node may take a page. On a single node,
  values its own former key (`<home>/search/key`) sealed move onto the deployment's key the same
  way.
- **Each cluster's state.** Everything a cluster's own APIs seal is in its state in object
  storage: watches' HTTP secrets, connector, Fleet and inference secrets, ML Commons connectors'
  credentials, notification channels and secure settings, realms' secrets, browser keys' signing
  secrets, connectors' sensitive configuration and repositories' credentials (`search-es`
  `seal::reseal_cluster`, which lists every place). Only the cluster's owner may write that state,
  through its fenced state updates. So every load on a rotating node reseals the cluster in one
  state update and records it in `search_reseal_clusters` under the key's id. A load that finds
  nothing to do on a cluster with a record that counts (below) writes nothing.
  - **After the cluster serves.** The reseal runs once the instance is published, on the task
    that reconciles the load, so the request that woke the cluster never waits for the walk over
    its state (or for the state's write to object storage).
  - **Until it has run.** The old-key values in the state open with the previous key, as they did
    before the load: nothing reads differently. The cluster has no record, so it counts as
    `pending` and `resealed` isn't `"all"`. The record is written only after the state update.
  - **While requests run.** A cluster's state changes only in its state updates, one at a time.
    The reseal is one of them, over the state as it is then: a value sealed before it is replaced
    there, and a new value sealed after it is the new key's already.
  - **A value an update keeps.** Some updates carry a stored value they read before their own
    state update: a watch put back as `GET` showed it (its secrets redacted, with `if_seq_no`),
    an inference endpoint updated without its key. One prepared before the reseal and saved after
    it would put the previous key's value back, in a cluster already recorded as done. A JWT
    realm put back with its secrets redacted keeps one the same way. So on a rotating node every
    state update seals again what it changed of the state it's about to save
    (`seal::reseal_changed`, in `Cluster::update`): no update saves a value under the previous
    key, whatever it carried.
    - **What an update goes over.** Only the sealed families and repositories it changed. The
      state's families are copy-on-write, so one the update didn't touch is the very allocation
      the published state holds, and is skipped. What it holds is the cluster's own reseal's to
      do, which goes over everything.
    - **But for notification accounts' secure settings**, gone over in every update (a handful a
      cluster). A secure setting's seal is bound to state outside its family: an SMTP credential
      to the server its account names, which is a cluster setting (Watcher) or a notification
      config (OpenSearch). An account pointed at another server when the cluster's reseal ran has
      a credential no key opens, counted `unopened`. The update that points it back changes no
      sealed family, and the credential opens again from then on: that update seals it with the
      new key, where it would otherwise open with the previous key only until the cluster's next
      load. The cluster's record keeps the `unopened` it counted until its next reseal.
    - **A new place a value is sealed** goes in the one walk (`seal::each_sealed`), which the
      cluster's reseal and every update share. In debug builds a state update that leaves a
      sealed value in a family the walk doesn't go over is refused, naming the family, so the
      test that stores one fails. `seal.rs`'s fixture (`one_of_everything_sealed`) gets a line
      for it too: its test fails on a sealed value in the saved state that the walk doesn't
      visit.
    - **Cost**, only while the previous key is set. Measured once (2026-12-14, a release build,
      an in-memory store, a 412 KB state with 30 indices, 200 API keys, 20 watches and 69 sealed
      values; `seal.rs::reseal_in_every_update_cost`, the fastest of three rounds of 200 updates,
      on a shared host where the same case varies by about 8%):

      | One update that changes | Not rotating | Rotating |
      | --- | --- | --- |
      | nothing sealed (a mapping, an index, a setting) | 5.6 ms | 5.1 ms |
      | the watches' family | 5.2 ms | 5.9 ms (+14%) |
      | the API keys' family | 9.5 ms | 11.3 ms (+19%) |

      Going over every sealed value in every update instead took 2.6 ms more each (6.8 ms to
      10.4 ms, +54%, in the first run), whatever the update changed.
    - An ordinary update can so move values before the cluster's own reseal runs. Those aren't
      in the `resealed` count shown before `"all"`. The record and `"all"` are right.
  - **Only the loaded instance is recorded.** A reseal that waited for its turn can run on an
    instance unloaded meanwhile (a look that finds nothing to change saves nothing, so it
    succeeds there): it writes no record.
  - **One at a time.** A cluster's reseals take turns (its load's, the pass's for a loaded
    cluster, the pass's own wake): the second finds the state resealed and writes nothing.
  - **Unloaded first.** A cluster that unloads before its reseal ran, or under it, isn't a
    failure: it stays `pending` for its next load or the pass.
- **Sleeping clusters.** A sleeping cluster's saved state is written only by its owner, so it
  can't be rewritten without loading it. Every minute each node walks the catalog's live clusters
  that have no record that counts, by id. It reseals the ones loaded on it, and wakes the ones placed on
  it, one after the other.
  - **Pacing.** It wakes at most `--search-reseal-wakes-per-minute` a pass (6 by default). The
    passes start a minute after the last one ended. So a node with N sleeping clusters placed on
    it takes at least N / 6 minutes: about 2.8 hours for 1,000, and 2.3 days for 20,000. Slow
    loads stretch that.
  - **Room.** A node with a memory budget wakes one only while it has room for it without
    unloading another cluster. The room is the cluster's own size: what its shards held when the
    meter last measured it loaded (the newest `search_usage` interval with loaded time, less the
    16 MiB the meter adds for the cluster itself, which the node's budget doesn't count), and at
    least the 1 MiB any wake asks for. A cluster never measured (never loaded but by roll's own
    unbilled loads, as a branch nobody opened) is taken at the bytes it stores, the meter's own
    estimate for a cluster it can't see. A node with no cluster loaded wakes one whatever its
    size: there is nobody to take room from.
    - No room for one cluster doesn't hold up the others: the pass goes on to the sleeping ones
      there's room for while it has wakes left, and it still reseals the loaded clusters further
      on. The next pass goes on from the first cluster left.
    - A page (250) of the node's clusters with room for none moves the pass on to the next page,
      or back to the first at the catalog's end. They come round again.
    - A cluster larger than the room the node ever has free waits for its own next load, which
      reseals it. Until then it's `pending`.
    - The pace is at least 1.
  - **Billing.** These wakes are roll's, never the tenant's. No loaded time is billed unless the
    cluster does work of its own while it's up. A request, CPU or tokens are billed from the
    metering pass that counts them, so a request that joined the reseal's load goes unbilled for
    at most one metering interval (a minute). A task, job, sync or follower that keeps the cluster
    loaded is billed from the reseal's end. So is a load that roll's own background work (the
    load's reconcile, lease renewal, a memory-budget pass) holds for more than the 2 s the unload
    waits: billed until it idles out. A spend-capped cluster is woken too, as managing it is.
  - **At a spend cap.** A cluster at its spend cap stays at its cap while it's up for its reseal.
    The node holds a capped cluster's job scheduler on every load (the reseal's, and a load one
    of the control plane's exempt reads makes): no watch, monitor, transform, rollup, lifecycle
    or snapshot policy runs and no connector sync starts, whatever came due while it slept. The
    jobs stay due in its state. Raising or removing the cap lets the scheduler go at once, on an
    instance that's loaded too, and it runs what came due; so does the cluster's next load once
    the cap has lifted. Anything else of its own that would keep it loaded after its reseal (a
    follower's reads, a restore going on) ends as the cap's own pass ends it: the cluster
    unloads, unbilled, unless a request is in flight.
  - **Sleep again.** Each woken cluster is resealed by the pass that woke it, then unloaded
    again (the instance it woke, capped ones included) when nothing used it: no request since it
    woke or in flight, no task, job, sync, run or follower, and no one else holding it. That's
    checked again once it's closed. Otherwise it sleeps when idle, as any cluster does. An
    always-on cluster under no cap is woken billed, and stays loaded.
  - **Failures.** A cluster whose wake or reseal fails is tried again after a minute, doubling,
    at most an hour, and counted as `failing`.
  - **Elsewhere.** A cluster loaded or placed on another node is that node's to do. A cluster
    whose password no key here opens can't be loaded: it's a failure, tried again later in case a
    key that opens it comes back. The catalog's pass counts the password unopened once.

**Nodes still on an older key.** During a rolling deploy the old nodes keep serving after their
replacements started, and a blue/green deploy keeps them until they drain: they still seal with the
old key. Every node, rotating or not, runs roll-keyring's heartbeat for search's cursors
(`search_reseal`, prefix `search:reseal`) for as long as it runs, saying which key it seals with.
A node counts as live for five minutes after its last heartbeat (`roll_keyring::reseal::LIVE_MS`).

- The catalog's pass counts as done only if it began after every node on another key stopped being
  live. A finished pass that began earlier waits while such a node is live, and begins again once
  none is (roll-keyring's rule).
- A cluster's record counts the same way: only if it was made after the newest heartbeat of a node
  on another key, plus the window. While such a node may be live, sleeping clusters aren't woken
  (what it seals would need doing again). Once none is, every cluster recorded before is resealed
  again: woken, or at its next load.
- Records made before the window's end are dropped while the heartbeat that superseded them is
  still there, on every pass and as a node starts. So the rule still holds once that heartbeat is a
  day old and deleted.
- This sees only nodes that write heartbeats: deploy a build that has them before rotating.
- Cluster secrets are sealed into object storage, not into the catalog the heartbeats are in. So
  a node on another key that comes back from a catalog outage of over five minutes counts as
  stopped, and can seal into a cluster it loads for up to a minute before its next heartbeat says
  otherwise. The status can read `"all"` for that minute.

A value that no key opens is counted as `unopened` and left as it is, never an error that stops a
pass. That includes an SMTP credential whose account was pointed at another server since it was
set. Each alert rule with such a webhook secret counts once.

`GET /v1/search` shows the operator
`reseal: {key, resealed: "all" | n, unopened, finished_at, clusters: {pending, deleted_pending, failing}, waiting_until?}`.
`"all"` means that the catalog's pass is done by the rule above, that every cluster (deleted ones
kept for restoring too) has a record that counts, and that every value opened. Otherwise
`resealed` counts what the records that count and the catalog's pass moved so far: it can shrink
when a node on another key beats again, and grow back once its clusters are redone.
`waiting_until` is there while a node on another key may still be live. It's when that node stops
counting as live if it doesn't beat again, and until then `pending` stands still. It's about the key in `key` only: a node that
isn't rotating reports `"all"` for its own key, so compare `key` with the new key's id. When the
previous key can go is docs/secrets.md's to say.

What it doesn't cover:

- Deleted clusters kept for restoring aren't loaded, so they count as `deleted_pending` until
  they're restored (and loaded) or purged.
- Snapshots and a cluster's older saved states (its point-in-time history) keep what they were
  taken with. A secret restored from before the rotation opens only while the previous key is
  set. A restore into a loaded always-on cluster can bring such values back while its record
  counts.
- The web crawler's site verification tokens are a MAC under the current key alone, so they
  change with it, and verified sites are unverified at their next recheck until the new token is
  published.

### Document level security

A role's query, an API key's, or the filter of an alias that bounds a reader hides documents
from it (`search-es/src/xpack/security/dls.rs`). What such a restriction can read of an
index (its mapping, most of its settings, its aliases, the templates, pipelines, scripts and
synonyms) is changed only by a caller that reads every document of the index. One check
keeps that, in `Cluster::update`, where every change of the cluster state is committed:
[dls-invariant.md](dls-invariant.md) is the rule, what it covers, and the inventory of what
changes index metadata.

## Who sees a cluster

roll's control plane (`/v1/search`, `search-control` `api.rs`) answers the operator, roll's admin
accounts and signed-in people. search is a member product (docs/members.md): roll-access decides a
person's request, whether it comes from their session or a token of theirs, with the one
evaluator and search's catalogue rows. search adds no role checks of its own.

- **The operator and admins** see and manage every cluster. What they make has no owner.
- **A person** owns what they make without naming a project (`SearchCluster::owner`). Their grant
  reaches each of their own clusters with every action, whatever their projects say
  (`Resolvers::owned_fn`). A token of theirs reaches them only as far as its own rules do.
- **A project's members** reach a cluster that the project trusts, as their role there allows. A
  project trusts a cluster when the project is its home, or when the cluster belongs to one of the
  project's owners (`Workspace::trusts`). A cluster made with `X-Roll-Project` gets that project as
  its home and has no owner: it's the project's, so whoever made it loses it when they leave
  the project. Any cluster homed now is handed to the project this way (rolld's `on_homed`): a
  person's own one homed by hand (`PUT …/homes`), a branch a person makes, which takes its
  parent's home, or a home said again. A branch goes only in its parent's project: a create that
  names another one in `X-Roll-Project` is refused (400), and a branch that can't be homed there
  isn't made (it's deleted again, 503), so a copy of a project's data never lands in another
  project or stays its maker's. A home being settled (the cluster still a person's own)
  moves only with that person or the operator (403 for anyone else, its project's admins too),
  and a branch of such a cluster takes no home: it's that person's as well. A project's restore
  brings a kept home back only for a cluster that's the project's, one whose hand-over to that
  project is owed, or one whose owner is an admin or owner there once its members are back. That's
  decided inside the restore's transaction; the rest go with its kept rows, and those that come
  back are settled as what's kept from before is (below). A create is
  its maker's until its home hands it over, so a placement that fails leaves it theirs, never no
  one's. Canvases and homes keep a cluster by its id, never a name another cluster could take
  once it's gone (a name is resolved as it's placed or homed, and an owner answers for ids only; a
  node without roll search places none). rolld puts what's kept from before right at every start,
  before its API listens, and the homes again every five minutes. On a fleet only the node
  holding the singleton lease `search:homes` runs these passes, reading a page of rows at a time:
  - a ref kept by a name becomes the id of the cluster that name names, if that cluster existed,
    and wasn't restored, since before the ref was placed or homed; otherwise its places and homes
    go, deleted projects' too;
  - a homed cluster with an owner who's an admin or owner of the project is handed over, as is
    one whose hand-over was decided when its home was set and failed (recorded as owed in
    `search_handovers` before it's done, never inferred from times). That record is search's,
    written after the workspace's commit: a crash in between loses it, and then the home is
    dropped at the next pass and the cluster stays its owner's (it fails closed);
  - any other home of an owned cluster goes (that home only, in that project), logged at warn with
    the cluster's id;
  - a roll secrets search link by a name (the provider once took names, and now refuses them) is
    rewritten to the id that name names, when that cluster is on the link's project's canvas, the
    project trusts it (`Workspace::trusts`, as links are written), and it was made and last
    restored no later than the link was first written as it is now: its earliest version carrying
    that link, so editing a comment or tags doesn't move it (`Secrets::link_refs`). The rewrite is
    `Secrets::rekey_links`, audited as `link.rekey`. Any other link stays as it is and keeps
    failing visibly. Only the current versions are rewritten; older versions keep the name in
    their link, and rolling back to one is refused (400), as writing any link by a name is: link
    the key by id again instead.

  Until it's settled, a home whose cluster is still a person's own grants the project nothing
  (`Workspace::trusts` skips a home `Owners::has_person_owner` reports), on every node, whenever
  the pass runs; and only that person or the operator moves it. A stranger's cluster dropped on
  the project's canvas reaches nobody through it, and a purged
  cluster leaves every canvas. A project still home to live clusters, or to anything else, can't be
  deleted (docs/workspace.md): 409, or 503 when that can't be told. Inside the
delete's transaction, a home made in the project meanwhile, or one whose cluster came alive
meanwhile (a restore), refuses it too (409, try again). That check reads search's catalog on its
own, so the other half is search's: a cluster that comes back to life (a failed delete, a
restore) after its home project was deleted anyway keeps no home there, and is the operator's
(`Workspace::drop_kept_homes`).

  | role | what they may do to the project's clusters |
  | --- | --- |
  | viewer | read: settings, indices, documents, searches, metrics, logs, analytics |
  | developer | as viewer, plus write (documents, indices, mappings, synonyms, branches, restores) and reveal (`read` API keys, `append` ones (which need write too), browser keys) |
  | admin, owner | everything: settings, the console, `data` and `admin` API keys, the admin password, remotes, migrations, deletes, creates in the project |

  A cluster has no environments, but it can be protected as a whole (`protected`, as other
  products protect production): then only admins and owners change its data, and a developer
  only reads it (`Resolvers::protected_whole`, read per cluster; one that
  can't be read is a 503, unless the rules allow the request either way).
  A new cluster isn't protected unless its creator says (`protected` on create); an admin changes
  it with `PATCH`; clusters made before members are protected (nobody's role reached them then),
  branches too, until an admin opens them; a new branch never is, whatever its parent, and
  `protected: true` on a branch is refused (400). A developer's default reaches an unprotected one. A
  bulk that deletes, `delete_by_query`, a lifecycle setting and a `data` key (its role deletes
  indices and sets lifecycle policies) are `delete`, which only admins and owners have.
- **Anyone else** gets 404 for the cluster, worded as for one that doesn't exist (the name they
  asked for, never the id or project it resolved to). Lists hold only what the caller reaches:
  search narrows them by the gate's decision (`roll_auth::Reach`), and the gate filters the answer
  again. A cluster's `branches`, `parent_name` and remotes show only clusters the caller sees.

Per-person caps (`SearchConfig::person_caps`) count toward a cluster's owner, or for one made in a
project toward who made it (`made_by`, which grants nothing). A branch counts toward its parent's
owner, or when the parent has none, toward the person branching it. `made_by` keeps counting after
its maker leaves the project, until the cluster is deleted: caps bound what a person may cause to
be made, not what they reach.

Linking two clusters (`PUT …/remotes/{alias}`) takes administering both: the gate asks `admin` on
each, and search asks the same decision about the target. The link keeps who made it (an admin
account by its own `usr_…`, so it stops once they're no longer one; `operator` only for the
operator's token), and works
only while they still may administer the target, which roll-access decides again on every use
(`Access::person_reaches`): a removed or demoted member's links stop at once, though they stay
listed (not connected) for the cluster's admins to remove. It's also bound to the target's id. A
cluster's own endpoint (`PUT _cluster/settings`) may name only a cluster of the same owner, or one
a link that still holds points at.

On a fleet, a call about one cluster still runs on the cluster's owner node. The forward carries
the person's own credentials, and the owner node's gate decides again.

## Cross-cluster search

Links between Elasticsearch-flavor clusters landed in #347 and #389 (README.md, "Cross-cluster
search"): the remote issues a `cross_cluster` API key, the local cluster keeps it sealed in the
catalog (`search_remotes`), and each remote part goes to the remote's owner in process or signed,
with the local user's role descriptors in `x-roll-remote-access` (`Lease::handle` drops the header
from every request roll didn't make). The remote grants what the user's `remote_indices` allow and
the key's `access` allows, as Elasticsearch 9's API key based model does.

**OpenSearch-flavor links (design).** OpenSearch has no `cross_cluster` keys and no
`remote_indices`. Its clusters trust each other's transport layer (node certificates), the
coordinating cluster sends the user (name, backend roles, security roles, attributes), and the
remote authorizes that user by **its own** role mappings and role definitions: a user mapped on
the local cluster only is refused there.
roll keeps that behaviour where clients can see it, and replaces the node certificates, which
tenants don't hold, with a credential per link:

- *The credential*: an internal user on the remote, `roll-remote-<random>` (`Control::os_user`,
  the same path as `roll-key-` and `roll-link-` users), with a random password and a role of its
  own. That role is the link's ceiling: the link's `access` patterns (`search` names, default
  `*`, hidden and system indices left out as `cross_cluster` keys leave them) with `read` and
  `indices:admin/shards/search_shards` (a scroll, which doesn't minimize round trips, asks the
  remote for it), the read-only composite requests (`cluster_composite_ops_ro`: `_msearch`,
  scrolls, their items checked on their indices), and no other cluster or security permission. The password is
  sealed in the local cluster's `search_remotes` row and bound to that row (cluster, alias,
  target), as a key is now. It's never returned or logged.
- *A link user signs nothing in on its own*: its attribute `roll_remote_link` names the cluster
  it was made on (the remote's catalog id), and the remote authenticates it only on a link
  request (internal origin, with `x-roll-remote-access`; `opensearch::authenticate_link`). As
  plain Basic auth, or as a run-as target, it's refused, as Elasticsearch refuses a
  `cross_cluster` key from a REST client. A branch or restore of the remote holds a copy of the
  user, which doesn't authenticate there (another catalog id). The user the link sends never
  configures the remote's security, whatever it's mapped to there.
- *Who the part runs as*: `x-roll-remote-access` carries the OpenSearch identity (user name,
  backend roles, the internal user's own `opendistro_security_roles`, attributes; bounded by
  `MAX_REMOTE_ACCESS`). The remote resolves it as OpenSearch does: the security roles by name
  plus what its own mappings give the name and backend roles (`opensearch::mapped_roles`), each
  role as the remote defines it, so DLS, FLS and masked fields are the remote's; `${attr…}`
  variables take the attributes sent. The result is limited by the link user's role
  (`Effective::limited_by`). The local `admin` has backend role `admin`, which OpenSearch's
  default mapping gives `all_access` on both clusters, so the owner gets the ceiling. Any other
  user gets what the remote maps them to, within the ceiling.
- *Decision: the remote resolves the user, within the ceiling.* The other choice was to
  resolve the user's roles on the local cluster and send them along, as the Elasticsearch flavor
  sends role descriptors. That's tighter, but it answers differently from OpenSearch. There, a
  user mapped only locally is refused by the remote, and a user mapped only on the remote is let
  in. OpenSearch clients and the owner's own mappings expect that. The ceiling bounds what a link
  can ever reach, and its maker chose it while administering both clusters. The risk taken:
  the remote trusts the local cluster's word for who the user is. So anyone who can manage the
  local cluster's security (its owner, or a user given the security REST API) can assert any
  user or backend role, and reach the whole ceiling on the remote. That's OpenSearch's own
  trust model between clusters. A maker who doesn't want it narrows the ceiling.
- *Lifecycle*: as now. Only a person who may administer both clusters links through
  `PUT …/remotes/{alias}`, and `link_holds` is asked on every use. Unlinking, or deleting either
  cluster, deletes the user and its role (`revoke_remote_keys_of`; `roll-remote-` joins
  `KEY_USER_PREFIXES`). `linkable` becomes same flavor on both sides: Elasticsearch and OpenSearch
  can't link to each other, as they can't outside roll. A row remembers the flavor its credential
  was made for, and a cluster that switched flavor can't use a credential of the other kind.
- *What clients see* (checked on a private OpenSearch 3.9.0 pair, demo certificates,
  2026-11-26):
  - A remote part the remote refuses fails the whole request with the remote's 403,
    `security_exception` "no permissions for [indices:data/read/search] and User [name=alice,
    backend_roles=[], requestedTenant=null]", even beside a local index. With
    `skip_unavailable: true` that cluster is skipped instead, and the local hits stand:
    `_clusters` has only `total`, `successful` and `skipped`, no `details`.
  - The remote maps by the user's name and backend roles as sent. The user needn't exist there
    (a backend role mapped on the remote is enough), and nothing local is needed for remote
    indices (a user mapped only on the remote searches them). A local internal user's own
    `opendistro_security_roles` count on the remote too, as the remote defines those roles: a
    user given `readall` directly read the remote with no mapping there, whether or not a user
    of that name existed on it.
  - DLS variables take the attributes from the local cluster: `${attr.internal.tenant}` was the
    local user's value, not that of the remote user of the same name.
  - `_remote/info` for a connected link: `connected: true`, `mode: sniff`, `seeds`,
    `num_nodes_connected`, `max_connections_per_cluster: 3`, `initial_connect_timeout: 30s`,
    and `skip_unavailable` defaulting to `false` (Elasticsearch 9's is `true`).
  - Remote forms: `_search`, `_count`, `_msearch`, `_field_caps`, `_resolve/index`, scroll and
    asynchronous search work across clusters. A point in time over a remote index fails (400,
    `invalid id: [null]`). SQL and PPL find no `r:docs` ("no such index"). There's no ES|QL. So
    the OpenSearch flavor answers the first group across a link (roll has no
    `_plugins/_asynchronous_search` at all) and the rest as OpenSearch does.
- *What a link never reaches (round 2 of the review)*: whatever the ceiling's patterns, the
  remote keeps a link's user out of its dot-prefixed, hidden and restricted indices, hidden or
  system data streams and every alias over them (`Effective::off_limits`). The ceiling takes
  index names and `*` patterns only: no `${…}` templates (they'd be filled from the identity the
  linking cluster sends) and no `/regex/`. A link's user runs no inference on the remote
  (`inference::refuse_over_link`): a link reads data, it never spends the remote's models or its
  providers' keys. Today this flavor runs no inference for a query at all (`semantic` answers "not
  supported yet"; neural search isn't built), so the guard is for when it does. A loopback remote's indices are authorized as the cluster's own (`check_all`, on the groups
  `remote::plan` searches, so the check and the search never read an expression differently, and
  again where the search plans them, `authorize_loopback`, on the state it plans with),
  and a link's user can't name a loopback at all: it would read past the ceiling. A loopback's
  shards keep their real index (the alias is for display, `Target::cluster`), so field and
  document security, and a role's `_index`, apply as on the local index. A principal that
  isn't an OpenSearch user (the owner's per-index scope, a key) reaches no remote. DLS values
  substituted from a user's attributes are JSON-escaped.
- *Fan-out*: any local user can make the local cluster ask every linked remote (at most 20) in
  one request, as an OpenSearch cluster asks all its remotes. Each remote part runs on its
  owner and is charged there.
- *Tests*: one flow in search-control's tests. It covers: the owner's search across two
  OpenSearch-flavor clusters, a user mapped only locally refused on the remote part, a mapped user
  limited to the ceiling, the link user refused as Basic, and unlinking cutting it at once. The
  cluster's in-process fleet test gets a remote part on another owner.

## Client addresses and IP allowlists

A cluster can have an IP allowlist (`ip_allowlist`: at most 64 CIDRs, IPv4 or IPv6, each with an
optional description; empty means open). It works like Elastic Cloud's traffic filters and AWS
OpenSearch Service's IP-based policies. It filters the **data plane**: every request to the
cluster's Elasticsearch/OpenSearch endpoint, on any node and through the edge. The node checks it
in `Node::enter_from` as soon as it knows which cluster the request names (`search-server`
`allow.rs`). It runs before the credentials are looked at and before a sleeping cluster wakes. A
refused request gets Elastic Cloud's answer, 403
`{"ok":false,"message":"Forbidden due to traffic filtering"}`, the same for every cluster and
dialect. Wrong credentials from a refused address get that 403, not a 401, so a scanner can't
probe credentials or learn the flavor or version. A name that isn't a cluster still gets the
401 it gets today: whether a cluster exists can be told from outside, as on Elastic Cloud (404
from its proxy), and cluster names are DNS labels anyway.

**Managing a cluster** isn't filtered: `/v1/search` and the dashboard sit behind roll's own
sign-in and tokens, as Elastic Cloud's console and API aren't subject to traffic filters. A
cluster's settings (the allowlist among them), keys, alerts, usage, metrics and audit log are
reachable from anywhere (`search-control` `audit.rs`, `MANAGEMENT`), so a list that locks its
owner out can still be changed. Branching is filtered by the parent's list (a copy of its data),
on both routes that make one, and a branch's own list, when it differs from the parent's, needs
`admin` on the parent (`api::branch_allowlist`: the person's `Reach`, or an operator's token's
rules on the parent), so `write` can't make an open copy.

**What a person sends on to the cluster through roll is filtered**: the console, the per-index
routes, Discover, ES|QL, synonyms and the rest of `/v1/search/clusters/{id}/…` are that person's
requests to the cluster's API, as Kibana's are on Elastic Cloud, where it sits behind the traffic
filters. `api::audited` checks the list against the address rolld's gate decided
(`roll_auth::ClientIp`: the connection's peer, or a trusted proxy's header when roll-access names
one) before the route runs, on the cluster's owner, with the same `IpAllowlist::admits` the node
asks. A refused request gets 403 `{"error": "Forbidden due to traffic filtering: …"}` and an
entry in the cluster's audit log (README.md, "Audit log"). A route nobody classified is filtered.
On a fleet the node a person reached hands that address to the owner signed, in the forward's
`x-roll-code-client` (`cluster::on_owner`), and the owner's gate reads it from there: the owner's
check is the one that counts.

**roll's own requests** to a cluster run in process (`Control::call`, `Origin::Internal`), and on
a fleet are forwarded to the owner signed with `INTERNAL_CLIENT` in place of an address: jobs,
metering's sampling, migrations' copies, links' API keys, previews' masking, and any call that
came with nobody's address. No allowlist filters them. They say who they are for in two headers
only the node's own callers set (`x-roll-actor`, `x-roll-client-address`; the node drops both
from every request with another origin): the person and their address for a request made on
somebody's behalf, `roll` otherwise.
A linked remote cluster's part of a cross-cluster search (README.md, "Cross-cluster search") is
such a request too: it goes from the local cluster's node to the remote's owner in process or
signed, never through the public endpoint, so the remote's allowlist doesn't apply to it (and
the local cluster's has already admitted the client): a client the local cluster admits reads the
remote's data within the key's access, whatever the remote's own allowlist says. Only these calls may carry the link's
`x-roll-remote-access` header, which lets a `cross_cluster` key authenticate: the node drops it
from every request with another origin (`Lease::handle`); who authenticated is never a header at
all (`search_es::rest::Verified`, set on the request in process).
A link's search may ask for its aggregations partially reduced (`x-roll-partial-aggs`, honored
only for a cross-cluster key's request): the remote answers `search-aggs`' `wire` encoding of its
`Aggs` tree in an internal field, and the local cluster does the final reduce. The encoding names
its layout version, and a part of another layout fails that cluster's part rather than being
misread. Scrolls and points in time over linked clusters live on the local cluster's owner
(`Cluster::ccs_contexts`), with each part's own context on its cluster's owner. An ES|QL query's
part on a linked remote is a `_query` whose `x-roll-esql-part` header (honored only for a
cross-cluster key's request, like `x-roll-partial-aggs`) makes the remote answer its typed rows
or `STATS` states in an internal field for the local cluster's merge.

**The client address** is decided by the node that accepted the connection, by one rule
(`ClientAddresses`, rolld's flags):

1. The connection's peer: the socket's peer, or with `--search-proxy-protocol` the PROXY header's
   source. The NLB is transparent: a v1/v2 header is read before anything else, within 5 s,
   and a connection without a valid one is dropped. A `LOCAL` header (a health check) leaves
   the socket's peer.
2. When the operator names a header (`--search-client-ip-header`, e.g. `CF-Connecting-IP`), its
   address replaces the peer's only when that peer is inside `--search-trusted-proxies`. The
   last value is used (a proxy appends its own). A header from any other peer is ignored, and an
   unreadable one leaves the peer. Neither flag works without the other, and naming
   `X-Forwarded-For` or `Forwarded` is refused: those carry what the client wrote itself.
3. IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`, from a dual-stack socket) are the IPv4 address
   they carry, for the trusted-proxy check and for the allowlist. A mapped CIDR in an allowlist
   is stored as its IPv4 CIDR.

Nothing else is believed: a client's own `X-Forwarded-For`, `X-Real-IP` or `x-roll-code-client`
never decides its address.

**On the fleet** the node a client reached decides the address. It is roll-edge's HTTPS
listener for `<cluster>.search.…`, which puts it in `ConnectInfo`, or a node's REST port
(`cluster::serve_front`, the same rule as above). A forward to the owner carries it in
`x-roll-code-client`, which the HMAC over the forward covers (roll-cluster `sign.rs`). The owner
takes the address only from that signed field (`cluster::origin_of`). The owner's check is the
one that counts; the forwarding node doesn't check first, since it doesn't hold the cluster. The
internal route forwards arrive on (`/internal/search/rest`, which rolld's gate lets in without
a token) takes signed requests only (`roll_cluster::require_signed`). So a client can't reach the
owner with an address it chose, or with none. A forward that carries no address, or one that
doesn't parse, is refused by any allowlist.

**roll cloud** (docs/cloud/README.md) needs no search flags for this. Clients reach clusters at
`https://<cluster>.search.<region>.<domain>` through the NLB, which sends PROXY v2 to the edge
(`--edge-proxy-protocol`). These hostnames are DNS only, not proxied by Cloudflare, so the
edge's client is the PROXY source, the client's own address. The REST port (`--search-http`)
isn't behind the NLB there. A deployment that puts the REST port itself behind a load balancer
sets `--search-proxy-protocol` for an NLB or HAProxy. Behind an HTTP proxy that writes the
client's address, it names that header with the proxy's addresses as trusted: for Cloudflare,
`--search-client-ip-header CF-Connecting-IP --search-trusted-proxies <cloudflare.com/ips>`, with
the PROXY header first when an NLB sits between them. Without it, all clients behind such a proxy
share its few addresses, and with them what counts by address: a few wrong passwords of one client
keep the others' first sign-ins waiting too.

**What an owner must allow.** Anything that uses the cluster over its endpoint is a client like
any other, and roll apps' instances and roll previews' services are no exception. They connect
from the addresses roll's hosts send from, which every tenant on those hosts shares. On one node
an app instance reaches a linked cluster through roll apps' link relay on the host's loopback, so
the address search sees is the node's own (`127.0.0.1`, or `::1`), not the container's; an
instance that calls the REST port directly comes from the container bridge's gateway (`172.17.0.1`
on Docker's default network).
On roll cloud today it is per-task public IPs. There is no NAT gateway (docs/cloud/README.md,
"Isolated work"), and fixed outbound addresses are roll apps' Next item "Static outbound IPs".
Until then, a cluster that a roll-hosted app or preview uses stays open, or lists those
addresses as they change. As on Elastic Cloud, where other deployments can't connect through a
traffic filter unless admitted, roll doesn't let its own hosted workloads through implicitly:
that would let every tenant's app past every allowlist. Credentials still decide who gets in
after that. What roll does for a link itself (making and revoking its API key, a preview
branch's masking) is the control plane and needs nothing. A branch starts with its parent's
allowlist (a preview's branch included); change it like any setting.

## Snapshots

- **Where they live.** A repository's snapshots are recorded with the cluster's metadata, keyed
  by the repository's location, so registering it again finds them. In roll's own repositories
  (`fs`, `url`, and the default repository) each snapshotted shard is a pin
  (`search/c/<cluster>/p/snap.<snapshot>.<index>/<shard>.json`): a copy of its commit point
  sharing the index's segments, so a snapshot copies no data and garbage collection keeps what a
  pin names. Branches copy pins; deleting a cluster deletes them with it (segments a branch
  shares stay).
- **The default repository** (`found-snapshots`, `SearchConfig::default_repository`) is
  registered in memory whenever a cluster with object storage opens or changes, never stored
  once, so every cluster has it without a write, and a branch sees its parent's snapshots there.
  It has no policy of its own; a new cluster gets one into it (`cloud-snapshot-policy`, daily, at
  a minute spread by the cluster's id: README, "Backups and history"), which wakes the cluster
  only when due, and what its snapshots keep is billed (`Store::kept_bytes`). It shows as an `s3` repository with client `roll`, a client no tenant
  can name, and can't be changed or unregistered. A deleted cluster's snapshots are kept with
  its data for the restore window and go with it at the purge ([Deleting and restoring](#deleting-and-restoring));
  backups meant to outlive a cluster go to an `s3` repository in the tenant's own bucket.
- **`s3` repositories** (`search-es` `api/snapshots/s3.rs`, client `s3.rs`) keep everything in
  the tenant's bucket under `<base_path>/roll/`: the repository data at each generation
  (`index-N`, written only if absent, so two clusters never commit the same generation), and per
  shard snapshot the segments it read, each segment's live documents as gzipped records (id,
  routing, source with its vectors, sequence number, primary term, version) keyed by the
  segment id and live count, so later snapshots reuse what didn't change. The cluster keeps a
  copy of the repository data, read again before each operation on the repository. A restore
  parses those records with bounds and indexes them again; it never opens segment files from a
  bucket. Everything read from a bucket is a peer's input: the repository data is bounded
  inflated, in parsed values and in snapshots and indices, a document's source by
  `http.max_content_length` (charged to the breakers as its write was), listings by pages and
  objects, and a restore checks names and global state as the APIs that set them do. Taking a snapshot reads the open shards' searchers (a closed index's last commit,
  pinned only while it is read), so nothing stays in roll's storage.
- **Objects and parts** (`api/snapshots/transfer.rs`). A segment's records are one gzip stream
  cut into objects of `chunk_size` (default and most 5tb, least 5mb, never more than
  `buffer_size` × `max_multipart_parts`); an object larger than `buffer_size` (5mb to 5gb;
  default 100mb or 5% of the node's heap, whichever is less) goes up as a multipart upload of
  `buffer_size` parts, the settings validated with Elasticsearch's messages. One part at a time is
  held, charged to the `request` breaker, and a restore inflates and indexes records as the
  bytes arrive, so neither side holds a whole file. An upload that fails is aborted; one a crash
  left is aborted by `_cleanup` and after snapshot deletions (as Elasticsearch does then), listed
  by `ListMultipartUploads` under the repository's prefix, at most
  `max_multipart_upload_cleanup_size` (1,000) at a time, never one running on this node. MinIO
  lists uploads by exact key only, so it gets none listed and relies on its own 24 h stale-upload
  expiry. Snapshots written before `chunk_size` (a gzip member per ~8 MiB chunk) read the same.
- **Throttling.** `max_snapshot_bytes_per_sec` (default 40mb) paces uploads and
  `max_restore_bytes_per_sec` (default unlimited) a restore's reads, each through one limiter
  per repository on the node that every transfer shares (as Lucene's `SimpleRateLimiter`, which
  Elasticsearch uses: bytes pay as they are produced, each payment due one byte-time after the
  previous one, so producing them overlaps the wait and a burst is at most one payment). A
  restore also pays the cluster's `indices.recovery.max_bytes_per_sec` (default 40mb), as
  Elasticsearch's restores do: roll has no peer recovery, so this is the setting's only effect.
  Repository analysis pays the same limits. `_nodes/stats/repositories` reports
  Elasticsearch's counters: throttled read and write time, shard snapshots started, completed and
  in progress, blobs and bytes uploaded, upload and read time. Elasticsearch has no throttle time
  in `_snapshot/_status` and none from repositories in `_recovery`, and neither has roll.
- **Analysis** (`POST _snapshot/<repo>/_analyze`, `api/snapshots/analyze.rs`). On an `s3`
  repository it exercises the bucket under `roll/temp-analysis-<id>/`: a contended register
  (`register_operation_count` compare-and-exchange increments by `If-Match`, all of which must
  land) and an uncontended one, overwrite protection (of concurrent `If-None-Match: *` writers
  exactly one wins), then Elasticsearch's blob sizes (`getBlobSizes`, ported), each blob written
  (in parts past `buffer_size`), sometimes read early, overwritten or written and aborted
  (`rare_action_probability`), and read back whole or as a range against a regenerated
  checksum; then listed with their sizes and deleted. A failed check answers
  Elasticsearch's `repository_verification_exception` chain after removing what it wrote. It
  writes no more than `max_total_data_size`, runs at most 16 blobs at once, holds a part per
  blob in flight (breaker-charged), pays the repository's throttles and stops at `timeout`. On
  roll's own repositories it plans and answers without storage, as before.
- **`gcs` and `azure` repositories** (`api/snapshots/cloud.rs`, clients `gcs.rs` and `azure.rs`
  behind `blob.rs`'s `Store`) keep exactly the `s3` layout above in a GCS bucket (the JSON API)
  or an Azure container (block blobs): the same repository data, shard files, records, chunks,
  throttles, counters, cleanup and analysis, through one `Bucket`. Only writing in parts
  differs: an object past 8 MiB goes up as a GCS resumable upload (8 MiB chunks, the last one
  naming the size and completing it; a failed upload's session is cancelled) or as staged
  Azure blocks committed by one block list (uncommitted blocks are invisible and expire, so a
  failed upload leaves nothing to find); one 8 MiB part is held at a time, breaker-charged.
  Conditional writes are `ifGenerationMatch` (GCS generations stand for ETags) and
  `If-Match`/`If-None-Match`. Only S3 lists dangling uploads. An `azure` repository's reads go
  where `location_mode` says (primary, secondary, either first), writes to the primary;
  `secondary_only` is read-only.
- **Repositories Elasticsearch wrote** (`api/snapshots/elastic.rs`, `elastic_restore.rs`). A
  location whose base path holds Elasticsearch's `index.latest` (roll's own are under `roll/`)
  is read only, its snapshots listed from its `index-N` and `SnapshotInfo` blobs into the
  cluster's copy (marked `elastic`); each read decides again, so a location that loses
  `index.latest` drops that copy (checked again inside the state update) and is roll's. The
  other way round, a roll bucket repository reads its prefix's contents first
  (`Bucket::contents`): someone else's repository there (an `index.latest` that isn't roll's;
  without one, root `snap-`/`meta-` blobs, `index-0`, an `index-N` that isn't gzip, or a key
  under `indices/` of a shape roll doesn't write) refuses registration, reads, writes,
  `_verify` and `_analyze` (the scan of `indices/`, and of uploads in parts, stops at the first
  foreign key or after 10,000 of roll's; uploads in progress count on S3 and Azure, not GCS);
  `index-N` is the commit and `index.latest` moves after it only from the version read
  (`put_if`; changed meanwhile, it's read again: another roll writer's behind is moved on from,
  one past it built on it, someone else's takes `index-N` back out with a conditional delete and
  its shard files go; a failed move is a warning, the generation two back goes only after a
  move, and an `index.latest` 8 generations behind is moved to the generation read before a
  commit, or stops commits); a failed snapshot deletes only its own shard files, when the data
  shows it isn't recorded (chunks are named by segment and may be another snapshot's: they go
  with `_cleanup`); `_cleanup` deletes, and aborts uploads of, only
  keys of roll's own shapes, nothing without repository data. A restore creates each index from Elasticsearch's index
  metadata as `PUT <index>` would (no templates), then a task reads each shard's Lucene files
  through `search-lucene` on a blocking thread (ranged reads in 8 MiB windows across a file's
  `.partN` blobs, throttled like any restore; checksums checked as files stream; what is kept
  charged to the `request` breaker) and hands live documents over a bounded channel to be
  indexed like writes. The restore's state is in each index's recovery source, so a new owner
  restores an unfinished index again when it opens the cluster.
- **Credentials.** Elasticsearch takes a client's secure settings from its keystore; a roll
  tenant has none, so they come with the repository's settings (`s3`: `access_key`,
  `secret_key`, `session_token`; `gcs`: `credentials_file`, the service account key file's
  JSON as a string; `azure`: `account`, `key`, `sas_token`) and are moved out of them at once
  into the repository's sealed secrets (`seal.rs`, the deployment's `ROLL_SECRET_KEY`), opened
  only to sign a request (SigV4, an RS256 JWT exchanged for a GCS access token, Shared Key) or
  to carry it (a SAS token), never returned by `GET _snapshot` or the cluster state, and never
  logged or put in an error (clients drop URLs from transport errors: a SAS token or a GCS
  upload session is in them). A credential given as an object is refused rather than kept
  flattened in the settings. A node without `ROLL_SECRET_KEY` refuses a pasted credential (a 400
  pointing at a `roll://` reference through roll's API, or at the key) rather than keep it in the
  clear, as it refuses every secret a client gives a cluster (inference keys, watch passwords and
  `Authorization` headers, connector and Fleet secrets: `search_es::seal`), unless the node opts
  in for local development (`--search-allow-unsealed-secrets`, the dev server). A node that gains
  the key seals what a keyless one kept in the clear as each cluster opens, and saves it at once
  (`seal::seal_leftovers`). GCS access tokens are cached in memory until five minutes before
  they expire, keyed by a digest of the account. Without credentials requests are anonymous:
  roll's own credentials are never used for a tenant's bucket. Endpoints, a key file's
  `token_uri` and a GCS session URL (which must be on the endpoint's origin) are URLs the
  tenant chose: the node's egress check (`search_es::egress`: public addresses only, never one
  the node denies, literals checked too), no
  redirects, no proxy, bounded reads (`--search-repository-allow-private` for local MinIO,
  fake-gcs-server and Azurite; `scripts/search-repo-emulators.sh` runs the `gcs` and `azure`
  tests against those two in Docker).
- **Credentials by reference** (`api/snapshots/refs.rs`). Any of those settings may hold a roll
  secrets reference (`roll://ENV/KEY`) instead. It isn't a secret: it stays in the settings as
  written (the cluster state, `GET _snapshot` and branches show it), and the value is never
  stored. Whether a setting is a reference is roll secrets' own parser's to say
  (`roll_secrets::Reference::parse`, through the cluster's resolver), never a check of search's:
  exactly `roll://…` is one, and a near miss (a space before or after it, `ROLL://`) is a 400 on
  both routes, never kept as a value. A node without roll's control plane (a dev node, the YAML
  clusters) has no resolver and no references: every value there is a value, and a `roll://…`
  one is sent as that literal string, never resolved.
  - *Who writes one.* Only roll's control plane:
    `PUT /v1/search/clusters/{id}/repositories/{name}` (Elasticsearch's body) asks roll secrets
    whether the caller may choose each reference (`Secrets::bind_ref`, the caller as a
    request to secrets would be: 403 if not, 400 for a cluster no project stands for or a key that
    doesn't exist), then registers the repository naming the caller in `x-roll-repository-maker`,
    kept as the repository's `refs_by`. The node's REST port drops that header from every request
    but roll's own forwards, and the control plane drops it from what its console relays. On the
    cluster's endpoint a `PUT _snapshot` naming a reference is a 400 `settings_exception` pointing
    at roll's API, so its password or a `manage` API key can't send a project's secret to an
    endpoint of their choosing. Registering the repository again there (another endpoint or
    bucket) without the references drops them: where credentials go never changes without them
    being given again.
  - *Resolving.* search-es only knows the seam (`search_es::secret_refs::SecretRefs`, on the
    cluster's config, with the cluster's id bound when the node loads it: a name can be reused
    after a delete); search-control's resolver finds the cluster in the catalog by that id
    (`secret_refs.rs`) and rolld's `ForSearch` reads the reference as its maker
    (`Secrets::resolve_as`/`digest_as` with the stored `Maker`: their rights looked up again on
    every use, so a person who can't sign in or no longer owns the project, a demoted admin or a
    revoked token stops it; a sensitive key is refused) for workspace resource `search` with the
    cluster's id. A branch asks
    as the cluster its line started from, marked untrusted (`ResourceRef::untrusted`): no
    protected environment, no sensitive key, whoever made the reference. A cluster restored after
    a delete keeps its id and owner, so it stays trusted. The value is resolved when the
    repository's client is built; each repository operation (snapshot, restore, verify, cleanup)
    first asks for the references' digests (which re-checks the maker) and reuses the values it
    holds in memory while they're the same, so a rotation reaches the next operation. A reference
    refused later (the secret deleted, the maker's access gone) fails that operation with the
    reason; it never falls back to anonymous requests or to values held from before, and no error
    carries a value. Resolved values are wiped when dropped, and unregistering a repository drops
    them. A branch is told the same thing whether a key is protected or missing.

## Connectors

Elastic's connectors are how a database or a bucket gets into a search index: a `_connector`
document holds the source (`service_type`, `configuration` with its field schema, `scheduling`,
`filtering`, `pipeline`), and each run is a `_connector/_sync_job` document that moves through
`pending → in_progress → completed | error | canceling → canceled` with its counters. roll keeps
both with Elasticsearch 9.5.5's shapes, validation and state machines
(`search-es` `xpack/entsearch/connectors.rs`), and runs the syncs itself
(`xpack/entsearch/sync/`), so the API, the dashboard and existing tools see real jobs.

- **Which connectors roll runs.** Elastic-managed ones (`is_native: true`, so their index starts
  with `content-`) whose `service_type` roll implements: `postgresql` and `s3` for now. A
  self-managed connector (`is_native: false`) is left to the connector service the tenant runs,
  which claims its jobs through the API exactly as on Elasticsearch; roll never claims them.
  When a connector becomes one roll runs (created that way, or its `service_type` or
  `is_native` changes), roll fills its `configuration` with the service's field schema, as
  Elastic's connector service does, and the connector needs configuration until the values
  are set (`_connector/{id}/_configuration` `{"values": …}` → `configured`). The first
  successful sync marks it `connected`; a failed one `error`, with the reason.
- **Where syncs run.** On the cluster's owner node, on the cluster's job scheduler
  (`opensearch/jobs.rs`) like ILM, transforms and watches. Its `next_due` includes: a pending
  job of a connector roll runs with no job in progress (due now), a schedule's next cron time
  (`scheduling.full` / `.incremental`, Quartz cron in UTC, counted from the last time it fired,
  kept in the private `connector.roll` record so the connector document keeps Elastic's
  shape), a draft filtering waiting for validation, and a job roll claimed that stopped
  checking in (a node that died mid-sync; marked `error` after 5 minutes without a heartbeat).
  A sleeping cluster records that earliest time as its `wake_at`, so it is loaded only when a
  scheduled sync is due; between syncs it costs nothing. A sync is a task of its own
  (one per connector at a time; others wait as `pending`): the scheduler starts it and goes
  back to sleep. At most two run at once per cluster, four per node, and two per owner on a node
  (the person a cluster belongs to; `search_es::slots`, the pool remote reindex tasks and a
  migration's calls take turns in too, each with its own caps). A cluster that can't get one of the
  node's slots waits in a FIFO queue: a slot that frees wakes the first waiter whose owner and
  cluster are under their caps, and nobody behind it (the cluster that freed it included) takes
  the slot first.
  A waiter counts only while its cluster is loaded and still has a job it could start (checked
  whenever the queue is looked at, against a few of its own jobs, so a canceled job or a
  removed connector never holds it up), a woken waiter that doesn't take its slot within 30
  seconds loses its place, and a successful take, or a waiter dropped for no longer counting,
  wakes the next waiter, so slots that free together all find a taker. While every slot of its own is taken a
  pending job isn't due (a slot freeing wakes the scheduler). A cluster without a place in the
  queue is due at once whatever the slots, since only its take queues it with a wake: refused
  without one, it would wait for the 60-second look-again instead of the next free slot. A sync
  running here isn't
  due again for its stale time (a long statement can outlast it). While
  one runs the cluster is pinned loaded (`Syncs::busy`), and every write it makes goes through
  the cluster, so a node that lost the cluster fails its next write and the sync stops there. A
  supervisor task runs each sync as a task of its own: however it ends (a panic included) the
  slot and the node's permit are freed, a job it left unfinished is settled (`error`, or
  `canceled` when it was canceling), and the scheduler is woken, so no bug can pin a cluster or
  strand a job. When the cluster unloads (a drain or another handover, an unload, a delete),
  `sync::suspend` stops its running syncs and records their jobs `suspended` (the connector's
  `last_sync_status` too), as Elastic's connector service does when it shuts down mid-sync
  (Elasticsearch's state machine has `in_progress → suspended → in_progress`). A suspended job
  waits like a pending one: the cluster's `wake_at` is now, and whichever node loads it next
  runs it again at once, not after the 5-minute stale check. The run starts over: an incremental
  sync from the connector's `sync_cursor` (the last completed sync's), a full sync from the
  beginning, and the suspended run's counters are dropped. A forced unload (a lost lease, failed
  storage) writes nothing: its syncs stop, and the next owner finds their jobs stale as before.
  The memory budget never evicts a cluster while a sync runs, as for running tasks.
- **On a branch, and connectors from before.** Some connectors wait to be made the cluster's
  own (`sync::waits_for_adoption`): none of their jobs becomes due or starts, and their
  schedules make none. They are the connectors a branch inherited (`branch::inherited_connector`,
  the marker its first load records), so a branch never reads the parent's source with the
  parent's credentials; and, once per cluster, the native connectors it held when roll began
  running syncs (`sync::adopt_existing`, on the first load after the upgrade, before the
  scheduler starts: their credentials, stored in the clear until then, are sealed where they
  lie). That one rule also covers branches made before branches recorded what they inherited,
  and native connectors whose credentials a tenant stored expecting nothing to run them. Putting
  a connector, or updating one through any `_connector/{id}/_…` endpoint, records that the
  cluster's connectors are made under roll's syncs (`sync::mark_current`; a branch has its
  parent's record), so no connector made since ever waits, and a cluster with nothing to pause
  isn't written to on load. Putting a connector again or
  writing its configuration makes it the cluster's own (`sync::adopt`), and that write is
  treated as roll starting to run it: only the credentials given in it are kept (sealed);
  every other sensitive value, sealed or in the clear, and `********` are cleared, and the
  connector needs configuration until they are given. An empty configuration write adopts a connector without any password.
- **A run.** Claim the job (`in_progress`, `worker_hostname: roll`, `started_at`), read the
  source a page at a time, apply the active sync rules, and bulk-index each page into
  `index_name` through the connector's `pipeline` when that pipeline exists, as the user who
  last configured the connector (`connector.roll`'s stored user, as transforms keep theirs: a
  user or key gone or disabled fails the job). Every 10 seconds the job's counters
  (`indexed_document_count`, `indexed_document_volume` in MiB, `deleted_document_count`) and
  `last_seen` are written, and the job is re-read: `_cancel` (`canceling`) stops the run at the
  next page, which then records `canceled`. A full sync then deletes every document of the index
  it didn't see (ids of documents seen are kept as 64-bit hashes, 8 bytes each, at most
  20 million per run). The job ends `completed` with `total_document_count` (the index's count)
  and the connector's `last_sync_status`, `last_synced`, `last_indexed_document_count`,
  `last_deleted_document_count` and `sync_cursor`; or `error` with the reason in both. A
  document that fails to index is counted (`metadata.failed_document_count`), and so is one
  whose source isn't exactly one JSON object (`metadata.last_failed_document` says which and
  why); more than 100 failures that are also over a tenth of the documents fail the job.
- **What a sync can write.** Only documents into the connector's own index: its `_bulk` goes
  to `/{index_name}/_bulk` inside `internal::index_only`, where bulk refuses any action but
  `index` and any action-line key but `_id` (no `_index`, `pipeline`, `routing`, versioning or
  `dynamic_templates`), whatever the body holds. Each item carries the restriction
  (`WriteArgs::index_only`, since items run on other threads): a pipeline that would move a
  document elsewhere (the connector's `pipeline`, the index's default pipeline; a `reroute`, or
  `set` on `_index`, even to an index a row's data names) fails that document before its new
  target is resolved, so nothing is created or written there. A document's text from
  a source is checked to be exactly one JSON object (`sync::json_scan::one_object`, a scan, no
  tree) and put on one line (line breaks between tokens become spaces; a string can't hold a
  raw one), so it can't add a line to the body: a server's text can't delete or write
  anything, and a pretty-printed `json` column syncs as it is.
- **Limits.** A sync reads at most `roll.connectors.max_docs_per_second` documents (1,000) and
  `roll.connectors.max_bytes_per_second` bytes (10 MiB) per second (node settings), sleeping
  between pages to stay under them. The bytes are everything read from the source: the
  Postgres connection's every byte (rows the sync rules exclude and the server's messages
  included), an S3 listing's and objects' bytes. A page is at most 500 rows or objects and is
  held in memory only while it is indexed, as the `_bulk` body itself (`sync::Page`): each
  document's source is text the source gave (Postgres) or built from an object's text (S3),
  never a tree of the document, and the sync rules read only the fields they name from it with
  a token scan (`rules::pick`). The body is charged to the cluster's request circuit breaker as
  it grows, so while the sync builds a page it holds the page's bytes and no more, and a node
  under memory pressure fails the sync rather than the node. Sending it charges the body to
  `inflight_requests`; the bulk handler then prepares it as it prepares any `_bulk`, which
  isn't charged beyond that (docs/search/README.md, "Next"):
  - A table is read in one `REPEATABLE READ READ ONLY` transaction, a keyset page at a time
    (`WHERE (key) > (last key) ORDER BY key LIMIT n`). The query builds each row's document as
    JSON text (`json_object_agg`: roll's fields, then the columns renamed) and its `_id`. The
    server cuts each page once its documents' UTF-8 sizes pass 20 MiB (a running sum in the
    query), and a document over 10 MiB comes back as NULL (skipped and counted, as is one over
    10 MiB as received), so an honest page is at most 30 MiB of documents; a page past that, or
    past `n` rows, fails the sync. `n` follows the largest document seen, starting from 10 MiB.
    A page's rows are streamed: each document's text goes into the body and the row is dropped
    as it arrives (the client library reads no further ahead than the row being taken).
  - The connection counts the bytes it reads: a page's answer past 64 MiB (twice the page, plus
    framing) fails the sync, and a catalog query's (the table list, keys) past 8 MiB, so a
    server ignoring the cut can't grow memory. A schema lists at most 10,000 tables (past it,
    name them in `tables`). Every message's header is read on the plaintext
    side (after TLS) before the client library sees it, and a length over 64 MiB fails the
    connection: the library reserves a message's whole length from its header. So does a row
    or row description of more than 64 columns (roll's queries answer a document, its id and
    its primary key, at most 32 columns in Postgres), since the library keeps 24 bytes per
    column of a row. `ParameterStatus` messages, which the library keeps for the connection's
    life, and notices before the connection is ready, which it keeps until then, are capped at
    256 and 64 KiB per connection. Later notices are dropped as they arrive (their bytes count
    in the window); none reaches the node's logs.
  - A bucket is listed a page at a time (4 MiB of listing and the keys asked for at most; a
    listing answering more keys fails) and a page is indexed once
    its body passes 20 MiB; an object over 10 MiB is indexed without its text (Elastic's
    default extraction limit). An object's text can be larger than the object (invalid UTF-8
    becomes replacement characters, and control characters are escaped in JSON), so a page is
    20 MiB plus its last document, which is charged as it's built: the object, then its text
    (JSON objects' values are read with the same scan, never a tree). Listings' bytes count against the sync's rate like
    objects' do, and 100 listing pages in a row with no key at all fail the sync, so an
    endpoint can't keep one listing nothing. Pages of keys the sync skips (folder markers,
    other extensions, objects unchanged since the last sync) are progress and never count.
  - An error a job or a connector records is cut to 4 KiB, after every configured secret is
    scrubbed from it. Finished jobs are kept, as on
    Elasticsearch, until deleted (`DELETE _connector/_sync_job/{id}`); they're small (counters
    and a redacted snapshot of the connector).
  - Postgres sessions get `statement_timeout` (5 min) and `idle_in_transaction_session_timeout`
    so a stuck sync can't hold a transaction open; on the client every statement times out a
    little after that, the socket has TCP keepalives, and every wait on a database or a bucket
    races the job's cancel, so a silent server or a dead network can't hold a slot.
  - A full sync keeps the ids it saw as 64-bit hashes (at most 20 million, 160 MB, per sync;
    four syncs per node at most).
  - Any sync reads at most `roll.connectors.max_docs_per_sync` documents (20 million) and runs
    at most `roll.connectors.max_sync_duration` (`6h`); past either the job fails, so no sync
    holds a node slot indefinitely.
- **`postgresql`** (Elastic's configuration fields: `host`, `port`, `username`, `password`,
  `database`, `schema`, `tables` (`*` or a comma list), `ssl_enabled`, `ssl_ca`, `fetch_size`,
  `retry_count`; plus roll's `incremental_column`). Each table with a primary key is read in
  primary-key order; tables without one are skipped, as Elastic's are (the job's
  `metadata.skipped_table_count`, and the first 100 named in `metadata.skipped_tables`). A
  row's `_id` is `{database}_{schema}_{table}_{key values joined by _}` and its columns are
  fields `{schema}_{table}_{column}`, with `database`, `schema`, `table` and `_timestamp`. **Incremental syncs** (which Elastic's PostgreSQL connector doesn't
  have) read only rows whose `incremental_column` (a timestamp or an ever-increasing number) is
  at or after the cursor of the last sync; the cursor is the column's maximum seen at that
  sync's snapshot, per table, in the connector's `sync_cursor`. Without the column, an
  incremental sync reads every row and upserts. Incremental syncs never delete; the next full
  sync removes what was deleted. A timestamp cursor can miss a row: one whose transaction
  commits after the sync's snapshot with an `incremental_column` value below the recorded
  maximum (`now()` taken early in a long transaction) is never read by an incremental sync.
  That's inherent to timestamp cursors; use a column set at commit time (a trigger on a sequence,
  for example) or schedule a periodic full sync, which reads everything. Not yet: advanced sync
  rules (custom SQL with `id_columns`).
- **`s3`** (Elastic's fields: `buckets`, `aws_access_key_id`, `aws_secret_access_key`,
  `read_timeout`, `connect_timeout`, `max_attempts`, `page_size`; plus roll's `endpoint` and
  `region`, so any S3-compatible store works, path-style when an endpoint is given). Objects are
  listed a page at a time; each becomes a document with `_id` the MD5 of `{bucket}/{key}`,
  `filename`, `bucket`, `size_in_bytes`, `_timestamp` (its `LastModified`) and `body`: the text
  of plain text, Markdown, CSV and logs, the string values of JSON, and the visible text of HTML
  (scripts and styles dropped, entities decoded). An object whose key has a `.` or `..` segment
  can't be fetched by its signed path: it is indexed without its text and counted in the job's
  `metadata.unreadable_object_count`. roll has no `attachment` processor yet, so
  other formats (PDF, Office) are indexed by their metadata only. Advanced sync rules follow
  Elastic's (`[{"bucket", "prefix", "extension"}]`, naming only buckets of `buckets`). Incremental syncs
  fetch only objects modified at or after the last sync's newest `LastModified`: listings give
  whole seconds on AWS, so objects in the cursor's own second are read again rather than an
  object written later in that second being missed.
- **Sync rules.** Basic rules (`field`, `policy`, `rule`, `value`, in `order`, the first match
  deciding, the default rule including the rest) are applied to each document before it is
  indexed, as Elastic's framework does; a full sync deletes what they exclude. roll validates a
  draft of a connector it runs (rules parse, regexes compile, an advanced snippet has the
  service's shape) and sets its `validation` to `valid` or `invalid`, which
  `_filtering/_activate` requires, as Elastic's connector service does.
- **Reaching sources.** Host, port and endpoint are the tenant's choice, so connections go
  through the node's egress check (`search_es::egress`, the one reindex from remote uses):
  public addresses only, never one the node denies (rolld's own addresses and names, the
  operator's `--search-egress-deny` networks), and nothing out until the node's own names have
  resolved once. A Postgres host is resolved by the check and the connection goes to an address
  it passed; S3 goes through `search-es` `s3.rs` (the check's resolver, literals checked, no
  redirects, bounded reads). A denied host fails the job with reindex's refusal (`[host] is an
  address roll may not reach`). `roll.connectors.allow_private_hosts`
  (`ROLL_SEARCH_CONNECTORS_ALLOW_PRIVATE`) lets private addresses through for local development
  only; the deny list still applies.
- **Credentials.** Fields roll's schema marks `sensitive` (`password`, `aws_secret_access_key`)
  of a connector roll runs are sealed when written (`seal.rs`, under `ROLL_SECRET_KEY`), opened
  only by the sync, and never returned:
  - The schema decides, not the writer: a configuration that marks such a field
    `sensitive: false` (or sets a number there) gets the flag put back and its value guarded
    all the same, and redaction and the sync read the schema too. The sync uses a sensitive
    value only sealed; one in the clear is refused (`give it again`).
  - A node without `ROLL_SECRET_KEY` has no key to seal with, so it refuses any write that would
    store one (`illegal_argument_exception` naming the field and `ROLL_SECRET_KEY`) instead of
    keeping it in the clear; nothing of that write is stored. A sensitive value still stored in
    the clear (from before roll ran syncs, or an earlier build that let a writer mark a password
    not sensitive) is sealed in place on the next load (`sync::adopt_existing`, which writes
    only when there is one) and when a write leaves it unchanged (`********` or the same text);
    with no key it's cleared instead, and the connector needs configuration.
  - `GET _connector`, its list and job documents' connector snapshots show `********`, and
    writing `********` back keeps the stored value, so a client can round-trip a
    configuration. A sealed value shows as `********` on every connector, self-managed ones
    included.
  - A self-managed connector's values are stored and returned as given, in the clear, as
    Elasticsearch does: the tenant's own connector service reads its configuration through the
    API, so roll can't seal what that service must read. Anyone who can read the cluster's
    connectors (`monitor_connector`) sees them. The dashboard's Connectors tab blanks every
    `sensitive` value as it loads, so it never holds one.
  - A value's associated data is `connector configuration:<cluster id>:<connector id>:<field>`
    (the cluster's id in roll's catalog), so a sealed value copied into another connector or
    field, or carried to another cluster (a branch's copy of its parent's state), doesn't
    open. A branch adopting an inherited connector gives its credentials again (above).
    Snapshots don't hold connectors (they live in the cluster's state, not in an index), so a
    restore carries none.
  - When roll stops running a connector (made self-managed, given a service roll doesn't run)
    the values it sealed are cleared. Deleting a connector marks it deleted, as Elasticsearch
    does (`?hard=true` removes it), its sealed values staying unreadable in the cluster's
    state; putting one again under its id replaces its configuration, sealed values included,
    with the service's empty schema. When roll starts running one (created native, made
    native, or given a service roll runs) every sensitive value it holds is sealed as given, and
    a sealed box is cleared instead: roll cleared its own, so a sealed box then was written by a
    client. A value written back keeps the stored one only when the stored entry was sensitive
    too, so a value stored in the clear under a non-sensitive entry is never taken for it.
  - Changing where a credential goes (Postgres `host`, `port`, `username`, `database`,
    `ssl_enabled`, `ssl_ca`; S3 `endpoint`, `region`, `aws_access_key_id`, `buckets`), filling
    in an empty one included, without giving it again in the same write clears it and puts the
    connector back to `needs_configuration`, as Elastic's UI asks for the password again: a
    stored password is never sent to a host its owner didn't pair it with. A change of
    `service_type` starts from the new service's schema, so no configuration (credentials
    included) carries across services, and fields one service doesn't guard can't be set
    aside for another. An `s3` connector's advanced rules may only name its `buckets`.
  - Errors never carry them (a source's message is scrubbed of every configured secret before
    it is recorded).

  Self-managed connectors otherwise keep Elasticsearch's behaviour: their values are stored as
  given, since their service reads them through the API.
- **roll's own storage** (next step; not in the first slice). A person points a connector at
  their own roll storage bucket without copying a credential, as `roll_postgres` below does for
  a database: a storage key with `read` on that bucket issued for the connector, never shown.

### roll Postgres

`roll_postgres` (`search-es` `sync/roll_postgres.rs`, `search-control` `roll_postgres.rs`, rolld's
`search::PostgresForSearch`) feeds an index from a table or one `SELECT` of the person's own roll
Postgres database, with no credential copied, typed or stored. It is what a bot asked for "a search
index of our products, fed from Postgres" calls (`search_link_postgres`): one call, no rows paged
through its own context.

- **Linking.** `POST /v1/search/clusters/{id}/connectors/roll-postgres` (README, the roll API's
  table) takes `write` on the cluster and `reveal` on the database at the gate: roll-access's
  catalogue lends the body's `project` (`search_postgres_link`), as linking a database to a roll
  apps service does, since what the connector reads is what the database's credential reads. The
  route resolves the project (by id or name) and the branch, asks again whether the caller (kept
  as the connector's maker) may reveal it now, makes the connector's role, and makes the
  connector through the cluster's API as roll, with the link in a header only roll's control plane
  sends (`x-roll-postgres-link`, stripped from every client's request, as the stream link's). The link
  (maker, project, branch, role, schema, table or query, key) is kept in the connector's
  `connector.roll` record; the configuration only shows it. A connector made, or re-aimed,
  through the cluster's own endpoint doesn't run (its sync compares the two), and a branch never
  inherits a link (`stream::forget_links`), so a branch never reads its parent's database.
- **On roll Postgres' interface only.** roll Postgres is still being built (its engine
  included), so the connector uses only what it exposes today: its catalog (projects, branches,
  their primary endpoints), roll's own SQL in process (pg-control's `SqlAs::Internal`), and its
  connection strings through its proxy. It changes nothing in pg-control or the engine and uses
  nothing past plain Postgres 14 (`pg_read_all_data`, `DO`, role comments). The source side is two
  small traits: search-es's `RollPostgres` (a login for one sync, and its reports) and
  search-control's `Databases` (resolve, reaches, issue, login, revoke), which rolld implements
  (`search::PostgresForSearch`); another engine stands behind the same traits.
- **The role.** `roll_srch_` and 16 hex digits of a hash of the cluster's id and the connector's,
  so nothing has to remember it. Its SQL is search-control's (`roll_postgres::reader_sql`,
  `drop_reader_sql`), run as roll's own SQL (`SqlAs::Internal`: catalog names only, no trigger of
  the owner's fires, checked to be the superuser), never the console's `/query` (the operator's
  `SqlAs::Owner`). It is a member of roll Postgres' fixed `roll_reader` role and of nothing else
  (`INHERIT TRUE, SET FALSE` from 16; re-checked and re-granted at every login): `SELECT` on the
  app schemas' tables, views and sequences and `USAGE` on those schemas, kept current by default
  privileges (docs/permissions.md; rolld runs pg-control's `roles::READER_SQL` before every issue
  and login, which makes the role if it's missing and grants it what the owners made since), so it
  reads the app's tables under their row-security policies and nothing more. Never an owner's role: an owner may hold
  `pg_read_all_data` itself (a roll secrets write link's role that came to own a table in a
  migration), and owners write and signal. Never `pg_read_all_data`: an owner's view,
  row-security policy, type or function runs as the reader, and a reader that could read what only
  a superuser may (`pg_authid`'s verifiers, `pg_subscription`'s connection strings, foreign
  servers' passwords) would hand it to them, into the index. A `roll_reader` that can
  sign in, has an attribute or is a member by any path of a superuser or of a role that reads
  everything, reads other sessions or signals them is refused, and nothing is changed. Its sessions'
  transactions are read-only (`ALTER ROLE … SET default_transaction_read_only`, the connection's
  options, and every sync transaction `READ ONLY`): with only `SELECT` it can't write the app's
  tables, and read-only keeps a `SECURITY DEFINER` function anyone may call from writing for it.
  Only the catalog's names resolve unqualified (`search_path=pg_catalog,pg_temp` at connect and on
  the role), and every function and operator the reader's own SQL names is `pg_catalog`'s
  (`OPERATOR(pg_catalog.…)`), so an owner's `public.to_json(integer)` never stands in for
  Postgres' own; a linked query names its tables
  with their schema. It opens at most two sessions and is marked (`COMMENT ON ROLE …
  'roll:search-reader'`): a role of that name that isn't marked, has any attribute, or is a member
  by any path of a superuser, `pg_read_all_data`, `pg_write_all_data` or the server's file and
  program roles is refused, never changed or dropped, so a link can't take over an app's role.
- **A sync's login.** Every sync asks rolld (`RollPostgres::open`): roll-access says whether the
  maker may still reveal the database (a revoked token or a person who left stops the next sync),
  then the role gets a new random password that can start a session for two minutes (only the
  handshake checks `VALID UNTIL`) and the login goes to the sync in memory (its SCRAM verifier sent on a session whose statements aren't tracked
  or logged: pg-control's `query_internal_after` with `roles::QUIET`). It's never stored, never in a job's error (scrubbed),
  never shown. However the sync ends (done, failed, canceled, its cluster unloaded mid-way) the
  role is set back to `NOLOGIN` with no password (`RollPostgres::close`, `close_reader_sql`), so
  between syncs nothing signs in as it. Linking checks the source the same way first, as the
  reader and reading no row (`postgres::probe`), then ends that login too. The sync connects through roll Postgres' proxy
  (`options=endpoint=<id>`, or the endpoint's name under the fleet's domain over TLS), which wakes
  a sleeping compute, to the address rolld gave: no egress check is involved, and no tenant input
  picks it.
- **Reading** is the `postgresql` connector's reader (`postgres::sync_linked`), with every bound in
  [Limits](#connectors) unchanged: one `REPEATABLE READ READ ONLY` snapshot, keyset pages cut by
  the server at 20 MiB, documents over 10 MiB skipped, the connection's byte window and header
  checks, statement timeouts racing the job's cancel, and the node's rates. A table's key is its
  primary key unless `key_column` names one; a query (one `SELECT`, `WITH`, `VALUES` or `TABLE`,
  at most 64 KiB, read as a subquery, so a data-changing `WITH` is refused by Postgres) needs
  `key_column`. A key must be unique: a row with a NULL key is never read (`IS NOT NULL` on every
  key column), and counted in the job's `metadata.null_key_row_count` and the link's `null_keys`.
  Each row is a document of its columns as named (plus `_timestamp`), `_id` its key's value, or for
  a key of several columns the JSON array of its values as Postgres writes it (`["a_b", "c"]`,
  never joined, so two keys can't make one id). A column named as a field roll or Elasticsearch writes (`_id`,
  `_timestamp`, `_source`, …) is refused at link time: name it otherwise in a query.
- **Incremental; logical replication later.** Incremental syncs read rows whose `incremental_column`
  is at or after the last sync's maximum in its snapshot (`sync_cursor.source`); full syncs read
  everything and delete documents of rows gone since. The default schedules are an incremental
  sync every 15 minutes and a full one daily at 03:00 UTC; the first sync is full. This works on any
  Postgres the connector can read. Logical replication stays a later option, once roll Postgres
  offers it as an interface of its own. It isn't used now: a replication slot pins WAL on a compute that
  scales to zero and whose WAL lives in object storage, so a cluster asleep for a week would hold
  a week of WAL and keep the database from suspending cleanly; the connector would need
  `REPLICATION` (a role that reads the whole WAL stream, every table's, beyond what the link
  lends) and a `pgoutput` decoder in roll search; and a slot lost in a restore or a branch reset
  forces a full copy anyway. A cursor needs none of that and reuses the bounded reader. On a
  timestamp, an incremental sync reads from 15 minutes before its cursor (`postgres::LOOKBACK`, at
  least the session's statement and idle timeouts): a row whose transaction committed after the
  last snapshot with an older value (`now()` taken early) is read again rather than missed, and
  reading a row twice is harmless. A row committed later still, or under an ever-increasing number
  given out out of commit order, waits for the daily full sync, which also deletes the documents
  of rows gone since.
- **Live state.** What each link is doing is on the cluster's status (`GET
  /v1/search/clusters/{id}`, `status.connectors: [{connector, state, indexed, error, last_synced,
  every_ms, null_keys}]`) and on the link's own answer (`state`, `indexed`, `null_keys`). The states are `copying` (the
  first sync is reading, with its count so far), `syncing`, `synced`, `lagging` (no sync completed in
  twice the incremental schedule's period and a minute), `paused`, `failed` (with why: the job's
  error, scrubbed) and `pending` (`roll_postgres::state_name`). While the cluster is loaded they
  come from its documents (a running job's count is as of its last 10-second heartbeat). While it
  sleeps they come from what its syncs last reported on this node (`RollPostgres::report`: at a
  sync's start, after each page, at its end). Every change, and a running sync's progress at most
  every 2 seconds, is a `search.connector.state` event on `Control::connector_events` (an
  in-process broadcast of `{kind, cluster, connector, service, state, previous, indexed, error,
  last_synced, at}`, never a credential or a row) and a log line. rolld forwards each to the
  workspace (`search::connector_states_to_workspace`): a `resource.changed` event (part
  `connector`, its `state`, `count` while it reads, `reason` when it failed) on every canvas the
  cluster is on (docs/workspace.md, "Parts of a resource"); one the broadcast drops under lag is
  caught by the dashboard's next read of the cluster. A link that falls behind its schedule turns `lagging` on the control plane's background
  pass, since no sync reports what doesn't happen. A takeover's new owner knows a sleeping
  cluster's links only from their documents, once it loads it. What a node keeps of its links goes
  with them: a link deleted through roll's API or its cluster deleted at once, and one deleted
  through the cluster's own endpoint on the next background pass.
- **Pause, resume, delete.** Pausing turns both schedules off and cancels a job waiting or
  running; resuming turns them on and starts an incremental sync. Deleting removes the connector
  and its jobs, then drops the role and ends its sessions (`drop_reader_sql`) on the database roll's
  own record of the link names (`connector.roll`), never the one the configuration shows: the
  cluster's writers can change that (`PUT _connector/{id}/_configuration`), so a configuration that
  no longer shows the link is a 409 and nothing is done. The index stays. Linking under an id the
  cluster has a connector under already is a 409. A role left behind (its project unreachable
  then, or the connector deleted through the cluster's own endpoint) can't sign in.
- **On the fleet.** Syncs run on the cluster's owner like every connector's (lease
  `search:cluster:<id>`), their writes go through the cluster's WAL, and a takeover suspends a
  running sync, which the next owner runs again from the last completed sync's cursor (a new
  login: the old owner's password was the old sync's). The link routes call the cluster through
  `on_owner`; the role SQL runs on whichever node got the call, through pg-control. Postgres is
  off on the roll.sh fleet today, so this runs on rolld nodes that serve both products.

## Web crawler

A website gets in through a native connector whose `service_type` is `roll_web_crawler`
(`search-es` `xpack/entsearch/sync/crawler/`; the design is [crawler.md](crawler.md)). A crawl is a
full sync on the connector runner above, so jobs, schedules, slots, cancel, counters, sealed
credentials and branches' adoption all apply unchanged; the crawler adds:

- **Configuration**: the simple fields (`urls`, `sitemap_urls`, limits, `auth_origin` and the
  sealed `auth_header` or basic auth) in `configuration`, and a JSON subset of Open Crawler's
  config (domains, seed and sitemap URLs, crawl rules, `exclude_tags`, limits) in
  `filtering.advanced_snippet`, validated against the node's ceilings (`roll.crawler.limits.<key>`)
  when the draft is validated and again when a crawl starts. `roll search crawler import` turns an
  Open Crawler YAML file into both.
- **A crawl**: robots.txt of every domain (RFC 9309, token `roll-crawler`), sitemaps (two index
  levels, gzip), then a breadth-first frontier by depth bounded by `url_queue_size_limit`, with a
  visited set of 64-bit hashes. Each URL, and each redirect hop, is checked against the domains,
  the URL limits, `roll.crawler.blocked_hosts`, the crawl rules and robots.txt before it is fetched.
- **Fetching** (`fetch.rs`): through roll's one egress check (`egress.rs`: its resolver, deny
  lists and readiness gate, as connectors and reindex use), no proxy, no
  automatic redirects, the credential only on requests to exactly `auth_origin` over https and never
  after a hop to another origin, bodies capped at 10 MiB of decompressed bytes, headers at 64 KiB,
  10 s connect and socket and 60 s request timeouts racing the job's cancel, one request at a time
  per origin spaced by the larger of `Crawl-delay` and `roll.crawler.min_request_interval`, and
  every byte counted against `roll.connectors.max_bytes_per_second`.
- **Pages** (`html.rs`): `html5ever` builds an arena DOM charged per node and text run to the
  request breaker as it is built (a page over the breaker is one failed document), failed as soon
  as it nests more than 512 elements deep, parsed off the async workers against a deadline, and
  read without recursion; nothing in a page runs. Documents keep Open Crawler's fields and ids.
- **Purge**: only a full crawl that ends `completed` deletes, and only for proof that a page is
  gone; errors and outage-like signs (redirects, non-HTML bodies, empty pages, a robots.txt that
  disallows everything) keep a document for three full crawls in a row and a week, and a crawl
  that didn't refresh most of the index or of an origin, or whose re-checked redirects mostly led
  to one URL, deletes nothing there (`force_purge` lifts this once). Deciding whether URLs may be
  fetched has a 30-second budget a crawl.
- **Sites**: a cluster verifies a domain (registrable, by the public suffix list) with a DNS TXT
  record, covering every origin on it, or one origin with the well-known file it serves itself
  (`crawler/verify.rs`, through the crawler's fetch path), with its owner's token for the site,
  kept in search-control's catalogue (`sites.rs`; `crawler_sites`, re-checked every 30 days with
  retries before a lapse, gone with the cluster), which clusters read through
  `ClusterConfig::sites`. A crawl whose origins are all verified gets its own
  `max_unique_url_count` and the node's request interval; otherwise 1,000 URLs, a second between
  requests to one site across every crawl on the node, and 4 crawls a day per connector and per
  owner and site, counted in the catalogue (`site_crawls`) so the fleet shares the count
  (`roll.crawler.unverified.*`). `crawl-test` (`crawler/probe.rs`) runs one URL through the same
  path; it and verification checks take the site's turns, at most 10 a minute per owner. Every
  product's names (`roll.crawler.fleet_names`, from rolld's `served_names.rs`) are blocked hosts.
  `roll.crawler.enabled` turns crawlers off on a node, checks and `crawl-test` too.

## On the fleet (roll cloud)

Search runs on the same rolld fleet as every other product (docs/cloud/README.md): no image,
stack, proxy or metadata database of its own. On one node (the memory backend) nothing below
applies: every cluster is this node's.

- **Ownership**: a cluster is served by the holder of the lease `search:cluster:<id>`, taken from
  rolld's roll-cluster handle. A cluster is loaded only under a guard of that lease and unloaded
  when the guard's tenure ends (a handoff, a drain, the lease lost): its running tasks stop as
  cancelled with the reason "the node handed the cluster over" (a migration's copy shows it as
  its `canceled`), and its connector syncs as `suspended` for the next owner to resume
  ([Connectors](#connectors)). While it's being handed over the lease is still this node's and is
  renewed, so the requests that run on it finish and their writes are acknowledged; new ones wait
  for the next owner. What still runs after 2 s is told to end: a search answers a `503` with
  `Retry-After`, a request that changes documents by a query says how far it got and that the node
  handed the cluster over. After 5 s the cluster goes without them: a write that isn't acknowledged
  by then is refused with a `503`, and may or may not have been stored, as after any lost answer
  (sending a bulk again is safe with ids of one's own; without, it may store documents twice). An
  async search ends as cancelled, and whoever asks for it at the next owner hears that.
  A node that dies hands nothing over: its running syncs are taken up once they have been silent
  for five minutes. A handover waits for the requests that run on it, not for answers it still
  streams (a completion's, a chat's): they need only their upstream, and go on from the node that
  began them, which stays in the cluster until they're sent, for as long as a handoff may take.
  Their tokens are metered from there: a node that stops makes its last metering pass after that.
  Only those of an answer that still isn't sent by then can be missing (it is cut). An owner gives an idle
  cluster's lease up (`Cluster::release_if_idle`) once it has unloaded, so a sleeping cluster
  belongs to nobody and costs no node anything.
- **Requests**: the Elasticsearch REST listener and the edge's `<cluster>.search.<region>.<domain>`
  read only which cluster a request names (`Host`, the Basic or ApiKey user, the Bearer token's
  prefix), never its credentials, and run it on the owner: here, or forwarded with
  `Cluster::dispatch` to the owner's `/internal/search/rest/…`, signed, bodies streamed. The owner
  authenticates. `/v1/search/clusters/{id}/…` routes that touch a cluster's data run on its owner
  the same way.
- **Fencing is in object storage, not in the lease.** Leases are about where a cluster runs. When a
  node loads a cluster it writes an ownership marker `search/c/<cluster>/owner/<epoch>` with
  `epoch = 1 + the highest marker present` (only the lease holder does this, so two nodes never
  pick the same epoch); every manifest, cluster state and WAL batch carries the epoch, and a node
  whose epoch is below the newest marker gets `Fenced` and stops acknowledging. roll-cluster's own
  epochs aren't used: after `release_if_idle` deletes the lease row they go by the time alone, which two
  nodes may see a second apart.
- **Acknowledgements** wait for the WAL batch in object storage (`--search-sync-objects`, on by
  default on a fleet) and for a valid guard (`Guard::is_valid`) at the moment of the ack.
- **Catalog**: the shared system database (`ROLL_SYSTEM_DATABASE`, schema `search`), through
  `code-sql` like the other products' catalogs; `search.db` (SQLite) on one node.
- **Background work** on owners: metering of loaded clusters; garbage collection of unreferenced
  objects on one node (`singleton:search-gc`), and the purge of deleted clusters whose window
  ended on one node (`singleton:search-purge`); always-on clusters taken by the node they're
  placed on. A deleted cluster has no owner: its restore runs on whichever node gets the call.
- **Drains** (SIGTERM, deploys, Spot): roll-cluster hands every lease off; each cluster flushes and
  unloads as its guard ends, and the next request loads it on its new owner from its manifests and
  the WAL after them.
- **Metering** per cluster: loaded GB-hours, requests, stored GB-months, inference CPU; the
  dashboard compares the cost with Elastic Cloud and Amazon OpenSearch Service for the same
  workload.
- **Embedding** runs where the request runs, on the cluster's owner, from the node's pool (each
  node fetches its own copy of the weights once). `semantic_text` embeds a bulk request's
  documents before they're written and writes each document with its embeddings, so a takeover
  mid-bulk loses nothing: documents written before it are durable with their embeddings,
  documents after it fail with the old owner's fencing error (or their embedding call fails,
  `inference_exception`) and are embedded again only when the client retries them, as on
  Elasticsearch, whose bulk filter embeds before indexing too. An item is never written without
  its embeddings.

## Observability

Per cluster, as Elastic Cloud's Performance tab and logs show them: request metrics and the
search and indexing slow logs, in the dashboard's Performance tab and through
`GET /v1/search/clusters/{id}/metrics` and `/slowlog`.

- **Recording** (`search-server` `metrics.rs`). Each request admitted to a cluster is counted
  by kind, from its path (`search`: `_search`, `_msearch`, `_count`, async search, kNN, EQL,
  ES|QL, SQL, terms enum; `index`: writes through `_bulk`, `_doc`, `_create`, `_update`,
  by-query; `other`), by response class (below 400, 4xx, 5xx, and 429 apart: the cluster's
  rate, in-flight and byte limits, which never ran the request, and its thread pools) and by
  latency, from taking the cluster's permits (queueing included) to the answer being durable.
  Latency goes into a log histogram of 256 buckets (8 per power of two of microseconds, up to
  about 4.5 hours: percentiles within about 6%), which merges exactly, so any range's
  percentiles come from its buckets. A loaded cluster's recorder is a lock and the minute in
  progress (3 KiB, allocated by its first request of the minute); a request bumps a few
  counters under the lock and allocates nothing.
- **Slow logs** (`search-es` `slowlog.rs`). The thresholds are index settings, cached per shard
  as atomics when the index's settings apply, so with none set a phase costs one relaxed load
  and is not timed. Entries wait in the cluster's ring (500 entries, 1 MiB), each with its
  source cut at 1,000 characters (`index.indexing.slowlog.source` for documents) and the
  client's `X-Opaque-Id`; never a header or credential.
- **Where it's kept: the catalog, with the metering.** Every metering pass (60 s) takes each
  cluster's finished and current minutes and new slow log entries
  (`Node::take_observations`) and writes them to the catalog: `search_metrics` holds two fixed
  rings per cluster, one row per slot (1,440 one-minute buckets for 24 hours, 336 one-hour
  buckets for 14 days; a slot's bucket adds up within its minute or hour and is replaced when
  its time comes round), and `search_slowlog` the newest 500 entries. A cluster that unloads
  hands its recorder to the node's carry-over, which the next pass empties, so a sleeping
  cluster holds nothing in memory, has no timer, and writes no row: an idle minute costs
  nothing anywhere. The routes read the catalog and add what the owner recorded since the
  last pass.
- **Outside roll** (`search-control` `openmetrics.rs`): `GET …/metrics/prometheus` answers the
  same figures as OpenMetrics 1.0 text for Prometheus, Grafana and Datadog
  ([guides/metrics-prometheus-datadog.md](guides/metrics-prometheus-datadog.md)). It reads only
  the catalog: today's hour buckets (at most 24 rows) and usage rows, as counters since 00:00 UTC
  with `_created` there. What the owner holds before its next pass is left out, because a pass
  takes it from the node before it's in the catalog and a scrape between the two would see a
  counter go down, which a scraper reads as a restart. The latency histogram folds the 256 log
  buckets into 13 bounds, a log bucket counting under a bound once it ends there.
- **Pushed out** (`search-control` `exports.rs`, the guide's "Push over OTLP"): a cluster's
  export sends its finished minutes (from the minute ring, as OTLP delta sums and histograms),
  its slow log rows (by row id) and its audit objects (by a watermark on their keys' time range,
  and by line within one) over OTLP/HTTP to each of its targets (at most 4 collectors, each a
  base URL or one signal's URL used as is, with its own sealed headers and its own encoding,
  OTLP's JSON or its protobuf; `search_export_targets`;
  an export from before targets is moved to the `default` one at start). Each target's stream's
  read position is a row of `search_export_target_streams`, so one collector failing holds only
  its own batches, claimed in a catalog write on the database's clock before a batch is
  sent and moved only while the claim is still the sender's, so two nodes never send one batch
  and a restart or a takeover carries on from the last batch taken. Delivery is at least once: a
  node that stops between the send and its record sends the batch again once the 120 s claim
  lapses. It skips what's gone before it's sent: slow log entries past the newest 500, minutes
  past the ring's 24 hours, audit objects past the audit log's retention, and what came while a
  stream was off. Delivery runs on the cluster's owner after each metering pass, in a worker the
  pass doesn't await, 8 clusters at a time with each cluster's targets side by side, at most 45 s per target a pass
  (so a node makes at most 8 × 4 = 32 sends at once, each at most 10 s and 2 MiB); it reads the catalog and object storage
  only, so a sleeping cluster stays asleep. A refused batch, or one that can't be built, is held
  and retried threefold from `alert_retry`, or as a 429's or 503's `Retry-After` asks (a 413
  halves the batch first, down to one record); only the cluster's admin moves a stream past
  one, exactly to where the refused batch ended (`…/export/streams/{stream}/skip`). An export runs
  while whoever set it may still administer the cluster (roll-access, asked each pass). URL and header rules and the bounded POST are `roll-otlp`'s,
  shared with roll-access's audit sinks. So is the protobuf (`roll_otlp::proto`): a batch is
  built once, as OTLP's JSON, and a protobuf target's message is written from that JSON by a
  table of OTLP's fields (no protobuf runtime; a JSON field without a row, or a value its
  field can't hold, fails the batch rather than being dropped or wrapped, and such a batch keeps
  where it ends, so the admin's skip moves past exactly it), so the two encodings carry the same records, and a JSON target's
  bytes are what they were. A log batch is bounded on its JSON (500 records, 2 MiB), which its
  protobuf is smaller than. A collector's answer to a protobuf batch is read as protobuf
  (`partial_success`, a `google.rpc.Status`'s message), or as JSON when that's what it wrote. In
  either, the count a collector says it rejected is taken as no less than none and no more than
  the batch held, and a stream's total stops at the top of its range.
- **On a fleet** the owner records (requests run there), and every node's pass writes to the
  shared catalog, so a cluster that moves (a drain, a takeover) keeps its history: the old
  owner's last minutes go in with its next pass, or its shutdown's. Two owners writing the same
  minute during a handoff add up in one transaction. A node killed without a shutdown loses at
  most the minute or so it hadn't handed on.
- **Cost.** Memory: nothing for a sleeping cluster; about 3 KiB per loaded cluster with traffic
  in the current minute (16 finished minutes at most if no pass takes them), plus its slow log
  ring (empty unless thresholds are set; 1 MiB at most). Catalog: at most 1,776 metric rows and
  500 slow log rows per cluster, a few hundred bytes each. CPU, on a release `search-dev`
  answering a `term` search on a 10,000-document index over keep-alive HTTP (2026-11-17,
  three alternating rounds of 20,000 requests, `perf stat` user instructions of the server):
  483.3k instructions per request before (480.3k-485.4k) and 485.6k after (484.5k-486.9k),
  +0.5%, within the rounds' own spread; the recording path alone (classifying the request, the
  clock reads, the recorder) is 112 ns per request (`metrics::tests::record_cost`, release),
  about 0.05% of the request's ~600k cycles.

## Testing

- **Unit tests** in every crate, next to the code.
- **YAML REST suites** (`search-yaml`): Elastic's `elasticsearch-clients-tests` (Apache-2.0,
  vendored), the Elasticsearch 9.x core suite from the official `rest-resources-zip` (downloaded
  at test time into `target/`, never committed — it isn't Apache-licensed) and the OpenSearch
  suite (Apache-2.0). The runner itself is validated against a real Elasticsearch in Docker.
  Every skipped test is listed with a reason in `crates/search-server/tests/yaml/skips.txt`;
  pass counts are tracked in [compatibility.md](compatibility.md).
- **Differential suite** (`crates/search-server/tests/differential.rs`): seeded random
  workloads against roll and `elasticsearch:9` in Docker, comparing hits, scores (float-exact),
  aggregations, errors and headers; differences are minimized into replayable fixtures.
- **Client matrix** (`tests/search/clients/run.sh`): unmodified official clients (Python,
  JavaScript, Java, Go, Ruby, PHP, the OpenSearch clients, django-elasticsearch-dsl) and
  searchkick's own test suite, in Docker.
- **Benchmarks**: Rally tracks against both, `scripts/bench-search.sh`.

`scripts/test-search.sh` (`pnpm test:search`) runs all of it and skips itself when nothing
search-related changed. With `--docker` it also runs search-control's suites on Postgres, a
fleet's catalog (a throwaway `postgres:18-alpine` container; README, "Tests").
