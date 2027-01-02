# stream-broker

The Kafka-compatible broker behind roll streams. Any Kafka client, tool or framework connects to it
over the Kafka protocol. You can also skip the client and produce and consume over plain HTTP. Storage
is bottomless: records are fsynced locally, uploaded to object storage (S3 or a local directory) and
read back from there when they're no longer on disk. Partitions nobody uses close and cost nothing but
their objects.

`rolld` runs it next to the Postgres side. `examples/serve.rs` runs it on its own, which is what the
numbers below use.

```sh
cargo run --release -p stream-broker --example serve -- /tmp/roll-streams   # Kafka :9092, HTTP :7071
```

## How it works

```
 Kafka clients ──TCP :9092──┐                         ┌── HTTP clients, SSE, Confluent REST v3
                            ▼                         ▼
                      handlers/ (wire)          http/ (data + control plane)
                            └──────────┬──────────────┘
                                       ▼
                 Broker: streams → topics → partitions (opened on demand)
                     │            │                │
            groups.rs · txn.rs    │          stream_log::Log  ── segments on local disk
            quotas · SASL         │                │     (fsync, high watermark, tail cache)
                                  ▼                ▼
                    stream.db (SQLite catalog)   uploader ──► object storage (chunks)
                                                   ▲              │
                                       compaction.rs ─────────────┘  remote reads via RemoteCache
```

**Write path.** A produce request is validated and appended as received. The checks cover the CRC,
the idempotent sequence, the size, the timestamps and, for compacted topics, that every record has a
key. The only change is patching the base offset into the batch header; records are never decoded.
Appends from every connection on a partition are group-committed into one fsync. `acks=all` returns
after that fsync, and the high watermark only moves to durable data. So consumers never see a record a
crash could take back. (On the fleet, durable means in object storage; see "On the fleet".)

**Read path.** Fetch returns stored bytes as they are. Recent batches come from a per-partition tail
cache in memory, so tailing consumers don't touch the disk. Older ones are read from segment files
using the offset and time indexes. Anything below the local range comes from object storage through
an LRU `RemoteCache`. Long-polling fetches park on the high watermark and wake when it moves, and
responses are pipelined in request order per connection.

**Tiering.** The uploader runs every second. For each open partition it uploads sealed segments, and
the active segment once 8 MB is pending or its oldest pending byte is 10 s old. Each chunk is whole
batches, at most 32 MB, written to object storage and recorded in the catalog. After upload, local
copies are dropped by `local.retention.ms/bytes` (default 1 h / 256 MB per partition). `retention.*`,
`DeleteRecords` and topic deletion remove the objects too.

**Partition lifecycle.** Nothing opens at startup. A partition opens on its first produce or fetch.
The newest segments are checked (a header-only scan) and the torn tail of a crash is cut at the last
valid batch. After `idle_unload_ms` (10 min) without traffic, once everything is durable and uploaded,
the partition closes:

- It drops its local copies, since object storage has everything. Reads of it come from there until
  it's busy again (`--stream-keep-local` turns this off).
- It writes a clean-close marker so the next open can skip validation.
- It frees its memory.
- It records when retention, local retention or compaction will next have work.

The cleaner (every 30 s) leaves a closed partition alone until that time. So idle partitions cost no
CPU, memory, disk or object-storage requests. All open partitions share one tail-cache budget
(`tail_cache_total_bytes`, 256 MB), and each gets at most `tail_cache_bytes` (1 MB) of it.

**Compaction.** `cleanup.policy=compact` (`compaction.rs`) keeps the latest record per key. It drops
keyless records, aborted transactional data and, after `delete.retention.ms`, tombstones. It reads
uploaded chunks, writes the survivors to new objects (`.c<generation>.kb`, never reusing a key) and
swaps them into the catalog atomically. Offsets don't change. The triggers are
`min.cleanable.dirty.ratio`, `min.compaction.lag.ms` and `max.compaction.lag.ms`. Old objects are
deleted after a grace period, so in-flight reads still find them. If a pass drops the last records
of what it compacts, an empty batch has their offsets (as in Kafka), so the chunks end where they
did.

