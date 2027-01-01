# Cross-cluster replication: design

`## Next` item 34 in [README.md](README.md). Status: slice 1a is built (section 10 says what
it settled and what waits); the rest is design.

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
data is copied, and once the follow is authorized (§5) the leader does no work for it: the
leader may sleep while its follower serves reads.

This doc builds on what exists, with names and code locations as of `1ecb3cfcb`:
- the object layout (`search-store` `keys.rs`), shard manifests (`manifest.rs`), the per-node
  WAL (`wal/`), branches (`branch.rs`), the mark-and-sweep GC (`gc/`);
- fencing (`Store::claim_next`, `fence_check`), links (`remote/links.rs`, `search-control`
  `remotes.rs`) and metering (`search-control` `meter.rs`).

The client surface was observed on private `elasticsearch:9.5.5` and `opensearch:3.9.0` pairs
(461 calls), both with security off. Elasticsearch's source was not read.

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
- of the settings, the ones read when a document is parsed and mapped: the `index.mapping.*`
  settings (the limits, `ignore_malformed`, `coerce`, `ignore_above`, the
  `ignore_dynamic_beyond_limit`s; static ones changed while the leader index was closed too),
  `max_ngram_diff` and `max_shingle_diff`. `max_result_window`, `refresh_interval` and the
  rest aren't copied. The capture is `search-server/tests/fixtures/ccr-settings-9.5.5.json`.
- A resume of a plain index answers 400 `follow index [x] does not have ccr metadata`; `GET
  <pattern>/_ccr/stats` answers 404 `No shard follow tasks for follower indices [<pattern>]`.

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
- **Unfollow a plain index, or unfollow twice:** 400 `illegal_argument_exception` `index [x] is not
  a follower index`.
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
- **Security wasn't observed.** Both runs had security off, so privilege errors, `use_roles` and
  the document and field security refusal come from the secured runs at the start of slice 1a
  (§5).

## 2. A follower in the same object store

### The follower index

A follower index is an ordinary index of the follower cluster with a `follow` record in its
metadata. The record holds:
- the leader's catalog id, the leader index's uuid, and the link alias;
- the leader's **history id** (below);
- the parameters and `state` (following, paused or failed).

Each follower shard's manifest carries a `follow` section: the leader manifest its state comes
from (its full version: epoch, generation and token, since two puts can share the first two) and
its cursor (below).

**The leader's identity in the store.** Objects are keyed by cluster name (`search/c/<name>/`),
and a deleted cluster's name is free at once for its own project (`Control::keep_deleted`). So a follower never
trusts a name:
- **At every check** it resolves the leader's catalog id to its current name through the link
  row, and matches the index by uuid, never by name.
- **It stops** when the name no longer belongs to that id.
- **The history id.** Leader manifests and cluster states carry a `history` id: random, set when
  the cluster is created, rolled by every restore and every reset (`reset.rs`), and copied by a
  branch. A manifest with another history id is another history, whatever its epoch or
  generation says. That's how a follower tells a restored or reset leader from a newer write.
  Epochs alone can't: `claim_next` starts again at 1 after a delete and restore.

**Bootstrap** (Elasticsearch's restore from the remote, OpenSearch's `BOOTSTRAPPING`):
1. The follower's owner reads the leader's latest cluster state and shard manifests as objects,
   without the leader's lease and without waking it, trusting them by the rule below.
2. It creates the index from the leader's metadata (uuid of its own, settings overrides
   validated as each dialect does).
3. It writes one manifest per shard naming the leader's segments and live-docs generations, and
   the leader manifest's own `wal` ranges.

Unlike `Store::branch`, it copies those ranges **open**. A branch freezes them and cuts at
`until_ms`, which is right for a fixed point and wrong for a live leader. Nothing is copied: a
500 GB index follows in the time it takes to write its manifests.

### The invariant

> **A follower shard's state is always one trusted leader manifest M, plus the replay of M's
> own `wal` ranges up to the follower's cursor.**

Everything below keeps it, and it is what makes rebases, a follower takeover, and a leader
reset, restore or takeover correct with no special case:
- **Rebase on a newer trusted manifest M'.** The buffered tail survives only when the cursor
  lies inside a range M' names: same node, same epoch, with `from` at or before the cursor.
  Then the follower drops the buffered operations at or below M''s `local_checkpoint`.
- **Otherwise** it drops the whole buffer and replays M''s ranges from their start. That covers
  a leader that was reset or restored (another history id), a new tenure, and a follower behind
  M'. The operations are all in the store, so this costs a replay, never a copy.
- **A follower takeover** loads the follower's manifest (M and the cursor) and continues from
  there.

While it follows, the follower flushes no segments of its own and writes no WAL record. Its
manifest names M's segments and ranges, so a takeover replays the same objects again (idempotent
by `seq_no`).

**When it stops following, it keeps what it applied (decision).** On pause, on failure and on
unfollow or `_stop`, the follower first flushes its tail into segments of its own, then drops the
leader ranges from its manifest. A paused or failed follower is then an ordinary shard: M's
segments plus its own, billed as a branch (§6). It serves exactly what it served before, as a
paused Elasticsearch follower does, sleeps safely, and holds no WAL. Resume rebases on the
leader's newest trusted manifest and drops its own segments to the GC. A crash before the flush
reloads M and the ranges, which its manifest still names, replays them, and flushes then.

### Trusting what the leader wrote (decision)

After a takeover, the leader's new owner keeps the old owner's WAL objects that existed when it
listed them ("frozen at what exists", `wal/replay.rs`). A deposed owner may still land one more
WAL object, a manifest or a cluster state: a manifest write lists, checks the fence, then puts
(`lib.rs` `put_manifest`). Nobody acknowledged that write, and the new owner never keeps it.
The follower must not apply it either.

**The rule: the follower trusts an object of epoch E only if, after reading it, ownership marker E
exists and is the newest.** This covers WAL objects, shard manifests and cluster states alike.
- **Why it holds.** A new owner writes its marker before it lists or reads anything
  (`claim_cluster` puts, then lists; `node.rs`), and the store lists after write consistently.
  So an object read before a newer marker existed is in the new owner's frozen set.
- **The guarantee.** The follower may apply an operation the leader hadn't acknowledged yet, but
  never one outside the leader's history. Elasticsearch's followers make the same promise, up to
  the global checkpoint.
- **An empty marker listing stops the follower.** It means the cluster is being deleted, or a
  name was taken again; its identity check above decides which.
- **Buckets filled by asynchronous replication can't be used.** The rule needs list-after-write
  consistency, as the leader's own fencing does (`claim_cluster`). §3 says so too.
- **One `LIST` per batch** is sound only if it starts after the batch's last `GET` has completed.

**Objects of an older epoch: what the current owner adopted.** Most of what a follower reads is
not of the current tenure:
- on a fleet every load claims a new epoch, and an idle shard keeps the manifest of whichever
  tenure last wrote it, because attaching is lazy;
- branches, restores and kept copies write epoch 0, which no marker names.

"An older object is fine while it's the newest key" would reopen the deposed-owner race above:
a late manifest of the old owner is the newest key too, and nothing in the store tells it from
one the new owner adopted. So the new owner says what it adopted:
- **The adoption record.** A tenure of a followed cluster writes
  `search/c/<leader>/adopted/<epoch>.json`, listing the shard manifest versions and the cluster
  state version it read after its claim (`recover_shards`), each as the full version, token
  included. It writes it before it serves anything.
- **When the cluster had no follower at its load,** the follow's authorization wake (§5) writes
  the record, from what the tenure kept of its read at the claim (`Commit.recovery`), never from a
  new listing: a listing at the wake would name a deposed owner's manifest that landed after the
  load. A leader knows it's followed from the same catalog table the notification registry
  reads.
- **The rule beyond the current tenure.** The follower trusts an object of an epoch below E when,
  after reading it, marker E is still the newest and tenure E's adoption record names the
  object's version. The record is itself an object of epoch E, trusted by the main rule.
- **A cluster without leases** (one node; `check_owner` is a no-op there) has one writer and no
  markers, so everything it wrote is trusted.
- **A kept copy is immutable,** and is trusted through its catalog row (the deleted row names the
  kept name), not through markers.

