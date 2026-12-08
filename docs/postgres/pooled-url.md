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
afterwards). Refusing something requires the proxy to see it without parsing SQL, so most of
these are unsupported.

| State | Answer | Why |
|---|---|---|
| Protocol-level named prepared statements (`Parse` with a name) | **supported** | tracked per client and prepared again on whatever backend the client gets (below) |
| SQL-level `PREPARE` / `EXECUTE` | unsupported | seeing it would mean parsing SQL; `DISCARD ALL` deallocates it after the transaction |
| `SET` / `RESET` of a setting | unsupported, except the reported ones below | the backend reports `SET` and `SET LOCAL` with the same `CommandComplete` tag, so the proxy can't tell them apart; `SET LOCAL` and `set_config(…, true)` work inside a transaction, and `ALTER ROLE … SET` / `ALTER DATABASE … SET` apply to every backend at login |
| The reported settings: `application_name`, `client_encoding`, `DateStyle`, `IntervalStyle`, `TimeZone`, `standard_conforming_strings` | **supported** | the backend sends a `ParameterStatus` when one changes, so the proxy keeps the client's value and sets it on each backend the client gets; JDBC and others send several of these at startup |
| `SET ROLE`, `SET SESSION AUTHORIZATION` | unsupported | reset on release; `SET LOCAL ROLE` works inside a transaction; the backend's login role is the pool's own role, so no client can reach another role through it |
| `SET search_path` | unsupported | reset on release; use `ALTER ROLE <role> SET search_path`, which every backend gets at login, or schema-qualified names; `SET LOCAL search_path` works inside a transaction |
| Session advisory locks (`pg_advisory_lock`) | unsupported | released on release, never leaked to the next client; `pg_advisory_xact_lock` works; this is why migrations keep the direct URL |
| Temporary tables | unsupported | dropped on release; `CREATE TEMP TABLE … ON COMMIT DROP` inside a transaction works |
| `WITH HOLD` cursors | unsupported | closed on release; cursors without `WITH HOLD` live inside their transaction anyway |
| `LISTEN` | **refused** | its notifications would silently stop arriving; the proxy sees the backend's `LISTEN` tag and closes the client with `0A000 LISTEN isn't supported on the pooled URL: use DATABASE_URL` |
| `options=-c …` at startup, or startup parameters outside the reported set | **refused** at login | a backend is shared by clients with different startup settings; the error names `ALTER ROLE … SET` and the direct URL |
| Replication connections (`replication=…`) | **refused** at login | not a pooled kind of connection |

The reported settings are the one exception to "`SET` doesn't survive a swap". They are reported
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
- Limits: each client may hold at most 1,000 named statements and 4 MiB of query text. A `Parse`
  past either limit gets `53400 configuration_limit_exceeded`. Message bodies are read up to the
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
| Named statements per client | 1,000 and 4 MiB | rolld flag |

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
  client's own `Parse` sent again, and `SET` of the reported settings with the client's values,
  quoted as literals. None of them names a function or a relation, so the database owner's
  `search_path` can't redirect them. They run as the client's own role.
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
   - A cancel reaches the right query, and the cancelled backend isn't reused.
   - A read replica's `-pooler` URL works the same, `DISCARD ALL` included.
2. `pooled_prepared_statements_follow_the_client`:
   - Two clients both prepare `s0` with different text (tokio-postgres names statements `s0`,
     `s1`…). With `pool_size` 1, they alternate hundreds of executions, and each gets its own
     results.
   - A statement prepared in one transaction runs in the next, on another backend.
   - `Close`, then preparing the same name again, works.
   - SQL `DEALLOCATE ALL` in the middle doesn't break the next `Bind`.
   - The 1,001st named statement gets `53400`.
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

The code: `crates/pg-proxy/src/{scram,pool,relay,pooled}.rs`; pg-control's `Control::role_secret`
and `end_app_sessions`; rolld's `ROLL_PG_POOLER`. Where it differs from the design above, for the
pg-engine coordinator's review of what clients see:

- **Protocol 3.2 is spoken to clients**, with a 32-byte cancel key (section 6's first line);
  backends are opened with 3.0. A client asking for more than 3.2, or for `_pq_.` options, gets
  `NegotiateProtocolVersion` with 3.2 and the options declined.
- **A client's `Parse` is always forwarded** under a new name of the proxy's own (`_roll_p<n>`,
  never reused on a backend), rather than answered with the proxy's own `ParseComplete` when the
  backend has the same statement: after `DISCARD ALL` a backend has only the current holder's
  statements, so the shortcut would rarely apply, and a reply of the proxy's own in the middle of
  a pipeline would have to be ordered against the backend's. A `Close` of a statement is sent as a
  `Close` of a portal no client names, which answers `CloseComplete` in order and leaves the
  statement for other clients.
- **The client's unnamed statement is carried too**: a driver that prepares unnamed and binds in a
  later `Sync` (pgx's describe-exec) gets it prepared again on its next backend. A simple query
  drops it, as Postgres does.
- **Answers the proxy gives itself** (a named statement past the limit, a duplicate name, an unknown
  statement, `Close` or `Sync` with no backend held) are an `ERROR`, then messages are dropped to
  the next `Sync`, as Postgres does, when the client holds no backend. Holding one (inside a
  transaction or mid-pipeline), the backend would have to fail the transaction too, which the proxy
  can't make it do: the client is closed with that `FATAL` code instead.
- **At login** a client is told the pool's `ParameterStatus` values when its startup settings match
  them (tokio-postgres' and libpq's usually do), with no backend; otherwise a backend sets them
  and reports them, so a bad value is the login's error as directly. Every reported setting the
  client was told and a later backend says otherwise is told again (`is_superuser` and
  `session_authorization` after a `SET ROLE` that the reset undid, for one).
- **Startup parameters**: `extra_float_digits` of 1 or more is taken (every such value prints the
  same), and `replication` with a false value; anything else outside the reported settings is
  refused with `0A000`.
- **Rotation**: `end_app_sessions` leaves the pooled backends' processes to the pool (it passes
  their pids) and ends the pooled clients that logged in in the window. An idle backend that died
  anyway is noticed when it's next handed out (it said something, or closed) and replaced.
- **The superuser and `rolsuper`/`rolreplication` roles** are refused with `28000` only after a
  valid proof, so the refusal says nothing to someone without the password; a wrong one is
  `28P01` as for any role.
- **E2e test 6** tells two projects' backends apart by a row each project's role wrote, not by
  `system_identifier` (`pg_control_system()` isn't the app role's to call).
- **The reset stays `DISCARD ALL`** ("Decided", 2), measured against the same reset without
  `DEALLOCATE ALL` (`Reset::KeepStatements`: `CLOSE ALL`, `SET SESSION AUTHORIZATION DEFAULT`,
  `RESET ALL`, `UNLISTEN *`, `pg_advisory_unlock_all()`, `DISCARD PLANS`, `DISCARD TEMP`,
  `DISCARD SEQUENCES`) by `pooled_reset_benchmark` in `crates/pg-control/tests/e2e.rs`: 8 pooled
  clients, `pool_size` 4, a 0.25 CU compute, each client running three prepared statements in
  turn, one transaction each, 3 s a run, on the shared dev server (1-minute load about 27 from
  other work), 2026-12-08:

  | Reset | Run 1 | Run 2 | Run 3 | Median |
  |---|---|---|---|---|
  | `DISCARD ALL` | 697 | 659 | 632 | 659 transactions/s |
  | without `DEALLOCATE ALL` | 476 | 505 | 554 | 505 transactions/s |

  Keeping the statements was 23% slower, not 20% faster: its reset is eight statements where
  `DISCARD ALL` is one, and preparing a statement again costs less than that. The numbers are
  noisy (other threads' load), but the order held in every run.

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
