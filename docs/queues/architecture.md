# roll queues — architecture

roll queues is a RabbitMQ-compatible message broker written in Rust. It is to RabbitMQ what
Redpanda is to Kafka: the same protocols and semantics, so applications switch by changing the
connection URL, on an architecture built for serverless operation on AWS at the lowest cost.

## Shape

```
              clients (AMQP 0-9-1 / 1.0, MQTT, STOMP, Streams, HTTP)
                                   │  TLS ends on whichever node the NLB picked (the edge)
      ┌────────────────────────────┼────────────────────────────┐
      │ rolld                       │ rolld                     │ rolld         every node of the
      │  protocol front ends        │                           │               roll cloud fleet
      │  mq-core: exchanges, routing, queue partitions (actors) │
      │  routers ──── internal RPC (signed, on 7070) ────► each queue's owner
      └──────────────┬──────────────┴──────────────┬────────────┘
                     │ group-committed appends      │ metadata, change feed
          ┌──────────┴──────────┐         ┌─────────┴──────────┐   DynamoDB: who's alive,
          │ S3 Standard          │         │ the system database │   who owns which queue
          │ (3 AZs, the source   │         │ (or SQLite alone)   │   (roll-cluster leases)
          │  of truth)           │         └────────────────────┘
          └─────────────────────┘
```

- **Nodes hold no state of their own.** A node holds connections, routing tables (cached from
  the metadata store) and the in-memory state of the queue partitions it currently owns. Every
  state change of a durable queue is a record in that partition's log, so any node can rebuild
  a partition by replaying it.
- **Durability is the log's job.** On roll cloud a partition's log is objects in S3 Standard,
  written with put-if-absent and group-committed per node (`mq-storage`, [storage.md](storage.md)):
  a publisher confirm is sent only once the batch holding the message is in S3, which keeps it
  across three availability zones. A node alone keeps logs on local disk.
- **Metadata** (vhosts, users, permissions, exchanges, queues, bindings, policies,
  parameters) lives in a versioned KV table: SQLite on a single node, the system database
  (schema `mq`) on a fleet. The version counter is the change feed every node follows.
- **Partitions and ownership.** A queue is one or more partitions (`x-partitions`, default 1
  for exact RabbitMQ ordering). Each partition is owned by one node, the holder of its
  roll-cluster lease. Losing a node means its leases lapse (about 10 s) and other nodes take
  the partitions over by fencing and replaying the log: no confirmed message is lost, because
  it's in S3.
- **Connections don't move when partitions do.** A client connection stays on the node it
  reached; operations on partitions owned elsewhere are forwarded over the internal RPC.
  Rebalancing moves partition ownership, not client connections, so there is no reconnect storm.
  Stopping a node hands its queues off first, then closes its connections gradually.