Writing a manifest per shard at every load would also work. But it opens a WAL range per idle
shard, which `detach_shard` exists to avoid, so the record is one small object per tenure
instead.

**Tenure boundaries come from the leader's manifests, not the marker.**
- The marker is empty, written before anything is read, and deleted by the next claim
  (`lib.rs` `claim_cluster`). It's only the "is E still current" signal.
- When a shard attaches in a new tenure, its commit point records `WalSource { node, cluster,
  from, since_ms, epoch }` before the tenure's first record for the shard (`lib.rs` 1005-1017).
  That's the follower's tenure boundary.
- A tenure with no such manifest for a shard wrote nothing for it.
- **The previous tenure's end** is the frozen range (`to`, `skip`) the new tenure's attach
  manifest records.
- **The gap while that range isn't written yet.** Attaching is lazy (a shard's first write, or
  a commit after replay found records: `persist/mod.rs`). Until then, a follower that read an
  object after the newer marker can't apply it. Two changes close that gap:
  - **A followed leader attaches eagerly.** When a cluster has followers, its new owner writes the
    freeze at once, one manifest per shard that replayed records. So the follower waits for one
    write, not for the leader's next flush.
  - **A drain freezes the range itself** when the newest tenure wrote no manifest for a shard. It
    freezes the previous tenure's range at what exists, as a new owner would. This is safe: a
    tenure that never attached wrote no operation and reused no `seq_no`. Promotion (§4) relies
    on it.

**Filters, the cursor and gaps.** The follower has a tail reader of its own: `Store::replay`
freezes another node's open range, which would turn an upload still in flight into a permanent
`skip`.
- **Filters.** It reads records exactly as replay does: cluster, index uuid, shard, `since_ms`
  and epoch, all from the leader's `WalSource`.
- **The cursor** is a prefix: the highest file number n with everything at or below n applied or
  known skipped. Uploads complete out of order (four at once; the remote mark moves only over a
  completed prefix, `wal/mod.rs`), so file n+1 can show before n.
- **A gap in a live tenure means wait.** A gap is final only through the next tenure's `skip`,
  or, for an earlier run of the same node, through a later manifest whose checkpoint passes it.
- **`seq_no` holes.** After replay, the leader fills `seq_no` holes without a WAL record
  (`persist/mod.rs`, `shard/mod.rs`). The follower fills them at the same tenure boundary, or
  its checkpoint and lag stall until the next rebase.

**Mapping changes (decision, a WAL format change in slice 1a).** The follower reads a WAL object
as soon as it's visible, which can be before the leader's new cluster state is in the store, so
ordering on acknowledgements can't help.
- Each WAL record of an operation carries the mapping version it needs. `WalRecord` gains the
  field.
- The follower holds a record until the leader's trusted state reaches that version.

The other choice, putting the state object before the WAL object, would add a store `PUT` to the
leader's write path for every mapping change.

**Store requests.**
- **The notification.**
  - The leader's owner keeps an in-memory registry of the follower clusters that follow its
    indices, refreshed from the catalog (`search_followers`) every minute.
  - A follow call also registers on the leader's owner directly, when the leader is loaded, so
    the first minute isn't slow.
  - When the owner ships a WAL object holding a followed shard, it sends a fleet message (in
    process or signed, as links send) naming the object key and the leader's state generation.
- **Polling** costs about $13 a month per follower at S3's prices (one `LIST` a second), so
  it's the fallback only: a `LIST` every 30 s catches a lost message.
- **What's left.** The trust rule costs one marker `LIST` per applied batch. The follower reads
  `state/` only when the notification's state generation moved.
- **Under sustained writes,** that's still about one `LIST` a second per follower. The benchmark
  in §8 counts it, and the follower may batch wider (2 s) when the bill says so.
- **An idle leader** costs its followers nothing, and a sleeping one is never woken.

The other choice was Elasticsearch's: ask the leader's primary for operations up to its global
checkpoint. That needs the leader loaded and serving, which costs it a wake and CPU per
follower.

### Retention: what a follower holds, and who pays

The GC deletes a segment, live-docs or WAL object only when no retained manifest, pin or reset
copy under `search/c/` names it. It needs two passes a grace apart, and the grace is the GC
interval (`--search-gc-interval`, an hour by default).

- **Segments.** A follower's manifest naming the leader's segments is a reference exactly as a
  branch's is (`gc/mod.rs`). So:
  - **Leader merges.** The old segments stay alive while the follower's manifest names them; the
    follower rebases, and they become garbage a grace later.
  - **Searches in flight on the follower** hold them as today: point in time and scrolls write
    pins.
- **WAL: in `wal`, rewritten as the leader moves.** The GC reads WAL references from
  `ShardManifest.wal` only. So the follower's ranges are `WalSource`s there, with `cluster` set to
  the leader's name, as a branch's are; that works with today's collector and an older one. The
  follower rewrites its manifest on every rebase and every leader tenure change, because the
  leader's own manifest stops naming a range once it flushes.
- **The WAL is every tenant's.** One stream per node holds every cluster on it. So an open range
  on the leader's node keeps every later file of that node until the range ends. Three rules
  bound it:
  - **A paused or failed follower holds no WAL.** It flushes its tail into its own segments,
    then drops the leader ranges from its manifest (above). On resume it rebases on the leader's
    newest trusted manifest and its ranges, which is always a complete state. So a resume never
    needs a lease, and none can expire under it.
  - **A following follower rewrites its manifest at least every 10 minutes**, and its manifest
    records when its cursor last moved (`held_at`: progress, not a heartbeat; §9).
  - **The GC honours a follower's leader ranges only while `held_at` is under an hour old.**
    The GC carries the expiry out itself, with no wake and no owner. A follower whose owner
    vanished holds at most an hour of a node's WAL, and then rebases when it's loaded again.
- **Who pays.** A follower holds node WAL only up to its lag, and never more than an hour. roll
  carries that, as it carries the leader's own WAL today: WAL isn't billed. Segments are billed
  as §6 says.
- **`index.soft_deletes.retention_lease.period`** is accepted and shown, but it bounds nothing:
  roll's hold is the hour above, whatever the setting says.
- **The leader's `_stats`** shows each follower's lease in Elasticsearch's id format, built from
  the catalog's followers, with `retaining_seq_no` at the follower's cursor.
  **`_ccr/forget_follower`** makes that follower drop its ranges and rebase: harmless, as on
  Elasticsearch, where the lease comes back.

### Fencing on the fleet

The follower is an ordinary cluster:
- **Following runs only on its owner,** under its guard of `search:cluster:<follower>`.
- **Every manifest it writes carries its epoch** and passes `fence_check`. A node whose guard
  ended stops at its next write, as for any cluster.
- **It writes only under its own prefix.** It never takes the leader's lease, never writes a
  marker there, and never needs the leader loaded.
- **Lag** is the max `seq_no` in the leader's trusted WAL objects minus the follower's applied
  `seq_no`, in operations and milliseconds. It feeds `_ccr/stats` (`leader_global_checkpoint`,
  `follower_global_checkpoint`, `time_since_last_read_millis`) and `_status`'s
  `syncing_details`.
- **Expected lag when both clusters are loaded:** under two seconds. That's the WAL's ship
  interval (1 s), the notification, a `GET`, the marker `LIST` and the refresh interval.

**A following cluster stays loaded (decision).** A sleeping follower would lag without bound, and
disaster recovery expects a live copy. So a cluster with an active follower index keeps its lease
and is metered as loaded. Pausing every follower lets it sleep again. A lazy follower, which
sleeps and catches up when woken, is a later slice for read copies.

### Read-only

- **The marker is not a block.** The follower's `follow` record makes the index read-only; it's
  not an `index.blocks.*` setting, which a tenant could clear. Only unfollow, `_stop` or
  promotion removes it.
- **Writes are refused before parsing,** in `write.rs` `check_target`, and metadata writes in
  `api/indices.rs` and `aliases.rs`. The refusals are each dialect's (§1).
- **What each dialect allows:**
  - Elasticsearch: `PUT _settings`, refresh, force merge, close, open and delete.
  - OpenSearch: refresh only.
