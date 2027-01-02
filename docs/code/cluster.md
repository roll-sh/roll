# roll code on many nodes

roll code runs on one node with SQLite, or on any number of identical nodes behind a load
balancer. In a cluster, every node runs the same `rolld --code-only` with the same Postgres
database and the same object storage (S3). Nodes can be added, drained and killed at any time:
an acknowledged write is never lost, and a node's work moves to the others within seconds.

```
                    load balancer (any node, no stickiness)
          ┌───────────────────┼───────────────────┐
        node A              node B              node C        rolld --code-only
          │  repo requests are forwarded to the repo's owner  │
          └───────────────────┼───────────────────┘
  Postgres: metadata, the landing log, leases (or DynamoDB)     S3: file contents
```

The pieces: `crates/roll-cluster` (membership, leases with self-fencing, placement, handoff,
forwarding and singletons; generic over string keys, shared by every product) and
`crates/code-control/src/cluster.rs` (which requests and which work belong to a repo, and
starting and stopping that work as ownership moves).

## Backends

roll-cluster keeps membership and leases in one of three backends. The lease state machine
(guards, handoff, fencing, sweeps, rebalancing, idle release, draining) is the same on all
three; a backend only answers "who is alive", "which leases does this node hold", and takes,
releases or deletes leases, each as one atomic step.

| backend | `ROLL_CLUSTER_BACKEND` | where | liveness and expiry |
| --- | --- | --- | --- |
| Memory | `memory` (the default without a cluster secret) | in the process | a node alone owns whatever it asks for (nodes of one process can share a store: tests) |
| Postgres | `postgres` (the default with a cluster secret) | `code_nodes` and `code_leases` in code's database (`code_control`) | heartbeats and `expires_at` on the database's clock |
| DynamoDB | `dynamodb` | one table (`ROLL_CLUSTER_TABLE`, `roll-cluster`) | no clocks compared: a token each node rewrites, watched by the others (below) |

Only leases and membership move to DynamoDB: code's data stays in Postgres, so a DynamoDB
cluster still needs one (see "Code's database" below).

### DynamoDB

The table has `pk`/`sk` keys (docs/cloud/README.md, "Coordination: DynamoDB"): a node item
(`node`/`<id>`: URL, zone, version, draining, incarnation `inc`, token `hb`, generation `gen`,
release counter `rel`) and a lease item per key (`lease`/`<key>`: holder, holder's `inc`, epoch,
`free`, record version `rvn`). Liveness follows the AWS DynamoDB lock client's record version
number scheme, with one record per node instead of one per lock:

- **Renewals are per node.** A node renews every lease it holds with one conditional write of
  its node item: `hb` gets a new random token, on condition that `inc` and `gen` are the ones it
  knows. The table sees nodes × renewal rate writes (every `renew_every`, 2 s), whatever the
  number of leases. A lease is valid while its holder's `hb` keeps changing and its epoch is
  unchanged.
- **Liveness without clocks.** Every node reads the node items each heartbeat (one consistent
  query) and remembers, on its own monotonic clock, when it first saw each `hb` value. A node
  whose `hb` hasn't changed for `node_ttl` leaves placement; one silent for `lease_ttl` may lose
  its leases.
