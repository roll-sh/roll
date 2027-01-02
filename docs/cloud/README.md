# roll cloud: every product on one fleet

How roll runs as a hosted service: one fleet of identical `rolld` nodes on AWS in us-east-1,
every node running every product, Cloudflare in front, and no downtime for scaling, updates or a
lost node or zone. This is the design every part of the deployment is built against; the status
of each part is at the end.

```
  customers: browsers, git, psql, redis-cli, Kafka/CQL/AMQP/MQTT clients, S3 SDKs, agents
          │ HTTP (proxied)                              │ TCP (DNS only)
     Cloudflare: DNS for roll.sh and roll.site, WAF, cache, the CDN Worker
          │                                             │
     AWS Network Load Balancer, 3 zones, TCP passthrough, PROXY protocol v2
          │
   rolld   rolld   rolld   …   ECS on Graviton EC2, one node per instance, autoscaled
     TLS ends here (SNI picks the product and the tenant); any node accepts any connection
     and hands it to the owner of what it names
          │                    │                         │
   DynamoDB: who's alive,   S3: all data (the source   the system database: a roll postgres
   who owns what            of truth for every product) database on the fleet (catalogs, accounts)
```

## Principles

- **One fleet, one binary.** Every node runs the same `rolld` with every product on. There is
  no per-product server group to deploy, scale or patch. A product can be switched off for the
  whole fleet with a setting (`ROLL_PRODUCTS`; "Products").
- **Everything has one owner, and ownership moves.** Each tenant resource (a repo, a Postgres
  endpoint, a Redis database, a NoSQL database, a Kafka cluster, a storage account, a queue, a
  tasks tenant) has one owner node at a time, held through a lease. Any node accepts a request or
  connection, finds the owner and forwards it. A stopping node hands everything it owns to the
  others before it exits; a dead node's leases lapse and the others take over. This is roll
  code's cluster design (docs/code/cluster.md), lifted out for every product.
- **S3 is the source of truth.** Node disks are caches. A node can be replaced at any time.
- **Correctness never depends on leases.** Leases are about where work runs. Every write that
  must not happen twice is fenced (a compare-and-swap in the database, or a create-only object
  in S3), so two nodes that briefly both believe they own something can't corrupt it.
- **Nothing the fleet needs to start lives on the fleet.** Membership and leases are in
  DynamoDB, a serverless AWS service. The system database is a roll postgres database whose owner
  is chosen through DynamoDB like everything else, so the fleet can boot, and recover from a full
  outage, with nothing but DynamoDB and S3.

## Coordination: DynamoDB

One on-demand table, `roll-cluster` (partition key `pk`, sort key `sk`), replicated across three
zones by AWS:

| item | pk / sk | what |
| --- | --- | --- |
| node | `node` / `<node id>` | advertise URL, version, zone, draining flag, incarnation, heartbeat token (`hb`), takeover generation (`gen`), release counter |
| lease | `lease` / `<key>` | holder node and its incarnation, epoch, free flag, record version |
| singleton | `lease` / `singleton:<name>` | one-per-fleet jobs (ACME, GC per bucket, the land forwarder) |

- **No clocks are compared.** DynamoDB has no server clock, so liveness works like the AWS
  DynamoDB lock client: the holder rewrites a record version number (a random token) every
  heartbeat; a contender that watches a record and sees the same version for a full lease
  duration, on its own monotonic clock, may take it with a conditional write on that version and
  a bumped epoch. Holders stop acting at lease minus a safety margin since their last successful
  renewal, on their own monotonic clock (self-fencing), as on Postgres. The takeover is a
  transaction that also checks the holder's node item still carries the watched token and bumps
  its `gen`, so a renewal that lands after it fails and the holder re-reads its leases.
- **Renewals are per node, not per lease.** A node heartbeats its `node` item; a lease is valid
  while its holder's node item is live and the epoch is unchanged, so the table's write rate is
  nodes × heartbeat rate, not leases × rate. Placement is rendezvous hashing over live nodes.
- Cost at test scale: a few million writes a month, about $1–3.
- Single-node and local development keep using the in-process (or Postgres) backend:
  `roll-cluster` has a backend trait with `Memory`, `Postgres` (roll code's original tables, on
  the database's clock) and `DynamoDb` implementations (docs/code/cluster.md, "Backends").

## Shared state: the system database

Catalogs, accounts, tokens and every product's control-plane metadata move off per-node SQLite
files into one database through `code-sql` (SQLite on a single node, Postgres in a cluster; SQL
written once in SQLite's dialect), as roll code's did.

- In the cloud it's a roll postgres database on the fleet: lease `system:pg`, always on, a hot
  standby on a second node, point-in-time recovery from S3.
- `ROLL_SYSTEM_DATABASE` takes any Postgres URL, so the fleet also runs on an outside Postgres
  (CI and local clusters use `postgres:18-alpine`). A managed Postgres's URL works as its console
  gives it: `sslmode=verify-ca`/`verify-full` and `sslrootcert` (`system` or a file) are read as
  libpq reads them (`code_sql::pg_config`); TLS always verifies the chain and the host name.
- roll code keeps its data there (schemas `code_store` and `code_control`) unless
  `ROLL_CODE_DATABASE` names a Postgres of its own (docs/code/cluster.md, "Code's database").
- Boot order: nodes join through DynamoDB → the `system:pg` owner starts the system database from
  S3 → products connect → tenant resources get owners on first use or from their leases.

`ROLL_SYSTEM_DB_CONNECTIONS` caps direct sessions across the whole node. The supervised
processes split it during [a swap](../../deploy/cloud/README.md#swaps). At seven, the serving
process gets four and the incoming process three until the old one exits. Each needs one
session for queues when enabled (including its notifications), one shared `code-sql` LISTEN
session and at least one for SQL. The fleet uses DynamoDB for membership. Postgres membership
reserves another session per process for leases and placement, so with queues it needs eight
per supervised node. Health and the ready file use no SQL. Synchronous pool waits yield the
Tokio worker so the health route can still run.
A pool that needs a connection while the process has all it may have gets the one that has been idle for longest, whichever product's it
was (`code_sql::limit_connections`): set up as its own in one round trip, for up to 20 minutes after it was opened. Only between pools with the
same URL and `ROLL_CODE_DB_CA`: the others close it and log in anew. Who waits
for one stands in line. After 100 ms the next connection that comes back is the first one's, even if its own pool is asked without a break.
With `ROLL_SYSTEM_DB_SESSION_SECONDS` each is closed once nobody uses it and it's about so old (between three quarters of that and five:
not all at once). One that the server ends while nobody uses it is only counted: the line `system database` has both, `closed_old` and
`ended_idle`.

**When it doesn't answer** (`code_sql::Patience`): a call that has waited a second, with no answer to any other either, has one asked
whether the database is there: on a connection of its own, outside the cap, which has two seconds to log in and answer `SELECT 1`. After
two in a row without an answer, about five seconds in all, whoever waits is let go, and nobody waits until it answers again: requests
that need it get 503 with `Retry-After` (a write that was being committed is asked about afterwards, and whoever made it hears if that
can't be told). It's asked again every second, beside one question that has longer and longer (up to 15 seconds), and every ten seconds
one call goes through as if nothing were. **Any answer, on any connection, says that it's there**: one that is only slow refuses nobody. Once somebody has to ask, at most 256 calls go on waiting and one more is refused; while there are answers nobody is, however many they are. And a statement is waited for ten seconds longer than it may take there (a minute).
The log says when it begins and when it's over, and `SystemDatabaseAway` counts it ("Metrics"). `ROLL_SYSTEM_DB_SUSPECT_MS`, `_CHECK_MS`,
`_AGAIN_MS`, `_WAITING` and `_BEYOND_MS` change these numbers.

A login or a name that couldn't be looked up is never answered as a wrong one, nor let in: HTTP gets the 503, and every wire
protocol its own "try again". Usage that couldn't be written is in the next sample (roll apps' isn't kept: docs/apps/README.md,
"Observability and cost").

**What each product needs the system database for**, on an ordinary read or write:

| product | asks it for | what doesn't ask it |
| --- | --- | --- |
| redis, nosql | each login (over HTTP that is each request) | connections that are logged in |
| postgres | each new connection through the proxy, waking a compute | open connections |
| mysql | each login, and waking after a sleep | open connections of a database that is awake |
| sqlite | the token, on every request | nothing |
| search | waking a cluster | a cluster that is awake |
| streams | each acknowledged write (the row of its write-ahead log object), committed offsets, a group's first member, transactions, logins | fetching on open connections |
| queues | declaring and changing queues, users and bindings | publishing and consuming |
| tasks | the list of Tasks servers | everything else |
| storage | the gate, for `/v1/storage` | S3 |
| code, packages, and the API's gate for everyone | every request: who asks is looked up each time, never remembered | `/healthz`, `/v1/info` |

`DbBudget` sets per-pool ceilings. Either code pool may borrow a second session for an
independent request while a query is slow. All pools compete for the same remaining slots.
Use the direct Postgres endpoint. LISTEN, session advisory locks on write retries, schema
search paths and prepared statements all rely on session state.

## Ownership keys

| product | key | notes |
| --- | --- | --- |
| code | `<repo id>`, `agents:<owner id>` | built (roll-cluster); repo leases keep their bare ids so a running Postgres cluster upgrades in place |
| postgres | `pg:project:<id>`, `system:pg` | built, on roll's engine: a project's computes run on its owner, connections are spliced there ("Postgres on the fleet"); `pg:storage` meters storage; `system:pg` is designed |
| redis | `redis:db:<id>`, `redis:db:<primary>#<replica>` | built: the owner serves RESP and REST; others splice connections to it; a replica is placed as a standby of its primary ("Redis on the fleet") |
| nosql | `nosql:db:<id>` | the database's owner loads it; opens and manifest writes are fenced by compare-and-swap in S3 |
| sqlite, mysql | `sqlite:db:<id>`, `mysql:db:<id>` | built, not run on the fleet yet (they wait for a security review): the owner opens the database, storage fences whoever had it before; purging and garbage collection on one node (`singleton:databases-housekeeping`) (docs/databases/README.md) |
| streams | `stream:cluster:<id>` | a tenant's whole Kafka cluster on one owner (the stream SASL maps a key to); acknowledged once in the owner's write-ahead log in S3; per partition later (`crates/stream-broker/README.md`, "On the fleet") |
| storage | `storage:meta` | built: one metadata log for the deployment, a hot standby following it (docs/storage/architecture.md, "Many nodes"); `storage:account:<id>` (a log per account) is designed there, not built |
| queues | `mq:<vhost>/<queue>` (`#<n>` per partition after the first) | built: every node serves every client (stream clients too, as one virtual node) and forwards to each queue's owner over the internal RPC (no splice); logs in S3 Standard, fenced by put-if-absent (docs/queues/architecture.md, "Many nodes") |
| search | `search:cluster:<name>` | built: the owner loads the cluster from object storage and serves it; any node's REST port and the edge forward a request to it (`Cluster::dispatch`, `/internal/search/rest`); an unloaded cluster's lease is given up; writes are fenced by ownership markers in S3, acknowledged once the WAL batch is in S3 (docs/search/architecture.md, "On the fleet") |
| tasks | `tasks:cell:default` | built: the log store cell's leader (replaces the cell's own S3 lease; fencing stays in the log), hot standbys following the log (deploy/aws/README.md, "On the roll cloud fleet"); what each Tasks server is called is in the system database (schema `tasks`); `tasks:tenant:<id>` needs more cells and a tenant catalog, designed there, not built |

## The edge

- **Cloudflare** hosts DNS for both zones. HTTP for the dashboard, the API and roll.site goes
  through Cloudflare's proxy (TLS mode Full (strict), WAF, cache). Everything that is a raw TCP
  protocol, or whose bodies can pass Cloudflare's 100 MB request limit (git pushes, S3 uploads),
  is DNS only and goes straight to the NLB.
- **The NLB** passes TCP through on every port, across zones, with PROXY protocol v2 so nodes see
  client addresses. Nothing terminates TLS before rolld.
- **rolld terminates TLS** (rustls) on every public listener and picks the certificate, the
  product and the tenant from SNI. Postgres accepts both the SSLRequest upgrade and direct TLS
  (`sslnegotiation=direct`), and clients without SNI can name the endpoint in
  `options=endpoint=<id>`, as on Neon.
- **Certificates** are Let's Encrypt wildcards issued over ACME DNS-01 through the Cloudflare
  API, by one node at a time (singleton `acme`), stored sealed in S3 (`system/certs/`) and
  reloaded by every node without a restart. Renewal starts 30 days before expiry.
- **Forwarding** to the owner is a signed internal hop on the private network: HTTP requests are
  forwarded as in roll-cluster (`Cluster::dispatch`); TCP connections are spliced after the first message that names
  the tenant (startup packet, AUTH/HELLO, SASL, CQL STARTUP/AUTH). Queues' connections aren't
  spliced: a connection's queues (and a stream connection's streams) can each have a different
  owner, so the node serves the connection itself and forwards each queue's operations to its
  owner.