- **What the follower shows:** Elasticsearch's flavor shows `index.xpack.ccr.following_index`.
  OpenSearch's shows `index.plugins.replication.follower.leader_index` and the block in
  `_cluster/state`.

### Mappings, settings, aliases

The follower copies the leader index's metadata from the leader's trusted cluster state when the
notification's state generation moves, and in any case before applying a record whose mapping
version it doesn't have yet.
- **Elasticsearch's flavor:** the mapping, the aliases, and the parse-time settings.
- **OpenSearch's flavor:** all of the settings, plus aliases and mapping.

### When the leader merges, is deleted or is restored

Each row follows from the invariant:

| Leader event | Follower |
|---|---|
| Merge, force merge, expunge (roll previews' masking too) | Rebases on the new manifest. A follower of a masked leader is masked too, as on Elasticsearch. |
| Takeover (a new tenure) | Finishes the old tenure's range up to its freeze, then follows the new one from its attach manifest. |
| Index closed | Stops at its cursor, and resumes when the index reopens (`read_exceptions` meanwhile, as observed). |
| Index deleted | Keeps its state, readable and read-only. Stats show `fatal_exception` (`index_not_found_exception`) on Elasticsearch's flavor; OpenSearch's goes to `PAUSED` with an `AutoPaused:` reason. Resume answers each dialect's errors. Unfollow or promotion keeps the data. |
| Index created again under the same name | Another uuid: each dialect's uuid-mismatch error on resume. |
| Cluster deleted (kept for `deleted_retention`, 7 days) | Marker listing empty: following stops, and the follower keeps its state. The kept copy (`deleted_<id>_…`) holds the leader's final, flushed state, which promotion uses (§4). |
| Cluster restored, or reset (`POST …/reset`) | Another history id: the follower drops its buffer and rebases on the leader's manifests of the new history. It never serves a mix of two. Elasticsearch has no such case: a restored leader index there is a new uuid. |

## 3. A follower in another region's object store

> **Sketch.** Nothing here is built before slice 7. This section is reviewed again before then,
> on its tenancy points in particular.

On roll cloud each region has its own fleet and bucket. A follower in region B can't name region
A's objects, because region B's GC doesn't see region A's manifests and the other way round. So
it copies segments once and replays the tail from region A. A bucket that region A's bucket
replicates into asynchronously can't serve as the source: the trust rule (§2) needs
list-after-write consistency.

- **Who asks, and for what.**
  - Region B's fleet calls region A's fleet, fleet-to-fleet authenticated (the signed fleet
    message), never with a tenant's key alone.
  - Region A checks the follow's grant (§5) and derives the objects to serve from the leader's
    trusted manifests itself. It never signs a key the caller names.
- **Segments by presigned `GET`.** For segments and live-docs objects, region A answers with
  presigned `GET` URLs, so the bytes go from region A's bucket to region B's node and region A's
  nodes only sign.
- **WAL blocks served, not signed.** A WAL object holds every tenant's records on its node, and
  its directory names every cluster and index on it (`wal/object.rs`). So region A never hands
  out a URL to one. It serves the leader shard's block itself (blocks are small), or signs a URL
  restricted to that block's byte `Range`.
- **Copy once, same key.**
  - A segment or live-docs object is copied to region B's bucket under the same key. Segment ids
    are random 128-bit values, so keys can't collide.
  - Two followers of one leader in region B share one copy.
  - Each copy is pinned in region B as it lands (`Store::write_pin` is a GC root), until the
    shard's manifest names it. A copy that takes longer than region B's grace would otherwise
    lose its first segments.
- **Checksums.** Each copy is compared with the source object's stored checksum (crc32c, which
  every object roll writes would record from slice 7). That covers every object kind, live docs
  included. The codec's whole-file CRC check (`segment_verifier`) stays as a second check on
  segments. A mismatch is a retry, never a manifest entry.
- **Retries.** Copies are idempotent by key, retried with backoff up to `max_retry_delay`, and
  shown in `read_exceptions` and `_status`'s `reason`. A shard stays at its last good state
  until its copy succeeds.
- **Holding the leader's objects in region A.**
  - When it signs, region A writes a hold, before it returns the URLs. The hold is keyed by the
    leader's catalog id and kept outside the cluster's prefix (`search/holds/<leader id>/…`), so
    deleting the leader, the disaster this is for, doesn't remove it.
  - Holds are a new GC root kind, beside manifests, pins and reset copies. They expire after an
    hour unless a signing renews them.
  - A copy that outlives its hold finds the objects gone after two GC passes. It then restarts
    from the leader's current manifest.
- **Durability in region B.** A remote follower writes the operations it replays to its own WAL
  in region B, until the segments holding them are copied: an attached shard whose
  `local_checkpoint` is the copied base, trimmed by `write_manifest` as today. That's a second
  shard mode beside the same-store one, which writes no WAL.
- **Bandwidth.**
  - The initial copy is the leader's stored bytes. After that, new and merged segments are copied.
  - A segment is copied only once it has been in the leader's manifests for `copy_delay`
    (10 min); meanwhile the tail replays from the WAL. Short-lived segments are merged away
    before anyone copies them.
  - A force merge on the leader copies the index again, and `copy_delay` doesn't help there.
