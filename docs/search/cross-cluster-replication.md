# Cross-cluster replication: design

`## Next` item 34 in [README.md](README.md). Status: design, nothing built.

## Why

Customers keep a second copy of an index for two reasons. One is **disaster recovery**: another
region takes over when the first is lost. The other is **read-only copies near readers**. Both
incumbents sell this:
- **Elasticsearch:** follower indices (`_ccr`, a paid feature).
- **OpenSearch:** `_plugins/_replication`.

roll has neither; compatibility.md lists cross-cluster replication as none.

roll can make a follower cheaper than either. Elasticsearch's follower asks the leader's primary
for its operations and writes every one again into its own Lucene index and translog: the leader
serves reads, and the follower pays the indexing again.

In roll, segments are immutable objects keyed by a random id (`search/seg/<id>.seg`), already
shared by branches across clusters. Every acknowledged operation on a fleet is in object storage
before the client hears back (`--search-sync-objects`). So a follower in the same object store
can point its own manifests at the leader's segments and replay only the WAL tail after them. No
data is copied, and the leader does no work for it: the leader may sleep while its follower
serves reads.

This doc builds on what exists, with names and code locations as of `1ecb3cfcb`:
- the object layout (`search-store` `keys.rs`), shard manifests (`manifest.rs`), the per-node
  WAL (`wal/`), branches (`branch.rs`), the mark-and-sweep GC (`gc/`);
- fencing (`Store::claim_next`, `fence_check`), links (`remote/links.rs`, `search-control`
  `remotes.rs`) and metering (`search-control` `meter.rs`).

The client surface was observed on private `elasticsearch:9.5.5` and `opensearch:3.9.0` pairs
(461 calls). Elasticsearch's source was not read.

## 1. What clients see

### Elasticsearch 9.5.5

| Call | Answer |
|---|---|
| `PUT /<follower>/_ccr/follow?wait_for_active_shards=N` | Body: `remote_cluster` and `leader_index` (required), `settings`, `data_stream_name`, and ten tuning fields (`max_read_request_operation_count`, `max_outstanding_read_requests`, `max_read_request_size`, the three `max_write_*` ones, `max_write_buffer_count`, `max_write_buffer_size`, `max_retry_delay`, `read_poll_timeout`). Answers `{"follow_index_created":true,"follow_index_shards_acked":true,"index_following_started":true}`. Without `wait_for_active_shards`, the last two are `false`, yet the index follows. |
| `POST /<f>/_ccr/pause_follow`, `POST /<f>/_ccr/unfollow` | `{"acknowledged":true}`. Unfollow needs the index paused, then closed. Reopened, it takes writes. |
| `POST /<f>/_ccr/resume_follow` | An optional body of the tuning fields only. Without a body they go back to their defaults. |
| `GET /<f>/_ccr/info` | `follower_indices[]`: `follower_index`, `remote_cluster`, `leader_index`, `status` (`active` or `paused`), and `parameters` (absent when paused). A plain index gives `{"follower_indices":[]}`. |
| `GET /<f>/_ccr/stats`, `GET /_ccr/stats` | Per index, `total_global_checkpoint_lag` and `shards[]`. Each shard has the leader and follower global checkpoints and max seq_nos, `last_requested_seq_no`, read and write counters and timings, `operations_read`, `bytes_read`, `operations_written`, the three metadata versions, `read_exceptions[]`, `time_since_last_read_millis` and `fatal_exception` (when set). The cluster-wide form adds `auto_follow_stats`. **A paused follower disappears from both**; only `_ccr/info` shows it. |
| `POST /<leader>/_ccr/forget_follower` | Body: `follower_cluster`, `follower_index`, `follower_index_uuid`, `leader_remote_cluster`. Answers `_shards`. A wrong uuid or a second call is still 200, with failed shards (`retention_lease_not_found_exception`). A live follower's lease comes back within about 35 s. |
| `PUT /_ccr/auto_follow/<name>`, `GET /_ccr/auto_follow[/<name>]`, `POST …/pause`, `…/resume`, `DELETE` | Fields: `remote_cluster`, `leader_index_patterns`, `leader_index_exclusion_patterns`, `follow_index_pattern` (`{{leader_index}}` placeholder, not required), `settings`, the tuning fields. Only indices created after the pattern are followed; an index made while it's paused waits for the next leader metadata change. |
| `GET /<leader>/_stats?level=shards` | `retention_leases`: id `<follower cluster>/<follower index>/<follower uuid>-following-<alias>/<leader index>/<leader uuid>`, `source: "ccr"`, `retaining_seq_no`, `timestamp`. |