- **Scale to zero.** Idle vhosts are unloaded after `--queues-idle-suspend` seconds without
  clients (300 by default): their state stays in the log, and the next connection wakes them,
  like roll postgres wakes computes. See [Idle cost](#idle-cost).

## Crates

| crate         | role                                                                        |
| ------------- | --------------------------------------------------------------------------- |
| `mq-core`     | engine: values, messages, exchanges, queues (classic/quorum/stream actors), routing, dead-lettering, delayed messages, policies, auth, metadata store, log trait |
| `mq-amqp`     | AMQP 0-9-1 server (RabbitMQ wire compatible)                                 |
| `mq-amqp10`   | AMQP 1.0 server (RabbitMQ 4 address format), handed off from the AMQP port   |
| `mq-mqtt`     | MQTT 3.1.1 and 5                                                             |
| `mq-stomp`    | STOMP 1.0–1.2                                                                |
| `mq-stream`   | RabbitMQ Stream protocol (offsets, replay, super streams, dedup)             |
| `mq-mgmt`     | RabbitMQ management HTTP API, definitions, Prometheus metrics                |
| `mq-http`     | HTTP messaging API: publish, long-poll/SSE/WebSocket consume, webhooks, receipts, tokens |
| `mq-shovel`   | shovels, federation and live migration from RabbitMQ                         |
| `mq-storage`  | log stores: objects in S3 (Standard or Express) with group commit and fencing, self-hosted keepers (quorum, S3 tiering) |
| `mq-cluster`  | many nodes: queue ownership on roll-cluster leases, routers, internal RPC, metadata on Postgres |
| `mq-control`  | roll API for the dashboard and CLI, metering and cost, scale-to-zero          |
| `rolld`       | runs everything on each node                                                  |

## Many nodes (`mq-cluster`)

On roll cloud every node runs queues (docs/cloud/README.md); membership, placement, handoff and
takeover are roll-cluster's (docs/code/cluster.md), with DynamoDB holding who's alive and who
owns what. A node alone uses roll-cluster's memory backend and none of this applies: it owns
every queue and its logs are local.

- **Ownership.** Each durable queue partition has a lease, `mq:<vhost>/<queue>` (`#<n>` after the
  first partition; `%`, `/` and `#` in names escaped, so the default vhost is `%2F`). Its holder
  runs the partition's actor and opens the log with the lease's epoch, which fences every
  earlier owner out of the log store: their next append fails instead of being confirmed, and
  an older epoch can't open the log again. Exclusive and transient queues live with their
  connection's node, as on RabbitMQ. Placement is roll-cluster's rendezvous hashing over the live
  nodes; zones don't steer it.
- **Correctness never depends on the lease.** A node that lost its lease without noticing (cut
  off, frozen) keeps nothing: the next owner's open fences the log, so the old one's appends are
  refused and its publishers get nacks (`a_deposed_owner_cannot_confirm`).
- **Routing.** Channels on every node hold a *router* per queue. It forwards to the local actor
  when this node holds the lease, or over the internal RPC otherwise: one multiplexed connection
  per node pair, an HTTP/1.1 upgrade of `GET /internal/queues/rpc` on the other node's internal
  API (`ROLL_ADVERTISE_URL`), signed with the cluster secret like every internal hop; frames carry
  a JSON header plus raw message blobs. Consumers on another node are fed by credit (64 in
  flight), so prefetch semantics hold across nodes. A node that gets a request for a queue it
  doesn't run answers "moved" and, if placement gives the queue to it, starts it; the sender
  routes again.
- **Handoff** (rebalancing, a drain): roll-cluster ends the owner's guard; the router pauses
  deliveries, lets in-flight acks land (1.5 s at most), stops the actor (every write flushed, the
  log closed with its closing marker) and only then lets go of the lease. Routers on other nodes
  get "moved", route again and re-register their consumers with the new owner, so client
  connections and consumer tags never change, and a publish in flight waits for the new owner
  instead of failing.
- **Failover.** When a node dies, its leases lapse after 10 s; the node placement prefers takes
  each one (at its next sweep, or at once when a request for the queue comes), replays the log
  from S3 and serves it. Confirmed messages are in S3, so none are lost. Unacked deliveries
  become ready again, as with RabbitMQ. Meanwhile publishes wait in the routers. A dead machine
  closes none of its connections, so nodes don't wait for TCP to notice: the RPC connection is
  pinged every 2 s from the side that opened it and dropped by either side after 8 s of silence
  (less than a lease), and what was in flight on it goes to the next owner
  (`an_owner_that_vanishes_without_a_word_holds_nothing_up`).
- **One queue, one log.** A declaration claims the queue's row with a compare-and-set before it
  opens a log, and a node that finds the row taken runs on the log it names. A node about to run a
  queue asks the metadata which log that is, for 5 s at most; without an answer it opens the one it
  knows if that's in use, and otherwise tries again. A row that was given another log runs on the one
  it was served from last, by the objects' last-modified times (`crates/mq-cluster/src/naming.rs`);
  after a bucket was copied or restored those say nothing about use.
- **Queues that come and go.** A node that takes a lease for a queue of a vhost asleep here wakes
  the vhost. A deleted queue's owner gives its lease up for good (a new queue of that name has a
  new log); a queue that still exists keeps its lease record, because its log refuses epochs
  older than its last owner's, and without the record the next one goes by the time alone, which two
  nodes may see up to a second apart.
- **Draining** (SIGTERM: a deploy, scale-in, Spot): rolld's drain (`ROLL_DRAIN_TIMEOUT`) hands every
  queue off while the node keeps serving its clients through the moves; after the 15 s it keeps
  serving for the load balancer, it closes its client connections one after the other, 50 ms
  apart or as the rest of the drain (5–10 s) allows, so they reconnect through the edge to the other
  nodes, not all at once. It goes on once they're gone, or 5 s after the last was asked.