**Branches** (`branch.rs`, `POST /v1/streams/{s}/branches {name}`, `roll stream branch`). A branch
is a new stream, with its own id and its first key (the secret is in the answer, once), that has
the parent's topics, partitions and configs, the parent's records as of the branch at the same
offsets, and the parent's committed group offsets. Nothing is copied: the branch's chunk rows in
the catalog name the parent's objects. roll previews use it to give a preview the project's
stream data (docs/previews.md).

- **The cut.** The request runs on the parent's owner. It opens every partition and uploads until
  object storage has everything that was visible when the branch was asked for (on the fleet
  that includes records acknowledged only in the write-ahead log), then reads each log's
  `branch_point` under its lock: the end of what's uploaded and the transactions open at that
  moment. One catalog transaction, fenced on the parent, creates the branch: its stream row and
  key, topics with new ids, each partition's log start, the chunk rows below the cut, aborted
  transactions, committed offsets (never past the cut) and group rows. The branch's high
  watermark is the cut, which object storage has.
- **Open transactions** at the cut are aborted in the branch (an aborted range ending at the
  cut), and the offsets waiting in them aren't copied. Their markers come after it, and their producers never write to the branch.
- **After the branch** the two are independent: each appends at its own log end and uploads under
  its own prefix, so the same offset can hold different records in each.
- **Deleting shared objects.** A chunk row's key is its reference. Retention, compaction and
  deleting a topic or a stream delete rows, and the same transaction returns only the keys no
  row of any stream references any more; only those objects are deleted. Deleting a stream or
  topic then sweeps its prefix (write-ahead log objects, leftovers) except keys some row still
  references. So deleting the parent leaves the branch readable, deleting a branch never touches
  the parent, and the last stream to drop a chunk deletes it. Keys are never reused and a
  reference is only ever copied from an existing row, so a key nobody references stays that way.
- **What a branch costs.** `GET /v1/streams/{s}` (`storage`) and `/usage` (`remote`) split object
  storage into `own_bytes` (chunks under the stream's own prefix, or that no other stream
  references) and `shared_bytes`. A fresh branch owns nothing. `/usage`'s estimate bills
  `own_bytes`.

**Semantics.**

- Idempotent producers, including KIP-360 epoch bumps.
- Transactions with KIP-890 verification, the last stable offset and `read_committed`.
- Exactly-once consume-transform-produce.
- Classic consumer groups, including static membership.
- Byte-rate quotas with KIP-219 throttling.
- SASL SCRAM-SHA-256/512 and PLAIN, plus TLS. A connection has 30 seconds to sign in, its TLS
  handshake included, and its requests are at most 512 KiB until then. It may begin three
  exchanges before it has signed in. A key is looked up for every sign-in and HTTP request; an
  address that names 60 different keys nobody has within a minute is asked to try again later
  (`src/names.rs`), while keys that worked there go on.

Every stream is its own isolated cluster with its own topics, groups, transactions, keys and quotas.
Deleting a key also closes the connections and `tail` streams opened with it, at once; Kafka by
default lets a client that has signed in go on.

**HTTP** (`http/`).

- Produce JSON, NDJSON or raw bodies. Keys are partitioned with Kafka's murmur2, so records land on the
  same partition a Kafka client would pick.
- Read with stateless cursors, with long polling, or as Server-Sent Events.
- Server-managed groups lease partitions to consumers and commit for them. These are the same
  committed offsets that Kafka groups see. The leases are in the memory of the stream's owner and end
  with its tenure: after a move consumers go on from what's committed.
- A request that a move cuts off answers 503 with `Retry-After`.
- Confluent REST v3 and the control plane (streams, keys, topics, configs, usage) are under the same
  router.

