# A pooled `DATABASE_URL`: transaction-mode pooling for roll Postgres

Status: phase 2b is built, behind rolld's `ROLL_PG_POOLER` (off by default): PgBouncer runs in
each compute on roll's compute image (`deploy/postgres`), and pg-proxy routes an endpoint named
`<id>-pooler` to it. No connection string names it yet, and `IMAGES` are still the stock ones, so
`-pooler` answers `0A000` until phase 3 pins roll's images. "Phase 2b: pooling in the compute" is
the design and its measurements, and "Built (phase 2b)" says where the code differs from it. roll
apps' thread builds it ("Decided", 1). Phase 2's relay in pg-proxy is deleted ("Built (phase 2)").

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

   **2b. Pooling in the compute** (2026-12-10, "Phase 2b"): PgBouncer in the compute image,
   `-pooler` routed to it, and the relay above deleted. Built ("Built (phase 2b)").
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

Phase 2's relay pooled inside rolld's proxy (`crates/pg-proxy/src/{scram,pool,relay,pooled}.rs`,
pg-control's `Control::role_secret`), behind `ROLL_PG_POOLER`. It was never turned on, and phase
2b replaced it: the code, its nine review rounds' invariants and its ignored tests are in the git
history before the phase 2b change (#2174 and the PRs after it). Where this document's sections 2
to 13 describe what the proxy itself did (its SCRAM, its reset, its ledger and budgets), read
"Phase 2b" instead.

### Before the flag goes on

Phase 2's list (D, C, E and B: the relay's statement-texts lock, copy room, slow pipelining
readers and the reads' share) is moot: the code it was about is gone. What the flag still needs
is phase 3's ("What phase 3 then needs").

## Phase 2b: pooling in the compute

Status: built (2026-12-10), behind `ROLL_PG_POOLER`; "Built (phase 2b)" below says where the code
differs. The decision: PgBouncer in each compute, the proxy's auth unchanged in front, `-pooler`
routed to the compute's pooler port. This section is the shape, the configuration, and what was
measured on stock containers to choose it.

What changes for a client compared with phase 2 is listed under "Session state" and "What
clients see differently". Everything else in sections 1 to 13 still holds: the URL, `DATABASE_URL`
staying direct, the `-pooler` split, `refuse` and `decoy` first, and pool sizing's share of
`max_connections`.

### Measurements

Every run used stock containers on this host: `postgres:18-alpine` (18.7, the same index digest as
`IMAGES`' 18) with Alpine's `pgbouncer` 1.25.2 added. Each compute had 0.25 CPU and 256 MiB
(`--memory-swap` the same), `shared_buffers` 64 MB and `max_connections` 200, as a 0.25 CU compute
gets from `Config::mem_mb` (1,024 MiB a CU) and `Control::shared_buffers_mb`. PgBouncer ran in the
same container, so it shares the compute's CPU and memory, and it reached Postgres over the
container's Unix socket. The clients were `pgbench` and `psql` 18.7 in a second container on the
same Docker network, with no rolld, front or Docker port proxy in the path. The 1-minute host load
is given with each run. Other threads' work moved it between 12 and 150, and runs above about 40
were thrown away and run again. The scripts are in `~/.cache/roll-apps-pb/` on ai-server.

**1. PgBouncer's memory** (`VmRSS`, with `default_pool_size` 20 and `max_prepared_statements`
200). "Active" is `pgbench -M prepared` running `SELECT 1` as fast as the pool allows. The
compute's column is its cgroup's `memory.current`: Postgres, PgBouncer and the page cache.
Host load was 25 to 34.

| Clients | State | PgBouncer RSS | Compute |
|---|---|---|---|
| 0 | just started | 3.2 MiB | 22 MiB |
| 100 | idle | 3.5 MiB | 38 MiB |
| 100 | active (20 on servers, 60 waiting) | 3.9 MiB | 73 MiB |
| 1,000 | idle | 4.7 MiB | 43 MiB |
| 1,000 | active (20 on servers, 940 waiting) | 11.7 MiB | 88 MiB |
| 1,000 | all disconnected again | 11.2 MiB | 81 MiB |

An idle client costs PgBouncer about 1.6 KiB, and an active one about 9 KiB (its packet buffers).
The RSS stays at its highest point after the clients leave. 10,000 idle clients, phase 2's
`max_client_conn`, extrapolate to about 20 MiB. Phase 2's relay budgeted 128 MiB an endpoint
inside rolld, shared with every other tenant on the node.

**2. Wake to first query.** These are ordinary starts over an existing data directory, which
was cleanly shut down before each start. Each start was a `docker run` of the compute, and
pollers tried every 10 ms, with each attempt cut at 0.3 s. Time is from `docker run` to the
first answered `SELECT 1`, read from `/proc/uptime`, with 10 ms resolution.

- **With and without the pooler, paired.** Over 7 cold starts, one poller queried Postgres
  directly. A second poller waited for `pg_isready` and then queried through PgBouncer, which is
  roll's order (`wait_ready`, then the proxy connects). Host load was 16 to 24.

  | Path | Median | Range |
  |---|---|---|
  | Direct | 1,190 ms | 1,150–1,279 |
  | Through PgBouncer | 1,410 ms | 1,260–1,449 |
  | Difference, per start | **+219 ms** | +99 to +229 |

  The extra time is the first login. PgBouncer opens a backend for `auth_query` (trust over the
  socket) and then the client's server connection (SCRAM). That is two backend starts on a
  quarter of a CPU, whose CFS quota is 25 ms every 100 ms.
- **Without PgBouncer in the image**, direct only, the median was 959 ms (799 to 1,280, 5 starts,
  load about 20). The paired run also had PgBouncer and a second poller on the same 0.25 CPU, so
  the two figures aren't strictly comparable.
- **A pooler polled before Postgres was up waits up to 15 s.** In 2 of 5 starts the first query
  through PgBouncer took 15.6 s. PgBouncer had failed its first server login while Postgres was
  still starting, and then waited `server_login_retry` (15 s by default). With 0.25 s, the slowest
  of 5 starts was 1.65 s. Phase 2b sets it to 1 s, and the proxy connects only after
  `wait_ready`.

**3. Drivers' warm statement caches**, the case behind review 2174i's finding 1. Postgres's
memory per cached statement was measured first. Each statement was prepared and run 6 times, so
that its generic plan is cached too, and the backend's `pg_backend_memory_contexts` was summed:

| Statement | Text | Postgres memory each |
|---|---|---|
| ORM-style: 30 columns of one table, long aliases, `WHERE id = $1` | 1.6 KiB | 78 KiB |
| A 170-column select list of constants | 2.0 KiB | 152 KiB |
| Hibernate-style: a 4-way join, 120 columns | 5.7 KiB | 362 KiB |

A backend's statements cost Postgres about 50 times their text, whoever holds the connection. A
driver's full cache is therefore a property of each server connection: PgJDBC keeps 256
statements, so about 90 MiB a backend for Hibernate-style SQL. With a pooler, the compute holds
`pool_size × max_prepared_statements` of these. Directly, it holds every connection's cache.

| Run (25 s of `pgbench -M prepared`, one statement a transaction) | Result | Peak compute memory (anon) | PgBouncer RSS |
|---|---|---|---|
| 145 clients × 200 constant-list statements, pool 20, max 200 prepared | **OOM-killed** (the postmaster) after about 20 s | 176 MiB at 12 s, rising | 5 MiB |
| 145 clients × 200 ORM statements, pool 5, max 200 | all 145 done, 0 failed: 29,000 parses by clients, 1,000 on servers, about 725 statements/s | 68 MiB | 5 MiB |
| 30 clients × 256 Hibernate statements, pool 3, max 100 | all 30 done, 0 failed: 7,680 parses by clients, 865 on servers (evicted at 100 a server), about 178 statements/s | 121 MiB | 5 MiB |
| The same 30 × 256 Hibernate load on the **direct** URL | **OOM-killed** within 10 s, 0 transactions | | |

So the warm-cache case works through PgBouncer, and what it costs is Postgres's memory, bounded by
the pool. PgBouncer itself stayed at 5 MiB after 29,000 parses by clients, so it doesn't keep a
copy of a text for each client. The statements-per-second figures are CPU-bound on a quarter of
a CPU. The pool and `max_prepared_statements` have to follow the compute's size
("Configuration"). The host load was about 22.

**4. `auth_query` with SCRAM passthrough, end to end.** PgBouncer had no `auth_file` and no
password in its configuration. A `psql` client logged in with SCRAM-SHA-256 through PgBouncer, and
Postgres's own log showed the backend's login as `method=scram-sha-256` on the socket's `scram`
line of `pg_hba.conf`. So Postgres checked PgBouncer's login with the client's keys. Every check
below passed:

- A wrong password, an unknown role, the superuser `roll`, and the auth role itself were all
  refused with the same answer, `SASL authentication failed`. That holds once the lookup returns a
  verifier no proof matches ("Auth"). With a plain lookup, an unknown role got `no such user` with
  no password asked, which tells whether a role exists.
- A role with `VALID UNTIL` logged in while valid, and was refused once the date had passed.
- After `ALTER ROLE … PASSWORD`, the old password was refused at the next login and the new one
  logged in (200 of 200 `pgbench` transactions). A session opened before the change kept working
  until it ended, as directly. `auth_query` runs on every login, with nothing cached.
- `KILL_CLIENT <id>` on the admin console (over the container's socket only) ended one client,
  which got `admin forced disconnect`.

**5. Transaction-mode throughput.** This is #2174's `pooled_throughput` shape: 8 clients,
`default_pool_size` 4, three prepared statements in turn (`pgbench -M prepared`, one statement a
transaction), 3 s a run, on a 0.25 CU compute.

| Run | Pooled through PgBouncer | Direct | Host load |
|---|---|---|---|
| Plain transaction mode, 5 runs each, alternating | 1,631, 2,036, 2,168, 2,299, 2,475: **median 2,168** | 2,183, 2,249, 2,625, 2,743, 2,873: **median 2,625** | 23–40 |
| Interleaved: plain transaction mode | 1,680–2,048: **median 1,929** | 1,880, 2,181, 2,485: **median 2,181** | 15–27 |
| Interleaved: `DISCARD ALL` on every release, `search_path` tracked | 627–1,010: **median 761** | | 15–27 |
| Interleaved: the same reset without `DEALLOCATE ALL` and `DISCARD PLANS` | 743–1,038: **median 853** | | 12–15 |
| Interleaved: `DISCARD ALL`, in the same run as the row above | 569–800: **median 696** | | 12–15 |

All figures are transactions a second. In plain transaction mode PgBouncer gave 83–88% of
direct, with both on the same quarter CPU. Resetting on every release costs a round trip and,
with `DISCARD ALL`, a parse of each statement again in each transaction. Together that cost 60%
on these trivial statements. #2174's relay in rolld did the same reset and got a median of 660
(584–784) and 700–800 in earlier rounds. Its path was longer, though: tokio-postgres on the host,
rolld's proxy, Docker's port proxy and the front. So PgBouncer with phase 2's reset is about as
fast as phase 2, and most of the cost is the reset, not where the pooler runs.

### The image

The compute image becomes roll's own, built on the pinned Postgres image:

```dockerfile
FROM postgres:18.7-alpine@sha256:ff64c9e3…   # IMAGES' digest, one image per major
# PgBouncer from its release tarball, checked by sha256, built in a stage of the same Alpine
COPY --from=pgbouncer /usr/local/bin/pgbouncer /usr/local/bin/pgbouncer
COPY roll-start.sh /usr/local/bin/roll-start.sh
COPY pg_hba.conf pgbouncer.ini /etc/roll/
LABEL sh.roll.pooler="pgbouncer-1.25.2"
ENTRYPOINT ["/usr/local/bin/roll-start.sh"]
```

- **PgBouncer is built from its release tarball, not taken from `apk`.** Alpine replaces a
  package's `-rN` in place, so a pinned `apk add` stops building. It depends on libevent and
  c-ares. Alpine's package with them is about 1.3 MiB installed, and it grew the measured image by
  1.9 MB.
- **`roll-start.sh`** starts PgBouncer as `postgres` (the entrypoint starts as root, and PgBouncer
  refuses to run as root) in a loop that restarts it after a crash, then `exec`s
  `docker-entrypoint.sh postgres "$@"`. Postgres stays the container's main process, so its exit
  still ends the compute, as today. `--stop-signal SIGINT` and `--stop-timeout 60` are unchanged.
- **`pg_hba.conf` comes from the image** (`-c hba_file=/etc/roll/pg_hba.conf`), so old and new
  clusters get the same rules. Today's computes keep initdb's file. That file trusts every local
  and loopback connection, which a pooler in the container would turn into a way in. The new
  file:

  ```
  local   all          roll                        peer map=roll  # roll's own psql (docker exec)
  local   postgres     roll_pooler                 peer map=roll  # PgBouncer's auth_query session only (OS user postgres)
  local   all          all                         scram-sha-256  # PgBouncer's logins for clients: their keys
  host    all          all          127.0.0.1/32   scram-sha-256
  host    all          all          ::1/128        scram-sha-256
  host    replication  all          all            scram-sha-256  # standbys, branch copies (INIT_SCRIPT's line)
  host    all          all          all            scram-sha-256
  ```

  On the fleet, nothing a tenant controls can use the socket as `roll_pooler`: a tenant has no
  shell in the compute, untrusted languages need a superuser, and `dblink` and `postgres_fdw`
  require a password from a role that isn't a superuser. Self-hosted, a tenant who holds the
  project's superuser can (`COPY … TO PROGRAM` runs as the container's OS user), but only in
  their own compute, where they're the superuser already.
- **File descriptors.** `max_client_conn` 10,000 needs a descriptor each and one a server, so
  `DockerDriver::run` gives the compute `--ulimit nofile=16384:16384`. PgBouncer logs the limit it
  found at start.
- **The pooler port is 6432.** The front forwards it as it forwards 5432 (a third `socat` in
  `FRONT_SCRIPT`, and `-p 127.0.0.1::6432`). `DockerDriver::port` gains the pooled port, and the
  endpoint row stores it beside `host_port`. `compute::answers` works on it unchanged, because
  PgBouncer answers an `SSLRequest` with `N` (checked).
- **One image a major**, 16, 17 and 18, replacing `IMAGES`' entries, pinned by digest and published
  where the fleet pulls from. The decoy's answers are learned per image (`pg_proxy::decoy::learn`),
  so a new digest is learned again automatically.
- **An operator's own image** (`Config::image`) without the `sh.roll.pooler` label has no pooled
  URL: `-pooler` gets `0A000 this endpoint's compute has no pooler`.

The pg-engine coordinator reviews this part: the base, the build, the start script and the HBA
file. Their conditions (2026-12-10), checked in the code PR:

- **The build:** the PgBouncer version and its tarball's sha256 are pinned in the build, which runs
  in a builder stage; the final image carries only the binary and its runtime libraries.
- **`auth_query`** goes through a `SECURITY DEFINER` function owned by a dedicated role that isn't a
  superuser, and the role PgBouncer logs in as holds only `EXECUTE` on it. It never reads
  `pg_shadow` directly. (Reading verifiers needs `pg_authid`, so the owner gets column-level
  `SELECT` on exactly the columns the lookup reads: `rolname`, `rolpassword`, `rolcanlogin`,
  `rolsuper`, `rolreplication`, `rolvaliduntil`. The code PR confirms this works and is the whole
  grant.)
- **`pg_hba.conf`:**
  - no `trust` line anywhere (`peer` for the local socket's roll and pooler roles, mapped in
    `pg_ident.conf`);
  - `scram-sha-256` for everything else;
  - host lines only for what the proxy and the pooler need.
  - The image's build fails on a `trust` line, with a test of that.
- **Settings:** `default_pool_size`, `max_db_connections` and `max_prepared_statements` are
  per-compute settings, not constants.
- **Suspend:** clients see a clean `57P01` or `08006`, so drivers reconnect, never a hang.
- **e2e:** a step asserts wake-to-first-query p95 through the pooler.

### Configuration

`/etc/roll/pgbouncer.ini`, in the image. The values that vary with the compute's size are set on
the admin console at start and at each resize ("Wake, suspend and scale to zero").

```ini
[databases]
* = host=/var/run/postgresql port=5432

[pgbouncer]
listen_addr = 0.0.0.0
listen_port = 6432
unix_socket_dir = /tmp            ; the admin console, inside the container only
auth_type = hba
auth_hba_file = /etc/roll/pgbouncer_hba.conf
auth_user = roll_pooler
auth_dbname = postgres
auth_query = SELECT usename, passwd FROM roll_pooler.lookup($1)
admin_users = roll_admin
pool_mode = transaction
server_reset_query = DISCARD ALL     ; when a server connection is closed or changes pools, never per transaction
track_extra_parameters = IntervalStyle, search_path
max_prepared_statements = 100
default_pool_size = 5             ; set per size at start
max_db_connections = 10           ; set per size at start
max_client_conn = 10000
query_wait_timeout = 30
idle_transaction_timeout = 60
server_idle_timeout = 60
server_login_retry = 1
ignore_startup_parameters = extra_float_digits
log_connections = 0
log_disconnections = 0
```

`pgbouncer_hba.conf` keeps the admin console off the network:

```
local  pgbouncer  roll_admin             peer
host   pgbouncer  all         0.0.0.0/0  reject
host   pgbouncer  all         ::/0       reject
host   all        all         0.0.0.0/0  scram-sha-256
host   all        all         ::/0       scram-sha-256
```

**Pool sizes by compute size.** The pool is sized for Postgres's memory, not for connections
(measurement 3). `default_pool_size` is each pool's (a role and a database); `max_db_connections`
is each database's, all its pools together. Only `main` is pooled (plus the auth query's own
two-server pool, "Built (phase 2b)"), so that's the compute's.

| CU | Memory | `default_pool_size` | `max_db_connections` | Cached statements' worst case, at 362 KiB each |
|---|---|---|---|---|
| 0.25 | 256 MiB | 5 | 10 | 5 × 100: about 180 MiB |
| 0.5 | 512 MiB | 10 | 20 | about 355 MiB |
| 1 | 1 GiB | 20 | 40 | about 710 MiB |
| 2 and up | 2 GiB and up | 20 × CU, at most 100 | 2 × the pool, at most 100 | |

- The rule is `default_pool_size = max(5, round(20 × CU))`, at most 100, and `max_db_connections`
  twice that, at most 100. That is phase 2's 100 of 200 (102 with the auth query's two), and the
  rest stay for direct connections and roll. The worst case column uses the Hibernate-style statement. ORM-style ones
  cost a fifth of that (measured: 5 servers × 200 of them took 68 MiB in all). The autoscaler
  already grows a compute whose memory passes 80% of its size (`control.rs`, before `set_size`),
  and a bigger compute gets a bigger pool.
