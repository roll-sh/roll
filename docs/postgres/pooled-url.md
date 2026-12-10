# A pooled `DATABASE_URL`: transaction-mode pooling in pg-proxy

Status: phase 2 is built, behind rolld's `ROLL_PG_POOLER` (off by default): pg-proxy pools an
endpoint named `<id>-pooler`, and no connection string names it yet (phase 3). "Built (phase 2)"
says where the code differs from the design below. roll apps' thread builds it ("Decided", 1).

This is docs/apps/README.md's `## Next` item **A pooled `DATABASE_URL`**. roll apps would put
`DATABASE_POOLED_URL` beside `DATABASE_URL` on a Postgres link. The pooling itself belongs to
roll Postgres: pg-proxy (`crates/pg-proxy`) and pg-control (`crates/pg-control`).

## The problem

- A compute runs with `max_connections` 200 (`crates/pg-control/src/compute.rs`,
  `MAX_CONNECTIONS`), whatever its size.
- pg-proxy splices one client connection to one backend for the client's whole life
  (`Proxy::relay`). Every idle connection in an app's pool holds a Postgres backend.
- An autoscaled web service with ten instances, each with a pool of 20, plus its workers and the
  instances a cold start or a rollout adds, reaches 200 in the first week. Postgres then refuses
  logins with `53300 too_many_connections`.
- Most of those backends are idle at any moment. A web request holds a transaction for a few
  milliseconds.

Transaction-mode pooling lets many client connections share a few backends. A client holds a
backend only while it is inside a transaction.

## What others do

| | How it's reached | Mode | Notes |
|---|---|---|---|
| Neon | the endpoint's host with `-pooler` (`ep-x-pooler.…`), same port | transaction (PgBouncer) | up to 10,000 clients; protocol-level prepared statements |
| Supabase (Supavisor) | port 6543 | transaction (6543), session (5432) | pool size follows the compute size |
| Heroku Connection Pooling | `DATABASE_CONNECTION_POOL_URL` | transaction (PgBouncer on the database server) | the pool takes a share of the connection limit |
| Render | pooling since 2026-06 | | |
| Railway | a PgBouncer template: a service of its own with its own URL | transaction | |

roll follows Neon's shape: the same port, a `-pooler` suffix on the endpoint, and the pooler
inside the proxy that already routes and wakes computes. It is not a separate service.

## How a connection works today

This is what the design builds on.

1. A client connects to rolld's Postgres listener directly, or through roll-edge, which ends TLS
   and passes the server name's endpoint (`<id>.pg.<region>.roll.sh`, `roll_edge::hosts`).
2. pg-proxy reads the startup packet. The endpoint comes from `options=endpoint=<id>`
   (`protocol::take_endpoint_option`) or from the host. If both name one, they must agree.
