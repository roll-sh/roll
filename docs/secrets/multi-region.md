# roll secrets in several regions

Status: phases 1 and 2 are built (section 5: a read region that forwards and serves metadata, then
reveals audited through its spool and merged onto the one chain; how they work and their limits,
including phase 2's 5 s bound on values standing in for the ledger, are in
[docs/secrets.md](../secrets.md), "In several regions"). Phases 3–7 are design, not built. Nothing here changes how a single node or a one-region fleet works. The
reference is [docs/secrets.md](../secrets.md); this page names its sections in quotes.

Today every node of a fleet shares one system database (`ROLL_SYSTEM_DATABASE`, Postgres, the
schema `secrets`), and every read-then-write is one `code_sql` write ("Where it runs"). If that
database's region goes down, or a node can't reach it, every read fails. Clients then start from
their encrypted fallback file ("Running through an outage").

This page designs a second (and third) region that serves reads on its own, and keeps writes,
revocation, the audit chain and the keys correct.

## 1. Goals and non-goals

**Goals**

- **Reads stay up in a region.** A region that isn't the home serves listings, digests and values
  from its own copy of the data. It keeps doing so while the home region, or the link to it, is
  down.
- **Writes stay correct.** There is one writer and one home, and a write is never applied twice
  or in two places. Section 3 argues why the home is one region for the whole deployment.
- **Revocation has a stated bound.** A revoked token, ended session, disabled identity or pulled
  key stops working in every region within **10 seconds** of the revoking call's answer. A region
  that can't show it meets that bound refuses rather than serve.
- **One audit chain per project.** A read in any region is a row on the same hash chain. The home
  signs the digests, and `audit verify`, online and offline, checks them as today.
- **Leases, the issuer, step-up and key rotation stay correct** in every region (section 4).
- **Clients find a region and fail over.** The CLI, the local agent and the six SDKs know the
  deployment's regions, prefer the nearest, and move on after a network error or a 5xx. A refusal
  never makes them move.
- **roll.sh maps onto it** with what AWS sells, and later onto `system:pg` on the fleet.
- **A single node is unchanged.** SQLite, no settings and no cost: every piece below is off unless
  `ROLL_REGION` is set.

**Non-goals**

- **Writes in two regions at once** (active-active). Secrets are written rarely and read often;
  conflict resolution on a credential is a security bug waiting to happen.
- **Other products in several regions.** roll code, apps, previews and the rest stay in the home.
  A read region serves roll secrets' reads only. The schemas those reads check come with the copy
  (`access`, `accounts`, `workspace`), but those products' routes aren't served there.
- **Data residency per project.** A project whose data must stay in the EU belongs in an EU
  deployment, with its own database and keys. Infisical's EU cloud works this way (section 2).
  See the open questions.
- **Automatic promotion.** Making another region the home is the operator's call, as it is for
  Vault's DR replicas, Infisical and AWS Secrets Manager.
- **Dynamic credentials issued in a read region**, in the first phases (section 4.6 and phase 7).

## 2. What others do

**Doppler.** Doppler's security fact sheet puts every server in one GCP region (us-central1). It
runs primary and failover compute in different zones, with Cloudflare Workers routing to the
failover servers when the primary fails. Its databases are Cloud SQL, highly available within
that region. Past one region, its answer is the CLI's encrypted fallback file, refreshed on each
successful fetch, which roll copied ("Running through an outage"). Its public material describes
no read replica in another region and no regional endpoints. Calling it "multi-region with
failover" overstates what's documented: it fails over across zones.

**AWS Secrets Manager.** Each secret has one primary region and can be replicated to others. A
replica is a read-only secret with the same name in its region, kept up to date asynchronously
and encrypted with that region's own KMS key: a KMS key belongs to one region, unless it's a
multi-Region key. Rotation is configured and runs only on the primary, and the new value
replicates. In an outage of the primary region, `StopReplicationToReplica` makes a replica a
standalone secret that can then be written. That is a per-secret, one-way promotion, and the
caller must point writers at it. The home is chosen **per secret**. Nothing coordinates
revocation across regions, because IAM decides access and IAM is global. (roll's `aws-secrets-manager`
sync already writes `replica_regions`: "Platform credentials".)

**Vault Enterprise.** Two kinds of replication, both log shipping from the primary cluster:

- **Performance secondaries** serve reads locally and forward writes to the primary. They get
  everything but tokens and leases. Each secondary issues and keeps its own tokens and
  dynamic-secret leases, which work only on that cluster, so a client logs in to the cluster it
  uses. Path filters keep chosen mounts off a secondary. Promoting a performance secondary loses
  its clients' tokens and leases, because they were the old primary's.
- **DR secondaries** get everything, tokens and leases included, but serve no client requests
  until an operator promotes one. Vault never promotes on its own. HashiCorp recommends a DR
  secondary beside the primary and each performance secondary.

Within a cluster, performance standbys serve reads too. Vault offers read-after-write
consistency across nodes through a returned index (`X-Vault-Index`) that a client sends back.

**Infisical.** Its cloud runs a US and an EU region as separate deployments in separate AWS
accounts (ECS, RDS), sharing only the license service. They aren't replicas of each other. For
self-hosted and Enterprise, "replication" is a primary with N secondaries:

- Asynchronous Postgres streaming replication carries the data. Each region's Redis isn't
  replicated; secrets use versioned cache keys, so no invalidation crosses regions.
- Secondaries serve reads from a local read replica and forward every `POST`, `PUT`, `PATCH` and
  `DELETE` unchanged to the primary's URL. They run no syncs, schedules or cron.
- Auth tokens work on every instance, because they're in the replicated database.
- Promotion is manual, and Infisical states replicas are usually under a second behind.

Infisical says nothing about how a revoked token behaves on a lagging secondary.

What roll takes from them:

- Infisical's and Vault's shape: a physical copy, local reads, writes forwarded to one primary.
- Vault's `X-Vault-Index`, as `X-Roll-Seq`.
- Vault's manual promotion, with a fence so two homes never write.

What none of them states, and roll needs, is a bound on revocation in a lagging region (4.3).

## 3. Options

What every option has to carry:

- **One transaction-consistent copy of four schemas.** A reveal reads `secrets` and checks the
  caller against `access` (roll-access's grants), `accounts` (sessions and sign-in freshness)
  and `workspace` (`Workspace::trusts`, memberships).
- **Writes on reads.** Each reveal appends an audit row, and a dynamic credential is a `leases`
  row. `last_used_at` (roll-access's `grants`, secrets' `identities`) and read quotas are
  written as requests come in.

**A. Postgres physical replica, writes forwarded at the API.** A hot standby of the whole system
database in each read region (streaming replication, or the provider's equivalent). Nodes there
open it read-only and forward every write to a home node, as an HTTP request the home's gate
checks again.

- **Correctness.** The copy is the primary's, transaction by transaction. A revocation and
  everything committed before it arrive together and in order. No schema or migration drifts,
  since DDL replicates too.
- **Failure modes.** Lag grows under load or a partition, and nothing in Postgres bounds it.
  Promotion is manual and loses whatever wasn't replayed. A standby can't be written, so the
  writes on reads need somewhere else to go (4.4).
- **Cost.** One more database instance per region, plus cross-region transfer for WAL.
- **Ops.** What every managed Postgres offers.
- **Fit.** Good:
  - `code_sql` needs a read-only connection and nothing else.
  - SQLite single nodes are untouched.
  - roll-cluster stays per region: each region is its own cluster with its own leases, and the
    hop to the home is a signed forward like `Cluster::dispatch`, over TLS.

**B. Logical replication of the four schemas.** A publication on `secrets`, `access`, `accounts`
and `workspace`, subscribed in each region.

- **Correctness.** Weaker than A:
  - DDL doesn't replicate, so every `ensure_schema`/`migrate` has to be applied in the region too,
    and the order of migrations against data in flight is the operator's problem.
  - Sequences aren't carried.
  - A subscriber is writable, so a bug that writes there forks the data silently.
- **Gain.** Only the schemas secrets needs are copied. The writable subscriber is a trap.
- **Fit.** Poor. `code_sql`'s idea is that a schema is migrated by the node that opens it, which
  a subscriber can't safely do.

**C. Aurora PostgreSQL Global Database.** Option A, with the replication done by Aurora's storage
layer:

- Lag is typically under a second and doesn't load the writer.
- A planned switchover loses nothing. An unplanned failover loses the lag.
- `rds.global_db_rpo` can hold back commits so that lag stays under a bound (at least 20 s).

Aurora's write forwarding could send SQL writes from a secondary to the primary, but it doesn't
fit:

- AWS documents that forwarded sessions don't support `LISTEN`/`NOTIFY`, `LOCK` or `SAVEPOINT`,
  among others.
- `code_sql` relies on session state: `LISTEN`, the advisory locks behind `Conn::claim`,
  serializable retries and prepared statements (docs/cloud/README.md, "Shared state").
- Every forwarded statement pays a cross-region round trip, and a serializable write takes
  several.

So C is A's replication without its write path, and writes still forward at the API.

- **Cost.** An Aurora writer and a reader per region, plus replicated write I/O. roll.sh's system
  database is PlanetScale Postgres today, so C means moving it.
- **Fit.** Same as A. It is the best managed way to get A on AWS (section 6).

**D. A log shipped through object storage.** Either the system database's WAL, which `system:pg`
already archives to S3 for point-in-time recovery, replayed by a standby in the read region; or
a roll-native change log per project, applied to regional SQLite copies.

- **The WAL form** is A with S3 as the pipe. Lag is the archive interval plus a cross-region GET,
  seconds rather than milliseconds, unless the standby streams. It costs almost nothing, and it's
  where roll.sh goes once `system:pg` runs on the fleet (the pg-engine branch).
- **The change-log form** means writing replication for four products' tables: every table
  needs its own change records, and `access`'s and `accounts`' rows must arrive in the same
  order as secrets'. That is a large new correctness surface for no gain over the WAL.
- **Fit.** The WAL form fits A exactly. The change-log form doesn't.

**E. A home region per project.** Each project is written in its own region, like AWS Secrets
Manager's per-secret primary, with the region found from the project id.

- **Gain.** Writes are near their users, and a project's data can stay in its region.
- **Cost.** Every deployment-wide thing then needs a home of its own anyway:
  - roll-access's grants span projects (a token's rules name several);
  - the issuer's keys and the digest key sign for every project;
  - accounts and sessions are people's, not projects';
  - a deployment-key rotation's sweep and the reseal heartbeats are deployment-wide.
- **Cost.** Cross-project features become cross-region transactions: sharing a folder
  (`exports`), `roll://` references between projects, reach following a share, cut-offs revoking
  tokens across projects.
- **Residency.** It isn't kept unless the other regions are also kept from replicating the
  project, and then they can't serve it in an outage, which was the point.
- **Fit.** Bad with `code_sql` (one database per region, plus routing) and with roll-access (one
  evaluator, one store). The residency goal is better met by a separate deployment.

**F. A database that is consistent across regions.** Aurora DSQL, CockroachDB or YugabyteDB:
writes commit by a quorum across regions, so any region writes and reads current data.

- **Correctness.** The best on paper.
- **Cost.** Every commit pays an inter-region quorum. That includes every batch of read audit
  rows, so every reveal pays it.
- **Fit.** `code_sql`'s Postgres dialect needs `LISTEN`/`NOTIFY` (the wakes behind every queue),
  advisory locks and serializable transactions:
  - DSQL has none of those (optimistic concurrency, its own transaction limits).
  - CockroachDB and YugabyteDB differ in each.
  - Every product shares the system database, so this means porting all of them.
- **Verdict.** Not now.

**G. A small quorum store for what must not be stale.** This complements A rather than replacing
it. Only the facts that take access away, plus the home's lease, go into a store that is
linearizable across three regions: DynamoDB global tables in multi-Region strong consistency
(MRSC: three regions, or two and a witness, in one region set). Everything else stays in the
lagging copy.

- **What it solves.** It's the only option here that lets a read region tell "the home is down"
  (keep serving) from "I'm cut off while the home is revoking things" (stop). A copy alone can't
  tell the two apart: the lag looks the same either way.
- **Cost.** Small:
  - a few writes per revocation;
  - one strongly consistent query per read-region node per second;
  - one write per two seconds from the home.
- **Limits.** MRSC tables:
  - support no transactions, TTL or LSIs;
  - can't span region sets (US and EU are separate);
  - can't gain or lose a replica after they're made.

  The design below uses only single-item conditional puts and strongly consistent queries.
- **Fit.** It's an interface (`roll-region`'s `Ledger`). It has a memory backend for tests and
  none at all for one region, and roll-cluster already speaks DynamoDB's conditional writes.