### Hostnames

| hostname | what | Cloudflare |
| --- | --- | --- |
| `roll.sh` | the site and dashboard (`/dashboard`), public repo pages (`/<owner>/<repo>`) | proxied |
| `roll.sh/<owner>/<repo>.git` | git smart HTTP; the edge sends `.git` paths straight to code, not through the dashboard | proxied |
| `git.roll.sh/<owner>/<repo>.git` | the same, without Cloudflare's 100 MB request limit (big first pushes) | DNS only |
| `api.roll.sh` | every product's HTTP API, MCP, agents' WebSocket | proxied |
| `<id>.pg.us-east-1.roll.sh:5432` | Postgres endpoints | DNS only |
| `<id>.redis.us-east-1.roll.sh:6379` (TLS), `https://<id>.redis.us-east-1.roll.sh` (REST) | Redis | DNS only |
| `<id>.kafka.us-east-1.roll.sh:9092` (TLS + SASL), HTTPS REST on 443 | streams | DNS only |
| `<id>.nosql.us-east-1.roll.sh:9042` (TLS), HTTPS Alternator on 443 | nosql | DNS only |
| `https://<id>.sqlite.us-east-1.roll.sh` | roll sqlite: libSQL over HTTP and WebSocket (not served yet) | DNS only |
| `<id>.mysql.us-east-1.roll.sh:3306` (MySQL's own TLS) | roll mysql (not served yet) | DNS only |
| `https://<cluster>.search.us-east-1.roll.sh` | search: the Elasticsearch REST API (the label names the cluster) | DNS only |
| `<vhost>.mq.us-east-1.roll.sh` 5671 AMQPS, 8883 MQTTS, 61614 STOMP TLS, 5551 streams (TLS), 443 web | queues: one hostname per vhost (below) | DNS only |
| `tasks.us-east-1.roll.sh` | tasks API (`/v1/tasks`, every other Tasks server at `/t/<id>/v1/tasks`) | DNS only |
| `s3.us-east-1.roll.site`, `<bucket>.s3.us-east-1.roll.site` | S3 API (path and virtual-host style) | DNS only |
| `<bucket>.roll.site`, custom domains | public buckets and sites (the CDN Worker) | proxied |
| `chg-<id>.roll.site` | code previews | proxied |
| `<slug>.up.roll.site` | roll apps' services (docs/apps/README.md; served with `Apps=true`) | DNS only |
| `sbx-<machine>-<port>.roll.site` | sandboxes' previews | proxied |
| `origin.us-east-1.roll.sh` | the region's NLB, the target of every DNS-only record above | DNS only |

- **roll.sh** is the product; **roll.site** serves only user content: anything a user uploaded
  or built that a browser could render (objects, presigned S3 URLs, previews, sites). Nothing
  there shares cookies, origin or reputation with the dashboard, the way S3 lives on
  amazonaws.com rather than amazon.com. roll.site goes on the Public Suffix List.
- Raw file content from the API (`api.roll.sh`, e.g. a repo's raw files) is served as
  `text/plain` or an attachment with `X-Content-Type-Options: nosniff`, never as HTML.
- **Hostnames customers connect to directly carry the AWS region** (`us-east-1`). Connection
  strings live in customers' code and can never be renamed, the region tells them where to run
  their apps for low latency and no cross-region transfer, and it's the region S3 clients sign
  with. Each region is one wildcard record per product (`*.pg.us-east-1.roll.sh` and so on)
  pointing at that region's NLB: no per-tenant DNS records and no global router.
- Global or Cloudflare-proxied names carry no region (`roll.sh`, `api.roll.sh`, `git.roll.sh`,
  `<bucket>.roll.site`, `chg-<id>.roll.site`): the API routes to a resource's region, and
  Cloudflare can send a proxied request to the right region when there is more than one.
- roll.cloud isn't needed. If it's bought, it only redirects to roll.sh.
- **Queues' `<vhost>`** is the vhost's DNS label: its name when that is one (lowercase letters,
  digits, inner hyphens, at most 63), `default` for `/`, else the name lowercased with each run of
  other characters made one hyphen (`mq_control::host_label`). A vhost is queues' tenant (its own
  user, one connection string per protocol: docs/queues/README.md, "A vhost per app"). The edge
  routes every `*.mq.<region>.<domain>` the same way and neither SNI nor the label picks the
  tenant: every node serves every vhost, and a connection opens the vhost its connection string
  names (AMQP's and STOMP's path, MQTT's `vhost:user`, the stream protocol's `Open`). The name
  is what the stream protocol hands back as its one virtual node, and what connection details
  print.

### The edge in rolld

`crates/roll-edge` is the edge; `crates/rolld/src/edge.rs` runs it in front of the products
when `ROLL_EDGE=1` (without it rolld is unchanged).

| listener | what happens |
| --- | --- |
| 8443 (HTTPS) | HTTP/1.1, routed by `Host`: `roll.sh` → `ROLL_DASHBOARD_UPSTREAM` (streamed, WebSockets included) except `/<owner>/<repo>.git/…` → code's git routes; `git.roll.sh` → code's git routes; `api.roll.sh` → rolld's API router; `<id>.redis.…` → Redis REST; `<id>.kafka.…` → the streams HTTP API; `<id>.nosql.…` → Alternator; `<cluster>.search.…` → the search REST API (run on the cluster's owner); `<id>.mq.…` → web-STOMP or web-MQTT by `Sec-WebSocket-Protocol`, else the queues HTTP API; `tasks.…` → tasks (`/v1/tasks/…`, `/t/<tenant>/v1/tasks/…`, `/_roll/tenants`; run on the cell's leader); `s3.…`, `<bucket>.s3.…` → the S3 server; `chg-<id>.roll.site` → code previews. `<bucket>.roll.site` answers 404 at the origin: it is served by the CDN Worker. |
| 5432 | `SSLRequest` → `S` → TLS, or TLS straight away (`sslnegotiation=direct`, ALPN `postgresql`); `GSSENCRequest` → `N`; a startup packet in the clear is refused (`08P01`); cancel requests may come in the clear. The endpoint is the server name's `<id>`, else `options=endpoint=<id>`; naming two different ones is an error. |
| 6379 | TLS, then Redis: the server name's first label is the database, and the connection is spliced to its owner right after the handshake (without a server name, from its first AUTH or HELLO … AUTH on). |
| 9092 | TLS, then Kafka; metadata names the server name the client used (one virtual broker per hostname), never a node address. |
| 9042 | TLS, then CQL with the server name (the database is its first label). |
| 5671, 8883, 61614, 5551 | TLS, then AMQP (0-9-1 and 1.0), MQTT, STOMP and the RabbitMQ stream protocol, served by this node, each queue's operations forwarded to its owner. On 5551 the connection sees one virtual node at the server name and port the client used (the default vhost's name without SNI): `Metadata` names it as every stream's leader, never a node address. |

- **Client addresses** come from the PROXY protocol header (v1 or v2, at most 512 bytes after
  the fixed part, read under the handshake deadline). On the HTTPS listener handlers get it as
  `ConnectInfo` and in `X-Forwarded-For` (whatever the client sent is dropped). For a proxied
  hostname whose peer is a Cloudflare address, `CF-Connecting-IP` is the client; the ranges are in
  `roll-edge/src/trusted.rs` and `ROLL_EDGE_CLOUDFLARE_IPS` replaces them.
- **Authenticated origin pulls.** Proxied hostnames (`roll.sh`, `www.roll.sh`, `api.roll.sh`,
  `*.roll.site`) are handshaken only with Cloudflare's origin-pull client certificate (the CA is
  `roll-edge/src/cloudflare-origin-pull-ca.pem`, valid to 2029-11-01; `ROLL_EDGE_ORIGIN_PULL_CA`
  replaces it), and a request naming one of them on a connection that didn't show it gets 403,
  whatever the TLS server name was. DNS-only hostnames ask for no client certificate.
- **Certificates**: sets of their own, so roll.sh and roll.site never share one (`*.sqlite` and
  `*.mysql` are in a third, `databases`): `roll.sh`, `api.roll.sh`,
  `git.roll.sh`, `tasks.us-east-1.roll.sh` and `*.{pg,redis,kafka,nosql,mq,search}.us-east-1.roll.sh`;
  and `*.roll.site`, `s3.us-east-1.roll.site`, `*.s3.us-east-1.roll.site`. Bucket names with
  dots aren't covered by the wildcard and use path style, as on S3. They're stored sealed under
  `ROLL_SECRET_KEY` (`system/certs/{product,site}.sealed`, plus the ACME account), every node
  polls them (`ROLL_EDGE_CERT_POLL_S`, 600) and installs a new one without a restart, and the node
  holding the `acme` singleton orders what's missing or within 30 days of expiry (backing off an
  hour after a failed order). `roll_edge::certs::Singleton` is the seam for roll-cluster's
  `singleton(name)`; rolld passes `LocalSingleton` until the merge.
- **Healthy** (`/healthz` 200) once a certificate is loaded and roll's policy was read
  (docs/permissions.md, "Guardrails"; a build that can't understand the stored one never is, and a
  swap gives it up), then the repos its guardrails name are known, waited for a minute at most, and
  until SIGTERM. A read that fails later changes nothing here. The
  container's own check asks it too (`deploy/cloud/health.sh`), so a task that can't read the policy
  after it starts is replaced whole, with the products that don't need one. On SIGTERM, in this
  order (`roll_edge::drain`), so a client moves once: `/healthz` fails at once; the public
  listeners keep accepting and serving for `ROLL_EDGE_DRAIN_DELAY` (40 s) while the NLB takes the
  node out, with the dashboard's server beside them until then, and each HTTP answer closes its
  connection (Cloudflare keeps busy ones for good; the NLB moves only new ones); they stop accepting (a late
  connection would hang on the socket the supervisor holds, so the delay outlasts the NLB), and
  the HTTP connections they took close with their next answer, the silent ones after 3 s (10 s in a
  swap, where there is no delay); beside that the products drain, each
  closing its own tenants' connections gradually as it hands them off (Redis over 2 s, CQL over
  a second, queues over the 5–10 s after their queues moved, since their connections don't need to
  move); only then does the edge close the TCP connections still open, the ones no product
  here owns (spliced on to another node, or never past their first message). Tested with real
  clients by `redis-control/tests/cluster.rs::a_drain_hands_a_busy_database_over_losing_nothing`
  and `nosql-control/tests/cluster.rs::a_drain_hands_databases_over_with_nothing_lost`.