**Catalog.** Streams, API keys, topics, the chunk index, committed offsets, group and transaction
coordinator state, the write-ahead log's index, owners and usage, through `code-sql`: `stream.db`
(SQLite) on one node, the system database (Postgres, schema `streams`) on the fleet. Partition data
lives only in the logs and in object storage.

## On the fleet

On roll cloud every node runs the broker (docs/cloud/README.md). `Broker::on_fleet` (rolld does it
in a cluster) puts the catalog on the system database and gives each stream one owner node; on one
node (`Broker::new`) none of this applies and nothing changes. The code is `src/fleet.rs` and
`src/wal.rs`.

**Ownership.** A stream is a tenant's whole Kafka cluster (what SASL tenancy maps a key to). It has
one owner, held through the roll-cluster lease `stream:cluster:<stream id>`. Its partitions, its
group and transaction coordinators, its uploads, retention and compaction, its write-ahead log and
all its connections and HTTP requests run there; another node never opens its partitions.

- **Kafka connections** reach any node (the edge advertises the hostname the client used: one
  virtual broker per tenant hostname, `<id>.kafka.<region>.roll.sh`). SASL runs where the
  connection landed; the first request that needs the stream picks where the connection runs. If
  another node owns it, the rest of the connection is spliced there (the edge's signed internal
  hop, product `kafka`), with the bytes already read first. While the stream moves, the connection
  waits (up to 15 s) instead of failing.
- **HTTP** requests about a stream (`/v1/streams/{s}/…`, `/kafka/v3/clusters/{id}/…`) are forwarded
  to the owner through roll-cluster, and wait out a move the same way. Listing and creating streams
  run anywhere. roll storage's notifications into a stream go to its owner too.
- **Background work** (uploads, retention, compaction, group offset expiry, transaction timeouts,
  storage samples) runs only for the streams a node serves. A stream keeps its owner while it's
  idle (its partitions still close and cost nothing): retention needs one.