**Weighed.**

| | correctness | failure modes | cost | ops | fit |
| --- | --- | --- | --- | --- | --- |
| A physical replica + API forwarding | exact copy, in order | lag unbounded; promotion loses lag | one instance a region | standard | good |
| B logical replication | DDL and sequences not carried; writable subscriber | silent forks | low | migrations by hand | poor |
| C Aurora Global (A's pipe) | as A, lower lag | as A; `global_db_rpo` can bound loss | Aurora in each region | managed switchover | good on AWS |
| D WAL through S3 | as A | seconds of lag | lowest | `system:pg`'s own | good, later |
| E home per project | per-project only | cross-region transactions | a writer a region | high | bad |
| F consistent across regions | best | a quorum per commit | high | new engine | bad today |
| G quorum ledger beside A | bounds revocation and fences the home | needs 2 of 3 regions | tiny | one table | good |

**Choice: A, with C as its pipe on roll.sh (D once `system:pg` runs on the fleet), plus G.** There
is one home for the whole deployment.

## 4. The design

```
   home region (us-east-1)                          read region (us-west-2)
 ┌───────────────────────────┐                   ┌───────────────────────────┐
 │ rolld nodes (every product)│◀── writes, as ───│ rolld nodes (secrets reads)│
 │   roll-cluster (its table) │    signed HTTPS  │   roll-cluster (its table) │
 │ system database (writer) ──┼── replication ──▶│ system database (replica)  │
 │                            │                  │ audit spool (its bucket)   │
 └─────────────┬──────────────┘                  └─────────────┬──────────────┘
               │      ledger: `roll-region`, DynamoDB MRSC     │
               └──────── us-east-1 · us-west-2 · witness us-east-2 ────────┘
```

### 4.1 Pieces and names

- **`ROLL_REGION`** names the node's region; unset means one region and nothing below runs.
  **`ROLL_HOME_REGION`** names the home. **`ROLL_REGIONS`** lists every region as
  `name=https://internal-url` (the home's internal listener, reached over the inter-region link).
  **`ROLL_SYSTEM_DATABASE`** in a read region is that region's replica.
  **`ROLL_REGION_LEDGER`** is `dynamodb:<table>` or `none`. **`ROLL_REGION_SPOOL`** is an object
  store (`pg_storage::Objects`) in the read region's own account and region.
- **`crates/roll-region`** (new) holds:
  - the `Ledger` trait with its `Memory`, `DynamoDb` and `None` backends;
  - the `Spool` (4.4);
  - `Freshness`: what a read-region node may serve now (4.2).

  It knows no product.
- **`crates/rolld/src/region.rs`** holds:
  - the settings;
  - the forward to the home;
  - the read-only open of the system database;
  - the spool merger singleton at the home;
  - `GET`/`POST /v1/region` (the operator's).
- **`crates/roll-secrets/src/region.rs`** says, for every route, where it's served:
  - `Served::Local`: answered in the region;
  - `Served::Home`: forwarded;
  - `Served::LocalOrHome`: local unless it would issue a dynamic credential.

  A test fails on a route with no row, as `rolld/tests/auth.rs` does for the catalogue.
- **`code_sql`** gains:
  - `Db::connect_read_only`: `default_transaction_read_only=on`, and `write` refuses before it
    starts;
  - a write fence (4.7): a check every `write` makes when regions are configured, plus
    `write_unfenced` for revocations only.
- **`region_beacon(id PK, seq, at)`** lives in the `secrets` schema: one row, its `seq` bumped
  every second by the home's singleton `secrets:beacon`. It's the replica's position in a form
  every Postgres (Aurora included) and every test reads the same way.
- **`ledger_applied(id PK, at)`** lives in each schema whose writes take access away (`secrets`,
  `access`, `accounts`, `workspace`). The change's own transaction writes it (4.3).
- **`audit_spool_cursors(region, node, batch, hash, merged_at, PRIMARY KEY (region, node))`**
  lives in `secrets`, and likewise in `access` for roll-access's own log.
- **`audit.region`** is a new column, `NULL` for the home's rows (4.5).

### 4.2 What a read region serves, and how stale

A read-region node serves locally only while it is **fresh**. Being fresh needs both of these:

- **The ledger was read recently.** The node's last successful read of the ledger was sent less
  than 10 s ago on its monotonic clock. It reads every second: a strongly consistent query of
  the `deny` items after its cursor, plus the `home` item.
- **The replica isn't behind a live home.** The `home` item carries the home's beacon `seq`, and
  the home rewrites it every 2 s. The node notes on its own clock when it first saw each `seq`.
  If the replica hasn't reached a `seq` that was first seen more than **60 s** ago
  (`ROLL_REGION_MAX_STALE`), the replica is behind a live home, and value reads stop. If the home
  stopped publishing (it's down), no newer `seq` exists and the replica isn't behind anything.

These comparisons are made on one node's clock, as roll-cluster's leases are. No clocks are
compared between machines.

| request | in a read region | how stale |
| --- | --- | --- |
| listings, grid, insights, compare, health, history, a key's versions (names and metadata) | local | the replica's lag; under 60 s while the home is alive; while it's down, as of the replica's last replayed transaction |
| `…/digest`, `If-None-Match` 304s | local (the digest cache per node works as it does) | as above |
| reveals, `…/values`, `…/values/delta`, `…/resolve`, exports, TOTP codes | local, audited through the spool (4.4); denials checked (4.3) | as above |
| issuer and digest JWKS | local, less pulled keys the ledger names | as above |
| a read that would issue a dynamic credential | forwarded; 503 `home_unreachable` when the home can't be reached (`dynamic=false` still serves the rest) | n/a |
| writes, renewals, revocations, one-time share opens (a read that consumes), logins (a workload identity's login makes a grant), OAuth refresh, step-up confirmations | forwarded | n/a |

**A client that sends its token reads its own writes in any region.** A read carrying
`X-Roll-Min-Seq: N` (4.8) is answered from the replica only once the replica has reached `N`,
so a client never gets an answer older than one it already had:

- The node waits up to 1.5 s for it (a write's `seq` is the next beat's, up to a second later,
  plus the replica's lag). One waiting read at a time reads the replica's beacon, every 50 ms; the
  others watch what it reads. A node holds at most 256 waiting reads, and at most 8 from one
  client (one address, or an IPv6 address's /56: one customer's addresses): the wait comes before
  anyone has said who the caller is, so past those a read goes to the home at once.
- If the replica doesn't reach `N` in that time, the read goes to the home as it came, as a read
  the replica can't answer does.
- A `seq` the home can't have given yet (more than 2^20 past the newest this node has seen) goes
  to the home at once.
- Anything but one header of 1 to 20 digits is 400 `bad_min_seq` on roll secrets' routes, in a
  read region and at the home alike; every other product's routes ignore it (the home's
  `Stamp::OtherWrite`).

**Refused.** Each of these is a 5xx, so clients move to another region (4.8):

- 503 `region_isolated`: the node isn't fresh.
- 503 `region_behind`: the replica is behind a live home.
- 503 `home_unreachable`: the forward failed.

Health, the public JWKS and `/v1/info` always answer.

### 4.3 Revocation and step-up: the deny ledger

**The bound.** When a call that takes access away answers `"everywhere": true`, every read-region
node refuses the access it took away from 10 s after that answer, at the latest. The call returns
`regions_by`, the time from which that holds.

The bound assumes each node's clock runs at the real rate, within roll-cluster's 30%. It needs
nothing else about the replica: a replica that stopped replaying can't serve a revoked token past
the bound.

**What goes through the ledger.** Every write that takes access away:

- a grant revoked or its rules narrowed (roll-access's `grants.revoked_at`, `rules`,
  `temp_rules`), including a leaked secret's `Access::revoke_leaked` and a cut-off's
  `revoke_many`;
- a session ended, a person signed out everywhere or offboarded (roll-accounts' `sessions`,
  `account_offboardings`);
- a workload identity disabled (`identities.disabled_at`) and a secrets token revoked
  (`tokens.revoked_at`);
- a member removed or their role lowered (roll-workspace);
- in a project: a freeze, an environment protected or `step_up` turned on, approvals added, a
  folder's export removed, an environment or the project deleted;
- an issuer or digest key pulled (`oidc_keys.pulled_at`, `audit_keys.pulled_at`).

Each such store function takes a `LedgerTicket`. A test reads the sources, as `data_keys.rs`'s
does, and fails on a statement that sets those columns outside a function taking one.

**Subjects.** A deny entry names one subject:

- `grant:<id>`, `session:<id>`, `user:<id>`, `identity:<id>`, `token:<id>`;
- `issuer_key:<kid>`, `audit_key:<kid>`;
- `project:<id>`, for every narrowing inside a project.

Project-wide subjects keep the check cheap and certain. A read doesn't have to work out every
folder it imports from, and these changes are rare.

**Writing one.** The order makes a crash fail closed:

1. Before the change, put `deny/<n>` with `{id, subject, kind, state: "pending"}`:
   - `n` is the ledger's next number, put with a condition that it doesn't exist yet, after a
     strongly consistent read of the last one;
   - `kind` is `revoked` (final) or `narrowed`.
2. Commit the change in its `code_sql` write, with `INSERT INTO ledger_applied (id, at)` in the
   same transaction.
3. Set the entry's `state` to `applied`, then answer `"everywhere": true`.

If the process dies between 1 and 2, the entry stays `pending`. The home's reconciler (the
`secrets:ledger` singleton) looks at entries pending for over a minute: if `ledger_applied` has
the id it marks the entry `applied`, otherwise `void`.

**Reading one.** A read-region node keeps every entry it has read, in memory. For each request it
collects the subjects the request rests on: the caller's grant, session, person or identity; the
project; and the issuer key when it signs. Then:

| entry | the replica's `ledger_applied` | answer |
| --- | --- | --- |
| `revoked` | doesn't hold the id yet | the refusal the home would give: 401 `revoked`, a 403. No client falls back on it |
| `narrowed` | doesn't hold the id yet | 503 `region_behind`: the region can't know the new answer yet, so the client asks elsewhere |
| `pending` or `applied` | holds the id | the replica's own data decides, as at the home |
| `void` | any | ignored |

This caches denials only. Grants and sessions are still looked up in the replica on every
request, so "grants are looked up on every request; never cache them" holds.

**Clearing old entries.** Each region writes `region/<name>` with the highest `n` its replica has
applied without a gap. The home deletes entries below every region's number once they're an hour
old.

**When the ledger can't be written.** A revocation never refuses:

- If step 1 fails, the change commits anyway (`write_unfenced`, 4.7). It answers
  `"everywhere": false` with the regions not told, and records `ledger_owed`, which the
  reconciler retries.
- Revocations through the replica still reach the regions within its lag.
- The bound fails only when the home is cut off from the ledger and from the regions' replicas at
  once, and the answer says so.

**Step-up.** A session's `fresh_until` comes from roll-accounts' `sessions` in the replica, read
on every request as at the home. A confirmation (passkey, authenticator app, email code) is a
write, so it's forwarded. The dashboard sends the answer's `X-Roll-Seq` back, so the region waits
until it sees the confirmation.

Staleness can only make a session look less fresh, never more. A sign-out is in the ledger, and
turning `step_up` on is a `project` entry. While the home is down, no new confirmation can be
made, so step-up environments refuse reveals in a read region once each session's two hours
pass. That is the safe direction.

### 4.4 Writes on reads: the spool

A read region writes nothing to its database. What a read would write goes to the region's spool:

- **What.** Audit rows, `last_used_at` and `last_used_ip`, `oidc_issued` counts, and `secrets.revalidate`'s
  row a day.
- **Where.** In the region's own object store, as objects
  `secrets/spool/<region>/<node>/<batch, 20 digits>`, each put if absent (`If-None-Match: *`).
- **Batching.** Each node group-commits up to 256 rows or 50 ms per batch, like the chain's group
  commit at the home ("Tamper evidence", "Under load").
- **Integrity.** Each batch carries the previous batch's hash and an HMAC under the deployment key
  (HKDF label `audit:spool:v1`), so a batch edited, dropped or swapped is seen.
- **`ROLL_SECRETS_AUDIT_REQUIRED=1`** makes a read answer only once its batch is stored: a PUT
  more, about 25–50 ms. Without it, as today, the read answers first.

The home's `secrets:spool-merge:<region>` singleton lists new batches. It checks each batch's MAC
(any of the current, previous or next keys) and its hash against the last cursor, then appends
the rows. The append uses the group-committed path each project's chain uses today, and advances
`audit_spool_cursors` in the same transaction, so a merge that re-runs appends nothing twice.

- **A gap** (a batch missing between two it has, for a node, or at or below the node's high-water
  mark) or a batch that doesn't check out is never appended. It's reported in health as
  `spool_broken: {region, node, batch, why}`, with an `audit.spool_gap` row in the chain of each
  project that node's neighbouring batches touched. Rows a node dropped (its spool full) are
  counted into its next batch and reported the same way.
- **The high-water mark.** Each beacon ask carries the node's last stored batch, and the home
  keeps the highest, so batches deleted from the end of a node's run (nothing after them) are a
  gap too. The answer says how far the home merged the node, and the node refuses reads of values
  while a batch waits unmerged past a minute (`region_unmerged`).
- **Retries.** A batch number is sealed once: a put that failed is tried again with the same
  bytes, so one stored after all isn't stored twice.
- **Cleanup.** Merged batches are deleted after 7 days.
- **Counters.** `last_used_at` merges as a maximum. Read quotas count per region: a token reads
  at most `ROLL_SECRETS_READS_PER_MINUTE` in each region, counted on that region's nodes.

The spool is roll-region's, so roll-access spools its own grant-use rows the same way (its
`audit_head` chain).

### 4.5 The audit chain stays one

- **Rows are numbered at the home.** A read-region row gets its `seq` when it's merged, and the
  chain stays one per project. It keeps the time of the read (`at`) and names its region, so `at`
  isn't monotone along `seq`. Nothing in `verify` assumes it is. `…/audit?since=` still finds the
  row by `at`, and the Events feed, which follows `seq`, never skips it.
- **A new hash form.** v3 is v2's fields, then `region`, used only for rows with a region, behind
  its own label like v1 and v2 (`roll-secrets-chain`, `canonical`). v1 and v2 rows hash as they
  always did.
- **Older CLIs.** A `roll` from before v3 refuses an export with such a row ("the export is from a
  newer roll"), as the field rule already says, rather than calling it `edited`.
- **Digests.** Only the home signs them, every hour as now. It holds the heads, their MAC and the
  digest key. Spooled rows are covered by the next digest after their merge.
- **While the home is down,** read regions keep spooling and nothing is signed. An outage over two
  hours shows as a `gap` digest once the home is back. "Tamper evidence" already says roll can't
  tell a stopped signer from a cut chain; this page doesn't change that.
- **Sinks** get spooled rows after the merge, never from the region directly. There is one
  delivery path.

### 4.6 Leases, dynamic credentials, the issuer

- **Dynamic credentials** are issued only at the home:
  - A read that would issue one is forwarded.
  - Renewals (`…/leases/{id}/renew`) and revocations are writes, so they're forwarded too.
  - In a home outage, renewals fail with a 5xx, and clients retry on the schedule in "Renewing
    leases" until the lease ends, then read again and get `home_unreachable`.
  - A lease's credential stays revocable because the only lease records are the home's.

  Issuing in a region (Vault's local leases) is phase 7.
- **The issuer's JWKS** is served from the replica, less any key the ledger names as pulled.
  `PUBLISH_AHEAD_MS` (two days) dwarfs any replica's lag, so a key is in every region's JWKS long
  before it signs.
- **`Secrets::issue`** is in-process for roll apps and previews, which run only at the home. A
  read region signs nothing in v1.
- **The issuer URL** stays one (`<public URL>/v1/secrets/oidc`). Clouds fetch it wherever the name
  resolves, and every region answers the same keys.
- **Workload identity logins** create a roll-access grant, so they're forwarded. A home outage
  stops new logins. Grants already issued keep reading from the region until they expire (an
  hour for a workload's). This is the largest gap v1 leaves (open question 3).

### 4.7 Writes and the home's lease

- **Forwarding.** A read-region node forwards a write as it came: the same method, path, query,
  headers and body, over TLS (`roll_tls::provider`) to a home node's internal listener. It's
  signed with the cluster secret, and the signature covers a digest of the body. roll-cluster's
  in-region forward signs no body, so it only runs on a private network, which a link between
  regions isn't.
- **The home checks again.** The home's gate runs again, with the client's credentials, its
  address (`X-Forwarded-For` from the trusted hop) and its CSRF header. A region never decides a
  write. A forward that can't connect within 2 s, or gets no answer within 30 s, answers 503
  `home_unreachable`. Commands are idempotent where the route says so; nothing else is retried
  across regions.
- **The home's lease.** The ledger's `home` item is `{region, epoch, hb, seq}`.
  - The home's `region:home` singleton rewrites `hb` and `seq` every 2 s, with a condition on
    `epoch`.
  - Every `code_sql::Db::write` at the home checks the fence: it refuses once the last confirmed
    renewal was sent more than 7 s ago (10 s less roll-cluster's 3 s margin).
  - That covers every product's writes, not only secrets'. The system database is everyone's, and
    promotion moves all of it.
  - Revocations use `write_unfenced`, listed and checked by a test: a fenced home still commits
    what takes access away.
- **Promotion.** `POST /v1/region/promote {"region", "accept_loss"}` (the operator's; a
  `roll-access/src/catalog.rs` row, operator-only, and a line in roll-mcp's `no-tool.txt`).
  - **Planned (switchover):** the home stops writing (the fence), waits until the target's
    replica reaches its last `seq`, and hands over the `home` item with `epoch + 1`. Nothing is
    lost.
  - **Unplanned (failover):** the target waits until the home's `hb` has been unchanged for 10 s,
    then checks that its database was promoted (`pg_is_in_recovery()` false). Promoting the
    database (Aurora's failover, RDS's promote, `system:pg`'s) is the operator's step, outside
    rolld. Only then does the target take the `home` item with `epoch + 1`. Writes the old home
    acknowledged but never replicated are lost; `accept_loss` says the operator knows.
  - **Reconciliation:**
    - Rotations whose new value was lost run again (`rotators`).
    - Leases the new home has no record of end at their provider's TTL (at most 7 days).
    - `ledger_owed` entries from the old home that the new home's data lacks are applied again
      from the ledger. The ledger outlives either database.
  - **The old home** comes back as nothing: its fence holds, it sees a newer `epoch`, and it
    stays read-only until the operator makes its database a replica of the new home.

### 4.8 Clients

- **Region list.** `GET /v1/info` gains `regions: [{name, url, home}]`, with each region's public
  API host (`https://api.us-west-2.roll.sh`). The CLI keeps the list in its login (`logins.json`)
  and the setup file. The agent, the Lambda extension and the six SDKs keep it in memory, plus in
  `ROLL_API_URLS` (a list that overrides it).
- **Choosing.** The first URL is the configured one. After that, clients prefer the region with
  the lowest measured latency, measured from real requests, never a probe of their own.
- **Failing over.** Clients move to the next region on a network error, a 5xx or 503
  `region_*`/`home_unreachable`. The fallback file's rule decides what counts: a 4xx, a redirect
  or an answer that isn't roll's never moves. After a minute they try the preferred region again.
- **Read-your-writes and monotonic reads.** The answers carry `X-Roll-Seq`:
  - A write's answer at the home: once the write has answered (so it has committed), the home
    reads the beacon and answers the `seq` of the next beat, one past it. That beat commits after
    the write, and a replica applies the home's commits in order, so any replica that has it has
    the write. Nothing is written for it: one more write per request would contend on the
    beacon's one row across the home's nodes and double a single node's fsyncs. A read waits up to
    a beat for it (above). The home does this for every successful request of roll secrets that
    isn't a read (`roll_secrets::region::stamp`: not a `GET`, not a route a region answers
    itself, and not a `POST` that changes nothing read back, such as transit's operations or a
    diff). A login is a write: its grant is read back in a region.
  - A write outside roll secrets that a region's reads rest on, the same way (rolld's
    `region::stamps`, the same `roll_region::stamp` layer over the whole API): roll-access's
    (`/v1/access`: a token made or revoked, its rules, an OAuth token, a workload identity's
    grant), roll accounts' (a sign-in, a step-up confirmation), the workspace's (a project, a
    member, a role) and those of the products that write into roll secrets in process (roll
    apps' variables, roll search's stored passwords, previews). The beacon is one row of the
    system database, which a replica replays whole in order, so a replica that has the beat has
    the grant, the session or the membership too. Their reads carry nothing: a region sends them
    home. Roll's MCP server's answers carry nothing either (a tool's route is called in process,
    and MCP clients keep no `seq`).
  - A read's answer at the home: the `seq` the beacon is at, so a client that moves to a read
    region doesn't read older than the last beat before that read.
  - A local answer in a read region: the `seq` its replica had reached.

  Clients send the highest they've seen for a project as `X-Roll-Min-Seq` (4.2), so a write is
  read back from any region, and a watch never goes backward after a move. The wait comes before
  the gate, so the caller's own credential is read from a replica that has it.
  - **A grant miss.** A token or session cookie a region's replica doesn't know goes to the home
    as it came, with or without `X-Roll-Min-Seq`: the home decides it, so a token made a moment
    ago is never a 401 in a region, even used from a machine that never saw its `seq`. It costs a
    hop only for a token roll could have made (its checksum is checked first) or a cookie of a
    session's shape (`rls_` and 64 lowercase hex digits; anything else is no session, locally),
    and a region already forwards any write. A grant narrowed or a member removed that the
    replica hasn't replayed is still honoured there until it has (4.3's ledger closes that; not
    built yet). Digests and delta
  stamps are computed from rows, so they agree across regions holding the same rows.
  - `roll` (`roll secrets`, `roll run`, the local agent) keeps the newest per API and project, and
    outside any project the seq of a login and of every other product's answer (`roll token
    create`, `roll token narrow`, a member added), sent with every one of that project's requests
    to roll secrets. It keeps them in the process and in `~/.config/roll/seq.json` for 2 minutes
    (past a minute, any region that answers from its replica has them), so `roll secrets set` then
    `roll run` in CI reads the new value near any region, and `roll token create` then `roll run`
    with the new token reads with it.
  - The dashboard (`apps/dashboard/src/lib/secrets-seq.ts`) keeps the newest per project, and
    outside any, in memory, from every answer, and sends it on every request to roll secrets. It
    forgets them on sign-out and when the signed-in account changes.
  - The runtime clients (`packages/secrets`, Go, Python, Java, .NET and Ruby) keep the newest per
    client, in memory only. Their surfaces don't change: the token is the client's own bookkeeping.
    A header that isn't 1 to 20 digits (at most 2^64 - 1) is ignored, and a smaller one never
    replaces it, except the home's (no `X-Roll-Region`) more than 60 beats behind: the home's
    beacon went back (a restore), so it replaces the kept one, and in `roll` and the dashboard
    every other kept one past it.
  - rolld's CORS exposes `X-Roll-Seq` and `X-Roll-Region` and allows `X-Roll-Min-Seq`, so a
    browser client does the same.
- **Fallback file.** The fallback file is still the last resort, used after every region has
  failed.
- **Shared test vectors.** The cases go in `sdk/testdata/region-failover.json`, checked by
  roll-cli and each client, as `lease-schedule.json` is.

### 4.9 Keys across regions

- **The deployment key.** Every node in every region holds the same key.
  - **KMS.** On roll.sh, use a multi-Region KMS key (`mrk-…`) replicated into each region, so
    `ROLL_SECRET_KEY_KMS` opens with the region's own KMS and startup doesn't depend on the home's
    region.
  - **Rotation.** The two steps in "Rotating a fleet" run across every node of every region: add
    `_NEXT` everywhere, then swap everywhere.
  - **Reseal heartbeats.** Read regions seal nothing into the database, so they write no
    heartbeats, and the reseal's `"all"` is the home's as now.
  - **What the old key still holds.** Spool batches MACed with it. Health's `resealed` waits for
    every spool to be merged past the rotation (`spool: {drained_since: <key id>}`) before
    `ROLL_SECRET_KEY_PREVIOUS` may go. Built (`roll_region::drain`, docs/secrets.md "In several
    regions"): a region is drained once its last merge under the current key took everything it
    found within the last 5 minutes and no node still writes under another key (a run whose last
    batch was MACed under one, merged in the last 5 minutes, and not followed by a newer run of the
    same node). roll-access's reseal waits the same way. A region that never merges again is
    retired by the operator (`POST /v1/secrets/regions/{region}/retire`, only after 5 minutes
    without a whole merge), its unmerged batches reported as a gap; an idle node still on the old
    key isn't seen, as a node without heartbeats isn't by the reseal.
- **Data keys.** A project's rotation, re-encryption and destruction are home writes. A replica
  holds rings and values from the same transactions, so it never has a value under a key its
  ring lacks. A replica, like any database copy ("Database copies"), holds a destroyed older key
  until it replays the destruction.
- **Customer-managed keys.** A project's KMS key is in one region, and a read region calls it
  there. If that region is down, the project answers 423 `kms_denied` in every region. Open
  question 5.
- **Issuer and digest keys.** These rotate at the home. A pulled key goes through the ledger
  (`issuer_key:`, `audit_key:`), so read regions drop it from their JWKS within the bound.

### 4.10 What refuses during a partition

| situation | home | read region |
| --- | --- | --- |
| link home↔region down; ledger fine | writes as usual | reads for 60 s of replica lag, then 503 `region_behind` for values (metadata too); revocations still denied within 10 s; writes 503 `home_unreachable` |
| home region down; region and the ledger's other region up | — | reads indefinitely, as of the replica's last transaction; revocations from before the crash known (pending entries fail closed); writes, dynamic issuance, logins and step-up confirmations refuse; spool grows; no digests |
| region cut off from the ledger | writes as usual | every credentialed request 503 `region_isolated` from 10 s after its last ledger read |
| home cut off from the ledger | non-revoking writes refuse 7 s after its last renewal; revocations commit and answer `everywhere: false` | reads as usual, its replica still following |
| two of three ledger regions down | as above | as above: nobody can promise the bound, so nothing serves past it |

## 5. Phases

Each phase lands on its own, passes `pnpm test:secrets` (and the gates its files name in
AGENTS.md), and leaves a single node unchanged. `nodes.rs` tests run on SQLite by default and on
Postgres with `ROLL_CODE_TEST_DATABASE`. A **frozen replica** in them is a copy taken with
SQLite's backup API (or `pg_dump`/a second schema on Postgres) and opened read-only, so a test
picks exactly where the replica stops.

**Phase 1: a read region that forwards and serves metadata.**

- **Touches:**
  - `code_sql::Db::connect_read_only`;
  - `region_beacon` and the `secrets:beacon` singleton;
  - `crates/roll-region` (`Freshness`, with the home asked directly:
    `GET /internal/region/beacon`, signed);
  - `crates/rolld/src/region.rs` (settings, the forward);
  - `roll-secrets/src/region.rs` (`Served` per route: metadata local, everything else `Home`).
- **No ledger yet.** A node is fresh while it confirmed the home's `seq` within 10 s, so reads
  stop 10 s into a home outage. That is this phase's stated limit.
- **Tests:**
  - `every_secrets_route_says_where_it_is_served` (`roll-secrets`, every route of the router has
    a `Served`);
  - `a_read_region_lists_from_its_replica_and_forwards_a_write` (`nodes.rs`: the second node on a
    read-only handle);
  - `a_read_region_that_cannot_reach_the_home_stops_serving_within_ten_seconds` (`nodes.rs`, the
    forward failed by a fault switch);
  - a `code_sql` unit test that a read-only `Db` refuses `write` before touching the database.

**Phase 2: reveals in the region, through the spool.**

- **Touches:**
  - `roll-region::Spool`;
  - the merger in `rolld/src/region.rs`;
  - `roll-secrets/src/audit.rs` (merged rows, `audit.region`, `audit_spool_cursors`);
  - `roll-secrets-chain` (v3);
  - roll-access's grant-use rows;
  - `GET /v1/secrets/health` gains `region.spool`.
- **Routes.** Reveals, `…/values`, `…/values/delta`, `…/resolve` and exports become `Local`;
  reads that issue become `LocalOrHome`.
- **Tests:**
  - `a_read_regions_reveals_land_on_the_one_chain_and_verify` (`nodes.rs`: reveals on the region
    node, a merge, `verify` from the home, then an export checked offline by roll-cli in
    `roll-cli/tests/secrets.rs`);
  - `a_spool_batch_edited_or_missing_is_reported_and_never_appended` (`nodes.rs`);
  - `audit_required_answers_only_once_the_batch_is_stored`;
  - `roll-secrets-chain` unit vectors for v3, and that v1 and v2 bytes don't change.

**Phase 3: the deny ledger and the home's beacon in it.**

- **Touches:**
  - `roll-region::Ledger` (`Memory`, `DynamoDb`, `None`);
  - `LedgerTicket` in `roll-access` (`store.rs` revocations, `revoke_many`, `revoke_leaked`),
    `roll-accounts` (sessions, offboarding), `roll-workspace` (members) and `roll-secrets`
    (`identities`, `tokens`, freezes, environment policy, deletions, `issuer.rs` and `audit_key.rs`
    pulls);
  - `ledger_applied` in each schema;
  - the `secrets:ledger` reconciler;
  - `Freshness` moves from asking the home to the ledger.
- **Tests:**
  - `a_revocation_is_refused_in_a_read_region_within_the_bound_with_its_replica_frozen`
    (`nodes.rs`);
  - `a_pending_entry_whose_change_never_committed_fails_closed_then_voids`;
  - `a_read_region_keeps_serving_while_the_home_is_down_and_the_ledger_answers`;
  - `a_read_region_cut_off_from_the_ledger_refuses_after_ten_seconds`;
  - `a_narrowed_project_answers_region_behind_until_the_replica_applies_it`;
  - `every_access_reducing_write_takes_a_ticket` (a source scan in each crate);
  - the DynamoDB backend against DynamoDB Local in `pnpm test:secrets --docker` (conditional puts
    and ordering; MRSC's strong reads aren't emulated, so that rests on AWS's contract).

  Run `pnpm test:code` and `cargo test -p rolld --test auth`, as access changes require.

**Phase 4: clients.**

- **Touches:**
  - `/v1/info`'s `regions`;
  - `crates/roll-cli` (the login's list, failover, `roll run --fallback` after every region);
  - `packages/secrets`, `sdk/go/secrets`, `sdk/python/roll_secrets`, `sdk/java/secrets`,
    `sdk/dotnet/secrets` and `sdk/ruby/roll_secrets`;
  - the agent, the Lambda extension, the Kubernetes operator and the CSI provider, through the Go
    client.
- **Tests:**
  - `sdk/testdata/region-failover.json` checked in each client's tests against a fake rolld with
    two regions (a 5xx moves, a 403 doesn't, `Min-Seq` is sent back);
  - `roll_run_moves_to_the_next_region_and_never_on_a_refusal` in `roll-cli/tests/secrets.rs`.

**Phase 5: the home's lease and promotion.**

- **Touches:**
  - the `home` item's epoch;
  - the fence in `code_sql`, and `write_unfenced` on the revocation paths;
  - `POST`/`GET /v1/region` (catalogue row, `no-tool.txt`);
  - reconciliation after a promotion.
- **Tests:**
  - `an_old_home_cut_off_from_the_ledger_stops_writing_before_a_new_home_takes_over`
    (`roll-region`, Memory ledger with faults, in the manner of roll-cluster's timing tests);
  - `a_switchover_loses_nothing_and_a_failover_says_what_it_lost` (`nodes.rs`);
  - `every_unfenced_write_is_a_revocation` (source scan);
  - a two-region run in `pnpm test:secrets --docker`: two `postgres:18-alpine` containers with
    real streaming replication, a node on each, a promotion.

  Run `cargo test -p rolld --test auth` and `pnpm test:mcp-sweep` for the new routes.

**Phase 6: roll.sh** (section 6). Deploy only, no product code. The checks are a read in
us-west-2 while us-east-1's nodes are scaled to zero, and a revocation timed from us-east-1 to a
refusal in us-west-2.

**Phase 7 (when asked): logins and leases in a region.**

- **Logins.** A workload identity's login in a read region mints a short grant that lives only in
  that region: at most 15 minutes, stateless, signed by a key the home makes for the region and
  replicates sealed, recorded in the spool. The ledger can deny it (`identity:`, `grant:`).
- **Dynamic credentials** are issued in the region with the lease record spooled first and a
  regional sweeper for their expiry, which is Vault's local leases.

Each comes with its own design and tests. Neither is needed for the goals above, but logins
matter for CI in a long outage (open question 3).

## 6. roll.sh on AWS

- **Home: us-east-1** (the stack that runs today). **First read region: us-west-2.** A second
  stack, as deploy/cloud/README.md's "For a second region" describes, with `ROLL_REGION`,
  `ROLL_HOME_REGION` and `ROLL_REGIONS` set, and its `roll-cluster` table its own.
- **Database: Aurora PostgreSQL Global Database.** The writer is in us-east-1; a secondary
  cluster with one reader is in us-west-2. That means moving the system database off
  PlanetScale, worthwhile on its own for managed switchover.
  - **Connections.** Read-region nodes connect to their own reader only, so the home's connection
    budget, which has failed deploys twice (`53300`, "Deploy status"), doesn't change.
  - **Later.** Once `system:pg` runs on the fleet, its standby in us-west-2 streams from the home
    or replays the WAL it archives to S3 (option D), and Aurora goes.
- **Ledger: one DynamoDB MRSC table, `roll-region`.** Replicas in us-east-1 and us-west-2 and a
  witness in us-east-2, all in the US region set.
- **Spool:** `roll-cloud-data-<account>` in us-west-2, under `secrets/spool/`.
- **Deployment key:** a multi-Region KMS key replicated to us-west-2.
- **The link between regions:** inter-region VPC peering between the two stacks' VPCs. The
  forward goes to the home NLB's internal listener, with TLS and a signed body either way.
- **Names:**
  - `api.roll.sh` stays on the home, so no other product changes.
  - `api.us-west-2.roll.sh` points at us-west-2's NLB and serves only roll secrets (and the
    region's own products later).
  - Clients learn it from `/v1/info` (4.8). Cloudflare load balancing across regions isn't
    needed for this.
- **Alarms in the read region:**
  - `roll-cloud-region-isolated` (any node unfresh for a minute);
  - `roll-cloud-region-behind` (replica past 60 s);
  - `roll-cloud-spool-backlog` (oldest unmerged batch over 5 minutes while the home is up).
- **Cost:**
  - the second stack's floor (three nodes, an NLB);
  - an Aurora reader in us-west-2 and Aurora's writer in place of PlanetScale;
  - replicated write I/O and inter-region transfer;
  - the MRSC table (a few writes a second);
  - the replica KMS key.

  Nothing grows with the number of reads but the spool's PUTs (one per batch, not per read).

## 7. Open questions for the operator

1. **One home for the deployment, or per project?** Recommended: **one for the deployment.**
   Grants, accounts, the issuer, the digest key and key rotation are deployment-wide, and
   per-project homes make sharing and cut-offs cross-region transactions (option E). Serve
   residency with a separate deployment per jurisdiction.
2. **The revocation bound: 10 s?** Recommended: **10 s**, the same as roll-cluster's lease. Lower
   costs more ledger reads (one a second per node already) and refuses more on a slow network.
   Higher lets a stolen token read longer.
3. **Should a home outage stop new workload logins (CI)?** v1 forwards them. Recommended: build
   **phase 7's regional logins** after phases 1–6, because CI is the main reader, and an outage
   longer than a workload grant's hour stops it. Until then, the fallback file and the local
   agent's cache carry running services.
4. **RPO on failover: asynchronous, or held to a bound?** Aurora's `rds.global_db_rpo` (at least
   20 s) stalls every product's commits when the secondary lags, and synchronous replication adds
   an inter-region round trip to every system-database write. Recommended: **asynchronous, with
   manual promotion and reconciliation** (4.7). Revisit if secrets moves to a database of its own.
5. **Customer-managed keys in another region.** Recommended: **accept a list of key ARNs per
   project (multi-Region keys, or one per region)** in phase 6, so a read region asks its own KMS.
   Until then, document that such a project reads in a region only while its key's region
   answers.
6. **Which second region, and EU?** MRSC can't span region sets, so an EU read region of a US home
   can't share the ledger. Recommended: **us-west-2 first.** For EU, a separate EU deployment
   (question 1). An EU read region of the US home would only run phase 1's freshness against the
   home, so its reads would stop 10 s into a US outage, which isn't worth its cost.
7. **Should a read region also serve roll-access's and accounts' reads (token lists, `me`)?**
   Recommended: **no.** Only what secrets' reads need. The dashboard stays on the home.
8. **Read quotas per region or global?** Per region multiplies a token's limit by the number of
   regions. Recommended: **per region.** It's a limit on load, not on access, and a global count
   would put a cross-region write in every read.