- **Customer-owned buckets** (a follower storing into the customer's own account) need a
  per-cluster store, which roll doesn't have (one store per node today). Its credentials would be
  a roll secrets reference, bound with `bind_ref` and read with `resolve_as` (the maker re-checked
  on every use, as snapshot repositories' references are), and never logged or returned.

## 4. Promotion when the leader is lost

- **Elasticsearch:** pause, close, `_ccr/unfollow`, open. **OpenSearch:** `_stop`. Both stop
  where the follower is.
- **roll's unfollow.** Elasticsearch's unfollow comes after a pause, and a paused follower has
  already flushed its tail into its own segments and dropped the leader ranges (§2). So unfollow
  is one step: write a final manifest under the follower's epoch with no `follow` section, and
  the index metadata without the marker. Its manifest names no leader range, so there's nothing
  to replay; the shard attaches to its own WAL lazily, at its first write, as every idle shard
  does.

  OpenSearch's `_stop` comes without a pause, so it first stops at the cursor and flushes, as a
  pause does, then does the same step. The shared segments stay shared, by key.
- **`promote`** (`POST /v1/search/clusters/{id}/followers/{index}/promote`) is a **drain**, then
  the flush, then unfollow.
  - The drain applies the leader's trusted objects up to the end of its WAL. It passes the last
    tenure boundary as §2 defines it, freezing that tenure itself if it never attached.
  - The flush covers the tail up to the cursor. What the follower never trusted stays out: it
    closes its ranges at the cursor, not at whatever files exist.
- **A deleted leader.** When the leader cluster was deleted and its kept copy exists, promotion
  rebases on the kept copy instead. A delete flushes and unloads the cluster before it branches
  the storage aside, so the kept copy holds every acknowledged operation in segments.
- **Promotion is per index.** A cluster of 200 indices is 200 calls with no common point in
  time. A cluster-level promote comes in slice 5. Index templates, pipelines, lifecycle policies,
  users and keys don't follow, as on Elasticsearch.

**What roll can promise.**
- **RPO 0 for acknowledged writes,** in the same store, on a fleet, when all of these hold:
  - the fleet runs `sync_objects`, which it must;
  - the follower's manifest names every range its buffer came from, which it does by
    construction (§2, "Retention");
  - the drain passes the last tenure boundary, freezing it itself when needed (§2);
  - the follower keeps what it applied: pausing, failing and stopping flush the tail into its own
    segments before the ranges are dropped (§2), and a failed follower flushes at once, well
    inside the GC's hold on the files;
  - the follower knows the leader's last tenure. If the leader moved to another node and was then
    deleted before the follower noticed (the fallback `LIST` is 30 s), only the kept copy has the
    last tenure's operations. So RPO 0 also needs `deleted_retention` above zero, the default.
    Without a kept copy the RPO is the follower's lag at the delete: it finds no marker, fails and
    flushes at its cursor. §9 has the drain that would close that.
- **RTO:** the drain (seconds) plus one manifest write per shard. That's under a minute for one
  index on a loaded, caught-up follower.
- **What it protects against:** deleting or losing the leader cluster. A reset is followed (§4),
  so it isn't one of them. It doesn't
  cover a damaged object, because both sides read the same segment objects, or the region. A
  delete is already restorable for 7 days; the follower adds a copy that stays live and
  readable.
- **A single node without `--search-sync-objects`:** acknowledged operations can be on local disk
  only, so the RPO is the WAL's ship interval (1 s).
- **Another region (sketch):**
  - **RPO:** the follower's lag at the moment of loss (seconds when healthy).
  - **RTO:** one manifest write per shard, then repointing clients (DNS).

**Split brain.**
- **One writer per index, always.** The promoted index and the leader are different shards under
  different cluster prefixes, and they share only immutable objects, so there's no shared
  mutable state to fight over.
  - Promotion is a manifest write under the follower's epoch.
  - A follow step still running on an old owner is fenced at its next write.
  - A promoted index never applies a leader operation again.
- **Promotion never follows back.** If the leader comes back (a region returns), it keeps running
  as before. roll doesn't fence it, nor does Elasticsearch, and a region that can't be reached
  can't be fenced. Following again in either direction is an explicit new follow. Which copy
  takes writes is the customer's choice, and the dashboard shows both as writable.

## 5. Security

**Not observed yet.** Both reference runs had security off (`xpack.security.enabled=false`,
`DISABLE_SECURITY_PLUGIN=true`). So nothing below about either dialect's privileges, error texts
or `use_roles` comes from an observation. Slice 1a starts with the secured runs, before it fixes
any error text.

- **Both sides authorize.**
  - **On the follower cluster:** the caller needs each dialect's follower-side privileges.
    Elasticsearch: `manage_follow_index` on the follower name, and `manage_ccr` for auto-follow
    (both in roll's privilege table already). OpenSearch: the replication actions on the
    follower.
  - **On the leader:**
    - Elasticsearch's flavor: the link's `cross_cluster` key's `replication` access names the
      leader indices (roll's keys accept `replication` already), with `read_ccr` on the leader's
      side. `forget_follower` needs `manage_leader_index`.
    - OpenSearch's flavor: the link user's role gets a `replicate` section of names, beside
      `search`.
- **The leader's own security decides, written down as a grant (decision).** The follower reads
  objects with the node's own bucket credentials, so nothing in the store can stop it.
  Invalidating the key on the leader must still cut the follower off, and the leader must not
  be woken on a schedule. So:
  - **Where the decision is made.** At follow and at every resume, the follower's owner asks
    the leader's owner, as a link request does: it wakes the leader and evaluates the key or link
    user in its loaded security state, document and field security included.
  - **The grant row.** A yes becomes a row in the search catalog: `search_follow_grants`, with
    the follower, the leader index's uuid, the key id or link user, and the key's expiry.
  - **When the leader's security changes,** in the same step, the leader's owner re-evaluates
    every grant that names the changed key, user or role, and deletes those that no longer hold.
    The leader is loaded whenever its security changes, so revocation needs no extra wake.
    Changes include:
    - a key invalidated or expiring;
    - a role changed, document or field security included;
    - a user deleted;
    - the link removed.
  - **What the follower checks.** Before applying each batch it reads its grant (a catalog read,
    cached for at most 10 s) and pauses with a `security_exception` reason when it's gone. A
    revoked key stops a follower within 10 s.
  - **The other choice** was to evaluate the leader's stored security state on the follower's
    owner. That would be a second evaluator of the leader's security, which roll doesn't have
    anywhere else.
- **The maker's rights.** `link_holds` re-checks the link's maker (catalog and roll-access) at
  least once a minute. A no pauses the follower, with the reason. When it can't be looked up, the
  follower copies nothing, stays as it is and asks again. A link joins clusters of one owner, or exists because its maker
  administers both. In the same store the link is the only boundary, since the bucket has none,
  which is why the identity checks in §2 matter.
- **No document or field security.** A follow is refused when the link's privileges on the leader
  index carry document or field security, and a grant is deleted when they gain it. The follower
  reads whole objects, so the leader's per-user filters can't apply. Elasticsearch is said to
  refuse those too; the secured run checks it.
- **No hidden, system or dot-prefixed indices,** in a follow or in an auto-follow pattern's
  matches, and no data stream backing indices except through `data_stream_name`. This matches
  the link ceiling.
- **Audit.** Follow, pause, resume, unfollow, stop and promote are audited on the follower
  cluster. Grant decisions and deletions are audited on the leader.

**`/v1/search` routes** (`docs/search/README.md`'s API table; rows in `roll-access` `catalog.rs`;
they run on the follower's owner, under `/v1/search/clusters/{id}/`):

| Route | Catalogue | MCP |
|---|---|---|
| `GET …/{id}/followers` (each follower index: leader, state, lag, last error) | R | `search_list_followers` |
| `POST …/{id}/followers/{index}/pause` | W | `search_pause_follower` |
| `POST …/{id}/followers/{index}/resume` | W | `search_resume_follower` |
| `POST …/{id}/followers/{index}/promote` | D (`Delete`: "make irreversible", as `reset` is) | none: `no-tool.txt`, "a person's call: promotion can't be undone" |

- **Where following itself lives.** Following, auto-follow patterns and unfollow stay on the
  cluster's REST API (`_ccr/…`, `_plugins/_replication/…`), authorized by the cluster's own
  security, as every REST call is.
- **The dashboard's follow form** calls them through `…/{id}/request`, which is `ADMIN`. So the
  form needs admin on the follower cluster.
- **The leader's side** gets `GET …/{id}/followed_by` and a route to drop one when links cross
  owners (slice 6): the leader's owner must see who follows it.
- **Fields and tools.** A body field added to these routes goes in the tool's arguments or
  `no-field.txt`. `pnpm test:mcp-sweep` runs the tools.

## 6. Metering

- **Same store:**
  - **Stored GB-months (decision).** A follower index pays only for the segments it alone keeps
    alive: what its manifests name and the leader's latest manifests don't.
    - That's computed per index. `cluster_usage` computes `own_bytes` against one parent, but a
      follower cluster can follow several leaders and hold ordinary indices of its own.
    - The leader pays for the shared segments, as today.
    - Branches still pay for their shared segments in full. A follower doesn't, because the point
      is a cheap copy, and billing both clusters for one set of bytes would bill the customer
      twice for one object.
  - **A paused follower is billed as a branch:** its stored bytes in full. It holds the leader's
    old segments while costing the leader nothing.
  - **A promoted index is an ordinary index,** billed on its stored bytes in full, as a branch is.
  - **Loaded hours:** as for any loaded cluster, while it follows.
  - **Requests:** the follower's own searches.
  - **WAL held:** not billed, bounded as §2 says.
  - **Store reads:** the follower's object reads are roll's cost, counted per follower
    (`replication_reads`) and folded into the loaded-hour price until they show up in the bill.
- **Another region (sketch):** stored GB-months in full in region B (it's a real copy there), a
  new meter `replicated_bytes` (inter-region transfer, at cost) on the follower's owner, and the
  follower's own WAL as part of its storage. Bytes held for it in region A are billed to nobody
  until slice 7 decides.
- **Price comparison:** the dashboard compares a follower's price with Elastic Cloud's CCR (a
  second deployment) and Amazon OpenSearch Service's (a second domain), as it does for clusters.

## 7. Slices

1. **1a: the store primitive and its invariants,** with `_ccr/follow`, `_ccr/info`,
   `_ccr/pause_follow` and `_ccr/unfollow` on Elasticsearch's flavor, same store, same owner.
   Pause is here because Elasticsearch's unfollow needs it. It brings:
   - the secured reference runs (§5);
   - the history id, the trust rule, the adoption record, and tenure boundaries read from the
     leader's manifests;
   - eager attach on a followed leader;
   - the tail reader, its cursor and gap rules, and the rebase invariant;
   - ranges in `wal` with the GC's one-hour `held_at` bound;
   - the mapping version in WAL records;
   - the grant row and its re-evaluation;
   - the flush on pause, failure and stop, and the drain. RPO 0 therefore arrives here, not
     with `promote`.

   Followers poll here; the notification comes in 1b.
2. **1b:** resume, `_ccr/stats`, the metadata sync, the leader's notification and
   registry, the retention view, and `forget_follower`.
3. **OpenSearch's flavor:** `_start`, `_pause`, `_resume`, `_stop`, `_status`, `_update`,
   `follower_stats` and `leader_stats`.
4. **Auto-follow,** both dialects' rules.
5. **`/v1/search` followers routes,** catalogue rows, MCP tools, the dashboard (follow form, lag,
   promote), `promote` and the cluster-level promote.
6. **Links between owners** through an explicit grant (a link made by someone who administers
   both), with the leader-side routes.
7. **Another region,** after §3's second review.
8. **Lazy followers** for read copies (sleep, catch up on wake).
9. **Customer-owned buckets,** once clusters can have a store of their own.

## 8. Tests

Lean: one per invariant, durability and fleet first, and none that waits on real time in the merge
gate.
- **GC keeps what a follower names** (search-store `tests/`):
  - a leader merge leaves the old segments and WAL alive while a follower's manifest names them;
  - after the follower rebases, two passes delete them.
- **A stale hold is let go** (search-store): a follower's leader WAL range whose `held_at` is over
  an hour old is collected, with its cluster asleep. That's the retention bound.
- **Only the leader's history is applied** (search-store). The test builds the objects and
  markers in the order a race would produce, with no timing:
  - a deposed owner's WAL object and its manifest land after the new marker, and neither is
    applied or rebased on;
  - an idle shard's manifest of an older epoch that the new tenure's adoption record names is
    trusted, and a late one of the same epoch that the record doesn't name is not;
  - on a leader that was serving when the follow arrived, the late manifest lands between the
    load and the wake-time adoption record, and it isn't trusted.
- **No mixed history** (search-store): a leader reset, and a leader deleted and restored under
  the same name with the same index uuids (epochs starting again at 1), each leave the follower
  on exactly one leader history.
- **Leader takeover mid-follow** (search-server `tests/`), built from objects in a fixed order:
  the follower's documents equal the leader's, compared on `_id`, `_seq_no` and `_version`.
- **A paused follower keeps what it served** (search-server `tests/`): pause, unload, load
  again, and the follower answers as before the pause, with no leader range in its manifest.
- **Leader and follower on one node** (search-server `tests/`): manifest writes, freezes and
  attaches on the follower never change the leader range it names (`Wal::is_live` looks only at
  "open, this node, this run", not at the cluster).
- **Follower takeover** (search-control `tests/cluster.rs`, several nodes in one process): the
  new owner continues from the manifest, with no duplicates and no gap, and the old owner's next
  write is fenced.
- **Promotion** (search-control `tests/cluster.rs`): the leader moves to another node and is lost
  before its new tenure commits. Promote the follower, and every acknowledged document is there.
  That's the case where RPO 0 can fail; a plain delete mid-write passes for free.
- **Read-only and the surface** (search-es `tests/`, fixtures checked against both references):
  each dialect's refusals and errors, and unfollow and `_stop` making the index writable.
- **Tenancy** (search-control `control.rs`, with a clock the test owns):
  - a follow through a link that doesn't hold is refused;
  - invalidating the key on the leader pauses the follower;
  - a leader role that gains document security deletes the grant.
- **Performance** (benchmarks, not CI): lag under a sustained `_bulk` load on a benchmark lane,
  and the store requests per follower per hour (marker `LIST`s included), both recorded in
  docs/benchmarks/search.md before slice 1b lands.
- **Another region** tests come with slice 7: a corrupted copy fails its checksum and is retried,
  and an expired hold restarts the copy.

## 9. Open points for slice 1a's PR

None of these blocks the design; each is settled, with a test where it says so, in slice 1a.
- **`held_at` on progress, on every generation.**
  - **Progress, not a heartbeat.** `held_at` must be the time the cursor or M last moved, not a
    heartbeat: a wedged follower rewriting its manifest would otherwise hold its range for good.
  - **Every generation.** The GC tests it on every retained generation, not only the newest,
    since an older generation's open range counts while its successor is in the history window.
    One heartbeat object per follower cluster may be better than a manifest every 10 minutes.
  - **Clocks.** Reuse `written_ms` if it fits, and state the clock skew allowed.
  - **The follower expires its own hold** by its own clock, and treats a missing file inside its
    range as "rebase", not "wait".
- **Grants fail closed.**
  - Delete a grant before the security change that ends it is acknowledged.
  - Re-evaluate every grant of a cluster at each of its loads; a load reads the security state
    anyway.
  - The follower pauses on a grant that is gone or expired, and gates rebases and bootstraps on
    it, not only batches.
  - Enumerate the write paths that change security without the security API (a snapshot restore,
    a branch reset, a flavor switch, revocations queued for a deleted cluster) and test the list.
  - Whoever removes a link deletes its grants.
- **The smaller RPO 0 conditions.**
  - A kept copy made after its owner was lost is a manifest plus frozen WAL ranges, not only
    segments, so promotion replays them.
  - Records held for a mapping version the lost leader's state never reaches are applied at the
    drain against the stored state, as the leader's own replay does.
- **Order of a new range.** The follower rewrites its manifest to name a range before it applies
  that range's first record, so "names every range its buffer came from" holds by construction.
- **WAL format.** The reader of the new mapping-version field ships before the writer, so an older
  node taking over in a rolling restart can replay newer records.
- **The history id's details.**
  - **Rolls.** A restore and a reset roll it explicitly: both go through branch copies, which would
    otherwise copy it.
  - **A half-applied reset** (shards written, state not yet) changes an index's history only once
    the leader's trusted state carries the new id.
  - **The same epoch again** after a delete and restore under the same name: say why it's
    harmless (the restore continues the old history from its final state), or compare the shard's
    newest manifest key with the marker too.
  - **Absent ids.** A cluster that exists today has no id, and an absent id compares as its own
    history, rolled at its first followed load.
- **A branch of a follower cluster** copies the `follow` record. It doesn't follow, and its
  indices open as paused followers, since previews branch clusters. A branch to a past moment
  goes only to a leader manifest the follower was based on, or refuses the moment: the GC may
  have let go of the leader WAL its older generations name.
- **A following shard never takes the ordinary commit path.** Elasticsearch lets a following
  index close and keeps it `active` in info and stats, and roll's close, unload, `_flush` and the
  heap trigger all run the full commit, which attaches the shard to the node's WAL and writes its
  own segments. A close is a stop (flush the tail, drop the ranges, rebase at reopen); an unload
  writes the cursor and nothing else. Unfollow then needs no attach step: attaching stays lazy.
- **The pause point is durable before the flush.** Write the cursor and close the ranges at it
  in one manifest, then flush, then drop them, so a crash mid-pause reloads to an exact point (a
  follower paused for a revoked grant must not replay what arrived after).
- **An unfinished stop-flush keeps its cluster loaded** (or reloads it), so a tail never lives
  only in the leader's WAL.
- **The follow record and the shards' manifests aren't one write.** The record's state is written
  first, as the intent, and a load completes it: a shard that still names ranges under a paused
  or failed record is flushed.
- **The adoption record's edges.** The wake that writes it also freezes shards that replayed
  records, so a later follower isn't left behind an idle leader. A newest marker with no record
  (a tenure that missed the follower, or one that claims and never serves) ends with the
  follower asking the leader's owner for it. Records are deleted with older markers, written
  once per tenure, and carry the history id, since their key has no token.
- **A deleted leader drains before the follower flushes.** A follower that finds its leader
  cluster or index deleted freezes its current range at what exists, then flushes; no later
  owner can contradict the freeze. That gives RPO 0 without a kept copy, and for a deleted
  leader index, whose tombstone is a manifest of the current epoch.
- **Promotion onto a kept copy checks it isn't moving backwards**, since a delete of a cluster
  that wasn't loaded takes the lease without a claim.

## 10. Slice 1a as built

`PUT /<index>/_ccr/follow`, `POST /<index>/_ccr/pause_follow`, `GET /<index>/_ccr/info` and
`POST /<index>/_ccr/unfollow` on Elasticsearch's flavor, between linked clusters in one object
store.

**Where it lives.**
- `search-store` `follow.rs`: the trust rule (`look_at_leader`, `confirm_leader`), the adoption
  record (`write_adoption`), the tail reader (`read_follow_tail`), closing ranges at the cursor
  and draining a lost leader's (`close_at_cursor`, `drain_ranges`). `manifest.rs`: the `follow`
  section and the history id. `gc/`: the hold on a follower's ranges.
- `search-server` `persist/follow.rs`: what brings a follower index's shards to what its record
  says (rebase, tail, stop and flush, drain, checkpoints), from requests, loads and the follow
  task.
- `search-es` `xpack/ccr.rs`: the REST API, the follow record, the read-only refusals, the
  leader's authorization and its grants.
- `search-control` `follows.rs`: the grants table (`search_follow_grants`) and the follower's
  check.

**How a follow runs.** The follow call asks the leader's owner over the link (roll's own call:
`GET _cluster/state` with `x-roll-ccr-authorize`, honoured only on a link's request). The leader
checks that the key's `replication` access and the follower cluster's user (its
`remote_indices`, sent with the request) both carry replication of the index, gives itself a
history id if it has none, writes its tenure's adoption record, freezes the ranges its shards
replayed, and records the grant while no change of its own state can run. The follower then
creates its index from the leader's trusted state and reads its leader: every look is check
the grant, look, read, list the states again, confirm, apply.

**Differences from the text above, decided while building.**
- **A rebase keeps what the follower served.** The follower's commit point on the new base
  carries its cursor onto the new base's ranges (the same node and tenure; a frozen copy of the
  range it was reading qualifies). The index is built again on the new base's segments beside
  the one that serves, brought to that cursor from the ranges, and only then put in its place:
  searches never go back, and a stop at any moment closes at what was served. A catch-up that
  fails leaves the engine that serves in place, and the next look tries again on the commit
  points already written. The buffer itself isn't kept (section 2, "The invariant"): the
  operations between the new base and the cursor are read again from the store.
- **What holds a follower shows in `_ccr/info`.** A follower index that read an operation it
  can't apply (while it follows, at a rebase's catch-up, or on the way to a stop point) shows
  `paused` with the reason as `fatal_exception`, until it applies it. Elasticsearch shows
  `fatal_exception` in `_ccr/stats` (slice 1b); a read that fails and is tried again isn't
  shown (that is stats' `read_exceptions`), only logged.
- **The way out of a held follower.** `pause_follow` pauses it (200), though a stop it was on
  stays where it is. Close it, then `unfollow`: on a follower whose stop is held, unfollow
  answers 409 `illegal_state_exception` with the reason `_ccr/info` shows, and
  `unfollow?drop_held_operations=true` drops every operation of its leader's it can't apply,
  finishes the stop and answers `dropped_operations` (the count) and `dropped` (shard, `seq_no`,
  id and reason of the first 100; past that only the count) beside `acknowledged`. What came
  after a dropped operation is applied, so a document whose last operation was dropped keeps
  its previous version, or isn't there at all if it was new. The node logs one line per shard
  with the count. What a drop that fails partway dropped is answered by the unfollow that
  finishes. `drop_held_operations` takes `true` or `false` (anything else is a 400) and holds
  for that request only. Nothing a follower holds is ever dropped any other way, and no other
  request answers for it with a 500.
- **A rebase that can't finish puts the serving engine back** only while its index exists: if
  the follower index was deleted meanwhile, its old states write nothing any more.
- **Still open (round 2's store N4 and N6).** During a rebase's catch-up a `_flush` that already
  held one of the replaced states can write the old base as the newest commit point (harmless: a
  load rebases again and carries the cursor). A commit on one leader shard rebuilds the whole
  follower index and re-reads every shard's tail. A leader whose state changes during every
  look (N5) makes the follower start over each time; it is logged after every 32 such looks.
- **Followers poll.** A follower index looks at its leader every second
  (`--search-follow-poll-ms`) while its looks find something, and half as often after each look
  that finds nothing or fails, down to every 30 s (`--search-follow-idle-poll`). So an idle
  follower's first new operation is up to 30 s late, and the ones after it a second. A look is
  four listings (the markers twice, the states twice), one listing of the index's commit
  points, one of the leader node's WAL, and a read of the adoption record: about 6 requests
  per look, 720 an hour for an idle follower index. A cluster may have 64 follower indices
  (`--search-follow-max-indices`), four of them looked at at once. The notification of slice
  1b replaces polling.
- **An operation the follower can't apply is held, never skipped.** It and everything after it
  wait for a newer mapping, or come with the leader's segments at its next commit point.
- **A stopping follower's ranges don't lapse.** The one-hour hold applies to a commit point
  that still follows (open ranges). A follower that stopped names its ranges closed at its
  cursor, a fixed set of files, and what it applied lives only there until its flush: the
  collector keeps them until the cluster is loaded again.
- **A branch of a follower** takes the leader commit point the follower was based on and none
  of the leader's WAL, at any moment: a branch may wait for days to be loaded, and its tail
  couldn't count on the collector.
- **A closed range with a gap** waits only when it can't know better: a range its writer closed
  after shipping everything is marked so (`WalSource.shipped`), and a file missing from it is
  final.
- **A deleted leader cluster doesn't drain.** The drain needs the look that finds the leader
  gone to say which tenure was its last, and a deleted cluster's markers are gone with it. The
  follower then keeps what it applied and trusted; the RPO is its lag at the delete (a poll
  when it was reading, up to the idle poll when it wasn't), and the kept copy is promotion's
  (slice 5). A deleted leader *index* drains: its cluster's markers are there. If the leader
  also changed owner since the follower's last look, the follower closes at its cursor (the
  range it was reading isn't the last tenure's).
- **The follower cluster's user needs `cross_cluster_replication` on the leader index** in its
  `remote_indices`, as Elastic's API key model documents it; the leader checks it with the
  key's access and answers 403 for a name they don't carry, whether or not an index has it.
  What Elasticsearch answers there wasn't observed (the secured runs).
- **Remote privileges under document or field level security authorize no follow**
  (`Effective::allows_whole_index`). A follower is every document and every field of its
  leader, readable under the follower cluster's own privileges, so a `remote_indices` entry
  with a `query` or a `field_security` that hides a field would be bypassed by a copy. The
  follow is refused with the same 403, unless another entry of the same user grants
  replication of the index without them (as a read's limits are lifted). `field_security`
  that grants `*` with no `except` hides nothing and doesn't count.
- **The user's privilege is checked when the follow is made, not afterwards.** What keeps a
  follower reading is the grant, which is the link key's: it ends with the key, the key's
  `replication` access to the index, the link, or the leader index. Taking
  `cross_cluster_replication` away from the user who made a follower index doesn't stop that
  index. Who reads the follower index is the follower cluster's own privileges; to stop the
  copy, pause or unfollow it, or revoke the key. (Elasticsearch runs a follow with its
  maker's stored credentials; roll keeps no credentials of a person for background work.)
- **A grant written by an owner that was deposed meanwhile is given back.** The leader's owner
  records the grant, then asks object storage whether it still owns the cluster
  (`FollowStorage::still_owner`). A new owner claims the cluster before it reads the grants,
  so either the writer is still the owner and its successor reads the grant, or it isn't and
  it deletes the grant and fails the follow.

**Section 9's points.**

| Point | Slice 1a |
|---|---|
| `held_at` on progress, on every generation | Settled. `held_at` moves when the cursor or the base does (never on a rewrite alone), the collector tests it on every retained generation, and the marks snapshot carries it (format 2). It's a field of its own: `written_ms` moves on every rewrite. The follower never counts on its hold: every look checks the leader's newest commit point before it reads a file, so a missing file is a rebase when the leader moved, and can't be missing when it didn't. Clock skew only moves the release. Test: `garbage_collection_keeps_what_a_follower_names_and_lets_go_of_a_stale_hold`. A rebase that wrote its commit point and couldn't open it opens the same one again and writes nothing, so a stuck follower's hold lapses too; a stop that nobody finished for over an hour is counted by the collector (`follow_stops_pending`). Tests also: `a_rebase_that_cant_open_writes_its_commit_point_once`, the collector's window case. |
| Grants fail closed | Settled. A leader's state change deletes the grants it ends before it is saved (`drop_dead_grants` in `Cluster::update`: every change, whatever made it, so there's no list of paths to forget one from), every load evaluates them again (`reevaluate_grants`), the follower checks its grant first in every look (bootstraps and rebases included) and pauses when it is gone or expired, and removing a link deletes its grants. Test: `following_is_decided_on_the_leader_and_ends_with_its_grant` (a key that stops naming the index, a key invalidated, a link whose maker lost the leader, a link removed). Not tested path by path: a snapshot restore, a branch reset, a flavor switch and queued revocations, which all end in a state save or a load. |
| A kept copy made after its owner was lost | Deferred with `promote` (slice 5). |
| Records held for a mapping version at the drain | Settled: the look that decides the drain copies the index's last mapping from the newest state of the leader's last tenure that still has it, searching every state retained. An operation the engine still refuses (no retained state has its mapping: a leader without a point-in-time window that wrote states of its own after the delete) holds the stop: the commit point stays `Stopping`, so the leader's ranges are kept, and `_ccr/info` shows the follower `paused` with the reason. A load of a stopping commit point replays it the same way. Nothing is applied with a mapping that lacks its fields and nothing is dropped; unfollowing with `drop_held_operations=true` or deleting the follower index ends it. The search stops at the newest state whose mapping the follower copied: an older one holds nothing newer than that mapping. While it follows, such an operation is held the same way. Tests: `a_drain_finds_the_last_mapping_in_any_retained_state`, `a_drain_holds_what_no_retained_mapping_can_take`, `an_operation_ahead_of_its_mapping_is_held_until_the_mapping_arrives`. |
| Order of a new range | Settled: a rebase writes the follower's commit point, naming the range, before it opens the index on it. |
| WAL format | Settled as "reader first": every node reads the mapping version, the follower holds a record on it, and the writer exists behind `WalConfig.mapping_versions`, off. Until the writer is on (slice 1b, a release later), the follower holds a record whose fields its mapping lacks until the leader's trusted state brings them. |
| History id: rolls | Settled: a restore branches with a new id (`branch_with`), a reset carries its own in its intent. Test: `a_reset_and_a_restore_are_another_history`. |
| History id: a half-applied reset | Settled: the follower skips a commit point whose history id isn't its trusted state's. |
| History id: the same epoch again | Harmless, for the reason given: a restore continues the old history from its final state, so a record of the new incarnation read in the one look that straddles the restore is an operation of the history the follower then rebases on. |
| History id: absent ids | Settled: a cluster without one gets it when it is first followed (and the state written then carries it). |
| A branch of a follower cluster | Settled, as above; its records open paused (`pause_inherited`). |
| A following shard never takes the ordinary commit path | Settled: a `_flush`, an unload and a snapshot write the cursor and nothing else; a close is a stop and a reopen a rebase. Test: `a_follower_serves_its_leaders_documents_and_keeps_them_when_paused`. |
| The pause point is durable before the flush | Settled: the ranges closed at what the shard served are one commit point, written before anything else; every operation up to it is applied before the flush, and a read that fails leaves the stop pending. Tests: `a_stop_whose_read_failed_once_still_reaches_its_stop_point`, `a_stop_right_after_a_rebase_keeps_what_the_follower_served`, `a_load_finishes_a_stop_at_exactly_its_stop_point`. |
| An unfinished stop-flush keeps its cluster loaded | Settled for a running node (it counts as busy, and a load finishes it). After its owner is lost nothing loads the cluster on its own: its closed ranges are kept until something does. roll waking it is slice 1b's, with the leader's registry. |
| The follow record and the shards' commit points | Settled: the record first, and every load and every look settles the shards to it. |
| The adoption record's edges | Settled: the wake that writes it freezes shards that replayed records; a follower that finds a marker without a record asks the leader's owner; records go with older markers, are written once, and carry the history id (one of another history is replaced). Test: `only_the_leaders_history_is_applied`. |
| A deleted leader drains before the follower flushes | Settled for a deleted leader index, by the look that finds it gone: only the range of the tenure that look confirms as the leader's newest is finished. A deleted cluster doesn't drain (above). Tests: `a_follower_of_a_deleted_leader_index_keeps_every_acknowledged_document`, `a_drain_never_applies_a_deposed_owners_late_operation`. |
| Promotion onto a kept copy | Deferred with `promote` (slice 5). |

**Not in slice 1a.**
- **The secured reference runs** (section 5): not made. The texts of the leader's refusals (a
  key or a user that doesn't carry replication of the index, a caller that isn't a
  cross-cluster key) are roll's own until they are.
- **One look per leader per round.** Each follower index looks at its leader by itself: the
  markers, the adoption record and the states are read once per index, not once per leader.
- **A grant outlives a deleted follower index** until its key or its link goes (a follow that
  fails and an unfollow give theirs back).
- **Metering** (section 6): a following follower is still billed as a branch, on everything its
  commit points name.
- **Audit** of follow, pause and unfollow beyond what the request log has.
- **The fleet tests in `search-control` `tests/cluster.rs`**: the takeovers are tested on two
  nodes in one process in `search-server` `tests/follow.rs`.

## 11. Slice 1b as built

`POST /<index>/_ccr/resume_follow`, `GET /<index>/_ccr/stats` and `GET /_ccr/stats`, the
leader's metadata reaching its followers, and the leader's owner telling followers when it
ships what they read. Elasticsearch's flavor, same object store, as slice 1a.

**Resume** (`ccr.rs` `resume_follow`). The body takes only the ten tuning fields; without one
they go back to their defaults, which `_ccr/info` shows. Answers, as observed (§1):
- an unknown field: 400 `x_content_parse_exception`, before the index is looked at;
- a missing index: 404 `index_not_found_exception`; a plain one: 400 `follow index [x] does not
  have ccr metadata`;
- a follower that follows: 400 `resource_already_exists_exception` `task with id {<uuid>-0}
  already exist`, one suppressed per other shard;
- its leader index deleted: 404; created again under its name: 400 `follow index [f] should
  reference [<new uuid>] as leader index but instead reference [<old uuid>] as leader index`;
- the leader changed a setting both must share while the follower was paused (a replicated
  `index.mapping.*` setting, `max_ngram_diff`, `max_shingle_diff`, the analysis, the shard
  count): 400 `illegal_argument_exception` `the leader index settings [{…}] and follower index
  settings [{…}] must be identical`, each side's shared settings in key order, and the follower
  stays paused. A paused follower copies nothing, so this is the way out: unfollow and follow
  again. Captured from 9.5.5 in `search-server/tests/fixtures/ccr-resume-settings-9.5.5.json`,
  which a test replays.

Resume asks the leader's owner as a follow does (§5, the same authorize request): the link's key
and the caller's `remote_indices` must still carry replication of the leader index, and the
leader's yes records the grant again. So a user who may manage follower indices but can't
follow the leader can't undo a pause (the leader's 403), and a follower paused because its
grant went resumes once access is back. The answer must name the leader cluster and index uuid
the record names, else it is the uuid-mismatch 400 (and the grant just made is given back).
Then resume sets the record to following, starts the stats again, and waits for the first look,
which rebases the follower on the leader's newest trusted commit points and carries its cursor
(§10, "A rebase keeps what the follower served"), as a reopened follower does. A first look that
fails doesn't fail the resume: it shows in the stats, and the follow task tries again; one that
stops the follower again at once (its grant went between the leader's yes and the look) answers
that (403 for a grant, else 409). A failed
follower (its leader index was deleted) answers the leader's 404: an index uuid never comes
back.

**Stats** (`ccr.rs` `follow_stats`, `stats`; the counters are `persist/follow.rs`'s `Tally`).
Elasticsearch's shape, per shard:
- `leader_global_checkpoint` and `leader_max_seq_no`: the highest `seq_no` the follower knows
  its leader has (the leader commit point's checkpoint, or the last operation read past it, from
  looks that stood). roll reads objects, so there is no read response carrying the leader's own
  checkpoint; a leader write not shipped yet isn't counted. A rebase starts it again from the
  new base's, so a reset or restored leader's lower `seq_no`s don't leave a lag behind.
- `follower_global_checkpoint` and `follower_max_seq_no`: what the shard applied; while the
  index is closed, what it had when last seen. `last_requested_seq_no` is the follower's max.
- reads: `successful_read_requests` (tail reads), `failed_read_requests`, `operations_read`,
  `bytes_read` (WAL payload bytes), `total_read_time_millis` (also given as
  `total_read_remote_exec_time_millis`); writes: `successful_write_requests` (batches applied),
  `operations_written`, `total_write_time_millis`; `failed_write_requests` is 0 (an operation
  that can't be applied holds, it doesn't fail).
- `read_exceptions`: the read that last failed and is tried again (`from_seq_no`, `retries`,
  `exception`), cleared by the next read that succeeds. Its reason is a summary
  (`illegal_state_exception`, the shard and leader index): the store's own words name object
  keys and nodes that hold every tenant's records, so they go to the node's log only.
- `fatal_exception`: what holds the follower (an operation it can't apply, as `_ccr/info` shows
  it), or for a failed follower the reason it stopped (`index_not_found_exception` when its
  leader index was deleted).
- `outstanding_read_requests` is 1 and the write buffer fields 0: roll has no read pipeline.
- `time_since_last_read_millis` counts from the last tail read, or from when this instance began
  following.

The counters are in memory and start again at a load (a takeover, an unload), a follow and a
resume, as an Elasticsearch shard follow task's do when it starts. A paused follower has no stats, as observed: `GET
<index>/_ccr/stats` answers 404 `No shard follow tasks for follower indices [x]` for it, a plain
index, a missing one and a pattern. A closed follower that wasn't paused keeps its task and its
stats. `GET /_ccr/stats` adds `auto_follow_stats`, all zero until auto-follow (slice 4).

**Metadata sync** (`ccr.rs` `sync_metadata`, from every look that reads a newer leader state, and
the drain's). As on Elasticsearch 9.5.5 (§1; the settings from a capture,
`search-server/tests/fixtures/ccr-settings-9.5.5.json`, which a test replays against roll):
- the mapping, whole;
- the aliases, each with `is_write_index: false`, filters and routing kept. An alias whose name
  is an index or a data stream of the follower cluster, or that the follower cluster's own
  indices use with another `is_hidden`, is left out (Elasticsearch would fail the follow
  task's metadata update);
- every `index.mapping.*` setting (the limits, `ignore_malformed`, `coerce`, `ignore_above`, the
  `ignore_dynamic_beyond_limit`s), `index.max_ngram_diff` and `index.max_shingle_diff`: what a
  document's parsing and mapping read. A follower can't set its own value of any of them, so
  they are set to the leader's or removed with it. `max_result_window`, `refresh_interval` and
  the rest stay the follower's.

After a leader reset or restore (another history), the record's copied versions start again
from 0, so the next look copies the mapping, settings and aliases of the new history whole,
whatever its version numbers.

The follower's own `mapping_version`, `settings_version` and `aliases_version` move only when
what it copied changed, and `_ccr/stats` shows them. The record keeps the leader's versions it
copied from. Elasticsearch takes them with the next operations each shard reads; roll takes
them at the look that sees the leader's newer state, which is no later. OpenSearch's flavor,
which copies every setting, comes with its own routes (slice 3).

**Notification** (`persist/follow.rs` `notify_followers`, `follow_notified`;
`search-control` `follows.rs` `notify_follower`, `cluster.rs` `FOLLOW_NOTIFY`).
- **The registry is the grants.** A leader's owner knows which of its indices have followers,
  and which follower clusters, from the grants it holds (read at every load, kept current by
  every grant and revocation). Nothing else is registered.
- **When.** An operation of a followed index notes its LSN where it gets it, whoever writes (a
  request, a task that goes on after its answer, the node itself), and starts a task of the
  cluster's. That waits until those writes are in object storage, at the WAL's own pace
  (`Wal::shipped`: no upload is added for it), then tells each follower cluster once per batch
  and index.
- **How.** The catalog says where the follower cluster lives: on this node, in process
  (`Node::follow_notified`); on another, a signed internal call to its owner
  (`/internal/search/ccr-notify`), whose node does the same. A node that doesn't own the
  follower cluster drops the message.
- **What the follower does.** Its follower indices of that leader index are due at once, or a
  poll (at most a second) after their last look if that is later: however fast the leader
  writes, an index looks at most once a poll, as without notifications. A look that moved something no longer looks
  again a poll later while notifications arrive (it backs off as an idle look does, and the
  next notification wakes it), unless it stopped with more to read (every pass of a settle
  moved something): then it looks again a poll later. The 1 s to 30 s backoff stays as the
  fallback for a lost message (a node restarting, a call that failed).
- **How often the leader tells.** At most one round of messages per WAL ship interval (1 s):
  where acknowledgements wait for object storage, the writes are shipped before the leader
  asks, and back-to-back writes would otherwise mean a message per write.
- **Cost** (`probe_follow_looks`, `--ignored`; scaled ten times: a 100 ms poll and a 3 s idle
  poll for 1 s and 30 s, each 30 s window for five minutes of rolld's time), looks per five
  minutes of one follower index:

  | Leader | Polling (1a) | Notified (1b) |
  |---|---|---|
  | idle | 10 | 10 |
  | a write every 10 s | 125 | 61 |
  | writes back to back | 319 | 85 |

  An idle follower costs what it did (until the change number, below): about 120 looks an hour, some 720 requests (§10), all of
  them the fallback, which stays at 30 s so a lost message costs at most that. A leader that
  writes now and then halves its follower's looks: each write is one look when it lands, and
  the rest are the fallback. Under back-to-back writes a notified follower looks at most once
  a poll (85 looks against polling's 319: the leader tells once a ship interval, and a look
  made due by a message waits out the poll since the last). A longer fallback while notifications arrive would take the idle
  cost down with it; that is a setting (`--search-follow-idle-poll`), and the fallback's length
  is the delay a lost message costs.

**The change number** (`search-control` `follows.rs`; `persist/follow.rs` `settled`). An idle follower
doesn't list its leader's storage at every look:

- **Who raises it.** `search_follow_grants` has `change` per follower index. The leader's owner raises
  it after it stored a state, a commit point (a tombstone too) or an adoption record
  (`Store::on_change`), and after log with the index's operations is in object storage. At most one
  statement every 30 s for everything on the node, the first after a quiet time at once; what the
  catalog didn't take stays noted and is tried again. A leader nobody follows, or that writes nothing,
  costs nothing. Object storage first, then the number: a change is seen late, never missed.
- **Who may be believed.** `raised_by` is the number of the lease under which it's raised, and only goes
  up. A follower goes by the number only while the leader has no lease, or one that runs and has that
  number. So under an owner that doesn't raise it (an older release beside this one) every look is a
  full one. One gap: an older server that takes an unloaded cluster, writes and gives it up again between
  two looks is seen by the next full look.
- **When a follower looks.** It asks as before every look (`follow_check`, which reads the grant), and
  then needs no look if nobody told it of something new and the number, the grant and the lease are those
  from before its last look that left nothing open. The mark from before, so a change during a look
  has another one.
- **It looks anyway** every 10 minutes (each index at its own moment of them), and sooner where the
  leader's node logs much: before 600 more files have come, going by what came between its last two
  looks. A look reads through everybody's files before it comes to its leader's, so more of them would
  make the first operation after a quiet time late.

**Section 7's other 1b points, deferred.**
- **`forget_follower` and the retention view** (the leader's `_stats` showing each follower's
  lease). roll keeps no retention lease: a follower's hold on its leader's WAL is its own commit
  point, bounded by the collector's hour (§2, "Retention"). The leader would have to read every
  follower cluster's commit points to show `retaining_seq_no`, and `forget_follower` would have
  to reach into another cluster's commit points to drop a hold that lapses by itself. Both wait
  for the `/v1/search` followers routes (slice 5), which read followers from the catalog.
- **The WAL writer of the mapping version** (`WalConfig.mapping_versions`) stays off: it ships
  a release after its reader (§10).
