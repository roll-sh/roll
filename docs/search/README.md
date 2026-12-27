# roll search

Elasticsearch-compatible search clusters that cost nothing while idle, wake in milliseconds,
branch instantly and keep their data on object storage. Clients speak the Elasticsearch REST API
(or OpenSearch's): the official clients, searchkick, Laravel Scout and Spring Data work by
changing the URL. Semantic and hybrid search work as on Elasticsearch 9: `semantic_text` fields
embed with no key through roll's own multilingual-e5-small (the preconfigured
`.multilingual-e5-small-elasticsearch` endpoint, run on the node's CPUs as Elasticsearch's ML
nodes run it), or through the model provider you configure (`_inference`: OpenAI or any
compatible server, Cohere, Anthropic, …; the key sealed in the cluster), and `rrf`/`linear`
retrievers mix them with lexical search.

Guides for people building on roll search, one per workload, start with the first query in a
minute: [guides/](guides/README.md) (site search, e-commerce, logs, RAG, multi-tenant SaaS). This
README is the operator's and internals' view.

Design: [architecture.md](architecture.md). Cross-crate interfaces: [contracts.md](contracts.md).
Which Elasticsearch and OpenSearch releases roll answers as, how soon it follows a new minor, and
what clients of other versions see: [compatibility.md, Version policy](compatibility.md#version-policy).
On AWS search runs on the roll cloud fleet with every other product (docs/cloud/README.md).

## Run it

`rolld` serves search next to the other roll services:

```sh
cargo run -p rolld                      # REST on 127.0.0.1:59200, roll API on 127.0.0.1:7070
pnpm dev                                # dashboard: /dashboard/search
```

| flag (env)                                         | default           | |
| -------------------------------------------------- | ----------------- | - |
| `--search-http` (`ROLL_SEARCH_HTTP`)               | `127.0.0.1:59200` | Elasticsearch REST listener (HTTP/1.1), and OTLP over gRPC on the same port (HTTP/2) |
| `--search-tls-cert`, `--search-tls-key`            |                   | serve HTTPS (PEM; ALPN `http/1.1`, then `h2` for gRPC clients) |
| `--search-domain` (`ROLL_SEARCH_DOMAIN`)           |                   | clusters at `<name>.<domain>` (SNI / `Host` routing) |
| `--search-idle-unload` (`ROLL_SEARCH_IDLE_UNLOAD`) | `300`             | seconds without requests before a cluster sleeps (default for new clusters) |
| `--search-follow-poll-ms` (`ROLL_SEARCH_FOLLOW_POLL_MS`) | `1000`      | cross-cluster replication: how often a follower index looks at its leader while its looks find something |
| `--search-follow-idle-poll` (`ROLL_SEARCH_FOLLOW_IDLE_POLL`) | `30`    | seconds an idle follower index waits between looks at most (the wait doubles after each look that finds nothing) |
| `--search-follow-max-indices` (`ROLL_SEARCH_FOLLOW_MAX_INDICES`) | `64` | the most follower indices one cluster may have |
| `--search-cache-bytes`                             | 10 GiB            | local disk cache for segments |
| `--search-sync-objects`                            | off               | acknowledge writes once the WAL is in object storage (ephemeral disks) |
| `--search-proxy-protocol`                          | off               | PROXY protocol headers (behind an NLB or HAProxy) |
| `--search-client-ip-header` (`ROLL_SEARCH_CLIENT_IP_HEADER`), `--search-trusted-proxies` (`ROLL_SEARCH_TRUSTED_PROXIES`) | | the header a trusted proxy writes the client's address in (`CF-Connecting-IP`), believed only from those CIDRs; for IP allowlists (architecture.md, "Client addresses and IP allowlists") |
| `--search-history` (`ROLL_SEARCH_HISTORY`)         | `86400`           | the point-in-time window a cluster has unless it sets its own (`history_s`), seconds (0: none): how far back it can be reset or branched |
| `--search-history-max` (`ROLL_SEARCH_HISTORY_MAX`) | `--search-history`'s | the longest `history_s` a cluster may set (never less than `--search-history`); lowering it caps clusters' windows at once. A window past the node's default also keeps the node's shared WAL that long, unbilled: raise it knowingly ([Backups and history](#backups-and-history)) |
| `--search-backup-days` (`ROLL_SEARCH_BACKUP_DAYS`) | `14`              | days of daily snapshots the policy every new cluster gets keeps (`cloud-snapshot-policy` on `found-snapshots`; 0: new clusters get none) |
| `--search-script-memory-mb` (`ROLL_SEARCH_SCRIPT_MEMORY_MB`) | `64` | memory one Painless execution may hold, MiB (0: no limit); tenants can't raise it (compatibility.md, "Painless memory per execution") |
| `--search-gc-interval`                             | `3600`            | garbage collection of unreferenced objects (0: off; one node per bucket) |
| `--search-deleted-retention-days` (`ROLL_SEARCH_DELETED_RETENTION_DAYS`) | `7` | days a deleted cluster can be restored, its storage billed meanwhile (0: deleted at once) |
| `--search-test-features`                           | off               | publish Elasticsearch's test features (YAML suites through `--cluster-hook`; test deployments only) |
| `--search-max-time` (`ROLL_SEARCH_MAX_TIME`) | `60`, none on an open daemon | seconds one request that searches may run, all its shards and phases together (node setting `roll.search.max_time`; 0: no cap; compatibility.md "Operations") |
| `--search-max-clusters-per-person` (`ROLL_SEARCH_MAX_CLUSTERS_PER_PERSON`) | `50` | clusters a signed-in person may own, branches included (0: no cap; the operator and admins aren't capped) |
| `--search-max-always-on-per-person` (`ROLL_SEARCH_MAX_ALWAYS_ON_PER_PERSON`) | `2` | of those, always-on ones (`idle_timeout_s` 0) (0: no cap) |
| `--search-reseal-wakes-per-minute` (`ROLL_SEARCH_RESEAL_WAKES_PER_MINUTE`) | `6` | sleeping clusters this node wakes a minute (at least 1), one after the other, to seal their secrets again after a deployment-key rotation (unbilled; architecture.md, "Key rotation") |
| `--search-audit-retention-days` (`ROLL_SEARCH_AUDIT_RETENTION_DAYS`) | `7` | how long each cluster's security audit log keeps its entries |
| `--search-audit-max-mb` (`ROLL_SEARCH_AUDIT_MAX_MB`) | `32` | audit entries kept per cluster, compressed MiB; past it the oldest go |
| `--search-embed-model` (`ROLL_SEARCH_EMBED_MODEL`) | `e5`              | `off`: the E5 endpoint answers as Elasticsearch without ML nodes (429), and no weights are fetched |
| `--search-embed-url` (`ROLL_SEARCH_EMBED_URL`)     | pinned Hugging Face revision | where the model's two files are fetched from, once, into `<home>/search/models` (`<url>/model.safetensors`, `<url>/tokenizer.json`, checked against the pinned SHA-256 digests) |
| `--search-embed-dir` (`ROLL_SEARCH_EMBED_DIR`)     |                   | read the model's files from this directory instead (air-gapped nodes; same digests) |
| `--search-embed-workers`, `--search-embed-cpus` (`ROLL_SEARCH_EMBED_WORKERS`, `ROLL_SEARCH_EMBED_CPUS`) | a third of the CPUs, not pinned | the embedding pool's threads, and the CPUs they're pinned to (`0-5,18-23`) |
| `--search-embed-idle` (`ROLL_SEARCH_EMBED_IDLE`)   | `300`             | seconds without inputs before the model leaves memory |
| `--search-embed-queue`, `--search-embed-queue-mb` (`ROLL_SEARCH_EMBED_QUEUE`, `ROLL_SEARCH_EMBED_QUEUE_MB`) | `4096`, `64` | inputs, and MiB of them, one cluster may have queued; past either a call gets 429 `es_rejected_execution_exception` |
| `--search-embed-node-queue-mb` (`ROLL_SEARCH_EMBED_NODE_QUEUE_MB`) | `512` | MiB of inputs every cluster's queues hold together; past it a call gets 429 |
| `--search-embed-max-inputs` (`ROLL_SEARCH_EMBED_MAX_INPUTS`) | `2048` | inputs per inference call (400 past it); each input is cut to the start its 512 tokens come from, so its length isn't capped |
| `--no-search`, `--search-only`                     |                   | shorthands for `ROLL_PRODUCTS` without search, or with only search |
| `--search-public-url` (`ROLL_SEARCH_PUBLIC_URL`)   |                   | the front clients use (a load balancer): cluster URLs name it |

Search is one of rolld's products (`ROLL_PRODUCTS`, `crates/rolld/src/products.rs`): `/v1/search`
sits behind rolld's operator token (`ROLL_ADMIN_TOKEN`) like every product's API. On a cluster
(roll cloud: `ROLL_CLUSTER_SECRET`, a cluster backend, `ROLL_SYSTEM_DATABASE`, S3) every search
cluster is served by the holder of its lease `search:cluster:<name>`, its catalog is in the system
database and any node's REST port forwards a request to the owner (architecture.md, "On the
fleet").

Storage is rolld's: `--s3-bucket` (with `--s3-prefix`, `--s3-endpoint`), or `<home>/objects`.
Local disk under `<home>/search/` holds `search.db` (the control plane's SQLite) and the cache.

The built-in embedding model (`crates/search-embed`, `crates/search-server/src/embed.rs`;
compatibility.md, "Inference"): `intfloat/multilingual-e5-small` (MIT), in Rust on the CPU (Hugging
Face's `tokenizers`, and `gemm` on one thread per worker; no Python, no GPU). A node fetches its two
files (`model.safetensors`, 471 MB, and `tokenizer.json`, 17 MB) once, on the first input any
cluster sends it, into `<home>/search/models/multilingual-e5-small/<revision>/`, from the pinned
revision or `--search-embed-url` (a mirror), and checks both against the SHA-256 digests pinned in
`search_embed::FILES` before loading them. Tenants never choose where weights come from. On an
air-gapped node copy the two files of that revision into a directory and pass `--search-embed-dir`;
the same digests are checked. `--search-embed-model off` turns it off. The model loads on first use
(about a second from the cache) and leaves memory after `--search-embed-idle` seconds without
inputs, so a node whose clusters don't embed holds nothing. Its memory (about 470 MB while loaded,
plus the batches running) counts against `--search-memory-mb`: clusters unload to make room for it.

## Use it

```sh
roll search clusters create app            # prints the URL, user and password (shown once)
curl -u app:<password> http://127.0.0.1:59200/
roll search request app PUT /products '{"mappings":{"properties":{"title":{"type":"text"}}}}'
roll search request app POST /products/_bulk @products.ndjson
roll search request app GET '/products/_search?q=title:shoes'
roll search clusters branch app app-preview              # instant copy, its own password
roll search clusters branch app app-yesterday --at 1d    # as of a day ago
roll search reset app --at 2h                            # in place: the data as it was 2 hours ago, the same URL and password
roll search reset app --from app-undo-x7k2q              # undo that (the copy the reset printed)
roll search clusters update app --history 7d             # how far back it can go (up to the node's maximum)
roll search clusters create app2 --no-backups            # without the daily snapshot policy
roll search clusters indices app
roll search clusters usage app                           # cost vs Elastic Cloud / Amazon OpenSearch
roll search clusters password app | unload app | delete app | url app | show app | list
roll search clusters list --deleted                      # deleted in the last 7 days, with purge dates
roll search clusters restore srch_… [--name app-2]       # back as it was (under another name if app isn't free)
roll search clusters update app --allow 203.0.113.0/24=office --allow 2001:db8::/32   # only these networks reach its endpoint
roll search clusters update app --allow-any                                          # anyone again
roll search index create app books '{"mappings":{"properties":{"title":{"type":"text"}}}}'
roll search docs put app books 1 '{"title":"dune"}' --refresh
roll search index bulk app books @books.ndjson --refresh
roll search index search app books --q title:dune
roll search docs get app books 1 | delete app books 1
roll search keys create app worker --expires-in 30d   # a data-only API key, shown once (--access admin for all)
roll search keys create app web --read-only --indices books   # a frontend's key: searches books, writes nothing
roll search keys create app drain --access append --indices logs-app   # a log drain: adds to the data stream, can't read it
roll search keys list app | revoke app <id>
roll search index show app books | mapping … | delete-by-query … | delete app books
```

Relevance tuning (synonyms, query rules, settings, explanations):

```sh
roll search synonyms put app furniture synonyms.txt        # Solr lines (couch, sofa / ny => new york) or Elasticsearch's JSON
roll search synonyms list app | get app furniture | delete app furniture
roll search rules put app promos @rules.json               # {"rules": […]}: pin or exclude documents for a query
roll search rules test app promos query_string=shoes       # which rules match
roll search rules list app | get app promos | delete app promos
roll search indices settings set app books index.roll.analytics.enabled=true index.roll.suggestions.enabled=true
roll search indices settings get app books [--defaults]
roll search explain app books 1 --q title:dune             # why a document matches, and its score
```

Semantic search with roll's own model, no key (Elasticsearch's preconfigured E5 endpoint):

```sh
roll search request app PUT /articles '{"mappings":{"properties":{"body":{"type":"semantic_text","inference_id":".multilingual-e5-small-elasticsearch"}}}}'
roll search request app POST '/articles/_doc?refresh=true' '{"body":"Passwords can be reset from the sign-in page."}'
roll search request app POST /articles/_search '{"query":{"semantic":{"field":"body","query":"elfelejtettem a jelszavam"}}}'
```

Or through a provider (or the dashboard's Inference tab):

```sh
OPENAI_API_KEY=… roll search inference create app emb --model text-embedding-3-small   # key from the environment, sealed in the cluster
roll search request app PUT /articles '{"mappings":{"properties":{"body":{"type":"semantic_text","inference_id":"emb"}}}}'
roll search request app POST '/articles/_doc?refresh=true' '{"body":"Passwords can be reset from the sign-in page."}'
roll search request app POST /articles/_search '{"query":{"semantic":{"field":"body","query":"forgot my password"}}}'
roll search inference list app | test app emb "some text" | delete app emb
```

Answers generated from search hits (chat with citations, RAG) are designed in [rag.md](rag.md).

A team's identity provider can sign services in to a cluster with its own JWTs: a `jwt` realm
(`PUT _roll/security/realm/{name}`, Elasticsearch's realm settings) and role mappings, at the
cluster's own address ([sso.md](sso.md); OIDC for Kibana and SAML are its next slices):

```
roll search request app PUT /_roll/security/realm/idp '{"type":"jwt","order":1,"allowed_issuer":"https://idp.example.com","allowed_audiences":["search"],"pkc_jwkset_path":"https://idp.example.com/jwks.json","claims.groups":"groups","client_authentication.type":"none"}'
roll search request app PUT /_security/role_mapping/readers '{"enabled":true,"roles":["viewer"],"rules":{"all":[{"field":{"realm.name":"idp"}},{"field":{"groups":"search-readers"}}]}}'
curl -H "Authorization: Bearer $IDP_TOKEN" https://app.search.example.com/logs-*/_search
```

A cluster's name is its identity: the Basic auth user, the host label under `--search-domain`,
`cluster_name` in `GET /`. Names are DNS labels (lowercase letters, digits, `-`) and can't
change, except by restoring a deleted cluster under another name when its own was taken. Clients authenticate with Basic auth (`<name>:<password>`, or any user at the cluster's
own host), `Authorization: ApiKey base64(<name>:<password>)` or
`Authorization: Bearer <name>_<password>`.

## roll API

`/v1/search` on the rolld API port (`crates/search-control/src/api.rs`). Errors are
`{"error": "..."}` with 400, 404, 409, 413 (a console request over the cluster's body limit) or
500.

**Who reaches it** (docs/accounts.md, "Phase 2"). rolld's gate lets in the operator's token,
admins and every signed-in person (`Access::User`, `crates/rolld/src/auth.rs`), and search scopes
them (`api::Caller`):

- A cluster has an `owner`: the signed-in person (`usr_…`) who made it. The operator's and
  admins' clusters, and every cluster made before owners, have none (`null`). A branch keeps its
  parent's owner, whoever cuts it.
- The operator and admins see and manage every cluster.
- Anyone else lists only their own clusters, creates and branches clusters that are theirs, and
  gets 404 (`no search cluster <id>`, as for one that doesn't exist) from every
  `/v1/search/clusters/{id}/…` route about another's, and from a create whose `parent` is
  another's. The check reads the owner from the catalog after resolving the cluster, before a
  fleet forwards the call to the cluster's owner node and again there (behind its own gate).
- A person may own at most `--search-max-clusters-per-person` clusters (default 50) and, of
  those, `--search-max-always-on-per-person` always-on ones (`idle_timeout_s` 0; default 2); 0 is
  no cap. Branches count toward their owner (the parent's), whoever cuts them; clusters with no
  owner count toward nobody. Past a cap a person's create or branch, or a `PATCH` that makes one
  of their clusters always-on, answers 409 naming the cap, their count and the flag that raises
  it (for always-on: a cluster that sleeps when idle doesn't count). The operator and admins
  aren't capped, also when they cut a branch of a person's cluster. The count is
  `list_owned`'s, made in the insert's or update's own catalog transaction (SQLite's single
  writer; on a fleet Postgres `SERIALIZABLE`, which re-runs one of two racing creates), so two
  creates at the cap can't both pass. Lowering a cap removes nothing: a person over it keeps their
  clusters and can change an always-on one's other settings, but adds no more.
- `GET /v1/search` gives a person versions, endpoint, defaults, history window, pricing and their
  `caps` (`{clusters, always_on}`), but not where the node keeps its data (`storage`) or its
  node-wide figures (`loaded`, `cache`).
- A person's own token (docs/permissions.md, "Users' own tokens") acts as them: it reaches search
  (`search` is in `USER_REACH`) and sees only their clusters, narrowed again by its rules.
- Terraform (below) calls these routes as `roll search` does, with the same tokens: a person's
  configuration manages only their clusters and is held to their caps (a create past one fails
  with the cap's message).
- A person's workspace project stands only for their own clusters (`Workspace::trusts`: rolld's
  `Owners` reads the owner), so previews, roll secrets' links and roll apps' links take only
  those.
- A snapshot repository's credentials may be roll secrets references (`roll://ENV/KEY`,
  architecture.md "Snapshots"), but only through roll's API
  (`PUT /v1/search/clusters/{id}/repositories/{name}`, the cluster's `admin` for roll-access), by a
  caller roll secrets lets reveal each one (`Caller::allows`), who is kept as their maker. The
  cluster's own endpoint refuses them (400): its password or an API key with `manage` is no grant to
  read a project's secrets. Each use re-checks that the maker still may reveal them; only a cluster
  on a project's canvas that stands for it resolves one, and a branch resolves as an untrusted copy
  of the cluster it came from (no protected environment, no sensitive key).
- Nothing in the API is node-wide besides `GET /v1/search`'s figures: node settings and the
  default repository are rolld's flags (`--search-*`), not routes. A cluster's data plane is
  unchanged: the REST port with the cluster's own credentials, which give what any tenant gets.

`crates/search-control/tests/control.rs`
`people_reach_only_their_own_clusters_within_their_caps` covers it.

**Branches and what they inherit.** A branch starts from a copy of its parent's state, its
recurring jobs and outside storage included. So that it never acts as its parent, a new
branch's first load (before any job can run) marks what it inherited (`search_es::branch`).
The catalog records a pending mark when the branch is made (`inherit_pending`), the control
plane passes the parent's id as `ClusterConfig::branch_of` only while it is pending, and a load
that marked clears it. Branches made before this existed have no pending mark: their jobs stay
their own. During a rolling deploy, a branch made by a new node and first loaded by an old one
runs as before, and is marked on its next load by a new node: jobs its owner added in between
are then paused too (put them again to resume them).

- Repositories in a bucket the tenant named (`s3`, `gcs`, `azure`) are registered read-only, as
  Elastic Cloud registers another deployment's repository. The branch lists and restores the
  parent's snapshots there; creating, cloning and deleting snapshots, `_cleanup` and SLM
  retention are refused with Elasticsearch's read-only repository errors. Registering a
  repository at an inherited place again keeps it read-only unless the request says
  `readonly: false` (the owner's decision, with the credentials sent again). A place is the
  bucket (an `azure` container, its default when unnamed) and the `base_path` without outer
  slashes, whatever the type or endpoint, so `prod/` is `prod`. The check guards against
  accidents, not against the owner: an `s3` `endpoint` naming a bucket's own host with
  `path_style_access` places keys in that bucket without matching. A repository anywhere else
  behaves as on any cluster. roll's default repository (`found-snapshots`) and `fs` repositories keep their
  contents in the cluster's own storage, which a branch has its own copy of: they stay writable,
  and the branch's snapshots and deletions there never reach the parent's.
- SLM policies stay visible but don't run, and their retention deletes nothing:
  `last_failure` says the policy was inherited, `next_execution` is left out and `_execute`
  answers 409. Putting the policy again makes it the branch's own. Until then an ILM
  `wait_for_snapshot` on one waits; an index that reaches the step on the branch has a
  `step_info` that says why (one already waiting when the branch was made keeps the parent's).
- Watches are inactive (`status.state.active: false`, as `_deactivate` leaves them), so a
  webhook or email isn't sent twice. Activating one is the branch owner's decision.
- Connectors stay paused: a sync reads its source with the parent's stored credentials, so no
  job of an inherited connector becomes due or starts on the branch (one already waiting stays
  `pending`, and its schedule makes none). Putting the connector again, or writing its
  configuration, makes it the branch's own, and its syncs run from then on, as an SLM policy
  put again does. The parent's credentials don't come along: the branch gives them again in
  that write (or later), since sealed values are bound to the cluster they were written on.
- ILM, ISM, data stream lifecycles, transforms and rollups work inside the branch's own indices
  and keep running. A step of theirs that writes to an inherited repository is refused like
  any write there, and ILM's `cleanup-snapshot` leaves a snapshot in one alone (it is the
  parent's).
- The branch's `reindex_whitelist` starts empty: the remotes the parent may read from are the
  parent's, so a branch reads from a remote only once its owner whitelists it (`PATCH`, or a
  migration into the branch). The parent's CORS origins, IP allowlist and `browser_per_minute`
  stay, since a branch usually serves the same pages, but none of its browser keys work there (a
  key works only on its own cluster, below): a page pointed at a branch, roll previews' included,
  needs a browser key of the branch's own.
- Discover's saved searches don't come along: they are roll's catalogue's, not the cluster's
  data, and a branch (a roll preview's too) starts with none. A view the branch needs is saved
  there again (its URL opens the same view on either cluster).

`a_branch_acts_as_none_of_its_parents` in the same file covers it.

**IP allowlists** (Elastic Cloud's traffic filters, AWS OpenSearch Service's IP policies). A
cluster's `ip_allowlist` lists the networks that may reach its endpoint: at most 64 entries,
each a CIDR or address, IPv4 or IPv6, given as a string or `{cidr, description?}` (as roll
apps' `allow_ips`), kept canonical (`10.1.2.3/8` is `10.0.0.0/8`). `[]`, the default, admits
anyone. The cluster's owner sets it like any setting: `PATCH`, `roll search clusters update
--allow`/`--allow-any`, or the dashboard's Settings. It is the `PATCH` route's `admin` action
for roll-access. Every request to the endpoint is checked first, before its credentials and
before a sleeping cluster wakes. A request from elsewhere gets 403
`{"ok":false,"message":"Forbidden due to traffic filtering"}`, wrong credentials included. The
same list decides what a person sends on to the cluster through roll (the console, the per-index
routes, Discover: every `/v1/search/clusters/{id}/…` route but the ones that manage the cluster):
from an address outside it, 403 `{"error": "Forbidden due to traffic filtering: <address> isn't in
cluster <name>'s IP allowlist…"}`, as Kibana sits behind Elastic Cloud's traffic filters. Managing
the cluster stays behind roll's sign-in alone and works from anywhere: its settings (the allowlist
itself, so nobody locks themselves out), keys, alerts, usage, metrics and the audit log ("Audit
log" below has the list). Branching isn't managing: a branch is a copy of the cluster's data, so
the parent's list decides who may make one (`POST …/branches` and `POST /v1/search/clusters` with
a `parent`). Branches start with their parent's list, and a branch with a list of its own (wider,
narrower or none) needs `admin` on the parent, as changing the parent's does (else 403). How the client address
is decided (PROXY protocol, a trusted proxy's header, the fleet's signed forwards), and what an
owner must allow for roll apps and previews, is in architecture.md, "Client addresses and IP
allowlists". `crates/search-control/tests/control.rs` `ip_allowlists_turn_addresses_away_before_credentials`,
`the_audit_log_names_who_did_what_through_roll` and `tests/cluster.rs`
`a_forward_carries_the_clients_address_to_the_owner` cover it.

**App search with no mapping** (the `app` preset; Algolia's, Typesense's and Meilisearch's first
ten minutes; guides/app-search.md). `roll search index create <cluster> <index> --preset app`, the
new-index editor's **Start from: app search**, or `POST …/indices/{index}/preset` with
`{"preset": "app"}` (MCP `search_create_app_index`) makes the index and the search application
`<index>-search` over it:
- *the index*: dynamic templates (a string is `text` with a `keyword` subfield; every number a
  `double`, so a price first sent as `10` keeps later decimals; a number, boolean or date gets a
  `keyword` subfield too; every value is copied into the catch-all `_app.text`, which `q` searches
  and whose `index_prefixes` (1 to 10 letters) serve prefixes; no `search_as_you_type`, whose
  shingles and edge n-grams made an index 5.4× the size of a plain one and its indexing 7–10× the
  CPU, against 1.8× and 1.6–2.3× now), and `index.mapping.total_fields.ignore_dynamic_beyond_limit`,
  so fields past the 1,000-field limit (about 500 fields) stay unmapped in `_source` instead of
  failing the document;
- *the template*: `{"params": {"q", "filters", "facets", "highlight", "sort", "from", "size"}}`,
  checked by its dictionary. `q` reads only the catch-all field, so a search's clauses and cost
  follow its words, never the record's width (150 string fields answer as 5 do). Its dictionary
  refuses an unknown param, a wrong type, more than 20 `facets` or 10
  `highlight` fields, a `highlight` field with `*` or `?`, an empty `filters` (a 400
  `validation_exception`; `["*"]` would highlight every field with the fuzzy query, 32 s at 40
  string fields on Elasticsearch 9.5.5). Every word is
  typo-tolerant (`fuzziness: AUTO:4,8`, `prefix_length: 1`), the last a prefix
  (`match_bool_prefix`), and the words near each other ranked higher (`match_phrase`, `slop` 2,
  boost 2: on 2,000 products and 18 queries, Elasticsearch 9.5.5 gives every query the same first
  hit as `search_as_you_type`'s shingles did, and 98% of the same top 10); no `q` matches every
  document; `filters` is one query; facets are
  `terms` aggregations on `<field>.keyword` named after the field. Highlights mark the fields
  `highlight` names, typos included; without it, every field the words match exactly or the last
  word prefixes (a fuzzy query highlighted over every field took 14 s at 40 string fields on
  Elasticsearch 9.5.5 and ran it out of heap at 150; this takes 0.3 s at 40). A browser key's
  highlights stay within its limits (below): past them, the hits answer without highlights and
  the answer says `"highlight_skipped": "highlighting skipped: too many fields or too much text;
  name up to 10 fields in highlight"` (per `_msearch` item: no item's limits reach another), never a
  400. Lists render by
  position (Mustache can't tell a list's last item), and the sort as `{{#sort.size}}`, so a field
  named `sort` sorts.

A browser key made for the application (`roll search browser-keys create <cluster> <name>
--application <index>-search`, with `--per-minute` and `--per-ip-per-minute`) runs only that
search, under the key's highlight budget (below). It reads what the application's `indices` name
now: only the cluster's admins can change the application, and a repointed application takes its
keys along (revoke them first). Both objects are Elasticsearch's own, so a stock client calls them
and the owner can edit them. Making the preset again answers the same, and finishes one that
stopped between the index and the application (two at once both answer it); an index the preset
didn't make (no `_meta.roll_preset` and catch-all field: create a new preset index and reindex), an `<index>-search` name an index or alias has, or an application of that
name over other indices is a 409, and OpenSearch-flavor clusters a 400 (no search applications);
the index is deleted again if this run made it and the application can't be put. `roll-access`
classes the route as a write of the index (docs/permissions.md says why that's enough).
`search-es/tests/fixtures/xpack/app_preset.json` holds what Elasticsearch 9.5.5 answers for the
preset's index and searches, its refusals included (`app_preset.rs`'s unit test checks the fixture
is the preset); `crates/search-control/tests/control.rs`
`an_app_preset_index_searches_pushed_json_from_the_browser` (150 string fields too, and a
hand-written fuzzy highlight past the key's limits) and roll-cli's
`an_app_preset_index_is_searchable_from_a_browser_key` cover the flow.

**Search from the browser** (Algolia's search-only and secured API keys, Typesense's scoped keys,
Meilisearch's tenant tokens, Elastic Cloud's per-deployment `http.cors.*` and Elastic's search
applications). A web page calls a cluster directly, with no backend of its own in front:

- *Allowed origins.* A cluster's `cors` (`PATCH {"cors": {"allow_origin": [...], "allow_methods"?,
  "allow_headers"?, "max_age"?}}`, the dashboard's Settings → Browser search; `null` or no origins
  turns it off, the default) is Elasticsearch's `http.cors.*` with its semantics
  (`search_server::cors`): each origin `scheme://host[:port]` (kept as browsers send it: lower
  case, no default port), `/regex/` (matching the whole origin) or `*`, at most 32; methods,
  headers and max age default to Elasticsearch's (`OPTIONS,HEAD,GET,POST,PUT,DELETE`;
  `X-Requested-With,Content-Type,Content-Length,Authorization,Accept,User-Agent,X-Elastic-Client-Meta`;
  20 days). `allow-credentials` is always false: pages send keys in `Authorization`, never
  cookies. The cluster shows them in `_nodes/settings` and `_cluster/settings?include_defaults` as
  Elasticsearch shows `http.cors.*` node settings, changed live. Branches start with their
  parent's.
- *How requests are answered* (diffed against Elasticsearch 9.5.5 with `http.cors.enabled: true`):
  a preflight (`OPTIONS` with `Origin` and `Access-Control-Request-Method`) is answered before
  authentication, since browsers send none, and without waking a sleeping cluster: 200 with
  `Access-Control-Allow-Origin`, `Vary: origin`, one `Access-Control-Allow-Methods` line per method
  and one `Access-Control-Allow-Headers` line per header, and `Access-Control-Max-Age`; another
  origin gets an empty 403. Any other request is authenticated first; then an origin the cluster
  doesn't allow gets an empty 403 (wrong credentials get their 401, without CORS headers), and
  an allowed one gets `Access-Control-Allow-Origin`, `Vary: origin` and
  `Access-Control-Expose-Headers: X-elastic-product` on every answer, errors included, so a page
  can read a 401 or a 429. A request from the cluster's own host (`isSameOrigin`) passes. One
  difference: `*` is answered with `Vary: origin` too (Elasticsearch leaves it out), so a cache in
  front never hands one origin's answer to another. A cluster without CORS answers a preflight
  as any unauthenticated request (401).
- *A preflight names its cluster by host*: it has no credentials, so the cluster is the `Host`
  label under `--search-domain` (`<name>.<domain>`). A node without a domain serves every cluster
  at one address, and browsers can't call its clusters; the dashboard says so.
- *Allowed origins bind browsers, not keys.* Only a browser enforces CORS: curl, a server or a
  script sends a browser key from anywhere, within its rate limits. A key a page ships is public;
  what it may read, its filter and its limits are what protect the cluster.
- *The IP allowlist comes first*, preflights included: a cluster with an allowlist refuses
  browsers outside it with the traffic-filter 403 before anything else, so a public site needs
  its visitors' networks allowed (usually: no allowlist).
- *Browser keys* (`/v1/search/clusters/{id}/browser-keys`, Elasticsearch-flavor clusters): API
  keys of the cluster made through its own `_security/api_key`, so Elasticsearch's clients need
  nothing new. One role descriptor with `read` on named indices, or on one search application
  with `restriction.workflows: ["search_application_query"]` (the key runs only that
  application's template, its `params` checked against the template's `dictionary`); no cluster
  privilege, so no write, no `manage` and no `_security`. An optional `filter` is the role's
  document-level `query` (Algolia's secured-key filters), and `expires_in_s` its `expiration`.
  The encoded key (`base64(<key id>@<cluster>:<key>)`, `Authorization: ApiKey …`) is in the
  create answer only; the list shows what each reaches, its filter, expiry and limit, never a
  secret; revoking refuses any key that isn't a browser key (404); on a deleted cluster a
  browser key of it (its stored security says so) is kept for the restore, which revokes it
  before it answers (202). Names starting with `.`, a bare `*` and `alias:index` (another
  cluster's index: browser keys can't search across clusters) are refused; a
  pattern reads every index whose name it matches, hidden ones (`index.hidden`) included, as an
  Elasticsearch role's pattern does. At most 20 browser keys per cluster (409 past it).
- *A browser key works only on its own cluster.* Its `metadata.roll_browser.cluster` is the
  cluster's id, and the node refuses it (401, as an unknown key) on any other: a branch copies its
  parent's security, keys included, and a point-in-time branch from before a revoke would bring a
  revoked key back. A restore keeps the cluster's id, so its keys keep working. A branch lists none
  of its parent's browser keys.
- *Browser search on a preview* (roll previews; Vercel's and Netlify's preview deployments of a
  site on Algolia): a branch can get browser keys of its own, made after its parent's:
  `POST /v1/search/clusters/{branch}/browser-keys/from-parent` makes one for each of the parent's
  browser keys that still works, with the same indices or application, filter, limits, rate and
  expiry (what's left of it), and for a derivable one a signing secret of the branch's own,
  never the parent's (a 409 on a cluster that isn't a branch). The keys and secrets are in that
  answer only, and asking again revokes the ones it made before, so a retried branch keeps one
  set; a copy that fails midway revokes what it made. `…/from-parent` asks `admin` (it revokes)
  and `reveal` (it answers keys). `…/from-parent/prune` (`admin`) revokes the copies whose
  parent key was revoked, expired or rotated since (a copy records its parent key's secret
  generation; lists show `secret_generation`), the ids it revoked. roll previews asks for them
  when it branches a search cluster, hands them to the preview's services as
  `ROLL_SEARCH_BROWSER_KEYS` (JSON: `name`, `id`, `api_key` and `signing_secret` for each; the
  one to read) and, only while the parent has exactly one, `ROLL_SEARCH_BROWSER_KEY`,
  `ROLL_SEARCH_BROWSER_KEY_ID` and `ROLL_SEARCH_SIGNING_SECRET` (environment values, as the
  branch's data key is: never argv, never a log, masked as it is). After each deploy it sets
  the branch's allowed origins to its parent's plus the preview's pages (its services' and
  pinned heads' URLs, normalised as allowed origins are; a pinned head with its own copy, that
  copy's), off when the parent's are, and prunes stale copies (at most once a minute: listing
  keys wakes both clusters); and it revokes the branch's copies (every one, recorded or not)
  before the branch is deleted, as it revokes its data key (a deleted cluster is restorable with
  its keys). `crates/search-control/tests/control.rs`
  `browsers_search_with_browser_keys` and rolld's
  `a_search_branch_gets_browser_keys_of_its_own_for_the_previews_pages` cover it.
- *Keys derived without a call to roll* (Algolia's `generateSecuredApiKey`, Typesense's
  `generateScopedSearchKey`, Meilisearch's tenant tokens; `search_es::xpack::security::derived`).
  A SaaS serving many end customers makes one derivable browser key (`derivable: true` on the
  create) and its backend signs a short-lived, narrower key per end customer locally, with no
  control-plane call and no per-cluster key count:
  - *The parent* answers its create with a signing secret (`rdks_…`) besides its key, shown once.
    API keys are stored hashed, so the node can't sign with the key itself: the secret is kept in
    the key's `metadata.roll_browser.derive`, sealed under the deployment's key
    (`search_es::seal`) with the cluster's id and the key's id as associated data: it opens only
    for that key of that cluster (a branch's copy is refused as its browser keys are, and one
    rebound to the branch's id or moved to another key doesn't open). The API key APIs print,
    query and audit it as `::es_redacted::`; an update that sends that back, or leaves `derive`
    out, keeps it (`"derive": null` removes it). roll's list says `derivable` and
    `secret_rotated_at`, never the secret; nothing logs it. `POST …/browser-keys/{key}/rotate` (`admin`, and `reveal` for the answer)
    makes a new one (in its answer only): every key derived under the old one is refused from the
    next request. Each secret has a `generation`, and the cluster stores a new secret only as the
    stored one's next, inside the state update: of two rotations racing, one gets a 409 and its
    secret is never handed out; a key made with a `derive` of its own starts at generation 1, and
    one that can't advance is refused, never wrapped. Revoking the parent refuses all of them at
    once.
  - *A derived key* is `rdk1.<payload>.<mac>`: base64url (no padding) of one JSON object, and of
    HMAC-SHA256 over `rdk1.<payload>` keyed with the secret as written. One version, one
    algorithm; nothing in the token picks either. The payload: `key` (the parent's id) and
    `cluster` (its name, for routing, and the cluster checking it must be that one), `exp` (unix
    seconds, required, at most 24 h ahead), and optionally `indices` (each one of the parent's
    names, or a `*` pattern within one of its patterns, matched with the glob table: `logs-*`
    covers `logs-2026*`) or `application` (the parent's own), a `filter` (one query on the
    document itself: `term`, `terms` of values, `range`, `exists`, `ids`, `prefix`, `wildcard`,
    the `match` family, `simple_query_string` and the geo filters, combined in `bool`,
    `constant_score` or `nested`; it's built as the owner's filter is, outside the browser
    policy, so nothing that reads another document or index (terms lookups, indexed shapes,
    `more_like_this`, joins, `percolate`), runs Painless, renders a template or wraps an encoded
    query; then Elasticsearch's role-query check and the cluster's own parse; nothing that
    expands terms (`prefix`, `wildcard`, the prefix match queries, `simple_query_string`,
    `fuzziness`, `max_expansions`) unless the parent's `limits.allow_expensive_queries`, since
    its expansions aren't capped as a browser key's own queries' are; nor, without it, a
    `range` on a field an index the key reaches maps as text or a keyword, a `flattened` field's
    keyed subfields included (its terms are walked, as Elasticsearch's
    `search.allow_expensive_queries: false` refuses), a `range` on numbers and dates staying
    allowed; and never a query on a runtime field, which runs its script for every document.
    The indices a key reaches are those its names match, by name or alias, and the backing
    indices of the data streams (and data stream aliases) they name, their mappings read on each
    request), a `user` (an end
    customer, Algolia's `userToken`),
    `origins` and `rate_limit: {"per_minute": n}` (the user's). Unknown fields, duplicate keys and
    trailing bytes are refused. It goes wherever a browser key goes (`Authorization: ApiKey
    rdk1.…`), so InstantSearch, Searchkit and Search UI need only the string.
  - *Checked on the cluster's owner, every request*, where browser keys are: at most 4 KiB, its
    payload parsed only from the bytes present; named for this cluster; the parent live (not
    revoked or expired), a derivable browser key of this cluster by its catalog id (a branch's
    copy, or a node without a catalog, has none); the mac compared in constant time with the
    parent's current secret. Until the mac verifies, every refusal is the same 401 (`API key:
    derived key refused`), so a key without the secret learns nothing about which clusters a
    node holds or which keys they have. After it: `exp` within 30 s of skew, at most 24 h ahead
    and never past the parent's expiry, and everything must narrow the parent (indices within
    the parent's, the parent's application only, the filter as above at most 24 levels deep, a
    `rate_limit` at most a user's share, origins the cluster's CORS allows), each refusal a 401
    naming the field, never a value from the key. The key is verified once per request, nothing
    cached: the owner node verifies it and hands the request to the cluster with what it verified
    (the parent's id, the narrowing, the key's expiry and the generation of the secret that
    signed it) on the request in process (`search_es::rest::Verified`, as it says who
    authenticated with the cluster's own credentials): no header carries either, so nothing a
    client sends can claim them. The cluster checks only that the parent is still live, its
    secret still that generation and the key unexpired, on the request and every internal call
    it makes, so a revoke, rotation or expiry holds even inside a running request.
  - *What it may do* is its parent's, narrowed: the principal is the parent's API key with one
    more set of role descriptors every permission must also pass (the derived indices with
    `read`, the derived filter as their document-level `query`), so the indices intersect and
    the two filters AND, in every place document and field level security reach. It's a browser
    key under its parent's policy, limits and concurrency, and doesn't even get
    `_security/_authenticate`, nor scrolls, points in time or async searches (were one
    reachable, its owner would be the derived key itself, by the hash of its payload, never its
    parent or a sibling). Its reads are restricted ones (`dls::ReadSecurity`), so it never reads a
    request-cache entry built for a wider view. With `origins`, a request whose `Origin` isn't
    one of them is refused (curl and servers send none: origins bind browsers, as CORS does).
  - *Rate limits*: a derived key pays everything its parent would (the cluster's ceiling, the
    parent's own limit, its per-address limits), so the parent's limit is the ceiling of all its
    derived keys together. A `user` gets its own bucket on top: a quarter of the parent's limit,
    or the lower `rate_limit.per_minute` the key asks for, so one end customer can't use the
    parent up. These limits, and `origins`, are the cluster owner node's: `search-dev` (one
    cluster, no catalog) enforces neither for browser keys (their policy still holds there), and
    refuses derived keys outright (no catalog id to bind their secret to).
  - *Signing*: `apps/dashboard/src/lib/search-derive.ts` (Web Crypto, also for Node, Deno, Bun and
    Workers), the site-search guide's Node, Python and Go snippets, and `roll search browser-keys
    derive` (for testing; the secret from `ROLL_SEARCH_SIGNING_SECRET`). One test vector
    (`crates/search-es/tests/fixtures/derived-key-vector.json`) is checked by the verifier, the
    CLI and the TypeScript helper. `crates/search-control/tests/control.rs`
    `browsers_search_with_browser_keys` covers the rest.
- *Usage and refusals per key* (Algolia's per-key usage and logs; `search_server::browser::Usage`):
  the cluster's owner counts every request a browser key makes and why one was refused: 429s by
  the bucket that held it back (`key_rate`, `address_rate`, `user_rate`, `concurrency`,
  `cluster_ceiling`) and other refusals (`origin`: a page the cluster's CORS or a derived key's
  `origins` refuses; `policy`: an API, query or parameter the key's policy refuses, or more than
  one of its `max_…`; `body_too_large`; `invalid_key`: an expired, revoked or wrongly signed key,
  counted under the browser key it names). A derived key counts under its parent, with its
  `user` in a top list. Counting is atomics in memory (a lock only for a derived key's user or a
  refused request's origin), no write per request; the metering pass hands the minutes on with
  the cluster's metrics, and the catalog keeps them in the same rings (`search_browser_usage`:
  a minute ring of 24 hours and an hour ring of 14 days per key, at most 64 keys per cluster;
  a revoked key's rows go with it). A takeover starts from what was flushed. Nothing of a
  request is kept but counts: no body, query or address; origins only as the top 10 refused
  ones, normalized `scheme://host[:port]` of at most 255 bytes, and users only as a derived
  key's top 10 (each at most 128 bytes, as derived keys allow), from at most 64 counted per key
  and minute. `GET …/browser-keys/{key}/usage?window=1h|24h|14d` answers the points and
  totals, the list a `usage_24h` summary per key, the dashboard's Browser search section a
  sparkline per key, `roll search browser-keys usage <cluster> <key>` a table, and MCP
  `search_browser_key_usage`. `crates/search-control/tests/control.rs`
  `browsers_search_with_browser_keys` covers it.
- *A branch takes its parent's security as it is when its copy ends*, whatever key: users and their
  passwords, API keys, tokens, service tokens, roles, mappings and profiles (OpenSearch Security's
  configuration on an OpenSearch-flavor cluster) are copied from the parent's latest state into
  the branch's before it is in the catalog, so every revocation, invalidation, deletion and
  password change made after `at`, or while the branch is copied, holds there; only the data goes
  back in time. Changes made to the parent after that stay the parent's: a login taken away there
  later has to be taken away on its branches too. A point-in-time branch has the data as of `at` and
  today's security: a document deleted after `at` is back, and a role loosened since because that
  document was gone now reaches it. Review its roles before sharing it.
- *What a browser key may ask for* (`search_es::xpack::security::browser`; Algolia's search-only
  keys): it's a public credential, so it gets what search-as-you-type needs and nothing else.
  The policy (the key's `limits` over safe defaults) rides with the request's reads
  (`dls::ReadSecurity`) and is enforced where the engine has the request parsed, never on the
  raw request:
  - *APIs*, by the routed API's name: searches (`_search`, `_msearch`, `_count`), document reads,
    `_terms_enum`, a search application's `_search`, and the root and `_security/_authenticate`
    that clients call first. Any other API is a 400 naming why: no scrolls, points in time or
    stored async searches (they hold state on the cluster), no term vectors or `_explain`, no
    SQL, ES|QL or EQL, no search templates. The internal calls an allowed API makes for the key
    (`_terms_enum` reads `_field_caps`) pass as that API; a client can't mark its own.
  - *Queries*: every query the request builds (the query, `post_filter`, aggregations' filters,
    highlight and rescore queries, inner hits, collapse, a search application's rendered
    template), unless `limits.allow_expensive_queries`, gets the refusals of Elasticsearch's
    `search.allow_expensive_queries: false`: no `regexp`, `wildcard`, `prefix` (without
    `index_prefixes`) or `fuzzy` queries, joining queries (`nested`, `has_child`, `has_parent`),
    `percolate`, ranges on `text` or `keyword`, script queries, or queries on runtime fields.
    roll adds its own: no `query_string` (so no `?q=`: its syntax reaches regexps, wildcards and
    fuzziness), intervals' `prefix`, `wildcard`, `regexp` or `fuzzy` rules, or `span_multi`
    over them. Elasticsearch's setting leaves alone what search-as-you-type needs, and so does a
    browser key: a `match` with `fuzziness` and `match_phrase_prefix`, `match_bool_prefix` and
    `multi_match` (`bool_prefix` included), whose expansions stop at `max_expansions` (50);
    `simple_query_string` (its `*` and `~` operators included); `search_as_you_type` fields and
    the completion suggester. A search application's template a browser key runs is held to the
    same list: write it with those (Elastic's default template uses `query_string`, so a browser
    key can't run it). The owner's own filters (the key's `filter`, an alias's filter) aren't
    held to the list: they're the owner's, as an Algolia secured key's filters are.
  - *Painless*: none compiles for the key unless `limits.allow_scripts`: script queries and
    scores, `script_fields`, `runtime_mappings` and the mapping's runtime fields, scripted sorts,
    aggregations and pipelines, highlighters over runtime fields.
  - *The search source*, URL and body merged, every `_msearch` item included, and again for
    every search the request runs (collapse's `inner_hits` expansions, retrievers' children): no
    `explain` (at any level: `top_hits` and inner hits too) or `profile`, no `pit` or scroll;
    `from + size` at most `limits.max_result_window` (1,000).
  - *One fetch budget per request*: every document the request fetches (hits, `top_hits` in
    every bucket, inner hits; an `_msearch`'s items share it) counts against
    `limits.max_result_window`, past it 400; so does each search collapse's `inner_hits` expand
    (one per definition per page hit, `size: 0` ones too), at most 100 a request; aggregations
    stop at `limits.max_buckets` (1,000). `significant_text` re-analyzes the `_source` of every
    document it collects (every match, as in Elasticsearch, which suggests a `sampler` above
    it), and no limit above bounds that: a browser key's `significant_text` over a broad query
    costs that much text analysis per request, so the page's queries should put it under a
    `sampler`.
  - *Inference* (queries on `semantic_text` fields, `semantic`, `sparse_vector` and `knn` that
    embed a text, `text_similarity_reranker`): a browser key embeds only with the endpoints its
    target indices' `semantic_text` fields search with, plus those `limits.inference_endpoints`
    names; an explicit `inference_id` or `model_id` naming any other is a 400. At most
    `limits.max_inference` (4) distinct texts a request (every query and `_msearch` item
    together, a reranker counting one), each at most 1,000 characters (a reranker's
    `inference_text` too), each charged one item to the rate limits (below) before its call. A
    refused charge gives nothing back: what the request already ran (its admission, other
    `_msearch` items) stays paid. A reranker needs its endpoint in `inference_endpoints` and a `rank_window_size` of
    at most `limits.max_rerank_window` (100), and is charged one item per 10 documents of its
    window. For every caller, an endpoint whose task type can't serve the query (a
    `text_embedding` one named by `sparse_vector`) is refused before the call.
  - *`_terms_enum`*: `size` at most `limits.max_result_window` and `timeout` at most 5s
    (Elasticsearch caps no one); the `timeout` holds during the walk for everyone, as in
    Elasticsearch (the aggregation path for `constant_keyword` and `wildcard` too), past it the
    terms found so far with `complete: false`. An index whose documents the key's `filter` restricts
    takes no part (as for any reader with document level security).
  - *Items*: an `_msearch`'s searches and an `_mget`'s documents, as the engine parsed them
    (whatever the URL, `?source=` or body format), are charged to the key's rate limits before
    they run (below); more than `limits.max_items` (100) is a 429. An `_msearch` is counted from
    its lines first (a header and a body line per search): past the limit it's refused before
    any line is parsed, and its admission token goes back. Once a body was parsed, a refused
    request keeps its admission token as payment.
  - *Highlighting*: each highlighted field of each hit costs what the highlighter does, against
    `limits.max_highlight_work` (10,000,000) per request: 64 per clause of the query it is
    matched with (with `require_field_match`, only the field's own clauses, cut down once per
    page), charged before the match, then its bytes × (1 + 8 × its prefix and fuzzy terms),
    charged before the analysis. Past it, or past the clause cap in a highlight query, the
    request's hits answer without highlights, and the answer has `highlight_skipped` saying why
    (highlights already made are taken out, so a page is all or nothing). A 20 KB article searched with five
    words costs about 200,000 a hit. A fuzzy query highlighted on a pattern of fields (`"*"`) is
    skipped the same way: it costs the square of the field count (40 string fields: 14–32 s a search
    on Elasticsearch 9.5.5, which runs out of heap at 150). A browser key's query and highlight
    query hold at most 1,024 clauses (`too_many_nested_clauses`), Elasticsearch's
    `max_clause_count` at its smallest.
  - *Body*: at most `limits.max_body_bytes` (1 MiB), under the cluster's own `max_body_bytes`:
    one token never buys a parse of the cluster's whole body limit.

  The owner widens them in `limits` when making the key (`max_concurrent` 1-64,
  `max_result_window` up to 10,000, `max_buckets` up to 65,536, `max_items` up to 1,000,
  `max_inference` up to 64, `max_rerank_window` up to 1,000, `max_highlight_work` up to
  100,000,000, `max_body_bytes` up to 100 MiB,
  `inference_endpoints` up to 16 ids, the two `allow_` switches); the list shows them.
- *Term statistics aren't filtered* (as in Elasticsearch): a filter (document level security)
  hides documents from searches and gets, and exact counts, but `_score` (idf, average field
  lengths), term vectors' `term_statistics` and `_explain` come from every document of the
  shard, so a user or API key with a filter can learn about hidden documents through them. A
  browser key can't ask for term vectors or `_explain`; its scores still reflect every
  document.
- *Rate limits* (Algolia's `maxQueriesPerIPPerHour`): per key `rate_limit: {per_minute?,
  per_ip_per_minute?}` (defaults 600 and 60 a minute, at most 100,000), kept in the key's
  `metadata.roll_browser`, so they travel with the cluster; a key's limit is shared by all its
  visitors, and the per-address one keeps a single visitor from using it up. Per cluster,
  `browser_per_minute` (`PATCH`; `null`: 6,000) is a ceiling every browser key draws from. The
  cluster's owner node charges each request a browser key authenticates one token per item it
  holds (an `_msearch` of 50 searches, an `_mget` of 50 documents: 50; inference above adds its
  items) to every bucket, all or none: the cluster's, the key's, and the key's per client address at three widths (the address,
  an IPv6 /64 counting as one; its /56 at 4 times and its /48 at 16 times the per-address limit;
  IPv4 /32, /24 and /16), the wider two never past a quarter of the key's or the cluster's limit,
  so one network can't take more than a quarter of either. An empty bucket answers 429 `es_rejected_execution_exception` (as Elasticsearch
  rejects work it can't take) with `Retry-After` in seconds (exposed to the page through `Access-Control-Expose-Headers`); a refused request takes nothing from
  the other buckets. The buckets are in memory on the owner and bounded (50,000 addresses per
  cluster; past it the fullest are forgotten first, so a drained address keeps its debt): a takeover, a drain or an unload starts them full again.
  roll's own requests (the console) aren't counted.
- *Running at once*: browser requests are capped per key (`limits.max_concurrent`, 4) and per
  cluster (a quarter of the cluster's `max_in_flight`, at least 4 but never more than half, so
  the owner's own clients always find a permit; a cluster of one permit runs no browser
  request). Past either: 429 with `Retry-After: 1`, and the request's token goes back.
- *The safe surface* is `_application/search_application/{name}/_search` with a key limited to
  that application: a page sends only the template's `params`. Search UI's
  `@elastic/search-ui-elasticsearch-connector` and InstantSearch through Searchkit send whole
  queries to `{index}/_search` and `_msearch`, so they take a key that reads indices (an
  application's name is an alias of its indices, so a key reading that alias works for them),
  ideally with a `filter`. The dashboard's quickstart has all three filled in with the cluster's
  endpoint.
- *Billing*: a public key means public traffic. Browser requests are metered like any other, and
  a sleeping cluster wakes for them; each key's rate limit is what bounds them.

`crates/search-server/tests/http.rs` `cors_preflights_are_answered_before_authentication`,
`crates/search-control/tests/control.rs` `browsers_search_with_browser_keys` and
`tests/cluster.rs` `every_node_answers_a_preflight_the_same_way` cover it; an end-to-end run with
Searchkit and InstantSearch in Chromium is in the review pack (`94-browser-*`).

**Cross-cluster search** (Elastic Cloud's remote clusters between deployments, Elasticsearch 9's
API key based remote cluster security; `search-control` `remotes.rs`, `search-es`
`remote/links.rs`). A cluster may name another roll search cluster as a remote, and search it as
`<alias>:<index>`, when both have the same owner: one person's, or both the operator's (admins
act for the owner, they can't link two owners' clusters). Never across owners: names are global,
so a remote naming another person's cluster is refused exactly as one naming a cluster that
doesn't exist (404 from the route, the same 400 from `PUT _cluster/settings`). Both must be of
one flavor (Elasticsearch and OpenSearch clusters don't link to each other, as outside roll).

- **Linking**: `PUT /v1/search/clusters/{id}/remotes/{alias}` `{cluster, skip_unavailable?,
  access?}` makes a `cross_cluster` API key on the remote with `access` (Elasticsearch's shape,
  `{"search": [{"names": ["logs-*"], "query"?, "field_security"?}]}`; default every index), keeps
  it as `cluster.remote.<alias>.credentials` and sets `cluster.remote.<alias>.mode: proxy` and
  `proxy_address: <remote name>`. Or `{cluster, api_key}` with a key the person made on the remote
  (`POST _security/cross_cluster/api_key`, its `encoded` value), checked there first. The route is
  the way in because roll clusters have no keystore a tenant writes, and it needs no endpoint
  syntax; Elasticsearch's own `PUT _cluster/settings` with `mode: proxy` and `proxy_address` (or
  `seeds`) naming a cluster (its name, or its endpoint `<name>.<domain>[:port]`) works too, held
  to the same owner rule, but connects only once the remote has credentials.
- **Credentials** are a secure setting: sealed under `ROLL_SECRET_KEY` and bound to their row
  (cluster, alias, remote) in the catalog (`search_remotes`). A single node without the key seals
  them under its own key (`<home>/search/key`, as clusters' passwords), and sealed again with
  `ROLL_SECRET_KEY` as it starts once it has it; never in the clear. Never returned (`_remote/info`
  shows `cluster_credentials: "::es_redacted::"`). The remote authorizes each request with the
  key's access intersected with the local user's `remote_indices` privileges for the alias (the
  cluster's own password is a superuser: everything the key allows), as Elasticsearch does.
  Revoking the key on the remote (`DELETE _security/api_key`) cuts the link; `DELETE …/remotes/
  {alias}` removes the settings and credentials and revokes a key roll made, and so does deleting
  the cluster for good (at once with no retention, else when its restore window ends). A cluster
  holds credentials for at most 20 remotes (409 past that). Clusters' own passwords are never
  stored in the clear: without `ROLL_SECRET_KEY` a single node seals them under a key of its own
  (`<home>/search/key`), and a fleet needs the key (architecture.md, "Multi-tenancy and
  authentication").
- **Execution**: the remote's part runs on the remote cluster's owner node through roll's own
  in-process call or signed fleet forward (`Control::on_owner`, `cluster::to_owner`), never over
  the public endpoint, so neither cluster's IP allowlist applies to it: a client the local
  cluster's allowlist admits reaches the remote's data within the key's access even when the
  remote's own allowlist wouldn't admit that client directly. Link only clusters whose data may
  be read from wherever the local one may be. The link's header
  (`x-roll-remote-access`) is honored only on those calls; a client sending it, or presenting a
  cross-cluster key, gets 401. A sleeping remote wakes for it, for at most
  `cluster.remote.initial_connect_timeout` (30 s); one that can't be reached, or answers an error
  (a revoked key, an index outside the key's access), is skipped with its failure in `_clusters`
  when `skip_unavailable` (the default) and fails the search otherwise.
- **What reaches remotes**: `_search` and `_msearch` (merged as `ccs_minimize_roundtrips` does:
  hits by score or sort values, totals, shards and failures, a `_clusters` section; remotes'
  answers are held on the request circuit breaker while they merge), `_search/template` (the
  search it renders to, rendered here) and `_count` (a search for no hits and an exact total
  on each remote: its count and shards added up), `_terms_enum` (each remote enumerates its
  own part under the link's ceiling and its own document and field level security; the lists
  merge in term order), `_mvt` (its own search crosses as any search), `_field_caps` (each remote
  index's capabilities merged as local ones are), `_resolve/index`, `_resolve/cluster` and
  `_remote/info`. An expression is authorized on the remotes only when every remote its alias
  pattern matches is a link; `*:index` over a link and a loopback remote is authorized locally,
  whole. A loopback's part is authorized (and its wildcards narrowed) as this cluster's own
  index names, never as the literal `alias:index`, where the search plans it and on the state it
  plans with: a remote that becomes a loopback after the request's own check is checked too.
- **Aggregations**: every aggregation, pipelines included, answers what one cluster holding all
  the data would. Each cluster reduces its part partially and the local cluster does the final
  reduce from their internal state (`search-aggs` `wire`): HyperLogLog sketches, t-digests and
  HDR histograms, sums with their counts, top hits with their sort keys (fetched on their own
  cluster), held to `search.max_buckets` by the final reduce as one cluster's are. The state is
  held on the request breaker before it's decoded, its nesting is bounded
  (`search_aggs::wire::MAX_NESTING`: a document's 1000 JSON levels under 100 aggregation
  levels), and it's encoded and decoded on a thread with a stack of its own. Only a
  link's own request may ask for that state (`x-roll-partial-aggs`, honored
  for a cross-cluster key's request only); a client asking gets the public answer. A
  `geo_centroid`'s sums add up in another order, so its last digit may differ from one
  cluster's, as Elasticsearch's does.
- **Scroll and point in time** (`search-es` `remote/contexts.rs`): one opaque id holds each
  cluster's own scroll or point in time, kept on the local cluster with the caller that opened
  it. It answers only there and only to that caller (anyone else gets
  `search_context_missing_exception`, 404), and the parts' ids never leave roll. Each part keeps
  its own keep-alive, sent along with every page. A scroll page is the `size` best hits left
  over all clusters (the coordinator keeps what a part sent ahead and asks it for more only when
  it runs short), so pages go through the documents exactly as one cluster's scroll does.
  `_search/scroll`, `DELETE _search/scroll`, `DELETE _pit` and point-in-time searches fan out
  to the parts. The hits a part sent ahead are held on the request breaker for as long as the
  scroll lives. A part with nothing to fetch is kept alive as long as the scroll through the
  link's keep-alive call, which fetches nothing; a point in time is extended only by a search
  that sends `keep_alive`. Pages of one scroll run one at a time, and a clear or close waits for
  the page in flight. Every search on a point in time is authorized for its caller against the
  point in time's local indices (a role that loses one loses it there too), and one naming
  indices in its path is refused (400) before anything reads them. A scroll or point in time of
  one cluster is its opener's alone too. `search_after` with a point in time pages exactly: each hit's `_shard_doc`
  tiebreaker carries its cluster above its shard, and every cluster continues from the last
  hit's place in that order.
- **OpenSearch-flavor clusters** link as OpenSearch's clusters do (architecture.md,
  "Cross-cluster search"). `cluster.remote.*` and `_remote/info` answer as OpenSearch 3.9 does
  (`skip_unavailable` defaults to `false`, a seed or proxy address must be `host:port`, no
  `cluster_credentials`), with the same owner check. The route makes an internal user
  `roll-remote-<random>` on the remote whose one role is the link's ceiling (`access`:
  `{"search": [{"names": [...]}]}` only, `read` and shard lookups on those names), its password
  sealed as a key is; no `api_key` (OpenSearch has no cross-cluster keys). That user signs in only
  on roll's own link calls, never with Basic auth, and only on the cluster it was made on. The
  remote takes the user the local cluster sends (name, backend roles, its own security roles,
  attributes) and authorizes it with its own role mappings and roles, within the ceiling, so a
  user mapped only locally is refused there (one 403 for the request, or the cluster skipped
  with `skip_unavailable: true`). Anyone who can manage the local cluster's security can assert
  any user, as between OpenSearch clusters: the ceiling is what the link reaches. Whatever the
  ceiling's patterns, a link never reaches the remote's dot-prefixed, hidden or system indices,
  hidden or system data streams, or aliases over them; the ceiling takes names and `*` patterns
  only (no `${…}` templates, no `/regex/`); a link runs no inference on the remote (`semantic`,
  `sparse_vector`, a reranker: 400); a link's request names no further remote, loopbacks
  included (the remote's 403). `_search`, `_count`, `_msearch`, `_field_caps`, `_resolve/index`
  and scrolls cross the link (roll has no `_plugins/_asynchronous_search`); `_clusters` has
  OpenSearch's `total`, `successful` and `skipped`; a point in time on a remote index is
  OpenSearch's 400 (`invalid id: [null]`); SQL and PPL stay local, as in OpenSearch. Loopback
  remotes are searched as OpenSearch searches them, their indices authorized as this cluster's
  own: a user needs the index permission a local search would. Only OpenSearch users reach a
  remote: the owner's per-index scope or a key gets the plugin's 403.
- **ES|QL** (`search-es` `xpack/esql/ccs.rs`): `FROM <alias>:<index>` (`*:logs-*`,
  `local,remote:idx`) answers as one cluster holding all the data would, as Elasticsearch 9.5.5
  answers it. Each cluster runs its **part**: the source, the commands that work row by row
  (`WHERE`, `EVAL`, `KEEP`, `DISSECT`, `MV_EXPAND`, `ENRICH` in `_remote` and `_any` mode,
  `LOOKUP JOIN`...) and its first breaker's own part: `STATS` reduced partially (each group's
  accumulator states: sums with their compensation, HyperLogLog++ sketches, collected values,
  merged here as one cluster's rows would have been, over just the columns it reads),
  `SORT ... | LIMIT n` (with `EVAL`, `KEEP`, `DROP`, `RENAME` and `ENRICH` between, the parts
  carrying their sort keys' values) or `LIMIT n` applied there and again on the coordinating
  cluster, and an `ENRICH _remote` after the limit (with the commands before it) still in the
  parts; a command reading each cluster's own policy or lookup index never runs on the
  coordinating cluster: it's in the parts or refused with Elasticsearch's error; a `LIMIT` (the implicit one too) also runs in the
  parts below the commands it commutes with (`ENRICH` in any mode, `EVAL`...), and a part with
  nothing to bound it stops at what the coordinating cluster's request breaker can hold (a
  `circuit_breaking_exception`). What follows runs on the coordinating
  cluster over every part's result, and so does a breaker with no part of its own (a `SORT`
  without a `LIMIT` the parts can run, `INLINE STATS`, `ENRICH _coordinator`), over the parts'
  rows. Every cluster's part reads the
  same columns: the source resolved once across clusters, a field one cluster doesn't map
  reading null there. `METADATA _index` names remote indices `alias:index`, `ENRICH _remote`
  uses each cluster's own policy, `_coordinator` the local one, `_any` each cluster's own before
  the first breaker and the local one after it; `ENRICH _remote` after `STATS`, `FORK` or
  `ENRICH _coordinator`, and `LOOKUP JOIN` after `STATS`, `FORK` or `LIMIT`, are refused with
  Elasticsearch's errors (naming the command the parts stopped at), and so are a policy missing
  on a cluster that needs it (`cannot find enrich policy [p] on clusters [_local, far]`) and a
  policy whose enrich fields differ between clusters; a lookup index's field the clusters map
  with different types is a union type. The mode (`_REMOTE:p` too) is read in any case. A remote's `ENRICH` needs `monitor_enrich` there
  (`remote_cluster` on the caller's role, carried over the link as the remote's cluster
  privileges; 403 without), after which the remote reads its own policy's index, as
  Elasticsearch's does. An exclusion of a remote's (`-far:x`, `far:-x`) is that remote's own;
  a remote's ES|QL view is refused (`remote_view_not_supported_exception`). The parts' commands
  are compiled on the coordinating cluster first, so the query's own errors (`Unknown column`)
  are the query's; only a remote that can't be reached or authenticate, or whose indices are
  missing (or outside the link's access), is skipped. A remote decides what its part may run from
  the query it parsed, never from what the request says about it: the shapes the coordinating
  cluster cuts, Elasticsearch's placement rules, and every `ENRICH` it runs checked for
  `monitor_enrich` and its policy; the coordinating cluster parses each part's text as its
  cluster will before sending it, and a `METADATA` name outside the metadata fields (a quoted
  one always is) is Elasticsearch's verification error. A caller with no `remote_indices` for a
  remote is refused (403) on a query over remotes alone, and skips the remote otherwise. `include_ccs_metadata` (or
  `include_execution_metadata`) adds `_clusters`; a skipped cluster makes `is_partial` true; a
  missing remote is `no_such_remote_cluster_exception` (404), and a remote's missing index or any
  failure of its part skips it (`skip_unavailable`) or fails the query. `_query/async` answers
  the same. A remote's part is the query's own text with its `FROM` naming that cluster's indices
  and the commands it doesn't run blanked, so the positions in its errors are the query's; it
  runs as a `_query` on the remote's owner through the link (`x-roll-esql-part` marks it, honored
  only for a link's own request; the part itself, its columns included, travels in the body),
  authorized there exactly as a `_search` part is: the key's access,
  its document and field level security included, intersected with the caller's
  `remote_indices`. Its answer (typed rows, or `STATS` states) is held on the request breaker
  before it's parsed (its bytes and, per value it may hold, what that costs decoded) and decoded
  with one level of multi-values, every row exactly as wide as its columns and every value of its
  column's type, `STATS` states of the kinds and over the columns the coordinating cluster's own
  compilation makes, sketches checked (`Hll::from_parts`), never sized from a count it sent. A
  `STATS` part that can't answer its states fails rather than answering nothing. Remote parts
  still running when the query ends (an error, a client gone) are aborted. Queries the
  coordinating cluster doesn't cut into parts (`FORK`, subqueries, views, `TS`, `PROMQL`,
  `SET unmapped_fields`) read the remotes' rows through cross-cluster search there, without
  `_clusters`; in them `LOOKUP JOIN`, `ENRICH _remote`, and `ENRICH` in `_any` mode before any
  `LIMIT`, `STATS`, `FORK` or `ENRICH _coordinator` are refused (Elasticsearch's placement
  error where it has one, each `FORK` branch checked after the commands before it), never run
  with the coordinating cluster's own policy or lookup index.
- **Left**: suggesters over several clusters.

`crates/search-control/tests/control.rs` `cross_cluster_search_between_linked_clusters` and
`results_across_clusters_equal_one_clusters`, and `tests/cluster.rs`
`a_remote_on_another_node_is_searched_through_the_signed_forward` and
`a_scroll_over_clusters_on_two_nodes_pages_through_either_front` cover it. The dashboard lists a
cluster's remotes in its Settings (alias, cluster, `skip_unavailable`, state), and links or
unlinks one of the person's own clusters (`components/resource/search/settings-others.tsx`).

**Migrating into roll** (Elastic Cloud's restore from another deployment, AWS OpenSearch
Service's migration assistant; `search-control` `migrate.rs`, `search-es` `api/remote.rs`). The
way in from Elastic Cloud, a self-hosted Elasticsearch or OpenSearch is reindex from remote, as
Elasticsearch 9.5.5 does it from the client's side: `source.remote.host` over `https://` (or
`http://`), `username`/`password` or `headers` (`Authorization: ApiKey …`), `socket_timeout`,
`connect_timeout`, `query`, `size`, `max_docs`, `_source` filtering, `requests_per_second`,
`wait_for_completion=false` with `_tasks`, `_rethrottle` and cancel; `slices` refused as
Elasticsearch refuses it for a remote. A remote of 7.10 or later is read through a point in time
with `search_after`, an older one (and OpenSearch) with a scroll, one page held at a time and
written before the next is read; the search context is released however the run ends.

A remote must be in the cluster's `reindex.remote.whitelist`, as in Elasticsearch: refused
unless whitelisted. It's a per-cluster setting the cluster's owner sets through roll's API
(`PATCH /v1/search/clusters/{id}` `{"reindex_whitelist": ["es.example.com:443"]}`, `host:port`
patterns with `*`, at most 64), as Elastic Cloud's user settings set it; roll's migration adds
exactly the host it was given. A node setting of the same name applies to clusters without
their own (`search-dev --yaml-test-cluster` sets `127.0.0.1:*`).

The remote is a URL a tenant chose, so every request goes through the guarded client, and the
node's operator rules apply on top of the whitelist: names resolve to public addresses only
(`search_es::egress`), private literals and `localhost` are refused (rolld's
`--search-reindex-allow-private`, `ROLL_SEARCH_REINDEX_ALLOW_PRIVATE`, lifts both, for local
development), `reindex.remote.blocklist` refuses what it matches (rolld adds its own endpoints:
its public host and its clusters' domain, matched in lower case without a trailing dot), no
redirect is followed and no proxy is used. The lists match the host exactly as the client connects
to it (percent-decoded, IDNA-mapped, lower case, no trailing dot; a host that would move the
port or the path, with `?`, `#` or `\` in it, is refused), and `source.remote.headers` can't set
`Host` or a pseudo-header. Names alone can't keep a remote off roll, so rolld also denies
its endpoints by address: the names it serves on (its public host, the clusters' domain, a name
under the domain's wildcard, `public_url`'s host: `roll.egress.deny_names`) are resolved
again at most every 30 seconds (a name that fails to resolve keeps the addresses it had and is
asked again within 5 seconds; until each has answered once, with an address or "no such name"
(NXDOMAIN, or no address records: a resolver that fails or times out isn't an answer), no
connection goes out) and checked on the address each connection uses and on an address
written in the URL, and the fleet's
networks given with `--search-egress-deny` (`ROLL_SEARCH_EGRESS_DENY`; `--search-reindex-deny`
and `ROLL_SEARCH_REINDEX_DENY` are its old names, still read; in `roll.egress.deny_addresses`)
and those names' addresses at boot are checked on literals in
any form, IPv4 inside IPv6 (mapped, NAT64, 6to4) included. The deny lists and that readiness
gate are one node-wide check (`search_es::egress`) that every outbound call to an address a
tenant chose goes through, not reindex alone: the migration's calls, the `postgresql` and `s3`
connectors, inference services with a `url`, watches' `http` input and `webhook` action, and
`s3`, `gcs` and `azure` snapshot repositories with an `endpoint`. Each connects only to
addresses the check passed (a client built with its resolver, or the address it resolved), and
refuses a denied one as reindex does (`[host] is an address roll may not reach`), whether its
own `allow_private` flag is on or not. HTTPS is
verified against the platform's roots (plus `reindex.ssl.certificate_authorities`: rolld's
`--search-reindex-ca`, `ROLL_SEARCH_REINDEX_CA`, for a remote with a private CA).

What one tenant can make a node spend is bounded by the operator, never by the tenant: at most 2
remote reindex tasks per cluster, 2 per owner across their clusters and 4 per node run at once
(`roll.reindex.remote.max_per_cluster`, `roll.reindex.remote.max_per_owner`,
`roll.reindex.remote.max_per_node`; past them a 429 `es_rejected_execution_exception`), and a
migration's own calls 1 per cluster, 2 per owner and 4 per node. Slots are shared in turn
(`search_es::slots`, the pool connector syncs use too). A request refused for the node's or its
owner's cap keeps its owner one place in line, whichever of their clusters asked, while one of
them asks again within a minute (one refused for its own cluster's cap keeps none: no free slot
would help it). A slot that frees is held for the first place in line under its caps, never given
back to the cluster that freed it, so one owner's clusters can't hold the slots another owner
waits for. A place that doesn't come back within 3 seconds of a slot being held for it is skipped
(the next place's turn comes) until it asks again, when it's first in line again; so a refused
request that's never retried, or an owner queueing many clusters on purpose, delays those behind
it by 3 seconds per owner ahead in line at most. A migration reserves its slot before it reads the
remote's definitions and creates the copy, and the copy's `_reindex` uses it, so however slow
the remote is the slot is still there when the copy starts. A reservation is the cluster's, not
the call's: another remote `_reindex` of the same cluster sent meanwhile uses it instead, and the
copy then takes or waits for a slot as anyone does (its empty index removed, the index queued
again). The dashboard asks again for waiting copies every 1.5 seconds. Each
answer is read to at most 16 MiB (`roll.reindex.remote.buffer_limit`; past it Elasticsearch's
"Remote responded with a chunk that was too large. Use a smaller batch size.") and charged to a
node-wide budget (`roll.reindex.remote.memory`, 256 MiB) while it's held. A page of hits is never
parsed into a tree: it's scanned once, only its envelope (ids, `_index`, `_id`, `_routing`, sort
values, `_shards`) is decoded, and each `_source` goes to indexing as a slice of the page's bytes;
a small answer that is parsed (`GET /`, a definition) is charged for its tree before it's built; a scroll or point-in-time id is
kept up to 4 KiB; each read times out, a request's whole exchange stops at 10 minutes, and a task
stops after 24 hours (`--search-reindex-max-duration`, `ROLL_SEARCH_REINDEX_MAX_DURATION`; it ends
with a `canceled` reason that says so). A cluster with a running task isn't unloaded to make
room in memory, and a cluster unloaded on purpose (deleted, handed over, put to sleep) cancels its
tasks first, so `_tasks` says what happened; a task lost with its node (a crash) is reported by
the dashboard as stopped, its copy partial.

The remote's answers are untrusted input. Credentials never leave the client but on the wire: a
task's description names the host alone (`reindex from [scheme=https host=… port=…][logs] to
[logs]`, as Elasticsearch prints it); an error never quotes what the remote answered to a request
that carried credentials (it gives the status and Elasticsearch's error shape, without the body,
since a remote could echo a credential in any encoding); and a transport failure has the password,
the `Authorization` value and every header value replaced by `::es_redacted::`. The dashboard's
console keeps no `Authorization` header in its history.

A warning for whoever runs the remote: allowlisting roll's egress addresses in a firewall opens it
to every roll tenant whose cluster whitelists that host, not to one tenant. Require credentials
on the remote (an API key per migration), and remove the key when the migration is done.

The dashboard's Indices tab has **Migrate**: the remote's URL and an API key (it needs the
`monitor` cluster privilege and `read` and `view_index_metadata` on the indices) or a user and
password, sent to roll and never shown back. roll lists the remote's open indices with documents,
size and aliases, marking the aliases roll already has (hidden and system indices aside; data
streams named but not copied yet). For
each picked index roll creates the copy (its own name unless roll has one) with the remote's
mappings, settings and aliases (an alias roll already has is never joined: it's listed with the
dropped settings, "alias exists on roll"), dropping the settings it doesn't take and saying why: those the
remote's cluster set (uuid, creation date, versions), shard allocation, blocks (they'd stop the
copy), lifecycle policies (not copied), storage, a pipeline roll doesn't have, and any setting
roll's index creation refuses (its error names it). Then it starts the reindex task, which the
panel follows through `_tasks` with cancel; a copy under another name can take the remote's name
as an alias when it's done. Copies keep running if the panel closes. A copy that failed, was
cancelled or was lost (`_tasks` answers 404: the cluster restarted or moved) is shown as stopped,
its copy partial, with a button that deletes the partial index so it can be copied again.

| method | path | |
| ------ | ---- | - |
| POST | `/v1/search/clusters/{id}/migrate/inspect` | `{source: {kind?, host, api_key? \| username?, password?}}` (`kind`: `elasticsearch` (the default) or `opensearch`; `algolia` takes `{kind, app_id, api_key}` instead of a host, `typesense` and `meilisearch` `{kind, host, api_key}`: their rows have `null` health and status, an Algolia replica `replica_of`, and `remote.distribution` names the product) → `{remote: {host, version, distribution, cluster_name}, indices: [{index, health, status, docs, size_bytes, primary_size_bytes, primaries, replicas, aliases, aliases_more, aliases_on_roll, exists}], more_indices, data_streams, more_data_streams}` within 60s (`primaries`, `replicas` and `primary_size_bytes` are `null`: the listing asks only for the columns it shows, keeps only those, reads it row by row and lists the first 10,000 indices, with `more_indices` saying how many more there are; each index carries at most 20 alias names, `aliases_more` counting the rest, and at most 100 data streams are named; a listing that names one index twice is refused; everything the answer holds is charged to the control budget until it's sent, 64 KiB at a time; an answer not read within 60s is given back and its connection closed); a remote's refusal is a 400 with its status and `error.type` only (never its body), and every transport failure reads the same (`couldn't reach the remote at <host>`). The operator's rules apply, not the cluster's whitelist. One `inspect` or `migrate` runs per cluster at a time, and 4 per node (429 past them); their answers are capped (1 MiB, an index definition 4 MiB) and drawn from a slice of the node's reindex budget that tasks never use. `write` for roll-access |
| POST | `/v1/search/clusters/{id}/migrate` | `{source, indices: [{index, dest?, full?, alias?}], requests_per_second?, size?, dry_run?, step?, since_attribute?, since_unit?}` (at most 100 indices; `step` is `copy` (the default: a stopped copy resumes from its place unless `full`), `catch_up` (answers `{task, since_ms, method: since_attribute | compare}`) or `cutover` (no key needed; answers `{alias, previous, caught_up_ms, copy_started_ms, note}`), all three only for Algolia, Typesense and Meilisearch; `dry_run` only for Algolia, Typesense and Meilisearch, whose rows are `{index, dest, plan: {id_field, docs, mappings, default_fields, synonyms, rules, synonyms_set?, rulesets?, search_template, sort_templates?, not_mapped: [{kind, name, reason}], not_mapped_more, notes}, made: [..], task}` (with `dry_run`, `{plan, mappings, settings, restart}` and nothing made; `restarted: true` when an index an earlier copy made is copied into again; their `size` is at most 1,000 for Algolia; see "From Algolia, Typesense and Meilisearch") → `{indices: [{index, dest, task, dropped: [{setting, value, reason}], aliases} \| {index, dest, error}]}`: the remote must answer (`GET /`) before its `host:port` is added to the cluster's `reindex_whitelist` (exactly that host: `normalize_host` refuses anything that isn't a DNS name or an IP literal, so no pattern gets in); then, while a reindex task slot is free, each index's copy is created and its `wait_for_completion=false` reindex started, within 60s; an index past the free slots comes back `{index, dest, queued: true, reason}` with nothing created (the dashboard starts it as earlier copies end); each row says what happened (`created`, `task`), also when the deadline cut it short, and a copy an earlier call already started counts as started; one index's failure doesn't stop the others; an index roll already has is refused, not overwritten, and an alias roll already has is dropped (`aliases.<name>`). Just after a node starts, until roll's own names have resolved once, it answers 429 "roll hasn't resolved its own addresses yet; try again shortly" (the dashboard asks again). `admin` for roll-access: it changes the cluster's whitelist and starts copies as the cluster's own user |

`crates/search-es/tests/reindex_remote.rs` covers the guard against a hostile mock remote (only
whitelisted hosts read; a redirect not followed; an oversized page refused, with and without a
`Content-Length`, the node's budget back to zero after; private hosts refused without the flag,
also behind a name that resolves to one; a third task of a cluster refused with a 429 until one
ends; a remote's answer never quoted once credentials were sent, whatever encoding it echoes them
in) and, with `ROLL_REINDEX_ES` set, a real Elasticsearch 9.5.5 over HTTPS (a query, an API key,
a wrong password answering in Elasticsearch's own shape, a cancelled task, every point in time
released). `crates/search-control/tests/control.rs` `migrating_from_another_cluster` runs the
routes' flow (an alias roll has left alone, the whitelist gaining exactly the remote's host,
another host refused); the dashboard's logic is in `apps/dashboard/src/lib/search-migrate.ts`
(tested beside it, a lost task included).

**From Algolia, Typesense and Meilisearch** (`search-control` `saas/`, the guide is
[guides/migrate-from-algolia.md](guides/migrate-from-algolia.md)). The same two routes take
`source.kind` `algolia` (`app_id`, `api_key`; the host is fixed, `https://<app>-dsn.algolia.net`,
which the operator's `roll.migrate.algolia.url` replaces for tests or a proxy), `typesense` or
`meilisearch` (`host`, `api_key`), through the same guarded client, control slots, deadline and
budgets. `inspect` lists Algolia's `GET /1/indexes` (a replica carries `replica_of`), Typesense's
`GET /collections`, Meilisearch's `GET /indexes` and `GET /stats`. `migrate` reads each picked
index's definition (settings or schema, a few records to see the attributes' types, synonyms,
rules, Algolia replicas' settings) into a plan: explicit mappings (searchable attributes as text,
facets and sort attributes as `keyword` sub-fields, Typesense's typed fields, `objectID`/`id`/the
primary key as `_id`), `index.query.default_field` with the source's weights, an analysis chain
(case and accents folded, a plural stemmer for `ignorePlurals`, search-time stop words and a
`synonym_graph` filter reading the synonyms set `<dest>-synonyms`), query rulesets
`<dest>-rules[-n]` (pins and hides on a query pattern; at most 1,000, the rest listed), and a
stored mustache template `<dest>-search` (`multi_match` with `fuzziness` and `bool_prefix`, the
`rule` query matching `rules_query` or else `query`, sorts, collapse) plus one per Algolia replica.
The search chain is folding, synonyms, stop words, plurals (the review builds it with `_analyze`);
metadata-field names and names the template can't carry are left out and listed. Everything that didn't map is listed with why
(`not_mapped`, at most 500 entries and a count) and caveats in `notes`; `dry_run` answers the plan
and makes nothing. The copy is a task registered in the cluster's `_tasks` as
`indices:data/write/reindex` (progress, cancel and the node's unload as for a reindex), holding one
of the node's reindex-from-remote task slots; it reads one page at a time (Algolia's `browse`
cursor, Meilisearch's offset pages, the Typesense export line by line with no line past the
node's answer limit), charged to the reindex budget, and writes each with `_bulk` before reading
the next; it stops at a page that fails, as reindex does. Picking the same index of the same
source again resumes the copy that stopped from its place (`_meta.roll_import.copy`: Algolia's
cursor, Meilisearch's offset, the Typesense export's lines, saved every 5 s and when it stops;
`full` copies everything again), or copies a finished one again, overwriting by id; `catch_up`
reads what changed since (a `since_attribute` filter, or every record compared with `_mget`) and
writes only what differs; `cutover` moves an alias to the copy in one `_aliases` call. Algolia
rules that set `params.filters`/`facetFilters`/`numericFilters`/`query` become templates
`<dest>-search-rule-<rule>` (listed in `_meta.roll_import.rule_templates`), and `filterPromotes`
pins go in `<dest>-rules-filtered`, inside the template's `filters` param; the index's objects are made
in a task of their own, past the call's deadline, and undone if one fails. The key is held in
memory by the request and its tasks only; descriptions name the application id or the host.
`crates/search-control/tests/control.rs` `importing_from_algolia`, `importing_from_typesense`,
`importing_from_meilisearch`, `saas_keys_are_never_shown` and `a_saas_page_past_the_bound_is_refused`
cover it against one fake that speaks the three APIs; `roll-cli` `tests/search.rs`
`migrate_from_meilisearch` the CLI.

**Terraform** (Elastic Cloud's `ec_deployment` and `elasticstack` providers, AWS's
`aws_opensearch_domain`). roll's provider (`sdk/terraform-provider-roll`, its README has the
details) has `roll_search_cluster` (name, flavor, `always_on` or `idle_timeout_s`, limits,
`ip_allowlist`; computed endpoint, status, version and the password from create; a new name
makes a new cluster, a new flavor switches it in place keeping its data (links made before are
reissued, and keys don't carry over: an API key isn't an OpenSearch user, so an OpenSearch-flavor
cluster takes no API key, access token or service account token; a key made before a switch is
revoked by `DELETE …/keys/{key}` whatever the flavor is now, and stays revoked across a switch
back); import by id or name; destroy deletes it, restorable for
`deleted_retention_s`, 7 days by default), `roll_search_api_key` (`access`, or Elasticsearch
`role_descriptors` through the cluster's `_security/api_key`, and an `expiration`; its secret is
sensitive, replaced on any change and after a flavor switch, revoked on destroy; also an ephemeral resource, revoked when
the run ends), `roll_search_snapshot_repository` (`s3`, `gcs` or `azure` through
`PUT _snapshot/<name>`, credentials in a sensitive map roll seals apart and never returns),
`roll_search_synonyms_set` (its rules as `{id, synonyms}`, through `…/synonyms/{set}`) and
`roll_search_query_ruleset` (its rules as JSON, compared by meaning, through
`…/query_rules/{ruleset}`), and the data source `roll_search_cluster` (by id or name). Reading
keys, repositories, synonyms sets and rulesets never wakes a sleeping cluster. There's no `deletion_protection` (roll has no setting to enforce it;
`prevent_destroy` covers the plan). `TestSearchAsCode`, `TestSearchClusterCap` and
`TestSearchKeyEphemeral` and `TestSearchRelevanceAsCode` (`internal/provider/search_test.go`) drive Terraform against a fake
`/v1/search`: create, change in place, a flavor switch in place (the id kept), import, destroy, the cap's 409, and keys'
secrets kept out of the plan and the state. Left: remote-cluster links (#347) and allowed
origins (browser search), once they're on main.

| method | path | |
| ------ | ---- | - |
| GET | `/v1/search` | version, endpoint, defaults, pricing, `history_retention_s` (the default window), `history_max_s` (the longest a cluster may set) and `backup_days` (what a new cluster's daily policy keeps; 0: none); for a person their `caps`; for the operator and admins also `storage`, `loaded` clusters and the `cache` |
| GET | `/v1/search/clusters` | list (a person: their own, and their projects' that their role lets them read: [Who sees a cluster](architecture.md#who-sees-a-cluster)); `?deleted=true`: recently deleted clusters kept for restoring, newest first, with `deleted_at` and `purge_at` (Unix seconds), the name each had and its last figures (`stored_bytes` is still billed). One whose delete broke off before it counted is in the list again as it was, with `delete_stopped` `{began_at, shown_at}` (Unix seconds; `began_at` null: not known) until its next delete; it costs nothing for the time between |
| POST | `/v1/search/clusters` | create `{name, flavor?, parent?, at?, idle_timeout_s?, max_in_flight?, max_body_mb?, destructive_requires_name?, ip_allowlist?, cors?, browser_per_minute?, spend_cap_usd?, reindex_whitelist?, protected?, history_s?, expires_at?, backups?}` (the settings are `PATCH`'s, below; `expires_at` takes only `null`, which a new cluster has already; `protected`: only the project's admins and owners change its data; off unless set, and always off for a new branch; `history_s`: its point-in-time window, below; `backups: false`: without the daily snapshot policy a new cluster gets, [Backups](#backups-and-history); a branch gets none); answers with `url`, `username`, `password` (once) and `id` — the shape `search-yaml run --cluster-hook` expects; `owner` is the signed-in person who isn't an admin, and a branch's is its parent's. `X-Roll-Project: prj_…` makes it in that workspace project, as its home and with no owner (`made_by`: who made it, for their caps): the caller's role there decides (an admin or owner), and its members reach it by theirs; without it a person's cluster is their own |
| GET | `/v1/search/clusters/{id or name}` | settings, `status` (`loaded` with live index count and requests in flight, and live `docs` once every index is open, or `asleep` with `wakes_at`, unix seconds, when a background job is due to wake it), last metered `indices`/`docs`/`stored_bytes` and `own_bytes` (what a branch references that its parent's latest commit points don't; all of `stored_bytes` for a cluster that isn't a branch), `url`, `branches` (each `{id, name, parent_at, created_at}`); a branch's `parent_id`, `parent_name` and `parent_at` (Unix seconds: the parent's state it started from). roll previews compares `parent_at` with `_cat/indices`' `creation.date` (Unix milliseconds) to leave out indices the parent made after the branch, so both fields stay |
| PATCH | `/v1/search/clusters/{id}` | `flavor`, `idle_timeout_s` (0: always loaded), `max_in_flight`, `max_body_mb`, `destructive_requires_name`, `ip_allowlist` (below), `cors` and `browser_per_minute` (above: browser search), `reindex_whitelist` (`host:port` patterns reindex from remote may read, "Migrating into roll"), `protected` (an admin's, as the whole `PATCH` is; `true` on a branch is a 400: [Who sees a cluster](architecture.md#who-sees-a-cluster)), `history_s` (its point-in-time window in seconds, 0 to `history_max_s`; `null`: the node's default), `expires_at` (only `null`: keep a reset's undo copy), `spend_cap_usd` (US dollars a UTC month, `null`: none; "Metering and pricing"); the idle timeout, body limit, `max_in_flight`, allowlist and CORS apply at once (also to a cluster that is waking up); a new flavor or `destructive_requires_name` needs a reload: the cluster is put to sleep now, or as soon as no request runs (always-on clusters included), and keeps its current ones until then |
| DELETE | `/v1/search/clusters/{id}` | waits for running requests and for a wake in progress (which is locked out and unloaded, never left serving); the cluster leaves the list, its REST endpoint answers as for a missing cluster, and its name is free at once for its own project (or person) and held from everyone else for 90 days ([Deleted names](#deleted-names)); its storage is kept for `--search-deleted-retention-days` (7) and billed as storage, for `restore` (0 days: removed at once); branches keep working |
| POST | `/v1/search/clusters/{id}/restore` | a deleted cluster (by its id) back as it was within its window: data, snapshots, settings, owner, password and API keys; under its own name, else 409 and `{"name": "…"}` restores it under another (the new name is its Basic auth user, API key id suffix and host label; the password stays). Scoped like every per-cluster route (owner, admins, the operator); 404 once purged |
| DELETE | `/v1/search/held-names/{name}` | the operator's (and admins'): let a deleted cluster's name go before its 90 days are over (204; 404 when it isn't held) |
| GET, POST | `/v1/search/clusters/{id}/branches` | list; branch `{name, at?}` (`at`: Unix seconds within the cluster's window, `history_window_s`; it takes create's settings too, as a create with `parent` does, and keeps the parent's IP allowlist unless the caller may change it) |
| POST | `/v1/search/clusters/{id}/reset` | a cluster's indices back in place, `{"at": <Unix seconds>}` or `{"from": "<id or name>"}` (one of them). **`at`**: as they were at that moment, inside what it kept (`restorable_from` in its view: its window back, not before it was made or restored, nor before its window last grew less its old one; and the store's oldest retained state; else 400 naming the earliest moment; 400 too on a cluster with follower indices): what it holds now is kept first as an undo copy, a branch of it made now named `<name>-undo-<random>` (its maker's, counted toward their caps; never always-on), answered as `"undo": {id, name, expires_at}` and deleted on its own at `expires_at` (now plus its window, at least an hour; `PATCH {"expires_at": null}` keeps it); then what it held at `at` is read from its history as a point-in-time copy under a name no cluster can have, reset from as below, and removed once the reset is recorded; one still empty at `at` (its first state kept and later than `at`) resets to no indices; the rest is as for `from`, outcomes included ([Backups and history](#backups-and-history)). **`from`**: a copy of it made without `at` (roll previews' restore points, a reset's undo copy), which the caller may write (anything else 400; one the caller can't see 404, can't write 403), whose IP allowlist admits the caller (403), and on which the caller has admin when its allowlist differs from the cluster's (403): `from`'s indices, data streams and their aliases, or none for a copy made while the branch was empty; everything else stays the branch's own (id, name, parent, password, data key, browser keys and origins, users, API keys, templates, settings), so a key revoked since the copy stays revoked, and its `own_bytes` counts against its parent as before. `delete` on the branch, as every reset is (it discards what was written since). It runs to its end even if the request goes away. The branch is unloaded for it and refuses requests meanwhile; the reset is recorded with everything it applies kept under the branch (`from` may go afterwards) and carried out by the branch's next load, before anything reads it. **Outcome:** the answer's `reset` says what became of this reset, so read it rather than the status alone: `200` with the cluster (as `GET`) and `"reset": "applied"`; `409` with `"reset": "dropped"` (final: the branch was written meanwhile by an owner that didn't see the reset, and stays as it was); `503` with `"reset": "pending"` (recorded; its next load applies it: don't send it again). **Any other 409, 503 or 5xx isn't known to have put this reset in place: retry, and it converges** (a reset completes one pending first, so a reset recorded just before an owner died isn't applied twice over newer writes): a reset, a delete or a branch of the branch (or a delete of `from`) running; requests that don't end within 30 s; `from` changing while it's read, being deleted, or with a reset of its own pending; an earlier reset of the branch still pending that couldn't be completed; the branch moving to another node; the node shutting down; the branch's owner unreachable. A 400 is final: a wrong `from`, or a branch that never stored anything while `from` did; so is a 404 (no such branch, or a `from` the caller can't see or that is gone, as a retry after a "deleted meanwhile" 409 finds). Its `own_bytes` is counted against its catalog parent after a reset, even when none of its shards still came from the parent (its indices all deleted or remade, or an empty point put back before). A crash midway is finished by the next load |
| POST | `/v1/search/clusters/{id}/password` | rotate; the new password is in the answer, once. From the answer on, the old one fails, also on a cluster that was waking up. `admin` at the gate, and refused (403) to a grant that can't also reveal. With a body `{"secret": {"environment", "key", "path"?, "tags"?, "project"?}, "rotate"?}` (`project` when more than one project stands for the cluster) the password is kept in roll secrets instead, written as the caller in the project whose canvas holds the cluster (their rights, the environment's protection, guardrails and the audit apply), and the answer is `{cluster, stored: {environment, path, key, version}}` with no password: it needs `reveal` on the cluster too, as the plain rotation does (a password kept where the caller may reveal it is answered); a store roll secrets would refuse (its `check_batch`: rights, names, guardrails, types, a protected environment or a folder policy that would make it a change request) is refused before anything rotates; a write that fails after the rotation is a 409 saying so, and `"rotate": false` stores the current password without rotating again. Not for a branch (its parent's password is the one to keep). |
| POST | `/v1/search/clusters/{id}/unload` | sleep now (`{"unloaded": false}` while requests run) |
| GET | `/v1/search/clusters/{id}/indices` | `_cat/indices` as JSON numbers: health, status, shards, docs, sizes; docs and sizes of open indices come from the engine (as `_stats` reports them: Lucene documents, nested ones included, unflushed writes included). Wakes the cluster |
| POST | `/v1/search/clusters/{id}/request` | console: `{method, path, body?}` (a JSON body, sent byte for byte so `_source` keeps its key order, or a string such as NDJSON, sent as is) → `{status, headers, body, took_ms, truncated}`; an answer the cluster streams (`_inference/…/_stream`) is passed through as it comes instead, with its status and `Content-Type: text/event-stream`. Accepts bodies up to the cluster's `max_body_mb` (the request may be up to twice that plus 1 MiB, for JSON escapes) |
| GET, POST | `/v1/search/clusters/{id}/saved-searches` | Discover's saved searches, by name, answered as `{saved_searches: [{id, name, view, mode, made_by, updated_by, created_at, updated_at}]}` (not the whole view: that's one search's own GET); save `{name, search: {view, time_field?, mode, query?, filters?, range?, columns?, sort?}}` (`search` is the view: `mode` `kql`/`esql` on Elasticsearch-flavor clusters and `dql`/`ppl` on OpenSearch ones, `filters` at most 50 `{field, value, negate}` (a string of at most 4 KiB, a number or a boolean; `kql` and `dql` only, a 400 with `esql` or `ppl`), `range` `{last: "15m"\|null}` or `{gte, lt}` (epoch ms), `sort` `{column, field, order}` or null) → 201 with the saved search; a name is 1 to 128 characters (no control, bidi or zero-width characters), a query at most 16 KiB, the whole view at most 32 KiB as JSON. Unknown keys are 400, a name the cluster has already (trimmed) 409, at most 200 a cluster (409 past it). Read for listing, write for saving; MCP: `search_list_saved_searches`, `search_save_search` |
| GET, PUT, DELETE | `/v1/search/clusters/{id}/saved-searches/{search}` | one, with its whole view (`search`); `PUT {name?, search?}` renames it, replaces its view, or both, recording `updated_by`; `DELETE` → 204. MCP: `search_get_saved_search`, `search_update_saved_search`, `search_delete_saved_search` |
| GET | `/v1/search/clusters/{id}/usage?days=30` | loaded seconds, GiB-hours, requests, `request_cpu_seconds`, `inference_cpu_seconds`, stored GiB-months, provider tokens (`input_tokens`, `output_tokens`; not priced), cost (roll's AWS cost estimate), `month_usd` (this UTC month so far), and the same workload on Elastic Cloud Hosted, Elastic Cloud Serverless (`null` past its published examples), an Amazon OpenSearch Service domain and OpenSearch Serverless NextGen ("Metering and pricing") |
| GET | `/v1/search/usage?days=30` | usage summed over the clusters the caller reaches (`total`: requests, request and inference CPU seconds, GiB-hours, GiB-months, stored bytes, `cost_usd`, `month_usd`) and each one's (`clusters`: the per-cluster usage above with `name`, `spend_cap_usd` and `spend_capped_at`) |
| GET | `/v1/search/clusters/{id}/metrics?range=1h\|24h\|14d` | request metrics (architecture.md, "Observability"): `{range, step_s, from, to, points, totals}`; each point (`at`, the start of its step: a minute for `1h`, 15 minutes for `24h`, 2 hours for `14d`; only steps with requests) and `totals` hold `all`, `search`, `index` and `other`, each `{requests, rate, 2xx, 4xx, 5xx, rejected, p50_ms, p95_ms, p99_ms}` (`rate` per second; `rejected`: 429s; percentiles `null` when nothing ran). Includes what the cluster's node recorded since the last metering pass |
| GET | `/v1/search/clusters/{id}/metrics/prometheus` | the same numbers as a Prometheus scrape target, in the OpenMetrics 1.0 text format (`application/openmetrics-text; version=1.0.0`; `search_control::openmetrics`, [guides/metrics-prometheus-datadog.md](guides/metrics-prometheus-datadog.md)): `roll_search_requests_total{kind,outcome}`, the `roll_search_request_duration_seconds{kind}` histogram (1 ms to 10 s, no `_sum` or `_count`), request and inference CPU seconds, awake seconds, and gauges for awake, in flight, documents, indices and stored bytes, each labelled `cluster` and `cluster_id`. Counters count since 00:00 UTC (`_created`) from the catalog only, so they never go down within a day on any node and lag by up to a metering pass; a scrape never wakes the cluster. A `read`, with no MCP tool (a scrape target; `search_cluster_metrics` answers the JSON) |
| GET | `/v1/search/clusters/{id}/slowlog` | the search and indexing slow logs, newest first, at most 500: `{entries, max_entries}`, each entry Elasticsearch's JSON slow log line (`@timestamp`, `log.level`, `log.logger`, `elasticsearch.index.name`, `elasticsearch.shard.id`, `elasticsearch.slowlog.{message,took,took_millis,source,total_hits,stats,search_type,total_shards,id,routing}`) |
| GET | `/v1/search/clusters/{id}/audit?from=&to=&event=&actor=&size=` | the cluster's security audit log (below), newest first: `{flavor, retention_days, entries: [{at_ms, event, actor?, entry}], more}`. `from` (inclusive) and `to` (exclusive) are Unix milliseconds; `event` takes names or categories, comma-separated (an Elasticsearch `event.action` such as `put_user` or `cluster.delete` too); `actor` takes who did it through roll, comma-separated (`usr_…`, `tok_…`, `operator`, `roll`), and leaves out entries roll can't attribute; `size` up to 1,000 (100). Never wakes the cluster. A read in roll's permissions, not a reveal: entries hold no secret |
| POST | `/v1/search/clusters/{id}/keys` | a new API key of the cluster `{name, expires_in_s?, access?, indices?}`: `reveal` at the gate for a `read` key, `write` for an `append` key (it adds documents), `delete` for a `data` key (its role deletes indices), `admin` for an `admin` one; each refused (403) to a grant that can't also reveal (`access`: `admin`, the default, everything the cluster's own user may do; `data`: a link's role, every index's data plus the cluster's templates, pipelines and lifecycle policies, without security, or with `indices` given those indices' data only (and `monitor`, which reads cluster-wide status whatever the key's indices: index names and mappings in the cluster state, the task list, a stored async result's status): templates, pipelines and lifecycle policies are the whole cluster's, so a narrowed key gets none; either way `post_behavioral_analytics_event`, so an app records its clicks (`_application/analytics/{collection}/event/search_click`) with the key it searches with (a cluster privilege in Elasticsearch too: a narrowed key may post to any collection); `read`: `read` and `view_index_metadata` on the indices, no cluster privilege; `append`: `create_doc` and `auto_configure` on exactly the named indices, no cluster privilege, so a log drain adds to its data streams and reads nothing; `otel`: `create_doc` and `auto_configure` on OpenTelemetry's own data streams (`logs-*.otel-*`, `traces-*.otel-*`, `metrics-*.otel-*`) and nothing else, an OpenTelemetry Collector's key for the OTLP intake (`write` at the gate, as `append`; it takes no `indices`). `indices`: the index names or patterns it reaches, default every index (`["*"]`); not with `admin`; no remote (`alias:…`), hidden or system (`.…`) names; `append` takes names only. An OpenSearch-flavor cluster has no `append` or `otel`, its index action also overwrites, and its `read` role holds `cluster_composite_ops_ro`, which OpenSearch needs for `_msearch`, `_mget` and scrolls. roll secrets' and apps' search links ask for these through their `permission` (`read`, `append`; left out, `data`) and `names` options) → `{id, name, access, indices?, api_key, url, expires_at?}` (`access` and `indices`: what the key was made with): `api_key` is `base64(<key id>@<cluster>:<key>)` for `Authorization: ApiKey …`, in this answer only (roll secrets' managed links use it instead of sharing the password); on an OpenSearch-flavor cluster (whose clients sign in with a user) the key is an internal user of its own: `{id, name, access, username, password, url, expires_at?}` without `api_key`, `username` being `<user>@<cluster>`, refused once `expires_in_s` passes |
| DELETE | `/v1/search/clusters/{id}/keys/{key}` | revoke it (204; 404 when it's gone). On a deleted cluster (by its id) the revoke is kept and applied by its restore (204) |
| GET | `/v1/search/clusters/{id}/browser-keys` | `{keys}`: the browser keys that still work, newest first, each `{id, name, indices or application, filter?, rate_limit, created_at, expires_at, usage_24h: {requests, throttled, refused, reasons}}` (no secret; `usage_24h` covers the hour in progress and the 23 before). Wakes the cluster |
| GET | `/v1/search/clusters/{id}/browser-keys/{key}/usage?window=1h\|24h\|14d` | one browser key's usage (above; 24h by default): `{key, window, step_s, from, to, points: [{at, requests, throttled, refused, reasons}], totals: {requests, throttled, refused, reasons, users: [{user, requests, throttled}], origins: [{origin, refused}]}}`. `throttled` counts 429s, `refused` the other refusals, `reasons` both by name (`key_rate`, `address_rate`, `user_rate`, `concurrency`, `cluster_ceiling`, `origin`, `policy`, `body_too_large`, `invalid_key`); points only where the key made requests. 404 for a key that isn't one of the cluster's browser keys; 400 for another window |
| POST | `/v1/search/clusters/{id}/browser-keys` | a key a web page ships (above) `{name, indices or application, filter?, expires_in_s?, rate_limit?: {per_minute?, per_ip_per_minute?}, limits?: {max_concurrent?, max_result_window?, max_buckets?, max_items?, max_inference?, max_rerank_window?, max_highlight_work?, max_body_bytes?, inference_endpoints?, allow_scripts?, allow_expensive_queries?, events?, chat?: {profiles, turns_per_minute?, input_tokens_per_minute?, output_tokens_per_minute?, max_concurrent?, max_history_turns?, cost?}}}` → the same fields plus `api_key` (once) and `url`. `limits.chat` lets the key run the chat profiles it names (rag.md, "Phase 2 as built"); without it the key can't chat. `limits.events` lets the page post `search_click` and `roll_conversion` events about what the key reaches (counted for its own visitor, never stored: relevance-experiments.md). 400 on an OpenSearch-flavor cluster; 409 past 20 browser keys |
| POST | `/v1/search/clusters/{id}/chat/{profile}` | the cluster's `POST /_roll/chat/{profile}/_answer` as its owner ([rag.md](rag.md)): `{question, params?, messages?, stream?}` → `{answer (its markdown characters as numeric entities, rag.md), sources: [{n, _index, _id, _score, fields, passages}], cited, omitted, finish_reason, usage}`, or with `stream: true` its server-sent events (`sources`, `delta`, `done` or `error`). `read` on the cluster; `roll search chat` and the `search_chat` tool call it |
| DELETE | `/v1/search/clusters/{id}/browser-keys/{key}` | revoke a browser key (204; 404 for any other key of the cluster; on a deleted cluster, a browser key of it is kept for the restore, which revokes it: 202) |
| GET | `/v1/search/clusters/{id}/alerts` | health alert rules with their state ("Health alerts"): `{rules: [{id, name, metric, op, threshold, window, targets, state, reason, since, value, evaluated_at, created_at}]}` (`state`: ok, firing or maker_lost); a webhook target shows its origin only |
| POST | `/v1/search/clusters/{id}/alerts` | `{name?, metric, op, threshold, window?, targets: [{type: webhook, url, secret} \| {type: slack \| discord, install, channel}]}` → 201 the rule; 400 for a private address, an install that isn't the caller's, or a bad window; 409 past 20 rules |
| GET, DELETE | `/v1/search/clusters/{id}/alerts/{rule}` | one rule; deleting it drops what it still owed (204) |
| POST | `/v1/search/clusters/{id}/alerts/{rule}/test` | answers 202 `{queued: [delivery ids]}`: a `search.alert.test` delivery per target, sent by the worker at once |
| GET | `/v1/search/clusters/{id}/alerts/{rule}/deliveries` | the rule's newest 50 deliveries: `{deliveries: [{id, target, event, status, attempts, next_at, last_status, last_error, created_at, delivered_at}]}` |
| GET | `/v1/search/clusters/{id}/export?target=` | the push over OTLP ([guides/metrics-prometheus-datadog.md](guides/metrics-prometheus-datadog.md), "Push over OTLP"): `{export, other_targets, targets, max_targets}`, `targets` every collector it pushes to (at most 4), each `{name, status, paused, url, exact, encoding, headers, streams: {metrics?, slowlog?, audit?: {state, last_success_at, last_error, last_error_at, failures, retry_at, records, bytes, rejected}}, made_by, created_at, updated_at, test}`, and `export` the one `target` names (`default` when none is given; `null` without it), `other_targets` how many besides it. `url` is the origin and path (never the query), `encoding` `json` or `protobuf`, `headers` the names (never the values). On every export route a query parameter other than `target` is 400 |
| PUT | `/v1/search/clusters/{id}/export?target=` | sets or adds target `target` (`default` when none is given; a-z, 0-9 and -, at most 32): `{url, exact?, headers?, streams?, encoding?}` → the read above. `exact`: `url` is one signal's endpoint, used as is, and `streams` are then `metrics` alone or `slowlog` and/or `audit`; else roll adds `/v1/metrics` and `/v1/logs`. `encoding`: `json` (OTLP/HTTP JSON, `Content-Type: application/json`) or `protobuf` (OTLP/HTTP protobuf, `application/x-protobuf`), the same records either way. A change that leaves `exact`, `streams` or `encoding` out keeps the target's (a new target: `false`, all three, `json`). `headers` (at most 8) are sealed and never answered; left out, the ones the target has stay on the same collector only (another scheme, host or port: 400). A stream turned on starts from now. 400 for a private address, credentials in the URL, bad streams or another encoding; 409 for a fifth target. `admin` |
| DELETE | `/v1/search/clusters/{id}/export?target=` | stops that target; its streams' places go with it, the other targets go on (204; 404 without it). `admin` |
| POST | `/v1/search/clusters/{id}/export/test?target=` | one test record to that target's collector (a log record; a metric point when it sends metrics alone), sent by the worker at once (answers 202 `{queued, asked_at}`); its `test` shows the answer. 409 within 30 s of the last. `write` |
| POST | `/v1/search/clusters/{id}/export/streams/{stream}/skip?target=` | the cluster admin moves that target's stream past the batch its collector refuses: `{target, stream, skipped, through}` (`skipped`: `null` for an audit object skipped unread); 409 when it holds none. Audited. `admin` |
| GET | `/v1/search/clusters/{id}/remotes` | the remote clusters it holds credentials for: `{remotes: [{alias, cluster, cluster_id, key_id, minted, created_at, connected}]}` (never the key) |
| PUT | `/v1/search/clusters/{id}/remotes/{alias}` | link another cluster of the same owner as remote `alias` (above): `{cluster, skip_unavailable?, access?}` or `{cluster, skip_unavailable?, api_key}` → `{alias, cluster, cluster_id, mode, proxy_address, key_id, minted, skip_unavailable?}`; 404 for a cluster the caller can't link to, missing or not. `admin` on both clusters for roll-access |
| DELETE | `/v1/search/clusters/{id}/remotes/{alias}` | unlink: the remote's settings and credentials go, a key roll made is revoked (204) |
| PUT | `/v1/search/clusters/{id}/repositories/{name}` | `PUT _snapshot/{name}` (Elasticsearch's body and query: `verify`), the only way a repository's credential settings can be roll secrets references (`roll://ENV/KEY`): the caller must be able to reveal each (403 if not; 400 for a cluster no project stands for or a key that doesn't exist), and is kept as their maker (architecture.md "Snapshots") → the cluster's answer |
| POST | `/v1/search/clusters/{id}/connectors/roll-stream` | a roll stream's topic into an index ([guides/roll-streams.md](guides/roll-streams.md)): `{stream, topic, index_name? (`content-<topic>` by default; a managed connector's index starts with `content-`, as in Elasticsearch), id?, name?, start? (earliest\|latest), id_from? (offset\|key), interval? (a Quartz cron, checked first)}` → 201 with the new `roll_stream` connector (as `GET _connector/{id}`), its first sync started. `write` on the cluster at the gate; `read` on the stream decided here by roll-access (as the caller's own `GET /v1/streams/{s}/topics/{t}/records`, `Access::acting_may`: a token's rules with their project and the agent rules, a person's session now), and for the caller as the connector's maker. A refusal and a stream or topic that doesn't exist are the same 403, and nothing is made; a later step the cluster refuses takes a connector the request made away again. The caller is kept as the maker, and every page it reads asks roll-access again; a branch never inherits the link. A sleeping cluster is woken at the connector's schedule only when the topic has records past its cursor ([Waking](guides/roll-streams.md#waking)); `search_link_stream` is its MCP tool |
| POST | `/v1/search/clusters/{id}/connectors/roll-postgres` | a roll Postgres table or query into an index ([architecture.md, "roll Postgres"](architecture.md#roll-postgres)): `{project (id or name), branch? (main), schema? (public), table \| query (one SELECT, which needs key_column), key_column? (a column or an array of them: the _id and read order, unique and never NULL; a table's primary key by default), incremental_column? (updated_at or an ever-increasing number), index_name? (content-<table>, or content-<id> for a query; it starts with content-), id?, name?, interval? (Quartz cron, every 15 minutes), full_interval? (daily at 03:00 UTC)}` → 201 with the link as the GET of one answers it, its first (full) sync started. `write` on the cluster and `reveal` on the database at the gate (the catalogue lends the body's `project`); a project or branch that isn't there is the same 403 as one the maker may not reveal, and nothing is made. roll makes a reader role of the connector's own on the branch (`roll_srch_<hash of the cluster and the connector>`: a member of roll Postgres' `roll_reader` only (the app's tables, read), never an owner's role or `pg_read_all_data`; read-only sessions with only the catalog's names unqualified, at most two; no login but for the two minutes a sync starts in, ended as it ends; made through roll Postgres' existing interface, `SqlAs::Internal`). Never a credential the caller or the cluster sees. Before anything is made the source is checked as that role, reading no row: it must be there and readable, its key and incremental columns among its columns, and no column named as a field roll or Elasticsearch writes (`_id`, `_timestamp`, …: 400, rename it in a query). An `id` the cluster has a connector under already is a 409. A query names its tables with their schema. The caller is kept as the maker, and every sync asks roll-access again whether they may still reveal the database; a branch never inherits the link. `search_link_postgres` is its MCP tool |
| GET | `/v1/search/clusters/{id}/connectors/roll-postgres` | `{connectors: [{id, name, index_name, project, branch, schema, table, query, key_column, incremental_column, paused, schedule: {incremental, full: {enabled, interval}}, status, last_sync_status, last_sync_error, last_synced, last_indexed_document_count, last_deleted_document_count}]}`: the cluster's `roll_postgres` connectors (never a credential: none is stored). The cluster's own status (`GET /v1/search/clusters/{id}`) lists what each is doing, live, as `status.connectors` (`connector`, `state`, `indexed`, `error`, `last_synced`, `every_ms`) |
| GET | `/v1/search/clusters/{id}/connectors/roll-postgres/{connector}` | one of them, with `state` (`copying`, `syncing`, `synced`, `lagging`, `paused`, `failed`, `pending`; [architecture.md, "roll Postgres"](architecture.md#roll-postgres), "Live state") and `indexed` (so far while it reads), and `last_job: {id, job_type, status, error, created_at, started_at, completed_at, indexed_document_count, deleted_document_count, total_document_count}` (null before its first); 404 for any other connector |
| POST | `/v1/search/clusters/{id}/connectors/roll-postgres/{connector}/pause` | its schedules off, and a job pending, running or suspended canceled; the link as GET answers it |
| POST | `/v1/search/clusters/{id}/connectors/roll-postgres/{connector}/resume` | its schedules on again, and an incremental sync started at once; the link |
| DELETE | `/v1/search/clusters/{id}/connectors/roll-postgres/{connector}` | the connector and its jobs, and its reader role dropped (its sessions ended) on the database roll's own record of the link names, never the one its configuration shows: a configuration re-aimed at another database through the cluster's endpoint is a 409, nothing done. `{deleted: true, role_dropped}` (`false` when the database it shows has no such role, or roll Postgres couldn't be reached; a role left behind can't sign in, since no password outlives a sync). The index stays |
| POST | `/v1/search/clusters/{id}/migrate/inspect` | list another Elasticsearch, OpenSearch, Algolia, Typesense or Meilisearch's indices for a migration ("Migrating into roll" above) |
| POST | `/v1/search/clusters/{id}/migrate` | copy (or, `dry_run`, plan) picked indices' definitions and start their copy tasks (above) |
| GET, PUT, DELETE | `/v1/search/clusters/{id}/indices/{index}` | Elasticsearch's `GET`/`PUT`/`DELETE /<index>`: mappings, settings and aliases; create (body: `mappings`, `settings`); delete |
| POST | `/v1/search/clusters/{id}/indices/{index}/preset` | `{"preset": "app"}`: the index with the app preset's dynamic templates and its search application `<index>-search` ("App search with no mapping" above) → `{preset, index, application, search}`; 409 when the index or `<index>-search` exists, 400 on an OpenSearch-flavor cluster |
| GET, PUT | `/v1/search/clusters/{id}/indices/{index}/mapping` | `GET`/`PUT /<index>/_mapping` |
| GET, PUT | `/v1/search/clusters/{id}/indices/{index}/settings` | `GET`/`PUT /<index>/_settings`. A write names one index; the engine refuses private, internal and managed settings to it as to any client (`can not update private setting`). Turns on `index.roll.analytics.enabled` and `index.roll.suggestions.*`. A body naming a lifecycle (`index.lifecycle.*`, OpenSearch ISM's `index_state_management`) is `delete` in roll's permissions, not `write`: its policy can delete the index |
| POST | `/v1/search/clusters/{id}/indices/{index}/explain/{doc}` | `POST /<index>/_explain/<id>` (a body with `query`, or `?q=`; a read) |
| GET | `/v1/search/clusters/{id}/synonyms` | `GET _synonyms`: the synonyms sets and their rule counts (`from`, `size`) |
| GET, PUT, DELETE | `/v1/search/clusters/{id}/synonyms/{set}` | `GET`/`PUT`/`DELETE _synonyms/<set>`: `{"synonyms_set": [{id?, synonyms}]}`; indices using the set reload their search analyzers; a set an index uses isn't deleted (400) |
| GET, PUT, DELETE | `/v1/search/clusters/{id}/synonyms/{set}/{rule}` | `_synonyms/<set>/<rule>`: one rule `{synonyms}` |
| GET | `/v1/search/clusters/{id}/query_rules` | `GET _query_rules`: the rulesets |
| GET, PUT, DELETE | `/v1/search/clusters/{id}/query_rules/{ruleset}` | `GET`/`PUT`/`DELETE _query_rules/<ruleset>`: `{"rules": [{rule_id, type: pinned\|exclude, criteria, actions}]}`; a `rule` query or retriever names rulesets |
| POST | `/v1/search/clusters/{id}/query_rules/{ruleset}/test` | `POST _query_rules/<ruleset>/_test` `{match_criteria}`: the rules that match |
| POST | `/v1/search/clusters/{id}/indices/{index}/refresh` | `POST /<index>/_refresh` |
| POST | `/v1/search/clusters/{id}/indices/{index}/analyze` | `POST /<index>/_analyze` (a read) |
| POST | `/v1/search/clusters/{id}/indices/{index}/evaluate` | Offline relevance evaluation ([relevance-experiments.md](relevance-experiments.md), section 1): `{judgments: [{query, ratings: [{_id, rating, _index?}]}] | judgments_list | judgment_id, configurations: [{name, request | template, query_param?}], metric?}`, one or two configurations, each a search body with `{{query}}` where each judged query goes (`request`), a search template (`template`: `{id}` or `{source}`, with `params`; the query goes in `query_param`, by default `query`), or a search application's own (`application`, evaluated on the application's name: each query rendered by its `_render_query` with `query_param` `query_string` unless said, and `variant: {experiment, variant}` puts that variant's params over it, so an A/B variant is scored before it takes traffic; a variant with a template of its own is a `template` configuration), up to 500 queries of 200 ratings (a rating's `_index` defaults to `{index}`; for a pattern or list each names its own, and for an alias each names its concrete index), `metric` one of `_rank_eval`'s (nDCG@10 by default). `judgments_list` names a stored list (below), read from its index, so the caller's grant must read `roll-judgments-<name>` too. On an OpenSearch-flavor cluster, `judgment_id` (a plain id: letters, digits, `-` and `_`, not starting with `_`) names a Search Relevance Workbench judgment list instead, read from the plugin's `search-relevance-judgment` through the plugin (the grant must read that too; the list must be `COMPLETED`; an index of that name the Workbench didn't make answers 409): its ratings are strings, read by the list's `type`: an imported list's as given (rounded, 0 to 100), a UBI or LLM list's graded as a click list's (0 for none, else rounded up, at most 3); past the bounds it keeps the 500 queries with the most ratings and each query's 200 highest, and answers `skipped: {queries, ratings}` counting the rest. Each configuration is one `_rank_eval` on the index, run as the index's routes run. Answers `{metric, queries, configurations: [{name, score, failed, queries: [{query, score, unrated, failure?}]}], comparison?, judgments_list?, judgment_id?, skipped?}`, with two the second against the first: `{baseline, candidate, difference, better, worse, unchanged, better_queries, worse_queries}` (50 each, the largest change first). A configuration the cluster refuses answers the cluster's error. A read |
| GET | `/v1/search/clusters/{id}/judgments` | The cluster's judgment lists ([relevance-experiments.md](relevance-experiments.md), section 1): `{lists: [{name, index, source, queries, ratings, built_at, clicks?, expired?}]}` (`expired`: a list built from clicks past its days, which reads refuse until the metering pass deletes it). A list is an ordinary index, `roll-judgments-<name>` (one shard; a document per rating `{key, query, index?, doc_id, rating, source}`, `_id` a hash of query, index and document; its mapping's `_meta.roll_judgments` marks it and says how it was built), so it branches, snapshots, restores and exports with the cluster. The list routes name no index: they're for a grant on the whole cluster. A read |
| GET | `/v1/search/clusters/{id}/judgments/{name}` | One list: `{name, index, meta, judgments}`, `judgments` in `evaluate`'s shape (sorted by query, then document). A document that isn't a rating (the index is the owner's, so anything may be written into it) answers 400 naming it, and a list holding a different number of ratings than it was written with (`_meta.roll_judgments.ratings`: being replaced right now, or a write that stopped partway) answers 409. A read |
| PUT | `/v1/search/clusters/{id}/judgments/{name}` | Makes or replaces list `name` (1 to 64 of `a-z0-9_-`): `{judgments, source?}` (`manual`, the default, or `import`), up to 500 queries of 200 ratings; a repeated rating keeps the last. An existing list's index is deleted and made again, so replacing a list needs only write, as replacing a synonyms set does (deleting one needs delete); an index of that name that isn't a list is refused (409). Answers `{name, index, source, queries, ratings}`. A write |
| DELETE | `/v1/search/clusters/{id}/judgments/{name}` | Deletes the list's index (404 for no such list, 409 for an index that isn't one). A delete |
| POST | `/v1/search/clusters/{id}/judgments/{name}/_from_clicks` | Makes or replaces list `name` from an index's click analytics: `{index, min_searches?, max_rank?, days?}` (defaults 10, 20, 30; `min_searches` at least 5). CTR at each position is its clicks over its impressions over every cell kept for the window (the most searched queries') (the daily ring, plus what the owner counted since the last pass); each document shown for a query with at least `min_searches` searches is rated its clicks over Σ impressions × CTR(position) (COEC, as OpenSearch's `UBI_JUDGMENT` rates it, three decimals) in `coec`, graded 0 to 3 in `rating` (0 without a click, else COEC rounded up: any click is some evidence of relevance, and 1 means "clicked, below what its position expects"), with `searches`, `impressions`, `clicks` and `expected_clicks` beside it and no `index` (it's about the document whichever copy is evaluated: a reindexed `-v2`, an alias), `source: clicks`, and the window in `_meta.roll_judgments.clicks`. 400 for an index without analytics on, or when no query qualifies. A write |
| POST | `/v1/search/clusters/{id}/indices/{index}/search` | `POST /<index>/_search` (reads take index expressions: `logs-*`, `a,b`) |
| POST | `/v1/search/clusters/{id}/esql` | `POST /_query` `{query, params, columnar, filter, locale}` (`?format`, `delimiter`, `drop_null_columns`): read-only ES\|QL, synchronous, nothing kept, as the indices the caller's grant reaches (every index the query reads is checked: `FROM` and `METADATA`, `LOOKUP JOIN`, an `ENRICH` policy's sources; remote clusters refused). Elasticsearch-flavor clusters |
| POST | `/v1/search/clusters/{id}/indices/{index}/esql` | the same, as `<index>`'s reader (an index expression) |
| POST | `/v1/search/clusters/{id}/indices/{index}/docs` | `POST /<index>/_doc`: index a document under a new id |
| GET, PUT, DELETE | `/v1/search/clusters/{id}/indices/{index}/docs/{doc}` | `/<index>/_doc/<id>` |
| POST | `/v1/search/clusters/{id}/indices/{index}/bulk` | `POST /<index>/_bulk` (NDJSON) |
| POST | `/v1/search/clusters/{id}/indices/{index}/delete_by_query` | `POST /<index>/_delete_by_query` |
| POST | `/v1/search/clusters/{id}/indices/{index}/update_by_query` | `POST /<index>/_update_by_query` on one index named literally (no wildcard, list or date math): body `{query?, script?, max_docs?, conflicts?, slices?}` (`slices` a positive number or `auto`, moved to the URL; an unknown field is a 400), query `wait_for_completion`, `refresh`, `requests_per_second`, `scroll_size`, `timeout`. With no script each document is indexed again as it is, through the index's pipelines and inference: a `semantic_text` field added since (fed by `copy_to`) is embedded, its inference metered and limited as any write's. `wait_for_completion=false` answers 202 `{task}`. A write in roll's permissions, a delete with a `script` (which can delete) |
| GET | `/v1/search/clusters/{id}/tasks/{task}` | `GET _tasks/<task>`: a task's status, and once it's done `completed: true` with its `response` or `error` (`wait_for_completion`, `timeout`); a read |

The per-index routes are one Elasticsearch operation each, so the cluster, the index and the kind
of access (read, write, delete) are in the route: roll's scoped tokens and MCP tools map onto
them. Synonyms sets and query rulesets are the cluster's own objects (an analyzer names a set by
`synonyms_set`, a query names rulesets), so their routes run as the cluster's owner, on the
`_synonyms` and `_query_rules` paths they build and no other; writing them is `write` in roll's
permissions (they change how searches match, never a credential). Being the cluster's, a set
isn't held to a grant's indices: anyone who may write an index (create it or change its
settings) can name any set in its analyzers (`index.analysis.filter.*.synonyms_set`) and then
read the set's rules through `_analyze`. Keep nothing secret in a synonyms set. A route's request runs as the cluster's owner narrowed to the index names in its path
(`x-roll-index-scope`: like an API key of the owner whose one role grants every privilege on
those names), so it reaches no other index: a bulk line's `_index` or an `mget` doc naming
another index is refused (403), and so is a lookup inside a query (a `terms` lookup, an indexed
`geo_shape`, `percolate`'s stored document, `more_like_this` documents, a `lookup` runtime
field): those are read as the caller, as Elasticsearch authorizes them. A document an ingest
pipeline moves (`_index`, `reroute`) is authorized again where it lands. ES|QL and SQL read as their client:
their field resolution and searches carry its credentials (wildcards expand to the indices it
may read, a lookup join's index is checked like `FROM`'s), and where its roles restrict
documents or fields the direct shard reads give way to searches, which apply them. Field
level security covers every read path a field's content or name can come out of: `_source`
(hits, gets, inner hits), `fields`, scripts' `params._source` and `doc` (script fields, runtime
fields, sort scripts), term vectors, field caps and mappings (`control.rs`
`reads_beyond_the_request_take_the_callers_privileges`, 22 requests and 3 listings). A filtered
alias in the path bounds the request to the documents the alias shows, which Elasticsearch
promises only for searches. For such a caller:

- A get, `mget`, `_explain` or term vectors of a document outside the filter answers as for a
  missing document, and a query's lookup of one finds nothing.
- A join stays inside the filter: `has_child` and `has_parent` (and their inner hits) and the
  `children` and `parent` aggregations don't reach a parent or child outside it.
- A runtime field, the request's or the mapping's, can't shadow an indexed field the filter
  reads. A filter on a field that is only a runtime field of the mapping runs its script, as
  Elasticsearch does. What roll doesn't evaluate there (`exists` on an object path or a
  pattern that reaches a runtime field, a `lookup` field, a composite's own name) shows such
  a caller nothing: its searches fail (400) and its reads by id answer not found, whatever
  the clause, since a negated clause on a field taken for unmapped would show every document.
  A caller whose reads are under a document restriction decides no runtime field: it changes
  none on the index or its data stream, creates no index with one of its own, and writes no
  template with one (403), by the index's name either.
- What reads every document's terms doesn't run: `suggest`, `profile` and `_validate` with
  `explain` or `rewrite` are refused (400), `_terms_enum` answers no terms, and a `terms` or
  `multi_terms` aggregation with `min_doc_count: 0` lists only the terms of documents the alias
  shows.
- An `index_filter` says nothing of the other documents: a point in time counts it over what
  the alias shows, and field caps and `_terms_enum` never leave the index out. `_cat/count`
  counts what the alias shows.
- Term vectors give no shard statistics: `term_statistics`, `field_statistics` and `filter` are
  refused (400), and `field_statistics` is off by default.
- The index itself isn't changed through the alias: `PUT …/mapping` and `PUT …/settings` are
  refused (403) whatever the grant, since a mapping and settings are every document's. The
  route scopes a request to the name in its path, so the cluster's owner gets this 403 too
  with an alias as `{index}`: name the index.
- ES|QL reads through searches, never the shards directly. A query over an alias-only grant
  answers 403 until #1111 gives ES|QL the alias reach.
- A point in time opens through the alias, but a search on it answers 403: it is authorized on
  the indices the point in time holds (Next 35).

The same holds for an API key or role of the cluster that names only filtered aliases of an
index, per action (a grant of gets alone is bounded as one of searches). Whoever holds the action
on the index by its name, or on an alias without a filter, reads as on Elasticsearch. Document
writes aren't bounded: an alias's filter never held them, so a write grant on the alias can
overwrite or delete any document of the index by id. Scores and `explain` count with the
shard's statistics, as on Elasticsearch under document level security; `significant_terms`
counts its background inside the alias's filter
(`read_security.rs` `request_runtime_fields_never_widen_read_security`). They answer with Elasticsearch's own status and body, and pass the query string through
(`refresh`, `routing`, `size`, …). A write names exactly one index; a name starting with `_` is
refused (those are Elasticsearch's own APIs: use the console). Bodies may be up to the cluster's
`max_body_mb`.

To run the YAML REST suites against clusters made through the API, start rolld with
`--search-test-features` and point the runner at the create endpoint:
`search-yaml run --cluster-hook http://127.0.0.1:7070/v1/search/clusters --jobs 8 …` (each worker
gets its own cluster, deleted afterwards).

A new cluster's Overview (and the Indices tab's **Sample data**, any time) loads one of two datasets
roll generates in the browser from a seeded PRNG (`lib/search-samples.ts`: 1,000 products in
`sample-products`, 2,000 ECS web log lines over the last 24 hours in the data stream `sample-logs`)
through the console's `_bulk` in pages under the body limit, then runs three ready queries on it in
place (search as you type, facets, a filtered sort; errors in the last hour, top paths, ES|QL on
Elasticsearch-flavor clusters), each with Open in Console and copy as curl, JavaScript or Python.
The copied code reads `$ELASTICSEARCH_API_KEY` (or `$OPENSEARCH_USERNAME`/`$OPENSEARCH_PASSWORD`)
until **Make a key** in the panel creates a `data` key for 30 days: shown once, then written into
the copied code while the panel stays open (never stored in the browser). Remove deletes the index,
or the data stream and its template. The Overview's figures refetch as soon as a load or remove
finishes.

The dashboard (`/dashboard/search/<cluster>`) lists indices; selecting one opens its documents
(paged `_search` with a query string, as rows or as a table: the most common fields by default,
a column picker over the page's paths and the mapping's leaf fields, kept per index in the
browser, and click-to-sort on sortable columns, `.keyword` sub-fields for text; a time-based
index adds a time range and documents over time, newest first), mapping (a
field table: types, inference endpoints, vector settings, analyzers; or the JSON) and settings,
with refresh and delete. Import fills an index from a file (NDJSON, a JSON array, or CSV whose
columns are typed from the first 1,000 rows), previewed first and sent in `_bulk` batches through
the index's own route (`lib/search-import.ts`). Documents can be added, edited and deleted in place
(`refresh=wait_for`, routing kept), and any view opens in the Dev Tools console. The console
completes as you type (Ctrl+Space to ask): methods, paths and index names on the first line,
then the API's URL query parameters after `?` and their allowed values after `=` (from
Elasticsearch's REST API spec, `scripts/gen-search-params.mjs`);
body keys, query and aggregation types, mapping parameters, field types and the index's field
names (from its mapping) in the body, line by line for `_bulk` and `_msearch`. It highlights JSON
and copies a request as curl; a profiled search opens on its profile tree. The dashboard never re-encodes JSON it sends or shows: console and
document bodies go out as typed (`1.0` stays a float to dynamic mapping, longs above 2^53 stay
exact, key order is kept), `_source` is cut from the response text, and responses are re-indented
token by token (`lib/search-docs.ts`: `formatJson`, `hitSources`, `sourceCells`). Index names and mappings are fetched only when a completion needs
them, so opening the console never wakes a sleeping cluster. The Relevance tab edits synonym sets
(`_synonyms`: rules as rows or as text, ids kept, each save saying which indices' analyzers it
reloaded, and the index settings that use a set) and query rules (`_query_rules`: each rule as a
sentence, criteria and pin or hide actions edited in a form, reordered by `priority`, and a test that
runs the `rule` retriever and marks the pinned hits; `lib/search-relevance.ts`). Settings has the cluster's network access (its IP allowlist, one network a line). The dashboard reaches `/v1/search`
through rolld's API like every product (`VITE_ROLL_API`, the session from sign-in), and search
clusters appear in workspace projects (the `search` resource kind). A person who isn't an admin
sees their own clusters, and the Search page leaves out the storage location and the cache, which
`GET /v1/search` doesn't give them.

The Playground tab compares two configurations of one query on an index or data stream, side by
side (`lib/search-playground.ts`): keyword (`multi_match` over the mapping's text fields), semantic
(`semantic` on a `semantic_text` field, or `knn` on a `dense_vector` field with the query embedded
first through a text-embedding endpoint, because roll's `knn` doesn't resolve
`query_vector_builder.text_embedding`), hybrid (an `rrf` or weighted `linear` retriever over both),
or a raw body with `{{query}}`. Each hit shows its rank, score, `_id`, highlighted passages (the
`semantic` highlighter's chunks for `semantic_text`), how it moved between A and B, and an Explain
tree (`_explain`; a `semantic` query, which `_explain` can't rewrite, is explained by a `_search`
limited to that id; a hybrid hit shows each part). Either side copies as curl, Python or JavaScript
with the key from `$ELASTICSEARCH_API_KEY`, as the guides export it (OpenSearch-flavor clusters: OpenSearch's clients and
`$OPENSEARCH_USERNAME`/`$OPENSEARCH_PASSWORD`).

Its Chat view (Elasticsearch-flavor clusters; `lib/search-chat.ts`, [rag.md](rag.md) phase 1)
answers questions from an index's hits: it retrieves with its own retrieval config (hybrid `rrf`
where the mapping has a semantic target), shows the sources at once, then streams the answer from
a `chat_completion` endpoint the cluster has (it says how to add one keyed by a roll secret when
there are none). The prompt is roll's fixed frame and the person's instructions in the system
message, then the sources fenced as quoted data (a random boundary per request; `&`, `<`, `>`, `"`
and the boundary escaped) and the question. Sources stop at 5 or about 6,000 tokens, and the rest
are listed as left out. The answer is rendered as text; only `[n]` markers naming a source it was
given are citations. The conversation stays in the page. "View code" gives the composed calls
(`_search`, then `_inference/chat_completion/{id}/_stream`) as curl, Python or JavaScript, which
run on Elasticsearch too.

### Deleted names

A cluster's name is part of its address, so clients of a deleted one go on sending there. A new
cluster refuses their login, but whoever has it sees who asks and for what. The name is held for 90
days from the delete:

- **Its project takes it again at once**: by a create that names the project (`X-Roll-Project`), a
  branch of one of its clusters, or a restore. One that was a person's own is that person's to take,
  the operator's own the operator's. A branch's name is its parent's project's.
- **Anyone else gets a 409**, `That name isn't free`, the same as for a live cluster's name: it never
  says that somebody had it.
- **A cluster restored under another name** leaves its old one held.
- **The operator lets one go** with `DELETE /v1/search/held-names/{name}`. What's still sent there
  then reaches whoever takes it next.

Clusters deleted before this are held too, 90 days from when they were deleted. During a rolling
update, one that a node of the version before deletes isn't.

## Backups and history

What a cluster can go back to, and what it keeps for that (the product review's gap 3: a bad
`_delete_by_query` or migration needed `branch --at`, a new cluster with another name, URL and
password, and every client repointed).

**Restore to a moment, in place.** `POST /v1/search/clusters/{id}/reset {"at": t}` (`roll search
reset app --at 2h`, the dashboard's "Restore to a moment" on the cluster page, MCP
`search_reset_branch`) puts a cluster's indices, data streams and their aliases back to how they
were at `t`, under its own id, name, URL and password: item 32's manifest swap, fenced and durable
as a reset from a copy is (the routes table has the outcomes). `t` must be inside what the
cluster really kept: its window back from now, not before it was made or restored, and not before
its window last grew less the window it had then (a window raised after an incident keeps history
only from the raise on; `restorable_from` in its view says the earliest moment). The store's own
oldest retained state bounds it again as the reset runs; a moment before either is a 400 naming
the earliest one, never a reset to nothing. What it decides:

- *Writes after `t`* are gone from the cluster, not lost: before anything changes, while the
  cluster is locked out, what it holds is kept as an undo copy (a branch of it made then,
  `<name>-undo-<random>`). Resetting the cluster to that copy (`--from`) undoes the reset; it can
  be read like any branch to pick out single documents. It is deleted on its own once the
  cluster's window has passed (at least an hour; then kept for the deleted-cluster window like any
  delete; restoring it keeps it), unless `PATCH {"expires_at": null}` keeps it. It counts toward
  its maker's caps. A person's undo copy goes in the cluster's project as their branches do; one
  that can't be placed there is deleted again and the answer says so (`undo.deleted`), restorable
  by its id.
- *Security and configuration stay as they are now*, as Elastic's snapshot restore leaves global
  state alone by default: users and their passwords, API keys, roles, role mappings, browser keys,
  the admin password, templates, pipelines, ILM and SLM policies, repositories and settings. A key
  made after `t` keeps working and one revoked since stays revoked. As with a point-in-time branch,
  a document deleted after `t` is back, and a role loosened since because it was gone now reaches
  it.
- *Open scrolls and points in time* are dropped: the cluster is unloaded for the reset (its
  running requests are waited for) and its next request sees the restored data.
- *Followers* (item 34, cross-cluster replication): every reset starts a new history id of the
  cluster (`Store::begin_reset`), as a restore does, so a follower of a reset index moves to the
  new history whole (#1475's rebase) and never serves operations of both; nothing needs following
  again. A cluster that has follower indices itself isn't reset to a moment (400: unfollow first):
  its shards would come back without their follow cursors. Nor is one to a moment when an index
  followed a leader then (unfollowed since): checked on the point-in-time copy.
- *IP allowlists*: the cluster's list decides the request (a reset isn't management: it moves
  data), and a reset `from` a copy also needs the copy's list to admit the caller (403, a refused
  read in the copy's log) and, when the copy's list differs from the cluster's, admin on the copy,
  as giving a branch its own list does (#1539). rolld's own calls are roll's, which no list
  filters: in process (`search_control::audit::InProcess`, carried across a forward as
  `INTERNAL_CLIENT`), as roll previews' restore points and roll apps' branch adapters call. The
  operator's token over HTTP is filtered like any caller, from loopback too: a same-host proxy
  would make every caller look local (#1642's L5).
- *Crashes*: the reset is marked on the cluster's row before it makes anything (when, in ms, and
  the undo copy's name). What a crash midway leaves (the point-in-time copy, stored as
  `reset_<id>_<ms>`, which no cluster can be named; an undo copy's storage made before its row) is
  removed by the cluster's next reset, by its owner as the cluster loads (a cluster that stays
  loaded never lets the sweep take its lease), or by the purge sweep once the mark is an hour old.
  Each takes the cluster's operation (the sweep its lease too) as a reset does, reads the mark
  again, removes only the copy that mark names (and #1559's `reset_<id>`) and clears the mark only
  if it's still that one, so it never touches a reset that began since. An undo copy is removed when the reset failed, unless
  the reset may still apply (its record is in the store).
- *Alerts* keep running: health alerts read request metrics, which a reset doesn't change. Watches
  and monitors are configuration and stay.
- *Billing*: the undo copy is a branch, billed as one: its `stored_bytes` in full, segments it
  shares with the cluster included, as every branch pays. For the cluster's window the same
  pre-reset segments are also in the cluster's own `kept_bytes`: billed twice until either goes
  (deleting the undo copy early ends one). The reset is the route's entry in the cluster's audit
  log and roll's (`search` `cluster.reset`, with `at` or `from` and the undo copy; one that didn't
  apply says `reset: pending` or `dropped`), and the undo copy's own log starts with who made it.

**History per cluster.** The window is the cluster's own: `history_s` on create or `PATCH` (`roll
search clusters update app --history 12h`, the dashboard's Settings), 0 to the node's maximum
(`--search-history-max`), `null` for the node's default (`--search-history`, a day). A cluster's
replaced commit points and states stay that long, so it can be reset or branched to any moment
inside it; 0 keeps none. Its owner keeps its history by it (`ClusterSpec::history`, the store's
`set_history_window`, capped at the maximum), and garbage collection reads every cluster's from the
catalog before each pass. Lowering the node's maximum caps every cluster's window at once. A
window that grows (a `PATCH`, or the node's default or maximum raised, noticed as a node starts)
records `history_from` (it only ever moves later): moments before it less the old window were
pruned and stay refused. Each node records its own settings and says they're still its own every
purge interval, whatever singletons it holds (`search_node_history`), and every node keeps by the
largest of the nodes seen in the last half hour, in its checks and in what its store prunes, so in
a rolling deploy that raises the window a node still on the old flags keeps what the new ones
promise from its next refresh (the floor allows for that refresh, and a minute of clock skew, on a
fleet); a node that left drops out. A node starting after an outage compares against the newest
records, not a node long gone. On this code's first start against a catalog nothing was
recorded, so every cluster's history starts then. A branch to a moment the store no longer has is
refused the same way (400), never made empty.

**Raising the window is its own deploy.** Nodes from before this (#1559's) neither record nor
read the fleet's settings: raise `--search-history` or `--search-history-max` only once every node
runs this code, or they go on pruning by the old window until they restart.

The maximum is the node's default unless the operator raises it, because a window keeps more than
the cluster's own objects: an older commit point's WAL ranges point into the node's WAL files,
which every cluster on the node writes to, so one cluster's 14 days keeps the node's WAL stream 14
days. Its segments are billed (`kept_bytes`); that WAL isn't, as it can't be split by tenant. An
operator who raises `--search-history-max` takes that cost.

**Backups by default.** Every new cluster (not a branch, not a reset's undo copy) gets an SLM
policy, `cloud-snapshot-policy` as on Elastic Cloud, on the default repository `found-snapshots`:
a snapshot every day at a minute of its own (spread over the day by its id, so a fleet's clusters
don't wake together), each kept `--search-backup-days` (14) with at least one kept, and retention
a minute later (`slm.retention_schedule`), so one load does both. On an OpenSearch-flavor cluster it's the same
policy in `_plugins/_sm`. It's an ordinary policy: listed, changed, run or deleted through `_slm`
(or `_plugins/_sm`), paused on branches as every inherited policy is; `backups: false` (`roll search
clusters create --no-backups`, the switch when it's made on a project's canvas) makes a cluster without it. Clusters
made before this keep what they have: nothing is added to them (put the policy yourself, or `GET
/_slm/policy` to see whether one runs). A sleeping cluster is woken once a day for it (the wake
takes about 20 ms) and stays loaded until its idle timeout: about 5 billed loaded minutes a day at
the default `idle_timeout_s` of 300.

**What it costs.** A snapshot in `found-snapshots` copies no data: it pins the commit points of
the moment (a few hundred bytes per shard), sharing the cluster's segments. What it costs is what
those pins and the window's commit points keep alive after the cluster replaced it (merged away,
deleted, an index dropped): `kept_bytes` (`search_store::Store::kept_bytes`: the segments its
retained commit points and pins name and its latest don't, each counted once), shown next to
`stored_bytes` and billed with it as storage. Branches copy their parent's pins, so a branch of a
cluster with daily snapshots is billed what those snapshots keep too, as a branch pays for what it
shares. A cluster that only adds documents keeps little; one
rewritten daily keeps up to its window's or its snapshots' worth of old segments.

## Audit log

Every cluster has a security audit log, as Elastic Cloud's audit logging and OpenSearch Security's
audit log give one (`search-es` `xpack::security::audit` decides and writes entries,
`search-server` `audit` keeps them). The owner and admins read it from the API (`GET …/audit`)
and in the dashboard (Settings → Audit log: a table filtered by time, event and who did it,
newest first). It holds what came over the cluster's endpoint and what people did to the cluster
through roll.

- **What it records by default:** failed logins, access denials, `run_as` denials and security
  configuration changes: users (put, delete, password, enable, disable), roles, role mappings,
  API keys (create, grant, update, invalidate, also through `…/keys`), application privileges,
  service tokens, and OpenSearch Security's configuration documents. Granted access and
  successful logins only when the cluster asks: one entry per request.
- **Elasticsearch-flavor clusters** use Elasticsearch's event names (`authentication_failed`,
  `anonymous_access_denied`, `access_denied`, `run_as_denied`, `security_config_change`,
  `access_granted`, `authentication_success`) and entry fields (`event.type`, `event.action`,
  `user.name`, `user.realm`, `user.roles`, `user.run_as.name`, `apikey.id`, `origin.type`,
  `origin.address`, `url.path`, `request.method`, `request.id`, `action`, `request.name`,
  `indices`; a change's `put`/`delete`/`change`/`create`/`invalidate` object), checked against
  Elasticsearch 9.5.5. `xpack.security.audit.enabled` and
  `xpack.security.audit.logfile.events.include`/`exclude` are dynamic cluster settings, as on
  9.5.5 (event names checked: `invalid event name specified [x]`). roll's defaults differ:
  enabled, and the include list without `access_granted` and `run_as_granted`.
- **OpenSearch-flavor clusters** use OpenSearch Security's categories (`FAILED_LOGIN`,
  `MISSING_PRIVILEGES`, `COMPLIANCE_INTERNAL_CONFIG_WRITE` and `_READ`, `INDEX_EVENT`,
  `GRANTED_PRIVILEGES`, `AUTHENTICATED`) and `audit_*` fields (format version 4), and the stored
  `_plugins/_security/api/audit` config decides: `enabled`, `enable_rest`, `enable_transport`, the
  disabled categories (by default `AUTHENTICATED` and `GRANTED_PRIVILEGES`), `ignore_users`,
  `ignore_requests`, and compliance's `internal_config` with its ignored users.
- **Never in an entry:** a password, API key, token, `Authorization` or other header, query
  string or request body. A failed login names the user only when Basic credentials gave one.
  Changes are built field by field (a user's `has_password`, a grant's `has_password`), never by
  copying the body. OpenSearch's `log_request_body`, `write_log_diffs` and headers are accepted
  and never acted on. `the_audit_log_names_who_did_what_through_roll` does the same for a console request's
  query string and body and a new key's secret. `control.rs` `the_audit_log_records_what_matters_for_security` looks for every credential and
  marker of its requests in the answered and the stored entries.
- **Storage:** object storage next to the cluster's data
  (`search/c/<cluster>/audit/<first ms>-<last ms>-<token>.ndjson.zst`). A node batches a
  cluster's entries in memory for 5 s and writes them as one object, so a burst costs one write
  and a cluster nothing happens to costs nothing: no object, no timer (the flusher runs only while
  entries wait), and a read never wakes the cluster. The catalog was the other choice; it would
  put every failed login of every tenant into the shared Postgres of a fleet, while object
  storage is where a cluster's data already lives, scales with the cluster, and goes with it.
  Entries past `--search-audit-retention-days` are left out of reads and their objects deleted
  when the cluster's log is next written (at most every 10 minutes), as are the oldest past
  `--search-audit-max-mb`. Keys carry their time range, so a read fetches only the objects that
  overlap it, newest first, and stops once older ones can't make the page. A cluster's owner node
  records and writes its entries (requests run there; keys are unique per write, so nodes never
  overwrite each other); the owner flushes what waits before a read. A deleted cluster's entries
  go with its storage: kept with it for the deletion window and back with a restore
  (`Store::move_audit`), gone with its purge; a new cluster of the same name starts with none,
  and so does a branch (each then gets its `cluster.create`). A node
  without object storage keeps them in memory within the same window and size.
- **Who reached it:** `origin.address` (`audit_request_remote_address`) is the client address the
  cluster's IP allowlist checks (architecture.md, "Client addresses and IP allowlists"): the
  connection's peer, the PROXY header's source, a trusted proxy's header, and on a fleet the
  address the node a client reached decided (`cluster::origin_of`), without a port. The node sets
  it and drops any copy a client sends. A request roll's control plane makes for somebody carries
  the address they reached roll at (below); roll's own work carries none.
- **What people do through roll** (`search-control` `audit`). Every `/v1/search/clusters/{id}/…`
  route that changes something writes an entry once it has answered, so after whatever it
  committed: event `roll_control` (OpenSearch-flavor: category `ROLL_CONTROL`), which no setting
  of the cluster turns off. A failed attempt is an entry too (`failure`); one from somebody who
  may not see the cluster isn't (they get its 404 first).
  - *Who:* `user.name` (`audit_request_effective_user`) is roll's id of the signed-in person
    (`usr_…`, with their handle in `user.full_name` / `audit_roll_actor_name`, and the token's id
    in `roll.token` / `audit_roll_token` when a token of theirs made the request), of the
    operator's token (`tok_…`), `operator` (the admin token, an open daemon) or `roll` (roll's
    own work: a link's key, a job, any call in process that came with nobody's address). The
    realm is `roll`. Every such entry also has `actor` beside `event`, which `?actor=` filters by.
  - *From where:* `origin.address` (`audit_request_remote_address`) is the address rolld's gate
    decided (`roll_auth::ClientIp`: the peer, or a trusted proxy's header), carried signed to the
    cluster's owner on a fleet.
  - *What:* `event.action` (`audit_request_privilege`) names the action, `url.path` and
    `request.method` the route's pattern (`/v1/search/clusters/{id}/keys/{key}`, never the path),
    `event.outcome` (`audit_roll_outcome`) `success`, `failure` or `refused`,
    `http.response.status_code` (`audit_rest_response_status`) the answer's status, and
    `roll.detail` (`audit_roll_detail`) what it was about by name: the route's own parameters
    (`{"index": "logs"}`, `{"key": "<key id>"}`), the settings a `PATCH` named, the allowlist as
    it is now kept, a branch's id, a console request's method, path and the status the cluster
    answered (`{"method": "DELETE", "path": "/logs", "answered": 200}`, as the cluster's own
    entries name a request: never its query string or body).
  - *The actions:* `cluster.create` (in the new cluster's own log), `cluster.settings.set`,
    `cluster.allowlist.set` (a `PATCH` that sets both writes both), `cluster.delete`,
    `cluster.restore`, `cluster.branch.create`, `cluster.reset`, `cluster.unload`,
    `cluster.password.rotate`, `cluster.key.create`/`.delete`,
    `cluster.browser_key.create`/`.revoke`/`.rotate`/`.copy`/`.prune`,
    `cluster.remote.link`/`.unlink`, `cluster.alert.create`/`.delete`/`.test`,
    `cluster.site_verification.start`/`.delete`/`.check`, `cluster.console.request`,
    `cluster.repository.put`, `cluster.connector.stream_link`, `cluster.migrate.start`, `cluster.index.create`/`.delete`/
    `.mapping.set`/`.settings.set`/`.refresh`/`.bulk`/`.delete_by_query`/`.update_by_query`,
    `cluster.doc.create`/`.put`/`.delete`, `cluster.synonyms.put`/`.delete`/`.rule.put`/
    `.rule.delete`, `cluster.query_rules.put`/`.delete`, `cluster.judgments.put`/`.delete`/
    `.from_clicks`, `cluster.suggestions.rebuild`, `cluster.saved_search.create`/`.update`/
    `.delete`, and `cluster.read` for a refused request that only reads. `audit.rs` `ROUTES` is
    the table; a test fails on a route under a cluster that isn't in it.
  - *A delete's entry* is written to the deleted cluster's kept storage: there for the deletion
    window, back with a restore, gone with its purge (and never written when the node keeps no
    deleted clusters). Every entry is also a line of rolld's own log (`search audit`: cluster id
    and name, action, actor, address, route pattern, outcome, status; never the detail), which is
    what outlives a cluster's data.
  - *roll's own audit log has each one too*: a `source: "product"` row of roll-access
    (`GET /v1/access/audit?source=product&product=search`, and its SIEM sinks), through the gate's
    `roll_auth::Audit`: product `search`, the same action, the cluster's id as the resource, the
    route's pattern, the outcome (a `failure` is status 500, a `refused` is `deny`) and the
    detail. Who did it is the gate's to say there, never search's. `rolld/tests/auth.rs`
    `every_control_plane_route_needs_the_operator_token` reads two back.
- **Requests roll makes for somebody** (the console, the per-index routes, a key made or revoked)
  authenticate as the cluster's owner, and the cluster's own entries of them (a denial, a
  security change, granted access when the cluster records it) name who they were for:
  `user.run_by.name` in realm `roll` (`audit_request_initiating_user`), from that person's
  address, with `actor` beside `event`. roll's own requests (jobs, sampling, links) say `roll`.
- **Refused by the IP allowlist:** at the endpoint, not recorded. The allowlist turns a request
  away before its credentials are read (and without waking a sleeping cluster), as Elastic Cloud's
  traffic filters turn it away at the proxy, where Elasticsearch's audit log never sees it.
  Elasticsearch's own IP filter (`xpack.security.http.filter.*`) would log `connection_denied`;
  roll's allowlist is the traffic filter, and a refused address costs a cluster nothing. Through
  roll it is recorded (`refused`, with who and from where): that caller is signed in and may see
  the cluster, so the entries can't be made from outside.
- **A sleeping cluster:** the node refuses a wrong cluster password without waking it, and records
  the failure as the cluster's filter said when it last unloaded on that node (its defaults if it
  never did there).

## Search analytics

Like Algolia's and Elastic App Search's analytics: per index, the queries people search for, the
ones that find nothing, and how often their results are clicked, so the Relevance tab's synonyms
and query rules can be aimed at real searches. The Relevance tab shows them first ("Search
analytics": totals, searches per hour or day, top queries, no-result queries and low
click-through queries), and each query offers "Synonym" and "Rule", which open the synonym and
query-rule editors prefilled with it (`query, ` as a rule; an `exact` `query_string` criterion).

- **Turning it on.** It's off for every index until the owner turns it on with the index setting
  `index.roll.analytics.enabled: true` (from the Relevance tab, or `PUT /<index>/_settings`). An
  index setting rather than a cluster setting: query text is the tenant's users' data, and an
  owner usually wants it for the one index behind a search box and not for logs or vectors;
  settings already carry per-index switches, follow aliases and data streams' backing indices, and
  are dropped with the index. roll registers it in both dialects with no default, so
  `include_defaults` stays Elasticsearch's.
- **What a search records.** Its text, from the `X-Roll-Search-Query` header when the client sends
  one, else the `q` parameter, else the user's text in the body: the first full-text query
  (`query_string`, `simple_query_string`, `multi_match`, `match` and its phrase forms,
  `combined_fields`, `semantic`, `sparse_vector`, `knn`'s `query_vector_builder` text, OpenSearch's
  `neural`) found through compound queries' scoring clauses (never a filter), then a retriever's
  (`standard`, `rrf`/`linear` and their simplified `query`, `text_similarity_reranker`'s
  `inference_text`, `rule`), then the `knn` section's. The text is lower-cased, its whitespace
  collapsed and cut at 128 characters. With it: whether the search found nothing, its hit count and
  its latency. `_search`, `_msearch` (each item) and search templates record; a search with no
  text (a `term` filter, `match_all`) records nothing.
- **Clicks** are Elasticsearch's own behavioral analytics events:
  `POST _application/analytics/<collection>/event/search_click` with the clicked `document`
  (`index`, `id`) and the `search` it came from (`query`, and `results.items` and `page` when the
  client has them, which give the click's position). The event is still indexed into the
  collection's data stream as Elasticsearch does; a click on an index with analytics on also counts
  toward its query's click-through and average position.
- **Shown and clicked by position**, for judgments from clicks
  ([relevance-experiments.md](relevance-experiments.md), section 1): a search that records counts an
  impression for each of its first 20 hits by 1-based position (`from` included), in the hit's own
  index's bucket (a `search_after` page counts none), and a `search_click` naming a document
  counts on that document's cell at its position (without one, where the hour showed it most),
  only on a cell a search made, in that hour or the one before, and never past its impressions: a
  click alone (a browser key's visitor making ids up) makes no cell and raises no rating. Cells are `(query, document id,
  position) → (impressions, clicks)`, only for queries the bucket's top list holds (a query the list
  evicts takes its cells with it), at most 32 a query (document ids over 512 bytes aren't counted;
  each cell counts its id and 48 bytes toward the 4 MiB between passes).
  The daily ring keeps them for its 100 most searched queries a day; the hourly ring keeps none.
- **Aggregated in place.** Each index keeps one bucket per hour: exact totals and two bounded
  heavy-hitter lists (Space-Saving: 256 queries and 128 no-result queries per hour on the node; a
  query searched more than `searches / 256` times in the hour is always kept). The 60 s metering
  pass hands buckets to the catalog's fixed rings, as metrics are: 168 hourly buckets (7 days,
  100 queries each) and 31 daily ones (30 days, 300 queries each), a row per slot replaced when its
  time comes round. Nothing is ever a log of searches. A cluster holds at most 4 MiB of query text
  between passes; past it, new queries count only in the totals.
- **Cost.** While no index of a cluster has analytics on, a search pays one relaxed atomic load.
  With them on, recording is a mutex and a hash-map update after the search. Measured on a release
  build (`analytics::tests::record_cost` in search-es, 2026-11-18): the recording path alone (the
  text, the clock, the indices, the record) takes 630 ns, 0.47% of a `term` search for 10 hits on a
  10,000-document index through the REST handler (134 µs median); end to end, 12 alternating rounds
  of 5,000 such searches with analytics off and on differ by less than the rounds' own spread
  (medians 134 and 128 µs, rounds 114–141 µs). A sleeping cluster holds nothing in memory, runs no
  timer and writes no rows.
- **Reading it**: `GET /v1/search/clusters/{id}/analytics?index=&range=24h|7d|30d` (all indices
  without `index`). A read for roll-access; a person sees only their own clusters' (404 otherwise).
  The answer adds what the cluster's owner recorded since the last pass. Its `experiments` list
  the A/B tests of the cluster's search applications ([relevance-experiments.md](relevance-experiments.md)):
  `[{application, experiment, baseline, variants: [{name, searches, clicks, conversions, value, ctr, conversion_rate, ctr_interval, conversion_rate_interval, no_hits, no_hit_rate, p95_latency_ms, vs_baseline?: {ctr, conversion_rate}}]}]`,
  each rate's interval its 95% Wilson interval `[low, high]` (null with no trials), each
  comparison `{p_value, state, difference, interval}` with `state` one of `significant`,
  `not_yet_significant` or `not_enough_data`, `difference` the variant's rate minus the
  baseline's and `interval` its 95% interval (Newcombe's, from the two Wilson intervals); counted
  since each started, whatever `range` says. The totals, points and
  query rows also count `roll_conversion` events (`conversions`, `conversion_rate`, `value`).

**Privacy.** No `Authorization` header, credential, API key or document body is ever recorded:
the only header read is `X-Roll-Search-Query`, and only a query's text, counted, is kept. The
position cells add document ids and counts beside the query text, never a user, session or
address: the click event's `user` and `session` are not read for them, so a judgment list built
from clicks (`…/judgments/{name}/_from_clicks`) holds counts per query and document, only for
queries with at least `min_searches` searches (10 by default), and nothing that names a person.
The cells follow the rest exactly (the same opt-in, the same 30 days, deleted with it), and so do
the lists built from them: the metering pass that deletes an index's analytics deletes the lists
built from that index (its name and uuid are in the list's `_meta`), even when analytics are on
again by then, and a list built from clicks expires 30 days after its window ends unless the owner
saves it again as `manual` or `import` (then it's theirs, like any list). The pass deletes an
expired list only where its cluster is loaded; until then every read refuses it (404) and the list
of lists marks it `expired`. `min_searches` is at least 5. This keeps one person's unusual
searches out of a list; it is not an anonymity guarantee (a query searched by five people is still
their text, and a small site's visitors may be few). Query
text is kept only aggregated as above, only while the index has analytics on, and for at most 30
days. Turning it off (or deleting the index, or replacing it with another of the same name)
deletes everything kept for it: reads stop showing it at once, the node drops what it holds, and
the next metering pass deletes the catalog's rows (a node that unloaded the cluster before that
hands the deletion on; one that died is overruled by the next load, which hands on the list of
indices with analytics on and the catalog drops every other index's rows). Deleting a cluster
deletes its analytics with its other rows when it's purged.

## Query suggestions

Autocomplete built from real searches, like Algolia's Query Suggestions and Elastic App Search's
query suggestions: roll turns an index's search analytics into a suggestions index and keeps it
fresh, so a search box's autocomplete needs no suggestion index built and refreshed by hand. The
Relevance tab's "Autocomplete" section turns it on, shows the heaviest suggestions and the last
build, blocks a term in one click and tries a prefix.

- **Turning it on.** Index settings next to `index.roll.analytics.enabled`, so they follow
  templates, aliases and data streams like it does (registered in both dialects with no default,
  so `include_defaults` stays Elasticsearch's). Analytics must be on too: suggestions come only
  from that index's own analytics.

  | setting | default | |
  | --- | --- | --- |
  | `index.roll.suggestions.enabled` | off | |
  | `index.roll.suggestions.min_count` | 5 | searches a query needs in the window |
  | `index.roll.suggestions.min_hits` | 1 | results its searches found on average (0 lets queries that found nothing through) |
  | `index.roll.suggestions.lookback` | `30d` | the window, 1h to the 30 days analytics keep |
  | `index.roll.suggestions.interval` | `1d` | how often it's rebuilt, at least `1h` |
  | `index.roll.suggestions.max` | 1000 | suggestions kept, at most 10,000 |
  | `index.roll.suggestions.block` | | queries never suggested (normalized as analytics keep them) |
  | `index.roll.suggestions.block_prefix` | | prefixes of queries never suggested |
  | `index.roll.suggestions.click_boost` | 1 | how much click-through raises a weight (0 to 100) |

- **Weight**: a query's searches in the window, raised by its click-through once clients report
  clicks (`search_click` events, as for analytics): `searches × (1 + click_boost × ctr)`, ctr at
  most 1. So a query people search less but pick a result for can rank above one they search more
  and abandon. Ties go to the more searched query, then by text
  (`search_es::query_suggestions::plan`).
- **A build** (`crates/search-control/src/suggestions.rs`), on the cluster's owner node: the
  index's analytics over the window (the catalog's hourly ring for windows up to 7 days, the
  daily ring beyond, plus what the node recorded since the last metering pass), at most 20,000
  queries, charged to the cluster's `request` breaker. The suggestions go into a new index
  `<alias>-<ms>` (one shard; a `completion` field `suggest` and a `search_as_you_type` field
  `query`, plus `weight`, `searches` and `clicks`; `_id` is the query). It's refreshed, then one
  `_aliases` call adds the alias to it and removes the previous build, so a reader sees the old
  suggestions or the new, never half of them or none. A build that fails partway deletes what it
  wrote; the alias never moved. When the suggestions come out exactly as the last build's (a
  fingerprint of each suggestion and weight), nothing is written. Builds of one index run one at
  a time.
- **Only its own names.** A build runs on the owner as the system, so what it may touch is fixed
  by construction, never by a setting: the alias is always `<index>-suggestions` (not
  configurable, so an index's settings can't aim a rebuild at another name), and each build is
  marked at creation with `index.roll.suggestions.source` and `source_uuid` (the source's name
  and uuid). They're private settings, as Elasticsearch's downsample marks are: a user's create
  or settings update that names them is refused, so only the build (which creates its index and
  the mark in one cluster state update, in process) can mark an index, and no one can mark an
  index of theirs, or one that already exists, as a build. A
  build refuses, records the error and writes nothing when the alias name is already a concrete
  index, a data stream or a data stream's alias, or an alias over any index without this source's
  mark. Moving the alias removes only indices carrying the mark of this very source index, and
  so does the privacy cleanup below.
- **When.** The catalog (`search_suggestions`) keeps, per index, the settings it was last built
  with, when it's next due, the last build (when, how many, how long, any error) and its 50
  heaviest suggestions. The metering pass builds what's due on the clusters loaded on its node,
  and at once when the settings changed (turning it on, a new block). A sleeping cluster isn't
  loaded to find out: every `job_wake_interval` its due suggestions are worked out from the
  catalog alone, and the cluster is woken (and billed as loaded) only when the build would change
  something; otherwise it's due again an interval on. An idle cluster with nothing new pays
  nothing. A cluster unloading records the settings it leaves with. A branch keeps its parent's
  suggestions index until it is due, then builds from its own analytics.
- **Serving.** Clients query the alias with the APIs they already use: the completion suggester
  (`"suggest": {"s": {"prefix": "sho", "completion": {"field": "suggest"}}}`, weights as
  `_score`), or a `bool_prefix` `multi_match` on `query`, `query._2gram` and `query._3gram`
  (Search UI's and InstantSearch's autocomplete through Searchkit). A browser key (#358) needs
  only `read` on the alias (`<index>-suggestions`), never on the source index.
- **roll API.** `GET /v1/search/clusters/{id}/indices/{index}/suggestions` (a read: settings, last
  build, next due, heaviest suggestions; never wakes the cluster) and `POST
  …/suggestions/rebuild` (a write: builds now and answers with `changed`). Both are about
  `{index}` for roll-access and are MCP tools (`search_suggestions`,
  `search_rebuild_suggestions`).

**Privacy.** Query text is the tenant's users' data. Suggestions only ever come from that index's
own analytics, and a query searched fewer than `min_count` times in the window (default 5) never
becomes a suggestion, so one person's unusual search isn't shown to everyone else; a blocked one
never does either. The suggestions index and the catalog's row hold only what passed. Turning
suggestions off stops rebuilds and leaves the index for the owner to delete. Turning analytics off
(or deleting or replacing the source index) deletes the suggestions too, as it deletes the
analytics: the catalog's row goes with the analytics' rows, and the next metering pass on the
cluster's owner deletes every suggestions index roll built from it (marked at creation with
`index.roll.suggestions.source` and `source_uuid`).

## Health alerts

Rules on a cluster's own health (logs-end-to-end.md, section 3; `crates/search-control/src/alerts.rs`),
like Elastic Cloud's deployment alerts and Amazon OpenSearch Service's CloudWatch alarms on
p99 latency and 5xx and 429 rates. They live in roll's catalog, not in the cluster, so they hold
while it sleeps and nothing through its Elasticsearch API reads or changes them.

- **A rule** is `{name?, metric, op, threshold, window, targets}`:
  - `metric`: `p99_ms` or `p95_ms` (latency over the window, milliseconds), `error_rate` (5xx,
    percent of requests), `throttle_rate` (429s, percent of requests), `request_rate` (requests
    a second), `month_cost_usd` (this UTC month's cost so far, priced as `…/usage` prices it;
    no window), or `spend_cap_pct` (the same as a percentage of the cluster's spend cap, no value
    without one: "Metering and pricing"; no window);
  - `op`: `>`, `>=`, `<` or `<=`; `window`: whole minutes from `1m` to `24h` (`5m`, `2h`);
  - `targets` (1 to 5): `{type: "webhook", url, secret}` (the secret, 16 to 200 characters, is
    the receiver's too, and is never answered), or `{type: "slack" | "discord", install, channel}`:
    a channel of a roll code chat install (docs/code/chatops.md) of the rule maker's own roll code
    owner, never a copied webhook URL.
  - At most 20 rules a cluster.
- **Evaluation.** Every metering pass (60 s), on one node of a fleet (the singleton
  `search-alerts`), over the catalog's minute ring, which every node's pass fills: a window may
  miss up to one pass of another node's newest requests. On one node a window is its whole minutes
  and the current one so far, and `request_rate` is over the seconds that covers (not the window's
  length, which made a 1-minute rule see a few seconds as a whole minute). On a fleet a window is
  complete minutes only, ending a minute before the current one (every node's pass has written
  those), so a rule sees a change 1 to 2 minutes late and never fires on half a minute (a 24h
  window there is the 1,438 minutes the ring still holds). A node that dies loses up to one pass of
  its minutes for good, which can change a 1-minute rule once falsely (a firing `p99_ms` rule reads
  no value, resolves, and fires again a minute later). A window without requests gives latency and
  the error rates no value, which never fires; its request rate is 0 (so `request_rate < 0.1 over
  10m` tells a cluster nobody reaches any more). Answers show each rule's `state` (`ok`, `firing`,
  or `maker_lost` with its `reason`: see "Who it sends as"), `since`, the last `value` and
  `evaluated_at`.
- **Changes are delivered at least once.** `ok` to `firing` (`search.alert.firing`) and back
  (`search.alert.resolved`) are each a compare-and-swap on the rule in one catalog write that also
  queues a delivery per target (search's own outbox, `search_alert_deliveries`: roll code's
  delivery queue is in code's database, so a search state change couldn't promise into it in its
  own transaction). Nothing is sent from a request or from the metering pass: a worker of its
  own, started after each pass and each test send and awaited by neither, claims due rows under a
  token of its own for 2 minutes (well past a send's timeouts), on the database's clock (one
  clock for every node), and records each try only while the row is still its claim. Claims are
  fair between tenants (a person's rule counts toward that person, wherever it is, so a project
  co-member's rules on someone's cluster spend their own share; the operator's and a token's
  rules toward the person the cluster's caps count, its owner or who made it in a project, else
  the cluster): 8 sends at once on a node, a slot claimed again as each send ends or as
  rows are queued, and at most 2 of a tenant's sends in flight on every node together, the
  tenants with the fewest in flight first and among them the one served longest ago (round
  robin), each its oldest first. So one tenant's backlog, or receivers that never answer, holds
  at most its 2 sends however busy the worker is, and another tenant's alert takes a free slot at
  once (modelled with 50 of one person's project clusters of 20 rules × 5 receivers that never
  answer, every rule flipping each pass: a victim's firing is claimed with no wait, against up
  to an hour before). A change still owed when the rule changes again is `superseded`: no longer owed, so not tried again (it may have been tried
  already, or be in flight), and a receiver that was down gets the rule's state, not its
  history. A send whose
  answer was lost (a timeout after the receiver took it, a claim that lapsed mid-send) is tried
  again: receivers dedupe on `x-roll-delivery` and keep the highest `seq` (the rule's change
  number, rising with each change; a test send carries the current one). A rule keeps its newest
  50 finished deliveries; a pending one is never trimmed.
- **Webhooks** are signed as roll code's are: a POST of
  `{event, at, seq, cluster: {id, name}, rule: {id, name, metric, op, threshold, window}, state,
  value, text}` with `x-roll-event`, `x-roll-delivery`, `x-roll-timestamp` and
  `x-roll-signature-256: sha256=<hex HMAC-SHA256(secret, "{timestamp}.{body}")>`. They go through
  `roll_net::PublicOnly` with no redirects and a 10 s timeout: an address that's private, written
  as one (refused when the rule is made: an IP literal, `localhost`, `*.localhost`, with or
  without a trailing dot) or resolved to one (never sent), isn't reached, unless
  the node allows it (`--search-alerts-allow-private`, local development). A 2xx is delivered;
  anything else is tried again after 30 s, tripling to at most 6 h, 8 tries in all. Answers show
  a webhook's origin only (its path may hold a token).
- **Who it sends as.** A rule sends only as far as its maker still may: every send, webhook or
  chat, asks roll-access whether the person who made it may still read the cluster (the
  operator's rules always send), and a chat send whether the install is still theirs. A rule
  made with an operator's scoped token sends only while roll-access would honour the token (the
  gate's own test, `Access::standing`: not revoked, expired, idle past `max_idle_days` or of a
  client the policy no longer allows) and it may still read the cluster, and uses no one's chat
  install. Every pass asks too: a rule whose maker may no longer read the cluster isn't evaluated
  (a pass that finds so only skips it; two in a row, and it stops: a lookup that failed reads as
  "may not", and stopping on one would announce its rules' states again when they resume) and
  shows `state: maker_lost` with its `reason` (a rule made with a token that expires stops
  when it does, saying so), and starts again if they may again, saying it fires again if it
  still does (what it owed while stopped was never sent); a send it still owed records why and
  sends nothing. A pass asks once per maker and cluster.
- **Chat** posts one line through roll code's install, as roll secrets' notices do, saying when
    its state began (`firing at 2026-11-29 09:41 UTC`): chat has no `seq`, so a line that arrives
    late reads as the older one. A Discord
  channel must be in the install's own guild: roll code's shared helper checks it (roll
  secrets' change to `post_access_notice`).
- **Test sends** are a person's click, not a way to post in a loop: one a rule every 30 s, and
  none while the rule has 20 deliveries pending (429).
- **Routes** (rows in the table above): `GET …/alerts`, `POST …/alerts` (201), `GET` and
  `DELETE …/alerts/{rule}`, `POST …/alerts/{rule}/test` (202: a test delivery queued per target,
  `search.alert.test`) and `GET …/alerts/{rule}/deliveries` (the newest 50: `{id, target, event,
  status: pending | delivered | failed | superseded, attempts, next_at, last_status, last_error,
  created_at, delivered_at}`). `roll search alerts list|create|delete|test|deliveries`, the MCP tools
  `search_list_alerts`, `search_get_alert`, `search_delete_alert`, `search_test_alert` and
  `search_alert_deliveries` (making one sets a secret: no tool), and the Performance tab (each
  rule's state beside its chart, every rule with a test send) use them.

## Metering and pricing

Every 60 s the control plane accounts each loaded cluster's loaded time exactly (load and unload
come from the node's lifecycle hooks; an unload accounts the remainder, rounded up to a second),
its requests (every request the node admitted for it: clients', the console's and the per-index
routes') and its resident size, measured from the engine: the heap its shards hold (segments still in
memory, readers' heap and caches, indexing buffers, the version map) plus 16 MiB for the cluster
itself. Size is measured at every tick and as the cluster unloads, and each interval is billed at
the larger of the measurements at its two ends. While a cluster is loaded with every index open,
its document count is the engine's (unflushed writes included); otherwise it comes from the
commit points. Both count Lucene documents (nested ones included), as `_stats` does, so the figure
doesn't jump when the cluster unloads. Stored bytes are re-read from the cluster's commit points after every load and
unload and every 10 minutes while loaded, with what its history window and snapshots keep beyond
them (`kept_bytes`, [Backups and history](#backups-and-history)), billed with them; storage
accrues from a change log, so a sleeping
cluster adds no rows. A deleted cluster kept for restoring keeps its last size in the log, so its
storage is billed until it is purged, when its rows go. Inference on the node's embedding pool
(the E5 endpoint, `semantic_text` with it) is billed by the CPU it took: each job's thread CPU
time is measured on its worker and handed to the meter with the requests
(`inference_cpu_seconds`, priced per vCPU-hour as `usd_per_vcpu_hour`), to the cluster whose
request runs it: a linked cluster's cross-cluster query that embeds on this cluster, or a
browser key's search, is billed here (the browser keys of #358 will cap inference per request).
Provider tokens of completions and chat answers are metered beside them, not priced (the provider
bills them): `input_tokens` and `output_tokens`, the provider's own figures when its answer carries
them, else roll's estimate (rag.md, "Metering"), taken each pass like requests, also from clusters
unloaded in between. Prices are AWS list prices in `crates/search-control/src/pricing.rs`, each
with its source: roll's own cost, shown as "AWS cost estimate". The price customers pay isn't set
here.

**Request CPU.** A request is billed by the CPU it took, so a 60-second ES|QL query costs its
minute of a vCPU and a ping almost nothing (`request_cpu_seconds`, `cost.request_cpu_usd`, at
`usd_per_vcpu_hour`). The node charges a request's thread CPU time (`CLOCK_THREAD_CPUTIME_ID`) on
every thread it runs on to its cluster (`search_index::cpu`): each poll of its future from admission
to its answer being durable (a search's `block_in_place` included), the blocking thread a search
runs on, the search pool's segment slices, and a refresh's buffer writes. Regions nest without
counting a nanosecond twice, so a request that calls another cluster in process charges each its
own share; so does work a request hands to a task of its own and doesn't wait for (a by-query
run with `wait_for_completion=false`, a snapshot restore, a relevance experiment), the thread
that deeply nested input continues on, and the blocking thread an OTLP request is decoded on. Not counted: background merges and flushes, scheduled
jobs (watches, transforms, ILM, connector syncs), the embedding pool (billed as inference), a
streamed answer's body after the first byte, a script's compile thread, and gzip of a request or an
answer (bounded by the body limit, `max_body_mb`, and the answer's size). The meter keeps a
counter per cluster instance (one `Arc<AtomicU64>`) and nothing per request; the cost is two reads
of the thread clock per poll or pool job. A small flat part per request remains,
`usd_per_million_requests`, for what the measurement doesn't see (TLS, reading and parsing the
request, authentication and admission, writing the answer, the front proxy):
`UNMEASURED_CPU_SECONDS_PER_REQUEST`, 100 µs of a vCPU each (about $0.001 a million). It was
measured on `search-dev` (release, one keep-alive connection, 10,000 requests a round, 2026-12-01;
`SIGUSR1` makes it log the requests and the CPU charged to them since the last one): the process's
CPU less what was charged was 53-75 µs for `GET /` (of 74-87 µs) and 133-151 µs for a `term`
search on 10,000 documents (of 356-376 µs, 205-228 charged). Requests used to be billed flat at
$0.005 a million (2,000 small requests a vCPU-second, 500 µs each): a cheap request now costs
less than that, a heavy one what it used.

What measuring costs: two reads of the thread's CPU clock per region (a poll, a blocking section, a
pool slice), about 0.22 µs each on this server (a system call: the thread clock has no vDSO path).
Counted with `perf stat` over 5,000 requests, three alternating rounds before and after (the same
build settings): `GET /` makes 2 of those calls (one region) and a `term` search 8 (four); user
instructions per request don't move (70.1k-76.1k before, 70.3k-70.4k after for `GET /`;
561.6k-566.1k before, 562.9k-564.0k after for the search), and the kernel's grow by about the
calls (some 13k instructions for the search's eight). That is about 0.45 µs of a ping's 75 µs and
1.8 µs of a search's 340 µs, about 0.5%. The server's CPU time per request (three rounds of 10,000,
from `/proc`) read 73-78 µs against 74-87 µs for `GET /` and 318-361 µs against 356-376 µs for the
search: inside each side's own spread, on a server under other builds' load.

**Usage across clusters.** `GET /v1/search/usage?days=30` (`roll search usage`, the MCP tool
`search_usage_all`, the Search page's usage panel) sums the clusters the caller reaches (a person's own and their projects' as
roll-access decides; every cluster for the operator) and lists each one's usage, cost, this month
so far (`month_usd`) and spend cap. Deleted clusters count for as long as their usage is in the
window (`deleted_at`; `purged` once their storage is gone): a cluster's usage is never dropped
when it's deleted or purged, and who it was for is kept (`search_purged`). A scoped token's answer
has no `total` (the gate narrows `clusters` to what it reaches after the answer is built, so the
sums would count what it may not see): sum the rows.

**Spend cap** (`crates/search-control/src/spend.rs`; off by default). `PATCH …/{id}
{"spend_cap_usd": 25}` sets the most a cluster's UTC month may cost (`null` removes it; `roll search
clusters set app --spend-cap 25`, the Usage tab); each change is a `spend_cap.set` event in roll's
audit log, with who made it and the cap before and after. The metering pass of the node that owns a
capped cluster (it's loaded there, or asleep and placed there) compares its month so far with its
cap after recording the pass's usage: one row of a monthly rollup (`search_usage_months`, kept
with every interval) and its storage changes, not a month of minutes (in the month the rollup
started, which older nodes of a rolling upgrade don't write, the month is summed from every
interval instead). A cluster whose recorded node isn't live any more is judged by the node it's
placed on. At the cap:

- **Refused** with 429 `es_rejected_execution_exception`, `reason_code: spend_cap`, a reason
  naming the cap and how to raise it, by the node before the cluster wakes: every request of its
  clients and of linked clusters, and every request of roll's own that is billable work (anything
  but a delete or a read on the list of those that run nothing the caller sizes: `GET /`, `_cat`
  but `_cat/count`, documents by id, indices' metadata, settings, mappings, templates and stats,
  cluster health, state and settings, nodes, tasks, security reads, snapshots, synonyms, query
  rulesets, pipelines, lifecycle policies; so a GET that runs a search, executes a script,
  simulates a pipeline or analyzes text is billable): the console and the per-index routes,
  migrations and copies
  (refused before they start; one under way stops at its next write), query suggestions (neither
  built nor woken for), judgment lists built from clicks.
- **Exempt**: the control plane's reads on that list (the cluster, its indices, mappings,
  settings, usage, metrics; one may wake it, billed as memory until it sleeps again), deletes
  (they only lower what it stores), and managing it (keys and browser keys, roles, users,
  settings, remotes, repositories), the cap included.
- **Stopped**: its running tasks (a by-query run or a restore in the background) are cancelled and
  it unloads, always-on or not, so its own scheduled jobs (watches, transforms, ILM, connector
  syncs) stop with it; nothing wakes it for its jobs, or loads it as always-on, until the cap lifts.
  While it's up at its cap (an exempt read above, or roll's own reseal after a key rotation) its
  job scheduler is held: what came due starts when the cap lifts, not before.
- A credential only a loaded cluster could check is checked, while it sleeps, against the
  cluster's own API keys as the node that unloaded it at the cap kept them (their records with
  each secret's hash, from the unload until it loads again: keys change only while it's loaded;
  dropped when it's deleted or handed to another node, and checked only against the same
  cluster's id, so a name taken again after a delete never meets the old cluster's keys):
  one of its valid keys gets the 429 with the cap's reason. Anything else (a wrong key, a native
  user's password, a derived key, a token, or a key on a node of a fleet that didn't unload it)
  is answered as for a cluster that doesn't exist (401): no cap, id or amount.
- Storage is kept and keeps accruing: nothing is deleted.

Raising or removing the cap lifts it at once (the `PATCH` compares the new cap with the month so
far); a new month lifts it at the first pass. A month can pass its cap by what one metering
interval (60 s) used before the pass saw it, and storage after; reaching and lifting it in a pass
is logged, not an audit event (no request makes it). A branch of a capped cluster starts with the
cap and a month of its own, so whoever may branch it can keep working on a copy: the cap is per
cluster (a person's across their clusters is still to come). The same shape as [Vercel's spend
management](https://vercel.com/docs/spend-management) with "pause production deployments" (checked
every few minutes, storage still billed) and [Supabase's spend
cap](https://supabase.com/docs/guides/platform/cost-control) (usage past it disallowed until the
next cycle), per cluster and opt-in; alert rules on `spend_cap_pct` (this month's cost as a
percentage of the cap, "Health alerts") warn at 50, 80 and 100%.

Requests the control plane makes for a cluster's own pages (the Indices tab's `_cat/indices`,
key management, suggestions) run through the node like a client's, so their CPU and count are on
the cluster's bill: they're work done for its owner.

**The comparisons** (`Pricing`, each number with its source and the date it was read): Elastic
Cloud Hosted from $99 a month per 120 GB, which is two zones where roll serves a cluster from one
owner node; Elastic Cloud Serverless as its own published examples at its On-demand Search Power
($24 a month for a 2 GB dev project, $190 for 20 GB; its default, Performant, is $27 and $210;
VCU-hours from $0.09 for search to $0.14 for ingest, with search always provisioned), and no bar
past 20 GB; an Amazon OpenSearch Service m7g.medium.search domain with gp3 storage; and OpenSearch
Serverless's NextGen collections, which have no minimum and scale to zero after 10 idle minutes:
1 OCU for the hours roll had the cluster loaded (roll's own idle unload ends sooner, so this
favours NextGen), at $0.24 an OCU-hour, plus hot storage at $0.30 a GB-month. AWS's page gives
both NextGen prices only through its Example 10's arithmetic (608 search OCU-hours for $145.92,
100 GB-months for $30.00). The older always-on comparison (one OCU around the clock) is gone. The always-on
alternatives bill the hours the cluster existed.

Background merges aren't metered: neither their CPU nor the memory they reserve is billed (the
resident size above leaves it out). They are roll's cost. When merges keep up with sustained
indexing they take about a third of the indexing CPU: 105 µs a document against 68 on one merge
thread (docs/benchmarks/search.md, "Merge threads"). What bounds how much of a node one person
drives is the merge budget's fairness rule (architecture.md, "Write path"). Whether merges
should be billed is a pricing decision that is still open.

## Tests

```sh
pnpm test:search              # scripts/test-search.sh: skips itself when nothing changed
scripts/test-search.sh --unit # no Docker
pnpm test:search --docker     # also search-control's suites on Postgres
```

`scripts/test-search.sh` builds and lints every `search-*` crate, `rolld` and `roll-cli`, runs
their tests (the control plane's integration tests in `crates/search-control/tests` drive the
API, the node and an Elasticsearch client over HTTP, and `cluster.rs` two nodes of a fleet: handovers, owner-only jobs across a drain, ES|QL and
migrations across nodes; the fleet of real `rolld` processes is `rolld/tests/fleet_e2e.rs`;
`crates/roll-cli/tests/search.rs` runs the real `roll` binary against an in-process control
plane), the dashboard's console completion and document helpers
(`apps/dashboard/src/lib/search-*.test.ts`, vitest; the cluster's page has its own in
`components/resource/search/*.test.ts(x)`, run by `pnpm --filter dashboard test`), then the YAML REST suites against
`search-dev` for both dialects. A suite passes when its pass count is at least the minimum in
[compatibility.md](compatibility.md), written as

```
<!-- test-search: roll >= 1234 -->
<!-- test-search: roll-os >= 567 -->
```

Raise the minimum whenever the count goes up, so it can't silently go back down. The
differential suite against a real Elasticsearch (`crates/search-server/tests/differential.rs`)
and the client matrix (`tests/search/clients/run.sh`) run when present. CI:
`.github/workflows/search.yml`, triggered from `ci.yml` when search code changes.

On a fleet the catalog is Postgres, not SQLite, and the tests above run on SQLite. `--docker`
runs search-control's suites (its unit tests, `tests/cluster.rs` and `tests/control.rs`) again on
Postgres 18: the script starts a container of its own (`roll-search-test-pg-<pid>`, on 127.0.0.1
only, removed when the run ends, fails or is interrupted) and sets `ROLL_CODE_TEST_DATABASE` for
that run alone; each test makes its own schema. The test binaries are the ones the SQLite run
built, run by the local gates' runner (`scripts/lib/gate.sh`). The Postgres run has a stamp of
its own: it runs when `crates/search-control`, `crates/code-sql` or `crates/roll-keyring` changed
since its last green run, whether or not the rest is due, and with `--unit` too
(`pnpm test:search --unit --docker` is the unit suite and the Postgres run, no compatibility
checks). Run it after touching search-control's SQL, code-sql or roll-keyring: a spend cap that
was never applied on a Postgres catalog reached `main` because nothing ran these suites there
(#2623).

[test-coverage.md](test-coverage.md) maps search's flows to the tests that guard them: every
`/v1/search` route, MCP tool, `roll search` command and dashboard flow, with the gaps.

## Status

Measured on the tree merged with `main` (2026-11-12), on ai-server (a shared 18-core host):

| check | result |
| --- | --- |
| build, `cargo clippy --all-targets -D warnings` (search crates, rolld, roll-cli, roll-workspace, roll-edge) | clean |
| `cargo test`, every search crate + rolld + roll-cli | 1,949 passed, 8 failed, 46 ignored (134 binaries) on the merged tree; every failure fixed since (below) |
| Elasticsearch 9.5.5 YAML REST suite (`test/free` + clients-tests) | **3,810 of 3,905 pass**, 0 fail, 95 skipped; 0 regressions against the baseline |
| OpenSearch 3.9.0 YAML REST suite | **1,455 of 1,506 pass**, 0 fail, 51 skipped |
| OpenSearch SQL plugin's PPL suite | **204 of 204** |
| extended suites (67 module, plugin and x-pack suites, each on its test cluster's settings) | **5,083 of the 5,541 tests that pass on Elasticsearch** (6,349 in all); 46 suites at 100% (EQL 39 of 39, ent-search 371 of 371, ES\|QL 549 of 549, KQL 34 of 34, `otel-data` 68 of 68, SLM 8 of 8, searchable snapshots 13 of 13, transforms 108 of 108, watcher 89 of 89, `watcher-security` 9 of 9), runtime fields 248 of 248, `logsdb` 233 of 234; round 6 passed 3,463. Largest gaps: x-pack `platinum` (1,064 of 1,412: rollup 52 of 52, security 100 of 101), downsampling (58 of 59) |
| differential suite against Elasticsearch 9.5.5 (seed 1, 60 random workloads) | 2,325 of 2,333 steps equal (99.7%); the 8 others are 2 known differences (soft-delete tombstones in phrase-suggester and term statistics), none new or open; 69 replayed fixtures equal |
| client matrix (unmodified official clients in Docker) | **11 of 11**: Python, JavaScript, Java, Go, Ruby and PHP clients, the OpenSearch Python and JavaScript clients, django-elasticsearch-dsl, Laravel Scout, and searchkick's own suite (540 runs, 0 failures) |
| x-pack REST fixtures (`search-es/tests/xpack_fixtures.rs`) | 1,097 of 1,097 steps equal Elasticsearch |
| inference API (`_inference`, against a private Elasticsearch 9.5.5 and a mock of the services) | OpenAI flows, 42 error and update cases and region policies answer the same; `platinum/inference` 22 of 23 (was 1); `inference` suite (the test plugin's services, no Elasticsearch baseline) 161 of 305; `semantic_text` through a mock as a writer with only index privileges |

The failures on the merged tree, all fixed: rolld tests that collided on search's default port;
two tests that depended on timing; three behaviours the uncommitted round-6 work had broken (SQL
`CAST … AS VARCHAR`, ES|QL keys under a field `flattened` in another index, connector key order
after an update, checked against the reference Elasticsearch); a by-query task test that read a
filtered listing; and the auth matrix's probe of storage's nested route (also broken on `main`).

## Next

Ranked. **Parked on 2026-12-20** (the user's wind-down): nothing is in progress and nothing
starts without the user's yes. Work left part-done: the `_index` over a link item below (the
EQL sequence events) is written, never compiled, on branch `fix/search-linked-index-names`
(head 6e18785671, based on #3077 before its last two commits): it needs main merged, a build,
its tests run, mutants, the full gate, a PR naming the answer change, and an independent
review. The last PRs landed were #3069 and #3077 (links), #3058 and #3061 (loopback names,
`_terms_enum` wildcards), and the security fixes #3029 and #3036.

Working order (2026-12-17: what touches security first, then 2026-12-07's order; the product review's gaps,
~/.local/share/roll-review/search/product-review-2026-11-30.md on the watchdog's machine, are folded in):
- the document level security invariant ([dls-invariant.md](dls-invariant.md)) leaves: an
  x-pack family whose name is built at run time, or that reaches the store only through a
  helper, has no decision by name (`invariant::FAMILIES` holds the 80 the source spells
  out) and is decided by the inert prefixes alone; inference endpoints, enrich policies and
  trained models are under the check as records and have no test row (an endpoint's put
  asks its service); documents a restriction's query looks up (a `terms` lookup, an enrich
  index) are data, which it doesn't see; a write-only caller (no
  `read` on the index) is under no restriction and types any field, unrecorded; a reindex,
  a transform or a restore by an operator carries a restricted writer's types into an index
  where a restriction names the field (review 3 of #2796, L2); a document's new field
  costs a restricted writer two field tables (review 2 of #2796, L4); and the check's cost
  with thousands of API keys that reach the index: about 3 ms on a 60-field index with
  2,000 such keys and 30 ms on a 2,000-field one, every check (each key is asked whether
  it reads the index), and about 10 ms more at the first check after a key was made or
  changed (each record is compared with the one read before; the family before is freed
  on another thread now, which took 7 to 10 ms off that check and costs a check starting
  right behind it 1 to 3 ms); a role's change costs about 1 ms more. What is left is the
  comparison itself, and the copy of the whole family that every key's write makes;
- where the read side answers less than its reference (reviews 6 and 7 of #2796, L3 and L2;
  each was run against Elasticsearch 9.5.5 or OpenSearch 3.9.0, none reads more):
  - a point in time someone else opened is searched under the searcher's own roles on both
    dialects, but another's close of it still closes nothing (both references let anyone
    close one);
  - an enrich policy made by a reader under a role query is a 403 (the invariant);
  - on the OpenSearch dialect a masked string field answers its hash wherever its value is
    read; what is left unmapped there (compatibility.md lists it): a `collapse` and a
    highlight on a masked field, an alias of one, and `_plugins/_sql`, which roll doesn't
    serve. A masked field's values are read from `_source` a document at a time: an
    aggregation or a sort on one over a large index is slow, and wasn't measured;
  - over a linked remote, each run on two linked Elasticsearch 9.5.5 nodes: an EQL sequence answers its
    sequences with each event `"missing": true`, where Elasticsearch answers the events
    with their `_id` and `_index` (`far:items`), because `_index` over a link matches the
    bare name here and `alias:index` there; a superuser's `_rank_eval` over a link is to
    confirm (searched and rated by the index's own name over a loopback); and a mixed local
    and remote `terms` aggregation on a field that is text locally is a 400 on both in
    process over a fake link, to confirm on real links. `_search/template`, `_count`,
    `_terms_enum` and `_mvt` cross a link now (compatibility.md); `_graph/explore` doesn't.
    An exclusion of a whole link that nothing before it named (`items,-far:*`) is a 403 with
    no index named on 9.5.5 for a search and a tile too, the superuser's included, where
    roll searches the local part (`_terms_enum` answers as 9.5.5 does);
  - a `geo_point` written as an object (`{"lat": 1, "lon": 1}`) that field level security
    grants by its own name (`loc`) is missing from `_source` and `fields` for that reader,
    on the local index and over a link alike, where 9.5.5 shows it (the grant doesn't reach
    `loc.lat`): less than Elasticsearch, never more, and a vector tile on that field shows
    such a reader no hits;
  - search-server's `an_idle_node_runs_nothing` counts unloads against a 100 ms idle timer
    and fails under load (3 unloads where it expects 2, seen at load 87): a count that
    tolerates timing, or a paused clock;
  - over a loopback remote (the cluster naming itself) a reader with no privilege on the
    index is refused as on the local name (a 403, or `Unknown index` from SQL and ES|QL),
    where Elasticsearch answers 200 with the remote skipped; and `_resolve/cluster` over a
    loopback wasn't compared with 9.5.5. Everything else that reads one answers as 9.5.5
    does (compatibility.md);
  - SQL takes no date math in a local table name: `SELECT … FROM "<items>"` is a 404, where
    9.5.5 resolves it (through a loopback, `"loop:<items>"` does resolve);
  - what a masked field costs (review 3021-r1, L4): `FieldTable::masked_names` walks the
    mapping once a shard when a search's scope is built and once a hit where a fetch has no
    scope, and every aggregation by a reader with masks rebuilds its restricted table a
    target; the names are worth computing once a table;
  - Smile is answered (`format=smile`, `Accept: application/smile`) but not read: a Smile
    request body is a 400 (JSON, YAML and CBOR are read), and an answer's floats are all
    8-byte doubles, where Elasticsearch writes a score in 5 (the same number to a reader);
  - a query's lookups in a search over a linked remote are read on the coordinating
    cluster on the Elasticsearch dialect only (review 7, L1): the OpenSearch dialect still
    sends them as written, an ES|QL request's `filter` and a field caps `index_filter`
    were not looked at, and `more_like_this` documents are the remote's, as on 9.5.5;
- a `data` key narrowed with `indices` still holds cluster `monitor`, so it reads cluster-wide
  status beyond its indices: every index's name and mapping in the cluster state, the task list
  and, since #2657, any stored async result's status (times, shard counts, an HTTP status; it
  needs the id). To decide: a narrowed key without `monitor` (which clients then break), or a
  narrower privilege of roll's own (review 1 of #2657);
- what the async-status and privilege parity passes found on Elasticsearch 9.5.5 and left
  (compatibility.md lists each): an async search whose body doesn't parse is stored as a
  failure with an id where Elasticsearch answers the 400 alone; an OpenSearch-flavor role's
  index names and field patterns still read `?` as a character, where the plugin reads one
  character (to check on OpenSearch 3.9); a role's `run_as` names and application resources are
  `*` alone on roll (never more than Elasticsearch grants: neither has an exception); a write a
  pipeline moves is authorized there only where it lands, and on roll at the index it named as well
  (stricter); a reindex's source also needs `indices:data/read/open_point_in_time` there, and
  on roll the search alone; a named privilege held through several raw action names is held
  there in `_has_privileges` and not on roll; a pattern too complex to build is refused there
  at the role's put (500), and on roll `_has_privileges` answers 400 past its budget; opening
  a SQL query is authorized as the ES|QL query it compiles to, not by `indices:data/read/sql`
  and the search of its indices as its cursor's pages are (the same for `read`, different for
  a role of raw action names); a stored result's owner (`security::resource_owner`) is one for
  every caller of roll's own scoped routes, as a scroll's was (scopes that submit async
  searches would read each other's by id); the automata of a query's include and exclude
  regular expressions are still intersected whole (`Dfa::intersection` and its
  `universal_states`: bounded by the query's 400,000 states, slow on a long chain);
- a by-query that answers 403 for its `refresh` has written by then (review 1 of #2757; not
  compared with Elasticsearch);
- **what the size ceiling's scale runs found** (gap 5; [benchmarks, "The scale runs"](../benchmarks/search.md#the-scale-runs-2026-12-07)):
  - BP on the largest merges of a small node: BP's forward index is now built in two passes
    over the postings, 4 bytes a posting instead of 10 in the reservation (#2169), so with a
    4 GiB node budget BP fits merges of about 4.1M access-log documents in the 448 MiB a large
    merge may reserve, where it fitted about 2M. Those merges now pay BP's price (about twice
    the merge time); with BP the largest merge's filters and term queries are 15–20% faster,
    and a date histogram over every document is 5% slower ([benchmarks, "BP's forward index at
    half the cost"](../benchmarks/search.md#bps-forward-index-at-half-the-cost)). Left: a
    natural merge past that is still written in merge order. Keeping the forward index on
    disk, as Lucene's `BPIndexReorderer` does, would lift the limit, at the cost of reading
    the index back on every iteration;
  - a cluster on the fleet ran one write at a time, so one tenant alone indexed 47,000 docs/s
    with half the node idle. Decided: writes are work-conserving. A cluster's write pool runs
    all but one of the node's write slots (`cores / 2` in all, two at least, granted round-robin
    by cluster), merges and buffer conversions run at nice 10, and a shard whose merges fall
    behind takes one writer at a time (Elasticsearch's indexing throttle). Measured on 8
    threads: a tenant alone indexes 73,000-92,000 docs/s (55,000-66,000 before), its own top-10
    takes 11-15 ms at p50 (6-7 before), its neighbours' 7-10 ms at p50 and 22-44 at p99 (5-5.5
    and 16-18), and four tenants writing stay within 0.6% of one another with probe latency no
    worse ([benchmarks, "Writes on idle CPU"](../benchmarks/search.md#writes-on-idle-cpu-2026-12-09)).
    On the fleet's 2-vCPU nodes the share is 2 and a cluster's 1, as before: a tenant alone
    there still writes one at a time. Writes (and searches) that wait on a remote service (an
    inference endpoint, up to 120 s) hold no slot while they wait, so tenants with slow
    endpoints of their own hold none another tenant needs
    ([architecture, "Waits on remote services hold no slot"](architecture.md)). A request's CPU
    is metered; the merges, conversions and refreshes it causes aren't (below). The throttle
    shows in `_stats` and `_nodes/stats` as in Elasticsearch 9.5.5 (`indexing.is_throttled`,
    and `throttle_time_in_millis` as the time it has been on). On a flood whose merges starve
    (one merge thread) it came on after 19-20 s and stayed on for 34-37 s of the 60, with
    writes at most 30% slower for it meanwhile and the segment count held at 77-118 ([benchmarks, "The
    indexing throttle on a starved shard"](../benchmarks/search.md#the-indexing-throttle-on-a-starved-shard-2026-12-13)).
    Left:
    - what keeps the last 0.3-1.3 threads idle in the flood (the clients or the one shard);
  - the runs on S3 (the cold start at 4–10 GiB, the takeover download) wait for S3 credentials
    on the benchmark host (`ROLL_E2E_S3_BUCKET`); a local MinIO doesn't stand in for them;
- every write whose client disconnects completes, as in Elasticsearch (`_bulk` in #2525, every
  other write after it; compatibility.md lists the rules;
  `fairness.rs::a_dropped_bulk_completes_and_gives_everything_back`,
  `::a_dropped_doc_write_completes_and_gives_everything_back`);
- while an async results save runs (the first, which creates `.async-search`, holds a cluster-state
  save), every request on the cluster waits for it, also those that noted no change (review 2 of
  #2574, L1). Letting those skip needs a per-request mark (a generation counter). The risk to
  weigh: a request that reads a just-finished async result (`GET _async_search/{id}`) during
  another request's save would answer before that result is stored, so a crash would lose a
  result the client saw (Elasticsearch stores a finished result before it serves it);
- differences from Elasticsearch 9.5.5 the pass-through fixture ran into
  (`passthrough_runtime_name.json` asks around them): a hit's `fields` lists runtime fields
  after the mapped ones, and a field before its multi-field when a pattern reaches both, where
  Elasticsearch orders them all as one map; and `_query` and `_sql` with `format=txt` answer
  `text/plain; charset=UTF-8`, Elasticsearch `text/plain`;
- what roll streams into search (#2063, gap 11) leaves: grants narrowed to one topic once roll
  streams names topics as resources; reads metered to the stream's owner (waking a sleeping
  cluster, the `search_link_stream` tool and the fleet and rolld tests are built);
- what a cluster's metrics, slow logs and audit to the outside (#1954, #1972, #2044, gap 14)
  leave: apps' `otlp` drains onto `roll-otlp` (roll apps'); billing an export's CPU and egress
  (waits for the user's call on background CPU). Up to 4 collectors per cluster, and a URL used
  as is per signal with its own headers, are built (#2177), and so is OTLP's protobuf encoding
  per target (`encoding: protobuf`, #2664), which Datadog's agentless logs intake needs. Left:
  - a live send to Datadog's logs intake: the guide's steps follow Datadog's documents, and
    roll's protobuf is checked against the official OTLP definitions, not against Datadog;
  - sharing batches between targets: each builds and encodes its own, and reads each audit
    object, from its own cursors (a per-pass cache by stream, cursor and size, and of audit
    objects by key, would make four targets in step cost one);
- the [test-coverage.md](test-coverage.md) map's dashboard gaps, and a browser-level run of the
  search pages against a real rolld, as `scripts/agents-e2e.mjs` does for the agents (gap 10);
- item 37 (Elasticsearch 9.6; [compatibility.md](compatibility.md#version-policy)): when 9.6.0
  ships, compare its suite, then move the target (Kibana 9.6 waits on it), then ES|QL
  federation over S3, slices and the `dense_vector` query;
- region, uptime and a status page (gap 12: mostly not code; a region field is M);
- single sign-on's next slices: OIDC (the browser flow, for Kibana and Dashboards) and SAML;
- item 16 (cold start at size): the lazy-sections build rerun under one load before deciding;
- the fleet front's HTTP/2 limits (#1514's LOW-1) and the audit follow-ups in item 36: #1656 is
  closed and parked (2026-12-07), its branch `fix/search-h2-limits-audit` kept: finishing it
  needs a new agent, which waits for the user's OK; reopen it then (its head is from 12-03 and
  needs a fresh merge of main);
- what cost that follows use (#1604) leaves: the price and any free tier (the user's call),
  whether merge CPU is billed (the user's call; with buffer conversions and refreshes, also
  unmetered, it's 52-61% of the node's CPU while one tenant floods it since writes are
  work-conserving: [benchmarks, "Writes on idle CPU"](../benchmarks/search.md#writes-on-idle-cpu-2026-12-09)),
  a cap per person across their clusters;
- what the actions (#1619) leave: health alerts' PagerDuty and email targets, `roll://`
  references for the accounts' secrets through roll's API, `http` and `reporting` email
  attachments, Jira actions, SNS channels and SES accounts;
- what the reseal after a key rotation leaves ([architecture, "Key rotation"](architecture.md#key-rotation)):
  - deleted clusters kept for restoring are resealed only once restored, so they hold `resealed`
    back from `all` for up to the deleted-retention window. Resealing their saved state without
    restoring them needs a claim like restore's and purge's;
  - a restore into a loaded always-on cluster (`include_global_state`) drops its reseal records,
    so old-key values it brings back are resealed;
  - crawler site verification tokens checked under the previous key too while it's set, so a
    rotation doesn't unverify sites until their new tokens are published;
  - nothing shows which clusters wait for room: one larger than its node ever has free keeps
    `clusters.pending` above 0 until something loads it (any read of it does), and neither the
    answer nor the log says why. A `clusters.waiting_for_room` count in `GET /v1/search`'s
    `reseal`, or a log line an hour per cluster;
- the review LOWs left open: #1299's L-3 and L-8, #1354's H2, a pattern in
  `ignore_index_settings` dropping the shard count on a snapshot Elasticsearch wrote, #1551's
  LOW-5 (a drop recorded in the index's metadata), #1632's mapping cache rebuilt on every state
  change, and clusters an older roll gave hidden `.kibana*` indices (compatibility.md's OSD
  section has the one-line fix; roll can't tell which it hid itself).

Landed 2026-12-08: searches first on the search pool (#1888's leftover; benchmarks, "Searches
first on the pool"): with `_bulk` at full speed a 4-shard search's helper jobs waited 11–17 ms
behind its work there in arrival order (`ROLL_PERF_POOL_FIFO`), now 3.7–5.0 ms, and the probe's
p90 fell from 59–72 to 42 ms; with 8–16 searchers keeping the node busy they run 14–29% more
searches a second, and indexing gives up 5–17% of its docs/s to them at the same CPU. Bulk
preparation didn't get a pool of its own: held to one thread per core in total, it would cap
indexing when nobody searches. The pool's queue time is counted by kind (`search-dev
--stats-file`).

Landed 2026-12-07: a large merge no longer stops small ones (an eighth of the merge memory kept
for small merges, natural merges planned to fit the rest; at 34,000 docs/s, 13–41 segments where
the stall reached 305, benchmarks "Small merges beside a large one"); the size ceiling's runs
with several shards and tenants and #1677's rerun on its final version (benchmarks, "The scale
runs"; `search-dev --tenants`).

Landed 2026-12-05 to 07: searches ahead of bulk work (#1888, gap 5: scheduled refreshes on
threads of their own, `_bulk` off the reactor, writes holding at most half the node's slots; a
top-10 match at 20,000 docs/s, p99 392 → 34 ms); rolld's loopback exemption gone from search's
allowlist (#1906); an app's Logs link reading its drains' cluster and stream (#1881);
dashboard flow tests, a search coverage map and Restore to a moment's test and fix (#1944,
#1955, gap 10); the cluster page's tabs grouped by job (#1949, #1964, gap 15); a version
policy, measured against the 9.6 branch (#1973, gap 13); a cluster's metrics as a Prometheus
scrape, pushed over OTLP through a shared `roll-otlp` to up to four collectors (metrics and logs
to URLs of their own where an intake needs it), and both in the dashboard and
`roll search export` (#1954, #1972, #2044, gap 14); roll streams into search through a
`roll_stream` connector (#2063, gap 11).

Landed 2026-12-03 to 05: the reset's follow-ups (#1642, #1724: the fleet's history window kept
by every node, read before the config moves); cost that follows use (#1604, gap 1: CPU metered
per request, usage across clusters, an opt-in spend cap); email, Slack and PagerDuty actions
(#1619, gap 7); cross-cluster replication slice 1b (#1607, #1706: resume, stats, metadata sync);
single sign-on slice 1, the JWT realm (#1632, gap 6); node memory from the cgroup, judgment
lists by index, visible joiners in chat (#1664); app search with no designed mapping (#1683, gap
8); persistent shards merging on more than one thread under a fair node budget (#1677, gap 5);
Discover's live tail and export, and an app's logs one click away (#1821, #1860, gap 9); a
search during another search's refresh waits for it (#1846); ES|QL's `JSON_EXTRACT` and
OpenSearch Dashboards' multitenancy (#1659, after four reviews: tenants enforced on resolved
names, no template on the dashboards family, private tenant indices behind no alias).

Landed 2026-12-01 and 02: an undo in place and backups by default (#1559, gap 3: `reset --at`
inside the history actually kept, the pre-reset state kept as an undo copy, history per cluster,
daily `found-snapshots` backups for every new cluster); the tools teams already have (#1576 and
#1625, gap 4: Kibana 9.5.5, OpenSearch Dashboards 3.9, Grafana, Filebeat, Logstash, Fluent Bit and
Vector run against roll in a tested matrix, and a view list is authorized name by name); the size
ceiling measured (#1639, gap 5); roll-oidc's shared-issuer rule taking every spelling that verifies
(#1650: a trailing slash, Google's scheme-less issuer).

Landed 2026-11-30 and 12-01: cross-cluster replication slice 1a (#1475, item 34, after three
reviews: follow, pause, info and unfollow in one store; the follower trusts only the leader's
tenure, keeps what it applied when it stops, and refuses DLS/FLS-limited follows) and its exits
(#1551: a stuck follower pauses, answers 409s, and unfollows only by an explicit
`drop_held_operations=true`); OTLP over gRPC on the REST port (#1514, item 18); who did what
(#1539, gap 2: every control-plane action in the cluster's audit log and roll-access's, console
requests and branching under the IP allowlist; #1571); a webhook secret that's a `roll://`
reference refused (#1469); restore and `_mount` settings as Elasticsearch takes them (#1470);
two tests that timing broke (#1492, #1504).
Landed 2026-11-29 (night) and 30: read security on main closed (#1354: a role query on a field
its own `field_security` hides, runtime-only fields and composite sub-fields fail closed;
`_cat/count` counts a query, #1481); OpenSearch Alerting (#1299, item 18, after six reviews:
query-, bucket- and document-level monitors run as their creator at their rights now, the
alerting indices made without templates and bound to a digest of each monitor, sends public
only and bounded, redacted URLs and headers kept only with their request); restore and `_mount`
settings as Elasticsearch takes them, unmodifiable ones never touched, and the Workbench's last
LOWs (#1470); a webhook secret that's a `roll://` reference refused (#1469); two tests that
timing broke (#1492, and the parked-errors bound).
Landed 2026-11-28 (afternoon) and 29: read-only ES|QL for agents (#1111, item 30, after five
reviews: every index a query reads authorized as it plans, views a wildcard reaches skipped when
the caller can't use them); OTLP metrics (#1265, item 18: data points as Elasticsearch 9.5.5's own
endpoint writes them, bounded per request); alerts on a cluster's own health (#1211, item 18:
deliveries fenced off the metering pass, two in flight per person, a rule acting at its maker's
rights now); the Search Relevance Workbench (#1207, #1235, item 15: judgment lists from UBI events
bounded as they're built, experiments' stats, interrupted experiments resumed); judgment lists kept
in the cluster and built from clicks (#1189, #1194, #1334); conversational search with citations
and an OpenAI-compatible chat route (#1068, item 11), with plain-text links and terminals' dropped
characters closed (#1386); a branch reset from a copy (#1149, #1311, item 32); OpenSearch-flavor
clusters linking for cross-cluster search (#1127, #1350, #1398); semantic search on
OpenSearch-flavor clusters (#1165, item 14); Discover's second slice (#1292, item 33); snapshot
repositories verified on PUT (#1357); the cross-cluster replication design (#1402, item 34); and
three timing tests that load can't break (#1291, #1308, #1356).
Landed 2026-11-27 (evening) and 28: lighter tests (#1245, #1255, #1260, #1262: 2,295 → 2,134
tests, `rust (search)` on GitHub 44-56 → 31-39 s, its test step 38 → 11-16 s, `--unit` no longer
runs other products' rolld and CLI tests); OTLP traces (#1236); connector APIs need only
`manage_connector` again (#1227); cold start at size, measured (#1214).
Landed 2026-11-26: the PIT and caches fix (#1021), a cluster's admin password kept in roll
secrets and the MCP sweep's person flow (#1097), Terraform for synonyms sets and rulesets
(#1071), inference endpoints from a secret answered redacted and limited to `api_key` services
(#1076, #1104), the `semantic_text` default (#1093), click events with a `data` key (#1078), the
help-articles sample (#1081), browser search on previews (#1054), the crawler's charsets,
per-server politeness and parallel fetches (#1075), A/B tests on search applications
(#1090 and #1126, item 15's first two slices), names authorized as they resolve in lookups (#1059), an API
key's `encoded` that works at the shared address (#1115), and a Discover screen (#1133, item
33's first slice).
Landed 2026-11-26 (night) and 27: re-embedding an index's own documents (#1132, item 31); 95%
intervals on A/B results and promoting from the Relevance tab (#1145); offline relevance
evaluation (#1159), of a search application and its variants too (#1163); chat and completion
tokens metered per cluster (#1141); OpenSearch's snapshot management policies (#1153, item 9);
the fourth sweep's MEDs (#1084); names authorized as they resolve, aliases and resizes (#1096)
with its follow-ups (#1216); an OTLP/HTTP logs intake and `otel` keys (#1178, #1213);
`cluster.max_shards_per_node` enforced (#1224); Watcher's Alerts tab (#1180); `cosinesimil`
vectors' `_source` as OpenSearch derives it (#1197).

Landed 2026-11-17: per-person cluster caps (#162: 50 clusters and 2 always-on per person,
rolld flags, 409 past a cap, counted in the write's own transaction); the search playground (#159); the Relevance tab for
synonym sets and query rules (#170, with an updateable synonym analyzer refused at index time as
Elasticsearch refuses it); knn CPU on merged segments (#180); the parked-governor test hang
(#181); runtime fields' and logsdb's last gaps (#187: 248 of 248 and 233 of 234); a branch made by
create with a `parent` needs `write` on the parent (#188).

Landed 2026-11-18: deleted clusters recoverable for 7 days (#172: restore, `?deleted=true`, a purge sweep on one node, held to the caps; an unlink while deleted is recorded and applied at restore); by-query scans run off the reactor, so one tenant's long script can't stop a node's I/O (#211); the `s3` repository's multipart uploads, `chunk_size`, throttling (0.89-0.98 of each setting, never over) and a real `_analyze` (#237); cluster performance metrics and the search and indexing slow logs, with a Performance tab (#241; about 0.5% CPU on a cheap search, nothing for a sleeping cluster); people no longer see which node holds their cluster; IP allowlists per cluster (#243: checked before credentials on the address a trusted front gives, carried signed on a fleet; `/internal/search/rest` takes only signed requests).

Landed 2026-11-18 (evening): a security audit log per cluster (#247: failed logins, denials
and security changes in Elasticsearch's or OpenSearch Security's own format, never a secret or a
body); search analytics (#291: per index, opt in with `index.roll.analytics.enabled`; top
queries, no-result queries and click-through on the Relevance tab); the rest of
Elasticsearch 9's inference services (#265, matched against Elasticsearch's own upstream
requests); `gcs` and `azure` snapshot repositories (#293); the rest of ILM and the data stream
lifecycle (#297); timing tests that load can't break (#312); and the request path's large
futures boxed (#321: a debug build's deepest stack in the cluster test fell to 836,912 B of
a worker's 2 MiB, so the six above could land together).

Landed 2026-11-19: Terraform for search clusters (#356: `roll_search_cluster` with a flavor
switch in place, `roll_search_api_key` and its ephemeral form, `roll_search_snapshot_repository`,
the cluster data source); cross-cluster search between a person's own clusters (#347); the
dashboard's Snapshot and Restore (#325) and Ingest Pipelines (#339); inference keys from a
project's roll secret, kept in step on rotation (#134); the inference `timeout` capped and file
service tokens limited to the clusters an operator names (#332); Rally Round 11, noaa and
nyc_taxis with Elasticsearch's merges flowing (#340).

Landed 2026-11-20: a sweep for the bug classes the 2026-11-19 reviews kept finding (#434:
depth limits in every query language, so one crafted ES|QL, SQL, EQL, PPL, KQL,
query_string or PromQL query can't abort a shared node; `_explain` under document and field
level security; restricted readers bypass the shard request cache); cross-cluster search's
gaps (#389: every aggregation from partial state, scroll and point in time across clusters,
the Remote clusters panel; scrolls and points in time bound to their opener); query
suggestions from search analytics (#382); the search suite nightly on main, with an issue on
failure (#426); knn beams sized to each segment (#401, Rally's last vector loss now a tie);
nyc_taxis bulk indexing at -28% instructions per document (#417); and #347's expiry test made
deterministic (#396).

1. **Search from the browser** (landed in #358 after six reviews, its policy enforced in the
   engine on the parsed request: per-cluster CORS, browser keys with rate limits and their own body
   cap, a Browser search section and the site-search guide's browser page; keys derived without a call to roll in
   #954 (Algolia's `generateSecuredApiKey`, Typesense's `generateScopedSearchKey`, Meilisearch's
   tenant tokens: a derivable browser key's backend signs a short-lived, narrower key per end
   customer, checked on the owner every request, with a per-user share of the parent's rate;
   then #1002: verified once per request through a typed field only the node sets, expensive
   filters only when the parent allows them, and each end user's own context owner; then #1025:
   usage and 429s per browser key by reason, with a derived key's top users and the top refused
   origins, in the Browser search section, the CLI and MCP, as Algolia shows per-key usage);
   then browser search on previews (a preview's search branch gets browser keys of its own after
   its parent's, and the preview's pages among its allowed origins); RAG's chat limits for browser keys landed with item 11's
   phase 2 (`limits.chat`); what remains: Algolia's search-only and secured API keys,
   Typesense's scoped keys, Meilisearch's tenant tokens, Elastic's search applications): a web
   page can't call a roll cluster today. There's no CORS (`http.cors.*` are static settings no
   tenant can set), so every site needs a backend in front of search, which is the first thing
   those products remove. Per-cluster allowed origins (set from roll's API and the dashboard, as
   Elastic Cloud's user settings set `http.cors.*`), keys a page can ship (search-only, limited
   to indices or a search application, filters baked in, an expiry, a rate limit per key),
   Elasticsearch's `_application/search_application/{name}/_search` as the safe surface, and a
   quickstart that works with Elastic's Search UI and InstantSearch through Searchkit. An IP
   allowlist still applies to browsers; the docs say how the two combine.
2. **Migrating into roll** (landed in #485 after six reviews: reindex from remote over HTTPS
   through roll's guarded client (`roll_net::PublicOnly`, private literals and rolld's own
   addresses refused, no redirects, bounded reads and timeouts), public hosts allowed without a
   node allowlist (an operator's allowlist still narrows it), Basic and API key credentials sealed
   and never echoed, remote pages charged by what parsing builds; and the dashboard's migration
   wizard: `inspect` lists a remote cluster's indices (fetched by roll, its answer charged until
   it's sent), copies mappings, settings and aliases, reindexes with progress and switches an
   alias when done. Imports from Algolia, Typesense and Meilisearch: `source.kind`
   on the same routes, records, settings, synonyms and rules mapped onto indices, synonyms sets,
   query rules and a search template, everything that doesn't map listed with why before the copy
   starts (`dry_run`), copies as reindex tasks, `roll search migrate`, and
   [guides/migrate-from-algolia.md](guides/migrate-from-algolia.md) (#957). Elastic Cloud restores from
   other deployments, AWS OpenSearch Service has migration assistants, Typesense and Meilisearch
   publish Algolia importers). A follow-up added: a stopped copy resumes from its last page
   (its place in `_meta.roll_import`), Typesense 29's synonym sets and 30's curation sets are
   read, Algolia rules that filter or rewrite the query become templates of their own and
   `filterPromotes` pins apply inside the template's `filters`, and catch-up (changed records by
   a timestamp attribute, or every record compared) and cutover (an alias moved in one step).
   Left: deletes at the source (none of the three says what it deleted), and replaying writes
   live (a capture like AWS OpenSearch Migration Assistant's needs the client to double-write).
   Offline, with no route to the old cluster: its snapshots restore on roll from the bucket
   they're in (item 9, #652).
3. **One memory account per request** (landed: Painless per execution in #591, af195cbbe, after
   four reviews: each execution holds at most `--search-script-memory-mb`, and once-per-document
   scripts charge the `request` breaker; the node-wide body budget in #601; ES|QL and aggregations
   in #549, ab50f8507, after five reviews: pages, groups, remote states and kept results charged to
   the request breaker as built, under a node budget no tenant setting can raise
   (`--search-request-memory-max`); both PRs' review follow-ups landed in #824 and #795 (and #894,
   a failing sort script stops at its first failure). Elasticsearch charges every request's
   memory to its circuit breakers, ES|QL's blocks included, and Elastic Cloud's per-deployment
   limits hold because of it). roll serves many tenants per node, so a request whose memory the
   breakers don't see is a way for one tenant to stop everyone's searches. Today's reviews found
   three: remote reindex pages charged 3x their bytes while parsing builds about 80 bytes per value
   (#485), connector rows parsed into trees (#318), and ES|QL, which charges nothing (`exec.rs`
   collects rows and columns with no breaker: `STATS` groups, `SORT`, `MV_EXPAND`, `LOOKUP JOIN`
   and `ENRICH` tables, `VALUES` and `TOP` states). The fix for ES|QL is Elasticsearch's: every
   page of rows charged to the request breaker as it is built and released when dropped,
   `circuit_breaking_exception` past the limit, and a node-level limit no tenant setting can
   raise. Time has its own cap (#530, landed: one limit per request, by-query scans and internal pagers included). Rule: charge what a structure costs as it is
   built, never a multiple of the bytes it came from. `_bulk`'s documents prepared ahead
   (`bulk_ahead`) are charged to the `request` breaker while held since #937: when there's no
   room, preparing ahead stops rather than the request, and no trip is counted. Connector pages
   are held on the cluster's `request` breaker (a child of the node's budget), as remote reindex's
   budget is a child of it, so every background copy is in the node's one account. What's left
   is the sweep of item 4: any structure a review finds built outside a breaker.
4. **A sweep for the bug classes the 2026-11-19 reviews kept finding** (first pass landed in #434, the follow-up in #492; what
   today's reviews still find is resource accounting, item 3). Four
   independent security reviews (connectors #318, cross-cluster search #347 and its gaps #389,
   browser search #358) each found real bugs, in the same few shapes: recursive decoding with no
   depth limit (a stack overflow aborts a shared node), memory held past a request with no breaker
   accounting it, get-clone-put state that a concurrent close undoes, credentials kept when the
   host they go to changes, sealed values a client can plant, an alias wildcard that skips one
   authorization path, and secrets or keys a branch inherits from its parent. Only the code those
   reviews read has been checked. Every decoder, cache, context store, credential field and branch
   copy in search gets the same questions, with a test per real finding.
   Second pass (2026-11-25, read-only on 851292fd4): what a copy of a cluster inherits and
   every credential field. It found a branch able to read its parent's `_connector/_secret` and
   `_fleet/secret` values (sealed by kind alone, so they opened on the copy), watch headers and
   webhook URLs other than `Authorization` kept in the clear, and inference endpoints on a branch
   spending the parent's provider key; fixed in #988 (every secret store bound to its cluster,
   nothing a branch inherits opens there). Checked and
   sound: cluster passwords, browser keys, remote links, `roll://` references, repository
   credentials, connector configuration, site verifications, migration credentials and previews'
   data keys. Next pass: caches and context stores (scroll, point in time, async results, the
   request cache, kept ES|QL results) against the opener and against a concurrent close.
   Third pass (2026-11-25, on 9f72a7c4a): a point in time kept its opener's DLS and FLS for as
   long as it was extended, so narrowing a role didn't reach it; the shard request cache, stored
   `_tasks` results and compiled scripts were held to entry counts and charged to nothing; and a
   tenant's own settings lifted the scroll and point-in-time limits, while an open context kept a
   cluster loaded past the always-on caps. Fix in progress (`fix/search-contexts-caches`).
   Checked and sound: async results, scroll and point-in-time ids, cross-cluster contexts, the
   credential and analysis caches, and the metering buffers. The second pass's fix landed in #988
   (with previews' `X-Roll-Unembedded: drop` for masking a `semantic_text` field on a branch;
   its reviews also found `_update_by_query`/`_delete_by_query` reaching hidden indices with
   `expand_wildcards=all`, now narrowed as Elasticsearch narrows them), and the third's is in review
   (#1021). Found on the way: on OpenSearch-flavor clusters `_reindex` checked neither its source
   nor its destination, so a key limited to some indices could copy any index into its own (fixed
   in #1029: read on the source and write on each destination, as Elasticsearch requires);
   `_update`, bulk updates and `_update_by_query` don't honour DLS and FLS, where Elasticsearch
   refuses them (in progress, `fix/search-update-dls-fls`); and `.tasks` is made before it's
   hidden, OpenSearch's `_cat/aliases` lists every alias (in progress, `fix/search-tasks-hidden`).
   Fourth pass (2026-11-25, on main): what a request reads on the caller's behalf (lookups,
   templates, multi-item APIs, ingest, connectors, cross-cluster calls). `_mtermvectors` never
   authorized its items' indices, so a key limited to some indices read another's indexed terms,
   and `_rank_eval` rendered templates without the lookup checks a search gets (fixed in #1045:
   each item authorized as `indices:data/read/mtv[shard]` under DLS and FLS, each rated request's
   lookups checked as it runs); `_update`, bulk updates and `_update_by_query` ignored DLS and FLS
   (fixed in #1041, refused as Elasticsearch and OpenSearch refuse them). The same pass found lookups (terms,
   `percolate`, `more_like_this`, lookup runtime fields) authorized only by a scan of the body that
   skipped keys named `document` or `params` and never saw templated role queries or alias filters
   (in review, #1059: each lookup authorized where it runs, as the reader; its re-check found
   OpenSearch's `query` lookups and role queries on gets reading unchecked, both in its second
   round);
   and names authorized before they're resolved: `PUT {index}/_alias` taking its index from the
   body, date math (`<.async-search>`) and `::failures` selectors checked as written, and resize
   targets never checked (in progress, `fix/search-resolved-names`, with Elasticsearch's alias and
   resize guards).
5. **Cross-cluster search: what's left** (ES|QL across clusters landed in #504 after five reviews: each
   cluster's part on its owner, `_remote`/`_coordinator`/`_any` enrich modes, LOOKUP JOIN across clusters
   with union types refused as Elasticsearch refuses them; still different: a command inside a part after
   an `ENRICH` reads a field the clusters type differently, where Elasticsearch refuses any use; landed in #347, after its security review's fixes: an alias wildcard matching a link and a
   loopback remote skipped the local index check, and merges were quadratic and unbounded;
   same owner only,
   checked at link time and on every request, `cross_cluster` keys issued on the remote and kept
   sealed, the remote's part run on its owner node, never over the public endpoint; `_clusters`,
   `skip_unavailable`, `_resolve/*`, `_field_caps` and `_msearch` as Elasticsearch 9.5.5 answers).
   Landed in #389: every aggregation merged from each remote's partial state
   with one final reduce, `scroll` and point in time across clusters, the dashboard's Remote
   clusters panel, OpenSearch 3.9's `cluster.remote.*` answers, ES|QL `FROM <alias>:<index>`
   (each cluster's part up to its first breaker, `STATS` merged from partial states,
   `ENRICH`'s remote modes, `_clusters`). In review (`feature/search-os-remote-links`): linking
   OpenSearch-flavor clusters as OpenSearch's link, the remote mapping the user sent within the
   link's ceiling (architecture.md, "Cross-cluster search"; a security review of its own).
6. **The Rally losses left by the full rerun** (Round 10, vectors, #268: Elasticsearch 9.1+ runs no merge while less than ~93.5 GB of disk is free, and this host was 91-98% full, so Round 9's Elasticsearch races were held on vectors and noaa (4 of 6); the harness now sets `indices.merge.disk.check_interval=0`. With merges flowing, the force-merged vector losses are gone and dense_vector `100-1000_multiple_segments` (2.30x) was the one loss with ranges apart; Round 12 makes it a tie (0.97, 6.13 against 6.35 ms; 0.83 at equal foreign load): each segment now searches a beam sized to its share of the shard, as Lucene 10.5 does, −33% instructions per query, recall unchanged. Round 11, noaa and nyc_taxis rerun with merges flowing at `769dd6744` (#340): Round 9's noaa claims held (every range-field query ahead in median, all ties; `conjunction_big_range_big_term` 7.4 against 12.2 ms, faster in 6 of 6 rounds; indexing 0.75, ahead in 6 of 6), and nyc_taxis wasn't held at all (its 0-merge races are Elasticsearch's merge policy). What changed: nyc_taxis `distance_amount_agg` leads by less (46 against 78 ms, 0.59; Round 9's 118 was load), its `range` now leads (0.88), and Elasticsearch now indexes nyc_taxis faster in median (1.03 docs/s, bulk p50 1.04, ties)) (docs/benchmarks/search.md: Round 8, every Rally
   track against Elasticsearch 9.5.5 and OpenSearch 3.9 at `83fac5982`; Round 9, the four tracks
   #29 fixed rerun at `c2b47b251`, three alternating rounds each, noaa six; Round 11, noaa and
   nyc_taxis again at `769dd6744`; Round 13, nested and http_logs at `8a328a7d2`). Roll leads most tasks
   1.3-4x (percolator up to 300x) and indexes as many or more docs/s than Elasticsearch on every
   track but nyc_taxis (a tie, Elasticsearch 1.03x ahead in median), on less server CPU per race
   than Elasticsearch wherever it was measured (on noaa only in median: 347 against 360 s). Round 9
   confirmed #29's fixes under
   Rally: noaa `range_field_conjunction_big_range_big_term_query` 5.12x → 0.67 (6.8 against 10.2
   ms; Round 11 0.60, 7.4 against 12.2), noaa indexing 1.29x → 0.86 (tie; server CPU per race
   -23%; Round 11 0.75), nested inner hits `big_size`
   2.25x → 0.52 and `_default` 1.20x → 0.74, nyc_taxis `distance_amount_agg` 1.27x → 0.50 (59
   against 118 ms, still on one thread; Round 11 0.59, 46 against 78), `date_histogram_agg` →
   0.39 (Round 11 0.37), geonames
   `desc_sort_population` → 0.64 and `asc_sort_population` → 0.83 (ties); `autohisto_agg` is still
   a tie with OpenSearch (0.87; Round 11 0.93). Round 9's vector rerun (`807396e0b`, against Elasticsearch
   only): Round 8's so_vector `css` 1.92x and dense_vector `_multiple_segments` 2.09x are ties now
   (1.13x, 1.51x), so_vector `concurrency` and `random-10-percent` lead (0.81, 0.74, ties), and
   roll indexes dense_vector at 3x Elasticsearch's docs/s on less server CPU. Where roll still
   loses, ranked: so_vector's 8-client tasks on the force-merged index, `concurrency` 2.80x and
   `random-10-percent` 2.32x, then `concurrency-force-merge` 1.45x, dense_vector
   `knn-search-100-1000` (merged) 1.17x and `random-10-percent-force-merge` 1.11x (8 clients on 2
   cores: latency follows CPU per query). Request parsing rescanned the body for field locations
   no message used, 8-15M instructions per so_vector query; #156 computes them only for a
   message (-25 to -61% server CPU per query on 16 of 20 lane-b tasks, hits identical). On the
   force-merged index #180 searches a filter too small for the graph exactly and scores only the
   filter's docs: `concurrency` at 8 clients 2.83 → 1.05 ms server CPU per query, p50 6.43 → 2.75
   (Elasticsearch 6.09 in Round 9), `random-10-percent` -8%, `default-match-all` -15%, hits
   identical but where exact (1M corpus recall unchanged, 1%-filter 0.798 → 0.813). Rally rerun
   of so_vector and dense_vector pending. Measured, not adopted: Lucene's per-segment beam (-41% work, but recall on the
   1M corpus fell 0.9935 → 0.9895) and an exact path for small filters (fewer instructions, lost
   8-15% to code placement; kept for a retry with placement controlled); the pmc and so bulk p50s (Round 8, ties). Round 13 (nested and
   http_logs at `8a328a7d2`, 3 rounds against Elasticsearch, http_logs also against OpenSearch):
   #125 holds under Rally (nested `randomized-sorted-term-queries` 4.05 against Elasticsearch's
   15.02 ms, 0.27), and `nested-date-histo` (1.29, 293 against 227 ms: about 450 instructions per
   nested doc, 1.62G per query) is now counted from the nested field's points tree when every
   root matches (the shard query of a nested index, `match_all` filtered to the roots, wasn't
   recognised as matching all, so no points shortcut ever fired there): 21M instructions per
   query, 9.3 against 324.5 ms under Rally (0.03), identical results; the collected path is 21%
   cheaper too. Not losses: the nested bulk p50 (1.17-1.23x; Elasticsearch's latency is bimodal,
   p99 2.1-4.2 s against roll's 0.8-1.05, and roll's mean is lower at more docs/s), http_logs
   `scroll` (1.09x OpenSearch, ranges touching; roll spends 280 ms of server CPU per scroll
   against OpenSearch's 484-499), `sort-size-desc-after-force-merge-1-seg` (1.03x OpenSearch,
   tie; 0.73 Elasticsearch) and `200s-in-range` (1.04x OpenSearch, tie). Round 9's noaa `range_field_disjunction_big_range_small_term_query`
   1.06x and nyc_taxis `range` 1.05x are gone in Round 11 (0.93, a tie; 0.88). Rerun next: so_vector with #156, so, pmc and percolator at the current
   head (http_logs' indexing fix `6c2834a3e` holds under Rally in Round 13: 140k docs/s against
   Round 8's 130k and Elasticsearch's 96k). Not a loss: `terms_enum` (OpenSearch has no such API; its
   "0.57 ms" was an error). nyc_taxis indexing, Round 11's bulk p50 1.04x and docs/s 1.03x
   Elasticsearch (ties; slower in 3 of 3 rounds): 40% of the server's instructions were zstd level 6
   compressing `best_compression` stored fields, once when a buffer became a segment and again in
   every merge; buffer segments now use level 1 and merges keep level 6 (-28% instructions per
   document at 8 clients, -15% at 1; store +0.2%; random fetches unchanged; Rally: +19% docs/s and
   -8% server CPU per race against the parent the same hour, at equal foreign load;
   docs/benchmarks/search.md, "nyc_taxis bulk indexing"). Elasticsearch's own codec (level 3,
   240 KiB blocks, no dictionary) saved as much but made random fetches 3x dearer. Next there: fewer,
   larger buffer segments without more memory (roll's buffer holds 1.4 KB per nyc document against
   Lucene's under 290 B; 564 B of it stored fields Lucene writes as they arrive; a 256 MiB budget
   saved another 4% at 8 clients and 25% at one). Still open from before: one-client indexing CPU
   (51.8 against 34.6 µs/doc on the ECS log; its profile has BP reordering at merge time at 14% of
   instructions), BP only for time-series and log indices, the request path's allocations, one
   allocator policy.
7. **Connectors that sync** (landed in #318, eb364e2b3, after eight reviews: a runner on the
   cluster's owner node, scheduled like ILM so an idle cluster pays nothing between syncs, with
   `_connector/_sync_job` rows as Elasticsearch keeps them; `postgresql` full and incremental, `s3`,
   sync rules and a Connectors tab. A sync writes only its own index: a pipeline that moves a
   document elsewhere fails it, and its `_bulk` takes only `index` actions naming `_id`. Credentials
   are sealed to the cluster and refused on a node without `ROLL_SECRET_KEY`, which fields count as
   credentials comes from roll's schema, and branches keep inherited connectors paused until
   adopted with new credentials. Elastic's connectors, Algolia's and Typesense's data sync): left,
   linking a person's own roll Postgres or bucket with a read-only credential of its own,
   credentials from roll secrets after #134, Postgres advanced rules, PDF and Office text, and the
   web crawler (item 13) on this runner, and alerts on failed syncs through roll's webhooks or
   chat ops (Algolia's connectors notify on failed runs). A whole-product review on 2026-11-22
   found connectors refusing private addresses but not reindex's deny rules, and no per-owner cap on
   remote reindex slots: fixed together as one node-wide egress check (`search_es::egress`) and
   owner-fair slots (`search_es::slots`), "Migrating into roll" above.
8. **Semantic search with no keys** (landed in #563, d756be014: roll's float build of E5 equals
   Elasticsearch's float deployment, cosine 1.000000 on 68 of 68 cases, and its CPU is billed by the
   cluster's catalog id; left: a RAG sample dataset on it (item 12) and OpenSearch-flavor local
   models mapped onto it (item 14); Elastic Cloud's `.multilingual-e5-small-elasticsearch`
   and Elastic Inference Service, Typesense's and Meilisearch's built-in embedding models,
   Algolia's NeuralSearch): every `semantic_text` field and `text_embedding` endpoint on roll needs
   the customer's own provider key today, so the first semantic search means an OpenAI or Cohere
   account. Run `multilingual-e5-small` (MIT, 384 dims, 100+ languages) in roll itself as
   Elasticsearch's preconfigured `.multilingual-e5-small-elasticsearch` endpoint answers, so
   `semantic_text` with that `inference_id` (and Elasticsearch clients and the YAML tests that use it)
   works unchanged with no key. In Rust on CPU (no Python, no GPU), on a node-wide pool with
   per-cluster fair shares and a cap, its CPU metered like indexing, the weights fetched once into
   the node's cache and checked by digest; an idle cluster still costs nothing. ELSER's weights
   are under Elastic's terms, so `.elser-2-elasticsearch` stays as Elasticsearch answers without
   ML nodes; an open sparse model and a reranker are follow-ups once E5 is measured.
9. **Snapshots on the fleet.** Landed: the `gcs` and `azure` repository types (#293); and every cluster whose data is in object storage (the fleet
   and a single rolld) has a default repository, `found-snapshots` as on Elastic Cloud
   (`--search-default-repository`), so `_snapshot` and snapshot lifecycle policies work without
   setup; it can't be changed or unregistered, costs nothing to have (registered in memory on
   open; since gap 3 a new cluster gets a daily policy into it, [Backups and history](#backups-and-history))
   and keeps snapshots as pins in the cluster's own
   storage (branches copy them, they go with the cluster). And the `s3` repository type: a bucket
   the tenant names, reached through `roll_net::PublicOnly`, credentials sealed apart from the
   settings and never shown, snapshots uploaded as documents per segment (incremental), so
   another cluster restores them (docs/search/architecture.md, "Snapshots"); multipart uploads,
   `chunk_size`, throttling and a real `_analyze` (#237); credentials from roll secrets (#361:
   `roll://ENV/KEY` references, the maker checked again on every use). And restoring snapshots Elasticsearch
   wrote (#652, compatibility.md "Restoring snapshots Elasticsearch wrote"): a team on Elastic
   Cloud or its own Elasticsearch registers the bucket (or `fs` directory) it already snapshots
   to and runs Elasticsearch's own `_restore`, with no network route to the old cluster. Such a
   repository is read only whatever its registration says; listing answers from its own
   metadata; a restore reads each shard's Lucene files (Lucene 9 and 10: Elasticsearch 8.0 to
   9.x, LZ4, DEFLATE and zstd stored fields, soft deletes, sequence numbers and versions from doc
   values, vectors Elasticsearch 9 leaves out of `_source` from the flat vector files), all as
   hostile input, and indexes every live document again from `_source` as a task `_recovery`
   follows. Indices without a stored `_source` are refused by name and reason (`partial`
   restores the rest). Measured: 1M documents (~200 bytes, 2 shards, from an `fs` repository) restored in 22.8 s, 43,900 docs/s (a release build into an in-memory cluster on lane b's 12 build CPUs at nice 19, one run). Left of
   the restore: segments Lucene 8 wrote (Elasticsearch 7.x indices never merged since), data streams themselves (their backing indices restore), `sparse_vector`
   and `rank_vectors` values and nested dense vectors that Elasticsearch 9 left out of `_source`,
   `_status` file counts from the shard snapshots, and resuming after a takeover from the shard
   reached rather than from the start of each index. Landed since: a snapshot DELETE waits for
   running snapshots that build on it, as Elasticsearch does, and a cap on repository generations
   (#941); deletions and `_cleanup` show as running, so a snapshot starting meanwhile waits for
   them rather than take a removed snapshot as its base (#995); data streams restored whole, and
   a restore resumed after a takeover from the shard it reached (#1008).
   Chunks of failed snapshots stay until `_cleanup` (compatibility.md says why). And
   OpenSearch's snapshot management policies (`_plugins/_sm`), on SLM's scheduler and its
   stored-user model, so OpenSearch-flavor clusters schedule their snapshots too.
10. **Relevance tuning by MCP and Terraform**: `/v1/search` serves synonyms sets, query rulesets
   (and `_test`), writing an index's settings and `_explain` (the routes table), and `roll search`
   has `synonyms`, `rules`, `indices settings` and `explain` and makes `read` and `append` keys on
   named indices; roll's MCP maps them next (`no-tool.txt`). Terraform has `roll_search_synonyms_set` and `roll_search_query_ruleset` (#1071), and
   `POST …/inference/secrets` answers redacted and takes only services whose credential is an
   `api_key` (#1076, #1104), so roll MCP maps it (`search_create_inference_endpoint`, #1086) and an
   agent sets up semantic search end to end. Left: item 31.
11. **Conversational search and RAG** (Elastic Playground's chat with citations, Typesense
   `conversation=true`, Meilisearch `/chats`, OpenSearch's `retrieval_augmented_generation`
   processor). Design: [rag.md](rag.md). Phase 1 is built: streamed inference (`…/_stream` sent as
   it comes, through the node and the console route) and the Playground's Chat view with "view
   code". Phase 2 is built (rag.md, "Phase 2 as built"): chat profiles over an index (roll's
   hybrid BM25 + `semantic` query) or a search application, `/_roll/chat/{name}/_answer` (JSON or
   events, with citations naming `_index`, `_id` and the passages the model read), retrieval as
   the caller (DLS, FLS, a browser key's filter), documents quoted as data with no tools, every
   budget bounded and charged to the request breaker, the OpenAI-compatible
   `/_roll/openai/v1/chat/completions` (Bearer API keys), browser keys' own `limits.chat` (turns,
   tokens in and out and concurrency per key and per derived key's user; #358's keys still can't
   call `_inference`), `roll search chat`, `search_chat`, and the Playground's "Save as profile".
   Left: chat tokens in the cluster's usage totals (rag.md, "Metering"), the `openai` client in Docker, the
   retrieval fixture, and phase 3 (memory, query rewriting, OpenSearch's processor). `roll search
   chat` on a TTY shows each word joiner between two non-space characters as `·`
   (`https:·/·/evil.·com`), so a terminal that deletes U+2060 (iTerm2 appears to: rag.md, "Left
   to the renderer") can't join a broken URL back into a link; piped, it prints the joiners.
12. **The first query in a minute** (the guides landed in #604; sample data and a guided first
   query landed (#658): one click loads 1,000 generated products or 2,000 ECS log lines on the
   Overview of a cluster with no indices or from the Indices tab, then three queries run in place
   with Open in Console, copy as curl, JavaScript or Python reading `$ELASTICSEARCH_API_KEY` as the
   guides do; a 30-day `data` key made in the panel goes into the copied code, shown once). The
   Discover screen is item 33 (#1133). Landed in #1115: an API key made anywhere
   but the cluster's own host (the shared address, the console) answers an `encoded` that names
   its cluster (`<id>@<cluster>:<key>`, as the keys route's `api_key` does), so a copied value
   works at the shared address too, while the cluster's own host keeps Elasticsearch's; only
   that cluster accepts the qualifier, and a cluster's own host refuses another cluster's. Landed: a `semantic_text` field with no `inference_id` defaults to the E5 the node
   runs (#1093), a `data` key records click events (#1078), and a help-articles sample on E5 with
   semantic, hybrid and passage queries (#1081).
13. **A web crawler for site search** (design in [crawler.md](crawler.md); Elastic Open Crawler,
   Algolia Crawler, DocSearch, Meilisearch's docs-scraper). Phases 1 and 2 landed: a native
   connector roll runs (`roll_web_crawler`, on #318's runner) taking Open Crawler's config, fields
   and ids, robots.txt always honoured, fetching through roll's one egress check with redirects
   checked hop by hop and the credential bound to one origin, a purge that outages can't empty,
   and `roll search crawler import`; then site verification per cluster with the owner's token (a
   domain by a DNS TXT record, covering every origin on it, or one origin by the well-known file
   it serves; re-checked every 30 days with retries, the verified limits, and the owner's daily
   count of unverified crawls in the fleet's catalogue), `crawl-test` (one URL through the crawler's path, storing nothing,
   rate-limited per owner) with its MCP tools and `roll search crawler test`/`verify`/`sites`, the
   dashboard's "crawl a site" box in the Connectors tab, and every product's names blocked
   (`roll.crawler.fleet_names`); then (phase 3) extraction rules (Open Crawler's rulesets, CSS
   selectors matched in one pass on the arena DOM, carried over by the import) and a verification
   token derived from the owner and the site (HMAC), so a published record outlives its rows;
   then conditional requests (each page's `ETag` and `Last-Modified` kept in its document and sent
   back, a 304 kept as it is and counted as seen) with `incremental` jobs that delete nothing, and
   the docs preset (one record per section, `lvl0` to `lvl6` from the headings, the URL with its
   `#anchor`, a mapping and a search-as-you-type template; `roll search crawler create --preset
   docs` and the crawl box); then pages decoded in their own charset (WHATWG sniffing,
   `encoding_rs`), politeness per server (the address the egress check resolves, shared by every
   name on it), and several servers fetched at once (`roll.crawler.max_parallel_fetches`).
14. **Semantic search on OpenSearch-flavor clusters** (design in
   [opensearch-neural.md](opensearch-neural.md); AWS OpenSearch neural search):
   `neural`, `neural_sparse` and `agentic` are names only (`meta/aliases.rs`); ML Commons
   (`_plugins/_ml/connectors`, `models/_register`) and the `text_embedding`/`ml_inference` processors
   aren't served, so OpenSearch customers' neural setups (Bedrock or OpenAI connectors) fail on
   arrival. Map them onto roll's `_inference` services and E5 (#563).
15. **Relevance evaluation, A/B tests and merchandising** (design in
   [relevance-experiments.md](relevance-experiments.md); Algolia A/B Testing, rules that
   boost, bury, filter and redirect, conversion analytics, dynamic re-ranking). The first slice of
   A/B tests is built (relevance-experiments.md, "First slice as built"): a search application's
   `experiments` (variants by params or template, weights, an end), each search of it assigned a
   variant by a stable hash of its visitor (a derived key's `user`, an allowed `X-Roll-User`, else
   the address) and answered with `X-Roll-Experiment` and `X-Roll-Variant`; `roll_conversion`
   events beside clicks, counted once per search per variant; browser keys' `limits.events`; and
   per-variant click-through and conversion with a two-proportion z-test in `GET …/analytics` and
   the Relevance tab. The second slice landed in #1126: conversions in the indices' analytics,
   zero-result rate and p95 latency per variant, and promoting a variant into the application
   (`…/_roll/experiments/{id}/_promote`). Then 95% intervals for each rate and for each
   difference from the baseline, and promoting from the Relevance tab
   (#1145). Offline evaluation landed in #1159 (`…/indices/{index}/evaluate`,
   `roll search index evaluate` for CI, `search_evaluate`, the Relevance tab's Evaluate); a
   search application's template and its experiment's variants scored the same way landed in
   #1163. Phase 1 of judgments is in review: lists kept as indices and evaluated by name
   (#1189), lists built from clicks with COEC (#1194), and OpenSearch's Search Relevance
   Workbench on OpenSearch-flavor clusters (`feature/search-relevance-workbench`). The
   judgment-list routes are classified by the list's index (`roll-judgments-<name>`, the
   catalogue's `index_named`), not the whole cluster, so a grant limited to some indices manages
   its lists; the list of lists answers those the grant reaches (`filters_index`), and
   `_from_clicks` needs read on its body's `index` too, through `OtherIndex`. Left: the `roll_`
   rule types and dynamic re-ranking.
16. **Cold start at size**: the 19.8 ms cold start is a 50k-document index from local cache.
   Measured at 1M documents (docs/benchmarks/search.md, "Cold start at size"): a wake from the
   local cache answers its first query in 18-24 ms; a node with an empty disk, reading everything
   from object storage (MinIO on the same host, so a lower bound), in 180-365 ms, the whole index
   downloaded before the first query because what a shard reads at open is spread over every part
   of every segment. Making doc values and points lazy, fetching waited-for ranges exactly and
   holding bulk downloads during the wake took 18% off the first query (48% off the first write):
   kept out for now. Holding bulk downloads during the wake on its own, without lazy sections,
   doesn't keep the win: at load 120, first query 425 → 439 ms and first write 505 → 797 ms
   (opening segments got faster, WAL replay waited behind the held downloads). Left: the
   lazy-sections build rerun under the same load as its base, then the same on S3 and for 10 and 50 GB indices, p99, Graviton, and the
   first query's own ranges after a short wake. At 1–10 GiB (docs/benchmarks/search.md, "Size
   ceiling"; the object store a local directory), a wake with an empty local cache answered its
   first query in 0.8 s at 1 GiB, 2–5 s at 4 GiB and 24 s at 9.7 GiB with 4,406 segments.
17. **Private networking and customer keys** (design in
   [private-networking.md](private-networking.md); Elastic Cloud PrivateLink traffic filters and BYOK,
   AWS OpenSearch VPC domains and KMS): the data plane is public with IP allowlists; roll apps and
   previews send from per-task public IPs on roll cloud, so an allowlisted cluster refuses them. A
   signed link identity an allowlist can admit ("apps service svc_x"), private endpoints, and a
   cluster key the customer holds (design first).
18. **Logs end to end** (design in [logs-end-to-end.md](logs-end-to-end.md); roll apps' drain
   landed in #735, ECS documents into `logs-roll.apps-*` through an `append` key; Elastic
   Observability's managed OTLP intake, OpenSearch Ingestion and the
   Alerting plugin). Landed: the OTLP/HTTP logs intake and `otel` keys (#1178:
   `POST /_otlp/v1/logs`, protobuf or JSON, OTel-native documents in `logs-*.otel-*` data streams,
   every value charged as it's built), Watcher's Alerts tab (#1180), and health alerts on a
   cluster's own p99, 5xx, 429s and cost ("Health alerts", #1211). In progress: Discover's saved
   searches (item 33). Left:
   - **The shard limit** (landed in #1224): `cluster.max_shards_per_node`
     enforced, as Elasticsearch and OpenSearch do, on every create (explicit, auto-create, a data
     stream's backing index, rollover), on opening closed indices, and on restore, resize and
     downsample targets, so an `otel` key can't add data streams past it.
   - **OTLP over gRPC** (in review, `feature/search-otlp-grpc`; logs-end-to-end.md, "gRPC"):
     the three `Export` methods a stock Collector's `otlp` exporter calls, on the REST port over
     HTTP/2 (h2c, or TLS with `h2`), as a transport onto the HTTP intake, so keys, limits,
     documents and `partial_success` are the same and refusals come back as gRPC's statuses
     (`RetryInfo` with a throttle). Left: roll cloud's hostnames, whose edge is HTTP/1.1.
     Traces landed in #1236 (spans into `traces-*.otel-*`, their events as log
     lines) and metrics in #1265 (data points grouped into `metrics-*.otel-*` time series
     documents as Elasticsearch 9.5.5's own `/_otlp/v1/metrics` writes them, checked
     against a fixture captured from it).
   - **`_plugins/_alerting` on OpenSearch-flavor clusters** (in review,
     `feature/search-os-alerting`; compatibility.md): query, bucket and document-level monitors
     on the cluster's job scheduler, alerts and their states in the plugin's indices, throttles,
     acknowledgements, and notification channels (`_plugins/_notifications`, webhook, Slack,
     Chime, Teams, and email through the tenant's own SMTP account) through the egress check.
     Left: workflows (composite monitors), cluster-metrics and PPL monitors, findings and
     comments, SNS channels and SES accounts, and the legacy destinations API.
   - Visualizations.
19. **Vector search's footprint** (docs/benchmarks/search.md, "Vector search": 1M × 384 against
   Elasticsearch 9.5.5 and OpenSearch 3.9). Roll leads on indexing (4,735 docs/s against 3,585
   and 2,978 at 8 clients), merged `knn` (1.9 ms CPU against 6.1 and 4.9), `rrf` (3.2 against 13.8
   and 8.3), cold start (36 ms to the first `knn` against a ~25-29 s node start) and memory
   (34 MiB idle against 2.5 and 4.1 GiB); filtered `knn` now reads its filter as a bitset (about
   half the CPU, identical hits). Store bytes are now Elasticsearch's (1.74 GB force-merged
   against 1.71, was 2.67): `_source` is stored without indexed vectors under
   `index.mapping.exclude_source_vectors` (Elasticsearch 9's default) and every reader patches
   them back as Elasticsearch prints them; fetching `_source` got cheaper too (vectors hidden 7.9
   → 2.0 ms CPU per `knn`, shown 13.5 → 8.7). Left in `_source`: vectors in `nested` objects and
   `sparse_vector` values. A `knn` now searches unmerged segments concurrently, one thread per
   physical core (16 segments: p50 5.5 / 10.8 / 13.9 → 4.3 / 7.0 / 11.7 ms unfiltered / 10% /
   1% filter, below Elasticsearch's 12.9 / 13.4 / 13.9, identical hits; CPU per query +3-25%),
   and `int8_hnsw` construction prefetches codes (676 → 608 µs CPU/doc, same graphs). Measured,
   not adopted (`wip/search-vectors2`): AVX-512 kernels (float bit-identical to AVX2, VNNI for
   codes) run 4-22% slower on this Cascade Lake, and prefetch doesn't help float or one-bit
   construction, so float HNSW indexing still costs 1,250 against 1,174 µs/doc (60% `dot_f32`
   waiting on memory); Elasticsearch's optimized scalar quantization ranks the one-bit estimates
   better (top 30 by estimate holds 0.877 of the true top 10 against 0.800) but with the whole
   beam rescored, as roll does, its 1M graphs lose 10%-filter recall (0.903 → 0.884). Left: a
   narrower rescore (roll still rescores the whole beam; it no longer costs measurable CPU, only
   resident float pages) needs an estimator that keeps filtered recall, and the mapping's
   default `rescore_vector.oversample` isn't applied to queries (no change to hits while every
   candidate is rescored); float construction on CPUs without AVX-512 downclocking.
   Decided 2026-11-17: concurrent knn segments stay on (lower latency for 3-25% more CPU on
   unmerged indices). Round 12 (docs/benchmarks/search.md) sizes each unmerged segment's beam to
   its share of the shard, as Lucene 10.5's optimistic collection does (a margin of 24 standard
   deviations, not Lucene's 16, which lost a few hits per 10,000), and searches a segment again
   with the full beam when its whole beam made the shard's best `num_candidates`: dense_vector
   `100-1000` on 4 segments per shard 43.7M → 29.4M instructions and 15.1 → 11.1 ms CPU per
   query, recall unchanged on Rally's queries and the 1M corpus, Rally's last vector loss now a
   tie. Only unfiltered searches over float and int8 fields narrow: filtered graph searches and
   one-bit estimates lost recall with narrow beams. Left: a filtered search's beam (a narrow
   one strands the filtered graph search), and the 6% of `100-1000` that zstd spends reading the
   hits' `_id`.
20. **The dashboard against Elastic Cloud and OpenSearch Dashboards** (landed: Snapshot and Restore
   in #325, Ingest Pipelines in #339, as Kibana's Stack Management has them; left: OpenSearch's
   snapshot policies, `fs` repositories' `path.repo`). Landed: the
   index browser and console on the per-index routes, an API keys panel in Settings, the mapping
   view as a field table, OpenSearch-flavor clusters' own clients and `OPENSEARCH_*` variables,
   and importing a file into an index from the Indices tab (Kibana's "Upload a file"): NDJSON, a
   JSON array or CSV with typed columns, previewed before anything is sent, read in 1 MiB chunks
   and sent as `_bulk` batches of at most 4 MiB through the index's own route, with progress,
   cancel and the first failures (100,000 ECS log lines, 42 MB, in 24 s on a debug build), and a
   new index from a field editor (types and their options, objects from dotted names,
   `dense_vector` or OpenSearch's `knn_vector`, `semantic_text` only on an endpoint the cluster can
   run: the default ELSER needs machine learning nodes; the request shown or opened in the
   console), and a time-based index (`@timestamp`, `timestamp`, or its only top-level date field)
   browsed as Discover does: range presets, documents over time (`auto_date_histogram`, counted
   from the points tree), a click on a bar narrows to it, newest first unless a column sorts; and
   a Data streams panel (backing indices, documents, size, the lifecycle's retention set in place
   or the ILM policy that manages the stream), a Discover tab at the cluster level (item 33: a
   view of an index pattern or data stream, KQL/ES|QL or DQL/PPL, a field sidebar with top values
   and filters, the view in the URL), and a profiled console search (`"profile": true`)
   drawn as Kibana's Search Profiler draws it (per shard: the query tree, collectors,
   aggregations and fetch with times and shares), and an Index templates panel (what each matches,
   its priority and what it sets; the built-in ones on request). On OpenSearch-flavor clusters a
   data stream's retention is set in the same place, as an ISM policy roll keeps for the stream
   (`roll-retention-<stream>`: roll over, then delete each backing index once it has been rolled
   over for the retention, so the write index is never deleted; new backing indices join through
   its `ism_template`). The console keeps each cluster's recent requests in the
   browser (credentials redacted), as Dev Tools keeps its history; named saves are left, low. Signed-in users who aren't admins see and manage their own clusters (#127), within their caps (#162). Also landed: a
   Snapshots tab, as Kibana's Snapshot and Restore does it: repositories (roll's own, managed by
   roll, plus `s3`, `fs` and `url`, and `gcs` and `azure` with #293, registered with their settings, verified and
   unregistered), snapshots (state, indices, size from `index_details`, duration, failed shards
   and failures; taken by hand, deleted), restores (all or picked indices, a rename pattern,
   aliases, global state, partial; a name that would land on an open index is caught before the
   request) followed through `_recovery` to the end, and snapshot lifecycle policies (schedule in
   words, retention, next run, last success and failure, run now, edit, and starting a stopped
   SLM), every request shown and a click from the console. Checked against Elasticsearch 9.5.5:
   SLM's readable times now carry milliseconds as `XContentBuilder.timeField` writes them
   (`2026-11-19T01:30:00.000Z`). On OpenSearch-flavor clusters the policies are OpenSearch's
   snapshot management policies (`_plugins/_sm`, compatibility.md): the creation schedule and
   deletion condition in words, each workflow's state and last outcome from `_explain`, start,
   stop, edit (with the document's sequence number) and delete. Left: OpenSearch-flavor
   clusters' snapshots show no size (OpenSearch has no `index_details`); `fs` repositories need
   `path.repo`, which roll's clusters don't set.
   And a Pipelines tab, as Kibana's Ingest Pipelines does it: every pipeline with its processors
   and the indices whose `default_pipeline` or `final_pipeline` names it (built-in ones on
   request); a pipeline edited as a list of processors (the type, the options of the 26 types
   people use most, any other type's as JSON, `if`, `tag`, `ignore_failure`, `on_failure` per
   processor and for the pipeline, reordered in place) or as JSON a toggle away, every option it
   doesn't know kept; tested with a verbose `_simulate` on sample documents or five fetched from
   an index, read back per processor (ran, skipped, failed, failed and ignored, dropped; the
   fields each one changed) with the result before and after; and set as an index's
   `default_pipeline` or taken off it. Checked against Elasticsearch 9.5.5: a pipeline as `GET`
   gives it (with `created_date_millis`/`modified_date_millis`) now simulates as Elasticsearch's
   `Pipeline.create` reads it, and `PUT` refuses those dates as a `parse_exception`. Left: an
   OpenSearch-flavor cluster's `_nodes/ingest` lists Elasticsearch's processors, not OpenSearch's.
21. **Compatibility gaps** from the extended suites (5,083 of the 5,541 Elasticsearch passes, 5,244 in all, 46 suites at 100%; #187),
   largest first. Landed: ent-search's last 5 (a `rule` retriever over `rrf`/`linear`, inference
   inside a rule query's organic, workflow-restricted API keys), ES|QL's last 5 (`TOP_SNIPPETS`,
   `CATEGORIZE`, approximation's columns, `LIMIT n BY`, `unsigned_long` past `i64::MAX`),
   file-based service tokens, ES|QL's `METRICS_INFO` and `TS_INFO` (security's last 4, under
   field level security), and OpenSearch Security's `whoami`, `permissionsinfo`, `tenants`,
   `securityconfig`, `audit`, `ssl` and cache flush (`os_security_config.json`). Also landed: runtime
   fields' last tests and `logsdb`'s `_ignored_source` entries, byte for byte (#187). Decided
   2026-11-17: no skip index for `@timestamp` (measured: points answer a logs time window 4-223x
   faster on 2M sorted documents), so `logsdb`'s doc-values skipper test stays failing; and
   platinum's machine learning (278 tests: anomaly detection, data frame analytics, trained
   models) is not built now: semantic search through inference endpoints covers what people use
   it for in search, and the rest is a product of its own. Left: `_ignored_source`'s storage
   cost (its values are stored twice; measure on a logs corpus); downsample's last one (allocation filtering). In the opensearch dialect, pick
   `auto_date_histogram`'s rounding from the bounds as OpenSearch's rewrite does where it differs
   from collecting (roll counts with Elasticsearch's choice in both dialects). Landed: `rank_vectors`
   (#496: platinum 1,065 → 1,080).
22. **Language analysis: what's left.** Every analysis plugin Elastic Cloud ships runs now (42 of 42
   tests). Landed: `analysis-phonetic` (every encoder, Commons Codec's algorithms ported: identical
   codes to Java on 150,000 geonames names), `analysis-stempel` (Polish: Lucene's Egothor stemmer
   and table, identical on 121,000 words) and `analysis-ukrainian` (the Morfologik dictionary
   Elasticsearch ships, read in place; identical token streams on 21,000 lines; the three add 7.9 MB
   to the release binary, nothing to an idle resident set, 4 MiB once all are used), and the CJK
   plugins `analysis-kuromoji` (Japanese), `analysis-nori` (Korean) and `analysis-smartcn`
   (Chinese): Lucene's Viterbi search over IPADIC and mecab-ko-dic (search, normal and extended
   modes, decompounding, user dictionaries, n-best) and smartcn's HMM ported over Lucene's own
   dictionaries, with every tokenizer, filter, char filter and analyzer of the three plugins;
   tokens, offsets, positions and explain attributes identical to Elasticsearch's on 604 sentences
   per language (Tatoeba, with paragraphs past Lucene's 1,024-character buffer) in every mode and
   option, plus edge cases. The dictionaries (12.8 MB compressed in the binary) are decompressed
   only when an index first uses them: an idle node's resident set is unchanged, the first use adds
   24 MiB (Japanese), 38 MiB (Korean) and 5 MiB (Chinese). In-process throughput against Lucene
   10.5.1 on the same lines: Japanese and Korean at parity or ahead (`kuromoji_tokenizer` ~505k
   tokens/s against ~500k, `nori_tokenizer` ~295k against ~280k), `smartcn_tokenizer` behind (~390k
   against ~480k). 26 of 26 tests, listed in `_cat/plugins` and `_nodes/plugins`. And
   `analysis-icu`, 13 of 13: ICU4J 77.1's normalizer, break iterator and Thai, Lao, Khmer, Burmese
   and CJK dictionary engines ported over ICU's own data (every code point through all six
   normalization data sets in both modes, 20,000 random strings, 7,525 char filter lines with
   offsets and 4,579 lines of Thai, Lao, Khmer, Burmese, Chinese, Japanese, Korean and emoji text
   identical to ICU4J and Lucene), `icu_collation` and the `icu_collation_keyword` field on ICU4X's
   collator (orderings identical to ICU4J in 10 configurations over 20,000 words; key bytes differ
   above primary strength), `icu_transform` from rules, the built-in normalization, case, `Remove`
   and `Null` IDs, and the `icu_analyzer`; ICU's data (3.4 MB) is read in place: the release binary
   grows 5.3 MB, an idle `search-dev`'s resident set is unchanged (26 MiB) and using every ICU
   component adds 2.6 MiB. Left: ICU's data-driven transforms (`Any-Latin`, `Hiragana-Katakana`,
   `Han-Latin`, `Latin-ASCII`: ICU's transliteration rule data and its rule features beyond plain
   conversions), custom collation `rules` and `rule_files` for the tokenizer (both need ICU's rule
   compilers); then smartcn's speed.
23. **Elasticsearch's lifecycles: what's left.** Landed in #297: ILM's `shrink`, `downsample` and
   `searchable_snapshot` with Elasticsearch's step graph, `ilm-history-7`, and the data stream
   lifecycle's rounds; what follows is the state before it, kept for the record. The data stream lifecycle (rollover, retention,
   failure stores, the error store), ILM and snapshot lifecycle management (scheduled snapshots,
   retention, `.slm-history-7`, ILM's `wait_for_snapshot`) run now (`api/data_stream_lifecycle.rs`,
   `xpack/ilm_run.rs`, `xpack/slm.rs`; compatibility.md, "Known gaps"). They run time-based work
   at its due time and wake a sleeping cluster only for that. Left: ILM's `shrink` to fewer shards
   and `downsample` (roll has both APIs; the steps that swap the new index in aren't written),
   `searchable_snapshot`, and the `ilm-history-*` data stream.
   The data stream lifecycle's force merges and downsampling rounds aren't run either.
24. **Semantic search in roll's surfaces**: the dashboard's Inference tab lists a cluster's
   endpoints, creates them (OpenAI or any compatible URL, Cohere, Anthropic; the API key sent
   once, sealed, never shown back), tests them with a sample, deletes them, and opens a
   `semantic_text` quickstart in the console. The index browser's mapping view is a field table
   (type, inference endpoint, vector dims, similarity and index type, analyzers, what isn't
   indexed; the JSON a toggle away). An API-keyed endpoint's key can be a roll secret of the project
   whose canvas holds the cluster ("A roll secret" in the tab, `roll search inference create --secret`):
   rolld's `POST /v1/search/clusters/{id}/inference/secrets` reads it as the caller (`reveal`),
   creates the endpoint with it, and makes a `search-inference` sync, so a rotated value is pushed
   to the endpoint (`_inference/{task}/{id}/_update`) within seconds; the sync pins where the
   endpoint sends the key, a digest of its settings, and follows the cluster's id through a
   restore under another name (docs/secrets.md, "roll search's inference endpoints"). Left: the
   same for `s3` snapshot repositories' credentials (item 9); an endpoint whose key follows a
   secret made from the Elasticsearch API (it stays
   as Elasticsearch has it: clients send keys); and MCP tools for the new route (they follow the
   routes; the MCP thread).
25. **Semantic search** (the largest gap against Elasticsearch 9 and Elastic Cloud after machine
   learning). Landed in #265: the rest of Elasticsearch 9's inference services (Azure OpenAI, Amazon
   Bedrock, Google Vertex AI and AI Studio, Hugging Face, Mistral, Voyage AI, Jina AI, DeepSeek,
   watsonx, Alibaba Cloud, SageMaker and `custom`), each matched byte for byte against Elasticsearch's
   upstream requests; roll had `openai`, `cohere` and `anthropic` only, so anyone on Azure, AWS or
   Google couldn't use their own models. Landed (compatibility.md, "Inference" and "`semantic_text`"): the `_inference` API
   (`openai` with `url`, `cohere`, `anthropic`; keys sealed, `roll_net::PublicOnly`; `rate_limit`
   enforced; the preconfigured endpoints as a cluster without ML nodes; the test plugin's services
   on YAML test clusters) and `semantic_text` fields (embedded at index time in batches, chunked,
   stored as `_inference_fields`, `copy_to` sources; `semantic`, `match`, `knn`, `sparse_vector`
   and `exists` on them in `_search`, `_msearch` and templates; the semantic highlighter; `rrf`
   and `linear`'s simplified form; `text_similarity_reranker`). Left: `semantic_text` as a
   multi-field, `index_options` validation, the `embedding` task type and `semantic` field type,
   `random_reranker`, rerankers inside compound retrievers (landed 2026-11-14; the rest is low
   priority).
26. **Integration with the other threads**: on main since #29: previews branch search clusters
   (`scripts/preview-cost.sh`: the branch reads the parent's document, its writes stay in it, the
   service gets its `ELASTICSEARCH_URL`, landing deletes it; previews mask search fields), and
   roll secrets' search link asks for `access: "data"` keys and refuses anything else (#97); since
   #677 a link's `permission` (`read`, `append`) and `names` options (the vocabulary buckets,
   queues and certificates use) ask for a narrower key, and one that comes back with another
   access or other indices is deleted and refused. On
   main since #100: apps services link search clusters through roll secrets' search provider like
   buckets and streams (rolld's `secrets::link_provider("search")`, search's keys route with
   `access: "data"`): an API key with a data-only role, `ELASTICSEARCH_URL` +
   `ELASTICSEARCH_API_KEY`, or on an OpenSearch-flavor cluster an internal user with a data-only
   role of its own, `OPENSEARCH_URL`, `OPENSEARCH_USERNAME` and `OPENSEARCH_PASSWORD`; never the
   cluster's password (checked live 2026-11-16: relinking keeps the credential, unlinking revokes
   it, a prefix applies); on a fleet `Control::call` sends search's own in-process requests to the
   cluster's owner (`cluster::to_owner`). Next: an inference endpoint's key from a roll secret (#134, landed), credentials as `roll://ENV/KEY` references read through roll
   secrets' `resolve_for` (#329) for snapshot repositories and connectors, rebuilt when the
   secret's digest moves, and checking search's routes through MCP's search mode (#80) end to end.
   roll.toml declares a search link (`[databases]`, `kind = "search"`), but its entry takes no
   `indices` or `access` yet (the CLI's `roll apps link search --index --access` does). A flavor switch doesn't carry keys across (an API key isn't
   an OpenSearch user): links made before one are reissued. The fleet test with every product on
   passed (2026-11-13: search 8,077 writes acknowledged and verified, no errors, longest stall
   1.2 s in the rolling restart).
   A cluster's admin password is kept as a project secret from roll's API and CLI (`POST …/password`
   with `secret`, `roll search clusters password --secret ENV/KEY`): rotated, written as the caller, shown
   to nobody.
   Joins the 2026-11-21 category review found: landed since, an apps link narrowed to indices and
   `read` or `append` (#721, through secrets' `names` and `permission` link options), apps' log
   drains into a roll search data stream (#735: ECS documents through `_bulk` with an `append` key
   on `logs-roll.apps-*`), and previews giving a branch only its data credential (#607). Not yet
   built: only a
   unit test covers previews' search branch. The MCP sweep (`pnpm test:mcp-sweep`) runs a
   person's own flow: a project admin signed in, with a token scoped to search, makes a cluster in the
   project, bulk-indexes and finds the document through `/v1/mcp`, and their read-only token is
   refused the bulk. Project members landed in #808
   (`feature/search-members`): search is a member product, so a member's role in a cluster's project
   decides what they do to it through roll-access, a person's own clusters stay theirs, and linking
   two clusters takes administering both ([Who sees a cluster](architecture.md#who-sees-a-cluster)).
27. **Fleet takeover after a SIGKILL**: the fleet test's longest search stall (11.1 s at a
   SIGKILL) is the shared lease TTL (`ClusterConfig::lease_ttl`, 10 s: redis 10.4, nosql 10.6 in
   the same run) plus ~1 s to load the cluster from S3 and replay its WAL. Search's part is the
   load; the TTL is roll cloud's fleet-wide choice.
28. **CI**: the merge gate runs `search-codec`'s lib tests (`rust (search)`, 31-39 s on main
   since the test cut of 2026-11-28, its test step 11-16 s; about 20 s of the job is checkout,
   toolchain and cache, shared by every job). Test gaps a read-only analysis found on 2026-11-22
   (main at d9aecc990), ranked; each test goes in `test:search`, not the merge gate (all landed, each
   failing against its guarded line: (1) with the egress fix in #771, 0d6daf6cc; (2), (3), (4), (7)
   and (8) in #768, 1c2b5e62c; (5), (6), (9), (10), (11) and the unused e2e file's removal in
   #833, f47d36793, whose three fleet findings are fixed in #853 (below); `persist.rs`'s memory-budget flake fixed in
   #766, 9641a1bd6: the test no longer races a second commit, 60 of 60 under load):
   (1) connectors refusing private addresses: every `connectors.rs` cluster sets
   `allow_private_hosts`, so deleting the check fails nothing (now
   `a_connector_never_reaches_a_private_address`); (2) a search link refusing and deleting a key
   wider than asked (`rolld/src/secrets.rs` ~1207, untested; previews' twin is tested);
   (3) previews' `Search::mask` end to end (previews' code, sent to that thread); (4) an apps
   search link narrowed by `names`/`permission` and unlinking revoking its key, and the drain's key
   401 after the drain is deleted (`rolld/tests/secrets.rs`); (5) owner-node jobs across a drain: a
   watch, an ILM rollover and a sync running once on the next owner (`cluster.rs`); (6) ES|QL over a
   remote on another node and a migration reported across a drain (`cluster.rs`); (7) MCP with a
   person's project token against real search (sent to the MCP thread); (8) `roll://` repository
   keys following rotation against real roll secrets (`rolld/tests/secrets.rs`); (9) the
   dashboard's connectors tab and (10) migration wizard as Testing Library flows; (11) `roll
   search docs add|delete`, `synonyms`/`rules list|delete` and `inference test` as lines in the
   existing CLI flows. `rolld/tests/search_cluster_e2e.rs` never runs (no script sets `ROLL_E2E` for
   it) and `fleet_e2e.rs` covers it: delete it or wire it into `test:search --docker`. Tests for (2), (3), (4), (7)
   and (8), in process: `rolld` `secrets.rs`'s `a_search_link_refuses_and_deletes_a_wider_key`,
   `previews/data.rs`'s `a_masked_search_branch_shows_no_original_value` (a text field and its
   `.keyword`, an address in an array of objects, a dotted key, an index `logs.2024`: none in
   `_source`, `_terms_enum` or a terms aggregation on the branch), `tests/secrets.rs`'s
   `an_apps_drain_appends_to_its_own_search_data_stream` (a service's narrowed link, and the
   drain's key revoked with the drain) and `a_repository_key_follows_rotation_and_a_branch_gets_no_protected_key`, and
   `tests/auth.rs`'s `mcp_search_with_a_project_token`. (`search-store`'s mass-recovery
   WAL test flaked on a loaded host: a replay counted itself in the shared replay cache only
   after listing, so one could finish and empty it while the others listed; it now counts first.
   12 of 40 runs on one CPU failed before, 0 of 40 after.) `search-server`'s parked-governor
   test could spin forever when another test's request woke its parker first (it shared the
   process-wide flag): it has its own state and a deadline now (#181). Timing tests assert work,
   not wall time: linear work by CPU time at n and 8n (`search_test_support::assert_linear`),
   bounded work by the thread's CPU time (`cpu_time`), and waits as deadlines that fail with
   what they saw. `search-store`'s cache test waits for a finished download's task to let go of
   its map before each budget check (a reader returns before it does, and until then eviction
   skips the file: a 50 ms hold injected there failed the old test 20 of 20, the new one 0 of
   20), and its progressive download test counts the parts that landed before a read instead of
   timing it (14 of 20 runs failed on one CPU next to busy loops, 0 of 20 after).
   **Known flake under extreme load**: the extended `transform` suite's `transforms_start_stop`
   "start already started transform" expects a second `_start`, sent right after the first,
   to be refused. Elasticsearch 9.5.5 refuses it only while the batch transform's task exists:
   68-201 ms after the first `_start` answered (an empty or five-document source, load 55;
   accepted from 300 ms). Roll stopped it 26-83 ms after the answer, which a client slowed by
   load missed (one run in three at load 35). A batch transform now stays started for 200 ms
   after `_start` answers, or as long as its `_start` took on a slower node (`batch_hold_ms`:
   Elasticsearch's window is the same kind of cluster work, and stretches with load alike):
   196-229 ms measured, refused at 150 ms and accepted at 300 as on Elasticsearch. With the
   suite's search-dev processes and runner pinned to 2 CPUs next to 6 busy loops, a request can
   take over a second, and the test still lost 1 run in 10 (at host loads 63-81; the old build
   passed 10 of 10 there, but at loads 18-50). The suite's minimum (108) holds on a rerun, and
   that load is much harsher than CI's.
   **Found by the fleet tests (2026-11-23), fixed in #853**: (a) ILM didn't
   advance on a node. The job scheduler (`opensearch/jobs.rs`) ran the other jobs first, then
   read ILM's due time again with the clock: an index to move on is due "now", so once the other
   jobs took a millisecond it was past the run's `now`, never due, and the task looped at once
   (unit tests ran within one millisecond). The lifecycles' due times are now read at the run's
   instant (`time::at_sync`), and `sync::run_due` no longer saves the cluster state when it has
   nothing to settle (it saved it on every scheduler run, which is what took the millisecond).
   `cluster.rs`'s `ilm_rolls_an_index_over_on_its_own`: `hot` with `min_age` 0 entered by itself,
   then a rollover after one document. (b) A drain didn't settle a running connector sync: the
   next owner read it `in_progress` and called it abandoned only after `STALE_MS` (5 minutes).
   An unload now records it `suspended` (`sync::suspend`, Elastic's connector service on
   shutdown) and the next load resumes it at once:
   `a_drain_hands_a_running_sync_to_the_next_owner`. (c) A migration copy a drain stopped said
   `"canceled": "by user request"`; a handover's cancel now says "the node handed the cluster
   over" (`search_server::HANDED_OVER`, asserted in `esql_and_a_migration_work_across_nodes`).
29. **Security**: landed in #632 (53a45bd36), a fix for a bypass a #358 review found: a role's document level
   security filter was evaluated with the request's own `runtime_mappings` in scope, so a runtime
   field could shadow the field the filter tests. Security filters (roles, API keys' role
   descriptors, OpenSearch Security's `dls`, a browser key's `filter`) are now built without the
   request's runtime fields on every read path, and a runtime field without a script reads only the
   `_source` its reader may see. #601 (landed, 27a29ffa6: the console decided on the routed API with
   reveal-capable grants, an analysis memory budget per document and per node, one sealing path that
   refuses secrets on a node without `ROLL_SECRET_KEY`, watch secrets bound to their cluster)
   carried the whole-product
   review's fixes. A third, whole-product review on 2026-11-20 (main at 21708aef1) found no
   cross-tenant reach through branches, links or internal calls. Being fixed: Painless memory per
   execution, aggregation memory across the node (#549), observations keyed by name (a reused
   cluster name saw the old one's slow log), a node-wide body budget, and the console answering
   credentials under `admin`. Before it, a second review of what landed since the first (the `_inference` API, `semantic_text`,
   the new retrievers, workflow-restricted keys, service tokens, OpenSearch Security's new
   endpoints, ES|QL's new functions) landed in 7288684b9: `semantic_text` under field level
   security (queries and the semantic highlighter, `copy_to` sources included), an inference key
   given already sealed is sealed again (it was opened and sent to the client's `url`; watches
   already refuse one, connector and Fleet secrets always seal), and chunking, the semantic
   highlighter and `TOP_SNIPPETS` are linear in the text. Sealing binds the kind, not the
   cluster: branches copy a cluster's state under a new id. The two low leftovers are closed: a
   node serving many clusters reads `<path.conf>/service_tokens` only for the clusters its
   operator names in `roll.security.service_token_file.clusters` (the file is the node's, so a
   token in it signed in as `elastic/fleet-server` on every tenant's cluster; a dev-mode node
   serves one cluster and keeps Elasticsearch's behaviour; `search-server` `tests/http.rs`
   `the_nodes_service_token_file_signs_in_only_to_the_clusters_it_names`), and an inference
   call waits at most the node's `roll.inference.max_timeout` (default 120s) whatever `timeout`
   it asks for, retries and the rate limiter's wait included (Elasticsearch waits as long as
   asked; compatibility.md, "Inference"; `search-es` `tests/inference.rs`
   `a_request_waits_no_longer_than_the_nodes_cap_whatever_timeout_it_asks_for`). `roll.security.*`
   node settings are now kept out of `_cluster/settings?include_defaults` as node info already
   kept them. (A simplified `rrf`/`linear` now expands only against indices the caller may read.)
   A third review, of the analysis plugins, found five ways for one tenant to crash or exhaust a
   shared node, and all five are fixed. A deeply nested `UnicodeSet` overflowed the stack: sets
   now nest at most 101 deep, ICU's limit, checked before ICU4X parses them. Beider-Morse
   recursed once per `d'`/prefix: it is now a loop with at most 16 splits over the first 255
   characters. `icu_transform` rule sets such as `a > |a` looped forever: they now stop at ICU's
   loop limit with its error. Kölner/Haase doubled their spellings per match: a token now has at
   most 256 codes. Malformed kuromoji user dictionaries panicked: they are now errors. The caps
   are in compatibility.md, under "Extended suites".
   `s3` repositories read a bucket the tenant writes, so they're bounded and checked like any
   peer's input: repository data stops at 256 MiB inflated (streamed), 8M parsed values (charged
   to the `request` breaker while parsed), 10,000 snapshots and 100,000 indices; a restored
   document's source stops at `http.max_content_length` and is charged to `inflight_requests`
   as its write was; listings stop at 10,000 pages, 1M objects or 64 MiB of keys. A restore
   checks index, alias and data stream names as creating them does, and global state as
   `PUT _cluster/settings` and the template, pipeline and stored script APIs do (templates among
   the snapshot's own). Left, low: a cluster whose `max_body_mb` is over the node's 100mb can
   write documents its restore from a bucket refuses.
   The second review's low finding on background jobs is fixed. Transforms, rollup jobs, watches,
   ILM and SLM ran as the user or API key that set them up, and nothing checked that principal
   again, so a revoked key's ILM delete policy outlived the key. Each run now checks the user or
   key first (`internal::principal_problem`). A gone, invalidated or expired key, or a gone or
   disabled user, fails the run without running anything. Elasticsearch keeps running these jobs
   (checked on 9.5.5); compatibility.md has the difference and what each job type does. The
   dashboard's file import keeps exact numbers and ids and reads files with bounded memory (#103).
   The review of per-person access (#127) found one hole, now closed. A scoped token allowed to
   create clusters in a project could create one with a `parent` outside that project. The new
   cluster is a branch, so the token could read any cluster's indices. That create now also needs
   `write` on the parent, as `…/{id}/branches` does. The rest holds:
   - Every `/v1/search/clusters/{id}/…` call checks the owner. It does so before the fleet
     forwards it, and again on the owner node, behind its gate.
   - Another person's cluster answers the same 404 as a missing one.
   - A cluster's credentials and keys name that cluster only. Remote clusters reach only
     another cluster of the same owner (cross-cluster search, above: refused for anyone else's
     as for a missing one, checked again on every request) or the cluster itself, and reindex
     from a remote is off: the whitelist is empty.
   - `fs` and `url` repositories need `path.repo`, which rolld doesn't set.
   - A person's canvas reaches only their own clusters (`Workspace::trusts`), on every read and
     issue.

   A create, or a branch whose name is taken, answers 409, so a person learns that a cluster of
   that name exists. That is accepted: names are host labels (`<name>.search.…`), global like S3
   bucket names, and the 409 shows nothing else about the cluster. Left, low: a person's
   `GET …/{id}` shows the node id their cluster is loaded on (`status.node`).
30. **Read-only ES|QL for agents** (asked by roll MCP, 2026-11-25: Supabase's and Neon's MCP
   servers lead with read-only SQL, and ES|QL is search's): `POST /v1/search/clusters/{id}/esql`
   (and per index), `read` in the catalogue, every index the query reads (`FROM`, `LOOKUP JOIN`,
   `ENRICH`) authorized against the grant's scope as it plans, sync only, storing nothing; the
   `search_esql` tool and `roll search esql`. Landed in #1111 after five reviews.
31. **Re-embedding an index's own documents** (landed in #1132;
   asked by roll MCP, 2026-11-26): an index whose `semantic_text` field came after its documents
   had no embeddings, and an agent's only way was reading pages and writing them back.
   `POST /v1/search/clusters/{id}/indices/{index}/update_by_query` (`{query?, script?, max_docs?,
   conflicts?, slices?}`, one index by its literal name, run as the index's routes run) with no
   script indexes each document again in place, through the index's pipelines and inference, so a
   new field fed by `copy_to` embeds, metered and limited as any write is (the cluster's own
   `_update_by_query` task machinery, `slices` held to `index.max_slices_per_scroll`).
   `wait_for_completion=false` answers 202 `{task}`, and `GET /v1/search/clusters/{id}/tasks/{task}`
   follows it. In roll's permissions it's a write on the index (a delete with a `script`, which
   can delete), the task a read of the cluster. No MCP tool yet: roll MCP maps them as
   `search_update_by_query` and a wait tool.
32. **Resetting a branch from a copy** (asked by roll previews, 2026-11-26, for search restore
   points): `POST /v1/search/clusters/{branch}/reset {"from": <copy>}` puts the branch's indices
   back to a copy's (previews' masked `Search::snapshot`, or another branch of the same parent
   line) in place, as a manifest swap over shared segments, keeping the branch's id, parent,
   data key, browser keys and origins (pg-control's `reset` with `from` is the model); `write` on
   the branch, on its owner. Re-branching from the copy instead would tangle #1054's key chain
   (the copy as parent, copies of copies). Landed (#1149, #1311); since gap 3 any cluster, not
   only a branch, resets in place, from a copy or to a moment (`at`, [Backups and history](#backups-and-history)).
33. **A Discover screen** (Kibana's and OpenSearch Dashboards' first screen for logs). Slice 1
   landed in #1133: the cluster page's Discover
   (`components/resource/search/discover-place.tsx`, its requests in `lib/search-discover.ts`). A view is an
   index, alias, data stream or pattern (the cluster's own offered from `_resolve/index`), its time
   field from `_field_caps` (`@timestamp`, `timestamp`, else the one the user picks). The query is
   KQL or ES|QL on Elasticsearch-flavor clusters, DQL or PPL on OpenSearch ones:
   - KQL and DQL are sent as the `kql` query, filtered by the range (roll serves `kql` on both
     flavors; OpenSearch Dashboards compiles DQL in the browser, roll's engine reads it). They get
     the documents over time (`auto_date_histogram`; a click on a bar narrows the range).
   - ES|QL is `FROM <view> | WHERE <time range> | <query>` and PPL `source=<view> | where … |
     <query>`, their answers a table.
   - A query the cluster refuses shows its own error.

   The field sidebar lists every field with its type (a `*` when the view's indices map it as
   several) and, on a click, its top 5 values over a sample (`sampler` of 500 documents a shard
   plus `terms`, on its keyword multi-field when the field doesn't aggregate), with + and − to keep
   or leave out a value (the query edited in its own language) and a button to add it to the
   table. The table shows the chosen columns (or the document) newest first, or by a column; a row
   opens the document's JSON. The view, time field, mode, query, range, columns and sort are the
   URL's hash (`#discover?view=…`), to bookmark or share; every request it sends can be shown and
   opened in the console.

   Slice 2 in review (`feature/search-discover-2`):
   - Saved searches (Kibana's saved searches, OpenSearch Dashboards' saved queries): the view,
     time field, mode, query, filters, range, columns and sort under a name. They're opened, saved
     as new or over the one opened (a dot on the button while it differs), renamed and deleted
     from the bar's Saved panel (`components/resource/search/saved.tsx`), and `#discover?saved=<id>`
     opens one (the hash keeps `saved` beside the view, so an edited one reloads edited). They
     live in roll's catalogue per cluster (`search_saved_searches`,
     `crates/search-control/src/saved.rs`; at most 200 a cluster, every part bounded), not in
     the cluster. So they outlive the indices they read, don't show in the tenant's own indices,
     and agents reach them through roll MCP (`search_*_saved_search*`). A branch or preview starts
     with none.
   - Filter pills (Kibana's): + and − in KQL and DQL add a `match_phrase` filter (`must_not` when
     left out) instead of editing the query; a pill inverts or goes. A text field's pill filters
     its keyword multi-field, where the values shown come from. ES|QL and PPL keep the `WHERE`
     line (line breaks and tabs in a value escaped), and a saved ES|QL or PPL search has no pills.
   - Surrounding documents (Kibana's context view): from an opened row, the anchor (highlighted)
     among the 5 newer and 5 older documents, five more a click on either side (that side alone,
     after its last document). They're found by `search_after` from the anchor's own sort values
     (the time field, then `_doc`) both ways, over every time, and as in Kibana the query is
     dropped and the filter pills kept; documents without a time value are left out, as Kibana
     leaves them out. Sort values go back as the cluster's own text, so a `date_nanos` time field
     (past 2^53) stays exact; when any of the view's indices map it as `date_nanos`, it sorts with
     `numeric_type: date_nanos`. `_doc` is per shard, so a "more" that ends between two documents
     of one time and one `_doc` number on different shards can skip the second (Kibana has the
     same tie at the anchor).
   - A field's chart from the sidebar's Visualize, over the whole query and range in one request
     (`components/resource/search/discover-fields.tsx`): a keyword's top 10 values (+ and −), a number's
     spread (`variable_width_histogram`) or a date over time (a bar narrows the range). Beside it,
     the range's documents, the share with a value (`missing`), distinct values (`cardinality`,
     an estimate past 3,000), `min`/`max`, and numbers' `avg`.
   - Times in the table, the histogram, the sidebar and the chart are in the viewer's zone, to the
     millisecond, with the zone shown and a switch to UTC (kept in the browser). Date histograms
     get `time_zone`, so days start at the zone's midnight. The table reads the time field as
     epoch milliseconds from `fields`, so a custom date format in `_source` shows right.
   - The chart's and the surrounding documents' requests are shown and open in the console, one
     at a time, like the view's.

   Slice 3, in review (#1821, the product review's gap 9):
   - Live (the bar's Live, or `live=1` in the hash): a KQL or DQL view with a time field and a
     range up to now, followed as documents arrive, new ones rising in at the top
     (`components/resource/search/discover-place.tsx`, its polls in `lib/search-tail.ts`). A poll searches
     through the table's own route: the view's query, pills and range, newest first, 100 at a
     time, from 10 s before the newest row shown (once 500 rows are kept, nothing older than the
     oldest of them) up to `now+5s` on the cluster's clock. The ahead bound stays under the
     overlap, so a host whose clock runs fast can't lift the cursor past everyone else's lines.
     - Every page leaves out the rows already shown, by index, id and routing (a `must_not` clause
       per index and routing, `_index`, `_routing` and `ids`, so another document of the same id
       still shows: at most 500 ids plus the 300 the poll has read, about 20 KB without routings),
       so each page is "the newest lines not shown yet", new and late alike. There's no cursor to page by: no `search_after`, and no
       `_doc`, whose numbers are per shard and change when segments merge. roll bounds an `ids`
       query by the index's `max_result_window` (10,000 by default): Live needs it at 1,000 or
       more on the view's indices.
     - A poll reads at most 4 pages. One whose last page is still full has left lines unread: a
       gap, shown as a row where the lines are missing ("Lines not shown (1,234 in that range)
       between …", both ends included), counted with one `size: 0` search less the rows kept,
       with Open in Discover for that range. A gap that touches an earlier one joins it, one whose
       lines later polls show is counted again, so it shrinks and goes, and one the 500 cap starts
       cutting into goes with the rows. 4 pages stay under
       the 500 rows kept, so a gap always has the rows from before it underneath.
     - A late line shows when it lands within 10 s of the newest row, and is newer than the
       oldest row kept (at R lines/s the 500 rows hold 500/R s: 5 s at 100 lines/s); older ones
       would go with the 500 cap at once.

     It isn't a strict `search_after` cursor on purpose: a log drain's batch lands after its lines'
     own times, and nothing a search can sort by follows arrival, so reading the overlap again,
     minus what's shown, is what catches late lines. `lib/search-tail-flows.test.ts` runs the cases
     against a simulated cluster (arrival times, per-shard `_doc`, counts): a busy stream, a pause,
     a burst of one millisecond, late lines, a fast host, and a drain's traffic (4 instances × 50
     lines/s, batched each second): every line shown, no gap, 4 searches a poll.

     Every 1.5 s while documents arrive, half again slower each quiet poll to 10 s, to 30 s after
     errors. Nothing polls while the tab is hidden or Live is paused (Pause stops reading, and
     stays available while polls fail; Resume catches up from the newest row). The bar's Live
     button pulses only while Live is following. Live stops after 15 minutes with nothing new,
     and pauses after an hour of following ("Still watching?"), busy or not; its bar says once
     that it keeps the cluster awake. An hour of polls is 2,400 at most, each one search a page
     of new lines: 1 up to about 60 lines/s, 2 at 100, 3 at 150, 4 at 200, plus a count when a
     gap is made or shown lines land in one. So up to about 10,000 small searches an hour on a
     busy stream, metered as any search. The rows hold still (polling
     goes on, new ones counted, "4 new") while the pointer or the keyboard's focus is on them,
     the newest are scrolled out of sight or a document is open. The bar's live region speaks
     only when Live's state changes. Under reduced motion rows appear without rising.
   - Export (the bar's Export): the view's documents as CSV (with a UTF-8 byte order mark, for
     Excel) or NDJSON, the time field (UTC, ISO 8601) and the visible columns (the whole document
     when none is chosen), at most 100,000 rows (`components/resource/search/discover-place.tsx`,
     `lib/search-export.ts`). Pages of 500 go through the same per-index search route as the
     table, so the caller's read access to the view decides (the console's point in time is the
     cluster admin's). The range is pinned on the cluster's clock: the first page reads the view's
     own range up to `now` and resolves the same date math in a `date_range` aggregation; later
     pages read between those numbers. Pages follow with `search_after` on the table's order, the
     time field and `_doc`, sort values sent back as the cluster's text, each from its edge
     inclusively (`_doc` -1) with the ties already written dropped, and past them (from one below
     the last `_doc`, so another shard's document of that number isn't skipped) when a page is
     nothing but those: without a point in time `_doc` is per shard and a merge renumbers
     it, so a strict edge could skip or repeat ties. A view without a time field pages by `from`
     (then `_doc`), to 10,000. The file is written page by page where the browser has a save
     picker (Chromium); elsewhere it's put together in the browser, at most 200 MB (said in the
     panel and when it stops). An export runs outside the panel: closing it, switching to ES|QL,
     clearing the view or leaving the tab doesn't stop it (only Cancel does), and the panel shows
     it again on return; the browser asks before the tab itself closes or reloads while one runs.
     Its panel and Cancel are on its own cluster's Discover, with "Export running on <cluster>"
     on the others. A CSV text cell that
     would start a formula (`=`, `+`, `-`, `@`, a tab or a carriage return) gets a leading `'`, as
     does a header that starts with `@` and reads as a call.
   - An app's logs: a roll apps service's Logs tab links to roll search when the project drains
     its output into a search cluster ([../apps/README.md](../apps/README.md), "Log drains"). It
     opens Discover on the drain's `logs-roll.apps-<namespace>`, filtered to the service
     (`roll.service_id`), the environment and the deployment picked there, the last 15 minutes,
     live (`components/apps/search-logs.tsx`, `appLogsHref`), on the cluster and data stream the
     drains name (`cluster` and `stream` in roll apps' answer, #1826); nothing is asked of a
     cluster (a search would wake a sleeping one). Drains into more than one cluster, or into one
     no longer on the project's canvas, link to the search page instead; drains into more than one
     stream read `logs-roll.apps-*`.

   Left for later: `roll search` commands for saved searches, Kibana's disabled and pinned pills,
   Discover on several clusters at once, and a histogram that follows Live. Smaller items from review round 2:
   - Saved search names still accept a few invisible characters (soft hyphen, Hangul fillers,
     U+180E, U+2800, variation selectors, the tag block): widen `saved.rs`'s `invisible`.
   - The number chart is one tab stop per bar, marked only by its fill. Make it one focusable
     chart with arrow keys.
   - `updated_by` is only in `CREATE TABLE`. Nothing deployed has the table, but a dev or preview
     rolld that ran the round-1 head needs `search_saved_searches` dropped (or an `ALTER TABLE`).
34. **Cross-cluster replication** (Elastic's follower indices, `_ccr`; OpenSearch's
   `_plugins/_replication`; compatibility.md lists it as none): disaster recovery in another
   region, and read-only copies near readers. roll can make a follower cheap: segments are already
   in object storage and branches share them by key, so a follower in the same object store reads
   the leader's segments and replays only its WAL tail, with no copy of the data. The design is
   [cross-cluster-replication.md](cross-cluster-replication.md): the surface to match (both
   references, observed), the follower in the same store, another region's store, promotion,
   security, metering, and the slices to build, starting with a same-store, same-owner follower
   on Elasticsearch's flavor. The design landed in #1402 after three reviews.

   **Slice 1a is built**: `PUT /<index>/_ccr/follow`, `POST …/_ccr/pause_follow`,
   `GET …/_ccr/info` and `POST …/_ccr/unfollow` on Elasticsearch's flavor, between linked
   clusters in one object store. A follower names its leader's segments and replays its WAL tail
   (no copy); it trusts only what the leader's current owner wrote or adopted; a paused or failed
   follower keeps what it applied in segments of its own; garbage collection lets go of a
   follower's hold on its leader's WAL after an hour without progress. The design doc's "Slice 1a
   as built" says what was settled and what waits. Slice 1b (#1607) adds `_ccr/resume_follow`,
   `_ccr/stats`, the leader's mapping, aliases and parse-time settings reaching the follower, and
   the leader's owner telling followers when it ships what they read (polling stays the
   fallback); its "Slice 1b as built" defers `forget_follower` and the retention view to the
   followers routes. Next: OpenSearch's flavor (slice 3).
35. **A point in time for a caller that holds only an alias** (found reviewing #1354). The
   open is authorized on the alias; each search on it is authorized on the concrete indices the
   point in time holds, so a grant on the alias alone gets 403. The context keeps the
   expressions it was opened by, so a search could be authorized on those and take the alias
   bound (`xpack/security/dls.rs`). Then roll's scoped tokens on an alias can page with
   `search_after` on a point in time.
36. **The rest of who-did-what** (the 2026-11-30 product review's gap 2, the part left). The
   cluster's own log keeps 7 days and 32 MiB by operator flags with no export of its own (roll's
   audit log and its sinks have the control-plane entries, not the cluster's own: failed logins
   and denials at the endpoint); `POST /v1/search/clusters/{id}/inference/secrets` (rolld's secrets glue,
   outside search's router) writes no entry of its own, only those of the search routes it
   calls; and a migration's copies run later as roll's own work (its start is the person's
   entry). From #1539's review:
   - *Refused reads aren't coalesced.* Each writes a cluster-log entry, a rolld line and a
     roll-access product row (kept 90 days, sent to the sinks), and on a cluster that isn't loaded
     each entry is an object of its own. Coalesce per cluster, actor and address per minute (or
     keep refused reads out of roll-access), and let the 5 s flusher batch `write_now`.
   - *rolld's in-process calls are recorded as `operator` and skip the allowlist*: previews'
     branch, password and delete calls, secrets' link providers, and
     `POST …/inference/secrets` through `…/request` carry `Operator` and no address. They should
     carry the person's `SignedIn` and `ClientIp` (as `call_status_as` can), or be named `roll`.
   - *A failed forward records nothing.* `api::forward` marks a request as run elsewhere before
     it is sent, so a forward that can't connect or answers 502 (a create with a `parent` or a
     branch while the parent moves) leaves no entry on either node. Mark it only when the answer
     isn't a forward failure.
37. **Elasticsearch 9.6** (gap 13; compatibility.md, [Elasticsearch 9.6](compatibility.md#elasticsearch-96)).
   9.6.0 hasn't shipped: measured against the `9.6` branch at `7c15ea6b5b`, roll passes 3,592 of
   the branch's 3,878 `test/free` tests, fails 32, and skips 254. The 9.6 Python and JavaScript
   clients pass against roll's 9.5.5 as they are. Ranked; sizes are S (a day or less), M (days)
   and L (a week or more):
   1. *Move the target* once 9.6.0 ships (the policy's four steps; S once the rest is done). Until
      then Kibana 9.6 refuses roll, so this is what 9.6 users wait on.
   2. *Changed behaviour* that a 9.6 user hits after the number moves (S each, ~2 days in all): the
      highlighting limits (`index.highlight.max_number_of_fragments` and its errors), the
      ingest pipeline limits (`ingest.pipeline.max_pipelines`, `max_pipeline_size`,
      `max_total_metadata_size`), the `index.number_of_routing_shards` deprecation warning, TSDS on
      the old `metrics` policy preferring the data stream lifecycle, the minimum-lifecycle setting,
      a write-blocked TSDB index sending documents to the failure store, `frozen_transition_status`
      in the lifecycle explain, and six changed error texts. They switch with the number, never
      before.
   3. *ES|QL Data Federation*, on by default in 9.6 (L): `FROM` an S3 dataset, reading
      Parquet, NDJSON and CSV with bounded reads and the data source's settings, plus
      `esql.test_data_source_connection`. roll already validates and
      stores data sources and datasets. Needs the x-pack `esql` suite's 9.6 tests for its gate.
   4. *Slices* (L): `index.slice.enabled`, the `/{index}/{_slice}/…` paths on every document,
      search, bulk, count, by-query and point-in-time API, `_id` scoped by slice, and reindex
      between slices. It's 26 of the branch's tests, and touches routing and ids everywhere.
   5. *The `dense_vector` query* for exact kNN scoring (M; 28 tests), then kNN filters across
      nested levels (S; 10) and unified `dense_vector` value formats (S; 8).
   6. *The new ES|QL surface* (M): `MV_LIKE`/`MV_RLIKE`, `MV_GREATER`/`MV_LESS`, `MV_IN_RANGE`,
      `JSON_STRING`, `TSTEP`, `BUCKET`'s empty buckets, `HIGHLIGHT` and `LIMIT … BY` made GA,
      `approximation_applied`, `unmapped_fields="LOAD_ALL"`, `esql.stats`.
   7. *Columnar index modes' doc values* (L): `doc_values.on_failure`, `multi_value` and
      `nullability`, the unmapped-field sink, `vectordb` mode, and columnar `ignore_above` and
      flattened root values (about 70 tests). Wait for Elastic's docs to call them GA.
   8. The rest, smaller (S–M each): text fields searched without indexed terms (11 tests), the
      roaring bitmap aggregation and `bitmap_terms` on `long`, `index_terms` on `integer`/`long`,
      `knn_eval`, inference's `decision` and `document_extraction` task types, user-managed
      service accounts, and field caps for `passthrough`.