- From 1 CU up, the worst case plus `shared_buffers` (a quarter of the minimum size's memory)
  comes close to the limit: 710 MiB plus 256 MiB of 1 GiB. It assumes every server holds 100
  Hibernate-sized statements. A tenant with such statements needs the autoscaler's headroom
  (`max_cu` above `min_cu`). Directly, the same app runs out of memory at three connections.
- `max_prepared_statements = 100` a server connection, whatever the size. A client may prepare
  more. PgBouncer keeps each client's statements and evicts the server's least recently used, so a
  driver with 256 cached statements works and pays parses, not errors (measured: 865 parses on
  servers for 7,680 by clients). This replaces phase 2's per-client limits (1,000 statements,
  4 MiB, `54000`) and its endpoint budget. There's no per-client limit on statements in PgBouncer.
  A client that prepares without bound grows PgBouncer's memory inside its own compute.
- **Timeouts** are phase 2's: 30 s waiting for a backend, and 60 s idle inside a transaction
  (PgBouncer closes the client). Idle backends close after 60 s. There's no limit on a running
  query, and no idle limit for a client with no backend.

**Session state in transaction mode.** PgBouncer's default (no reset in transaction mode) lets
everything leak to the next client of the same role. This was measured with a pool of 1: client A
set `search_path` and `app.tenant_id`, took `pg_advisory_lock`, made a temporary table and a SQL
`PREPARE`. Client B, on a new connection, saw all five, and held A's lock.