- **Metadata store.** The system database (`ROLL_SYSTEM_DATABASE`), schema `mq`; one connection
  per node, re-established if it drops, or if it doesn't answer within 10 s (30 s for many rows, and
  for a write). A change a node reads of but can't apply is tried again until it can, first after a
  second and then at most every 30 s, and holds up no others; a node that can't read or apply the
  changes logs an error once a minute (`this node may not know every queue`). A declaration, a binding
  or a deletion the metadata doesn't take fails and changes nothing on the node. The exception is a
  queue's deletion: its messages are gone by then, so it stays as an empty queue and the client gets
  an error (of a queue in parts, the other nodes refuse messages until its parts have moved). TLS follows the URL's `sslmode` and always verifies the
  server, against the system roots plus `ROLL_QUEUES_DATABASE_CA` (the image ships the RDS CA
  bundle). A metadata database from before (tables in `public`, with `mq_node` and `mq_owner`
  rows) is moved into the schema once and those rows are dropped: roll-cluster has them now.
- **On one machine alone** the metadata is a SQLite file (`queues/meta.db`). A queue, exchange, binding, user, permission, policy
  or vhost is on the disk before the client hears that it's there, as a confirmed message is. That costs each of them one sync of the disk.
  Consumer offsets and publishers' numbers of streams and the answers kept for `Idempotency-Key` aren't waited for: a power
  cut can take the last ones.
- **Definitions owned by other crates** (webhooks) follow the same change feed. The broker
  emits `MetaChanged` for kinds it doesn't own, and their owner reconciles. A webhook created
  or changed on one node starts or restarts on every node.