- **Forwarding TCP** to a tenant's owner: `roll_edge::splice::connect(owner_url, signer, hop)`
  opens an HTTP upgrade to the owner's `/internal/edge/splice` (HMAC-SHA256 over the hop and the
  time under the cluster secret, 60 s skew); the product writes the bytes it already read, then
  copies both ways. A node waits a bounded time for the owner: 1 s for the connection, 5 s for
  the hop. Until then nothing of the client's was sent, so the product asks again who the owner
  is, for about a lease, and then closes the connection; after the first byte it is never sent
  to another. (Postgres' owner says first whether it takes a connection, `pg_proxy::passed`: until a compute may have had
  the client's start, it can go to the next.) A connection that was passed on ends once the owner's node is gone
  (`roll_cluster::Cluster::attach`: no member, and no answer from it, 9 to 14 s after it died),
  and the client comes back. However many wait for an owner, a node asks the lease store for it once at
  a time and each answer holds for a tenth of a second or a little longer (`Cluster::route_async`). The owner hands the stream to the handler its product registered:
  Postgres's (the proxy, with the endpoint as named), Redis's, CQL's and Kafka's (`kafka`:
  spliced after SASL, the tenant is the stream the connection authenticated as, the server name
  carries the `host:port` the client was told). The route is on every cluster node's internal
  API, with the edge or without (rolld's own Redis, CQL and Kafka ports splice too;
  `rolld/src/edge.rs`, `splice_routes`).
- **Dev mode**: `ROLL_EDGE_CERT_DIR` serves its `<name>.crt`/`<name>.key` pairs (reloaded when
  they change) and writes a self-signed certificate for every edge name when it has none; origin
  pulls are off unless `ROLL_EDGE_ORIGIN_PULL=1`. Every listener's address is a setting
  (`ROLL_EDGE_HTTPS`, `ROLL_EDGE_PG`, `ROLL_EDGE_REDIS`, `ROLL_EDGE_MYSQL`, `ROLL_EDGE_KAFKA`, `ROLL_EDGE_NOSQL`,
  `ROLL_EDGE_AMQPS`, `ROLL_EDGE_MQTTS`, `ROLL_EDGE_STOMPS`, `ROLL_EDGE_MQ_STREAM`; `0.0.0.0` and
  the public port by default), so a laptop can run it next to a local Postgres. `ROLL_EDGE_HTTP`
  (unset by default) adds plain HTTP: ACME HTTP-01 answers for roll apps' custom domains
  (`ROLL_APPS_TLS=acme`, docs/apps/README.md) and a redirect to HTTPS for the rest.
- With the edge on, rolld points the products' own names at the edge's unless they're set:
  `ROLL_S3_DOMAIN`, `ROLL_S3_PUBLIC_ENDPOINT` (`https://s3.<region>.<site domain>`, the endpoint
  storage shows), Alternator's domain, `ROLL_CODE_PREVIEW_DOMAIN` (`roll.site`), roll code's
  public, git and web URLs; its own plain Kafka listener moves to `127.0.0.1:19092` if it would
  take the edge's port.
- Connection details name the public hostnames over TLS (`rolld/src/edge.rs`, `Public`), never a
  node's own listeners: nosql `<id>.nosql.<region>.<domain>:9042` with `tls: true` and the
  server name, Alternator `https://<id>.nosql.<region>.<domain>`, no shard-aware or REST port;
  streams `<stream id>.kafka.<region>.<domain>:9092` with `SASL_SSL` and
  `https://<stream id>.kafka.<region>.<domain>/v1/streams/<id>`; Postgres
  `<endpoint>.pg.<region>.<domain>:5432` with `sslmode=require`; Redis
  `rediss://…@<id>.redis.<region>.<domain>:6379` ("Redis on the fleet"); queues
  `amqps://…@<vhost>.mq.<region>.<domain>:5671/<vhost>`, `mqtts://…:8883`,
  `stomp+ssl://…:61614/<vhost>`, `rabbitmq-stream+tls://…:5551/<vhost>` and
  `https://<vhost>.mq.<region>.<domain>`, with no plain AMQP and no management port (the overview's
  `endpoints` are the default vhost's). Tested by `rolld/tests/edge.rs`, which also runs a stream
  client over TLS through the edge.

## Deploys, scaling and failure

- **Pipeline** (`.github/workflows/deploy.yml`): every merge to `main` builds one arm64 image
  (rolld plus the dashboard), pushes it to ECR through GitHub OIDC (no stored AWS keys), then:
  1. **canary**: one node of the new version joins the fleet and takes its share; it bakes for
     10 minutes while alarms watch errors (HTTP 5xx), p99 latency, failed lease handoffs, lease
     takeovers, TCP resets, crashed or unhealthy nodes and the healthy-node count ("Metrics");
  2. **roll**: the rest are replaced one at a time, each new node healthy before the next old one
     stops;
  3. **rollback**: any alarm, failed health check or ECS circuit breaker puts the previous image
     back the same way.
- **The dashboard during a roll.** A page can come from a node of one build and its chunks from
  a node of another. Each image carries the last 10 builds' assets, for tabs older than the node,
  and every build's own are in the data bucket (`dashboard/assets/`, uploaded before it rolls,
  kept 30 days), for pages newer than the node: a local miss is that one object, fetched with the
  task role and cached for good, and a real miss is a 404 nothing caches
  (`apps/dashboard/assets.mjs`, deploy/cloud/README.md "Deploys").
- **Version skew.** Old and new nodes run side by side during a deploy. Schema migrations are
  expand-then-contract (add now, remove a release later), internal routes accept the previous
  version's shapes, and a node refuses to start against a schema newer than it understands.
  **Before going back past the version that gives roll queues' vhosts ids:** older nodes don't know the mark
  of a vhost that's being deleted. One whose deletion was cut short is used on as if nothing were, and the
  next upgrade deletes it, with its messages, after five minutes. So look for them first, and after a
  rollback that came by itself: `SELECT key FROM mq.mq_meta WHERE kind = 'vhost' AND value->>'deleting' IS NOT NULL`
  in the system database. One that's to go: delete it once more on the older version. One that's to stay,
  because people have used it since: take the mark off before the upgrade, with
  `UPDATE mq.mq_meta SET value = value - 'deleting' WHERE kind = 'vhost' AND key = '<vhost>'`. (Older nodes
  don't read it, so they needn't hear of that.)
- **Stopping a node** (deploy, scale-in, Spot interruption): it fails its health check, waits for
  the NLB to deregister it, hands every lease it holds to the others (each product drains:
  requests in flight finish, connections are closed gradually so clients reconnect through
  another node), then exits. Stop timeouts exceed drain time plus margin.
- **A dead node or zone**: its leases lapse within about 10–15 s and the others take over.
  Acknowledged writes are never lost. ECS replaces the capacity in healthy zones.
- **Scaling**: the ECS capacity provider and the instance group grow on CPU, memory and
  connection count, with a floor of one node per zone. Spot instances take part; their two-minute
  notice starts a drain.

## Isolated work

Code checks, previews and agent sandboxes run customer code. On the fleet each run is its own
Fargate task (ECS `RunTask`, a Firecracker microVM), with a task role that can do nothing and no
way into the fleet's network: customer code never runs on a fleet node or through a Docker
socket. One node and local development keep running checks and previews as Docker containers on
the host (`ROLL_CODE_RUNNER=docker`, the default), exactly as before.

- **One seam.** `code_preview::Isolation` (`crates/code-preview/src/isolation.rs`) prepares a
  job's container with its tree, runs a check to its exit with its output, starts a preview and
  says where it answers, and removes everything of a run by name. `Docker` (the `docker` CLI) and
  `Fargate` (`fargate.rs`, aws-sdk-ecs) implement it; the callers keep the guarantees: a fork's
  code waits for `approve-run`, a check's timeout covers its run and then everything it made is
  removed (again a minute later, for a `RunTask` cut short), and the tree comes from
  `Code::checkout`, only read while it's packed. Sandboxes keep their own seam
  (`SandboxBackend`): `code_preview::sandbox::FargateSandboxes` is its Fargate backend
  (`ROLL_SANDBOX_BACKEND=fargate`). With `ROLL_CODE_RUNNER=fargate` rolld refuses the docker
  sandbox backend.
- **A task** is three containers from a template task definition in the stack (`<stack>-check`,
  `-preview`, `-sandbox`; arm64): `fetch` and `guard` run roll's small image (`roll-fetch`,
  `crates/roll-fetch`, pushed as `fetch-<tag>`), `run` is the customer's image. The image is the
  one thing `RunTask` can't override, so rolld registers a copy of the template per image (family
  `<template>-<hash of template and image>`), once, and reuses it. CPU and memory are task
  overrides rounded up to a Fargate size. Checks run on Fargate Spot when `ROLL_CODE_FARGATE_SPOT=1`
  (one that's interrupted runs again on demand); previews and sandboxes on demand.
- **The tree goes in as a bundle**: rolld packs the run's env and tree (`roll_fetch::pack`, a
  gzipped tar, symlinks as symlinks, bounded by code-git's `Limits`: 100 MiB a file, 2 GiB in
  all) to `s3://<bucket>/code/runs/<run>.tgz` and gives `fetch` a presigned GET that lasts 15
  minutes. `fetch` downloads it and unpacks it into the task's own storage with
  `Store::materialize`'s rules (`roll_fetch::unpack`): plain relative paths only, nothing that
  exists is written again (a repeated name fails the run), nothing is written through a symlink,
  no hard links or devices, sizes bounded by the bytes read. `run` starts only once `fetch`
  succeeded, as `sh -c <run>` after sourcing the env. rolld deletes the object when the run ends
  (a preview's once its tree is in); the bucket expires anything under `code/runs/` after a day,
  noncurrent versions too.
- **Nothing secret is in a `RunTask` request** (it shows in `DescribeTasks` and CloudTrail): the
  env (data URLs with their passwords, a sandbox's machine token) is only in the bundle. The
  presigned URL in the request opens the bundle until it's deleted or expires.
- **A preview's build is kept** for a service that says it stays in its tree (docs/previews.md,
  "On the fleet"), when this node (`ROLL_CODE_FARGATE_BUILDS=1`) and the preview template's
  `fetch` container (the Docker label `sh.roll.fetch.builds = "1"`) both say they can.
  Its task is a second copy of the preview template per image (family
  `<template>-<hash of template, image and "build-2">`) in which `run` isn't essential and
  `guard` mounts the working directory read only: the guard is `roll-fetch pack`, which waits on
  the preview port and obeys only a line with the task's token (random, in its command line;
  the one thing in a `RunTask` request that's told apart, and worth nothing outside the task).
  Once `run` has exited 0, the node sends it a presigned PUT for the build's own key
  (`roll_fetch::handoff`: one line each way); it packs the working directory by handles
  (`roll_fetch::pack_files`: the files, no env, at most `ROLL_PREVIEWS_BUILD_MAX_GB`, nothing
  followed), uploads it in one PUT with `If-None-Match: *` and answers, and the task ends. A
  start of that revision is the usual task whose bundle names the build's files in place of a
  tree (a presigned GET, in the bundle with the env; `roll_fetch::unpack_run`, then
  `unpack_files` by the tree's rules). Builds live at
  `code/builds/<preview>/<service>/<revision>/<when>-<random>.tgz`, each key written once;
  roll previews deletes them (their push went, their preview did, the cap), and the bucket
  drops their noncurrent versions after a day.
- **A repo's package cache** (docs/previews.md, "The repo's package cache") is one more object
  beside them, `code/builds/repo.caches/<repo>/<when>-<random>.tgz`, when the template's `fetch`
  container also says `sh.roll.fetch.caches = "1"` and `ROLL_PREVIEWS_CACHE_MAX_GB` isn't 0. The
  build's copy of the template has a volume more for it, `roll-cache` at `/roll-cache` (hence
  `"build-2"`: a family an older rolld registered is never taken for this one). `fetch` and
  `run` write it, `guard` reads it. A build's bundle names the repo's newest cache (a presigned
  GET, with the env); `fetch --cache` unpacks it by the tree's rules
  (`roll_fetch::cache::restore`; one that can't be restored is an empty one). Once the build's
  files are kept the node sends the guard a second line on the same connection, with the same
  token and a presigned PUT for a new key (`roll_fetch::cache::save`: measured first, saved only
  when it grew and fits, one PUT with `If-None-Match: *`). A build of code from outside the repo
  has no cache: its bundle names none, its `fetch` and its guard get no `--cache` flags, and no
  URL is signed for it.
- **What a check used** (docs/code/proofs.md) is recorded for the repo's own code when this node
  (`ROLL_CODE_FARGATE_WATCH=1`) and the check template's `fetch` container (the Docker label
  `sh.roll.fetch.watch = "1"`) both say they can; the stack's `ChecksWatched` parameter sets
  both, and is `false` by default. Its task is a copy of the check template of its own (family
  hash with `"watch-1"`) in which `run` isn't essential and one volume more, `roll-used` at
  `/roll-used`, holds the report. `fetch --watch` writes roll's watcher beside the env, `run`
  starts under it, and `guard` is `roll-fetch pack` on that one folder. Once `run` has exited 0
  the node asks for the report as it does for a browser's results: a presigned PUT for
  `code/runs/<run>.used.tgz` with the task's token, read back within `ci_watch::MAX_REPORT`, then
  deleted. A report that can't be read never changes the check's result: its pass just stands for
  nothing.
- **A preview's browser** (docs/previews.md, "Checks on the fleet") is a task of its own when
  this node (`ROLL_CODE_FARGATE_BROWSER=1`) and the preview template's `fetch` container (the
  Docker label `sh.roll.fetch.browser = "1"`) both say it can; the stack's `PreviewsBrowser`
  parameter sets both, and is `false` by default. It runs from the copy of the preview template
  a build's task uses, with roll's browser image as `run`, in the group `roll-browser`, at 1 vCPU
  and 2 GiB. Its bundle carries roll's driver, the pages to take and a key for that run as
  files and env (none of it in `RunTask`), and is deleted as soon as `fetch` has exited, while
  the run goes on (the URL that opens it is in `RunTask`). Its guard is `roll-fetch pack` on the
  one folder the driver writes (`/app/out`, at most 64 MiB): once `run` has ended the node sends
  it a presigned PUT for `code/runs/<run>.out.tgz` with the task's token, reads the files back
  by the tree's rules (64 MiB and 64 entries at most, by the node's own count) and deletes the
  object. A node told to run a browser reads the preview template until it's read (2 s to a
  minute between tries) and every 10 minutes after; until the first read it doesn't say whether
  a browser runs, which roll previews takes as no answer, never as "no". The task reaches no other task: it loads the preview's pages on
  their public host, through roll's proxy.