| Configuration | B sees A's state | A's own `SET search_path` in its next transaction | Throughput (measurement 5) |
|---|---|---|---|
| PgBouncer's default | all of it | kept on that server only | 1,929 |
| `DISCARD ALL` on every release | none | lost | 761 |
| `DISCARD ALL` plus `track_extra_parameters = search_path` | none | **kept** on Postgres 18; lost on 17 (checked) and 16, which don't report it | 761 |
| A reset that keeps statements (no `DEALLOCATE ALL` or `DISCARD PLANS`) | its SQL `PREPARE` | as above | 853 |

**Decided (2026-12-10, the pg-engine coordinator): PgBouncer's defaults, no reset per
transaction.** A full reset costs 65% of throughput (761 against 2,168) to stop a leak that only
crosses clients of the same role. PgBouncer pools per role and database, and the same role means
the same privileges, so it isn't an isolation boundary. This is what Neon and Supabase do:

- Transaction mode with PgBouncer's defaults, and `server_reset_query = DISCARD ALL` only when a
  server connection is closed or moves between pools (`server_reset_query_always` stays 0).
- **The `-pooler` URL doesn't support session state:** `SET` without `LOCAL`, temporary tables kept
  past a transaction, session advisory locks, `LISTEN`/`NOTIFY`, `WITH HOLD` cursors. An app that
  needs them uses `DATABASE_URL`. The guide's table says so for each.