The follower carries the setting `index.xpack.ccr.following_index: "true"` while it follows or
is paused.

**Settings, mappings and aliases** reach the follower with the next operations read on each
shard:
- the mapping;
- aliases, as `is_write_index: false`, with their filters;
- of the settings, only the ones read when a document is parsed (`index.mapping.*.limit`,
  `max_ngram_diff`, `max_shingle_diff`).

A new follower starts from a full copy of the leader's settings.

**Read-only refusals** (403 `status_exception`):
- Index, delete, update, bulk items and delete-by-query: `a following engine does not accept
  operations without an assigned sequence number`.
- Put mapping: `can't put mapping to the following indices [f]; the mapping of the following
  indices are self-replicated from its leader indices`.
- Aliases: `can't modify aliases on indices [f]; aliases of following indices are
  self-replicated from their leader indices`.
- Allowed: `PUT _settings`, refresh, force merge, close, open, and deleting the index.

**Errors clients hit**, verbatim:
- **No license:** 403 `security_exception` `current license is non-compliant for [ccr]`.
- **Missing leader:** 404 `index_not_found_exception`.
- **Unknown alias:** 404 `no_such_remote_cluster_exception`.
- **Follower name taken:** **500** `snapshot_restore_exception` `[default:_ccr_leader:_latest_/_latest_]
  cannot restore index [f] because an open index with same name already exists in the cluster.
  Either close or delete the existing index or restore the index under a different name by
  providing a rename pattern and replacement name`.
- **Overriding a leader setting:** 400 `can not put follower index that could override leader
  settings {…}`; for `index.soft_deletes.enabled` it's a 500.
- **Closed leader:** 400 `index_closed_exception`.
- **Leader alias:** 400 `cannot follow [a], because it is a ALIAS`.
- **Pause twice:** 400 `no shard follow tasks for [f]`.
- **Resume while active:** 400 `resource_already_exists_exception` `task with id {<uuid>-0}
  already exist`.
- **Unfollow:** 400 `cannot convert the follower index [f] to a non-follower, because it has not
  been closed`, or `…has not been paused`.
- **Paused, plain or missing index:** 404 `resource_not_found_exception` `No shard follow tasks
  for follower indices [x]`.