- **A closed network** (docs/previews.md, "Roll-only egress on the fleet") for a job whose
  preview's code is held to roll's products, when the stack has one (`PreviewsClosedEgress`,
  `ROLL_CODE_FARGATE_CLOSED_*`): its task runs in a VPC of its own (`10.81.0.0/16`, peered with
  the fleet's subnets only) with no public IP, in a security group that reaches the nodes'
  egress proxy (port 3128) and the ECR, S3 and CloudWatch Logs endpoints, each held by its policy
  to this account; a DNS firewall there answers only those endpoints' names. Its image comes
  through ECR's pull-through cache, its env names the proxy, and it carries the tag
  `roll:egress=<preview>`, which the proxy reads back from ECS by the connection's address to
  pick the preview's `egress_hosts`.
- **Every task ends by itself.** A check's `guard` exits at its deadline (timeout + 11 minutes),
  which stops the task; a preview's `guard` is its proxy and exits once no byte has gone either
  way for the preview's idle time plus two minutes. So a node that dies mid-run leaves nothing
  running for long, and nothing scans for leftovers at startup.
- **Previews.** The repo's owner starts the task on the first visit, waits for it to run and for
  `fetch` to finish, and proxies `chg-<id>.roll.site` to the task's private IP on the preview port
  (`ROLL_CODE_FARGATE_PREVIEW_PORT`, 9970), where `guard` forwards to the app's port (`roll.toml`
  `port`; 9970 itself is refused). The address lives only in the owner's memory, with the rest of
  a running preview; nothing persists it, because a new owner never adopts a running task. A
  preview stops when it's idle (the owner's reaper, or its own guard), when its change lands or
  closes, and when its repo moves: the old owner stops it (if it's alive to), the new one marks
  previews stored as running asleep, and the next visit starts one there, stopping any older task
  of the preview's name first; one nobody visits again stops by itself once idle
  (docs/code/cluster.md, "Moving work"). Data URLs reach the repo's Postgres and Redis branches by
  their public names on the edge.
- **Sandboxes.** A running sandbox is one task named `roll-sbx-<id>` (`startedBy`), in group
  `roll-sandbox`. Asleep or stopped means no task, so waking needs its env again: the backend
  keeps it sealed with `ROLL_SECRET_KEY` at `code/sandboxes/<id>.sealed` until the sandbox is
  deleted, and hands it over in a bundle on each start; `fetch` writes it to `/roll/env`, which
  the image's static entrypoint reads and removes (`ROLL_AGENT_ENV_FILE`; docs/code/agents.md,
  "Two users").
- **The network** (`deploy/cloud/aws/roll-cloud.yaml`): tasks run in subnets of their own
  (`10.80.64.0/18`) whose network ACL refuses everything to and from the VPC except fleet nodes
  reaching a preview on its port (and the replies to the nodes' ephemeral ports), and in
  `IsolatedSecurityGroup`, which admits only nodes on the preview port. No node security group
  admits it. There's no NAT, so tasks get a public IP (`ROLL_CODE_FARGATE_PUBLIC_IP=1`): their
  only way out, to pull images and packages and reach roll's public endpoints like anyone else.
- **Roles.** The task role has no policy. The execution role pulls images and writes logs
  (`/<stack>/runs`, 7 days). The fleet's task role may `RunTask` only the runner families, in this
  cluster, `StopTask`/`DescribeTasks`/`ListTasks` in this cluster, register and describe task
  definitions, pass only the two runner roles to ECS, and read the runner logs (a check's summary
  is the tail of its `run` log).
- **Tests**: `code-preview/tests/fargate.rs` runs checks, a preview and a sandbox against a fake
  ECS and CloudWatch Logs API and S3 (in process, or MinIO with `ROLL_E2E=1`, which checks the
  presigned URLs' signatures), "running" each task the way Fargate would; the hostile bundles are
  in `roll-fetch/tests/hostile.rs` (docs/code/test-coverage.md, "Checks and previews").
- **Not done yet**:
  - Not run against AWS.
  - A sandbox's home lives in the task's storage, so a sleep loses it: provider logins and the
    daemon's `agent.db` start over on each wake (the relay's mirror keeps the records). An EFS
    access point per sandbox would keep it. Endpoints and API keys in the sandbox's env survive.
  - Only public images (no registry credentials), and they need an arm64 variant. Docker Hub's
    anonymous pull limits apply per task address.
  - A check's output is read from CloudWatch Logs once it ends, not streamed.
  - The `fetch` image comes from the stack's `ImageTag`, which changes on stack updates, not on
    every deploy: the bundle format (`roll-bundle-1`) must stay readable by the previous
    `roll-fetch`, and so must `roll-fetch pack`'s flags and `roll_fetch::handoff`'s two lines.
    The preview template's `sh.roll.fetch.builds` label says its image has them; the label and
    the image are set by the same template, so a stack updated with this template and an
    `ImageTag` from before it would say so wrongly: a build's guard then exits at once and a
    start of a service with `build_keeps = "tree"` fails saying the task stopped. Update the
    stack with a tag built from a commit that has the label. The same holds for
    `sh.roll.fetch.caches`, and for `fetch --cache`, `pack --cache…` and the handoff's `cache`
    line: an image from before the label would refuse the flags, so the label goes in with a
    tag built from a commit that has it.
  - A preview's browser task pulls its image (`mcr.microsoft.com/playwright`, arm64, about
    1 GB compressed) for every run, as every task does: its start isn't measured yet. It takes
    Chromium's pages only: no flows, `try`, other browsers or stories (docs/previews.md, "Checks
    on the fleet").
  - A start that builds itself (no kept build) gets no package cache, and why a cache wasn't
    saved is only in rolld's log (docs/previews.md, "The repo's package cache").

## Postgres on the fleet

With `ROLL_PG_ENGINE`, a Postgres compute is a process of roll's own engine (`roll-engine`,
`crates/pg-engine`) on a node, and its data is in object storage. Nothing of a database is only on a
node: one that sleeps leaves nothing behind, and the next connection opens it wherever its project
is owned.

- **A process per compute** (`crates/pg-control/src/engine.rs`): a crash or a fault stays with one
  database. It has an empty environment and no credential, ends with rolld, and is ended when it
  takes more memory than its size allows.
- **Its data** (`crates/pg-remote`): the engine tells rolld of every durable change of its files over
  a socket, and an fsync returns once the change is a record in object storage
  (`postgres/<branch>/log/`). So a commit is acknowledged only when it's in S3, at one PUT for all
  that commit at once. Checkpoints keep a restore short; the history window is what a point in time
  restore can reach. A branch is a copy of its own, made inside S3.
- **One owner**: a project's computes, branches and restores are on the holder of its lease
  (`pg:project:<id>`, `crates/pg-control/src/cluster.rs`). API requests are forwarded to it, and
  connections spliced (cancel requests too). A handoff stops the computes first; after a crash the
  next owner takes the log over by creating its next record, which refuses the one before it from
  then on, whatever it still believes. The catalog is in the system database (schema
  `postgres_control`).
- **The binary** isn't in the image. `.github/workflows/pg-engine-release.yml` builds, tries and
  stores one under its SHA-256, and `crates/rolld/src/pg-engine.json` names the one a rolld runs, so an
  engine changes by a commit and rolld's builds don't wait for it.
- **Not there yet**: replicas, the pooled URL, structure-only branches, decoy roles, versions other
  than 18, one log for all of a node's databases (each pays its own PUTs), and branches another
  product makes in process (roll previews') on a node that doesn't own the project (503).

## Postgres computes' networks

Postgres computes run on the node's Docker (`crates/pg-control/src/compute.rs`), and a project's
superuser has a shell in its compute (`COPY … TO PROGRAM`, or an extension), so computes are cut
off from each other and from the host. Until 2026-12-02 every compute sat on one shared network,
`roll`, with `--add-host host.docker.internal:host-gateway`: a shell in one reached every other
project's compute on 5432, and anything the host listens on.

What a compute talks to (found 2026-12-02):

| Who | Reaches | How |
| --- | --- | --- |
| The proxy, and roll's own sessions (its SQL, the end of a restore, the safekeeper's replication, the decoy learner, the liveness probe) | the compute | `127.0.0.1:<port>` on the host, published by the compute's front |
| Readiness, the online branch copy, base images | the compute | `docker exec`: no network |
| Emptying a branch, snapshots, unpacking a restore | a data directory | `--network none` |
| A replica | its primary | `primary_conninfo` by container name, on the project's network |
| A branch copy's `pg_basebackup` (when the file-system copy fails) | its parent | on the project's network |
| A restoring compute or a replica (`restore_command`) | the daemon's WAL route | `roll-wal:8080`: the project's fronts, forwarded to the daemon's WAL socket |
| WAL archiving, object storage | nothing | the safekeeper pulls WAL over replication; only the daemon talks to object storage, helpers stream through stdin and stdout |

So a compute needs its project's other computes and the WAL route, and nothing else:

- **A network per project**, `roll-p-<project id>`: `--internal`, with an isolated gateway (Docker
  28 or later), so the host has no address on it and nothing routes out. A project's branches and
  replicas share it (they already share data); nothing else is on it. It's made at a compute's first
  start, labelled `roll.home` and `roll.project`, and removed when its last compute is (a deleted
  endpoint, branch or project), once no container, stopped ones included, is on it. A daemon only
  ever removes networks labelled with its own home, and at start removes those of its home with
  nothing on them (a daemon stopped mid-way leaves them). On Docker before 28 the network is
  `--internal` only and the host's gateway address stays on it, and a network made there keeps it
  after an upgrade. Computes run on it all the same; rolld's log says so once a network, and what to
  do: upgrade Docker, stop the project's computes and remove the network, and roll makes it again.
- **Its addresses are roll's.** Each project network is a /26 (62 addresses: a compute and its front
  per endpoint) of `ROLL_PG_COMPUTE_NETWORKS`, by default `10.251.0.0/16`, room for 1,024 projects
  on a node. Docker's default pools are shared by every network on the host and hold about 30 (a /16
  or /20 each): on 2026-12-02, 25 projects' networks (most left by test daemons stopped mid-way)
  took them all, and every network Docker made after that, roll's or anyone's, failed with "all
  predefined address pools have been fully subnetted". A project's search for a free /26 starts at
  its id's hash and skips every subnet a network on the host holds; the range must be one the host
  doesn't route (the default is clear of Docker's pools and of this stack's VPC, `10.42.0.0/16`).
- **No way out.** Computes reach no address outside their project: no host, no other project, no
  internet. `postgres_fdw`, `dblink` and logical replication subscriptions to servers outside roll
  don't connect (a change from before), except through a relay roll made (below).
- **A relay out per subscription roll makes**, `roll-pgout-<id>` (roll apps' `data copy
  --follow`; `Control::open_egress`, `close_egress`): the fronts' pinned `socat`, as the home's
  owner, read-only, every capability dropped, 32 processes and 64 MiB at most, labelled
  `roll.home`, `roll.project` and `roll.egress=<id>`. It's on the project's network under its own
  name, at a fixed address from the top of the project's /26 (Docker keeps it across restarts, so
  the subscription's connection, which names it, still reaches it), and on `roll-pgout`, the one network with a route out (inter-container traffic off, like
  `roll-edge`, which it isn't: the fronts publish there). It listens on 5432 and forwards to one IP
  literal and port, the address the caller's SSRF guard checked, checked again with `roll_net`
  (a private one only where the operator allows them, this host's loopback never), so nothing in
  it resolves a name. The subscription dials `host=roll-pgout-<id>`, or, for a source named by a
  host name over TLS, that name at the relay's address (`hostaddr`), so the certificate is checked
  and SNI names the real server. It goes with its subscription (a cancel, a cutover's end, a
  refused or failed subscribe, the minute's pass ending an abandoned follow), with its project's
  last compute (`drop_network` counts it as nothing left), and at rolld's start if no follow holds
  its id (`sweep_egress`). Removing one finds it by its labels (this home's, `roll.egress=<id>`),
  never by name: `roll-egress-…` is roll apps' egress proxies' prefix, and a container named like a
  relay that isn't this daemon's is never touched (opening the relay fails instead). One project's computes can't reach another's relay, and relays can't
  reach each other.
- **A front per compute**, `roll-front-<endpoint>` (`socat`, pinned; roll's own code, never a
  tenant's): it runs as the home's owner, read-only, with every capability dropped. It's on the
  project's network, under the name `roll-wal` too, and on `roll-edge`, where Docker publishes its
  5432 on the host's loopback (`roll-edge` has inter-container traffic off, is shared by the host's
  daemons, and is never removed). It forwards 5432 to its compute and 8080 to the WAL route, and
  stays up while its compute sleeps, so a wake starts one container, as before. The liveness probe
  asks Postgres for SSL through it, since the front accepts whether or not its compute runs.
- **The WAL route** is `<home>/run/wal.sock` (0600), mounted read-only into each front: no address
  of the host's is involved, so no firewall sees it. It serves only `/internal/wal/{branch}/{file}`,
  and a branch's `restore_command` carries a token for that branch alone (an HMAC of the internal
  token), so a superuser who reads `postgresql.auto.conf` fetches its own branch's WAL and no other's.
  `ROLL_INTERNAL_URL=http://host:port` sends it over TCP instead, from the front only (the default
  on macOS, where Docker Desktop can't hand a host's socket to a container).