- Row-level security that reads a session-level `app.*` setting must set it with `SET LOCAL` (or
  `set_config(…, true)`) in each transaction on the pooled URL.
- A cheap per-transaction guard (reset only when a transaction left state behind) can come later,
  only if measured.

Compared with phase 2's table (section 5) and "Built (phase 2)":

- **Protocol-level prepared statements** are supported, by PgBouncer's `max_prepared_statements`.
  PgBouncer prepares them again on whichever server a client's transaction gets, as phase 2 did.
- **Reported settings** carry over, as in phase 2. On Postgres 18 `search_path` does too.
- **What phase 2 refused is unsupported, not refused.** `LISTEN` (phase 2 closed the client with
  `0A000`) and the session state phase 2's check refused (session `SET`, temporary tables kept past
  a transaction, `WITH HOLD` cursors, session advisory locks) aren't checked: they work only within
  one transaction, and state left past it may reach another client of the same role. The guide's
  table says "use `DATABASE_URL`" for each, and for migrations.
- **Startup options** outside the reported set are refused at login, as in phase 2. PgBouncer
  refuses an unknown startup parameter, and `options` isn't in `ignore_startup_parameters`.
  pg-proxy has already taken `endpoint=…` out of `options`.
- **Replication connections** are refused: the proxy answers `replication=` on `-pooler` with
  `0A000`, and the lookup returns a verifier no proof matches for a role with `REPLICATION`.