- **Taking a lease** reads it and writes it back on the `rvn` read (a compare-and-swap; two
  contenders can't both win). Taking one from a silent holder is a transaction that also checks
  the holder's `hb` is still the token that was watched and bumps its `gen`: if the holder renewed
  meanwhile, the takeover fails. A holder whose item is gone (cleaned up after a minute of
  silence) or names another incarnation is gone for good, and the lease's `rvn` alone decides.
- **Self-fencing.** A holder acts on its leases until `sent + lease_ttl - lease_margin`, where
  `sent` is when its last successful renewal was sent. A contender takes over only after
  watching that renewal's token for `lease_ttl`, from a read made after the write, so the holder
  has stopped `lease_margin` before (with clock rates within 30% of each other). A renewal that
  lands after a takeover fails on `gen`; the node then re-reads which of its leases are still its
  own before renewing again, so a late renewal never extends a lease that moved.
- **Acquisitions** ride on the node's last confirmed renewal (contenders watch the same token) and
  aren't attempted once it's past its validity.
- **Sweeps** read the lease items only when something may have freed one (a node released some:
  its `rel` changed; a node vanished or came back as a new incarnation; a node's token has stayed
  unchanged for a lease length since the last look, decided at each sweep from what the
  heartbeat's read saw; the last look found takeable leases) and every three lease lengths
  regardless, so idle clusters cost reads of the node items only, and a dead node's leases are
  taken within a lease length, one heartbeat and one sweep of its last renewal (2.8 s against a
  3 s lease in roll-cluster's suite, where it was 7.8 s while silence was only noticed by the
  periodic look).
- Condition failures are outcomes, not errors. Throttling and network errors are retried by the
  SDK with backoff (2 s per call at most); a failure leaves the deadline where the last success
  put it, and a lease write whose outcome is unknown is read again at the next renewal (adopted
  or released, as a lost answer is on Postgres).
- A pinned node id registers a new incarnation only once the previous one's token stayed
  unchanged for `lease_ttl`, as seen by the new process.

## What lives where

| state | single node | cluster |
| --- | --- | --- |
| changesets, refs, git mapping, path index, landing log (`code-store`) | SQLite `code/code.db` | Postgres schema `code_store` |
| owners, repos, changes, reviews, work, queue, jobs, deliveries (`code-control`) | SQLite `code/control.db` | Postgres schema `code_control` |
| nodes and leases (`code_nodes`, `code_leases`) | — | Postgres schema `code_control`, or the DynamoDB table |
| file contents | object storage | S3 (required: a local directory isn't shared) |
| code index (search, symbols) | `code/index/` | each repo's owner, rebuilt by a new owner |
| work trees, check and preview containers | local | the repo's owner |

### Code's database

Code's Postgres is `--code-database` (`ROLL_CODE_DATABASE`) when it's set, else the system
database every product shares (`--system-database`, `ROLL_SYSTEM_DATABASE`; docs/cloud/README.md,
"Shared state"), else SQLite under `--home`. Code's two schemas (`code_store`, `code_control`)
sit next to the other products' there. roll cloud's stack sets only `ROLL_SYSTEM_DATABASE`; set
`ROLL_CODE_DATABASE` to keep code's data in a Postgres of its own.

Both databases go through `crates/code-sql`: SQL is written once in SQLite's dialect and
translated for Postgres. A write is one transaction (serializable on Postgres, re-run on
conflicts) and is durable when it returns, on both backends. Postgres gives the cluster
point-in-time recovery and backups. One node can also use Postgres without a cluster
(`--code-database` without `--code-cluster-secret`).

## Nodes

Each node has an id (random per process, `ROLL_NODE_ID` to pin it) and an internal URL that
other nodes reach it at (`ROLL_ADVERTISE_URL`, default `http://<--public-host>:<API port>`).
It heartbeats from a thread of its own, so a busy async runtime can't make it look dead. A node
is alive while it heartbeated within 5 s: on Postgres, a `code_nodes` row measured on the
database's clock; on DynamoDB, its node item's token as each node sees it change. Node clocks
never matter.

Nodes talk to each other over HTTP on the API port, under `/internal/code/`. Every internal
request is signed with the cluster secret (`ROLL_CLUSTER_SECRET`, HMAC-SHA256 over the node,
a timestamp, the method and the path; stale or unsigned requests are 401s). The body isn't
signed and TLS between nodes is whatever the network provides: put the cluster on a private
network.

**Each request says whose it is** (`roll_cluster::Whose`, signed too), and the receiver holds it to that before any route sees it:

- **a node's own call** (`roll_cluster::Own` on the request) gets in everywhere;
- **a client's that goes by a door** (`roll_cluster::Door`: redis' and search's REST, DynamoDB, roll sqlite, storage, tasks, apps' public
  traffic) gets in only under that door's address, and no other route may lie behind it;
- **a client's that is only passed on** never gets in at `/internal`: a 404, a line in the log and `NodeRequestsTurnedAway`.

What came in from outside is marked where it comes in (`roll_auth::FromOutside`), and then it's never a node's own, whoever sends it on.
The mark is set for every host of the edge (`roll-edge/src/http.rs`), by `accept_forwarded` for the API (with git, MCP, tasks, queues'
HTTP and every product's `/v1` routes), and by rolld for a product's own port from which requests go on: redis' REST, roll sqlite, S3 and
storage's developer API, search, and apps' addresses. A new listener whose requests may go on to another node sets it too
(`roll_auth::from_outside`). A new call from one node to another is marked `Own`, and a new door is an address of its own.

One that doesn't say whose it is gets in for now and is counted (`NodeRequestsUnsaid`), as is one from a node of a release that can't say
it yet (`NodeRequestsFromBefore`). They're refused by the release after one on which both were 0 for a whole day. The route of one that
doesn't say it is in the log, once for each: `another node's request doesn't say whose it is` (`route`, `from`).

| internal route | what it does |
| --- | --- |
| `GET /internal/code/ping` | the node's id |
| `POST /internal/code/repos/{id}/events` | events emitted on another node, for the repo's feed (`/events`) on its owner. Best effort, like the feed itself: nothing durable travels this way |
| `POST /internal/code/repos/{id}/kick` | the owner resumes the repo's work (a queue to run, a GitHub repo connected or disconnected, GitHub delivery parts recorded for it). The work is in the database; the kick is retried for about two minutes until some node takes it, and whoever takes the repo next resumes it anyway |
| `POST /internal/code/repos/{id}/github` | handle one recorded part of a GitHub delivery (`{part, claimed_until}`: a `github_inbox` row) |

Each `repos/{id}` route is itself routed by the repo id, so it follows the repo if it moved
while the request was on its way.

## Repo ownership

Every repo with activity has one owner node, held through a lease (the key is the repo id, so a
rename keeps the owner). Leases last 10 s past their holder's last renewal and are renewed every
2 s with one write per node (on Postgres `UPDATE code_leases … WHERE node_id = me`; on DynamoDB
the node item, above).

- **Requests for a repo run on its owner.** Whichever node receives a request forwards it to the
  repo's owner, streaming in both directions (git pushes and packs, event streams), with the
  original path, method and headers, signed, carrying the client's address. The owner verifies
  the signature (`roll_cluster::accept_forwarded` on the router) and counts anonymous event
  streams against that address. The signature also covers what else a hop carries
  (`crates/roll-cluster/src/sign.rs`): the access decision the first node made, the grant roll's
  own work acts for, a mark naming roll's own in-process caller (the MCP gateway's calls to
  roll apps, docs/mcp.md "stdio servers"), and whether the request came through roll's MCP server
  (`x-roll-code-mcp`, from `roll_auth::mcp::hop_mark`; the owner puts it back with
  `roll_auth::mcp::from_hop` in `accept_forwarded`, docs/mcp.md "How it works"); an unsigned one
  is a 401. A product that builds a new request to forward (roll search's API, roll tasks) puts all
  of this on it first with `roll_cluster::carry`, which reads the request it took as
  `Cluster::forward` does. A node that isn't the owner never runs a repo's lander, queue,
  reviews, index, mirror or containers.

  | requests | routed by |
  | --- | --- |
  | `/v1/code/repos/{owner}/{repo}` and everything under it | the repo's id (renames followed) |
  | `/git/{owner}/{repo}.git/…` | the repo's id (renames followed) |
  | `/v1/code/changes/{id}/…` | the change's repo |
  | `/v1/code/threads/{id}/…` | the thread's repo |
  | `/v1/code/work/{id}/…` | the work item's repo |
  | `/v1/code/agents/{owner}/…` (machines, state, events, commands, login approval) | the lease `agents:<owner id>` (see below) |
  | `/v1/code/agents/connect` (a daemon's WebSocket) | the lease `agents:<owner id>` of the machine token's owner |
  | MCP tool calls (`/v1/code/mcp`) | the routes they call, routed as above (MCP calls the API router in process) |
  | preview hosts (`chg-<id>.<preview domain>`) | the change's repo |
  | sandboxes' preview hosts (`sbx-<machine>-<port>.<preview domain>`) | the lease `agents:<owner id>` of the machine's owner |
  | everything else: info, health, names, owners, tokens, the repo list and creating repos, pricing, review apps, GitHub setup, installations and webhooks, starting and polling an agent login | runs on the node that got it |

  A name or id that doesn't exist runs where it arrived (its 404). The owner holds a guard for
  as long as the response body is being sent, so a handoff waits for a clone to finish; an event
  stream instead ends as soon as its repo starts moving, and its client reconnects to the new
  owner (the dashboard and `roll code watch` do). HTTP/1.1 upgrades (WebSockets to a preview) are
  forwarded too: the owner switches protocols, and the node the client reached copies the bytes
  both ways until either side closes. A forwarded read (`GET`, `HEAD`, `OPTIONS`) whose
  connection drops before an answer comes (a pooled connection closed under it, the owner going
  away) is sent again; a write never is.
- **Acquiring.** A request for a repo nobody owns (or whose owner's lease expired) is taken by the
  node the repo's rendezvous hash picks among the live nodes; the receiving node forwards it
  there, and the winner acquires the lease with a compare-and-swap that bumps `epoch`. Placement
  ignores zones (`ROLL_ZONE` is recorded and only spreads standbys, `Cluster::standby`).
- **Riding out moves.** While a repo has no owner that can serve it (a handoff in progress, or
  its owner died and its lease hasn't expired), the node the client reached waits and routes the
  request again, for as long as a handoff may take (33 s: it waits up to 30 s for the requests
  under way, a long push say) or a dead owner's lease lasts, so failovers and rebalancing don't
  fail requests. Bodies up to 4 MiB are kept for this, on each node up to 48 MiB of them
  (`ClusterConfig::keep`, one bound for every product's forwards; small ones find room when large
  ones don't); a bigger or streamed one (a large `git push`), and one that finds no room, gets one
  try and may answer `503` with `Retry-After`. Only "unavailable" answers (nothing ran) are
  retried, also those of nodes that disagree for a moment about who the owner is: a node never
  forwards a request back to the node it came from, nor further than three times.
  roll apps' visitors, roll postgres' and roll nosql's requests wait the same way
  (`Cluster::dispatch_waiting`), at most 2,000 of them on a node and 500 for one key
  (`ClusterConfig::waits`, `waits_for_one`): more get the `503` at once. Bodies that apps' visitors
  send take at most a quarter of the 48 MiB (`roll_cluster::Visitor`).
- **Losing it.** A node only acts as an owner while its last successful renewal is younger than
  the lease minus a safety margin, on its own monotonic clock. A node cut off from its backend
  stops serving its repos (503 with `Retry-After`) before anyone else can take them. Work in
  flight checks the lease it started under ten times a second and stops when it's gone.
- **Correctness doesn't depend on leases.** Every ref update is a compare-and-swap on the ref
  row, and every read-modify-write is one serializable transaction, so two nodes briefly
  believing they own a repo can't corrupt anything: the loser's landing finds the ref moved,
  reloads and rebases. Leases are about locality: caches, the lander's batching, the code index,
  containers.
- **Taking over.** Each node sweeps for takeable leases (expired, released, or held by a node
  that's gone) every second and takes the repos the rendezvous hash gives it. A release (a handoff, a node leaving) expires a lease rather than
  deleting it, so a repo with work left always gets an owner again, and its background work is
  never stranded.
- **Giving repos up.** A lease row is deleted, so no sweep takes the repo back, in two cases. A
  deleted repo's owner (which runs the delete) retires its lease once the request is done: `Lost`
  stops its work, and the row goes. And an owner gives up a repo it has served no request for and
  run no work for in 30 minutes (`Config::repo_idle_release`; an open event stream counts as use),
  if nothing is waiting for it: no merge-queue entries, reviewer jobs, checks queued or running,
  running previews, promised webhook events or recorded GitHub delivery parts, and no GitHub
  connection (its mirror). It stops granting guards while it checks, so nothing can start
  meanwhile. The next request for the repo (or a kick) takes it again, on its preferred node,
  and resumes its work from the database as any takeover does. So the lease table and each
  renewal stay the size of the active repos.
- **Joining and draining.** When a node joins, the others hand it the repos the rendezvous hash
  now gives it, a few at a time: the owner stops taking new requests for the repo (forwarders
  retry), waits for the ones in flight and for queue batches and reviews running under the
  repo's guard (up to 30 s), then expires its lease. A node shutting down (SIGTERM) fails its
  health check, drains every repo it owns the same way (`ROLL_DRAIN_TIMEOUT`, 30 s) while it
  keeps serving, and only then exits, so rolling upgrades don't wait for lease expiry. A cluster
  node keeps serving for at least 15 s after SIGTERM, however fast the drain, so a load balancer
  that deregisters it by health checks (the cloud's NLB) has stopped sending to it first. Before it
  exits it closes its listener and lets the requests it's still serving finish (those it was
  passing on to other nodes; for what's left of the drain timeout, between 5 and 10 s, after
  which open event streams are cut), so a request that reached it is answered rather than cut.
  Set the stop timeout above the drain timeout (at least 15 s) plus 10 s.
- **Schema changes across a rolling upgrade.** A migration runs once, on the first node of the new
  release to open the database, while nodes of the previous release still write. Migrations keep
  the previous release's statements valid until every node is upgraded: a table's key is never
  changed in place. Example: outside check reports moved from `checks` (key `(change_id, name)`,
  kept) to `check_reports` (key `(change_id, source, name)`). During the upgrade a node of the
  previous release still writes its runner results and outside reports to `checks`; nodes of the
  new release read both tables, preferring `check_reports`. An old node doesn't see outside reports
  that new nodes wrote to `check_reports`, so a change gated on one can wait until the next node
  serving it is upgraded. New nodes read only reports of a change's current revision (an old
  node revising a change clears only `checks`), and read a report an old node left in `checks`
  without any decision of roll's. One thing new code can't close: until every node is upgraded,
  the previous release's `POST …/checks` still accepts `source: "runner"`, so a caller reaching an
  old node can write a result in roll's runner's place.

## A repo's work, on its owner

Taking a repo over (`Ownership::Acquired`) first drops everything the node cached about it
(settings, review configs and facts, languages, readmes, blames, landing changes, and the like:
`Code::forget_repo`), then resumes its work from the database (`Code::resume_repo`, idempotent):

| work | taken over | given up (`Lost`) |
| --- | --- | --- |
| merge queue | a worker starts if entries are active; it first recovers the batch the last owner left (a batch that was landing counts as landed if its tip is on the branch; the rest is tested again) | the worker is aborted (each batch runs under the repo's guard, so a handoff waits for it first) |
| roll's reviewer | jobs `running` under another node's claim are queued again; queued ones run here (each runs under the repo's guard) | running jobs are aborted and left `running` for the next owner |
| GitHub | the import if it never finished, else the mirror and the reconcile (at once, then every 10 minutes); its notifications for GitHub (`gh_…` deliveries) go out from here | the mirror, import and reconcile stop; its notifications wait for the next owner |
| code index | an index this node still has catches up; a repo whose reviewer is on builds one in the background; others build on first use (search answers 503 until it's built, as on a fresh repo) | removed from disk if the repo hasn't come back after two lease lengths (a node that fenced itself through a slow database usually gets it straight back); a node starting in a cluster removes every index it finds (it owns nothing yet), and a single node those of repos that no longer exist; deleting a repo removes its index on its owner at once |
| checks (code-preview) | checks that were queued or running on open changes run again; the default branch's head is checked unless it's the last green one (which opens or closes `broken-main` items) | results of checks still running are dropped |
| previews (code-preview) | previews stored as running are asleep (their containers were elsewhere); the next visit starts one here, stopping a Fargate task of the preview still running first (an unvisited one stops by itself once idle) | the containers stop |

`Lost` can come late (a node frozen past its deadline) or never (a killed process), so every
piece of this also checks `Code::owns_repo` before its side effects, and long work runs under
`Code::while_owner`, which drops it once the lease it started under is gone. On a single node
`owns_repo` is always true and none of this changes anything.

Every background loop that used to scan all repos at startup only works on the repos this node
owns: `start_queues`, the reviewer's job runner, the indexer, GitHub mirrors and imports,
code-preview's check recovery and preview reconciliation.

A reviewer job is claimed by the node that runs it (`ai_jobs.claimed_by`, `lease_until` 60 s
ahead on the database's clock, renewed every 20 s while it runs). Its node finishes or retries it
only while it still holds the claim, and stops it if the claim was taken. A node starting up
re-queues nothing on a cluster (a single node still re-queues every running job: they were all
its own); instead each node re-queues, every 5 s, the jobs of the repos it owns whose claim
lapsed (their node died or lost the database), and a node taking a repo over re-queues the
repo's running jobs at once. So restarting one node never runs another node's review twice.

Events emitted on a node that doesn't own the repo (a global route) are sent to the owner's feed
over the internal events route, in order per repo, and dropped after a few seconds if no node can
take them (like an event sent while nobody listens). Nothing durable depends on them: webhook
deliveries are queued before `emit` returns, queue and GitHub work is in the database (kicks only
make it start sooner), and reviewer jobs are rows the owner's runner polls.

## An owner's agents

roll code agents (docs/code/agents.md) keep live state per owner: the WebSocket links of its
machines, the channel its event streams read, and commands waiting for a daemon's reply. All of
it lives on one node, the holder of the lease `agents:<owner id>`, taken like a repo's: every
`/v1/code/agents/{owner}/…` request and every link of the owner's machines is routed there (the
link by its machine token, looked up on each connect). So commands, `online` and event streams
work through any node, and the cursor order the streams rely on is kept by one writer.

- The mirror itself (machines, records, cursors) is in control.db, so a new holder serves
  snapshots and catch-ups at once; only links and live streams move.
- When the lease moves (rebalancing, draining, a dead node's lease expiring), the old holder closes
  the owner's links with close code 1012 and its event streams end like a repo's; daemons
  reconnect (jittered backoff) and land on the new holder, which resumes them from the mirror's
  newest `seq`, and browsers reconnect with `Last-Event-ID`. A command in flight holds the lease's
  guard for 2 s more at most (`handoff_timeout` / 15), so a machine that answers slowly never turns
  the owner's other requests away: past that the node the client reached sends it to the new holder
  with the same id (a daemon runs an id once), where a command waits up to 10 s after the move for
  its machine to reconnect. One whose machine has answered is finished where it is, and one with a
  body over 4 MiB, which that node doesn't keep, isn't sent again: the handoff waits for both, for
  10 s at most (`Cluster::patience`, a third of `handoff_timeout`), then they go on without the key.
- Whatever else waits for a machine has the same 2 s (`cluster::hold_briefly`): a sandbox's `runs`
  and `files`, its previews, and calls to a model through the gateway's public address. A run is
  asked of the new holder, unless the sandbox was told to start it already; a folder being sent, a
  preview's page and a model's call end with a 503 to try again, and an answer half sent breaks off.
- The lease isn't released as idle while any of the owner's machines is connected to its holder,
  or while the owner has sandboxes: their reconciler (docs/code/agents.md, "Sandboxes") runs on
  the holder, starts when it takes the lease, and stops when the lease is gone.
- Tested by `cluster.rs::an_owners_agents_follow_their_lease` and
  `cluster.rs::a_command_waiting_for_its_machine_moves_with_the_lease`.
- What a bot's turn or a person's own route pushes to a person's stream (their chats, their profile;
  docs/code/bots.md §7.9) goes to the hub of the node that made the change: it's live only while
  that person's `agents:<id>` lease is there, and otherwise read again when their stream reconnects.

## Work that isn't per repo

Everything below is shared through the database, so it holds with any number of nodes, and a
node that dies mid-way leaves nothing behind that the others can't finish.

- **Webhook and review-app deliveries** (`review_deliveries`) are sent by every node's delivery
  worker, which starts with the node's webhooks (so deliveries a previous process queued go out
  without waiting for a new event). A worker claims a due delivery with a compare-and-swap on its
  `next_at`, which moves it a claim's length (20 s: a request's 10 s timeout plus a margin) ahead
  on the database's clock, so each delivery is sent by one node at
  a time. A node that dies holding a claim leaves the delivery due again when the claim lapses,
  and any node retries it then. The claim is far longer than a request's total timeout (10 s,
  response included), and a request only starts while at least the timeout plus a margin (5 s)
  of the claim is left, measured on the node's monotonic clock from before the claim was taken;
  a node stalled past that gives the claim back unsent. Recording an attempt is conditional on
  still holding the claim. So a slow receiver can't make two nodes send at once, and if a stall
  longer than all of that ever did, nothing is overwritten and the possible second send is
  logged. Receivers still de-duplicate on `X-Roll-Delivery` (a timed-out attempt may have
  arrived).
- **Events to webhooks.** `Code::emit` queues an event's deliveries (one write, nothing when the
  repo has no webhook for it) before it returns, on whichever node emits it. The state changes
  that matter most also promise their event in their own transaction: a change opened, queued,
  closed or landed (directly or by the merge queue), a review submitted, a check or a commit
  status recorded write a `webhook_outbox` row when the repo has an active webhook for the event,
  and emitting the event turns the row into deliveries (deleting it, in one write). A node that
  dies between the commit and the event leaves the row; the node running the land forwarder
  delivers rows older than 30 s (a single node: every row, when it starts), with the change or
  review as it is then, and deleting the row decides who delivers it, so it's delivered once.
  Other events (threads, work items, previews, queue state, pushes, `review` updates such as a
  dismissal, and the `change` events that accompany them) are queued when emitted, so they're
  lost only if their node dies in the milliseconds between the state change and the `emit`.
- **Landings to webhooks** come from the durable landing log. On Postgres, concurrent
  transactions could take sequence numbers in one order and commit in another, so `code-store`
  appends under a transaction-scoped advisory lock taken just before the append (the landing's
  last statements): numbers become visible in order, and a reader paging by `seq` skips nothing
  and reads nothing twice. (Reading only rows older than `pg_snapshot_xmin` isn't enough by
  itself: a transaction still running can hold a lower number than a committed row whose
  transaction id is older.) One node at a time runs the forwarder
  (`Code::singleton("land-forwarder")`, checked before every page, so a node that loses it stops
  within a page). Each page is one transaction that checks the cursor is still where the page
  started (a compare-and-swap), reads the webhooks of the page's repos, queues their deliveries
  and moves the cursor past the page. A crash mid-page leaves nothing of it; a second forwarder
  racing the first queues nothing and re-reads from the new cursor. Creating a webhook reads the
  cursor in its own transaction and starts the webhook at the cursor or the log's head,
  whichever is further, so a webhook gets exactly the landings after its `since_seq`. Every
  landing wakes the forwarder on every node (Postgres `NOTIFY` sent in the landing's
  transaction, so it arrives after the commit; `code_sql::Db::listen` keeps a connection
  listening and wakes it again after a reconnect), so a landing on one node reaches webhooks
  within milliseconds when another node forwards; a poll every 5 s remains the safety net. The
  `landed` event's `change` is known to the node that landed it; the forwarder looks it up when
  it's another node.
- **Which webhooks an event goes to** is read from the database for each event and each page of
  landings; nothing about webhooks is cached on a node. A webhook created, changed or deleted
  through any node applies to events on every node at once. (`Code::forget_repo_webhooks` exists
  for nodes taking a repo over; there's nothing to drop today.)
- **AI spend caps** reserve a job's estimated price in an `ai_reservations` row inside the
  transaction that checks the cap, which counts the month's metered spend plus every node's
  reservations. Reservations for one owner take turns on the owner's `ai_owner_locks` row (read
  committed, so a busy owner's jobs wait in line rather than failing serialization over and over)
  and read spend and holds in one statement, one snapshot. Metering a job writes its usage and
  deletes its reservation in one transaction, so it's never counted twice nor missed; a job that
  ends without being metered deletes it. A running job renews its row every third of its
  lifetime (`AiConfig::reservation_ttl_ms`, 5 minutes); a dead node's rows lapse then and stop
  counting. Free public reviews are reserved the same way.
- **MCP sessions** live in `mcp_sessions`, so a session started through any node works through
  every other and survives restarts. `last_seen` is written at most every 5 s; a session idle
  for 7 days ends, and past 10,000 sessions the least recently used go.
- **GitHub webhooks** are verified and de-duplicated by whichever node receives them, and each
  connected repo's part is recorded (`github_inbox`, in the transaction that records the
  delivery id) before anything runs. Events about the App (installations) are handled there;
  each repo's part runs on the repo's owner (`/internal/code/repos/{id}/github`), under a claim on
  its row that's renewed while it runs. GitHub gets 2xx only once every part is handled or
  recorded: handled in time, 200; the handler failed on a live owner, the delivery's rows and its
  id are forgotten and GitHub gets the error (its redelivery runs it all again); the owner
  couldn't be reached or died mid-way, 202, and the parts stay; still running after 1 s, 202 (it finishes in the background, retried like the rest). The
  owner of a repo handles its recorded parts on taking it over, when kicked, and when one comes due,
  which it looks for at least every 45 s (failures again with backoff, given up after 8). An attempt
  cut off by a handoff or its node's death is no failure; a part is given up after 12 of those, in
  case it's what takes its node down. A node that dies holding a part
  leaves it due when its claim (20 s) lapses; one whose owner was never reached is due at once. Parts run at least once: one handled by a node that
  died before deleting its row runs again, and the handlers are idempotent (keyed by GitHub's
  ids).
- **What roll tells GitHub** (PR comments and closes, issue closes, check runs, reviews) is a
  `review_deliveries` row with the target `gh_<repo id>`, queued like a webhook's. Every node's
  delivery worker takes only those of the repos it owns (claimed for 150 s, a send's 90 s plus a
  margin); a node that sees one due for a repo it doesn't own kicks the repo's owner, and a repo
  with one pending is never given up as idle.
- **Redelivery of missed GitHub webhooks** runs on one node (`Code::singleton("github-catchup")`)
  every 5 minutes; what it asks for arrives as ordinary webhooks.
- **Event-stream limits** (`--code-max-streams-per-caller`, `--code-max-streams`) are per node.
- **The git memory budget** (`--code-git-memory-budget`) is per node.

## Running a cluster

```
rolld --code-only \
  --code-database 'postgres://roll:…@db.internal:5432/roll?sslmode=require' \
  --cluster-secret "$ROLL_CLUSTER_SECRET" \
  --advertise-url "http://$(hostname -i):7070" \
  --s3-bucket roll-code --s3-region eu-west-1
```

Add `--cluster-backend dynamodb --cluster-table roll-cluster` (with AWS credentials and
`AWS_REGION`) to keep leases and membership in DynamoDB instead of that Postgres.

| flag (env) | default | |
| --- | --- | --- |
| `--code-only` (`ROLL_CODE_ONLY`) | off | run only roll code (the same as `ROLL_PRODUCTS=code`): no Postgres control plane or proxy, Redis, streams, tasks or queues |
| `--code-database` (`ROLL_CODE_DATABASE`) | the system database, else SQLite under `--home` | Postgres for both databases (schemas `code_store`, `code_control`) |
| `--system-database` (`ROLL_SYSTEM_DATABASE`) | none | the database every product shares; code's when `--code-database` isn't set |
| `--code-db-connections` (`ROLL_CODE_DB_CONNECTIONS`) | 16 | connections per database per node (plus 4 for leases in a cluster on Postgres) |
| `--code-db-ca` (`ROLL_CODE_DB_CA`) | system roots | more CA certificates (PEM) for Postgres; TLS follows the URL's `sslmode` |
| `--cluster-secret` (`ROLL_CLUSTER_SECRET`; alias `--code-cluster-secret`, `ROLL_CODE_CLUSTER_SECRET`) | none: one node | join a cluster; at least 16 bytes, the same on every node; needs code's Postgres (`--code-database` or `--system-database`) and S3 |
| `--cluster-backend` (`ROLL_CLUSTER_BACKEND`) | `postgres` with a secret, else `memory` | where leases and membership live (see "Backends") |
| `--cluster-table` (`ROLL_CLUSTER_TABLE`) | `roll-cluster` | the DynamoDB table; region and credentials from the environment (`AWS_REGION`, the task role) |
| `--cluster-dynamodb-endpoint` (`ROLL_CLUSTER_DYNAMODB_ENDPOINT`) | AWS | another endpoint (DynamoDB Local) |
| `--advertise-url` (`ROLL_ADVERTISE_URL`; alias `--code-advertise-url`) | `http://<public host>:<API port>` | where the other nodes reach this one (`http://`, no path) |
| `--node-id` (`ROLL_NODE_ID`; alias `--code-node-id`) | random per process | a pinned id; a restarted process waits until the old one looks dead |
| `--zone` (`ROLL_ZONE`) | none | the availability zone, recorded with the node |
| `--drain-timeout` (`ROLL_DRAIN_TIMEOUT`; alias `--code-drain-timeout`, `ROLL_CODE_DRAIN_TIMEOUT`) | 30 | seconds SIGTERM waits for this node's leases to move before it exits |
| `--code-git-memory-budget` (`ROLL_CODE_GIT_MEMORY_BUDGET`) | 1024 | MiB every git request together may hold |
| `--code-git-max-request-memory` (`ROLL_CODE_GIT_MAX_REQUEST_MEMORY`) | ¾ of the budget | MiB one git request may hold |
| `--code-git-memory-wait-secs` (`ROLL_CODE_GIT_MEMORY_WAIT_SECS`) | 30 | how long a git request waits for memory before it fails as busy |

- A cluster node refuses to start on SQLite or on a local object directory: neither is shared
  between nodes.
- `GET /v1/code/health` answers 200 while the node's database answers and (in a cluster) its
  last renewal is within the lease's validity and it isn't draining; else 503 with `Retry-After: 1` (docs/code/http-api.md). Point
  the load balancer's health check at it.
- Postgres sizing: each node opens at most `--code-db-connections` connections per database (16
  by default) and, with leases on Postgres, 4 for them. Use a session-mode pooler or none: prepared statements and
  `SET search_path` need session state.
- Every node must use the same object storage, the same `ROLL_SECRET_KEY` (sealed owner keys, and
  webhooks' and review apps' URLs and signing secrets) and the same `ROLL_ADMIN_TOKEN` (and `ROLL_CODE_TOKEN`, if set).
  After a key rotation one node at a time (the singleton `reseal`) seals those again with the new
  key (`src/reseal.rs`).

## Limits

- Events forwarded to an owner are best effort (as the feed itself is: a stream that isn't open
  misses them). Anything that must not miss a landing reads the landing log.
- Events that aren't promised in their state change's transaction (threads, work items,
  previews, queue state, pushes, review dismissals) are lost to webhooks if their node dies in
  the moment between the state change and `emit` (their deliveries are durable from `emit` on).
- A repo connected to GitHub is never given up as idle (its mirror runs on its owner).
- The landing log's advisory lock is one lock for the whole cluster: every landing's last
  statements and its commit run under it. It's held for one insert and the commit, so it bounds
  cluster-wide landings at roughly one commit round trip each (the store's throughput test on
  Postgres stays above 1,200 merges/s on one node); past that, the log needs a sequence per repo
  or per shard.