- **Streams.** Stream clients ask `Metadata` for a stream's leader and connect to it. Behind the
  edge every node answers as one virtual node at the host and port the client connected with
  (`<vhost>.mq.<region>.<domain>:5551`, or the default vhost's name for a client without SNI), the
  leader of every stream with no replicas, as a RabbitMQ of one node would: no node's own address
  leaves the fleet. Whichever node the load balancer picked serves the connection, and the
  stream's router carries its publishes (with their publishing ids, so deduplication holds) and
  its subscriptions (chunks by offset, fed by credit) to the owner over the RPC, as for every
  other queue: one stream connection may use streams with different owners, so a connection
  can't be spliced to one of them. A subscription follows its stream when it moves, from the
  offset after the last chunk its client was handed, so the client reads every entry once, in
  order, without reconnecting (`stream_clients_behind_the_edge_see_one_node_across_a_move`). Off
  the edge (rolld's own stream port on a cluster) `Metadata` names the owner's listener as
  leader and replica, so clients connect to it directly. Single active consumer groups are
  coordinated per node: behind the edge, consumers of one group that reach different nodes are
  each active (docs/cloud/README.md, "Open items").
- **Tests**: `crates/mq-cluster/tests/cluster.rs` (three nodes in one process, on the memory
  backend and on DynamoDB Local, logs on a shared object store) and
  `crates/rolld/tests/queues_cluster_e2e.rs` (Docker: real `rolld` containers with DynamoDB
  Local, Postgres and MinIO; SIGKILL and SIGTERM under load, then a Postgres restart).

## Queue engine

Each queue partition is an actor (`mq-core/src/queue`). Commands are processed in batches: all
pending publishes, acks and settles are applied, and their log records are appended in **one**
write (group commit). Confirms are sent only after that write is durable, so a confirmed
message is never lost, and throughput rises with load instead of falling.

- **Quorum queues** also deliver only what is durable.
- **Classic queues** deliver as soon as a batch is applied, before the write, as RabbitMQ's
  classic queues do. A crash can then redeliver: the publisher was never confirmed, so it
  publishes again. It can never lose a confirmed message.
- **Acks** are written without waiting for an fsync. A lost ack means a redelivery, and the
  next durable write persists it.
- **What a queue passes on by itself** (a message that ran out, fell due in a delayed exchange or
  is over the queue's length) waits while its vhost is put together, and from the moment it stops
  (`gate.rs`): the queue it leads to may not be there. It stays in the log until every queue and
  binding is.
- A dead-lettered message leaves its queue once every queue it goes to has it (`queue/letters.rs`),
  and a message in an `x-delayed-message` exchange leaves that once it's due and stored. A write that
  failed is tried again after a second, then less and less often, at least once a minute. After a
  crash in between the message is in the first queue again, so it can arrive twice, or be handed out
  there once more. Up to 1,024 per queue (or 64 MB) are on their way; the others wait in the log, and
  the queue goes on meanwhile. Its vhost doesn't sleep with one on its way, but one that has been tried
  in vain for about two minutes waits there until the vhost is next used. From then on the queue's
  own length and size limits hold for its letters too: a `reject-publish` queue takes no more
  messages once they fill it, any other gives up the oldest letters, logged and counted. Without a
  limit they add to what's stored, like messages nobody reads.
- **A vhost has an id** (`vh_` and 20 hex digits), beside its name, with who made it, if that's known, and when. They're in its row, written
  once, by whoever makes it: with a compare-and-swap, so of two nodes one does. One that's deleted and made again is another vhost, and a
  node that hears of both at once lets go of the first one's queues and connections. Vhosts from before get an id from the first node that
  starts with this version, or from whoever comes across one without. A deletion marks the row first and deletes it last. Until then nobody
  else deletes, changes or makes a vhost of that name; if whoever deletes it is gone, another node ends it after five minutes. Rows that
  a client still writes meanwhile are deleted when the next vhost of that name is made: they're older than its row.
  roll's API, rules and tokens, canvases, links, scaling and a bucket's notifications take the id as well as the name
  (`Broker::find_vhost`). What was kept under a name is meant for the vhost that has it now only if the operator made that one, or if it's
  from before others could make any (`Broker::kept_vhost`): else a stranger's vhost would get what the last one of that name had. The row
  `vhost_ids/opened` says since when others can, and it's written before the first of them does. Without it every name is good.
- **A durable delayed exchange has one owner** (`delayed.rs`), found and moved like a queue's: the holder of
  the lease `mq:<vhost>//<exchange>`. Other nodes pass on what's published there. What a publish brings
  along is the version of the metadata its node goes by, and the owner sends the message on once it has
  followed the metadata that far: a queue bound just before is not missed. Each vhost's
  changes are followed by themselves. While dozens of queues a second are declared and deleted in one, the owner
  can be seconds behind, and what's sent there meanwhile waits until it has caught up. On three servers with some 90 queues a
  second for three minutes, 7 of 3,600 messages with delays of 1 to 60 s came more than 0.15 s late, by 1.8 s at most: the owner was
  up to 4 s behind (a longer delay hides that), and it didn't get worse. In a test in one process it was up to 11 s. What was sent
  before, and other vhosts, aren't held up, so a later message of the same exchange can arrive before one that waits. The exchange's row has a
  generation, which is also written in its log: an exchange declared again under the same name doesn't send
  on what the one before held. A message is confirmed once it's in the log. If nobody takes it within ten
  seconds the publisher hears no, though it may still arrive. An owner that dies between sending a message on and noting that sends it
  again through the next one. Messages that aren't persistent are held in memory only, so they go when the
  exchange moves. An exchange that isn't durable stays on the node it was declared on.
- **Messages that move by themselves have a pace** (`pace.rs`): dead letters, those that ran out and
  delayed ones that fall due. Each copy counts before it's made. Over the pace a message stays in its
  queue's log until its turn comes; none is dropped for it. Per vhost and node that's 20,000 copies
  and 16 MB a second, with five seconds' worth at once; a copy of a message that has moved before
  counts ten times, so what goes round does so 2,000 times a second. A vhost's own publish limits
  hold for it too. While a vhost holds 250,000 messages or 256 MB, messages that have moved
  before may become only 1,000 more by themselves (4 MB) than have left its queues meanwhile: each queue
  counts what leaves it (`gone`) and the copies that other queues took of its letters (`made`), and
  every node reads both. Once that's used up, one goes a minute, so nothing stands still for good. A
  copy in a stream counts for neither: it's in a log, not in memory. The same holds for every
  message while the server is short of memory or disk. The queue they wait in says so
  (`messages_leaving_wait`). They take no room from messages that come in, but a message published to
  a queue that has more of them than it may hold (and more than 1,024) waits too, up to five seconds.
  If the queue is deleted, those that still wait are in memory until they've left.
- A message that couldn't be stored isn't kept once its sender has been told so: it's sent again.
  A duplicate (`x-message-deduplication`, on a queue or an exchange) is confirmed when the first one
  is stored, and one that couldn't be stored makes nothing a duplicate.
- **Delivery is at least once.** A message that comes in at another node than its queue's owner is
  passed on with a number, stored behind the message (`queue/passed.rs`). If the owner dies before it
  has answered, the message goes to the next owner with the same number, and one that has it already
  confirms it without storing it again. An owner keeps the numbers that aren't answered yet, at most
  262,144 for a queue; in doubt it stores the message. One that nobody waits for (published without
  confirms) has no number, and one that was refused and dead-lettered is so again. Whoever mustn't do a job twice gives each
  message an id and looks at that: a client that got no confirm publishes again, a consumer that
  goes away before its ack is stored has its messages handed out again, and so on.
- A dead letter that leads nowhere or that a full queue refuses is dropped, as in RabbitMQ: it's
  logged and counted. With `x-dead-letter-strategy: at-least-once` (a quorum queue with
  `x-overflow: reject-publish`) it stays and is tried again. It counts towards the queue's length, and
  the queue doesn't expire before it has left. With another queue type or overflow the strategy is
  at-most-once, as in RabbitMQ.

- classic and quorum queues share one engine; quorum adds delivery limits (default 20, like
  RabbitMQ 4), persists every message and tracks `x-delivery-count`.
- streams are append-only logs read by offset (`first`, `last`, `next`, number, timestamp,
  interval) with retention by size and age, filters, and an in-memory tail cache.
- the log is compacted by dropping whole segments; long-lived messages that pin an old segment
  are copied forward.

## Idle cost

Idle should cost nothing, at three levels:

- **A vhost** that has had no clients for `--queues-idle-suspend` seconds is unloaded. Its
  queues hold no memory and run no tasks; it costs only its stored bytes until the next
  connection wakes it. Waking reads only that vhost's metadata (`MetaStore::list_vhost`, an
  indexed lookup in Postgres) and opens its queues' logs 32 at a time, each vhost under its own
  lock, so a wake costs about one log open and tenants wake independently. This is what lets
  one warm fleet serve many tenants: tenants scale to zero, the brokers don't have to.
- **Fairness.** Each vhost has a publish budget (`--queues-vhost-publish-rate` and
  `--queues-vhost-publish-bytes-rate` by default, or its `max-publish-rate` and
  `max-publish-bytes-rate` limits). It is a token bucket one second deep that publishers may
  overdraw and then wait off, which slows the busy tenant's channels and, through TCP, its
  clients, instead of everyone's. What its messages do by themselves counts too, and has a pace
  without any limit set ("Queue engine"). So do the copies of a message published to more than 100
  queues at once.
- **A broker** with no client connections, no HTTP request in the last 10 s and no running
  shovel, federation link or webhook is *quiet* (`Broker::is_quiet`). Its background loops
  (rate samplers, metering, memory and disk alarms) park until a client arrives, so a quiet
  broker uses no CPU. Per-queue timers are only set when they can do something: stream
  retention when an append or a `max-age` cut is due, and partitioned queues refresh their
  totals every 30 s instead of every 200 ms once they stop changing. Metering covers the
  parked time when it resumes, splitting stored bytes over the days they were stored.
- **The management API** tracks per-object rates only while it (or `/metrics`) has been used in
  the last 10 minutes, like a dashboard that only renders while someone looks at it.

What a loaded queue or an open connection costs is measured by `scripts/scale-queues.sh`
against RabbitMQ 4; see [docs/benchmarks/queues-scale.md](../benchmarks/queues-scale.md).

## Cost model

- Queues share roll cloud's fleet (Graviton, on demand plus Spot); a node holds no state, so a
  Spot interruption is a drain (two minutes' notice).
- Logs are S3 Standard objects ($0.023/GB-month). Appends of every queue on a node share
  objects (group commit), so PUTs follow nodes and traffic (at most one in flight per node, each
  carrying whatever arrived meanwhile), not the number of queues; an idle node makes none.
- Cross-AZ bytes: a client's connection and its queue's owner may be in different zones (the
  internal RPC); S3 is reached through the VPC's gateway endpoint at no transfer cost.
- Metering: messages, GB-months stored, connection-hours. Prices are derived from AWS list
  prices, and `roll queues usage` compares them with Amazon MQ and CloudAMQP for the same workload.