### Auth

- **Clients' passwords are checked by PgBouncer against the compute's own `pg_authid`**, read on
  every login with `auth_query`, and nothing is cached. Rotation, `NOLOGIN`, a dropped role and
  `VALID UNTIL` take effect at the next login (measurement 4). This is phase 2's `role_secret`
  inside the compute, so `Control::role_secret` and its session per endpoint go away.
- **SCRAM passthrough.** PgBouncer logs into Postgres with the keys from the client's proof, the
  same `ClientKey` reuse as phase 2's section 2. No plaintext password and no `auth_file` are in
  the pooler. Postgres checks each server login itself (measured: `method=scram-sha-256` on the
  socket line).
- **What the pooler does hold** is each logged-in client's SCRAM keys, in memory, for its server
  logins. That is enough to log in as that role, as phase 2's pool held, and it is now inside the
  tenant's own compute.
- **The lookup** is a function in the `postgres` database, made by roll as the superuser, in a
  schema only roll writes:

  ```sql
  CREATE FUNCTION roll_pooler.lookup(name text) RETURNS TABLE (usename text, passwd text)
    LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$ … $$;
  ```

  - It returns the role's verifier only when the role can log in, isn't `rolsuper` or
    `rolreplication`, isn't `roll_pooler`, has a SCRAM verifier, and hasn't passed `VALID UNTIL`.
  - For every other name it returns a verifier that no proof matches. Its salt and keys are a
    hash of the name and a random key in a table only the superuser reads
    (`roll_pooler.mock_key`, made once a cluster). So PgBouncer runs the whole exchange and answers
    as for a wrong password. Without this, PgBouncer answers an unknown role at once with
    `no such user`.
  - It returns exactly one row, never one of nulls and never none: a SQL function `RETURNS record`
    that finds nothing gives a row of nulls, which PgBouncer answers with `bouncer config error`,
    and no row is PgBouncer's `no such user`.
  - Every name in it is `pg_catalog`'s, and the function's `search_path` is fixed, so the
    database's owner can't redirect it.
  - `roll_pooler` is `LOGIN` with no password and holds only `EXECUTE` on the function. The
    socket's `peer` line (OS user `postgres`, mapped) is its only way in. `ALTER ROLE roll_pooler SET event_triggers = off`
    keeps a login event trigger (17 and later) from running in its session, the same rule as
    `roles::NO_TRIGGERS`.
  - It is made by `roles` with roll's other roles, on new clusters and at the first start of an
    old one, as `SqlAs::Internal` SQL.
- **The proxy's auth is unchanged in front**: `refuse` (the superuser on the fleet) and `decoy`
  run before routing. A decoy's login on `-pooler` is reported and then passed to PgBouncer,
  because the decoy's learned answers are Postgres's, not PgBouncer's. That wakes the compute, and
  the decoy role, being `NOLOGIN`, gets the lookup's unmatched verifier. Learning PgBouncer's
  answers so the proxy can refuse a decoy alone is a follow-up.

### The proxy's routing

The relay and pooling move out of pg-proxy. What stays is one routing decision, kept abstract so
that a native pg-engine pooler can replace PgBouncer with no change in the proxy:

- `Router::wake(endpoint)` becomes `Router::wake(endpoint, Path)`, where `Path` is `Direct` or
  `Pooled`. pg-proxy's `-pooler` split (`protocol::pooled`) chooses the path, and the connection
  then goes through the same direct relay as today: startup forwarded, `BackendKeyData` watched,
  bytes spliced.
- `ProxyRouter::wake(…, Pooled)` is `ensure_running` and then the endpoint's pooled port. It is
  a new `RouteError::NoPooler`, answered `0A000`, when the compute's image has no `sh.roll.pooler`
  label.
  pg-control knows only "this compute pools on its pooled port". What implements it is the image's
  business, so the label, the port and the behaviour in this section are the contract.
- **Cancel** works as for a direct connection. The key the proxy sees is PgBouncer's, mapped to
  the pooler's address, and PgBouncer routes the cancel to whichever server runs the client's
  query.
- **Counting.** A pooled client isn't a connection for `connection_opened` and
  `connection_closed`, because those keep the compute awake. Its traffic calls a new
  `Router::touch(endpoint)`, at most once every 10 s an endpoint, so `last_active` moves while
  pooled clients work.

### What happens to `ROLL_PG_POOLER`'s relay

It is deleted in the change that lands phase 2b's routing:

- `crates/pg-proxy/src/{pool,relay,pooled,relay_sim}.rs` go.
- So do the pooling parts of `scram.rs`, `Router::pooler` and `Router::role_secret`,
  `Control::role_secret` and its verifier session, `Pooler::end_clients` and `backend_pids`.
- The ignored tests behind "Before the flag goes on" (D, C, E, B) go with them, because they
  test code that no longer exists.
- `roles::app_verifier`'s deterministic salt was there so that pool keys survived re-making the
  role. Nothing needs it now, but it's harmless and stays until someone has a reason to change
  it.
- `ROLL_PG_POOLER` keeps its name and its default (off). On, `-pooler` routes to the compute's
  pooler.

Nothing ever handed out a pooled URL (phase 3 hasn't landed), so no client is moved.

### Branches, wake and scale to zero

- **Isolation comes from the shape.** Each endpoint (a branch's primary, each read replica) is
  its own compute with its own PgBouncer. A pool can only ever reach its own Postgres, and a
  tenant's clients can only use up their own compute's memory and CPU. That is what phase 2's
  ledger, budgets and nine review rounds policed inside rolld.
- **Wake.** A pooled login calls `wake(endpoint, Pooled)`, which is `ensure_running`, under the
  endpoint's lock as today. `wait_ready` also waits for the pooled port to answer. Only then does
  the proxy connect, so PgBouncer never sees Postgres still starting, and
  `server_login_retry = 1` covers a Postgres restart under a running PgBouncer. Measured cost:
  +219 ms for the first query after a cold start.
- **Suspend.** The reconciler suspends as today: no direct connections, and `last_active` older
  than `suspend_timeout_s`. Pooled clients don't hold the compute awake, but their traffic moves
  `last_active`. At suspend, pg-control first sends `SHUTDOWN` to PgBouncer on the admin socket,
  and then stops the container as today. What a client gets then, an error or a closed socket, is
  e2e test 5's to check. **This changes "Decided", 7.** Idle pooled clients still let the compute sleep, but they
  are disconnected when it does. The client's next query is on a new connection, which wakes the
  compute. Driver pools generally replace a connection that fails, but some apps will see one
  failed query after a long idle period, as with a direct `DATABASE_URL` today. Keeping clients connected across a suspend would put the relay back
  in rolld.
- **Restarts, resets, restores and `pending_recovery`** replace the container and its PgBouncer.
  Pooled clients are disconnected, as direct ones are. Phase 2's clients survived these, and
  phase 2b's don't.
- **Live resize** (`Control::resize`, `DockerDriver::set_size`) also sends
  `SET default_pool_size = …` and `SET max_db_connections = …` on the admin socket. Sessions and
  servers stay.
- **Replicas.** `<replica>-pooler` is the replica compute's PgBouncer. The lookup is a read, the
  function and its key reach the standby through replication, and `DISCARD ALL` is allowed on a
  hot standby.
- **A deleted branch's endpoint** makes `wake` return `NotFound` (`3D000`), as today. A branch
  evicted to object storage is suspended, and the next login wakes it.
- **Ending sessions after a rotation.** `end_app_sessions` reads `SHOW CLIENTS` on the admin
  socket and sends `KILL_CLIENT <id>` for the branch role's clients whose `connect_time` is in the
  window (checked: the client gets `admin forced disconnect`). `connect_time` has a resolution of
  a second, so a client that logged in during the second of the rotation is also ended, and it
  reconnects with the new password. The `pg_terminate_backend` SQL then skips PgBouncer's server
  connections (`client_addr IS NULL`: only PgBouncer reaches a branch role over the socket).
- **On the fleet** nothing changes: the endpoint's lease holder runs the compute, and other nodes
  pass the client's connection there as they do for direct ones.
- **The admin socket** is reached the way roll reaches the compute today: `docker exec` of `psql`
  as `postgres` in the container (as `wait_ready`'s `pg_isready` is). It adds no credential.

### Metrics

pg-control reads `SHOW POOLS` and `SHOW STATS` on the admin socket once a minute for each running
endpoint whose pooler has had clients since the last read, and on demand for
`GET /v1/endpoints/{id}`. They feed rolld's EMF metrics and the `pool` object of section 11:

- clients: `cl_active` (connected, including idle ones) and `cl_waiting`;
- servers: `sv_active`, `sv_idle` and `sv_login`, against `default_pool_size`;
- wait: `maxwait`, and `avg_wait_time` between reads;
- transactions: `total_xact_count` between reads;
- prepared statements parsed again: `total_server_parse_count` against `total_client_parse_count`.

Refusals by reason (phase 2's last metric) are in PgBouncer's log only. They aren't counted, and
the log is the compute's container log, as Postgres's is. No SQL text, verifier or key is read or
exported.

### Test plan

E2e tests in `crates/pg-control/tests/e2e.rs`, through `pnpm test:pg`. Phase 2's six tests are
behaviour tests of the pooled URL, so they are kept and pointed at the compute's pooler, with
their assertions changed where the table above says so. Each is one flow, with a small pool
(`default_pool_size` 2) so that servers swap:

1. `pooled_url_shares_backends`:
   - 300 clients share 2 servers.
   - Simple and extended protocol, `COPY` both ways inside a transaction, and a 10 MiB result all
     go through.
   - A cancel reaches the right query.
   - A replica's `-pooler` works the same.
   - Protocol 3.2 asked by libpq 18 is negotiated down, or spoken.
2. `pooled_prepared_statements_follow_the_client`:
   - Two clients prepare `s0` with different texts and alternate on one server.
   - A statement prepared in one transaction runs in the next.
   - psycopg's `DEALLOCATE` with libpq before 17 is checked here.
   - 300 named statements on a server capped at 100 are evicted and parsed again, with no error.
3. `pooled_backend_held_until_idle`: the same as phase 2's, with `idle_transaction_timeout`
   ending the stalled client.
4. `pooled_session_state_is_reset`:
   - With a pool of 1, client B sees none of A's state (setting, `app.*`, role, temporary table,
     advisory lock, `WITH HOLD` cursor, `PREPARE`, `LISTEN`).
   - A's `TimeZone` and, on 18, `search_path` carry to its next transaction.
   - `options=-c …` is refused at login.
5. `pooled_url_lets_the_compute_sleep`:
   - An idle pooled client doesn't keep the compute awake.
   - At suspend it gets the shutdown error.
   - A new connection wakes the compute.
   - A restore ends pooled clients.
6. `pooled_url_logins`:
   - A wrong password, an unknown role, the superuser and `roll_pooler` all get the same answer.
     That answer's SQLSTATE is checked, because PgBouncer's isn't Postgres's `28P01`.
   - A decoy is reported.
   - An issued role logs in until `VALID UNTIL`.
   - After `rotate_app_role`, the old password is refused, and `end_app_sessions` ends the old
     clients only.
   - Two projects' clients reach their own data.

Elsewhere:

- `pooled_throughput` stays as the comparison with this section's numbers.
- The image's build runs in CI with a smoke test: PgBouncer starts as `postgres`, the HBA file
  loads with no errors, and a SCRAM login goes through the pooler on each of 16, 17 and 18.
- The routing's split and `Path` are unit tests in pg-proxy.

### Built (phase 2b)

The code: `deploy/postgres` (the image: `Dockerfile`, `roll-start.sh`, the HBA and ident files,
`pgbouncer.ini`, `check-hba.sh`); pg-proxy's `Path` and `Router::{pooling, touch}`; pg-control's
`Control::wake_pooled`, `roles::POOLER_SQL`, `Config::pool_settings`, `DockerDriver::{ports,
set_pool_size, pooler_clients, kill_pooler_client}` and the endpoint's `pooled_port`. Where it
differs from the design above, for the pg-engine coordinator's review:

- **The build** compiles PgBouncer `--without-openssl --without-cares`, so the one library copied
  into the final image is libevent. Without OpenSSL because the proxy reaches the pooler in
  plaintext on the compute's private network, as it reaches Postgres on 5432 (TLS ends at the
  edge), and Postgres is the pooler's local socket; without c-ares because no name is resolved.
  The tarball's sha256 is checked before it's unpacked. libevent is Alpine's package, signed by
  Alpine but not pinned to a version (the base image is: every major's `IMAGES` entry is pinned
  by its index digest, and the build's `BASE` is that entry).
- **The data directory's HBA file** is the image's too: `roll-start.sh` copies
  `/etc/roll/pg_hba.conf` (and `pg_ident.conf`) over it before every start, and a new cluster's
  initdb gets `--auth-local=scram-sha-256 --auth-host=scram-sha-256`, so it writes no `trust`
  line either (initdb's default is `local all all trust`). A start without `-c hba_file` (another
  entrypoint, a manual `postgres -D`) trusts nothing. The one exception is `empty_offline`'s
  throwaway server (a branch's rows emptied offline): no network, its socket in the container's
  own `/tmp`, and an HBA file of its own there that lets only `roll` in, never the data
  directory's.
- **`check-hba.sh` is an allowlist** (the coordinator's condition on #2317): a record's method is
  `peer`, `scram-sha-256` or `reject`; `include`, `include_if_exists`, `include_dir` and `@file`
  fail; quotes, comments glued to a word and `\` continuations are read as Postgres reads them.
- **The compute's OS user.** pg-control runs computes as the host user that owns their data
  (`--user uid:gid`), which has no name in the image, and `peer` needs one. `roll-start.sh` names
  it `postgres` through the image's own nss_wrapper (by its `.so.0`, which the image's entrypoint
  leaves alone after initdb), for Postgres and PgBouncer both.
- **`pg_hba.conf` has one `peer` line, the pooler's** (`local postgres roll_pooler peer
  map=roll`), then `reject` lines for `roll_pooler` and `roll_pooler_owner` everywhere else
  (local and host, replication too), so whatever their attributes drift to, neither logs in
  another way. The design's `local all roll peer` is gone: roll's own `psql` in the container
  signs in with the project's password, as its sessions through the front do, so a server login
  as `roll` over the socket needs `roll`'s keys whatever the lookup answers. The `127.0.0.1` and
  `::1` lines were covered by `host all all all`, and went.
- **Only `main` is pooled**, not `*`: PgBouncer's `max_db_connections` limits each database, so
  a wildcard would let pools on `postgres` and `template1` add up past `max_connections`. The auth
  query has a database of its own (`roll_auth`, Postgres' `postgres`, two servers), which
  `pgbouncer_hba.conf` rejects for clients, so their pools never starve the pooler's logins.
- **The admin console's user is `postgres`**, the container's OS user, with PgBouncer's own `peer`
  (`admin_users = postgres`): no ident map and no role of its own. It refuses every host line.
- **The lookup's key** for the verifier no proof matches is `roll_pooler_owner`'s own
  `rolpassword` (random, set once), not a `mock_key` table: the function runs as its owner, and a
  table would need a second grant beside the six columns of `pg_authid`. It's never a login: the
  role is `NOLOGIN`, and the lookup refuses it like any role that can't log in. Whoever reads
  `pg_authid` can read it: a superuser, and `pg_read_all_data`'s members (roll secrets' Postgres
  link's roles; not roll's read-only and writer query roles, `roll_ro_…` and `roll_wr_…`, which
  read only what the app's owners read: docs/permissions.md). With
  it they can tell "no such role" from "refused", as they could already read every verifier; no
  login follows, since a proof needs the `ClientKey` behind a `StoredKey`.
- **The fake verifier's iterations are 4,096**, Postgres' default. A tenant's own role made under
  another `scram_iterations` offers another count in the exchange, so it can be told from a
  missing role by that.
- **The lookup also refuses a member of a superuser** (one that could `SET ROLE` to it), through
  `pg_roles`, so its owner's grant stays the six columns.
- **The lookup is made at a compute's first pooled login**, not at every start: direct
  connections never wait for it. A replica checks it's there, and if it isn't, it's made on the
  primary and waited for through replication. When every rule holds it writes nothing; the check
  covers the function (body, `SECURITY DEFINER`, its path, its owner, `EXECUTE` the owner's and
  `roll_pooler`'s only), both roles (attributes, `roll_pooler`'s empty password, no memberships
  either way), the schema (a superuser's, `USAGE` only `roll_pooler`'s) and `pg_authid` (no grant
  but the owner's six columns). Any drift (a restore, an operator's grant) makes the schema and
  function again from nothing, puts the roles and grants back, and checks again; one it can't take
  back fails the login.
- **`ROLL_PG_POOLER`** also starts PgBouncer: a compute runs one only when it's on
  (`ROLL_POOLER=1`) and its image has one (`sh.roll.pooler`). Off, roll's image runs Postgres
  alone.
- **A running pooled query keeps the compute awake.** Pooled clients aren't connections, and
  their bytes either way (a result streaming back too) move the endpoint's last activity. Before
  it suspends a compute with a pooler, the reconciler asks it (`SHOW POOLS`): a server serving a
  client (a query, or a transaction in progress) or a client waiting keeps it up. Idle clients
  don't, and an idle transaction ends after `idle_transaction_timeout`.
- **Suspend sends no `SHUTDOWN`**: stopping the container alone gives a client in a query
  Postgres' `57P01` (fast shutdown; PgBouncer passes it on) and an idle one a closed connection
  (`08006`), measured; a `SHUTDOWN` first gave both the closed connection.
- **Resize** writes the new pool size into the pooler's config and reloads it
  (`roll-pool-size.sh` in the image), so a crash-restart of PgBouncer comes back at it. It runs
  after the compute's size, its metering and the stored size have moved; if it fails the pooler
  keeps the old size (a warning) until the next resize or start.
- **`end_app_sessions`** ends each endpoint's direct sessions first, then its pooler's clients,
  and goes on to every endpoint whatever fails on one, returning the first failure after.
- **A `-pooler` login to a compute whose image has no pooler** is answered `0A000` without
  waking it (the image's label, cached for images pinned by digest). A compute suspended between
  the wake and the read is a `57P03`, to connect again.
- **A replication connection on `-pooler` is refused by the proxy** (`0A000`, pointing at the
  direct URL): it would take a server for good, and one the role may not open (no `REPLICATION`)
  fails the pool's next logins for a second or two (PgBouncer's fast fail after a failed server
  login, measured).
- **Startup options:** PgBouncer 1.25 takes `options=-c <setting>` for a tracked setting
  (`search_path`, `IntervalStyle`) and reports it, rather than refusing it.
- **Every refusal is PgBouncer's `SASL authentication failed`**, the same severity, code and text
  for each case (e2e test 3).
- **Not built yet:** the metrics (`SHOW POOLS`, `SHOW STATS`), and phase 2's tests 3 and 4
  (`idle_transaction_timeout` and the session-state table) against PgBouncer: they test
  PgBouncer's own documented behaviour, so they come with phase 3's guide.

The tests (`crates/pg-control/tests/e2e.rs`, `pnpm test:pg`): `pooled_url_shares_backends` (100
clients on 2 servers, `COPY`, a cancel), `pooled_prepared_statements_follow_the_client` (two
clients' `s0`, a statement across transactions, 20 statements on a server keeping 5),
`pooled_url_logins` (the lookup's grants, every refusal the same one, a decoy, `VALID UNTIL`, a
rotation, each endpoint's port its own, drift taken back), `pooled_url_lets_the_compute_sleep` (a
new cluster's HBA file and the one after a start, a long pooled query keeping the compute up,
clean errors at suspend, wake to the first pooled answer's p95 under 5 s: measured 2.25 s p50 and 2.68 s p95 over ten
wakes, at a host load of about 45, the lookup's first-login SQL included), `the_compute_image_pools_on_every_major`
(16 and 17; 18 is the others'), `a_compute_without_a_pooler_has_no_pooled_url` (`0A000`), and the
ignored `pooled_throughput`. The build's HBA allowlist and `SHOW CLIENTS`/`SHOW POOLS` parsing are
unit tests in pg-control, the `Path` split in pg-proxy.

### What phase 3 then needs

Phase 3 ("Phases", 3) is unchanged in what it hands out, plus:

- the images published and pinned in `IMAGES` (and the fleet's pull path);
- each compute takes the new image at its next start (`ensure_running` reads `Config::image` each
  time): a suspended one when it wakes, a running one when it's restarted;
- the guide's session-state table from this section's table, not section 5's;
- computes running when the flag goes on: one started while it was off has no pooler until its
  next start, and one with `suspend_timeout_s = 0` never gets one. Turning the flag on restarts
  them (or the guide says when the pooled URL starts working).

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