- **`forget_follower` with `{}`:** 500 `null_pointer_exception`.
- **Leader index deleted:**
  - Info stays `active`, and each shard's stats show `fatal_exception`
    (`index_not_found_exception`).
  - The follower stays readable and read-only.
  - Resume is 404. Against a leader created again under the same name, it's 400 `follow index
    [f] should reference [<new uuid>] as leader index but instead reference [<old uuid>] as
    leader index`.
- **Leader down:** `read_exceptions` grow (`connect_transport_exception`), and the follower
  catches up by itself once the leader is back.

### OpenSearch 3.9

| Call | Answer |
|---|---|
| `PUT /_plugins/_replication/<f>/_start` | Body: `leader_alias`, `leader_index` (required), `use_roles{leader_cluster_role, follower_cluster_role}` (ignored without security), `settings`. `{"acknowledged":true}`. |
| `POST …/<f>/_pause` | An optional `reason`. `_resume` and `_stop` need a body (`{}`). |
| `PUT …/<f>/_update` | `{"settings":{…}}`. The last call wins. |
| `GET …/<f>/_status[?verbose=true]` | `status` (`SYNCING`, `PAUSED`, `FAILED`; `BOOTSTRAPPING` is documented, but the test indices restored too fast to see it), `reason`, `leader_alias`, `leader_index`, `follower_index`, `syncing_details{leader_checkpoint, follower_checkpoint, seq_no}`; verbose adds per-shard details. A stopped, plain or missing index answers 200 `{"status":"REPLICATION NOT IN PROGRESS"}`. `_status` asks the leader: 500 `replication_exception` `failed to fetch replication status` when it's down. |
| `POST /_plugins/_replication/_autofollow`, `DELETE …/_autofollow` | `leader_alias`, `name`, `pattern`, `use_roles`. No GET (405). Rules also follow indices that existed before them, keep the leader's name, and poll about once a minute. |
| `GET …/autofollow_stats`, `…/follower_stats`, `…/leader_stats` | Counters: syncing, paused, failed and bootstrapping indices, operations read and written, checkpoints, and translog and Lucene read times. |

The follower carries `index.plugins.replication.follower.leader_index: "<alias>:<index>"`.
Leader settings and aliases arrive on the poll, all of them (unlike Elasticsearch).

**Read-only refusal:**
- The message: 403 `cluster_block_exception` `index [f] blocked by:
  [FORBIDDEN/1000/index read-only(cross-cluster-replication)];`.
- It covers writes, put mapping, `PUT _settings`, aliases, close, force merge and delete. Refresh
  is allowed.
- `_stop` makes the index writable at once, without closing it.

**Errors**, verbatim:
- **Follower exists, including a stopped one:** 400 `Cant use same index again for replication.
  Delete the index:<f>`.
- **Missing fields:** 400 `Validation Failed: 1: Mandatory params [leader_alias, leader_index] are
  missing for the request;`.
- **Pause twice:** 400 `resource_already_exists_exception` `Index <f> is already paused`.
- **Resume while running:** `Replication on Index <f> is already running`.
- **Anything on a non-follower:** 400 `No replication in progress for index:<f>`.
- **A duplicate auto-follow rule:** 500 `Exisiting autofollow replication rule cannot be
  recreated/updated`.
- **Leader index deleted:** the follower goes to `PAUSED` with `reason` `AutoPaused: …
  IndexNotFoundException …`. Resuming against a leader created again under the same name: 404
  `Retention lease doesn't exist. Replication can't be resumed for <f>. Use force_resume=true to
  restore from snapshot.`

### What roll answers, and where it differs

- **Routes, bodies, fields and errors are each dialect's,** gated on `Dialect`. That includes
  Elasticsearch's 500 for a taken follower name, the auto-follow quirks above, and
  OpenSearch's all-settings sync against Elasticsearch's parse-time-only sync.
- **No license error.** roll's clusters report the features of a license that includes `ccr`
  (`xpack` `ccr: true` today).
- **Tuning fields are accepted, validated and echoed** in `_ccr/info` with Elasticsearch's
  limits. They change nothing: roll reads objects, not batches of operations from a primary.
  compatibility.md says so.
- **Force merge on a follower answers 200 and does nothing.** Its segments are the leader's.
- **`remote_cluster` / `leader_alias` must be a link** (README, "Cross-cluster search"), never an
  arbitrary seed address. That is already true of every remote that roll can reach.

## 2. A follower in the same object store

### The follower index

A follower index is an ordinary index of the follower cluster with a `follow` record in its
metadata:
- the leader's cluster id, index name and uuid;
- the link alias;
- the parameters;
- `state`: following, paused or failed.

Each follower shard's manifest carries a `follow` section:
- the leader manifest it is based on (`(epoch, generation)`);
- its replay position: the leader epoch, its node, the last WAL object applied, and
  `max_seq_no`.

**Bootstrap** (Elasticsearch's restore from the remote, OpenSearch's `BOOTSTRAPPING`):
1. The follower's owner reads the leader's latest cluster state and shard manifests. It reads
   them as objects, without the leader's lease and without waking it.
2. It creates the index from the leader's metadata (uuid of its own, settings overrides
   validated as each dialect does).
3. It writes one manifest per shard naming the leader's segments and live-docs generations, as
   `Store::branch` does for a whole cluster, with the leader manifest's `local_checkpoint` as
   its base.

Nothing is copied; a 500 GB index follows in the time it takes to write its manifests.

### The tail: reading the leader's WAL from the store

The leader's operations after its manifest are in WAL objects: `search/wal/<node>/<seq>.zst`,
one stream per node shared by every cluster on it, with a shard's records in one zstd block and
a directory of blocks with min/max `seq_no`. The follower reads them directly:
- **Which nodes.** The leader manifest's `wal` sources name the nodes and ranges before its
  owner's tenure. The current tenure is the newest ownership marker
  `search/c/<leader>/owner/<epoch>`. The marker needs to record the node that claimed it, and
  the first WAL sequence it wrote; that's a small addition to `claim_next`.
- **Which bytes.** The directory of each new object on that node, then a range read of the
  leader shard's block only. Records are filtered as replay filters them: cluster, index uuid,
  shard and epoch (`wal/replay.rs`).
- **When.** Polling with `LIST` every second would cost about $13 a month per follower at
  S3's prices. So the leader's owner tells the follower's owner instead: it keeps an in-memory
  registry of the follower clusters that follow its indices, refreshed from the catalog
  (`search_followers`) every minute. When it ships a WAL object holding one of those shards, it
  sends a fleet message (in process or signed, as links send) naming the object key. The
  follower `GET`s that object. A `LIST` every 30 s catches a lost message. An idle leader costs
  its followers nothing, and a sleeping one is never woken.

**Applying only what the leader kept (decision).** After a takeover, the leader's new owner
keeps the old owner's WAL objects that existed when it listed them ("frozen at what exists",
`wal/replay.rs`). An old owner that lost its lease may still ship one more object, which nobody
acknowledged and the new owner never replays. The follower must not apply it either. The rule:
- The follower applies a batch of objects of epoch E only after reading them, and then finding
  no ownership marker newer than E.
- A new owner writes its marker before it lists anything (`claim_next` comes first, `node.rs`),
  and object stores list after write consistently.
- So every object the follower read before the newer marker existed was in the new owner's
  frozen set. Every operation the follower applies is part of the leader's history.
- When a newer marker appears, the follower finishes epoch E from the new owner's first
  manifest's frozen range and moves on.

The other choice was Elasticsearch's: ask the leader's primary for operations up to its global
checkpoint. That needs the leader loaded and serving, which costs it a wake and CPU per
follower, and it's what roll doesn't need.

**Rebasing instead of flushing (decision).**
- The follower replays the tail into its in-memory buffer, as a following engine applies
  operations: the leader's `_seq_no`, `_primary_term` and `_version` are kept.
- It never flushes segments of its own. When the leader writes a new manifest (a flush or a
  merge), the follower rebases on it: its searcher switches to the leader's new segments, and
  it drops buffered operations at or below the new `local_checkpoint`.
- Then it writes its own manifest (its epoch, fenced as every write is) naming the new base.
- A follower in the same store therefore writes no segment, and no WAL record of its own: its
  manifest keeps the leader's WAL range from its position alive, so a takeover replays the
  same objects again (idempotent by `seq_no`).

### Retention: the follower's manifest is its lease

The GC deletes a segment, live-docs or WAL object only when no retained manifest, pin or reset
copy under `search/c/` in the bucket names it, in two passes an hour apart (`gc/mod.rs`). A
follower's manifest names the leader's segments it's based on and the leader's WAL from its
position. So:
- **Merges on the leader** write new segments and a new manifest. The old segments stay alive
  while the follower's last manifest names them; the follower rebases, and they become garbage
  an hour later.
- **Searches in flight on the follower** hold the old segments as today: point in time and
  scrolls write pins.
- **A paused follower** still names its WAL range, which holds the leader's WAL. That's
  Elasticsearch's retention lease, and it expires the same way:
  - after `index.soft_deletes.retention_lease.period` (12 h) the follower drops the WAL range
    from its manifest;
  - on resume it rebases on the leader's newest manifest instead of replaying.

  roll never loses a follower to an expired lease. Elasticsearch's resume would fail there.
- **The leader's `_stats`** shows each follower's lease in Elasticsearch's id format, from
  the catalog's followers. **`_ccr/forget_follower`** drops the follower's WAL range, so its
  next step rebases. That's harmless, as on Elasticsearch, where the lease comes back.

### Fencing on the fleet

The follower is an ordinary cluster:
- **Following runs only on its owner,** under its guard of `search:cluster:<follower>`.
- **Every manifest it writes carries its epoch** and passes `fence_check`. A node whose guard
  ended stops at its next write, as for any cluster.
- **It writes only under its own prefix.** It never takes the leader's lease, never writes a
  marker there, and never needs the leader loaded.
- **Its position is in its manifests.** On a takeover, the new owner loads the follower's
  manifests and continues from the position they record.
- **Lag** is the leader's newest acknowledged operation, the max `seq_no` in the WAL objects it
  has shipped, minus the follower's applied `seq_no`, in operations and milliseconds. It feeds
  `_ccr/stats` (`leader_global_checkpoint`, `follower_global_checkpoint`,
  `time_since_last_read_millis`) and `_status`'s `syncing_details`.
- **Expected lag when both clusters are loaded:** under two seconds. That's the WAL's ship
  interval (1 s), the notification, a `GET`, and the refresh interval.

**A following cluster stays loaded (decision).** A sleeping follower would lag without bound,
and disaster recovery expects a live copy, so a cluster with an active follower index keeps its
lease and is metered as loaded. Pausing every follower lets it sleep again. A lazy follower,
which sleeps and catches up when woken, is a later slice for read copies.

### Read-only

- **The marker is not a block.** The follower's `follow` record makes the index read-only; it's
  not an `index.blocks.*` setting, which a tenant could clear. Only unfollow, `_stop` or
  promotion removes it.
- **Writes are refused before parsing,** in `write.rs` `check_target`, and metadata writes in
  `api/indices.rs` and `aliases.rs`. The refusals are each dialect's, listed above.
- **What each dialect allows:**
  - Elasticsearch: `PUT _settings`, refresh, force merge, close, open and delete.
  - OpenSearch: refresh only.
- **What the follower shows:** Elasticsearch's flavor shows `index.xpack.ccr.following_index`.
  OpenSearch's shows `index.plugins.replication.follower.leader_index` and the block in
  `_cluster/state`.

### Mappings, settings, aliases

- **When.** Before applying a WAL batch, the follower checks the leader's cluster state
  generation: a `LIST` of `state/`, which is small. When it moved, the follower copies the
  leader index's metadata.
- **What, on Elasticsearch:** the mapping, the aliases, and the parse-time settings.
- **What, on OpenSearch:** all of the settings, plus aliases and mapping.
- **Order.** The leader publishes a dynamic mapping update to its cluster state before it
  applies the operation that caused it (`write.rs`). Slice 1 must also make sure the state
  object is in the store before that operation's WAL batch is acknowledged. Otherwise the record
  must carry its mapping version, so the follower never applies an operation it can't map yet.

### When the leader merges, is deleted or is restored

| Leader event | Follower |
|---|---|
| Merge, force merge, expunge (roll previews' masking too) | Rebases on the new segments. A follower of a masked leader is masked too, as on Elasticsearch. |
| Index closed | Stops at its position; resumes when it reopens (`read_exceptions` meanwhile, as observed). |
| Index deleted | Keeps its last manifest, readable and read-only. Stats show `fatal_exception` (`index_not_found_exception`) on Elasticsearch's flavor; OpenSearch's goes to `PAUSED` with an `AutoPaused:` reason. Resume answers each dialect's errors. Unfollow or promotion keeps the data. |
| Index created again under the same name | Each dialect's uuid-mismatch error on resume. |
| Cluster deleted (kept 7 days) | Same as index deleted. The kept copy names the segments too, and the follower's own manifests keep alive what it needs, even after the purge. |
| Cluster restored | Same catalog id and index uuids. The leader's history restarts at the restore (`restored_at`), so the follower rebases on the restored manifests. |
| Reset (`POST …/reset`) | History rewritten: the follower rebases on the reset manifests, discarding operations past them, and logs it. |

## 3. A follower in another region's object store

On roll cloud each region has its own fleet and bucket. A follower in region B can't name region
A's objects, because region B's GC doesn't see region A's manifests and the other way round.
So it copies segments once, and replays the tail from region A.

- **Reads go bucket to node.**
  - The follower's owner asks region A's fleet, as a link request does, with the link's
    credential (the leader's own security authenticates it).
  - Region A answers with presigned `GET` URLs for exactly the keys the follower needs: manifests,
    state, WAL blocks and segments.
  - Bytes go from region A's bucket to region B's node; region A's nodes only sign. The leader
    never serves data.
- **Copy once, same key.**
  - A segment is copied to region B's bucket under the same key, `search/seg/<id>.seg`. The ids
    are random 128-bit values, so keys can't collide.
  - Two followers of one leader in region B share one copy, and their manifests read as the
    leader's do.
  - Region B's GC keeps the copy while a manifest names it.
- **Checksums:**
  - The `PUT` carries `x-amz-checksum-crc32c` of the bytes as read, so the target store checks
    the transfer.
  - Before a manifest names the copy, the follower checks the segment's own whole-file CRC with
    the codec (`segment_verifier`, which downloads already run).
  - WAL records carry crc32c already. A mismatch is a retry, never a manifest entry.
- **Retries:**
  - Copies are idempotent by key: a `PUT` is atomic, and a repeated one writes the same bytes.
  - They retry with backoff up to `max_retry_delay`. Failures show in `read_exceptions` and in
    `_status`'s `reason`.
  - A shard stays at its last good position until its copy succeeds.
- **Holding the leader's objects.** Region A must keep what region B hasn't copied yet:
  - When it signs, region A writes a hold, `search/c/<leader>/hold/<follower id>/<shard>.json`,
    naming those segments and the WAL range.
  - Region A's GC treats holds as roots until they expire (the lease period, 12 h, renewed by
    each signing). A follower region that disappears can't pin the leader's storage for more
    than 12 h.
- **Durability in region B.** Region A can't keep region B's position safe, so a remote follower
  writes the operations it replays to its own WAL in region B, until the segments holding them
  are copied. After region A is lost, region B has its manifests plus its WAL.
- **Bandwidth.**
  - The initial copy is the leader's stored bytes. After that, new and merged segments are
    copied.
  - A tiered merge policy rewrites each byte a few times. So a segment is copied only once it
    has been in the leader's manifests for `copy_delay` (10 min); meanwhile the tail replays from
    the WAL, which is much smaller. Short-lived small segments are merged away before anyone
    copies them.
- **Customer-owned buckets** (a follower storing into the customer's own account) need a
  per-cluster store, which roll doesn't have (one store per node today). That's a later slice:
  - its credentials would be a roll secrets reference, bound with `bind_ref` and read with
    `resolve_as`, its maker re-checked on every use, as snapshot repositories' references are;
  - the key would never be logged or returned.

## 4. Promotion when the leader is lost

- **Elasticsearch:** pause, close, `_ccr/unfollow`, open. **OpenSearch:** `_stop`. Both stop
  where the follower is: neither waits to catch up.
- **roll adds `promote`** (`POST /v1/search/clusters/{id}/followers/{index}/promote`):
  1. It drains to the end of the leader's WAL in the store, applying the batch-and-marker rule
     to the last object.
  2. Then it unfollows: a final manifest under the follower's epoch with no `follow` section,
     and the index metadata without the marker.
  3. The index then writes its own WAL and segments. The shared segments stay shared, by key.

What roll can promise:
- **Same store, a fleet:**
  - **RPO 0** for acknowledged writes. Every acknowledged operation is in object storage
    (`sync_objects` is required on a fleet), and the drain reads to the end.
  - **RTO:** the drain (seconds) plus one manifest write per shard, under a minute.
  - This protects against losing or deleting the leader cluster, not the region.
- **A single node without `--search-sync-objects`:** acknowledged operations can be on local
  disk only, so the RPO is the WAL's ship interval (1 s).
- **Another region:**
  - **RPO:** the follower's lag at the moment of loss (seconds when healthy).
  - **RTO:** one manifest write per shard, then repointing clients (DNS).
  - `_ccr/stats` shows the lag to plan with. The dashboard alerts when it passes a threshold.

**Split brain.**
- **One writer per index, always.**
  - Promotion is a manifest write under the follower's epoch.
  - A follow step still running on an old owner is fenced at its next write.
  - A promoted index never applies a leader operation again.
- **Promotion never follows back.**
  - If the leader's region returns, its cluster keeps running as before; roll doesn't fence it.
  - Elasticsearch doesn't fence it either, and a region that can't be reached can't be fenced.
  - Following again in either direction is an explicit new follow, which bootstraps from
    scratch.
  - Which copy takes writes is the customer's choice (DNS), and the dashboard shows both as
    writable.

## 5. Security

- **Both sides authorize.**
  - **On the follower cluster:** the caller needs each dialect's follower-side privileges.
    Elasticsearch: `manage_follow_index` on the follower name, and `manage_ccr` for
    auto-follow (both in roll's privilege table already). OpenSearch: the replication actions on
    the follower.
  - **On the leader:** the link authorizes, as links already do. On Elasticsearch's flavor, the
    `cross_cluster` key's `replication` access names the leader indices (roll's keys accept
    `replication` already; `read_ccr` on the leader's side). `forget_follower` needs
    `manage_leader_index`. On OpenSearch's flavor, the link user's role gets a `replicate`
    section of names, beside `search`. The link's ceiling bounds both.
- **Never across tenants by accident.**
  - A link joins clusters of one owner, or exists because its maker administers both;
    `link_holds` re-checks the maker on every use.
  - Following checks the link at the follow, at every resume, and at least once a minute while
    it runs.
  - A link that stops holding pauses the follower with a `security_exception` reason. Nothing
    else lets one tenant read another's objects.
- **No document or field security.** The follower reads objects directly, so the leader's
  per-user DLS and FLS can't apply. A follow is refused when the link's privileges on the leader
  index carry document or field security. Elasticsearch refuses those too, though that wasn't
  observed here: slice 1 checks it against the image with security on.
- **No hidden, system or dot-prefixed indices,** and no data stream backing indices except
  through `data_stream_name`. This matches the link ceiling.
- **Audit.** Follow, pause, resume, unfollow, stop and promote are audited on the follower
  cluster, and so is every hold region A writes.

**`/v1/search` routes** (`docs/search/README.md`'s API table; rows in `roll-access` `catalog.rs`;
followers run on the follower's owner, under `/v1/search/clusters/{id}/`):

| Route | Catalogue | MCP |
|---|---|---|
| `GET …/{id}/followers` (each follower index: leader, state, lag, last error) | R | `search_list_followers` |
| `POST …/{id}/followers/{index}/pause` | W | `search_pause_follower` |
| `POST …/{id}/followers/{index}/resume` | W | `search_resume_follower` |
| `POST …/{id}/followers/{index}/promote` | D (irreversible) | none: `no-tool.txt`, "a person's call: promotion can't be undone" |

Following itself, auto-follow patterns, and unfollow stay on the cluster's REST API (`_ccr/…`,
`_plugins/_replication/…`), authorized by the cluster's own security, as every REST call is. The
dashboard's follow form calls them through `…/{id}/request`. A body field added to these routes
goes in the tool's arguments or `no-field.txt`. `pnpm test:mcp-sweep` runs the tools.

## 6. Metering

- **Same store:**
  - **Stored GB-months:** only what the follower alone keeps alive, i.e. its `own_bytes`
    against the leader. The leader pays for the shared segments as today.
  - That's a decision. Branches pay for their shared segments in full today, and keep doing so.
    A follower pays only for what it alone holds, because the point is a cheap copy, and charging
    both clusters for one set of bytes would bill the customer twice for one object.
  - **Loaded hours:** as for any loaded cluster, while it follows.
  - **Requests:** the follower's own searches.
  - **Store reads:** the follower's object reads (`GET`s and the 30 s `LIST`s) are roll's cost,
    counted per follower (`replication_reads`) and folded into the loaded-hour price until they
    show up in the bill.
- **Another region:**
  - **Stored GB-months:** in full in region B, since it's a real copy there.
  - **Transfer:** a new meter, `replicated_bytes` (inter-region transfer, at cost), on the
    follower's owner.
  - The follower's own WAL is part of its storage.
- **Price comparison:** the dashboard compares a follower's price with Elastic Cloud's CCR (a
  second deployment) and Amazon OpenSearch Service's (a second domain), as it does for clusters.

## 7. Slices

1. **Same store, same owner, Elasticsearch's flavor:**
   - `_ccr/follow`, `pause_follow`, `resume_follow`, `unfollow`, `_ccr/stats`, `_ccr/info`;
   - read-only and the metadata sync;
   - the retention view and `forget_follower`.

   The follower is loaded while it follows. This slice brings the leader-to-follower WAL
   notification, the owner-marker node field and the `search_followers` catalog table, and it
   holds every rule above that doesn't mention another region.
2. **OpenSearch's flavor:** `_start`, `_pause`, `_resume`, `_stop`, `_status`, `_update`,
   `follower_stats` and `leader_stats`.
3. **Auto-follow,** both dialects' rules.
4. **`/v1/search` followers routes,** catalogue rows, MCP tools, the dashboard (follow form, lag,
   promote) and `promote`.
5. **Links between owners** through an explicit grant (a link made by someone who administers
   both).
6. **Another region:** presigned reads, the copy with checksums, holds, the follower's own WAL,
   `copy_delay` and `replicated_bytes`.
7. **Lazy followers** for read copies (sleep, catch up on wake).
8. **Customer-owned buckets,** once clusters can have a store of their own.

## 8. Tests

Lean, one per invariant, durability and fleet first:
- **GC keeps what a follower names** (search-store `tests/`): a leader merge leaves the old
  segments and WAL alive while a follower's manifest names them. After the follower rebases,
  two GC passes delete them. An expired hold in region A stops protecting its objects.
- **Only the leader's history is applied** (search-store): a WAL object a fenced owner ships
  after the new marker is never applied. The test builds the objects and the marker in the
  order a race would produce, deterministically, with no timing.
- **Leader takeover mid-follow** (search-server `tests/`): after the leader's owner changes
  under load, the follower's documents equal the leader's acknowledged ones, compared on `_id`,
  `_seq_no` and `_version`.
- **Follower takeover** (search-control `tests/cluster.rs`, several nodes in one process): the
  new owner continues from the manifest, with no duplicates and no gap, and the old owner's next
  write is fenced.
- **Promotion** (search-control `tests/cluster.rs`): delete the leader cluster mid-write, promote
  the follower, and get every acknowledged document. That's the RPO 0 claim.
- **Read-only and the surface** (search-es `tests/`, fixtures checked against both references):
  - each dialect's refusals and errors;
  - unfollow and `_stop` make the index writable;
  - a paused follower is missing from `_ccr/stats`.
- **Tenancy** (search-control `control.rs`):
  - a follow through a link that doesn't hold is refused;
  - revoking the link pauses the follower within a minute;
  - a leader role with document security refuses the follow.
- **Another region** (search-store, a fake second store): a corrupted copy fails its CRC, is
  retried and is never named by a manifest.
- **Performance** (benchmarks, not CI): lag under a sustained `_bulk` load on a benchmark lane,
  and the store requests per follower per hour, both recorded in docs/benchmarks/search.md
  before slice 1 lands.