3. It asks the `Router` (pg-control's `ProxyRouter`) three things, in this order:
   - `refuse`: the project's superuser never signs in from outside on the hosted fleet
     (`tenant_superuser` off).
   - `decoy`: a decoy role's login is refused by the proxy itself and reported.
   - `wake`: `Control::ensure_running` starts a suspended compute and returns its loopback
     address.
4. The proxy forwards the startup packet. **Authentication is end to end**: the compute checks
   the password (SCRAM-SHA-256), and the proxy only watches for `BackendKeyData`, so that cancel
   requests can be routed.
5. `Router::connection_opened` and `connection_closed` count connections per endpoint. The
   reconciler (`reconciler::scale`) suspends a compute when that count is 0 and the endpoint has
   been idle for `suspend_timeout_s` (300 by default).

Credentials come from two places:

- A branch's own role, named as the branch, owns the app's database (`app_connection_uri`).
  pg-control keeps its password (`branches.app_password`), because rolld logs in as it
  (`SqlAs::App`, `SqlAs::AppOwner`).
- Roles that roll secrets issues (`role_url`, the link's suggested `managed` mode) are made with
  a SCRAM verifier through the query route. Nothing in roll keeps their passwords. Only the
  compute's `pg_authid` has their verifiers.

roll's own SQL never goes through the proxy. `Control::query_session` connects to the compute's
loopback port directly, as the superuser for `SqlAs::Internal`, with `roles::catalog_only` at
connect and `roles::NO_TRIGGERS` first.

## Decisions

### 1. The pooled endpoint: a `-pooler` suffix, on the same port

- **With a domain:** `postgres://<role>:<password>@<endpoint>-pooler.pg.<region>.roll.sh:5432/main?sslmode=require`.
- **Without one (local, single node):** `postgres://<role>:<password>@<host>:<port>/main?options=endpoint%3D<endpoint>-pooler&sslmode=disable`.

The only difference from the direct URL is `-pooler` after the endpoint id. The role, password,
database and port stay the same.

Why this shape:

- Endpoint ids use only lowercase letters, digits and `_` (`ids::new_id`), so `-pooler` is never
  part of an id.
- `<endpoint>-pooler` is one DNS label, so the existing `*.pg.<region>.roll.sh` certificate and
  DNS record already cover it. roll-edge passes the label to the proxy unchanged
  (`Host::Pg(label)`).
- Only one port is open at the edge. A second port means a new NLB listener, a new firewall
  rule, and clients that can reach 5432 but not 6543.
- rolld's `roll_database` (`crates/rolld/src/apps.rs`) recognises a roll database by its port.
  With the same port, it only has to strip the suffix.

pg-proxy strips the suffix in one place, before the "host names X but options name Y" check. So
`ep_a-pooler` in the host and `ep_a` in options is still the same endpoint, and the connection is
pooled if either one says `-pooler`. `take_endpoint_option` stays as it is, and a new
`protocol::pooled(endpoint) -> (id, bool)` splits the suffix off. rolld's `roll_database` calls
the same function, so both always agree on what a URL means.

The pooled listener is not a separate listener. It is a mode of the same `serve_connection`,
chosen per connection.

### 2. Authenticate at the proxy; the backend login reuses the client's SCRAM key

Transaction pooling means a backend is opened before (or without) any particular client. The
proxy has to check the client itself, and then log into the compute as the same role.

**Client side.** pg-proxy runs the SCRAM-SHA-256 server exchange with the client. It checks the
client against the role's verifier as the compute stores it:

- On each pooled login, the proxy asks a new `Router::role_secret(endpoint, role)`. pg-control
  answers with one indexed read of `pg_authid`: `rolpassword`, `rolcanlogin`, `rolvaliduntil`,
  `rolsuper` and `rolreplication`.
- The answer is never cached, the same as grants and tokens. A rotation, `NOLOGIN`, a dropped
  role or a passed `VALID UNTIL` takes effect at the next login.
- That read is roll's own SQL as the project's superuser. It runs on pg-control's own internal
  session (`SqlAs::Internal`: `catalog_only` at connect, `NO_TRIGGERS` first). It never runs on a
  client's pooled backend, and never through the proxy (see "Security").
- A role that doesn't exist, can't log in, has expired, or has no SCRAM verifier (an old MD5 one)
  gets the same `28P01 password authentication failed for user "<role>"` that Postgres sends.
  The proxy runs the exchange to the end with a salt derived from the role's name and a secret of
  its own, as Postgres's mock authentication does, so a reply never says whether a role exists. A role with an MD5 password gets a hint in the server log
  only. Roles that roll makes always have SCRAM verifiers (`roles::scram_verifier`).

**Backend side.** SCRAM lets the server work out the client's `ClientKey` from a valid proof:
`ClientKey = ClientProof XOR HMAC(StoredKey, AuthMessage)`. With the `ClientKey`, the proxy can
complete a SCRAM login to the compute as the same role. It uses the same salt and iteration
count, because the verifier it checked against is the compute's own. PgBouncer does the same
with SCRAM secrets from `auth_query`.

- No password is stored anywhere new. This works the same for a branch's role and for roles
  that roll secrets issued, whose passwords roll never kept.
- The compute still checks every backend login itself (`pg_hba.conf`, `rolconnlimit`,
  `VALID UNTIL`). The proxy can't open a backend the compute wouldn't accept.
- The first login to a pool opens a backend at once, so a password the proxy accepted but the
  compute rejects fails at login, not at the first query.
- A pool keeps the `ClientKey` of the most recent client login in memory. It is never logged,
  never in a `Debug` output, and dropped when the pool has no clients left.
- Channel binding (`SCRAM-SHA-256-PLUS`) isn't offered, as today: TLS ends at the edge
  ("Open questions", 8).

**Rotation.** Today, after a rotation, sessions opened with the old password stay until
`Control::end_app_sessions` ends them (roll apps' rotation calls it once nothing runs with the old
password). With pooling, killing backends isn't enough. A client that logged in with the old
password would just get a new backend. So:

- Each pooled client remembers which verifier it logged in against, and when.
- `end_app_sessions` also calls a new `Proxy::end_clients(endpoint, role, logged_in_before)`. It
  closes those clients with `57P01 terminating connection due to administrator command`, as
  `pg_terminate_backend` would. Its counts are added to the answer's `ended`.
- A new login with the new password makes that `ClientKey` the pool's key. Backends opened with
  the old key are the same role's sessions and stay in use.

**The pool key is (endpoint, role, database).** A backend belongs to exactly one key for its
whole life. It is logged in as that role, to that database, on that endpoint's compute.

### 3. Transaction mode, read from ReadyForQuery

- A client gets a backend when it sends a message that needs one: `Query`, `Parse`, `Bind`,
  `Describe`, `Execute`, `Close`, `FunctionCall`, or `Sync` with nothing before it. `Flush` and
  `Terminate` don't.
- The proxy hands the backend back only when the backend's `ReadyForQuery` status byte is `I`
  (idle) and every `Sync` and `Query` the client sent has had its `ReadyForQuery`. That second
  condition matters for pipelining (libpq pipeline mode, pgx batches, JDBC batches). The proxy
  counts outstanding `Sync`s and `Query`s, and only reads the type byte and length of each
  message to do so.
- `T` (in a transaction) and `E` (a failed transaction) keep the backend until the client's
  `COMMIT` or `ROLLBACK` brings it back to `I`.
- `COPY` keeps the backend until the copy ends and `ReadyForQuery` follows. `COPY` inside a
  transaction works as it does directly.
- The proxy reads only message headers, as it does today. It never parses SQL. The exceptions
  are the backend's own reports: `ReadyForQuery`'s status byte, `CommandComplete`'s tag,
  `ParameterStatus`, and `BackendKeyData`.

### 4. Reset on release: `DISCARD ALL`

- On release, the proxy sends `DISCARD ALL` on the backend as a simple query. The backend goes
  back to the idle list only after the `ReadyForQuery (I)` that follows it.
- The client doesn't wait for this. It already has its `ReadyForQuery`.
- `DISCARD ALL` closes cursors, resets every setting (custom `app.*` ones included) to the
  session's defaults, goes back to the login role (`SET SESSION AUTHORIZATION DEFAULT`, which also
  undoes `SET ROLE`), runs `UNLISTEN *`, releases advisory locks, drops temporary tables, and
  deallocates prepared statements and cached plans.
- A backend whose reset fails, that doesn't return to `I`, that was sent a cancel ("Cancel
  requests", below), or that breaks protocol is closed. It never goes back to the pool.
- `DISCARD ALL` runs as the client's role, never as a superuser. No event trigger fires for it,
  because it isn't DDL. It names no function or relation, so a `search_path` can't redirect it.

### 5. Session state on the pooled URL

A backend swap loses session state. For each kind, there are three possible answers:
**supported** (the proxy carries it over), **refused** (the proxy stops it, with a clear error),
or **unsupported** (documented: it works inside a transaction, and `DISCARD ALL` clears it
afterwards). Silent loss isn't one of them (the pg-engine coordinator's review of #2174): what a
transaction leaves behind is **refused**. After a transaction that could have left some (a
command tag or its statement text says so), before the reset, the proxy asks the backend what
session state is left (one catalog query as the client's own role, every name `pg_catalog`'s),
and if there is any, the client's next message is answered with `FATAL 0A000` naming what it
lost and pointing at `DATABASE_URL`. Its next transaction waits for that answer, so nothing ever
runs without the state it set. ("Built (phase 2)" has the trigger, the cost and what it can't
catch.)

| State | Answer | Why |
|---|---|---|
| Protocol-level named prepared statements (`Parse` with a name) | **supported** | tracked per client (name → text and parameter types) and prepared again, lazily, on whatever backend the client gets (below) |
| The reported settings: `application_name`, `client_encoding`, `DateStyle`, `IntervalStyle`, `TimeZone`, `standard_conforming_strings` | **supported** | the backend sends a `ParameterStatus` when one changes, so the proxy keeps the client's value and sets it on each backend the client gets, and tells the client what that backend then reports; JDBC and others send several of these at startup |
| Session-level `SET` / `set_config(…, false)` of any other setting, `SET ROLE` | **refused** after the transaction | `SET LOCAL`, `set_config(…, true)` and `SET LOCAL ROLE` work inside a transaction; `ALTER ROLE … SET` / `ALTER DATABASE … SET` apply to every backend at login |
| Session advisory locks (`pg_advisory_lock`) | **refused** after the transaction | `pg_advisory_xact_lock` works; this is why migrations keep the direct URL |
| Temporary tables | **refused** after the transaction | `CREATE TEMP TABLE … ON COMMIT DROP` inside a transaction works |
| `WITH HOLD` cursors | **refused** after the transaction | cursors without `WITH HOLD` live inside their transaction anyway |
| SQL-level `PREPARE` | **refused** after the transaction | protocol-level statements are supported |
| `LISTEN` | **refused** | its notifications would silently stop arriving; the proxy sees the backend's `LISTEN` tag and closes the client with `0A000 LISTEN isn't supported on the pooled URL: use DATABASE_URL` |
| `options=-c …` at startup, or startup parameters outside the reported set | **refused** at login | a backend is shared by clients with different startup settings; the error names `ALTER ROLE … SET` and the direct URL |
| Replication connections (`replication=…`) | **refused** at login | not a pooled kind of connection |
| Custom settings no extension defines (`app.tenant_id`) | unsupported | Postgres lists them in no view a session can read, so they're reset unannounced; row-level security policies that read one with `current_setting(…, true)` fail closed; use `SET LOCAL` or `set_config(…, true)` |

The reported settings are the one exception to "`SET` doesn't outlive its transaction". They are reported
by the backend itself, so the proxy follows them without parsing anything. PgBouncer does the
same for this set ("Open questions", 3).

**Prepared statements**, as PgBouncer 1.21+ and Supavisor do it:

- The proxy keeps a map per client: the client's statement name → (query text, parameter types).
- On each backend, it keeps the set of statements prepared there under the proxy's own names
  (`roll_<n>`, a counter per backend, so two clients' `s0` never collide).
- A client's named `Parse` is recorded. If the backend already has an identical statement, the
  proxy answers `ParseComplete` itself. Otherwise it forwards the `Parse` under the proxy's name.
- `Bind`, `Describe` (statement) and `Close` (statement) are rewritten to the proxy's name. If
  the client's current backend doesn't have that statement yet, the proxy sends a `Parse` first,
  in the same pipeline, and swallows its `ParseComplete`. This adds no round trip.
- If that injected `Parse` fails (the table was dropped since), the client gets the error where
  its `BindComplete` would have been, which is the error Postgres would give directly.
- A client's `Close` of a statement is answered by the proxy (`CloseComplete`), and the entry
  leaves the client's map.
- The unnamed statement and unnamed portals pass through unchanged. They live inside one
  pipeline, before its `Sync`.
- `DISCARD ALL` empties the backend's set. A `DEALLOCATE` tag from the client's own SQL also
  empties it, so the next use prepares the statement again.
- Limits: each client may hold at most 1,000 named statements, and what it keeps is charged to its
  connection's ledger and the endpoint's budget ("Built (phase 2)", invariant A; the design said
  4 MiB a client). A `Parse` past either gets `54000 program_limit_exceeded`. Message bodies are read up to the
  length the frame says, bounded by the bytes actually received, as `read_message` does today.
  No allocation is sized from a count a client sent.

`DISCARD ALL` on every release means an app that prepares statements sends a `Parse` again in
each transaction. That costs planning, not a round trip. "Open questions", 2 asks whether to
measure a reset that keeps the proxy's statements.

### 6. Cancel requests

- Each pooled client gets its own `BackendKeyData` from the proxy at login. Its process id and
  secret are random, and the secret is 32 bytes when the client speaks protocol 3.2.
- A cancel with that key is forwarded, with the backend's real key, to whatever backend the
  client holds at that moment. If the client holds none, the cancel is dropped, as Postgres drops
  an unknown key.
- A cancel could still reach Postgres after the client's query ended, while the backend is
  already serving someone else. To prevent that, **a backend that was sent a cancel is closed on
  release, never pooled**. This costs one backend open per cancel, which is rare.
- Backends are opened with protocol 3.0. A client asking for 3.2 gets `NegotiateProtocolVersion`
  back with 3.0, which libpq 18 accepts. `_pq_.` options are declined the same way.

### 7. Pool sizing

With `max_connections` 200 per compute:

| Share | Connections | Who |
|---|---|---|
| `superuser_reserved_connections` | 3 | Postgres's default; roll's own sessions log in as the superuser and can use these |
| Pooled backends, all pools of the endpoint together | up to 100 | the endpoint's pooled cap (`pool_size`, default 100) |
| Direct connections | the rest (97+) | `DATABASE_URL`, migrations, data copies, `psql`, roll's own sessions |

- One endpoint usually has one pool, the branch role's on `main`. The cap is shared by all of the
  endpoint's pools.
- A pool grows only when a client needs a backend and none is idle. It never opens backends
  ahead of time.
- Idle backends close after 60 s (`server_idle_timeout`), so a quiet app gives its connections
  back, and its compute can suspend (section 9).
- When the endpoint is at its cap and a client of another pool is waiting, the proxy closes an
  idle backend of the largest pool to make room, as PgBouncer does.
- If a backend login fails with `53300` (direct clients took the rest), the proxy treats it as a
  full pool. The client waits (section 8) and the proxy tries again when a backend is released,
  or once a second.
- Each pooled backend sets `idle_in_transaction_session_timeout=60s` in its startup packet. A
  client that stalls inside a transaction would otherwise hold a backend away from everyone.
  It's a startup value, so `DISCARD ALL` keeps it. Postgres ends that session with `25P03`, the
  proxy passes the error on and closes the client, and the pool opens a new backend.
- `pool_size` is an endpoint setting, as `suspend_timeout_s` is: from 1 to `max_connections`
  minus 3 minus 20, which keeps 20 for direct connections and roll.

### 8. Queueing and timeouts when the pool is full

- Clients waiting for a backend wait in FIFO order per pool.
- A waiting client is given up on after 30 s (`query_wait_timeout`). It gets
  `53300 the pooled URL's connections were all busy for 30s` and its connection is closed, as
  PgBouncer does. Drivers treat that as a lost connection and reconnect.
- That wait includes a compute's wake. An ordinary cold start takes a fraction of that.
  `READY_TIMEOUT` (90 s) is only its ceiling. A start that needs recovery can take longer, and
  its waiters time out while later ones wait for a running compute.
- Pooled client connections per endpoint are capped at 10,000 (`max_client_conn`). Past that, a
  login gets `53300 too many connections to the pooled URL`. Each idle client costs only its
  socket, its statement map and its reported settings.
- A client with no backend has no idle timeout by default. App pools keep connections for hours,
  and they cost almost nothing here.

### 9. Wake, suspend and scale to zero

- **Backends count, clients don't.** `connection_opened` and `connection_closed` are called per
  backend, not per pooled client. A connected but idle app lets its compute suspend: its idle
  backends close after 60 s, and the reconciler suspends `suspend_timeout_s` later, as it does
  for a direct client that disconnected.
- **The next transaction wakes the compute.** A client that needs a backend when the pool has
  none calls `Router::wake`. That's `ensure_running`, under the endpoint's lock, so one start
  serves every waiter. The client's connection to the proxy survives the suspend. It never sees
  a dropped connection, only the cold start's latency on its next transaction.
- **A direct connection is the opposite.** It keeps the compute awake, and a suspend would drop
  it. An endpoint that should never sleep keeps `suspend_timeout_s` 0, as today.
- **Races.** A suspend can land between `wake` and the backend's connect. A connect that fails
  is tried once more through `wake`, as one call. The direct path has the same race today.
- **A compute that restarts or crashes** (restart, restore, crash): its backends' sockets break.
  A client inside a transaction gets the error and loses the transaction, as it would directly.
  Idle clients don't notice. The pool remembers the address `wake` returned, and a different
  address empties the pool.
- **Live resize** (the autoscaler, `Control::resize`) keeps sessions today, and it keeps backends
  too. Nothing changes.
- **Replicas** are endpoints, so `<replica>-pooler` pools a read replica. Postgres allows
  `DISCARD` on a hot standby, and e2e test 1 checks it on a replica.
- **On the fleet** (`pg:endpoint:<id>`, docs/cloud/README.md), the pool lives with the compute,
  in the pg-proxy of the node that holds the endpoint's lease. Other nodes pass the client's
  connection there, as they do for direct connections. A lease that moves takes the compute with
  it, so the old node's pool closes its clients with `57P01`, and the clients reconnect.

### 10. Branches

- Each branch has its own primary endpoint, so its own pooled URL and its own pools. A
  branch's role is named as the branch, so a branch's pool can never serve another branch's
  clients. The pool key also includes the endpoint.
- A reset, restore or `pending_recovery` start replaces the compute. The pool sees a new address
  and starts empty.
- A deleted branch's endpoint makes `wake` return `NotFound`. Its pools close their clients with
  `3D000`, as a direct login gets today.
- A branch evicted to object storage is a suspended one. The next transaction wakes it.
- roll previews writes a preview's branch values as the preview environment's own keys. It
  writes `DATABASE_POOLED_URL` from the branch's pooled URL beside `DATABASE_URL`.
- A `data: "branch"` environment gets its branches' credentials from `env_branches`. It gets the
  pooled URL from the same place.

### 11. Metrics and limits

Per endpoint and per pool, exported with rolld's EMF metrics (`crates/rolld/src/logs.rs`) and in
the endpoint's answer (`GET /v1/endpoints/{id}`, a `pool` object):

- client connections (total, waiting, holding a backend);
- backends (in use, idle, resetting, opening), against `pool_size`;
- wait time for a backend (p50 and p99) and the number of 30 s timeouts;
- transactions handed out per second;
- statements prepared again on a new backend;
- backends closed instead of pooled, by reason (failed reset, cancel, protocol);
- refusals by reason (`LISTEN`, startup option, superuser, client cap, statement cap).

Logs and metrics never carry SQL text, a role's password or verifier, a `ClientKey`, or a
cancel key, only route patterns and counts.

The limits, all per endpoint:

| Limit | Default | Setting |
|---|---|---|
| Pooled backends, every pool together | 100 | `pool_size` |
| Pooled client connections | 10,000 | rolld flag |
| Wait for a backend | 30 s | rolld flag |
| Idle backend kept | 60 s | rolld flag |
| Idle inside a transaction | 60 s | rolld flag |
| Named statements per client | 1,000 | rolld flag |
| Bytes in rolld per client (statements may keep half) | 32 MiB | rolld flag |
| A named statement's text | 16 MiB | fixed |
| Bytes in rolld per endpoint (statements may keep three quarters) | 128 MiB | rolld flag |

`pool_size` on `PATCH /v1/endpoints/{id}` is a body field on a route that has an MCP tool
(`postgres_update_endpoint`), so it joins that tool's arguments (`crates/roll-mcp/src/tools.rs`). The `pool` object in the answer is a read of the
existing route, so `roll-access/src/catalog.rs` doesn't change.

### 12. Security

**No backend crosses tenants, endpoints or roles.**

- A backend is opened to one endpoint's compute, which belongs to one project, and is logged in
  as one role to one database. It's filed under that key and never moves.
- A client is handed only a backend of the key it authenticated for.
- Before the next client of the same key gets the backend, `DISCARD ALL` has finished and
  returned `I`. A backend that fails any of that is closed.
- Two clients of the same role are the same tenant, with the same rights. What one can leave
  behind is only session state, and `DISCARD ALL` clears it. That includes custom settings that
  row-level security policies read: an app that sets `app.tenant_id` at session level gets it
  cleared after each transaction, so such policies fail closed. The guide says to use
  `SET LOCAL` or `set_config(…, true)`.

**roll's own SQL never runs on a client's pooled backend, and a pooled backend is never roll's.**

- Nothing in roll connects through the pooled URL. `query_session`, the reconciler, link SQL,
  data copies and the auth read all keep connecting to the compute's loopback port with their own
  sessions, as AGENTS.md requires: `SqlAs::Internal` with `catalog_only` at connect and
  `NO_TRIGGERS` first.
- The pooled URL always refuses the project's superuser, even with `tenant_superuser` on, and
  every role with `rolsuper` or `rolreplication`. So no pooled backend is ever a superuser
  session, and a superuser's `ClientKey` is never held in memory.
- The only statements the proxy itself sends on a pooled backend are `DISCARD ALL`, the
  client's own `Parse` sent again, `SET` of the reported settings with the client's values,
  quoted as literals, and the session-state check before the reset (section 5). The check names
  only `pg_catalog`'s views and functions, qualified; the others name none, so the database
  owner's `search_path` can't redirect them. They run as the client's own role, so a client can
  at most deceive the check about its own session.
- The auth read (`role_secret`) is roll's own SQL as the superuser. It goes through
  pg-control's internal session, with only the catalog's names and no triggers. It returns no
  more than the five columns of one role.

**Other checks stay as they are.**

- `refuse` and `decoy` run before anything else, as today, so decoys are refused and reported on
  the pooled URL too.
- The edge still requires TLS.
- The compute still checks every backend login (`pg_hba.conf`).
- Message lengths are bounded by the bytes received, and per-client state is capped (section 5).

### 13. roll secrets and roll apps

**roll secrets' Postgres provider** (`crates/rolld/src/secrets.rs`, `impl LinkProvider for
Postgres`) gains a live field:

```rust
live("pooled_url", "Pooled connection string", true, "DATABASE_POOLED_URL"),
```

- It is the branch role's `url` with the endpoint's `-pooler` form, read from a new
  `app_pooled_connection_uri` beside `app_connection_uri` in pg-control's branch answers. It's
  read the same way: no role is made for a plain read, and rotation is the `url`'s, because it's
  the same role and password.
- `issued` roles get `role_pooled_url` beside `role_url` (`role_url` builds it from the pooled
  base). A role made for a link works on the pooled URL with no extra step, because the proxy
  reads its verifier from the compute.
- `host`, `port`, `user`, `password` and `database` are unchanged. There are no pooled parts.
- docs/secrets.md's Postgres section lists the new fields. `pnpm test:secrets` covers them.

**roll apps' link** writes `DATABASE_POOLED_URL` beside `DATABASE_URL`:

- `link_field` maps `(Postgres, "DATABASE_POOLED_URL")` to `pooled_url`. `link_plan` writes both
  names into the environment's folder, as live linked keys with the link's prefix
  (docs/apps/links-in-secrets.md, decision 1). A link with prefix `ANALYTICS_` writes
  `ANALYTICS_DATABASE_POOLED_URL`.
- rolld's `link_vars` for Postgres returns both. `pg_parts` still derives `PG*` from
  `DATABASE_URL` only, so `PGHOST` and friends stay direct.
- **`DATABASE_URL` stays direct.** Existing apps change nothing. An app opts in by reading
  `DATABASE_POOLED_URL` in its web and worker processes. This is the same split as Prisma's
  `url` and `directUrl`, and the guide shows it for Prisma, Rails, Django and Drizzle.
- **Data copies and migrations keep the direct URL.**
  - `data copy`, `--follow` and `data_follow`'s switch read and write `DATABASE_URL`.
  - The pre-deploy command is where migrations run. It gets both variables, and the guide says
    migrations use `DATABASE_URL`, because migration tools take session advisory locks and use
    session state.
  - `roll_database` strips `-pooler`, so `data_follow` still sees a pooled URL as "this database
    already" (`crates/apps-control/src/data_follow.rs`).
- docs/apps/http-api.md, `apps-api.ts` and `roll-cli/src/apps.rs` list the new variable where
  they list a link's variables. The dashboard's link card shows it under `DATABASE_URL`.

## Test plan

### e2e, `crates/pg-control/tests/e2e.rs`

These run in Docker through `pnpm test:pg`. There is one test per flow, following "Lean, fast
tests". Each starts the harness's proxy in pooled mode with small limits (`pool_size` 2, a 2 s
wait) so the swaps happen.

1. `pooled_url_shares_backends`:
   - 300 clients on one endpoint each run transactions at once. With 200 direct clients, the
     same run gets `53300`. All pooled ones succeed, and `pg_stat_activity` never shows more
     than `pool_size` backends for the role.
   - Simple and extended protocol, `COPY` in and out inside a transaction, and a large result
     all go through.
   - A 10 MiB result read a row a second isn't cut, and what the proxy buffers of answers for it
     stays under 256 KiB throughout.
   - A cancel reaches the right query, and the cancelled backend isn't reused.
   - A read replica's `-pooler` URL works the same, `DISCARD ALL` included.
2. `pooled_prepared_statements_follow_the_client`:
   - Two clients both prepare `s0` with different text (tokio-postgres names statements `s0`,
     `s1`…). With `pool_size` 1, they alternate hundreds of executions, and each gets its own
     results.
   - A statement prepared in one transaction runs in the next, on another backend.
   - `Close`, then preparing the same name again, works.
   - SQL `DEALLOCATE ALL` in the middle of a transaction drops the client's statements: the next
     `Bind` of one gets `26000`, as directly.
   - SQL `DEALLOCATE` of one statement by its own name (psycopg 3's eviction), in a transaction and
     out of one: gone, as directly.
   - An unnamed statement prepared under one `search_path` and bound after its transaction ended,
     under another, answers as a direct session does; a simple query drops it.
   - A 64 KiB named statement sent at full speed with one 20 s pause in the middle isn't cut.
   - The 1,001st named statement gets `54000`.
3. `pooled_backend_held_until_idle`:
   - With `pool_size` 1, client A runs `BEGIN; INSERT` (`T`), and client B waits.
   - A's failing statement (`E`) keeps the backend until A's `ROLLBACK`.
   - A's `COMMIT` lets B in.
   - B's wait past 2 s gets `53300`.
   - A pipeline with two `Sync`s in flight isn't released between them.
4. `pooled_session_state_is_reset`:
   - With `pool_size` 1, client A sets `search_path`, `app.tenant_id` and `ROLE`, creates a temp
     table, takes `pg_advisory_lock`, and declares a `WITH HOLD` cursor. Client B, on the same
     backend, sees none of it, and the lock is free.
   - A's `SET TimeZone` survives A's next transaction on another backend.
   - `LISTEN` closes A with `0A000`.
   - `options=-c search_path=x` is refused at login.
5. `pooled_url_lets_the_compute_sleep`:
   - A pooled client stays connected, and the compute suspends after its idle backends close.
   - The client's next query wakes the compute, on the same client connection, with the data
     intact.
   - The same check on a restore: the pool starts empty, and the idle client doesn't notice.
6. `pooled_url_logins`:
   - A wrong password gets `28P01`, and so does an unknown role, with the same answer.
   - The superuser is refused, and a decoy is refused and reported.
   - An issued role (`VALID UNTIL`) logs in, and is refused once expired.
   - After `rotate_app_role`, the old password is refused at login, and `end_app_sessions`
     closes old pooled clients but not new ones.
   - Two projects' pooled clients never share a backend: each query's `system_identifier`
     matches its own endpoint.

### Unit tests, `crates/pg-proxy`

These are fast, with no Docker, using the message state machine over byte buffers:

- `ReadyForQuery` status and outstanding `Sync` counting;
- statement renaming and the injected `Parse`;
- `ParameterStatus` tracking;
- the `-pooler` split;
- SCRAM `ClientKey` recovery against a verifier from `roles::scram_verifier`.

### Elsewhere

- roll secrets' `pooled_url` resolve: `crates/rolld/tests/secrets.rs` (`pnpm test:secrets`).
- The apps link writes `DATABASE_POOLED_URL`, and data copy reads `DATABASE_URL`:
  `apps-control/tests/api.rs` (`pnpm test:apps`).
- `pool_size` in the MCP tool: `pnpm test:mcp-sweep`.

## Phases

1. **This PR:** the design.
2. **Pooling in pg-proxy**, behind a rolld flag (`ROLL_PG_POOLER`, off by default). Built:
   - the `-pooler` split;
   - proxy-side SCRAM with `ClientKey` reuse, and `Router::role_secret`;
   - transaction mode, `DISCARD ALL`, prepared statements, reported settings, cancel;
   - the fixed default limits;
   - `Proxy::end_clients` from `end_app_sessions`;
   - e2e tests 1–6 and the unit tests.

   No URL is handed out yet.
3. **Hand it out:**
   - `pooled_connection_uri` and `app_pooled_connection_uri` in pg-control's answers;
   - roll-edge and `roll_database` recognise the suffix;
   - roll secrets' `pooled_url` and `role_pooled_url`;
   - roll apps' `DATABASE_POOLED_URL`, and previews' and `env_branches`' pooled values;
   - the dashboard shows the pooled URL beside the direct one;
   - the guide (when to use which URL, and the session-state table).

   The flag goes on by default.
4. **Tune:**
   - `pool_size` as an endpoint setting, and the metrics in the endpoint's answer and the
     dashboard;
   - whether `max_connections` and `pool_size` should follow compute size ("Decided", 5).

roll apps' README item stays waiting until phase 3 lands.

## Built (phase 2)

The code: `crates/pg-proxy/src/{scram,pool,relay,pooled}.rs`; pg-control's `Control::role_secret`,
`end_app_sessions` and `roles::app_verifier`; rolld's `ROLL_PG_POOLER`. Where it differs from the
design above, for the pg-engine coordinator's review of what clients see (its answers on #2174
are folded in).

Two invariants hold by construction (the fourth review of #2174 asked for them, after three
rounds of patching cases each opened another; they're also at the top of `relay.rs`):

- **A: one ledger per connection.** Every byte the proxy keeps for a client is charged to its
  connection's ledger and so to the endpoint's budget: its buffers both ways and its held
  backend's; the answers it's owed; its statements' names and texts with a fixed 192 bytes each
  (the unnamed one's too, and the backend's copies); the statement maps' capacity; the reported
  settings it was told. A buffer is counted by what it has allocated: after bytes are taken from
  its front, the space they took is taken back in place, or what's left is copied to a buffer of
  its own (an emptied buffer was counted as nothing, review 7). What's freed is given back: a
  `Close` (a client's `Close` of the last name for a text closes the backend's copy too), a
  `DEALLOCATE`, a backend's statements dropped at the reset, a buffer or map that a large message
  or many statements grew, shrunk back once little is left in it.
  - **The budget is shared out** (review 8), so no one use takes another's room. Reads, statements
    copied to prepare again and kept statements together take at most three quarters of it, kept
    statements at most half. Whole messages being admitted take the last quarter, which nothing
    else takes, and no role more than half of that: one tenant's slow statements leave room for
    another role's. A connection has one message being read whole at a time.
  - **Answers have a cap of their own, outside the budget** (the pg-engine coordinator's choice,
    review 8). What a connection buffers of answers for its client (its output, its backend's
    input) is at most 256 KiB as allocated: the backend is read no further once 32 KiB wait for
    the client, but for the message in progress (at most 64 KiB). The proxy's own answers with no
    backend held (`ReadyForQuery` for a `Sync`, an error, `CloseComplete`, a `DEALLOCATE`'s) count
    under the same cap, and at it the client is read no further, so it makes no more. They're
    counted apart, endpoint-wide (`Pooler::answers`), and take none of the budget: an endpoint's
    answers are at most its connections times 256 KiB, and slow readers can't fill the budget
    others need. A client that reads slowly, or not at all, holds back its own backend through TCP,
    exactly as a direct session holds back its Postgres, and isn't cut for it, holding a backend or
    not (tokio-postgres' `query_raw` streaming, a consumer doing slow work per row). E2e test 1
    reads a 10 MiB result a row a second and checks the proxy's buffered answers stay under the
    cap throughout.
  - A client's read reserves its room first: 16 KiB, or 512 bytes when nothing is in flight (or
    when, with no backend, it has answers it hasn't taken), so an idle client holds about 3 KiB
    (10,000 of them, the most an endpoint takes, about 30 MiB of its 128 MiB). The 512-byte read of
    an idle client is never held back, so it can always send its next message's head. With no room
    the proxy stops reading the client and looks again every 50 ms (another connection may give
    some back); it never ends a client with no backend for being busy, its idle limit doesn't run
    meanwhile, and it starts over when the proxy reads again (it's the proxy that waited). A client
    holding a backend (in a transaction, or mid-pipeline) isn't stalled for room: its reads are
    within its own cap and counted past the budget when that's full, as a backend's are, its
    buffers bounding them.
  - A statement, named or unnamed, is read whole and kept, to prepare again on another backend. It's
    kept before a backend is asked for: one that waits for room holds none, and runs no timer
    (review 8). One over 32 KiB is admitted with its whole room from the admissions' quarter,
    nothing more of it read until then; it's then read into a buffer of exactly its size, kept so
    until it's in. **The statement floor:** an admitted message must arrive at 32 KiB a minute or
    more, measured across the message (its idle limit starts over only once 32 KiB more of it has
    come, whatever the reads; the pg-engine coordinator's condition), so a short stall in a fast
    sender (a 20 s pause in a 64 KiB statement, e2e test 2) isn't cut, and a trickle can't hold
    room others wait for. One that falls under it is ended with an `08P01` error naming the rate,
    before the close. **A smaller message partly arrived** (under 32 KiB, not admitted) has a floor
    too, measured the same way: a quarter of it a minute, so the coordinator's 1 KiB-every-5-s
    sender of a 24 KiB statement isn't cut, and one a byte a minute is (review 9: about 3,100 of
    them held the reads' share for good). With no backend it reads no more than it still needs,
    and answers it takes slowly don't start its clock over. A statement that couldn't be admitted
    within its role's part (an eighth of the budget) is refused by its size, before it's read. A statement over 16 MiB, or that can never fit beside what the connection
    keeps, is refused before any of it is read: `ERROR 54000` naming its size, or `FATAL` inside a
    transaction (an unnamed one that large passes through, kept nowhere; a later `Bind` of it on
    another backend gets `54000` naming the limit). Every other message (`Query`, `Bind` with its
    parameters, `CopyData`) passes through to the held backend in pieces, under backpressure,
    whatever its size.
  - Kept statements may hold half a connection's 32 MiB (and 1,000 of them) and half the endpoint's
    budget; past that a statement gets `54000` (an `ERROR` with no backend held, `FATAL` with one:
    in a transaction, and mid-pipeline outside one too, as pgx's `SendBatch` and psycopg's pipeline
    mode hold a backend). With the budget's three quarters full of what's in flight, a statement
    waits for room instead. **A statement's text is stored once per endpoint**, however many
    connections keep it, and charged to the endpoint's half once; each connection pays its name and
    192 bytes (review 9: drivers' warm caches, the same statements in every connection of an app,
    filled the half at about 145 ordinary connections, or 30 PgJDBC/Hibernate ones). A connection's
    own half counts its whole statements. Unique texts still fill the endpoint's half: that's the
    tenant's own endpoint.
  - A statement prepared again on another backend is copied there one at a time (Postgres takes
    one before the next is made), its room reserved: its text is counted once as kept and once as
    the copy, not again for the `Parse` awaiting its answer (counted three times before review 7).
    A pending `Parse` whose text the client has since closed is counted until it's answered. The
    copy a fresh backend needs for the client's first `Bind` or `Describe` is reserved **before** a
    backend is asked for, as a statement is kept before: one that waits for room holds none, and a
    backend is never released before anything was sent to it (review 9: with the reads' share
    full, a backend went back unused, a reset each time, and came again at once).
  - A backend's read is never held back by the ledger, only by the answers' cap: only its answers
    drain what the client is owed, so holding them back could wait forever (a pgx or psycopg batch
    of thousands of `Execute`s). A held client's own reads, counted past the budget when it's
    full, are at most about 96 KiB a held backend, 100 of them: about 10 MiB.
  - **A connection's own costs are counted apart**, with its answers (`Pooler::answers`): its
    reported settings and an idle client's 512-byte read, about 2 KiB each, take none of the reads'
    share (review 9: 10,000 idle clients took 18 MiB of it). The proxy's own errors quote at most 63
    bytes of a statement's name, as Postgres keeps (`NAMEDATALEN`), so an answer is small.
  - So an endpoint's connections hold at most its budget (128 MiB), plus 256 KiB of answers a
    connection, plus about 10 MiB of held clients' reads, plus a few KiB of fixed structure each.
    A connection's cap (`connection_bytes`) must be at most a quarter of its endpoint's budget
    (`endpoint_bytes`), or its largest statements couldn't be admitted: the pooler checks it at
    start.
    The budget is per endpoint: an endpoint's clients can't take another endpoint's. A tenant has
    one endpoint per branch and one per read replica, and nothing in phase 2 bounds the node as a
    whole (a node-wide budget is a follow-up).
- **B: no wait without a timer.** A held backend waits under the proxy's idle limit (60 s with no
  bytes moving: the client's either way, or Postgres taking what it was sent, review 7) in every
  state but one: an answer Postgres is known to owe (a `Sync`, a `Query`, or an `Execute` a
  `Flush` or `Sync` followed), outside a copy-in, the client not in the middle of a message, and
  the backend taking what's queued for it. A message partly arrived is under the same limit
  whether or not a backend is held (`08P01` with none). It's an idle limit, not one on the whole
  message: a client sending a statement or a query 1 KiB every 5 s isn't cut (the pg-engine
  coordinator's condition; an admitted one needs 32 KiB a minute, above).
  - It doesn't run while what's queued for the backend is at 32 KiB: then Postgres is the one not
    reading (busy, as with a `Parse` waiting on a lock a migration holds, with a pipeline behind
    it; review 9), and the proxy stopped reading the client, not the client sending.
  - With a backend held the limit runs while the client waits for the proxy's room too: a client
    in a transaction whose statement is prepared again on its backend and waits 60 s for room for
    the copy, on an endpoint whose budget stays full, is cut with `25P03`. That's the one case
    where others' load ends a client. Slow readers can't keep the budget full (their answers are
    apart), statements are kept before a backend is held, and admissions have their own quarter.
  - A client that stops reading what Postgres owes it (a large result) holds its backend with no
    timer: Postgres is the one waiting, blocked writing, as with a direct session (which waits
    forever) and PgBouncer (whose `query_timeout` is off by default). `pool_size` such clients
    hold the endpoint's pool; the direct URL holds a compute connection each the same way (review
    8, finding 5: kept as directly).
  - Where the proxy couldn't tell whose answer is whose, it refuses: a simple `Query` (or
    `FunctionCall`) while extended-protocol messages that can fail (all but `Close`) wait for
    their `Sync` gets `FATAL 08P01`. No driver we know of sends it; the fix is the direct URL.
  - A copy-in belongs to the command it answers, and ends at the client's first `CopyDone` or
    `CopyFail` after that command, in the client's own wire order, as Postgres reads it: pgx's
    `CopyFrom` writes its `CopyDone` before the `CopyInResponse` is back (review 7: in a
    transaction its `COMMIT` got `08P01`). A copy end Postgres skips after an extended-protocol
    error still counts, so a COPY that failed on a row and is sent again after `ROLLBACK TO
    SAVEPOINT` ends (review 8). Postgres ignores a `Sync` or `Flush` sent before that end, and so
    does the proxy: passed on with nothing owed. Any error ends a copy, as in Postgres.
  - A `Parse`, `Bind` or `Describe` followed by a `Flush` and blocked in Postgres for longer than
    the limit (parse analysis waiting on a lock a migration holds) is cut with `25P03`: only
    `Execute` is counted as owed after a `Flush`.
  - On `Terminate`, or the client closing its side, what it already sent (a `COMMIT`) is written to
    the backend, then a `Terminate` of the proxy's own, and the proxy waits for Postgres to close
    before it does. Not when the proxy ended the client (an administrator's `end_app_sessions`,
    the idle limit): what was stopped isn't run.

Both are checked by an adversarial simulation (`crates/pg-proxy/src/relay_sim.rs`, unit tests,
about 6 s in all): hundreds of clients on one endpoint driving the real relay, ledger and budget
the way the session loop does, on a mocked clock where a connection moves only on what would wake
the real loop (and reserves as the loop's reads do, as they're polled). The backend is an
in-memory Postgres: it reads only what its socket takes, keeps extended-protocol answers until a
`Sync` or `Flush` (errors at once), answers with errors, pauses and large results, and runs COPY
in both protocols. Clients pipeline, run transactions, send large `Bind`s, `Query`s and
`CopyData`, churn statements and batches, prepare unnamed and bind after a release, write pgx's
eager `CopyDone`, evict with psycopg's `DEALLOCATE`, or send 1 KiB every 5 s; others never read,
read part and stop, sit idle, send half a statement or trickle one, stall, vanish mid-message,
flood errors they never read, or rebind everything on a backend that stops reading. After every
step it measures what each connection and the endpoint hold, as allocated (a counting allocator
tags each connection's allocations: not buffer capacities, not the ledger's own counts), against
the bound above, checks that a backend held with no timer is owed something, and at the end that
every well-behaved client completed. The sixth round's version found that round's three blocking
findings on the fifth round's code; the seventh review made its model and measurement honest and
added six scenarios that failed on the sixth round's code (pgx's `CopyFrom` in a transaction;
unread answers with no backend; an emptied buffer counted as nothing; a trickled statement; a
re-`Parse` counted three times; a busy backend taken for an idle client). Unit tests besides
(`a_connection_keeps_no_more_than_its_ledger`, `a_batch_larger_than_the_ledger_completes`,
`every_wait_on_a_held_backend_has_a_timer`), and e2e test 1 sends a 4 MiB bytea parameter and a
4 MiB `CopyData` through the pooled URL.

- **Protocol 3.2 is spoken to clients**, with a 32-byte cancel key (section 6's first line);
  backends are opened with 3.0. A client asking for more than 3.2, or for `_pq_.` options, gets
  `NegotiateProtocolVersion` with 3.2 and the options declined.
- **Cancel**: a `CancelRequest` with a client's key goes to the backend that client holds at that
  moment, with that backend's own key; when it holds none, it's dropped, as Postgres drops an
  unknown key. It never reaches a backend another client holds: the target is read and the
  backend marked under the lock that hands it back, and a backend that was sent a cancel is
  closed, never pooled.
- **Statements are prepared again transparently**: a client's `Bind` or `Describe` of a statement
  it prepared on another backend sends that statement's `Parse` first, in the same pipeline, and
  swallows its `ParseComplete`. A client's `Parse` is always forwarded under a new name of the
  proxy's own (`_roll_p<n>`, never reused on a backend), never answered by the proxy: after
  `DISCARD ALL` a backend has only the current holder's statements. A `Close` of a statement the
  client still has another name for is sent as a `Close` of a portal no client names, which
  answers `CloseComplete` in order and leaves the statement; of the last, as a `Close` of the
  backend's statement.
- **The client's unnamed statement is carried too**: a driver that prepares unnamed and binds in a
  later `Sync` (pgx's describe-exec) gets it prepared again on its next backend. A simple query
  or a new unnamed `Parse` drops it, as Postgres does.
  - A statement prepared again (named or unnamed) is parsed where the client's `Bind` or
    `Describe` is, in the client's stream: under the session state at that point (the carried
    settings, and a `SET LOCAL search_path` or `SET LOCAL ROLE` the transaction made). That's
    what Postgres does when it plans a statement again after its `search_path` changed (it
    re-analyses under the current one), so names resolve as directly. E2e test 2 compares the
    pooled URL with a direct session: an unnamed statement prepared under one `search_path`, its
    transaction ended, bound on the next backend under another, then a simple query (pg-engine
    coordinator's condition).
- **psycopg 3's `DEALLOCATE`**: with libpq before 17, psycopg evicts a prepared statement with SQL
  (`DEALLOCATE _pg3_N`). A simple query that's exactly `DEALLOCATE [PREPARE] <name>` of one of the
  client's statements is answered by the proxy (`CommandComplete`, in order after what's before
  it), the statement dropped as Postgres would, its name free again; any other `DEALLOCATE` goes
  to Postgres; in a failed transaction it's refused with `25P02` and the statement stays, as
  directly. The client's own `DEALLOCATE ALL` or `DISCARD ALL` drops every one of its statements
  prepared before it, in the client's order, as directly (a `Bind` of one then gets `26000`; a
  `Parse` of the same name pipelined after it is a new statement, review 8).
- **Answers the proxy gives itself** (a named statement past the limit, `54000`; a duplicate
  name; an unknown statement; `Close` or `Sync` with no backend held) are an `ERROR`, then
  messages are dropped to the next `Sync`, as Postgres does, when the client holds no backend.
  Holding one (inside a transaction or mid-pipeline), the backend would have to fail the
  transaction too, which the proxy can't make it do: the client gets a `FATAL` `ErrorResponse`
  with that code, then the connection closes.
- **Session state is refused, not replayed** (section 5), checked only where it can come from
  (the pg-engine coordinator's choice, #2174). The check reads `pg_settings` with
  `source = 'session'` but the carried settings, `current_user <> session_user`, the session's
  advisory locks, temporary tables, `WITH HOLD` cursors and SQL prepared statements, every
  operator and function written `pg_catalog`'s, about 2.8 ms on a 0.25 CU compute. It runs after
  a transaction that either ran a command whose tag says it can leave state (`SET`, `RESET`,
  `DECLARE CURSOR`, `PREPARE`, `CREATE TABLE`), or sent statement text (a `Query`, a `Parse`, or a
  `Bind` of a statement whose text matched) containing, case-insensitively, `advisory_lock`,
  `advisory_xact`, `set_config`, `pg_temp` or `with hold`, or `temp` or `temporary` as a whole
  word (not `attempts` or `template`): a scan in the proxy, no round trip. Every other release is `DISCARD ALL` alone, with no verdict to wait for.
  - **Not caught, so unsupported on the pooled URL** (the direct URL is the fix): state made
    inside a server-side function whose text the proxy never sees (a PL/pgSQL function that calls
    `pg_advisory_lock` or `set_config`), and custom settings no extension defines (`app.tenant_id`),
    which no view a session can read lists. These are reset unannounced. `DISCARD ALL` releases a
    session advisory lock at the reset, so the uncaught case only ever loses the client's own
    lock: another client never inherits it.
  - **A cancel** that lands as a transaction ends could land on the check itself, so a cancelled
    backend isn't checked: it's closed. If its transaction was one the check would have read, the
    client's next message is answered with `0A000` saying the state can't be known.
  - **Throughput** (`pooled_throughput`: 8 clients, `pool_size` 4, three prepared statements in
    turn, one transaction each, 3 s a run, a 0.25 CU compute): four runs of three, medians 698,
    635, 629 and 748 transactions/s (all twelve's median 660, from 584 to 784; 2026-12-10, after
    the ninth review round, host load about 10-70); 728, 840 and 662 (median 728) after the eighth
    (host load about 30-50); 831, 798 and 767 (median 797) after the seventh (host load
    about 20-30); 642, 687 and 793 (median 696) after the sixth (host load about
    30-35); 674, 697 and 740 (median 697) after the fifth (host load about
    30-40); 760, 721 and
    697 after the fourth's ledger (host load about 40); 781,
    816 and 750 after the third (host load about 30); 672, 599 and 642 after the second (host
    load about 18). Its statements hint at nothing, so this is the
    path most transactions take. For comparison on 2026-12-08 (host load about 30): no check at
    all 650; the advisory-lock check after every transaction, this round's first answer, 250.
  - The check and the reset go one after the other, each answered before the next is sent: sent
    together they come back in two small writes, which Docker's proxy in front of a compute held
    for a delayed ACK (92 transactions/s).
- **`RESET` of a carried setting goes to the pool's default**, not to the client's startup value:
  the client's startup settings are `SET` on each backend, so `RESET TimeZone`, `RESET ALL` or
  `DISCARD ALL` lands on the backend's own default, which is then carried forward. Directly, a
  startup value is what `RESET` goes back to.
- **At login** a client is told the pool's `ParameterStatus` values when its startup settings match
  them (tokio-postgres' and libpq's usually do), with no backend; otherwise a backend sets them
  and reports them, so a bad value is the login's error as directly. Every reported setting the
  client was told and a later backend says otherwise is told again.
- **Startup parameters**: `extra_float_digits` of 1 or more is taken (every such value prints the
  same), and `replication` with a false value; anything else outside the reported settings is
  refused with `0A000`.
- **Limits the proxy holds itself**, whatever a client sets:
  - Invariant B's limit ends the client with `25P03`, as PgBouncer's `idle_transaction_timeout`
    does, whatever the client set `idle_in_transaction_session_timeout` to. It covers a client
    idle in a transaction, one that sends `Parse`/`Bind`/`Execute` and never `Sync` or `Flush`, one
    that stops mid-copy and one that sends half a `Query`. A query running longer, by `Query` or by
    an `Execute` followed by a `Flush` or `Sync`, is the backend owing an answer, and isn't cut.
  - After an extended-protocol error Postgres reads nothing but a `Sync`; the proxy does the same,
    dropping the client's messages until it, so nothing is queued, kept or sent meanwhile.
  - Memory in rolld is invariant A's: at most the endpoint's budget, 128 MiB, plus 256 KiB of
    answers a connection, about 10 MiB of held clients' reads and a few KiB of fixed structure for
    each connection. A buffer a large message grew is given back once little is left in it, and an
    idle backend's all of it before it's pooled again.
  - **The budget's shares:** reads, copies and kept statements at most three quarters (kept
    statements half); the last quarter for statements being admitted, no role more than half of
    it; one message read whole at a time a connection. **Answers:** 256 KiB a connection, apart
    from the budget.
  - **Two floors, no more:** a statement over 32 KiB read whole arrives at 32 KiB a minute or more,
    measured across it (else `08P01` naming the rate); anything else partly arrived has 60 s with
    no bytes. **Slow readers aren't cut:** a client taking its answers slowly, or not at all, is
    held back at the answers' cap (and its backend with it, as directly); the `08006` cut for
    unread answers that round 7 added was removed, as the cap makes it redundant (the pg-engine
    coordinator's choice, review 8).
  - A simple `Query` while extended-protocol messages wait for their `Sync` is refused (`08P01`);
    use the direct URL for a driver that sends one.
  - `Sync` and `Flush` have no body: a length that says otherwise is `08P01`. A `Parse` is read
    whole before a backend is asked for, so one arriving slowly holds none; one over 32 KiB holds
    its admitted room, and arrives at 32 KiB a minute or is cut (`08P01`).
- **Logins**: a pooled login is one of the role's sessions from the moment it begins, before its
  verifier is read, as a direct session is in `pg_stat_activity` from `backend_start`: ending the
  role's sessions (`end_app_sessions`, after a rotation) ends it there and then, its SCRAM exchange
  included, with `57P01`. A role that doesn't exist, can't log in, has expired or
  has no SCRAM verifier gets the same `28P01` as a wrong password; the superuser and `rolsuper` or
  `rolreplication` roles get `28000`, only after a valid proof. Refused logins are logged with the
  endpoint, role, peer address and code, at most 20 a minute (the rest counted). Verifier reads
  go through one session of roll's own per endpoint, kept between reads (opened as
  `SqlAs::Internal`'s are: `catalog_only` at connect, the take-back with `NO_TRIGGERS` first;
  reopened after a restart or a suspend), one read at a time, with the role's name as a query
  parameter. Only endpoints that exist get one, and a login waits 60 s at most for its read
  (Postgres' `authentication_timeout`); a read that finds the session gone asks where the compute
  is again before it tries once more. Opening a session per read instead costs about a second on
  a small compute under load: 300 logins at once queued past a minute.
- **Known differences, accepted for now:**
  - The proxy's mock salt for a role that doesn't exist (or can't log in) differs from the one
    Postgres gives on the direct URL, and changes when rolld restarts: comparing the two URLs'
    salts tells whether a role exists. Role names are low-value.
  - The pool opens backends with the newest login's key. After a rotation, until a client logs in
    with the new password, a backend can't be opened (`08006`), so old clients that need a new
    backend fail at the rotation rather than at `end_app_sessions`.
  - An error mid-pipeline before a `Query` with no `Sync` leaves a backend the reset can't reach
    (Postgres ignores the reset until a `Sync`): it's closed after 10 s, never pooled.
  - A `DEALLOCATE` the proxy answers pipelined behind others in a transaction that then fails gets
    `25P02`, as directly, but the statement is dropped anyway (directly it would stay). Sent on its
    own, as psycopg does, it stays.
  - A statement prepared again on a new backend after its table changed can give a different error
    than directly (directly `0A000`, "cached plan must not change result type").
  - The carried unnamed statement counts in the endpoint's share for kept statements: once named
    statements fill it, an unnamed one isn't kept, and a driver that binds it in a later `Sync`
    gets `54000` from another backend (review 7, finding 10).
  - **Within one role, the admissions' part is first come, first served** (review 9, finding 5;
    the pg-engine coordinator's to decide). The pooled URL serves a branch's app role, so one of
    the app's own connections sending a statement of 16 MiB at the floor (32 KiB a minute) holds
    the role's part for as long as that takes (8.5 hours), and the app's other statements over
    32 KiB wait: with no backend, under backpressure; in a transaction, cut with `25P03` after a
    minute. Its trigger is a bulk statement over a slow uplink (under about 280 KB/s for 16 MiB).
    Options: a deadline that scales with size (`idle_limit + need / 256 KiB/s`), or a slice per
    connection with larger statements taking turns (which needs the role's part above the
    largest statement), or both. Recorded by the ignored scenario
    `one_slow_client_of_the_app_doesnt_hold_its_admissions`.
- **Rotation and the deterministic salt**: a branch's role's verifier is salted with a keyed hash of
  the deployment's secret (`internal_token`), the role and the password (`roles::app_verifier`),
  so the role made again with the same password (a restore, a reset, each deploy) keeps the
  verifier the pool's keys were made from. Rotating the deployment's secret goes: rotate the
  secret, then `ensure_app_role` on each branch (it gives the role the newly salted verifier for
  the same password), then pooled clients reconnect (a pool's key from the old salt can't open
  backends: each client's next login makes the new one). Rotating a branch's password is
  `rotate_app_role`, then `end_app_sessions`, as before.
- **Reset**: `DISCARD ALL` was kept ("Decided", 2), measured against the same reset without
  `DEALLOCATE ALL` (8 pooled clients, `pool_size` 4, a 0.25 CU compute, three prepared statements
  in turn, one transaction each, 3 s a run, host load about 27, 2026-12-08):

  | Reset | Run 1 | Run 2 | Run 3 | Median |
  |---|---|---|---|---|
  | `DISCARD ALL` | 697 | 659 | 632 | 659 transactions/s |
  | without `DEALLOCATE ALL` | 476 | 505 | 554 | 505 transactions/s |

  Keeping the statements was 23% slower, not 20% faster: its reset is eight statements where
  `DISCARD ALL` is one. The other reset was removed after the measurement (it also left the
  proxy's statements reachable by a later client's SQL).
- **E2e test 1** shows 300 pooled clients on two backends but no longer opens 300 direct ones: a
  0.25 CU test compute runs out of memory before it refuses them. **Test 6** tells two projects'
  backends apart by a row each project's role wrote (`pg_control_system()` isn't the app role's).

### Before the flag goes on

On 2026-12-10 the pooled URL's design moved into each compute: PgBouncer 1.21+ in the Postgres
compute image, transaction mode with `max_prepared_statements`, `auth_query` with SCRAM passthrough,
and pg-proxy routing `-pooler` to the compute's port (phase 2b; the pg-engine coordinator agreed).
Nearly every finding of phase 2's nine review rounds came from pooling in rolld's shared process,
where every byte and wait has to be policed across tenants; in the compute, a tenant's clients can
only exhaust their own compute. This relay stays behind `ROLL_PG_POOLER` (off) until phase 2b
replaces it. Should it be turned on for tenants before then, fix these first (each has an ignored
test that fails today):

- **D:** the endpoint's statement-texts lock is a `std::sync::Mutex` held while texts up to 16 MiB
  are hashed and copied (12–27 ms each, measured), so many large drops in a row stall Tokio workers
  every tenant on the node shares. Share only texts up to 32 KiB, or move the work off the lock.
- **C:** the copy room reserved before taking a backend covers a pipeline's first statement only;
  the second waits holding the backend, on the client's idle clock (`25P03`).
- **E:** a pipelining client that reads slowly is cut with `08P01` when its backend is released
  while its next message is half in.
- **B:** small partial messages at the floor (a quarter of the message a minute) from another role,
  about 3,200 connections, still fill the reads' share.

## Decided (2026-12-08)

The watchdog thread asked for these to be settled rather than wait, since each can be undone
later. Each takes the design's own default, and says what would change it.

1. **Who builds it:** roll apps' thread. It needs the pooled URL most, the pg-engine coordinator
   owns Postgres compatibility rather than pg-proxy, and pg-proxy has no owner thread now. It
   follows AGENTS.md's Postgres rules: `pnpm test:pg`, an e2e test per behaviour in
   `crates/pg-control/tests/e2e.rs`, and roll's own SQL through `SqlAs::Internal` and
   `roles::NO_TRIGGERS`. The coordinator reviews anything that changes what a client sees.
2. **`DISCARD ALL` on every release.** Phase 2 measures it against the reset without
   `DEALLOCATE ALL`, and keeps `DISCARD ALL` unless the other is at least 20% faster on the
   prepared-statement benchmark.
3. **Reported settings carry over** between backends (JDBC and others set them at startup).
   They're the one `SET` that survives, and the session-state table says so.
4. **`LISTEN` closes the client** with a message pointing at the direct URL. Pinning would let one
   listener hold a backend forever.
5. **A fixed 100 of 200 for every compute size** in phases 2 and 3. Following the compute size is
   phase 4's question, once the metrics show the pool's use.
6. **`DATABASE_URL` stays direct**, and links gain `DATABASE_POOLED_URL`. Nothing changes for
   existing apps. Supabase's convention (`DATABASE_URL` pooled, plus `DIRECT_URL`) can come later
   behind a per-link choice.
7. **Idle pooled clients let a compute sleep.** The next query wakes it, as a new connection does
   today.
8. **No channel binding on either URL.** TLS ends at the edge, so `SCRAM-SHA-256-PLUS` would bind to
   the wrong connection.