- **Upgrading**: a compute still running on `roll` at a daemon's start has no front, so it's
  stopped cleanly and starts isolated on its next connection. A replica made before keeps an old
  `restore_command` that no longer resolves, and catches up by streaming from its primary. The
  `roll` network itself stays: other daemons on the host may use it.
- **On the fleet** computes are roll's own engine, not containers ("Postgres on the fleet"), so
  nothing of this runs there.
- **Tests**: `computes_reach_only_their_own_project` in `crates/pg-control/tests/e2e.rs` (another
  project's compute and front, the host at every gateway, the project's own branch, the network's
  removal); restores and replicas go through the WAL route in the same file.
  `a_compute_reaches_out_only_through_its_relay_to_one_address` there: through a relay the
  compute reaches its one address and nothing else (not that address directly, another port, the
  relay's other side, the gateway), another project can't use it, relays don't reach each other,
  private and loopback addresses are refused, and it goes on close, with the project and with the
  sweep. rolld's `a_followed_copy_streams_new_rows_and_its_cutover_and_cancel_leave_no_slot`
  follows a real source through one.

## GitHub resilience

- **GitHub down**: roll lands, queues and reviews without it. The mirror catches up with one push.
  Everything roll tells GitHub (PR comments and closes, issue closes, check runs, reviews) goes
  through the durable delivery queue (`review_deliveries`, target `gh_…`) and retries until
  GitHub answers.
- **roll down**: GitHub doesn't redeliver failed webhooks on its own. roll asks it to (the App's
  delivery log, kept three days) and reconciles connected repos' branches and pull requests for
  anything older. The `roll` CLI and the agent daemon fall back to pushing a branch and opening a
  pull request on GitHub with the user's own credentials; roll lands it through the queue when
  it's back.

## Security

- Every control-plane API requires a token; nothing is open by default and CORS is limited to the
  dashboard's origin. Data planes keep their own credentials (Postgres passwords, Redis users,
  S3 keys, SASL).
- **The operator token.** `ROLL_ADMIN_TOKEN` (`Authorization: Bearer`, 32 characters or more) opens
  every route rolld's API serves. One check (`crates/roll-auth`) sits in front of all the merged
  routers, and `crates/rolld/src/auth.rs` (`RULES`) is the one list of routes that don't need it:
  - public: the health endpoints (`/healthz` and each product's), `GET /v1/info` (the dashboard's
    sidebar reads it before sign-in) and storage's console sign-in; a product that's off
    answers 404 before the check;
  - the product decides: roll code (`/v1/code`, `/git`: owners, tokens, public repos, signed
    webhooks, device login), signed internal hops (`/internal`);
  - the token or the product's own credential: storage (console sessions), tasks (its token
    and API keys), streams' HTTP data plane and Confluent REST (stream API keys);
  - the token or any signed-in user: workspace projects (`/v1/workspace`), each user seeing
    their own; accounts (`/v1/accounts`) decide for themselves.

  Every other route, and any route a product adds later, is the operator's, on the internal API
  and through the edge (the API host, and the Kafka HTTP and tasks hosts, which carry control-plane
  routes too; Redis REST, S3 and Alternator are data planes with their own credentials). The token is
  compared in constant time and never logged; products get only an `Operator` marker on the
  request. `RUST_LOG=rolld::auth=debug` lists every route with its access at startup, and
  `crates/rolld/tests/auth.rs` walks that list.
- **Scoped tokens.** Besides the operator token, rolld takes scoped tokens (`rlt_…`) and OAuth
  connections from MCP clients (`rlo_…`): the operator builds them (dashboard "Connections",
  `roll token create`) with products, resources, actions, expiry and addresses. One evaluator in
  front of every route decides them (docs/permissions.md); roll's MCP server is `/v1/mcp`
  (docs/mcp.md). Their store is the system database's `access` schema.
- **Secure by default.** rolld refuses to start when it listens on any non-loopback address, or
  with `ROLL_EDGE=1`, without `ROLL_ADMIN_TOKEN`. On loopback it starts open, as before, and says
  so. With a token, tasks requires a token or API key and streams' HTTP data plane requires an
  API key (`ROLL_STREAM_REQUIRE_AUTH`); queues refuse the default `guest`/`guest` login off
  loopback.
- **Accounts.** People sign in to roll.sh by invite only, with GitHub, Google or an email code,
  and an authenticator app as a second factor (docs/accounts.md). A session is an httpOnly
  `__Host-` cookie on the API's host, looked up on every request (revocation is immediate), with
  an `X-Roll-CSRF` header on writes. An admin's session opens what the operator token does;
  anyone else's opens roll code, the agents and their own projects, and gets 403 elsewhere.
- **CORS.** One policy for every control-plane API: the origins in `ROLL_DASHBOARD_ORIGIN`
  (comma separated, `https://roll.sh` in the cloud); on loopback, by default, the local
  dashboard (any port on localhost, 127.0.0.1 or [::1]). Off loopback without the setting, no
  browser origin is allowed. Credentials are allowed, for the session cookie.
- **The dashboard** signs in with the operator token (or a roll code owner token) in the header
  of every page; it stays in the browser's localStorage and goes to every product's API only
  when roll code says it's the operator's (`GET /v1/code` `auth.operator`). Nothing is built
  into the bundle. Its server functions call rolld anonymously (public pages). `roll` sends
  `ROLL_ADMIN_TOKEN` too.
- Secrets live in Secrets Manager and are sealed with KMS; nodes get them through their task
  role. Internal hops are signed with the cluster secret and stay on the VPC.
- Security groups admit the NLB and the other nodes only; Cloudflare's proxied hostnames reach
  the origin with authenticated origin pulls.
- Customer code (checks, previews, sandboxes) runs in Fargate tasks with no AWS permissions, in
  subnets and a security group that can't reach the nodes ("Isolated work").
- Postgres computes reach only their own project's computes and the WAL route: a network per
  project with no route out, and a front per compute ("Postgres computes' networks").

## Cost (us-east-1, testing size)

| piece | per month |
| --- | --- |
| 3 × t4g.medium fleet nodes, one per zone, on-demand | ~$75 |
| NLB | ~$18 |
| public IPv4 addresses | ~$22 |
| DynamoDB, S3, logs, alarms, secrets, ECR | ~$12–17 |
| **total** | **~$125** |

Production is a parameter change: bigger instances with local NVMe, more nodes, and a separate
NLB per protocol family if connection counts need it.

## Node settings

The contract between the stack, the image and rolld. Each setting is a flag with this env name.