**Acknowledgements.** A node's disk is a cache there: anything acknowledged must survive losing the
node. So durability is object storage's (`LogConfig::remote`): nothing is fsynced, and the high
watermark moves only when what's below it is in object storage. Every
`--stream-ack-linger-ms` (50 ms) while there are appends, the owner writes one write-ahead log
object with what all of the stream's partitions appended since the last one (records not decoded:
the batches as written, framed by partition), `streams/<stream>/wal/<generation>-<seq>.wal`,
records it in the catalog, and only then moves the high watermarks. Chunks are uploaded as on one
node (8 MB / 10 s), and hold what the write-ahead log has by then; a log object is deleted, oldest
first, once chunks cover it (or its records are before their log's start), a minute has passed and
no open transaction needs it. Later appends that aren't in chunks yet don't keep it.

| `acks` | answered | survives losing the owner |
| --- | --- | --- |
| `all` (`-1`), and the HTTP API's default | once the write-ahead log object with the records is in object storage and recorded | yes |
| `1` | once appended on the owner, before object storage has it | not if the owner dies within about `linger` + one PUT (Kafka's `acks=1` loses records to a leader failure the same way); a planned handoff flushes everything first, so a drain loses nothing |
| `0` | not at all | as `1` |

Consumers only see records below the high watermark, so a record a consumer saw is never taken
back, and no offset is ever given out twice. Expect `acks=all` latency of the linger plus an S3
PUT and a catalog write (tens of ms on S3 Standard), and up to one PUT per busy stream per round
(at most ~20/s at 50 ms) whatever its number of partitions. An owner that can't write to object
storage holds at most 256 MB of unacknowledged appends per stream, then answers produce with
`NOT_ENOUGH_REPLICAS` (retriable).

**Fencing.** Correctness never depends on the lease. A new owner bumps the stream's generation in
the catalog (`Store::claim`); every catalog write that belongs to the stream (the write-ahead log's
index, chunks, log start, aborted transactions, topics, settings, committed offsets, groups,
transactions and the offsets waiting in them) checks the generation in the same transaction, and object keys carry it (`.t<n>` in
chunk keys, the log objects' names), so an owner that lost the stream can't acknowledge, index,
delete or overwrite anything. When a write finds itself fenced, the node gives the stream up and
hands its lease on.

**Takeover** (after a crash, or a handoff): the new owner claims the stream, drops whatever it has
of it locally (a stale cache), reads the stream's topics and the chunk index, replays the
write-ahead log from the first object the last owner had to keep (judged by the catalog alone; the
minute counts back from the newest object), reading up to 32 objects or 64 MB at a time, and appends
what's after the chunks (this also rebuilds idempotent-producer and open transaction state, so a
producer's retry of a batch whose acknowledgement the move cut off is recognised as a duplicate), loads the transaction coordinator's state, and serves; transactions
the last owner left mid-commit get their markers right after. Offsets committed in an open
transaction are in the catalog (`txn_offsets`) from the moment they're acknowledged, and become the
group's in the write that completes it, so a transaction ends the same wherever it ends. Taking over costs a few catalog
reads and a GET per log object it has to read, whatever the size of the stream.

**Handoff** (a drain, rebalancing): the stream's connections close at random moments over up to a
second (so its clients don't all reconnect at once) while the owner keeps serving; requests in
flight finish (within 2 s, except produce: what waits for a group's other members or a long poll doesn't
hold up the move, nor does a client that takes nothing of its answers for a second, or not all in five: it has up to 30 s
more for them beside the move, with pauses of up to 10, and about 10 s in all if its node stops); the owner writes the
last write-ahead log object and uploads its partitions; only then is the lease released. A client sees its connection close and reconnects to the same
hostname, which reaches the new owner (librdkafka and the Java client do this on their own; an
idempotent producer neither loses nor duplicates anything: it sends what has no answer again. Any other
that does so writes a record twice if only its answer was cut off, as after a crash). If the stream is
lost rather than handed off (the owner was fenced), connections close at once, a produce waiting for its
acknowledgement gets `NOT_LEADER_OR_FOLLOWER`, a fetch parked on the partition gets
`NOT_LEADER_OR_FOLLOWER`, and a group request waiting for a rebalance or committing offsets gets
`NOT_COORDINATOR`, as Kafka answers when leadership moves; clients refresh their metadata and retry
on the new owner. Group membership isn't carried over: consumers rejoin, from their committed
offsets. Those expire 7 days after the group was last in use (`offsets.retention.minutes`), which its
owner records at least every 6 hours, so a move doesn't shorten it.

**When a takeover fails** it's tried again, at least every 5 s. Until it succeeds none of the stream's
topics is served: Kafka connections close, and HTTP answers 503. The log says why (`taking the stream over
failed`):

- `topic … (<id>), partition P: no chunk is left and the write-ahead log begins at offset N`: nothing before
  N is recorded any more. If that's as it should be (compaction or retention removed it; what's still there
  is under `streams/<stream>/<id without dashes>/P/`), let the partition begin there, and the next try serves
  everything from N on. Only the operator may do that, straight in the catalog, and it's for good: readers
  never see anything before N again.
  `INSERT INTO streams.partitions (topic_id, partition, log_start) VALUES ('<id>', P, N) ON CONFLICT (topic_id, partition) DO UPDATE SET log_start = excluded.log_start`
- `… offsets A to B are neither in chunks nor in the write-ahead log`: these are missing. Look for them first;
  the same statement would also hide the records before A.

**Per-partition ownership** (a later step) would need: a lease per partition (and per coordinator)
instead of per stream; metadata naming a different (virtual) broker per partition, which means a
hostname per partition owner and certificates for them, or advertising node addresses; a
write-ahead log per partition owner (today's is one per stream, which is what makes it one PUT per
stream); the group and transaction coordinators on their own keys, writing markers to partitions
other nodes own over an internal call; and `acks` semantics unchanged.

## Cold start

No partitions are loaded when the broker starts, and no compute boots per tenant. Startup reads the
catalog and recovers open transactions, so its cost doesn't depend on how much data there is.

The measurements below are from a release build on an M-series Mac with an APFS SSD, using
`examples/serve.rs`. Object storage was a local directory. On S3, add its first-byte latency
(typically tens of ms) to every row that reads from object storage; we haven't measured that here.

| what | time |
| --- | --- |
| broker start → ready (in-process: catalog, transaction recovery, listeners) | 1–4 ms, empty or with 600 partitions and 300 MB |
| process exec → first HTTP answer, measured from a shell polling loop | 25–340 ms (mostly exec and the polling loop) |
| first read of a closed partition, small / 256 MB (from object storage, HTTP round trip with curl) | 1.3 ms / 5 ms |
| the same with `--stream-keep-local` (read from local disk) | 1–2 ms / 2.3–3.1 ms |
| the same read with the partition already open | 0.4–0.8 ms / 1.8–2.3 ms |
| first read after a restart, 256 MB partition | 5 ms (2.4–2.8 ms keeping local copies) |
| local data deleted (catalog kept): first read of a chunk, then reads nearby | 5–7 ms, then 1.2–1.9 ms |

Producing to a closed partition never touches object storage: it opens an empty segment at the next
offset.

`examples/coldopen.rs` times `Log::open` plus the first read, with no HTTP in the way. After a crash,
the last two segments are fully validated. After a clean close, only their headers are read.

| partition size on local disk | after a clean close | after a crash |
| --- | --- | --- |
| 1 MB | 0.12 ms | 0.18 ms |
| 64 MB | 1.7 ms | 9.0 ms |
| 256 MB | 8.5 ms | 22 ms |
| 1 GB | 34 ms | 42 ms |

These sizes only apply to open partitions or `--stream-keep-local`. An open partition keeps at most
`local.retention.bytes` (256 MB) plus the active segment. A closed one keeps nothing, so opening it
costs the same as the 1 MB row.

## Idle

These were measured with `ROLL_IDLE_UNLOAD_MS=5000`. The data was 100 topics × 6 partitions with a few
KB each, plus one topic with 256 MB: 304 MB on disk and 601 partitions in total.

| state | CPU | memory (physical footprint) | local disk |
| --- | --- | --- | --- |
| empty broker | 0.03–0.07 % of a core | 9 MB | 0 |
| just after writing, 601 partitions open | — | 75–100 MB (42 MB of it tail cache) | 304 MB |
| idle, every partition closed | 0.03–0.07 % of a core | 28–35 MB | 2.3 MB (empty files) |
| idle, closed, `--stream-keep-local` | same | same | 307 MB |

A closed partition costs about 3.4 KB of memory: 6,000 closed partitions add 20 MB in total. The
idle footprint above is mostly the allocator holding on to memory from the 256 MB burst.

- **Wake-ups at idle.** Group heartbeat checks every 100 ms, the uploader and transaction timeouts
  every second, the cleaner every 30 s, usage metering every 60 s. None of them do work for closed
  partitions, and none of them make object-storage requests.
- **Why anything wakes up.** Each timer is needed while something could be live. The group check
  expires dead consumers and runs rebalances, which the Kafka protocol requires. The transaction check
  aborts transactions whose producer vanished, otherwise `read_committed` readers would stall. The
  uploader bounds what a lost host can lose. The cleaner applies retention. The meter records usage.
  At idle each wake-up loops over empty lists in microseconds. They could become event-driven to reach
  zero wake-ups, but that's worth about 0.03 % of a core.
- **Allocator.** `rolld` and `serve` use mimalloc. They purge freed pages immediately (the default
  waits 1 s), and each worker collects its heap when it goes idle, so memory freed after a burst
  doesn't stay with parked threads. The same idle run held 334 MB with the macOS system allocator
  (live allocations were about 50 MB) and 84–101 MB with mimalloc's defaults. Neither change cost
  measurable throughput. Collecting more aggressively, with a forced collection on every park,
  brings the idle footprint down to 7–11 MB. But it costs 15–30 % more CPU at moderate request rates,
  so it's off.
- **RSS on macOS.** It overstates use because it counts pages the OS hasn't reclaimed yet. The table
  uses the physical footprint from `vmmap`. We haven't measured Linux yet.

### Compared with stock Kafka

Stock Kafka is `apache/kafka:4.1.0`: single-node KRaft, default config (`-Xms1G -Xmx1G`), in Docker
Desktop's Linux VM. It got the same workload, 601 partitions and 310 MB written with
`kafka-producer-perf-test`. Its CPU comes from the container's cgroup over 60 s and its memory is the
JVM's RSS.

| | Kafka | roll | difference |
| --- | --- | --- | --- |
| idle CPU, empty | 2.3 % of a core | 0.03–0.07 % | 30–75× less |
| idle memory, empty | 312 MB | 10 MB | ~30× less |
| idle CPU, 601 partitions | 1.6 % of a core | 0.03–0.07 % | 25–50× less |
| idle memory, 601 partitions | 644 MB RSS (1.7 GB with page cache) | 28–35 MB footprint | ~20× less |
| local disk, 601 partitions, 310 MB written | 310 MB × replication factor | 2.3 MB once closed | ~130× less with one replica |

Kafka keeps every partition's log and memory-mapped indexes open, reserves a 1 GB heap up front, and
keeps its background threads running (KRaft heartbeats, log maintenance). roll closes partitions
nobody uses, and for those its periodic tasks have no work to do. The two ran on different kernels
(Kafka under Linux in Docker's VM, roll on macOS), so read the ratios as orders of magnitude.

## Local disk (EBS)

Object storage is the system of record; local disk is only a write buffer and a cache. What it holds:

- data not yet uploaded: at most 10 s or 8 MB per busy partition;
- open partitions' recent segments, up to each topic's `local.retention.*` (1 h / 256 MB);
- on one node, `stream.db`, the catalog: small, but it has to persist (see Limits). On the fleet
  the catalog is in the system database and acknowledged data is in object storage, so a node's
  disk holds nothing that can't be lost.

Closed partitions keep nothing. That leaves open partitions as the only part that grows with data,
and `--stream-disk-mb` (`ROLL_STREAM_DISK_MB`) caps it across all of them. Over the cap, the cleaner
drops the oldest uploaded segments first, from whichever partitions hold them, and those reads go to
object storage. Data that isn't uploaded yet is never dropped. Sizing a volume is then the budget plus
a few seconds of peak ingest plus the catalog, however much data the streams retain.

With that, the costs are:

- **EBS.** gp3 bills provisioned size ($0.08/GB-month), so the cap is what you pay for. A 20 GB volume
  is $1.60 a month for any amount of retained data.
- **Throughput.** gp3's baseline is 125 MB/s and 3,000 IOPS. Sustained ingest above that needs
  provisioned throughput, or instance-store NVMe. Group commit keeps IOPS low: one fsync per batch of
  appends, not one per request.
- **Instance store.** NVMe instance storage costs nothing extra and is faster. The catch: on host loss
  it goes along with the un-uploaded tail and `stream.db`. An EBS volume survives the instance and can
  be reattached, so keep `stream.db` on EBS either way.

In the measurement above, the 128 MB budget held 601 open partitions with 304 MB written at 113 MB of
local data, and every record stayed readable.

## Performance

These were measured with a release build on an M-series Mac, with a single broker, 6 partitions and
`acks=all` (so every acknowledgement waits for fsync). The Java tools ran in Docker Desktop, so their
traffic also crosses Docker's VM network.

| workload | result |
| --- | --- |
| librdkafka produce, 200 B records (`examples/bench.rs`) | 0.63–1.1M rec/s (126–225 MB/s) |
| librdkafka produce, 1 KB records | 200–330k rec/s (200–330 MB/s) |
| librdkafka consume, 200 B records | 0.6–2.5M rec/s (120–503 MB/s) |
| librdkafka consume, 1 KB records | 0.89–1.09M rec/s (0.89–1.09 GB/s) |
| `kafka-producer-perf-test`, 200 B, uncompressed / lz4 (Docker) | 321k / 300k rec/s (Docker's network is the limit) |
| `kafka-producer-perf-test` at 1,000 rec/s, `linger.ms=0` (Docker) | p50 14 ms, p99 63 ms, fsync included |
| `kafka-consumer-perf-test` (Docker) | 509k rec/s (97 MB/s) |
| HTTP produce, 100k records (20 MB) in one NDJSON request | durable after 158 ms (630k rec/s) |

The data path never decodes records, so cost follows bytes and batches rather than record count.
Bigger batches, or compression done on the client, get closer to disk speed. The ranges cover
several runs on a laptop, where the client and the broker compete for the same cores. The benchmark
fills the client's queue on purpose, so its average acknowledgement latency measures queueing, not the
broker. The latency to quote is the 1,000 rec/s row.

### Reproduce

```sh
cargo build --release -p stream-broker --examples
./target/release/examples/serve /tmp/roll-streams &              # or: cargo run --release -p rolld
./target/release/examples/bench 127.0.0.1:9092 5000000 200       # produce, then consume, N × size
./target/release/examples/coldopen                               # partition open by size
curl -s localhost:7071/v1/kafka                                  # open_partitions, tail_cache_bytes, …
vmmap --summary $(pgrep -f examples/serve) | grep 'Physical footprint'
```

`ROLL_KAFKA` and `ROLL_HTTP` set the listen addresses for `serve`. `ROLL_IDLE_UNLOAD_MS` and
`ROLL_CLEAN_INTERVAL_MS` make partitions close sooner, which helps when measuring idle use.
`ROLL_STREAM_DISK_MB` and `ROLL_STREAM_KEEP_LOCAL` work as they do for `rolld`.

## Limits

These are planned work, not design limits:

- **One owner per stream.** On the fleet a stream's partitions all run on one node (see "On the
  fleet"); a stream bigger than a node needs per-partition ownership. On one node there's no
  leadership or replication at all.
- **Durability on host loss, on one node.** Acknowledged data is fsynced locally and reaches object
  storage within 10 s or 8 MB per partition, and `stream.db` has to survive with the host (a
  persistent volume). Losing the host's disk loses what wasn't uploaded yet, or everything with the
  catalog. The fleet has neither limit.
- **Producer state across a close.** Idempotent-producer state is rebuilt from local segments when a
  partition opens (on the fleet, also from the write-ahead log on a takeover). So a retry of a batch
  sent before the partition closed (after 10 idle minutes), or over a minute before a stream's last
  append when it moves to another node, isn't recognised as a duplicate. A producer nothing is known of goes on
  with whatever sequence number comes next. Open
  transactions keep their segments local (and their write-ahead log objects), so their state is
  always rebuilt. Snapshotting producer state to object storage would close this gap.
- **Orphaned objects.** An owner fenced in the middle of an upload leaves a chunk object nothing
  points at (its key carries its tenure, so it's never mistaken for data); nothing deletes those
  yet.
- **Not yet supported:** the KIP-848 consumer protocol and share groups (classic groups only), fetch
  sessions (KIP-227; clients fall back to full fetches) and ACLs (keys scope a whole stream).

### What one request, connection or group may have

- A batch unpacks to 64 MiB and 500,000 records and headers at most. A stream's requests that unpack
  batches or write large HTTP answers stand in one line, few streams' at a time; who waits 30 s gets
  an error that clients retry.
- A fetch is answered with 55 MiB at most, and waits five minutes at most. Answers that aren't written
  yet are 128 MiB of a stream and 256 MiB of a node; where that's used up they get smaller. A batch is
  always whole: a large one waits for room, and one of a stream and two of a node go beyond it.
- A connection's fetches are answered one after the other. A client that takes less than 64 KiB in five
  minutes is disconnected.
- 128 MiB of a stream's chunks and 256 MiB of a node's are loaded from object storage at a time.
- A group's member brings 50 protocols and 1 MiB at most. What members bring and are assigned is 32 MiB
  of a group, 128 MiB of a stream's groups and 256 MiB of a node's. A group that's past its own gets GROUP_MAX_SIZE_REACHED (or
  UNKNOWN_SERVER_ERROR for what its leader assigns), which clients take as final; where others have the room it's
  COORDINATOR_NOT_AVAILABLE, and they try again after a pause.
- A name that a request repeats is answered once (or with an error, where Kafka does that).

## Code map

| path | what |
| --- | --- |
| `src/server.rs` | TCP/TLS accept loop, framing, in-order pipelining |
| `src/handlers/` | one module per API family. `mod.rs` lists the supported versions (`APIS`) |
| `src/broker.rs` | streams, topics, partitions, the uploader, cleaner, idle unload and remote reads |
| `src/compaction.rs` | log compaction over uploaded chunks |
| `src/branch.rs` | copy-on-write branches of a stream |
| `src/groups.rs`, `src/txn.rs` | group and transaction coordinators |
| `src/auth.rs`, `src/tls.rs` | SASL and per-stream keys, TLS |
| `src/names.rs` | how the name of a key is looked up |
| `src/records.rs` | record decoding for the few places that need it (compaction, timestamps, HTTP, key checks) |
| `src/store.rs` | the catalog (`code-sql`: SQLite or the system database), fenced writes |
| `src/fleet.rs` | the fleet: ownership, routing and splicing, takeover, handoff, the write-ahead log |
| `src/wal.rs` | write-ahead log objects |
| `src/http/` | the control plane, the HTTP data plane, managed groups, Confluent REST v3 |
| `../stream-log` | the partition log: segments, indexes, group commit, producer state, tiering hooks |

## Tests

`pnpm test:stream` runs clippy and every suite. It skips itself when no stream crate changed since the
last green run. The librdkafka tests build librdkafka from source, which needs `cmake` and, on Linux,
the curl and SASL headers (`apt-get install cmake libcurl4-openssl-dev libsasl2-dev`).

- `tests/protocol.rs`: every API at every version, malformed frames, SASL, what a connection may do
  before it signs in, tenancy, quotas.
- `tests/rdkafka.rs`: librdkafka produce and consume, codecs, idempotence, groups, transactions, admin.
- `tests/java.rs`: the Kafka 4.1 CLI tools, perf tools, verifiable clients and Kafka Streams with
  exactly-once, all in Docker.
- `tests/storage.rs`: tiered reads, retention, torn writes, unclean stops, scale to zero, closed
  partitions keeping nothing on disk, the local disk budget, a branch outliving its parent.
- `tests/cluster.rs`: the fleet, several brokers in one process with leases on the memory backend and
  on DynamoDB Local (`ROLL_CLUSTER_TEST_DYNAMODB`, else `amazon/dynamodb-local` in Docker; skipped
  without either): connections and HTTP through any node, the owner dying with acknowledged records
  only in the write-ahead log, a drain under librdkafka traffic, fencing, and a branch of records
  only in the write-ahead log.
- `tests/compaction.rs`: latest value per key, tombstones, reading across gaps, compaction on
  either side of a branch.
- `tests/http.rs`: the HTTP API and how it interoperates with Kafka clients, branches.

Set `ROLL_E2E_S3_BUCKET` (plus `ROLL_E2E_S3_ENDPOINT` and AWS credentials) to run them against S3.