| env | value in the cloud | |
| --- | --- | --- |
| `ROLL_CLUSTER_BACKEND` | `dynamodb` | `memory` (one node, the default), `postgres`, `dynamodb` |
| `ROLL_CLUSTER_TABLE` | `roll-cluster` | the DynamoDB table |
| `ROLL_CLUSTER_SECRET` | from Secrets Manager | signs internal hops; `ROLL_CODE_CLUSTER_SECRET` stays an alias |
| `ROLL_NODE_ID` | the EC2 instance id (a supervised rolld: `<instance id>-a` or `-b`) | |
| `ROLL_ZONE` | the instance's availability zone | placement spreads standbys across zones |
| `ROLL_ADVERTISE_URL` | `http://<private ip>:7070` (a supervised rolld: its slot's port, 7071 to 7073) | where other nodes reach this one |
| `ROLL_SWAP_SOURCE` (both containers) | `s3://roll-cloud-data-<account>` | runs the container under `rolld supervise`, which swaps builds without replacing the task (deploy/cloud/README.md, "Swaps"): `fleet/release.json` and `releases/<sha>/` there |
| `ROLL_SWAP_SHARE` | rolld: `ROLL_API=0.0.0.0:7070` and the nine edge listeners; the dashboard: `127.0.0.1:3000` | the listeners the supervisor holds and every build it runs shares (`ROLL_LISTEN_FDS` to the child) |
| `ROLL_SWAP_MIN_MEMORY_MB` | rolld `1024`, the dashboard `256` | the memory a second process needs free (and at least what the serving one holds without its program's file, and 64 MB more), under the container's limit or on the instance; less, and the deploy replaces tasks. A rollback isn't held to it |
| `ROLL_REQUEST_ROOM_MB` | a quarter of the memory | the room that requests' bodies take from ("What requests take of a node"); at least 512 |
| `ROLL_SWAP_RESTART_AFTER` | `600` | a process that dies after serving this many seconds is started again by its supervisor; sooner, its task stops and ECS replaces it. Longer than `WATCH_SECONDS`, so a deploy of a build that crashes is rolled back |
| `ROLL_CLUSTER_LISTEN` | set by the supervisor | a supervised rolld's own API port, what its `ROLL_ADVERTISE_URL` names |
| `ROLL_API` | `0.0.0.0:7070` | internal HTTP: node-to-node hops and `GET /healthz`; never public |
| `ROLL_SYSTEM_DATABASE` | the system database's URL | catalogs and accounts for every product; roll code's data unless `ROLL_CODE_DATABASE` is set; roll streams' catalog (schema `streams`) |
| `ROLL_SYSTEM_DB_CONNECTIONS` | 7 (the stack's `SystemDbConnections`) | node-wide cap including both processes during a swap (see "Shared state"). Unset leaves each product's default in effect |
| `ROLL_SYSTEM_DB_SESSION_SECONDS` | 0 (the stack's `SystemDbSessionSeconds`) | about how old one of those gets before it's closed, once nobody uses it (see "Shared state"); 0: never |
| `ROLL_STREAM_ACK_LINGER_MS` | `50` | how long a stream's owner gathers appends before writing its write-ahead log object: `acks=all` latency against S3 PUTs (at most one per busy stream per round) |
| `ROLL_PRODUCTS` | `postgres,redis,streams,tasks,storage,nosql,queues,code,search` | the products the node runs (see "Products") |
| `ROLL_S3_BUCKET`, `AWS_REGION` | `roll-cloud-data-<account>`, `us-east-1` | all product data, under per-product prefixes |
| `ROLL_SECRET_KEY` | from Secrets Manager | seals owners' keys, the stored certificates, accounts' TOTP seeds and search clusters' stored secrets (watch passwords, connector and Fleet secrets) |
| `ROLL_ADMIN_TOKEN` | from Secrets Manager | the operator token every control-plane API accepts |
| `ROLL_ACCOUNTS_MAIL_FROM` | the stack's `MailFrom` (unset: no mail) | sign-in codes and invites through SES v2 from this address (docs/accounts.md) |
| `ROLL_ACCOUNTS_OUTBOX` | never set | writes mail to a directory instead: local development and tests only |
| `ROLL_ACCOUNTS_GITHUB_CLIENT_ID`, `_SECRET` | `GitHubOAuthClientId`, the secret from Secrets Manager | sign-in with GitHub (a GitHub OAuth app); off unless both are set |
| `ROLL_ACCOUNTS_GOOGLE_CLIENT_ID`, `_SECRET` | `GoogleOAuthClientId`, the secret from Secrets Manager | sign-in with Google (OpenID Connect); off unless both are set |
| `ROLL_DASHBOARD_ORIGIN` | `https://roll.sh` | the only origin CORS allows |
| `ROLL_EDGE` | `1` | public listeners with TLS, SNI routing and PROXY protocol |
| `ROLL_PG_ENGINE` | `s3://<DataBucket>` | roll's own engine for Postgres' computes: a built `roll-engine`'s path, or `s3://<data bucket>` for the build this rolld names ("Postgres on the fleet"). Unset: PostgreSQL in Docker, on a node of its own only |
| `ROLL_PG_TRIAL` | `1` | Postgres answers anyone but roll's admins as a product that's off |
| `ROLL_SQLITE_TRIAL`, `ROLL_MYSQL_TRIAL` | unset (the first `1` with `Sqlite=true`, until `SqliteTrial=false`) | the same for roll sqlite and roll mysql, everywhere a product shows (docs/databases/switching-on.md, "A trial first") |
| `ROLL_DATABASES_PLAN` | `free` | without billing, the plan whose limits every account but roll's own has in roll sqlite and roll mysql. Unset: no limits (docs/databases/README.md, "What an account may have") |
| `ROLL_APPS_TRIAL` | unset (`1` with the stack's `Apps=true`, until `AppsTrial=false`) | the same for roll apps |
| `ROLL_MEM_PER_CU` | `256` | a Postgres compute's memory per CU, in MB: one that takes more than its largest size allows is ended |
| `ROLL_POSTGRES_TENANT_SUPERUSER` | unset (off behind the edge) | whether tenants may hold a Postgres project's superuser; off here: SQL runs as the branch's own role and the proxy refuses the superuser's logins (docs/permissions.md, "Postgres SQL") |
| `ROLL_PG_COMPUTE_NETWORKS` | `10.251.0.0/16` | the range Postgres projects' networks take a /26 each from; one the nodes don't route ("Postgres computes' networks") |
| `ROLL_PREVIEWS_NETWORKS` | `10.253.0.0/16` | the range each preview's own network (a project that limits egress) takes a /26 from; one the nodes don't route, clear of Postgres' and apps' (docs/previews.md, "Egress") |
| `ROLL_EDGE_DOMAIN`, `ROLL_EDGE_SITE_DOMAIN`, `ROLL_EDGE_REGION` | `roll.sh`, `roll.site`, `us-east-1` | hostnames are built from these |
| `ROLL_EDGE_PROXY_PROTOCOL` | `1` | expect PROXY protocol v2 from the NLB |
| `ROLL_ACME_DIRECTORY`, `ROLL_ACME_EMAIL` | Let's Encrypt production, ops address | |
| `ROLL_CLOUDFLARE_API_TOKEN` | from Secrets Manager | DNS edit on both zones, for DNS-01; with `ROLL_APPS_TLS=cloudflare` SSL and Certificates edit on the site zone too |
| `ROLL_DASHBOARD_UPSTREAM` | `http://127.0.0.1:3000` | the dashboard container in the same task |
| `ROLL_DASHBOARD_ASSETS_BUCKET` (the dashboard container) | `ROLL_S3_BUCKET` | where a local miss under `/assets/` is looked up, at `dashboard/assets/<name>` (`ROLL_DASHBOARD_ASSETS_PREFIX`): another build's chunks during a roll. Unset: a miss is a 404 |
| `ROLL_EDGE_DRAIN_DELAY` | `40` | seconds the public listeners keep serving after `/healthz` starts failing |
| `ROLL_EDGE_ORIGIN_PULL` | `1` (the default outside dev mode) | Cloudflare's origin-pull certificate required on proxied hostnames |
| `ROLL_DRAIN_TIMEOUT` | `90` | seconds a stopping node waits for its leases to move, behind the edge 70 at most (`crates/rolld/src/last_flush.rs`); `ROLL_CODE_DRAIN_TIMEOUT` stays an alias |
| `ROLL_LOG_FORMAT` | `json` | one JSON object per line, with access lines and metrics (see "Logs") |
| `ROLL_QUEUES_USER`, `ROLL_QUEUES_PASSWORD` | `roll-admin`, generated in Secrets Manager | roll queues' admin login (guest/guest is refused behind the edge) |
| `ROLL_CODE_PREVIEW_DOMAIN` | `roll.site` | previews answer on `chg-<id>.roll.site`, sandboxes' on `sbx-<machine>-<port>.roll.site` |
| `ROLL_CODE_RUNNER` | `fargate` | where checks and previews run: `docker` (this host, the default) or `fargate` ("Isolated work") |
| `ROLL_CODE_RUNNER_CONCURRENCY` | `16` | checks running at once from one node (each its own Fargate task; on Docker, containers packed within `ROLL_CODE_NODE_*` instead: docs/code/ci.md) |
| `ROLL_CODE_FARGATE_CLUSTER`, `_SUBNETS`, `_SECURITY_GROUP` | the stack's cluster, isolated subnets (comma separated) and `IsolatedSecurityGroup` | where tasks run |
| `ROLL_CODE_FARGATE_CHECK_TASK`, `_PREVIEW_TASK`, `_SANDBOX_TASK` | `<stack>-check`, `-preview`, `-sandbox` | the template task definitions |
| `ROLL_CODE_FARGATE_PUBLIC_IP` | `1` | a public IP per task: their only way out without a NAT gateway |
| `ROLL_CODE_FARGATE_SPOT` | `1` (`ChecksOnSpot`) | checks on Fargate Spot |
| `ROLL_CODE_FARGATE_PREVIEW_PORT` | `9970` | where nodes reach a preview task |
| `ROLL_CODE_FARGATE_BUCKET`, `_PREFIX` | `ROLL_S3_BUCKET`, `code/runs/` | where bundles go |
| `ROLL_CODE_FARGATE_WATCH` | unset (`1` with `ChecksWatched=true`) | which files a trusted check used is recorded, so its pass stands until one changes (docs/code/proofs.md); the check template's `fetch` container has to say so too (`sh.roll.fetch.watch`) |
| `ROLL_CODE_FARGATE_BUILDS`, `_BUILDS_PREFIX` | `1`, `code/builds/` | a preview's `build` kept once per revision for a service with `build_keeps = "tree"`, and where (docs/previews.md, "On the fleet"); the preview template's `fetch` container has to say so too (`sh.roll.fetch.builds`) |
| `ROLL_CODE_FARGATE_BROWSER` | unset (`1` with `PreviewsBrowser=true`) | a preview's browser as a task of its own, for screenshots and the visual review (docs/previews.md, "Checks on the fleet"); the preview template's `fetch` container has to say so too (`sh.roll.fetch.browser`) |
| `ROLL_CODE_FARGATE_CLOSED_SUBNETS`, `_CLOSED_SECURITY_GROUP` | unset (with `PreviewsClosedEgress=true`: the closed VPC's subnets and `ClosedSecurityGroup`) | where a preview held to roll's products runs, with no public IP (docs/previews.md, "Roll-only egress on the fleet"); unset, such a preview doesn't start |
| `ROLL_CODE_FARGATE_CLOSED_MIRROR`, `_CLOSED_REGISTRIES` | the stack's ECR, its pull-through rules (`roll-docker-hub=registry-1.docker.io,…`) | where a closed task's image is pulled from: through the rule for its registry, else the start fails saying so |
| `ROLL_CODE_FARGATE_CLOSED_PROXY` | unset: `http://<ROLL_ADVERTISE_URL's host>:<ROLL_PREVIEWS_EGRESS's port>` | the proxy a closed task is told of (`HTTPS_PROXY`) |
| `ROLL_PREVIEWS_EGRESS` | `0.0.0.0:3128` with `PreviewsClosedEgress=true` (in `ROLL_SWAP_SHARE`), else unset | roll previews' egress proxy for closed tasks: a preview's `egress_hosts` only, the preview told by the connection's address (ECS's word), never by what it sends |
| `ROLL_PREVIEWS_BROWSER_TASKS` | `4` (1 to 32) | how many browser tasks a node waits on at once (a project has one at a time); apart from `ROLL_PREVIEWS_SCREENSHOT_SLOTS`, which are Docker's |
| `ROLL_PREVIEWS_BUILD_MAX_GB` | `4` (at most 6) | the most a kept build's files may hold, unpacked |
| `ROLL_PREVIEWS_CACHE_MAX_GB` | `2` (at most 4; `0`: none) | the most a repo's package cache may hold, unpacked: a build that leaves more saves none and is kept all the same |
| `ROLL_PREVIEWS_IMAGES_MAX_GB` | `200` | the most kept builds hold, the whole fleet's; past it the project holding the most loses its oldest first |
| `ROLL_SANDBOX_BACKEND` | `fargate` with a `SandboxImage`, else `none` | agent sandboxes as Fargate tasks |

Public ports (NLB listener → node port): 443 → 8443 (HTTPS: dashboard, API, git, S3, REST data
planes, WebSockets), 5432, 6379, 9092, 9042, 5671, 8883, 61614 and 5551, each to the same port on
the node. The NLB's health check is `GET http://<node>:7070/healthz`: 200 while the node serves and
isn't draining. It runs every 5 s and takes a node out after 2 failures, so a stopping node keeps
serving for at least 15 s after `/healthz` starts failing before it closes listeners. The ECS stop
timeout is 120 s, which also fits inside Spot's two-minute notice: 70 for the drain (the wait for
the NLB included), about 20 for the last clients and requests, 12 for what the products still have
to store, and 7 for audit rows and margin, after which the process ends itself. That leaves 10,
since the 120 start before the process hears of the stop.

The instances are the NLB's targets (an ECS service attaches at most five target groups; there are
nine ports), registered by the instance group. Client IP preservation is off: client addresses
come only from PROXY protocol v2, on every public port. Health checks on 7070 carry no PROXY
header.

### Products

`ROLL_PRODUCTS` (`--products`) is a comma list of `postgres`, `redis`, `streams`, `tasks`,
`storage`, `nosql`, `queues`, `code`, `apps`, `search`, `packages`, `sqlite` and `mysql`; unset, every
product runs but `sqlite` and `mysql`, which aren't released: only naming them starts them. The older switches are
shorthands over the same set: `--no-storage`, `--no-queues`, `--no-nosql` and `--no-search` take
one out, and `--code-only`, `--queues-only`, `--nosql-only` and `--search-only` mean
`ROLL_PRODUCTS=<that one>`
(`crates/rolld/src/products.rs` decides).

- A product that's off binds none of its ports (the edge's too), starts no background work, and
  its API routes answer 404 with `{"error": "roll <product> is off on this node (ROLL_PRODUCTS)",
  "product": …}`. Its hostnames on the edge answer 404.
- With Postgres off rolld never runs `docker` for computes. roll code's checks and previews
  run as Fargate tasks on the fleet (`ROLL_CODE_RUNNER=fargate`, "Isolated work"); elsewhere
  they use Docker on the host, and without it they fail while the node keeps serving.
- `GET /v1/info` (no token) answers `{"version", "node", "products", "commit", "committed_at",
  "started_at"}`: the commit and its time come from the image (`ROLL_COMMIT`,
  `ROLL_COMMITTED_AT`; `deploy.sh push` sets them), `started_at` is the node's start, so roughly
  when the deploy reached it. The marketing footer shows the commit; the dashboard hides the
  products a node doesn't run.
- Every node of the fleet must run the same set: requests are forwarded to a resource's owner,
  whichever node that is.

### Logs

rolld writes one JSON object per line on stdout (`ROLL_LOG_FORMAT=json`;
`crates/rolld/src/logs.rs`): `timestamp`, `level` (`"ERROR"`, `"WARN"`, `"INFO"`, …), `target`,
`msg` and the event's fields. The stack's one metric filter counts `ErrorLogs` from
`{ $.level = "ERROR" }`.

Every HTTP request rolld answers, on the internal API (`listener: "api"`) or the edge's HTTPS
listener (`"https"`), gets one access line (`target: "access"`, `msg: "request"`) when its
response body ends:

| field | |
| --- | --- |
| `method` | |
| `route` | the matched route pattern (`/v1/code/repos/{owner}/{repo}`), `unmatched`, or what the edge served (`dashboard`, `queues`, `edge`). Never the path or query: no tenant names, tokens or query strings |
| `product` | the product the route belongs to (`git` for git's smart-HTTP routes, `machines` for code's routes that wait for an owner's machine or sandbox to answer, `mcp` for roll code's MCP server), `dashboard`, `edge`, or `rolld` (`/v1/info`, unmatched paths) |
| `status` | a number |
| `duration_ms` | until the response body ended |
| `ttfb_ms` | until the response head was sent |
| `bytes` | response body bytes |
| `held_ms` | only where it's more than 100: for so long the request, or its body, had a thread of rolld's without a break, and nothing else ran there. Waiting isn't in it, nor what it did aside (`steps::aside`, calls to the system database too) or by tasks of its own. Of what the edge only passes on (`dashboard`, `queues`) it's the answer's body alone |
| `forwarded` | `true` when another node forwarded the request here (it logged it too) |
| `indexing` | `true` on a search's 503 that says its repo's index is still being built |

No header is logged (`Authorization`, `Cookie` and the rest). Health checks (`/healthz`) get no access line.

### Metrics

Access lines are also CloudWatch Embedded Metric Format records (`_aws`), so CloudWatch Logs
turns them into metrics without an API call from the node. Namespace `RollCloud`:

| metric | unit | dimensions | from |
| --- | --- | --- | --- |
| `Latency` | Milliseconds | `product`; `service` = `rolld` | `ttfb_ms` of each request (p50/p99 are CloudWatch statistics) |
| `Requests` | Count | `product`; `service` | 1 per request |
| `Http5xx` | Count | `product`; `service` | 1 per 5xx answer, except those with `indexing` |
| `Held` | Milliseconds | `route`; `service` | `held_ms` of each request that has one, also of those another node forwarded |
| `Handoffs` | Count | `service` | leases this node handed to another (per minute, and after a drain) |
| `HandoffFailures` | Count | `service` | handoffs that timed out with requests in flight, whose release didn't reach the backend, or that a drain left behind. For the first, the line `handoff timed out waiting for requests in flight` has `requests`: the five that had been there longest, each with its method and route, or for roll's own work the place in the code that began it, and for how long |
| `LeaseTakeovers` | Count | `service` | leases taken from a holder that never released them (it died or was cut off) |
| `LeasesFenced` | Count | `service` | leases this node stopped using because it couldn't renew them in time |
| `NodeRequestsUnsaid` | Count | `service` | requests between nodes, to an address nodes answer each other at, that don't say whose they are (docs/code/cluster.md). The log names each route once. They get in for now |
| `NodeRequestsFromBefore` | Count | `service` | requests from nodes of a release that can't say it yet: only while the fleet changes its release |
| `NodeRequestsTurnedAway` | Count | `service` | clients' requests that were passed on to such an address and turned away |
| `RuntimeLate` | Milliseconds | `service` | the most that rolld's runtime was late while a process stopped, for every product on it: one line at the end of a stop, which also says how often it was more than 50 ms (`late_over_50_ms`) and how long the stop took (`stop_ms`). Hundreds of milliseconds mean that something held all of its workers, or that the machine had too much to do. A low number doesn't rule out that one worker was held |
| `SystemDatabaseAway` | Milliseconds | `service` | of the last minute, how long the system database answered nobody on this node ("Shared state"), once a minute |
| `SystemDatabaseRefused` | Count | `service` | calls of the last minute that were refused or let go for it, or because too many waited |
| `SystemDatabaseOpened` | Count | `service` | connections to it that this process' pools opened in the last minute, and in the first line all since it began. The line also has them by pool (`opened_by`), and how many were opened once another idle one had been closed for them (`opened_in_place`), how often a pool got another one's idle connection instead of opening one (`handed_over`), and how often, how long together and how long at most somebody waited for a connection as their pool had none idle (`waits`, `waited_ms`, `longest_wait_ms`). Not in it: what roll queues' metadata store opens for itself, and the connections for LISTEN and for asking whether the database is there |
| `SystemDatabaseOpening` | Milliseconds | `service` | how long those took to log in, all together, without the wait for a place among `ROLL_SYSTEM_DB_CONNECTIONS` |
| `StoreWait` | Milliseconds | `service` | how long the oldest write of roll sqlite or roll mysql on this node has been waiting for object storage, once a minute (docs/databases/README.md, "What to watch") |
| `GarbageStoppedHours` | Count | `service` | for how long some of their garbage hasn't been collected; 0 when all is well (docs/databases/garbage.md) |
| `Restoring`, `RestoringMinutes` | Count | `service` | how many restored databases of roll sqlite and roll mysql aren't ready yet, and how long the one has waited that has waited longest (docs/databases/README.md, "What to watch") |
| `MysqlNoPlace`, `MysqlNoMemory`, `MysqlFailed` | Count | `service` | how often roll mysql's clients on this node were told 1040, 1041, and 1105 or 1030 in the last minute, without what they raised themselves (docs/databases/README.md, "What to watch"); only where it's on, like the next |
| `MysqlMemory`, `MysqlUnflushed` | Percent | `service` | how much is taken of what its clients may hold of this node's memory, and of what commits may take until they are in tables, once a minute |
| `MysqlOpen` | Count | `service` | its databases that are loaded on this node |
| `MysqlWrong`, `MysqlOldPassword` | Count | `service` | logins of the last minute with a wrong password (or a user that doesn't exist), and apart from those the ones with a password that was right until lately |
| `MysqlBraked` | Count | `service` | logins that waited or were refused after too many wrong passwords (docs/mysql/README.md, "Wrong passwords") |
| `MysqlGuessedFrom` | Count | `service` | from how many networks wrong passwords of one user came within a day, where it's most |
| `MysqlHeld`, `MysqlReady` | Milliseconds | `service` | of its commands of the last minute, the longest that one had a thread without a break, and that one could have gone on and had none |
| `PreviewConverges`, `PreviewConvergeFailures` | Count | `service` | roll previews' converges on this node, and those that failed (retried with backoff) |
| `McpUpstreamCalls`, `McpUpstreamToolErrors`, `McpUpstreamUnreachable`, `McpUpstreamLimited` | Count | `upstream` (its id, `mcpu_…`); `product` = `mcp` | the MCP gateway's calls of each upstream's tools on this node, and how they failed (docs/mcp.md, "Limits and health"); an upstream nothing called writes no line |
| `GateBodiesTooLarge`, `GateBodiesBusy` | Count | `service` | requests whose body the gate didn't read (docs/permissions.md, "What the gate reads of a body"): too long, or while as much was being read already. A minute without one has no line |
| `RequestsWaited`, `RequestsRefused`, `RequestsTooLarge` | Count | `service`, `product` | how often requests to a product waited for room for their body, found none, or were larger than one may be ("What requests take of a node"). A minute without any has no line; a node that stops writes what is left |
| `PreviewScreenshots`, `PreviewScreenshotFailures` | Count | `service` | previews' screenshot runs kept, and those that failed (`roll_previews::Engine::stats`) |
| `DashboardErrors`, `DashboardStaleErrors` | Count | none | broken dashboard pages browsers reported (a metric filter on the dashboard server's `dashboard_client_error` lines), and those that were a replaced build's chunk failing after the tab's reload (`stale`) |

What a node's memory is held by is in a line of its own every minute, without a metric (`memory` under `metrics`): `own_mb` is what rolld holds without
its program's file, `available_mb` what the whole machine still has for anybody (`MemAvailable`), `databases_more_mb` what of that roll mysql and roll sqlite may still be given,
`held_kb` what each product counts of `own_mb` (roll mysql's clients, blocks and commits that aren't in tables yet; roll sqlite's clients, pages and commits that
aren't in layers yet; requests' bodies; redis, whose number may be a moment old; streams, nosql, search, and storage's cache), `beside_kb` what processes of its own hold (roll sqlite's workers), and `rest_mb` what none of them does: the products' own structures, connections, and what the allocator keeps.

Forwarded requests carry no metrics but `Held`: the node that received them counted them. The lease
counters come from `roll_cluster::Cluster::stats` (roll-cluster has no AWS code).

Alarms (`deploy/cloud/README.md`, "Alarms"): `errors` on `Http5xx`; `latency` on the slowest
p99 of code, postgres, redis, storage, nosql and tasks (streams and queues long-poll, and git
pushes take as long as the pack); `handoff-failures` and `lease-takeovers` on any; `preview-converge-failures` and `preview-screenshot-failures` on most of a quarter-hour's runs failing (roll previews' `PreviewConvergeFailures`/`PreviewScreenshotFailures` over their runs), never rolling a deploy back.

## What requests take of a node

Requests' bodies, their bytes and what they are decoded to, take a node's memory from one room (`budget::room`): those of whoever
is in the table below. It is a quarter of what the process has: the container's limit, or the machine's memory
(`ROLL_REQUEST_ROOM_MB`). On a node with 4 GB that's 950 MiB, with 16 GB 3.8 GiB.

- **Three lanes.** What is still arriving has a quarter, requests of up to 1 MiB a sixteenth, and the rest is for the others.
- **One product** has two thirds of the large lane at most, and **one account** in one product what its largest request takes.
- **Slow bodies.** With room for everybody a body may arrive as slowly as 32 KiB/s. While others wait for room, one that has been
  slower than 256 KiB/s for two minutes (up to 4 MiB of it: than 16 KiB/s), or silent for 20 seconds, gives way: 503 with
  `Retry-After`. Never a small one.
- **No room:** a request waits for a moment, then it's a 503. **Too large** for one request is a 413 at once, on every node alike.
- **A swap:** the new process of a node has half until the old one is gone, and the old one has half once it hands over. What is
  taken stays. So for a while the two together may have up to one and a half rooms.

| Who takes from the room | The most for one account |
| --- | --- |
| the gate, and `/v1/mcp`'s messages | 64 MiB |
| what git hosts deliver to roll code | 256 MiB for one address |
| roll code's long files and folder lists (`product` = `code-files`), until they're sent | 256 MiB, a file counting twice while it's read; without a sign-in 200 MiB for one address and seven sixteenths of the room for all of them together, of which long ones have half |
| `/v1/code/mcp`'s messages, and the answers to them | 128 MiB; without a valid token as in the next row, counted apart (`product` = `code-mcp-unknown`) |
| whoever nobody knows yet, on a public route: a sign-in, a token's request, a webhook | 8 MiB for one address (or IPv6 /48), and a thirty-second of the room for all of them together, at least 16 MiB |

## Redis on the fleet

`crates/redis-control/src/cluster.rs` on top of `redis-server` (`node.rs`, `persist.rs`,
`preauth.rs`); rolld's part is `crates/rolld/src/redis.rs`. On the memory backend none of it runs.

- **Ownership.** A database is served by the holder of `redis:db:<id>`, a read replica by the
  holder of `redis:db:<primary>#<replica>`, which roll-cluster places as a standby of the primary
  (another node, another zone when one is live), so replicas serve reads away from it. The owner
  holds a guard while the database is loaded; a lease for a database that isn't loaded is given
  back after 30 s.
- **Routing.** Any node takes any connection. With a server name (the edge's 6379) the database
  is its first label, and the connection is spliced (`roll_edge::splice`) to the owner right after
  the TLS handshake. Without one, what comes before the first AUTH (or HELLO … AUTH) is answered as
  an unauthenticated server answers it (`-NOAUTH`), and the connection is spliced from that AUTH
  on. A database that is moving is waited for (a lease and its margin, 13 s); a connection that
  reaches a node the database just left is passed on (three splices at most). REST
  (`https://<id>.redis.…`, rolld's REST port) and the control routes
  (`/v1/redis/databases/{id}/…`, `/v1/redis/replicas/{id}`) are forwarded to the owner by
  `Cluster::dispatch`; forwarded REST arrives under `/internal/redis/rest`.
- **Catalog.** Databases, replicas, credentials and metering are in the system database
  (`ROLL_SYSTEM_DATABASE`, else `ROLL_CODE_DATABASE`; schema `redis`, through code-sql). A node
  that kept a `redis.db` of its own copies it in at start (what's there stays) and renames it
  `redis.db.imported`. One node keeps SQLite (`redis.db`) as before. Behind the edge, connection
  strings are `rediss://default:<id>_<secret>@<id>.redis.<region>.<domain>:6379` and
  `https://<id>.redis.<region>.<domain>`.
- **Fencing: storage decides, not the lease.** Each process writes a log of its own
  (`redis/seg/<node>.<random>/`), segment by segment, create-only. A node taking a database over
  first puts an empty object at the next segment number of the log the database's manifest names,
  then replays everything below it. The old owner's next segment write fails; it moves to a new
  log, and before a database's frames go into a log, its manifest is compare-and-swapped to name
  that log. A database whose manifest someone else wrote is dropped at once: its clients are
  disconnected, and a `sync` write waiting for durability is never acknowledged. Snapshot keys
  carry the writer's log. A manifest written on a clean unload names no log (nothing to fence).
- **Handoff** (a drain, rebalancing): the owner closes the database's connections over 2 s, each
  at its own moment, after answering the commands it already read; flushes everything and writes
  the final manifest; only then lets the lease go. Nothing acknowledged is lost, `async`
  durability included.
- **What a client sees on a handoff.** Its connection closes between two commands, without an
  error reply; a reconnect through any node reaches the new owner within about a second (one that
  lands on the old node in the instant it lets go is closed once more, without an answer). As in
  a Redis failover: a command already read is run and answered before the close; a MULTI not yet
  EXEC'd is discarded with the connection, never half run; a WATCH ends with the connection (the
  client runs its transaction again); a blocking command (BLPOP, XREAD BLOCK, WAIT) ends with the
  connection unserved; pub/sub subscriptions end, and the client subscribes again on reconnect
  (messages published meanwhile are missed, as on any Redis reconnect). No `-MOVED`: clients
  needn't speak Redis Cluster. `-LOADING` only if a database is still moving after 13 s. A REST
  request in flight finishes; new ones wait for the new owner.
- **On a crash** connections drop; reconnects wait while the dead owner's lease runs out (10–15 s),
  then find every write acknowledged under `sync` durability, and under `async` every write the
  owner had flushed (all but its last second at most).
- Garbage collection runs on one node at a time (singleton `redis-gc`).

## Testing the fleet

`pnpm test:fleet` (`scripts/test-fleet.sh`; the `fleet` workflow on GitHub, run by hand) is the end
to end test of this design. It builds the fleet image (dev profile), brings up a local copy of
roll cloud (`deploy/cloud/local/docker-compose.yml`) and runs `crates/rolld/tests/fleet_e2e.rs`
against it, then removes everything it created (all named `roll-cloud-e2e-*`).

- **The stack.** Three `rolld` nodes from the fleet image with the cloud's node settings
  (`ROLL_CLUSTER_BACKEND=dynamodb` on DynamoDB Local, `ROLL_SYSTEM_DATABASE` on
  `postgres:18-alpine`, S3 on MinIO, `ROLL_EDGE=1` with self-signed wildcard certificates for
  `roll.localhost` and `rollsite.localhost` from `deploy/cloud/local/gen-certs.sh`,
  `ROLL_PRODUCTS` without postgres, `ROLL_LOG_FORMAT=json`, `ROLL_SYSTEM_DB_CONNECTIONS=7` and
  `ROLL_SWAP_SOURCE`, so that rolld runs under `rolld supervise`), each held to two processors as on
  the smallest machine the template allows, and HAProxy in front as the NLB: TCP
  passthrough on every public port, PROXY protocol v2, `GET /healthz` on 7070 every second, out
  after two failures (the drain delay is 5 s to match). A fourth node is the scale-out
  (`--profile scale`). Ports are published on 127.0.0.1 and the test drives the stack from the
  host by the edge's hostnames (`*.localhost` resolves to loopback).
- **The load**, through the load balancer, with real clients, each writer recording every
  acknowledged write and a reader beside it: roll code (API landings on four repos, `git push` and
  fetches over `git.`), Redis (RESP over TLS with SNI, a `sync` database), NoSQL (CQL over TLS with
  SNI, a `sync` database), streams (librdkafka, SASL_SSL, `acks=all`, idempotent), storage
  (aws-sdk-s3, path and virtual-host style, multipart uploads), tasks (publish with `dedup_id`,
  pull and ack), queues (lapin over AMQPS with the URL the API gave a vhost, publisher confirms to
  a quorum queue, a consumer with manual acks), search (the Elasticsearch REST API on the
  cluster's own hostname with its password: documents `PUT` by id, realtime `GET`s, and an
  `_mget` of every acknowledged document at the end), roll mysql (a MySQL driver's pool over TLS on
  port 3306: transactions over two tables, some held open; it is on in this stack only, and takes some
  20 s of the run, until its databases sleep).
- **The disruptions**: SIGKILL of the node holding the most leases (started again afterwards); a
  rolling restart, each node stopped with SIGTERM (it must exit 0 holding no lease) and healthy
  again before the next; a fourth node joining and leaving. After each, every tenant lease must be
  on the node placement prefers.
- **The checks**: every acknowledged write reads back; nothing is duplicated where the product
  promises exactly once (code landings, Kafka records, storage keys), tasks' at-least-once
  deliveries carry the message id the publish returned, and every confirmed queues publish is
  delivered (at least once, by message id); every client-visible error is a kind the
  product's docs allow (`Product::allows` lists them, with the docs they come from); no operation
  fails after the client retry policy. It prints writes, acknowledgements, verified writes,
  errors by kind and the longest stall, per product and per disruption.
- **roll mysql's own run**, `ROLL_E2E_MYSQL=1`, instead of all that: 200 sleeping databases that wake at
  once, a node that goes silent without a connection breaking (cut off with `iptables`
  from the image `ROLL_E2E_NET_IMAGE`, `nicolaka/netshoot` by itself), and a swap of every node to another build, with mysql2 and HikariCP
  as clients beside (their containers fetch the drivers from npm and Maven).

## Where everything lives

| part | path |
| --- | --- |
| AWS stack | `deploy/cloud/aws/roll-cloud.yaml` |
| local fleet and its end to end test | `deploy/cloud/local/`, `crates/rolld/tests/fleet_e2e.rs`, `scripts/test-fleet.sh` |
| Cloudflare zones and records | `deploy/cloud/cloudflare/` |
| fleet image | `deploy/cloud/Dockerfile` |
| deploy pipeline | `.github/workflows/deploy.yml` |
| cluster layer | `crates/roll-cluster`; rolld's settings and handle in `crates/rolld/src/cluster.rs` |
| edge (TLS, SNI, ACME, PROXY protocol, routing) | `crates/roll-edge` |

## Status

| part | state |
| --- | --- |
| code + agents on the cluster layer | built: `crates/roll-cluster` with Memory, Postgres and DynamoDB backends; `ROLL_CLUSTER_*`, `ROLL_NODE_ID`, `ROLL_ZONE`, `ROLL_ADVERTISE_URL`, `ROLL_DRAIN_TIMEOUT` in rolld |
| AWS stack, image, pipeline, Cloudflare | built (`deploy/cloud/README.md`); not yet run against AWS |
| edge | built (`crates/roll-edge`, `rolld/src/edge.rs`); not yet run against AWS |
| control-plane auth lockdown | built (`ROLL_ADMIN_TOKEN`, `crates/roll-auth`, `rolld/src/auth.rs`); customer accounts next |
| product switches, JSON logs, metrics and their alarms | built (`ROLL_PRODUCTS`, `ROLL_LOG_FORMAT`, `GET /v1/info`); not yet run against AWS |
| GitHub resilience | done |
| storage on the cluster layer | built (`storage:meta`, `s3-server/src/cluster.rs`); per-account logs designed |
| tasks on the cluster layer | built (`tasks:cell:default`, `tasks/src/fleet.rs`); tenants per node designed |
| redis on the cluster layer | built ("Redis on the fleet"); not yet run against AWS |
| nosql on the cluster layer | built: lease `nosql:db:<id>`, catalog on the system database, CQL spliced to the owner (SNI or SASL user), fenced manifests (docs/nosql/architecture.md, "On a fleet") |
| streams on the cluster layer | built (`stream:cluster:<id>`, catalog on the system database, acknowledgements from a write-ahead log in S3, kafka splices); not yet run against AWS |
| queues on the cluster layer | built: lease `mq:<vhost>/<queue>`, metadata on the system database (schema `mq`), logs in S3 Standard with group commit (no keepers, no proxies), drain = roll-cluster's (docs/queues/deploy-aws.md) |
| fleet end to end test | built (`pnpm test:fleet`, "Testing the fleet"): every product but postgres through a SIGKILL, a rolling restart and a scale-out, through HAProxy with PROXY v2 |
| postgres on the cluster layer | built on roll's engine ("Postgres on the fleet"); not yet run against AWS. The system database on it: designed |
| isolated work on Fargate | built ("Isolated work": checks, previews and sandboxes as Fargate tasks, `crates/roll-fetch`, the stack's isolated subnets and runner templates); not yet run against AWS |

### Open items

- **Postgres on the fleet** is on for roll's admins alone (`ROLL_PG_TRIAL`): roll's engine isn't
  ready for customers yet (`crates/pg-engine/README.md`). "Postgres on the fleet" lists what's
  missing around it.
- **Isolated work** hasn't run against AWS, and a Fargate sandbox's home doesn't survive a sleep
  ("Isolated work", "Not done yet").
- **Buckets on roll.site** are served by host (`<bucket>.roll.site/<key>`, the Worker's
  `ROLL_BUCKET_DOMAIN`) and by path on the zone (`roll.site/<bucket>/<key>`); set the deployment's
  CDN `base_url` to `https://roll.site` so purges reach both. Bucket names starting `chg-` or `sbx-` are
  reserved for previews.
- **Queues' confirm latency.** Queue logs are S3 Standard objects, group-committed per node: a
  publisher confirm waits about 73 ms p50 (240 ms p99) with S3's latency modelled at 25 ± 10 ms per
  request (docs/benchmarks/queues-fleet.md), so one queue's throughput is its confirm window over
  that. Keepers embedded in the nodes (a 2-of-3 quorum across zones on local disks) would confirm
  in about 2 ms, but need dynamic quorum membership and re-replication as nodes come and go
  (docs/queues/storage.md, "On roll cloud"). Pipelining the object log's appends would bring S3
  towards one PUT per confirm. Not yet measured against real S3.
- **A node that gives up one product's leases alone** (an idea for later): placement knows only whole
  nodes, so a node whose search log failed ends instead (docs/search/architecture.md).
- **Single active consumer across nodes.** Stream protocol single-active-consumer groups are
  coordinated by each node's stream server. Behind the edge a group's consumers reach whichever
  nodes the NLB picks, and consumers of one group on different nodes are each active. It needs
  the group kept at the stream's owner (the router could carry registrations and
  `ConsumerUpdate`s as it carries subscriptions). Off the edge clients connect to the owner, and
  groups work.
- **code-control `automations::a_run_starts_an_agent_waits_for_it_and_notifies`** failed once on
  GitHub under load and never locally; its helpers now wait up to 60 s for the state they check
  (they had 5–20 s), and reading the engine, relay and event stream found no race. If it fails
  again, keep the panic message: it names the helper that gave up.
- **Per-table tombstone GC switches** (`/column_family/tombstone_gc/<ks>:<cf>`,
  `/storage_service/tombstone_gc/<ks>`) are answered without doing anything in roll nosql, as the
  per-table autocompaction switch was until it broke a conformance test.
- **Images not pinned by digest**: the bases of the `deploy/` Dockerfiles that end-to-end gates
  build (`deploy/code`, `deploy/queues`, `deploy/nosql`). Every other image a suite or gate
  pulls is `tag@sha256:<multi-arch index>`, the Postgres compute images included
  (`pg_control::config::IMAGES`, which the gates' pre-pulls read).
- **What the fleet test showed** (`pnpm test:fleet`, 2026-11-08; "Testing the fleet"). Each run
  makes about 4.5k code landings, 6.5k Redis `SET`s, 6k CQL `INSERT`s, 21k Kafka records, 3k
  objects and 1k–2k tasks publishes through a SIGKILL, a rolling restart and a scale-out. Every
  drained node exited 0 holding no lease, and placement was right after every scenario. It found:
  a lost acknowledged tasks publish (a dedup claim committed apart from its message: fixed with
  `Store::write_all`, and the tasks consumers that fell behind a backlog: fixed by committing a
  pull once), takeover after a crash at about 10 s, a stopping node waiting for the load balancer
  twice, and NoSQL and streams handing out internal endpoints behind the edge (all three fixed by
  lane `cloud/hardening`), and an image that didn't build. Still open from it:
  - **Streams stall the longest on a planned handoff**: a producer waited 2.7–6.1 s for
    acknowledgements during the rolling restart (Redis and NoSQL at most 2.6 s, others under
    1.5 s); each move costs librdkafka a reconnect and a metadata refresh.
  - The takeover and stop-order numbers above predate the hardening fixes: rerun the fleet test to
    measure them again.
- **What the fleet test showed for queues** (2026-11-09, lane `cloud/queues-finish`; about 8–10k
  confirmed AMQPS publishes a run, the SIGKILL aimed at the queue's owner with
  `ROLL_E2E_KILL=mq:fleet/orders`). Nothing confirmed was lost and the only errors were closed
  connections. It found, and the lane fixed: nodes reaching 2,547 open descriptors at a drain
  against a soft limit of 1024 (a log's flush deleted every spent group-commit object at once;
  rolld now also raises the limit to the hard one), which stalled Redis and NoSQL 10–15 s on
  every rolling restart; the edge cancelling queue connections before queues closed them, which
  hung publishes on a draining node for 10 s (now 1.0 s at most); a dead writer's stream drained
  one request at a time (12.7 s for 1,040 objects, now about 3 s); RPC connections to a dead node
  kept until TCP gave up (now dropped after 8 s without an answer). Still open:
  - **Queues' takeover after a crash** is the longest stall of any product (19.8 s: the lease's
    9.5 s, the drain's 3 s, then about 7 s replaying the log the drain wrote as one object per
    group commit). Writing those records into larger objects when draining, or reading ahead on
    replay, would bring it near the lease.
