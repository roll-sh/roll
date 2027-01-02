# roll search: Elasticsearch compatibility

How closely roll search (`crates/search-es`, served by `search-dev` / `rolld`) follows
Elasticsearch 9.5.5. Two sources of truth:

1. **The Elasticsearch YAML REST suites** (`rest-resources` `test/free`, plus
   `elasticsearch-clients-tests`), run by `crates/search-yaml` against roll. The baseline is
   the set of tests that pass on a real single-node Elasticsearch 9.5.5
   (`crates/search-yaml/baseline/es-9.5.5.txt`); a test counts for roll when it passes there.
2. **Differential fixtures**: request sequences replayed against roll and compared with the
   responses a real Elasticsearch 9.5.5 gave, byte for byte after masking values that differ
   by nature (`took`, UUIDs, timestamps): `crates/search-es/tests/rest_fixtures.rs`
   (`tests/fixtures/rest`, admin APIs) and `crates/search-es/tests/doc_fixtures.rs`
   (`tests/fixtures/docs`: documents, OCC, update, bulk, search, aggregations, ingest,
   by-query APIs). Re-capture with `ROLL_ES_CAPTURE=<es url> cargo test -p search-es --test
   doc_fixtures -- --ignored`.
3. **The differential suite, the client matrix and the tools matrix** (below): seeded random
   workloads against roll and a real Elasticsearch side by side, the unmodified official
   clients against search-dev, and the dashboards and log shippers teams already run.

Reproduce the YAML numbers with `scripts/search-yaml-suites.sh roll` (set `ROLL_PORT`).

## Version policy

**What roll tracks.** roll targets one Elasticsearch release and one OpenSearch release at a
time. Today they're Elasticsearch 9.5.5 and OpenSearch 3.9.0 (`crates/search-es/src/version.rs`).
A target is always a shipped release: it has a GA tag and published REST resources. roll never
targets a release branch or a snapshot. The goal is to follow each product's latest minor: start
the suite diff (below) within two weeks of a new minor's GA, and answer the new version within
eight weeks. Until then, roll stays on the minor before. roll hasn't moved its target yet, so the
eight weeks are a goal, not a record. Patch releases don't change the REST API. roll takes the
latest patch when it moves to a new minor, and earlier only when a patch changes something a
client sees (then the fixtures it changes are captured again). 9.5.6 (2026-11-02) and 9.5.7
(2026-11-23) have shipped since 9.5.5.

**What roll answers as its version.** `GET /` gives the target's `version.number` (9.5.5) with
`build_flavor: default`, the release's build hash and date, `lucene_version` 10.5.1, and
`minimum_wire_compatibility_version` / `minimum_index_compatibility_version` 8.19.0 / 8.0.0. The
opensearch dialect gives 3.9.0 with `distribution: opensearch`. The number is a promise about
behaviour: every suite, fixture and client run on this page is measured against that release.
Tools also key on it. Kibana refuses an Elasticsearch older than its own minor, and Beats,
Logstash and libraries read it when they connect. roll's own build never appears there. Fixes and roll's `_roll` extensions ship between targets without changing the
number.

**Clients of a newer minor** (a 9.6 client against roll's 9.5.5). The official clients compare
only the major. They check the `X-Elastic-Product: Elasticsearch` header and send
`compatible-with=9`, so a newer minor's client connects and its existing calls work. A call to an
API or parameter that only the newer minor has gets the answer a real 9.5.5 cluster gives, usually a 400 (`no handler found` or `unrecognized
parameter`). Kibana is the exception: Kibana 9.6 will refuse roll until roll targets 9.6, so keep Kibana on the target's minor. Measured below:
[Elasticsearch 9.6](#elasticsearch-96).

**Clients of an older major** (8.x). 8.x clients send
`application/vnd.elasticsearch+json; compatible-with=8`. roll serves those requests with
Elasticsearch 9's REST compatibility for 8: for example `_knn_search` and `_cat/shards`'
`sync_id`. roll also accepts `compatible-with=7` and serves it as 8, where Elasticsearch 9 refuses
it. Anything outside `compatible-with=7|8|9` is a 400, as on Elasticsearch. 8.x clients without
the header get 9.x behaviour.

**Adopting a new minor.**
1. When the minor ships, fetch its suite (`ES_VERSION=<x.y.z> scripts/search-yaml-suites.sh
   fetch-es`) and run roll against it once. Diff its tests against the current target's: new,
   changed and removed files.
2. Group what fails by feature. Changed behaviour goes first in the README's `## Next`, because
   it reaches existing users the moment the number moves. New APIs follow, ranked, with sizes.
3. Capture the new release's baseline in Docker (`es-baseline`), and capture again the
   differential fixtures and client matrix it changes.
4. Move `version.rs` (version, build hash and date, Lucene, index and transport versions), the
   baselines and the `test-search` minimums together. Do this once roll passes the new baseline
   as fully as it passed the old one, and its changed behaviour has landed. roll answers one
   version at a time: there's no per-cluster choice and no per-version branching in the code.

**What "versionless" means here.** A roll search cluster has no version for its owner to pick,
pin or upgrade. Every cluster runs the fleet's build, and a new target reaches every cluster at
once, with no upgrade window or upgrade assistant. Elastic Serverless is versionless too, but
differently. It reports a fixed `version.number` (8.11.0) with `build_flavor: serverless`, dates
its API (`Elastic-Api-Version`), leaves out the node, shard, snapshot and lifecycle APIs, and
ships ahead of the stateful releases. roll reports the stateful release it reproduces, with
`build_flavor: default` and every stateful API it implements. Tools that check versions see a
stateful cluster of that release.

### Elasticsearch 9.6

**9.6.0 hasn't shipped yet** (checked 2026-12-05). Elasticsearch has no `v9.6.0` tag and no 9.6
REST resources. Its 2026-11-23 releases were 9.5.7, 9.4.10 and 8.19.26. PyPI and Maven Central have
no 9.6 client, and npm has only `9.6.0-unstable` builds. So the numbers below are a preview, taken
from the `9.6` release branches, and the adoption steps start again when 9.6.0 ships. "Universal
Alerting" isn't in Elasticsearch's 9.6 changelog (790 entries) or its REST spec. Its server side
there is Kibana workflow executions stored as queryable data, plus reserved roles for Kibana's
AlertZero workers. ES|QL Data Federation (`FROM` datasets in S3: Parquet, NDJSON, CSV) is
enabled by default in 9.6, in technical preview with an Enterprise or trial license. roll
already serves its `_query/data_source` and `_query/dataset` APIs behind `esql.federation.enabled`,
but querying a dataset isn't implemented (`xpack/esql/datasources.rs`). They're authorized as
Elasticsearch 9.5.5 authorizes them (checked with federation on):
- Data sources take `cluster:admin/esql/data_source/{put,get,delete}`, which only the cluster's
  `manage` and `all` grant.
- Datasets take `indices:admin/esql/dataset/{put,get,delete}` on the dataset's name.
  `create_dataset`, `read_dataset_metadata`, `delete_dataset`, `manage_dataset`, `manage` and
  `all` grant them, and a put also needs the cluster's
  `cluster:admin/esql/dataset/authorize_datasource` (`manage`).
- A wildcard, or naming none, reaches only the caller's datasets.
- Names come from `{name}`, else a `?name=` query parameter, and are read the same way by
  security and the handler. This applies to views too. Names are never trimmed. Trailing empty
  names are dropped first, so `_all,` is `_all`. An empty name before another is Elasticsearch's
  400 `invalid_index_name_exception` "expression cannot be empty". A caller the action isn't
  granted to on any name gets the 403 first, which names the list without the empty names.

Before this, a role with only `monitor` could make and delete both. A data source stores no secret
value today: a put with one gets Elasticsearch's 503, because cluster-state encryption is missing.
Once roll has that encryption, `GET _query/data_source` must answer secret values masked, as
Elasticsearch's does.

*Clients* (2026-12-05, against search-dev, each run from its own image; the clients' scenarios
plus an index template, bulk, search with an aggregation, and an ES|QL query):

| client | version | result |
|---|---|---|
| elasticsearch-py | `9.6` branch at `468dfa0f` (no 9.6 release yet) | pass: the matrix's scenario and the 9.6 checks |
| @elastic/elasticsearch | `9.6.0-unstable.20261123151107` | pass: the matrix's scenario and the 9.6 checks, including the `helpers.esql` records helper |
| elasticsearch-java | none: no 9.6 artifact exists, and building the generated client from its branch isn't cheap | not run |

Neither client checks the server's minor version. Both connect to roll's `9.5.5` without a
warning. Nothing needed a fix.

*The YAML suite.* The 9.6 suite comes from the `9.6` branch at `7c15ea6b5b` (2026-12-05). It's
assembled as `x-pack/rest-resources-zip/build.gradle` assembles `test/free`: `rest-api-spec` plus
the `aggregations`, `analysis-common`, `data-streams`, `ip-location`, `reindex` and `streams`
modules. The same assembly at `v9.5.5` gives exactly the 702 files of 9.5.5's zip. The suite was
downloaded at test time and is never committed. There's no 9.6 clients-tests branch, so the
comparison is `test/free` only:

| `test/free` | tests | roll passes | fails | skipped |
|---|---|---|---|---|
| 9.5.5 (the baseline: 3,611 pass on Elasticsearch) | 3,685 | 3,612 | 0 | 73 |
| 9.6 branch | 3,878 (200 new, 7 removed) | 3,592 | 32 | 254 |

The 9.5.5 run is the same one that gave the gate's total: 3,810 of 3,905 with clients-tests, 0
regressions. There's no Elasticsearch 9.6 image to make a baseline from. So a 9.6 failure means
roll doesn't do what the branch's test expects. A skip means the test needs a 9.6 cluster feature
or capability that roll doesn't claim. Of the 3,678 tests in both suites, roll passes 3,572,
skips 102 and fails 4. Of the 200 new tests, it passes 20, skips 152 and fails 28. The failures
by feature:

- **Slices** (20; `index.slice.enabled`, `/{index}/{_slice}/_doc|_search|_bulk|_count|…` paths,
  and `_id` scoped by slice): `delete_by_query/90_slice_path` (4), `update_by_query/110_slice_path`
  (4), `reindex/52_slice` (10), and `reindex/85_scripting`'s two slice tests. They run because
  9.5.5 already publishes the `index.slice_indexing` feature for its `_slice` routing alias, which
  roll claims. Another 6 tests skip: `index/120_slice` and `search/351_point_in_time_slice`.
- **Highlighting limits** (4): the new index setting `index.highlight.max_number_of_fragments`,
  and new errors for negative and too-large `number_of_fragments`
  (`search.highlight/70_number_of_fragments`).
- **Changed error text** (6): `dense_vector` with `copy_to` (2), a base64 vector of the wrong
  length, a TSDB bulk item whose routing fails, and the `repository_integrity` health symptom (2).
  roll keeps 9.5.5's text until it answers 9.6.
- **Data streams** (2): a write-blocked TSDB backing index sending documents to the failure
  store, and `_lifecycle/explain`'s `frozen_transition_status`.

The 181 tests that skip on 9.6 but are new or passed on 9.5.5, by feature, largest first: the
`dense_vector` query for exact kNN (28), `index.mapping.doc_values.on_failure` (22), and doc
values' `multi_value` / `nullability` attributes (17). Then columnar index modes' unmapped-field
sink and `vectordb` mode (11), text fields searched without indexed terms (11), `_source` of
columnar-stored and non-indexed vectors and flattened fields (11), kNN filters across nested
levels (10), columnar `ignore_above` and flattened root values (10), and unified `dense_vector`
value formats (8). Then slices (6), text doc values without the feature flag (5), field caps for
`passthrough` (4), and 38 more across recovery stats, profile's rescore, duplicate dynamic
template warnings, template simulation, data stream index modes, the lifecycle explain and
restores over open indices.
The 9.6 REST spec also adds `esql.stats`, `esql.test_data_source_connection`,
`inference.decision`, `inference.document_extraction`, `knn_eval` and the user-managed service
account APIs (`security.put_`/`delete_user_managed_service_account`,
`security.query_service_accounts`). No `test/free` test covers them. What's worth doing is
ranked in the README's [Next](README.md#next), item 37.

## Totals

- Tests run: 3905; passed 3809, failed 1, skipped 95.
- Of the 3808 tests that pass on Elasticsearch 9.5.5 (and run here), roll passes **3808** (100%); every x-pack clients test passes.
  <!-- test-search: roll >= 3810 -->
- Elasticsearch's module, plugin and x-pack YAML suites outside `test/free` (67 suites, 6,349 tests;
  [Extended suites](#extended-suites-modules-plugins-x-pack) below): roll passes 5,244, **5,083 of
  the 5,541** that pass on Elasticsearch 9.5.5 (92%), each run like its suite's own test cluster (a
  full run of every suite at `1dce30b61` plus the dot-prefix warnings, 2026-11-14; `lang-mustache`,
  `rank-eval`, `ilm`, `eql`, `slm`, `searchable-snapshots` and `snapshot-repo-test-kit` rerun since, and the `analysis-phonetic`, `-stempel`, `-ukrainian`,
  `-kuromoji`, `-nori`, `-smartcn` and `-icu` plugins added; `logsdb` and runtime fields rerun on
  2026-11-17). 46 suites pass every test
  Elasticsearch passes. What's left, largest first: x-pack
  `platinum` (1,080 of 1,412; machine learning is most of it), plugins roll doesn't ship
  (`mapper-annotated-text`, `-murmur3` and `-size`, `ingest-attachment`, `ingest-otel`, `prometheus`), `apm-data`'s templates and
  pipelines (1 of 26), cross-cluster replication (follow, pause, info and unfollow between
  linked roll clusters in one object store; resume, stats, auto-follow and `forget_follower` not
  yet; its YAML suite needs a remote to the cluster itself, which roll's links don't make),
  `mapper-unsigned-long` (33 of 34: a `terms` aggregation across `long` and `unsigned_long`
  indices), `logsdb` (233 of 234: the `@timestamp` doc values skipper, measured and declined; see
  [`logsdb` and runtime fields](#logsdb-and-runtime-fields)). In `platinum` besides machine learning:
  `geo_shape` runtime fields, `geo_bounds` of shapes crossing the dateline, dateline-crossing
  `geohex` cells in the `geo_grid` processor, synthetic `_source` order of `counted_keyword` values.
- The OpenSearch 3.9.0 suite (opensearch dialect): 1455 of 1506 pass — every test that passes
  on a real single-node OpenSearch 3.9.0 (`crates/search-yaml/baseline/opensearch-3.9.0.txt`,
  re-checked against OpenSearch 3.9.0 in Docker); the other 51 are environment skips
  (`opensearch-3.9.0.skips.txt`). Dialect differences are also pinned by differential fixtures
  captured from OpenSearch (`tests/fixtures/rest/os_*.json`), and the unmodified opensearch-py
  and opensearch-js clients pass their product check and scenario (`tests/search/clients`).
  <!-- test-search: roll-os >= 1455 -->
- The OpenSearch 3.9.0 distribution's plugins ship one YAML REST suite, the SQL plugin's
  (`opensearch-project/sql` `integ-test/src/yamlRestTest`: PPL issue regressions, `ppl`,
  `api`): 204 of 204 pass on a real OpenSearch 3.9.0
  (`crates/search-yaml/baseline/opensearch-3.9.0-sql.txt`), and roll passes all 204
  (`scripts/search-yaml-suites.sh roll-os-sql`). roll's PPL engine
  (`search_es::opensearch::ppl`) implements `_plugins/_ppl` (jdbc, csv, raw and viz formats,
  `profile`, `analyze`), `_plugins/_ppl/_explain` (Calcite-style plans with the pushed-down
  query), `_plugins/_ppl/_grammar` (the plugin's bundle) and `_plugins/_query/settings`, with
  the plugin's schema order and types, error bodies (text/plain, `org.json` layout) and the
  commands `search`, `where`, `fields`, `eval`, `stats`, `eventstats`, `streamstats`, `sort`,
  `head`, `rename`, `dedup`, `top`, `rare`, `bin`, `timechart`, `chart`, `rex`, `parse`,
  `spath`, `patterns` (simple_pattern and brain), `lookup`, `join`, `append`, `appendpipe`,
  `transpose`, `fillnull`, `reverse`. Filters and `head` right after the source become the
  scan's query and size (point-in-time paging past `max_result_window`, `@timestamp` index
  pruning), as the plugin pushes them down; pinned by `os_ppl.json`. Gaps: `_plugins/_sql`
  (SQL), commands outside the suite (`kmeans`, `ml`, `trendline`, `appendcol`, `expand`,
  `flatten`, `graphlookup`, `multisearch`, `timewrap`, ...), aggregation pushdown (aggregations
  run over the scanned rows, with the pushed-down `sum`'s double arithmetic emulated), and
  explain plans beyond the common shapes. <!-- test-search: roll-os-sql >= 204 -->
  k-NN, neural-search, ISM, alerting,
  asynchronous-search, observability and security test their REST APIs with Java
  integration tests only, so their behaviour is pinned by the differential fixtures here.
- Beyond the YAML suite, the opensearch dialect implements the k-NN plugin every OpenSearch
  distribution bundles: `knn_vector` mappings (validation and printed form as OpenSearch's,
  flat fields without `index.knn`), derived `_source` vectors, the `knn` query (per-segment `k`
  on the native engines, lucene's global `k`, filters, radial `max_distance` / `min_score`,
  float / byte / binary / half_float vectors, l2 / cosinesimil / innerproduct / hamming) and the
  `knn_score` script, pinned by `os_knn.json` (208 steps captured from OpenSearch 3.9.0);
  k-NN explanations (approximate, exact filtered, radial, disk-based; faiss and lucene engines),
  `_validate` texts and profiles (`KNNQuery`, `LuceneEngineKnnVectorQuery`, concurrent segment
  search for k-NN queries as the plugin's decider votes) by `os_knn_explain.json` (33 steps);
  the node APIs `_plugins/_knn/stats` (every stat, filters, node selection, request counters
  and the graph-cache ledger), `warmup` and `clear_cache` by `os_knn_api.json` (60 steps).
  Not yet: `l1` / `linf` approximate search (only through nmslib, rank by L2), trained models
  (`model_id`, `_plugins/_knn/models/*`), the k-NN painless functions (`l2Squared`, …).
- The bundled neural-search plugin's hybrid search: the `hybrid` query (up to five
  sub-queries, `filter` pushed into each, `pagination_depth`), the search pipelines'
  `normalization-processor` (`min_max` with lower / upper bounds, `l2`, `z_score`, `rrf`;
  arithmetic / geometric / harmonic means with weights) and `score-ranker-processor` (`rrf`),
  named, inline or index-default; the raw per-shard format without a processor, totals and
  aggregations over the sub-queries' union, `min_score`, field sorts, `explain` (with the
  plugin's double normalization) and `hybrid_score_explanation`, `HybridQuery` profiles, and
  the errors (nested hybrid, scroll, dfs, `from` without `pagination_depth`, ...): pinned by
  `os_hybrid.json` (111 steps on one and three shards, float-exact against OpenSearch 3.9.0).
  `collapse` picks the same groups but scores them from the full sub-query lists (the plugin
  normalizes collapsed lists).
- `_id` fielddata (`indices.id_field_data.enabled`, on by default in OpenSearch, off in
  Elasticsearch): sorts, `search_after`, keyword aggregations (`terms`, `composite`,
  `multi_terms`, `cardinality`, `value_count`, `significant_terms`; `min`/`range` refuse the
  `_id` type), `docvalue_fields` and, in OpenSearch, `doc['_id']` in scripts read `_id` through
  sorted doc values rebuilt from its terms on first use (search-codec `UNINVERTED` fields, no
  index-time cost). Elasticsearch adds its deprecation warnings and keeps refusing scripts.
  Collapse takes keywords and numbers only in both dialects, with each dialect's message.
  Scripts of aggregations, runtime fields and `_execute` follow the setting too; `_id`
  fielddata shows in fielddata stats and `_cache/clear?fielddata` releases it from them.
- Sorting across indices that map a field differently: per-shard value formats,
  `numeric_type: long` truncating floating fields, Elasticsearch's `SortFieldValidation`
  (integral and floating types merge as doubles, other mixes fail), the `unsigned_long` mix
  refused in both dialects, and OpenSearch's cast failures (`es_sortmix_meta.json`, 124
  steps; `os_fixes_r4.json`). Data stream backing indices are named without a date in the
  OpenSearch dialect. OpenSearch's `filter_path` exclusions drop the containers they leave
  empty, its `fields` option skips metadata fields, and field sorts take no `format` there.
  Script fields leave `_source` out unless asked for (search and `top_hits`, which now runs
  its `script_fields`). Pinned by `os_id_fielddata.json` (73 steps) and `es_id_fielddata.json`
  (65 steps, captured from a private Elasticsearch 9.5.5 since they change a cluster setting).
- A JSON number as a date field's value in a `range`, `term`, `terms` or `match` query (and so
  in a `_field_caps` `index_filter`): Elasticsearch 9.5.5 reads it as epoch milliseconds
  whatever the field's format (`date_numeric_query_value.json`), OpenSearch 3.9.0 reads its
  digits through the field's format, so `gte: 2019` on a default date field is the year 2019
  and a `yyyy-MM-dd` field refuses `3` (`os_date_numeric_query_value.json`).
- A `terms` query's bitmap (`"value_type": "bitmap"`): roll counts its numbers against
  `index.max_terms_count` (at most 10,000,000 of them, however high it's set), and refuses one
  whose runs overlap or aren't sorted.
- Index State Management (`_plugins/_ism/*` and `_opendistro/_ism/*`): policy CRUD with the
  plugin's normalized form, sequence-number concurrency and every validation message,
  `ism_template` conflicts and auto-management of new indices and backing indices, and
  `add`/`remove`/`change_policy`/`retry`/`explain` over index expressions, pinned by
  `os_ism.json` (115 steps from a fresh OpenSearch 3.9.0). Every cluster state change is
  swept like the plugin's coordinator (resized, restored, rolled-over and data stream indices
  are managed or released; templates apply to indices created after their last update;
  exclusion patterns; the restricted config index), templates are validated (a pattern over 255
  bytes is refused too, roll's own bound: an index's name is no longer) and conflict
  checked by pattern-automaton intersection, explain-all and the policy list honour
  `size`/`from`/`sortField`/`sortOrder`/`queryString` with the plugin's errors, and the action
  parsers' validations match (`os_fixes_r4.json`, 363 steps). Policies run: a job scheduler
  per cluster sleeps until the next due job (`plugins.index_state_management.job_interval`
  minutes with the job scheduler's jitter; no timer at all without managed indices) and runs
  the plugin's `ManagedIndexRunner` decisions (initialization, state/action/step selection,
  transitions on doc count, size, index age, cron, rollover age, alias presence and state age,
  retries with exponential/constant/linear backoff, action timeouts, `allow_list`, policy
  version conflicts, safe and transition-time `change_policy`, `retry` with a start state,
  disabling completed and failed jobs, error notifications) with the actions rollover
  (conditions report, `any_of`, `copy_alias`, `prevent_empty_rollover`, data streams), delete,
  read_only, read_write, replica_count, force_merge, close, open, index_priority, allocation,
  alias and snapshot (deny list, mustache names), and the history index
  `.opendistro-ism-managed-index-history-*`. Explain prints state/action/step/info exactly as
  OpenSearch does (`info` in Java `HashMap` order), `POST` explain takes the `filter` body,
  and explicit index lists come back in the plugin's `HashMap` order. Pinned by
  `os_ism_run.json` (42 steps), `os_ism_rollover.json` (25) and `os_ism_actions.json` (24),
  captured from OpenSearch 3.9.0 with job runs forced as the plugin's tests force them
  (`ism_run` steps). Not run: shrink, rollup, transform, search_only, convert_index_to_remote
  and stop_replication (their steps fail with a cause saying so), and notification
  destinations and channels (roll sends no notifications: the step fails with that cause). An unloaded serverless cluster runs its due jobs when it wakes.
- Snapshot management (`_plugins/_sm/policies`: create, update with `if_seq_no` and
  `if_primary_term`, get, list with `from`/`size`/`sortField`/`sortOrder`/`queryString`, delete,
  `_start`, `_stop` and `_explain` over name lists and patterns): the plugin's stored form
  (`<name>-sm-policy` in `.opendistro-ism-config`, sharing ISM's sequence numbers; a deletion
  without a schedule takes the creation's; `min_count` defaults to 1; `snapshot_config` in Java
  `HashMap` order), every validation message (cron, time zone, counts, `max_age`,
  `time_limit`, repository, notification channel, the strict mapping of `schedule`) and the
  config index's absence, pinned by `os_sm.json` (90 steps from a fresh OpenSearch 3.9.0).
  Policies run on SLM's scheduler, waking only for the ticks of the plugin's one-minute job
  that have work: creation `CREATION_START` → `CREATING` (the snapshot
  `<name>-<date_format in timezone>-<8 characters>`, lowercase, with `metadata.sm_policy`) →
  back with `latest_execution` `SUCCESS`; deletion of the policy's snapshots past `max_count`,
  or older than `max_age` beyond `min_count`, through `DELETING`; a failing step `RETRYING` on
  the next three ticks (`retry.count`), then `FAILED`; messages and the explain fields as
  OpenSearch 3.9.0 writes them (watched against it tick by tick). Snapshots are taken and
  deleted as the user who stored the policy. Not run: `time_limit` (stored and returned) and
  notifications (none are sent). OpenSearch's YAML suites have no snapshot management tests
  (the index-management plugin tests it in Kotlin).
- Alerting (`_plugins/_alerting`, with the `_opendistro/_alerting` aliases): monitors
  (create, update with `if_seq_no`/`if_primary_term`, get, delete, `_search` over the monitors
  only, `_execute` by id or inline, with `dryrun`), stored as the plugin stores them (the
  `{"monitor": …}` document of the hidden `.opendistro-alerting-config`, its query printed in
  OpenSearch's form, composite defaults, trigger and action ids kept or made, `schema_version`
  0 on create and 9 on update), and their validation messages. Query-level monitors (painless
  conditions over `ctx.results`), bucket-level monitors (`buckets_path` values as `params` per
  bucket of `parent_bucket_path`, the trigger's `bucket_indices` in the response, one alert per
  bucket) and document-level monitors (query strings over the documents written since the last
  run, by `_seq_no` per shard; `query[id|name|tag=…]` expressions with `&&`, `||`, `!`; one alert
  per document). Alerts are `.opendistro-alerting-alerts` documents routed by monitor: `ACTIVE`,
  `ACKNOWLEDGED` (`_acknowledge/alerts`, with the plugin's per-id failures), `ERROR`, and
  `COMPLETED` or `DELETED` moved to `.opendistro-alerting-alert-history-<date>-1` behind its
  write alias; `GET …/monitors/alerts` reads both with `monitorId`, `alertState`,
  `severityLevel`, `searchString`, sorting and paging. Actions render their mustache subject and
  message, send through a notification channel, and are throttled per alert
  (`action_execution_results`, saved with the alert before anything sends); at most 50 alerts
  per trigger and run get actions (`plugins.alerting.max_actionable_alert_count`'s default), a
  monitor keeps at most 10,000 unacknowledged alerts (a document-level run that would pass it, over
  all its triggers, makes none, keeps its position and records why on the monitor), and a
  document-level run reads at most 1,000 documents per shard (the rest next run). A monitor takes
  one input and at most 10 triggers, as 3.9.0 does (`plugins.alerting.monitor.max_triggers` isn't
  read, and an inline `_execute` is held to 10 too, where 3.9.0 runs more); a trigger takes at most
  10 actions (roll's bound: 3.9.0 takes any number), and one run renders at most 8 MiB of
  subjects and messages, charged to the request breaker (past it, an action answers an error and
  doesn't send; nothing more is rendered). Putting a document-level monitor again keeps its
  position, as 3.9.0 does; only after a capped run does a put start it over at what's searchable
  then (the skipped window is recorded on the monitor). An acknowledged document-level alert moves
  to the history at once, as in 3.9.0. Interval schedules take any `ChronoUnit` as the
  plugin does, but roll runs a monitor at most once a minute (a 30-second interval runs every
  minute). Monitors run on the cluster's job scheduler (owner only,
  off its loop, surviving unloads; a run that fails backs off), as the user who stored them at
  that user's rights now; a document-level monitor's position moves only over documents a search
  returned, and after a reload resumes no later than what the shard opened with from durable
  state. The alerting and notification indices are restricted (system indices in OpenSearch) and
  made without index templates; one that gets an ingest pipeline or an alias the plugin didn't
  make is refused until that's removed. A monitor document written outside the API (or differing
  from the monitor the API built, by digest) never runs; a run is authorized as its creator as
  they were when it started, and one whose creator can't act is refused; the indices keep no
  creator (an alert's `monitor_user` is always the empty user). An interval past a Java `int`
  is refused, and one too long for a time never comes due. A branch's copies of its parent's monitors
  are paused until put again. Notifications (`_plugins/_notifications`: configs CRUD and listing,
  `channels`, `features`, `feature/test`): webhook, Slack, Chime, Teams and email channels send,
  through the egress check (public addresses only unless `roll.notifications.allow_private_hosts`).
  An `email` channel sends one message per recipient (its `recipient_list`, then its
  `email_group`s') through its `smtp_account`, each with its own `email_recipient_status` and the
  channel's `207 Errors` when some failed, as 3.9 reports them (checked against 3.9.0 with a fake
  SMTP server); an `smtp_account`'s `host`, `port` and `from_address` and every recipient are
  checked when it's stored (`Invalid email address`). **Differences:** the account's credentials
  are OpenSearch's keystore settings `opensearch.notifications.core.email.<account name>.username`
  and `.password`, which roll takes through `PUT _cluster/settings` (persistent; sealed, printed
  `::es_redacted::`, as Watcher's above), and both are required; `method` must be `ssl` or
  `start_tls` (`none` fails the message: roll sends mail only over TLS), the port 465, 587 or 2525,
  and certificates are verified; messages count against the cluster's email rate limit (Watcher's
  above), and one message to all the channel's recipients takes at most 60 s (a recipient past it
  gets a failed status, unsent). The credentials are bound to the `smtp_account`'s host and port
  when they're set (the account must exist first): a config pointed at another server fails
  until they're set again, and no second `smtp_account` may take a name another has (the
  credentials are keyed by it), where OpenSearch's keystore follows the name. The settings
  update's `bound_to` names the server they were bound to; check it before setting them again for
  an account that was pointed elsewhere.
  **Difference:** a channel's URL and headers are sealed at rest and never answered in the clear:
  `GET` prints the URL as `<scheme>://<host>[:<port>]/::es_redacted::` and header values as
  `::es_redacted::` (the plugin prints them), and an update that sends them back keeps the
  stored URL for the same scheme, host and port, and a stored header only when the URL, the
  method and the header names are all unchanged. A redacted URL is kept only with the same method and header names too. A channel can't set
  `Host` (OpenSearch takes one), a header name that isn't an HTTP token or a value with a line
  break; neither can a watch's
  `headers`. Pinned by `os_alerting.json` (63 steps
  from a fresh OpenSearch 3.9.0; the configs' `url` and `header_params` masked where roll
  redacts them). Not yet: workflows, cluster-metrics and PPL monitors, findings and comments,
  SNS channels and SES accounts, the legacy destinations API, bucket-level `action_execution_policy`
  scopes other than per alert, the alert history's rollover and retention (one dated index,
  kept), and the aggregation printer beyond composite defaults (other aggregations are stored as
  given).
- OpenSearch's Search Relevance Workbench (`_plugins/_search_relevance/*`, `os_srw.json`, 43
  steps, and `os_srw_stats.json`, 24, from a fresh OpenSearch 3.9.0):
  - **Stores.** Its six stores, each made on first use with the plugin's mapping (one shard,
    `auto_expand_replicas: 0-1`, no pipeline); a delete makes its store too, as the plugin's
    does. As system indices are under OpenSearch's security plugin, they change only through
    `_plugins/_search_relevance`: any other write (documents, `_bulk`, by-query, `_reindex`
    into one), mapping, settings or block change answers 403 `cluster_block_exception`, and a
    store can't be cloned, split or shrunk. Its marker is a private setting: no creation,
    `_settings`, template or restore (`index_settings` and `ignore_index_settings` refuse roll's
    own private settings) sets or removes one. A store restores as one only under its own name,
    from the cluster's own repository or a node's file system (a bucket's snapshot never brings
    back roll's private settings), with the settings it was snapshotted with and its pipelines
    `_none` whatever the snapshot says; restored under another name it's a plain index. A
    backup of the stores in a bucket of one's own therefore restores as plain indices: delete
    them (the Workbench makes its stores again) and put the query sets, configurations and
    judgment lists again through the Workbench. No ingest or search pipeline
    runs on a store, a template's included. A store's `…/_search` searches the store itself,
    never an alias or data stream of its name. Deleting a store is allowed (the Workbench
    makes it again); an index of a store's name made some other way is refused (409), never
    read or written.
  - **Answers.** A collection's `GET` is the store's own search response, newest first (with a
    special empty answer before the store exists), and `GET …/{id}` its one hit. Also: 404
    `resource_not_found_exception`, the 500 for an id before its store exists, `…/_search`, and
    the plain-text 403 under `plugins.search_relevance.workbench_enabled: false`.
  - **Query sets.** `PUT` manual sets (other samplings refused); `POST` `topn`, `random` and
    `pptss` from `ubi_queries` (409 without it, checked before the sampler), read as the caller.
    Past `plugins.search_relevance.query_set.maximum` (queries, or `querySetSize`), the plugin's
    plain-text 403 "Query Set Limit Exceeded.".
  - **Search configurations** with `%SearchText%`, on an index that exists (400 otherwise, as the
    plugin answers), their `searchPipeline` applied to each search.
  - **Judgments.** `IMPORT_JUDGMENT`, and `UBI_JUDGMENT` with `clickModel: coec` from UBI's events
    read as the caller through a scroll (the same COEC as roll's judgments from clicks:
    OpenSearch's ratings to the digit). An unknown click model is stored `ERROR`.
  - **Experiments.** `POINTWISE_EVALUATION` (exactly one configuration) and `PAIRWISE_COMPARISON`
    (exactly two), run as the user who made them, with the plugin's metrics:
    - pointwise: relevant means the query's highest judged rating; precision over the hits
      returned; nDCG's ideal from every judged rating;
    - pairwise: Jaccard, RBO at 0.5 and 0.9 normalized by its depth, and the shared share.
    Each experiment's variant and result documents are stored too, in pages as the run makes
    them, and are all searchable before the experiment is marked done; a search of the results
    store may see some of a running experiment's earlier (another run's refresh makes them
    visible), and a run that fails, or whose experiment is deleted, deletes them again. A run is a cancellable task (the node keeps the
    cluster loaded for it), taken before its `PUT` reads anything: at most 4 run at once per
    cluster (429 past that, however the `PUT`s race). Its maker's access is checked before each
    search; deleting the experiment cancels it and nothing more is stored. A run is bounded when
    it starts: its query set as stored within `query_set.maximum` (the plugin's 403), at most
    200,000 hits (queries × configurations × `size`, 400 past that), at most 10 judgment lists,
    none named twice (400, before any is read), each at most 32 MiB of JSON, measured before it's
    parsed (an import or a UBI build past that is refused, and nothing is stored), and what it
    holds charged to the cluster's request breaker, the most a read can bring before each read.
    A UBI build charges its events' text as it reads them; at most 2 run at once per cluster.
  - **Store searches** (`…/_search`) read only the store: a body with a terms lookup, an indexed
    shape, a stored percolated document, `more_like_this` documents or a `wrapper` is refused
    (400), since the plugin's store search runs with the plugin's own authority.
  - **Not copied.** The plugin's run order: it stores results and pairwise snapshots in the order
    its runs finish, which the fixture masks. Its null-pointer 500s for missing fields: roll
    answers 400 naming the field. Like the plugin, a search configuration's index and a UBI
    events index are checked against the cluster's indices, not as the caller: a caller without
    read on one learns that it exists (and whether it has UBI's fields), nothing of its
    documents.
  - **Stats.** The seven counters since the cluster loaded and `cluster_version`, a stat filter
    (400 for an unknown one), `include_metadata`, `flat_stat_paths`, and the plain-text 403 under
    `stats_enabled: false`. Only accepted work counts. The node filter is ignored, as OpenSearch
    ignores it.
  - **Interrupted runs.** An experiment its node stopped running stays `PROCESSING` on the
    plugin. roll marks it `ERROR` when the cluster loads again, leaving alone a run registered on
    the node (started as it loaded), and only as an update of the version it found: a run that
    ended since, or an experiment deleted since, stays as it is.
  - **Not run.** `LLM_JUDGMENT` (an ML Commons model, sending documents to a model provider),
    `HYBRID_OPTIMIZER` (neural-search hybrid pipelines) and scheduled experiments: each answers
    400.
- OpenSearch search request extras (`os_search_ext.json`, 21 steps): `phase_took`,
  `cancel_after_time_interval`, the bundled plugins' `ext` sections (`rerank`, `ml_inference`,
  `ubi` with its response `query_id`; other names fail as OpenSearch fails them), the `template`
  query, search-time `derived` fields (run as runtime fields: `text` ones are not analyzed,
  sorting on them works where OpenSearch refuses), and no `runtime_mappings`.
  `verbose_pipeline` (URL parameter or body field) reports every processor's run in
  `processor_results` (request processors' input and output as `SearchSourceBuilder` prints
  them after the plugin's `HashMap` conversion, response processors' hits before and after),
  and response processors that rewrite `_source` leave it in `HashMap` order, a truncating one
  adds the empty `profile` OpenSearch adds (`os_verbose_pipeline.json`).
  `os_errors.json` pins OpenSearch's field caps, error metadata
  order, missing-index resources, can-match/DFS sort failures and stats shapes;
  `os_search.json` its suggestion order, nested inner hit sources, t-digest 3.3 percentile
  ranks, significant terms background and `_msearch` header rules.
- The Security plugin (`xpack::security::opensearch`, on roll's one security evaluator):
  `_plugins/_security/api/internalusers`, `roles`, `rolesmapping`, `actiongroups` and `tenants`
  (GET, PUT, DELETE, PATCH with JSON patches), `api/account` (GET, and PUT for one's own
  password), `api/permissionsinfo`, `api/securityconfig` (GET; changes refused, as
  `allow_securityconfig_modification` is off by default), `api/audit` (GET, PUT, PATCH, with
  `AuditConfig`'s defaults under a PUT and its validation; it decides what the cluster's audit
  log records, below),
  `api/ssl/certs` and `api/ssl/*/reloadcerts` (refused: the plugin's super admin only), `whoami`
  (`No security data`: plain HTTP has no certificate), `api/cache` (DELETE forgets verified
  passwords), `authinfo` and `health`, also under `_opendistro/_security` (but `whoami`). Answers, validation (keys, types,
  zxcvbn password strength with the plugin's defaults, Jackson's errors for bad nested
  entries), static and reserved entries (the distribution's 54 roles and 26 action groups;
  `admin` is the cluster's owner, `all_access` is mapped to its backend role; the demo users and
  their published passwords are left out), the REST API's access rule (`all_access`,
  `security_rest_api_access` or `restapi:admin/*`; roles granting `restapi:` permissions need the
  plugin's super admin, which roll has none of) are pinned by `os_security_api.json` (87 steps),
  `os_security_config.json` (52 steps) and `os_security_auth.json` (46 steps). A user's roles are its `opendistro_security_roles` and
  the mappings naming it or its backend roles (wildcards, `and_backend_roles`); action groups
  expand to action patterns and `${user.name}`-style variables fill index patterns and DLS (in a
`dls` query `${user.roles}` and `${user.securityRoles}` outside a string are a list of quoted
strings, so `{"terms": {"tenant": [${user.roles}]}}` reads the tenants named by the user's
backend roles; inside a string they stay the comma-joined text). The
  plugin's authorization: its 403 (`no permissions for [...] and User [...]`), the composite,
  scroll and reindex actions checked as cluster actions (then their items on their indices: a
  reindex's search of its source and each of its writes), no narrowing of wildcards to permitted
  indices, `indices:admin/create` for writes that create an index, bulk items naming both
  actions, a by-query `refresh=true` refused after its writes, a plain `Unauthorized` 401.
  Document and field level security and masked fields (BLAKE2b with
  `plugins.security.compliance.salt`, `::/regex/::replacement` and `::SHA-256`/`::SHA-512`
  rules; over several roles, the restricting roles' union: a role with `dls`, `fls` or
  masked fields restricts whatever the user's other roles grant, as OpenSearch does with
  `plugins.security.dfm_empty_overrides_all` at its default, false, which roll doesn't
  read; the aggregations that answer from `_source`, `significant_text` with `source_fields`
  and `top_hits` under `nested`, read it as the reader may: no term of an excluded field, a
  masked field's hashes; an `fls` exclusion reaches everything under what it names: `~addr`
  hides `addr.street` from `_source`, `fields`, doc values, queries and aggregations, `~t`
  its sub-field `t.kw`, and an excluded field whose source value is an object, a geo point,
  a shape, a range or a completion input, is gone from `_source`; an object whose leaves a
  pattern excludes stays as `{}`, as in `~flat.*` answering `"flat": {}`; and a
  `flat_object`'s root is hidden from queries by an exclusion of what is under it, since
  OpenSearch searches the root through `._value`) by `os_security_dls.json` (62 steps). An
  include list that names an object shows what is under it to whatever reads the index
  itself, as OpenSearch 3.9.0 does: `fls: ["name", "addr"]` leaves `addr.city` searchable,
  aggregatable, sortable, a doc value field and in field caps, while `_source` (and `fields`,
  which read it) print `"addr": {}`; a nested object the same way (`"items": [{}]`, its
  leaves searched and aggregated), and a multi-field follows its field (`title` shows
  `title.kw`). Naming `addr.city` alone doesn't show `addr.zip`. (roll hid everything under
  the object before.) An Elasticsearch role's exception is a
  field's own path, as on 9.5.5: `except: ["addr"]` leaves `addr.street`. A get by a reader
  under `dls`, `fls` or masked fields reads the last refreshed copy, as OpenSearch's does:
  judged and answered on that copy, whatever `realtime` says (a document moved out of the
  reader's `dls` since the refresh is found as it was; one moved into it, or new, isn't found
  until a refresh); roll judged what was written now. Term vectors' statistics under `dls`
  are the shard's, a point in time is searched by whoever holds its id and may read its
  index, and a script, a sort, a collapse or a suggester on a hidden field take it for
  mapped with no value, all as on the Elasticsearch dialect and as OpenSearch 3.9.0 answers
  (`os_security_read_parity.json`, 111 steps). Where they restrict an
  index, an update is refused (500 `security_exception` "Update is not supported when FLS or
  DLS or Fieldmasking is activated"; in `_bulk`, every item of the shard request holding the
  update), and an update by query writes back only what the user reads, as Elasticsearch's
  does. **Stricter than OpenSearch on purpose** (each checked on OpenSearch 3.9.0, where
  the plugin reads past the restriction; don't align these, `read_security`'s
  `the_opensearch_dialect_stays_inside_dls_where_opensearch_reads_past_it` holds them): a
  `global` aggregation under `dls` stays inside it, where OpenSearch answers the hidden
  documents themselves (`global` > `top_hits` prints their `_source`, `global` > `terms`
  their values); a term and a phrase suggester under `dls` suggest from the documents the
  reader sees, where OpenSearch suggests the words only hidden documents hold, with their
  frequencies (its completion suggester does respect `dls`); a masked key of a `flat_object`
  stays unmapped, where OpenSearch's `terms` aggregation answers `java.lang.Object@…` and
  the clear value; a `flat_object` whose key is excluded or masked is unmapped at its root
  too (the root holds every key's values; OpenSearch Security goes by the index's field
  names and most likely reads it, which was not run), its other keys read by their own
  paths (`read_security`'s `a_hidden_key_is_never_read_through_its_fields_root`); another reader's close of a point in time is a no-op, where OpenSearch
  closes it for anyone; a masked field's `/regex/` is a pattern of Rust's `regex` crate, where
  the plugin's is Java's: a rule with look-around, a backreference or an atomic group
  (`pii::/.(?=.{4})/::*`), or a pattern without its replacement, is refused when the role is
  written (400 `Invalid masked field […]: …`, by PUT and PATCH), where OpenSearch takes it,
  and one stored before roll refused it hashes the value as the plain rule does (roll skipped
  such a pattern and printed the value as stored). Differences: a DLS query
  filters without adding OpenSearch's +1.0 to scores; a masked string field (a keyword, or a text field where it is only fetched) answers
  its hash wherever its value is read, as OpenSearch 3.9.0 does: `fields`, doc value fields, a
  sort and `search_after`, `terms` (its `include` reads the hashes), `composite`,
  `cardinality`, `rare_terms`, `significant_terms`, a script's `doc[...]`, term vectors and
  PPL (`os_security_masked.json`, 62 steps). The hash is the value `_source` prints for that
  document, made by the same function (BLAKE2b with the salt, `::SHA-512`, or the regex's
  replacement); nothing is answered that `_source` doesn't print, so a number in a masked
  keyword field (printed as it is) has no value elsewhere, where OpenSearch hashes its text.
  The one value `_source` doesn't print is a multi-field's under a rule of its own: with
  `masked_fields: ["name", "name.kw::/[aeiou]/::*"]`, `name.kw` answers by its own rule
  (`Z*xc*n*ry`) while `_source.name` is the hash, as OpenSearch reads a sub-field's doc
  values by the sub-field's rule; a role that masks a field and gives its sub-field a weaker
  rule shows what the weaker rule shows.
  No query matches a masked field, by its clear value, its hash or `exists`, as on 3.9.0 (the
  field is unmapped to queries); a script comparing `doc[...]` with the hash does. A masked
  field's values are read from each document's `_source`, so an aggregation or a sort on one
  costs a stored-fields read a document. **Stricter than OpenSearch on purpose** here too
  (each checked on 3.9.0; `read_security`'s `a_masked_field_never_answers_its_clear_value`
  walks every reader of one document and finds no clear value in any answer's bytes): a
  multi-field of a masked field is masked with it (`name.kw` under a mask of `name`), where
  OpenSearch answers it in clear to doc value fields, `terms`, scripts and queries; a
  `copy_to` target of a masked field is unmapped for the reader, where OpenSearch answers
  the clear values and matches queries on them (both are deliberate changes for anyone who
  searched, sorted or aggregated on such a multi-field or target under a mask: the clear
  values answered before, hashes or `No mapping found` now; copying a masked value into
  another field must not be a way around the mask), and a get's or `_mget`'s
  `stored_fields` answer neither when stored, nor the masked field itself, as a search's
  `stored_fields` don't (a get answered a masked stored string's hash, a stored date's hash
  of its stored form, and a stored number or boolean as stored; a masked field's one hash is
  read from `_source`, `fields` or its doc values); an unmapped value `fields` reads with
  `include_unmapped` is that hash too (it was a hash of the hash); a mask that names a
  `flat_object`'s root (`masked_fields: ["flat"]`) unmaps the root and leaves the keys in
  `_source` as stored, since `_source` is masked by leaf path: mask the keys (`flat.*`); a document's several values come in the
  hashes' order, where OpenSearch's doc value fields keep the clear values' order; term
  vectors of a masked text field are the hash's, with no statistics, where OpenSearch answers
  the stored terms in clear; a suggester finds no term of one (the same there). Left
  unmapped, reading less: a masked number, date, ip or boolean (OpenSearch fails every read
  of their doc values with a 500), a `collapse` on a masked field (OpenSearch collapses on the
  hash), a highlight of one (OpenSearch highlights the hash's text), an alias of one, and a
  masked text field in a sort or an aggregation (an error on both). `_plugins/_sql` isn't
  served at all. Mappings by `hosts` never
  match (roll doesn't see the client's address); `hash`es given by clients are bcrypt (as the
  plugin's) up to cost 14; a DLS query with a terms lookup (or any query reading another
  document) fails the request, where the plugin's filter-level DLS runs the lookup (roll's DLS
  queries read nothing as anyone, as Elasticsearch's role queries can't). Not yet: `nodesdn`, `allowlist`, API tokens and
  multi-tenancy itself (tenants are stored and listed; no tenant indices).


## Extended suites (modules, plugins, x-pack)

The YAML suites of Elasticsearch 9.5.5's modules (`modules/*/src/yamlRestTest`), official
plugins (`plugins/*`) and x-pack plugins (`x-pack/plugin/*/src/yamlRestTest`,
`x-pack/plugin/*/qa/*`), plus the `rest-resources` `test/platinum` tree (`platinum`: the x-pack
suites XPackRestIT runs; `esql`: the ES|QL single-node suite). Each runs on the cluster its
Gradle build gives it (`crates/search-yaml/suites/extended.txt`: security on over HTTP with the
suite's file-realm users, roles and logins, trial or basic license, extra settings and config
files, the official plugins installed): ES passes come from private Elasticsearch 9.5.5
containers configured that way (`crates/search-yaml/baseline/es-9.5.5-<suite>.txt`, environment
skips with reasons in `.skips.txt`: two-node tests, the inference test-service plugin, GeoIP and
URL fixtures, license-changing tests XPackRestIT blacklists), roll passes from `search-dev` with
the same settings, users and logins (roll's security emulation; the suite's roles are created as
native roles, as roll has no file-realm roles). Reproduce with `scripts/search-yaml-suites.sh
fetch-extended`, `es-extended-baseline [suite…]` and `roll-extended [suite…]`; the run was
deterministic (two runs, identical counts). `roll passes` counts every test that passes on roll,
`of ES's` only those in Elasticsearch's pass list (for `esql`, 39 tests pass on roll that
Elasticsearch skips by capability). Not run: the repository-azure/-gcs/-s3 modules (cloud
fixtures), x-pack inference (its tests are in `platinum`), gpu, stateless, multi-node and
mixed-cluster qa projects, the qa projects that rerun platinum directories as other users, and
the discovery/store plugins.

| suite | source | cluster | tests | ES passes | roll passes | of ES's | missing |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| `aggregations` | `modules/aggregations` | plain | 640 | 640 | 640 | 640 | 0 |
| `analysis-common` | `modules/analysis-common` | plain | 164 | 164 | 164 | 164 | 0 |
| `data-streams` | `modules/data-streams` | security | 170 | 159 | 159 | 159 | 0 |
| `dot-prefix-validation` | `modules/dot-prefix-validation` | security | 6 | 6 | 6 | 6 | 0 |
| `ingest-attachment` | `modules/ingest-attachment` | plain | 10 | 10 | 0 | 0 | 10 |
| `ingest-common` | `modules/ingest-common` | security | 176 | 175 | 175 | 175 | 0 |
| `ingest-ip-location` | `modules/ingest-ip-location` | plain | 21 | 1 | 0 | 0 | 1 |
| `ingest-otel` | `modules/ingest-otel` | plain | 13 | 13 | 0 | 0 | 13 |
| `ip-location` | `modules/ip-location` | plain | 4 | 1 | 0 | 0 | 1 |
| `lang-expression` | `modules/lang-expression` | plain | 3 | 3 | 3 | 3 | 0 |
| `lang-mustache` | `modules/lang-mustache` | plain | 21 | 21 | 20 | 20 | 1 |
| `lang-painless` | `modules/lang-painless` | plain | 345 | 342 | 337 | 337 | 5 |
| `mapper-extras` | `modules/mapper-extras` | plain | 143 | 143 | 143 | 143 | 0 |
| `parent-join` | `modules/parent-join` | plain | 27 | 24 | 24 | 24 | 0 |
| `percolator` | `modules/percolator` | plain | 6 | 6 | 6 | 6 | 0 |
| `rank-eval` | `modules/rank-eval` | plain | 8 | 8 | 8 | 8 | 0 |
| `reindex` | `modules/reindex` | plain | 191 | 184 | 184 | 184 | 0 |
| `reindex-management` | `modules/reindex-management` | plain | 11 | 11 | 11 | 11 | 0 |
| `repository-url` | `modules/repository-url` | plain | 9 | 1 | 0 | 0 | 1 |
| `rest-root` | `modules/rest-root` | plain | 4 | 4 | 4 | 4 | 0 |
| `runtime-fields-common` | `modules/runtime-fields-common` | plain | 248 | 248 | 248 | 248 | 0 |
| `streams` | `modules/streams` | plain | 25 | 25 | 25 | 25 | 0 |
| `transport-netty4` | `modules/transport-netty4` | plain | 1 | 1 | 1 | 1 | 0 |
| `user-agent` | `modules/user-agent` | plain | 1 | 1 | 1 | 1 | 0 |
| `apm-data` | `x-pack/plugin/apm-data` | plain | 28 | 26 | 1 | 1 | 25 |
| `async-search` | `x-pack/plugin/async-search` | plain | 3 | 1 | 1 | 1 | 0 |
| `autoscaling` | `x-pack/plugin/autoscaling` | security | 19 | 19 | 19 | 19 | 0 |
| `ccr` | `x-pack/plugin/ccr` | security | 10 | 10 | 0 | 0 | 10 |
| `core` | `x-pack/plugin/core` | security | 1 | 0 | 0 | 0 | 0 |
| `diskbbq` | `x-pack/plugin/diskbbq` | plain | 8 | 7 | 5 | 5 | 2 |
| `downsample` | `x-pack/plugin/downsample/qa/rest:downsample` | plain | 68 | 59 | 58 | 58 | 1 |
| `downsample-with-security` | `x-pack/plugin/downsample/qa/rest:downsample-with-security` | security | 1 | 1 | 1 | 1 | 0 |
| `ent-search` | `x-pack/plugin/ent-search` | security | 371 | 371 | 371 | 371 | 0 |
| `eql` | `x-pack/plugin/eql/qa/rest` | basic | 39 | 39 | 39 | 39 | 0 |
| `fleet` | `x-pack/plugin/fleet` | security-basic | 21 | 21 | 21 | 21 | 0 |
| `ilm` | `x-pack/plugin/ilm` | plain | 27 | 27 | 27 | 27 | 0 |
| `kql` | `x-pack/plugin/kql` | plain | 34 | 34 | 34 | 34 | 0 |
| `logsdb` | `x-pack/plugin/logsdb` | security | 236 | 234 | 233 | 233 | 1 |
| `mapper-constant-keyword` | `x-pack/plugin/mapper-constant-keyword` | plain | 5 | 5 | 5 | 5 | 0 |
| `mapper-unsigned-long` | `x-pack/plugin/mapper-unsigned-long` | plain | 34 | 34 | 33 | 33 | 1 |
| `mapper-version` | `x-pack/plugin/mapper-version` | plain | 6 | 6 | 6 | 6 | 0 |
| `otel-data` | `x-pack/plugin/otel-data` | plain | 68 | 68 | 68 | 68 | 0 |
| `prometheus` | `x-pack/plugin/prometheus` | security | 6 | 6 | 0 | 0 | 6 |
| `rank-rrf` | `x-pack/plugin/rank-rrf:linear,rrf` | plain | 136 | 96 | 96 | 96 | 0 |
| `rank-rrf-license` | `x-pack/plugin/rank-rrf:license` | basic | 3 | 3 | 0 | 0 | 3 |
| `searchable-snapshots` | `x-pack/plugin/searchable-snapshots/qa/rest` | security | 13 | 13 | 13 | 13 | 0 |
| `search-business-rules` | `x-pack/plugin/search-business-rules` | basic | 16 | 16 | 16 | 16 | 0 |
| `slm` | `x-pack/plugin/slm` | security | 8 | 8 | 8 | 8 | 0 |
| `snapshot-repo-test-kit` | `x-pack/plugin/snapshot-repo-test-kit/qa/rest` | basic | 6 | 6 | 6 | 6 | 0 |
| `stack` | `x-pack/plugin/stack` | security | 6 | 6 | 6 | 6 | 0 |
| `transform` | `x-pack/plugin/transform` | security | 109 | 108 | 108 | 108 | 0 |
| `watcher` | `x-pack/plugin/watcher:mustache,painless,watcher` | plain | 92 | 89 | 89 | 89 | 0 |
| `watcher-security` | `x-pack/plugin/watcher:security` | security | 9 | 9 | 9 | 9 | 0 |
| `wildcard` | `x-pack/plugin/wildcard` | plain | 9 | 9 | 9 | 9 | 0 |
| `platinum` | `rest-resources platinum:-esql,downsample,downsample-with-security,entsearch,eql,mustache,painless,transform,watcher` | security | 1728 | 1412 | 1080 | 1080 | 332 |
| `esql` | `rest-resources platinum:esql` | plain | 619 | 549 | 549 | 549 | 0 |
| `analysis-icu` | `plugins/analysis-icu` | plugins | 13 | 13 | 13 | 13 | 0 |
| `analysis-kuromoji` | `plugins/analysis-kuromoji` | plugins | 7 | 7 | 7 | 7 | 0 |
| `analysis-nori` | `plugins/analysis-nori` | plugins | 6 | 6 | 6 | 6 | 0 |
| `analysis-phonetic` | `plugins/analysis-phonetic` | plugins | 5 | 5 | 5 | 5 | 0 |
| `analysis-smartcn` | `plugins/analysis-smartcn` | plugins | 3 | 3 | 3 | 3 | 0 |
| `analysis-stempel` | `plugins/analysis-stempel` | plugins | 3 | 3 | 3 | 3 | 0 |
| `analysis-ukrainian` | `plugins/analysis-ukrainian` | plugins | 2 | 2 | 2 | 2 | 0 |
| `mapper-annotated-text` | `plugins/mapper-annotated-text` | plugins | 13 | 13 | 0 | 0 | 13 |
| `mapper-murmur3` | `plugins/mapper-murmur3` | plugins | 5 | 5 | 0 | 0 | 5 |
| `mapper-size` | `plugins/mapper-size` | plugins | 1 | 1 | 0 | 0 | 1 |
| **total** | | | **6,349** | **5,541** | **5,244** | **5,083** | **458** |

<!-- test-search: aggregations >= 640 -->
<!-- test-search: analysis-common >= 164 -->
<!-- test-search: data-streams >= 159 -->
<!-- test-search: dot-prefix-validation >= 6 -->
<!-- test-search: ingest-common >= 175 -->
<!-- test-search: lang-expression >= 3 -->
<!-- test-search: lang-mustache >= 20 -->
<!-- test-search: lang-painless >= 337 -->
<!-- test-search: mapper-extras >= 143 -->
<!-- test-search: parent-join >= 24 -->
<!-- test-search: percolator >= 6 -->
<!-- test-search: rank-eval >= 8 -->
<!-- test-search: reindex >= 184 -->
<!-- test-search: reindex-management >= 11 -->
<!-- test-search: rest-root >= 4 -->
<!-- test-search: runtime-fields-common >= 248 -->
<!-- test-search: streams >= 25 -->
<!-- test-search: apm-data >= 1 -->
<!-- test-search: async-search >= 1 -->
<!-- test-search: diskbbq >= 5 -->
<!-- test-search: downsample >= 58 -->
<!-- test-search: downsample-with-security >= 1 -->
<!-- test-search: ent-search >= 371 -->
<!-- test-search: eql >= 39 -->
<!-- test-search: fleet >= 21 -->
<!-- test-search: ilm >= 27 -->
<!-- test-search: kql >= 34 -->
<!-- test-search: logsdb >= 233 -->
<!-- test-search: mapper-constant-keyword >= 5 -->
<!-- test-search: mapper-unsigned-long >= 33 -->
<!-- test-search: mapper-version >= 6 -->
<!-- test-search: otel-data >= 68 -->
<!-- test-search: rank-rrf >= 96 -->
<!-- test-search: searchable-snapshots >= 13 -->
<!-- test-search: search-business-rules >= 16 -->
<!-- test-search: slm >= 8 -->
<!-- test-search: snapshot-repo-test-kit >= 6 -->
<!-- test-search: stack >= 6 -->
<!-- test-search: transform >= 108 -->
<!-- test-search: watcher >= 89 -->
<!-- test-search: watcher-security >= 9 -->
<!-- test-search: wildcard >= 9 -->
<!-- test-search: platinum >= 1080 -->
<!-- test-search: inference >= 161 -->
<!-- test-search: esql >= 549 -->
<!-- test-search: analysis-phonetic >= 5 -->
<!-- test-search: analysis-stempel >= 3 -->
<!-- test-search: analysis-ukrainian >= 2 -->
<!-- test-search: analysis-kuromoji >= 7 -->
<!-- test-search: analysis-nori >= 6 -->
<!-- test-search: analysis-smartcn >= 3 -->
<!-- test-search: analysis-icu >= 13 -->

`platinum` by directory (roll / Elasticsearch passes): `ml` 349/618, `analytics` 113/114, `spatial`
92/105, `security` 100/101, `rollup` 52/52, `exponential_histogram` 44/44, `vector-tile` 34/34,
`api_key` 32/32, `aggregate-metrics` 26/28, `inference` 22/23, `search.vectors` 22/23, `wildcard`
22/22, `terms_enum` 20/20, `rank_vectors` 15/15, `users` 15/15, `constant_keyword` 13/13,
`counted_keyword` 8/11, `data_streams` 11/11, `migrate` 0/11, `change_password` 8/8, `roles` 8/8,
`text_structure` 5/8, `enrich` 6/7, `privileges` 7/7, `profiling` 0/7, `token` 6/6, `versionfield`
6/6, `async_search` 4/5, `redact` 5/5, `sql` 5/5, `user_profile` 5/5, `authenticate` 4/4, `logsdb`
2/4, `role_mapping` 4/4, `search-business-rules` 4/4, `dlm` 0/3, `monitoring` 0/3,
`searchable_snapshots` 1/3, `snapshot` 1/3, `logging` 0/2, `migration` 2/2, `service_accounts` 2/2,
`set_security_user` 2/2, `xpack` 0/2, `deprecation` 0/1, `graph` 1/1, `health` 0/1,
`vectordb_document` 0/1, `voting_only_node` 1/1.

`rank_vectors` (multi-vector fields for late-interaction reranking) is built: `element_type`
`float` / `bfloat16` / `byte` / `bit`, `dims` from the mapping or the first document, each document's
vectors flat in one binary doc value (`search_codec::vectors::multi`: no header, the count is the
value's length over the vector width), `maxSimDotProduct` and `maxSimInvHamming` in
`script_score`, `doc[...]` / `field(...)` vectors and magnitudes, `docvalue_fields`, `fields`, and
the vectors left out of `_source` (inside `nested` too, and in nested inner hits) unless
`exclude_vectors: false` or the includes name them, printed as their element type keeps them
(`byte` and `bit` as integers, `bfloat16` rounded). Infinite float values are refused at index
time, for `dense_vector` too, with Elasticsearch's message. roll keeps them in the stored `_source` and hides them on read, where
Elasticsearch strips them and patches them back from the doc values. A MaxSim costs query vectors ×
document vectors × dimensions for one document, so it polls the search's control (the request's
`timeout` or `search.default_search_timeout`, and task cancellation) every 2^20 multiply-adds: a
document with many vectors stops at the request's deadline instead of holding a search thread.
Not built: a synthetic `_source` from the doc values (synthetic indices keep the vectors as sent)
and `rank_vectors` in ES|QL.

Largest gaps by suite (from the roll reports, `target/search-yaml/extended/roll-<suite>.json`):
not implemented at all: the plugin mappers (`annotated_text`,
`murmur3`, `_size`),
CCR, Fleet APIs, the `normalize_for_stream` processor (`ingest-otel`),
`attachment`, reindex management, Prometheus ingest; roll lists no `lang-expression`,
`transport-netty4` or `user-agent` module in `_nodes`; roll ignores `xpack.license.self_generated.type: basic`
(its license is always `enterprise`), so `rank-rrf-license`'s licence errors are missing; the
privileges of `manage_autoscaling`, `manage_search_application`, `watcher_manager` and other
x-pack cluster privileges don't map to their actions (`autoscaling`, `ent-search` run as such
users). `platinum`'s `security` misses one downsampling test (its task fails on roll).

### `logsdb` and runtime fields

Runtime fields pass all 248 tests and `logsdb` 233 of 234. Two of the decisions below were open
questions before (2026-11-17).

**Highlighting runtime fields.** A highlighted runtime `keyword` field reads its values from its
script, as Elasticsearch's value fetcher does. The highlighted terms come from the runtime queries
on that field: `term`, `terms`, `prefix`, `wildcard`, `regexp`, `fuzzy`, `range` and single-term
`match` report what they match, as `StringScriptFieldTermQuery.visit` and its siblings do. An
`exists` query and runtime fields of other types report no terms, so they highlight nothing,
which is what Elasticsearch does too. Wildcard field patterns include runtime `keyword` fields.
Of mapped fields a wildcard pattern highlights the `text`, `keyword`, `match_only_text` and
`pattern_text` ones (multi-fields too), by mapping type as `HighlightPhase` picks them: not
`wildcard`, `constant_keyword`, `version` or `search_as_you_type` fields, which highlight only
when named outright (`highlight_wildcard_types.json`).
With `require_field_match: false` a runtime query highlights other fields too. A hit's
`highlight` object lists its fields in the order of a Java `HashMap`, as `HighlightPhase` builds
it, whatever order the request names them in.

**`_ignored_source` (decided: give Elasticsearch's output).** With synthetic `_source`,
Elasticsearch keeps the values it can't rebuild from columns (disabled objects, `dynamic: false`
fields, fields past the field limits, `synthetic_source_keep`) as binary `_ignored_source`
entries. `stored_fields` or `fields` naming `_ignored_source` returns them, base64 in JSON. A
pattern never matches it. The tests read the entries' bytes. These are internal, but clients can
see them, so roll writes the same bytes rather than declaring the tests out of scope:
- The encoding is `XContentDataHelper`'s: a type byte, then the value. Strings, ints, longs,
  `BigInteger`s, doubles, booleans and `null` have their own bytes. Objects and arrays are written
  again by the document's content type: JSON, YAML (Jackson's YAML) or CBOR.
- The layout follows `index.use_time_series_doc_values_format`, the default in `logsdb` and time
  series. With it on, there is one entry per value, in document order. With it off there is one
  entry per field name: the values in document order, the names in the order of a `HashMap` that
  received them last value first.
- Every case was compared byte for byte with 9.5.5 (fixture
  `ignored_source_and_runtime_highlight.json`, unit tests in `engine::ignored_source`).
- The entries are stored with the document, as byte values of the `_ignored` stored field (its
  names stay strings), and `_disk_usage` reports them as `_ignored_source`. This duplicates values
  the stored synthetic `_source` already holds. The duplicates sit next to each other in the same
  compressed stored-fields block. Rebuilding the entries from the synthetic `_source` instead
  would lose document order and the grouping of arrays of objects, so the tests' exact bytes
  would not come back.
- A disabled object now keeps a `null` or scalar value it is given, in synthetic `_source` and as
  an entry, as Elasticsearch does. Before, roll dropped it.
- Index requests with YAML or CBOR bodies are parsed as such. Before, roll read every document
  body as JSON. The document is kept as JSON, and its content type goes to the entries.
- Known differences:
  - YAML and CBOR responses carry the entries as base64 strings. Elasticsearch writes `!!binary`
    and CBOR byte strings, but roll's values have no binary type.
  - A CBOR half or single float comes back as a double.
  - The operation log keeps the document as JSON. So a YAML or CBOR document replayed from it
    after a crash gets its objects encoded as JSON.
  - A snapshot keeps only the synthetic `_source`, so a restore derives the entries from it again.
    That can change their order and how arrays of objects group. A reindex does the same in
    Elasticsearch too. Clones, splits and shrinks copy the entries as they are.
- Smile is answered: `format=smile` and `Accept: application/smile` (or
  `application/vnd.elasticsearch+smile`) get the answer in Smile, byte for byte as 9.5.5 writes
  it (shared names, no shared values, no end marker; checked against its bytes for every
  token class at its length boundaries and for a name table that fills), where roll sent JSON
  text. What differs: every float is an 8-byte double, where Elasticsearch writes its `float`s
  (a score) in 5 bytes, and a Smile request body is still refused. An error is answered in the
  content type `format` names too (YAML, CBOR and Smile), as Elasticsearch answers it; it was
  JSON whatever `format` said. Reading Elasticsearch's own Smile (a snapshot's metadata), a
  long name (over 64 bytes, or over 56 with a character outside ASCII) takes its place among
  the shared names, as its generator gives it one: the names after it were read one place off.

**`index.mapping.use_doc_values_skipper` (decided: accept and report it, no skip index).**
Elasticsearch 9.5.5 drops the points of a `logsdb` index's `@timestamp` and the terms of its
primary sort field (`host.name`) when the setting is on. Range and term queries then go through
the doc values and their skip index (`SortedNumericDocValuesRangeQuery`). roll accepts the setting
and reports it, `logsdb_columnar` defaults it to true, and roll keeps the points. Only
`70_doc_values_skipper`'s `points_in_bytes: 0` assertion fails because of this. The skip index
was built and measured before deciding. roll's doc values already carry per-4096-document
min/max skip data. A prototype `DocValuesRangeIterator` used it: it skipped blocks outside the
range, matched blocks inside without reading values, and checked the rest. The test data was
2,000,000 logs on one segment, sorted like `logsdb` (host ascending, timestamp descending), with a
day of timestamps per host. 50 windows per width, best of three runs:

| hosts | window | points: count | skip index: count | skip index / points |
| --- | --- | --- | --- | --- |
| 10 | 15 min | 320 µs | 4,352 µs | 13.6× |
| 10 | 1 h | 746 µs | 6,603 µs | 8.9× |
| 10 | 6 h | 3,193 µs | 12,822 µs | 4.0× |
| 100 | 15 min | 344 µs | 28,906 µs | 84× |
| 100 | 6 h | 3,548 µs | 46,795 µs | 13× |
| 1,000 | 15 min | 337 µs | 75,083 µs | 223× |
| 1,000 | 6 h | 3,421 µs | 80,492 µs | 24× |

Top 10 with totals counted to 10,000 (Elasticsearch's default) gave the same picture: 6× to 187×
slower. Points answer counts from the BKD tree without visiting documents. The skip index has to
check every document in the blocks a window crosses, and with many hosts nearly every block
crosses. The skip index would save the points' bytes, but every time-range query, the most common
logs query, would be several times slower. So nothing ships, and the setting stays a reported
value.

The analysis plugins bound work that Elasticsearch leaves to the input, so one tenant's
settings or text can't exhaust a shared node. Ordinary input gives Elasticsearch's output
(10,047 geonames names and prefix chains compared with the Java classes). Pathological input
differs:
- `unicode_set_filter`, `icu_transform` filters and rule sets, `icu_folding` and the ICU analyzer
  refuse a `UnicodeSet` nested deeper than 101 levels (ICU's own limit, with its "Pattern nested
  too deeply" error) and one longer than 64 KiB (ICU has no length limit).
- `beider_morse` encodes a token's first 255 characters and splits off at most 16 generic-name
  prefixes (`d'`, `van `…) per token, then encodes the rest as plain words. Lucene encodes the
  whole token and recurses once per prefix.
- `koelnerphonetik` and `haasephonetik` give a token at most 256 codes. Each spelling variation
  doubles the codes in Elasticsearch: `RB` nine times gives 512 there, 256 here.
- A kuromoji `user_dictionary_rules` entry whose segments are longer than its surface (a tab in
  the segmentation) is refused when the analyzer is built. Lucene accepts it, then fails each
  text that contains the surface.
- `icu_transform` rules that never finish stop at ICU's loop limit (16 steps per character) with
  ICU's `Incomplete non-incremental transliteration` error, as in Elasticsearch.

Run-as (`es-security-runas-user`) is checked against the authenticating user's `run_as`
privilege, then the request is authorized as the run-as user; `_authenticate` shows the
authenticating realm as `authentication_realm` and the run-as user's as `lookup_realm`. API keys
and service accounts ignore the header, as in Elasticsearch. Service account tokens come from the
security index and from `config/service_tokens` (`namespace/service/name:hash` lines, the
`{PBKDF2_STRETCH}` hashes `elasticsearch-service-tokens` writes; read as the file is now, so
edits take effect without a restart); `_credentials` lists the file's under
`nodes_credentials.file_tokens`. The file is the node's, so on a node serving many clusters
only the clusters named in the node setting `roll.security.service_token_file.clusters` read it
(a dev-mode `search-dev` node serves one cluster, which always does). An API key whose role descriptors
carry `restriction.workflows` runs only requests of those workflows (`search_application_query`:
a search application's `_search`, with the searches it makes), anything else fails with
`role_restriction_exception` ("access restricted by workflow"), `_authenticate` included.
A new API key's `encoded` (create, grant and cross-cluster keys) is Elasticsearch's
`base64(<id>:<api_key>)` when the request came to the cluster's own address (its host name, or a
node serving only it, as the YAML suites' does), which is where a bare id works. Made anywhere
else (a node's shared address such as `http://127.0.0.1:59200`, roll's console) it's
`base64(<id>@<cluster>:<api_key>)`: roll's nodes route `<id>@<cluster>` to that cluster at any
address, so the copied value works at the shared address and the cluster's own host alike. `id`
and `api_key` are Elasticsearch's either way. A qualifier names one cluster: only that cluster
accepts it, and a cluster's own host refuses another cluster's (`<id>@<other>`, a Basic
`<user>@<other>`, a derived key or `<cluster>_<secret>` token naming another) with a 401; host
names are matched case-insensitively. APIs that take a key's id (`GET _security/api_key?id=`,
`DELETE _security/api_key` `ids`, updates) take the `id` field, never the id decoded out of
`encoded`, which may carry `@<cluster>`. A search with `ignore_unavailable`
leaves out the explicitly named indices its user may not read (without it they are refused);
ES|QL and SQL name their indices strictly either way.
Background jobs run as the user or API key that set them up, and roll checks that user or key
again before each run (`internal::principal_problem`, with the lookups that authenticate
requests). Elasticsearch doesn't: it runs a job with the authentication it stored, and never
authenticates that again. Checked on 9.5.5: after its API key was invalidated, a continuous
transform still wrote its next checkpoint and a watch still indexed every second. roll differs
on purpose, so that revoking a
leaked key or deleting a user stops everything they left behind. The check fails when an API key
is gone, invalidated or expired, or when a file, native or reserved user (an internal user, on
the OpenSearch dialect) is gone or disabled. It also fails for a `jwt` realm's user when the
realm is gone or disabled, or when the role mappings no longer give it one of its roles (sso.md). Service accounts pass, and so do roll's index
scopes. Then the job runs nothing and fails as its type does. The reason names the user or key,
never a secret:
- a transform goes to `failed` at once, also when it is `unattended`, with "task encountered
  irrecoverable failure: …";
- an ILM step moves to `ERROR` with the reason in `step_info`, and doesn't retry while the
  principal can't act;
- an SLM run records a failure in `last_failure` and in the SLM history;
- an OpenSearch snapshot management step is `RETRYING` and then `FAILED` in `_explain`, the
  refusal as its `cause`;
- a watch's execution is `failed`, with a `security_exception` in the record;
- a rollup job is `stopped`, counts a search failure and shows the reason as `status.reason`,
  which Elasticsearch's status doesn't have. Starting the job again clears it.

A refused transform or rollup job stays stopped. Watches and SLM policies are checked again on
every run, and ILM steps retry, so they resume when a disabled user is enabled again. An
invalidated key never acts again: its jobs need setting up again by a user who can act (a
transform `_update`, a policy or watch `PUT`, a new rollup job).
A branch (README, "Branches and what they inherit") differs from the cluster it copies, which
Elasticsearch has no counterpart of: its inherited bucket repositories (`s3`, `gcs`, `azure`)
are registered with `readonly: true`, as Elastic Cloud registers another deployment's
repository; its inherited SLM policies (and OpenSearch snapshot management policies, until put
again) don't run and record why in `last_failure` (no
`next_execution`; `_execute` is a 409 `illegal_state_exception`, and an ILM `wait_for_snapshot`
on one names the pause in `step_info`); its inherited watches are inactive. Cloning a snapshot into any read-only
repository is refused as on Elasticsearch ("cannot create snapshot in a readonly repository").
The `watcher` suite's webhooks and `http` inputs call the node itself: its test cluster sets
`roll.watcher.allow_private_hosts` (a roll-only option in `extended.txt`), which nothing else does.

A watch's HTTP requests keep their secrets sealed (architecture.md, "Secrets a cluster stores"):
`GET _watcher/watch`, `_execute` and the records in `.watcher-history-*` show `::es_redacted::`
for the password, every header but `Content-Type`, `Content-Length`, `Content-Encoding`,
`Accept`/`Accept-*`, `User-Agent`, `Cache-Control` and `If-*`, the URL's path and params, and a body
that names a credential (`routing_key`, `token`, `password`, …). Elasticsearch shows only the
password and `Authorization` redacted. So a watch read back with `GET` and put again unchanged is
refused (400 `found a redacted value in field [path]`) unless the update says `if_seq_no` and
goes to the same scheme, host and port, when each redacted value keeps the stored one, as the
password does on Elasticsearch. The watcher suites pass as before (89 and 9).

Watcher's `slack`, `pagerduty` and `email` actions send through the cluster's accounts as
Elasticsearch 9.5.5 does: what they post, what the receivers get and what the watch record shows
were captured from 9.5.5 against fake Slack, PagerDuty and SMTP receivers, sent and refused
(`search-es/tests/fixtures/xpack/watcher-notify/`: `capture.sh` reruns it into `capture.json`),
and `xpack::watcher::notify`'s test checks roll against the same records and bytes.
- **Accounts** are the same settings: `xpack.notification.<type>.account.<name>.*` (cluster
  settings, or the node's), `message_defaults` (Slack: `from`, `to`, `icon`, `text`,
  `attachment.*`), `event_defaults` (PagerDuty: `description`, `incident_key`, `client`,
  `client_url`, `event_type`, `attach_payload`), `email_defaults` (`from`, `reply_to`, `priority`,
  `to`, `cc`, `bcc`, `subject`) and `xpack.notification.<type>.default_account`. An action naming
  an account that doesn't exist uses the default one, as 9.5.5 does.
- **Difference: secure settings.** Elasticsearch reads `secure_url` (Slack),
  `secure_service_api_key` (PagerDuty) and `smtp.secure_password` (email) from each node's
  keystore and refuses them in `PUT _cluster/settings` (`not dynamically updateable`). A roll node
  has no keystore a tenant reaches, so roll takes them there, `persistent` only, sealed at rest
  (bound to the cluster and the setting) and kept apart from the other settings; `GET
  _cluster/settings` and the update's answer print them as `::es_redacted::` (given back, the
  stored value stays; `null` removes it), and `_nodes/reload_secure_settings` lists their names in
  `secure_setting_names`. A node without `ROLL_SECRET_KEY` refuses them (400). A branch keeps
  their names but not the parent's values: an action using one fails until it's set on the branch.
  An SMTP password is also bound to the server its account names when it's set (`smtp.host` and
  port, which must be set first or in the same update): pointed at another server later, the
  account fails until the password is given again (on Elasticsearch a keystore value follows the
  account's name). The update's answer says which server each SMTP credential it set is bound to
  (`bound_to`: `{"<setting>": "<host>:<port>"}`, a field Elasticsearch never answers since it
  takes no secure setting there): when an account fails with "set it again", check the host it
  names now (someone who can edit the account may have pointed it at their own server) before
  giving the password again. A roll secrets reference (`roll://…`) is refused (400); references aren't taken
  here yet.
- **slack**: one request per `to` recipient (`{channel, username, icon_emoji|icon_url, text,
  attachments}`), static and `dynamic_attachments`; the record's `sent_messages` as 9.5.5 prints
  them (a failed one with its `request` and `response`, the URL's path left out).
- **pagerduty**: Events API v2 (`events.pagerduty.com/v2/enqueue`), `event_type` `trigger`,
  `resolve` or `acknowledge`, `incident_key` as the dedup key (the watch's id when there's none),
  `attach_payload`, `contexts` as links and images; the record's `sent_event` as 9.5.5 prints it.
  A refused event's reason is 9.5.5's for its status (`Bad Request`, `Unauthorized. The account
  service api key is invalid.`, …), except that a 400's own message isn't read; its `request` is
  printed without its body (the routing key), as 9.5.5 does.
- **email**: through the account's SMTP server, which must be the tenant's own: roll never sends
  tenant mail through mail infrastructure of its own. **Differences**, all refusals where
  Elasticsearch would send: TLS is required (port 465 or `smtp.ssl.enable` for implicit TLS,
  otherwise STARTTLS, required whatever `smtp.starttls.*` says; certificates are always verified,
  `smtp.ssl.trust` is ignored); the account must sign in (`smtp.user` and
  `smtp.secure_password`; AUTH PLAIN or LOGIN, only over TLS); the port defaults to 587 (465 with
  `smtp.ssl.enable`) and must be 465, 587 or 2525; `smtp.timeout` is at most 30 s; an action's
  own `password` is refused when the watch is put (400 naming the account's
  `smtp.secure_password`; Elasticsearch stores it encrypted).
  HTML bodies are always sanitized (formatting, tables, blocks and links kept; no images). Data
  attachments and `attach_data` are attached (JSON or YAML); `http` and `reporting` attachments
  fail the action when it's sent; attachments carry at most 1.5 MiB before encoding.
  `xpack.notification.email.account.domain_allowlist` and
  `xpack.notification.email.recipient_allowlist` apply: a recipient outside either fails the
  action before anything is sent. A simulated email shows no account defaults, as on 9.5.5.
- **Limits** (roll's): every host goes through the egress rules (public addresses only, no
  redirects, no proxy: an action's `proxy` is kept but unused); each cluster may send 30 Slack
  messages in a burst then 60 a minute, 60 PagerDuty events then 120 a minute, and 20 emails then
  10 a minute (past that an action fails with a 429 `es_rejected_execution_exception`); a Slack
  message weighs at most 64 KiB, a PagerDuty event 512 KiB, an email 2 MiB, and a message names at
  most 50 recipients. The limits are kept in memory on the node running the cluster's jobs: a
  cluster that unloads or moves starts again at a full burst, and there is no budget across an
  owner's clusters (mail goes through the tenant's own SMTP account, events with their own key).
  Every request has a total deadline, its connect and read timeouts together (20 s for Slack and
  PagerDuty), not only one per read. **Difference:** a webhook's or `http` input's own
  `connection_timeout` is held to 30 s and its `read_timeout` to 60 s (Elasticsearch takes any
  value; the watch keeps and prints what it was given). One Slack action takes at most 30 s for all
  its recipients, an email session 30 s, and an execution, scheduled or `_execute`d, 5 minutes: no
  action or `foreach` iteration starts after that (each is recorded `failure` with "not run: the
  execution's 300 s were spent"), and the execution is recorded as usual, so the actions that went
  out count for throttling and show in `.watcher-history-*` (Elasticsearch takes as long as the
  servers do). An alerting monitor's run, scheduled or `_execute`d, has the same 5 minutes (an
  `_execute` past it answers 504). So a server answering a byte at a time can't hold a run.
  Scheduled watches run on tasks of their own (four at once per cluster, their next fire time set
  first), as monitors do, so ISM, ILM, SLM and other watches never wait on a notification. A
  cluster that's unloaded (deleted, handed over, put to sleep, over its spend cap or evicted for
  memory) ends its watch and monitor runs at once and starts no more: an execution ended that way
  isn't recorded and isn't run again (its next fire time was set when it started; Elasticsearch
  runs a triggered watch again after a restart). `jira` actions are simulated but never sent.

Task results: on the Elasticsearch dialect `.tasks` is a hidden, restricted system index (as
`TaskResultsService` creates it); the OpenSearch dialect keeps it an ordinary index, which its
roles name. Known gap: on the OpenSearch dialect a `wait_for_completion=false` by-query creates
`.tasks` but stores no result document in it, where OpenSearch stores one.

Aliases, where roll differs on purpose: three places are stricter than Elasticsearch 9.5.5,
which on each is looser in a way that reads or takes over what the caller's grants don't reach
(each checked on the 9.5.5 image).
- An alias over a data stream may not reach a failure store the caller can't read: its
  `::failures` component is compared too, as its plain one is (`Adding an alias is not allowed
  when the alias has more permissions than any of the indices`). On 9.5.5, `read_failure_store`
  on the alias's name without it on the data stream adds the alias (200), and
  `<alias>::failures/_search` then reads the data stream's failure documents.
- A resize's and a rollover's body aliases are authorized as an alias request is (indices:admin/aliases
  on the new index and the alias names, no alias wider than its index, none over document or
  field level security), as a create index's are on both. 9.5.5 lets them through: a clone of an
  index the caller manages but can't read, made with an alias its read grant reaches, reads the
  index; a rollover's alias takes over another index's write alias. The resize target itself
  needs no privilege, as on 9.5.5, and can't hold more than its source.
- `DELETE /{pattern}/_alias/{name}` (and an `_aliases` `add` or `remove_index` over a pattern)
  answers 403 when the pattern reaches an index the caller can't change aliases on, open or
  closed (`DELETE /*/_alias/mine-o` over another's index, and `DELETE /o*/_alias/mine-o` where
  `o*` matches only a closed index the caller holds nothing on, are both 403); 9.5.5 narrows the
  pattern to the indices the caller may change (404 `aliases [...] missing` when none is left).

Watch records (`.watcher-history-*`) are reached only by a grant that names them (`.watch*`,
`.watcher-history-*`, Elasticsearch's watcher roles) or that allows restricted indices, through an
alias too: on Elasticsearch a grant of `*` reaches them. `_update_by_query` drops a
`semantic_text` field's embeddings when its script changes the field's text, as `_update` does,
so they're made again from the new text, never left embedding the old one.

The security audit log (README, "Audit log") writes Elasticsearch's entries: event names, field
names and order, and the shapes of `security_config_change` entries (`put_user` with
`has_password`, `put_role` with the normalized `role_descriptor`, `create_apikey` with its
`role_descriptors` as a list, `invalidate_apikeys`, `change_password`, `change_disable_user`,
`put_role_mapping`, `delete_*`), compared with a private Elasticsearch 9.5.5 with
`xpack.security.audit.enabled`. As there, a Basic user that fails to authenticate is
`authentication_failed` with `user.name`, while no credentials, or an API key or token that
fails, is `anonymous_access_denied`; `enabled`, `include` and `exclude` are dynamic and take
effect at once; event names are checked in any case. Differences:
- roll records by default (Elasticsearch: `xpack.security.audit.enabled: false`), and its default
  include list leaves out `access_granted` and `run_as_granted` (Elasticsearch's has them):
  include them, or `_all`, to record every request. `_cluster/settings?include_defaults` shows
  roll's defaults.
- Entries go to roll's per-cluster log (the API and the dashboard), not to a log file; the
  `logfile.emit_*` settings, `emit_request_body` and `ignore_filters` are accepted and have no
  effect. A request body is never recorded.
- Elasticsearch logs one `access_granted` per transport action, shard-level ones included
  (`indices:data/read/search[phase/query]`); roll logs the request's action once. Requests a
  cluster makes to itself (`_xpack`/`_system` users' actions, `system_access_granted`) aren't
  recorded, and `connection_*`, `tampered_request` and `realm_authentication_failed` never
  occur (no transport layer; one realm answer per request). A request the cluster's IP allowlist
  refuses isn't `connection_denied`: like Elastic Cloud's traffic filters, which refuse at the
  proxy, the allowlist turns it away before the cluster sees it.
- An API key's entries carry `apikey.id` and `apikey.name` with the owner's `user.name`, without
  the owner's `user.realm` and `user.roles`. `origin.address` is the client's IP without a port
  (the address the IP allowlist checks), and is left out for roll's own control-plane requests.
- User profile changes (`activate_user_profile`, `update_user_profile_data`, enable and disable)
  aren't recorded yet.

On OpenSearch-flavor clusters the entries are OpenSearch Security's (format version 4, compared
with OpenSearch 3.9.0 writing to `security-auditlog-*`): `FAILED_LOGIN` (REST; the Basic user, or
`<NONE>`), `MISSING_PRIVILEGES` (TRANSPORT with `audit_request_privilege` and
`audit_trace_indices`; REST for the security REST API's refusal, with the plugin's reason),
`COMPLIANCE_INTERNAL_CONFIG_WRITE` and `_READ` (the document: `internalusers`, `roles`,
`rolesmapping`, `actiongroups`, `tenants`, `audit`), `INDEX_EVENT` for `indices:admin/*`,
`GRANTED_PRIVILEGES` and `AUTHENTICATED`. The stored audit config takes effect at once.
Differences: no `audit_rest_request_headers`, `audit_rest_request_params`, `audit_request_body`
or diffs, whatever `log_request_body`, `exclude_sensitive_headers` and `write_log_diffs` say;
compliance entries also name the REST method and path; the plugin's `plugins.security.audit.type`
(where entries go) isn't a setting: they go to roll's log.

## Differential suite

`crates/search-server/tests/differential.rs` runs seeded random workloads
(`tests/differential/workload.rs`: random mappings over every common field type, multi-fields,
nested and object fields, completion fields, 1–5 shards and one or two indices; bulk loads with
refreshes in between; Query DSL trees, aggregation trees, sorts, pagination, highlighting,
suggesters, scroll, point in time, `dfs_query_then_fetch`, msearch, explain, field caps;
index / update / delete / by-query writes between searches) against an in-process roll node and
a real Elasticsearch 9.5.5, comparing status, the headers clients act on and the body of every
step, float-exact. Run it with `ROLL_DIFF_ES=<url>` (or `ROLL_E2E=1`, which starts
`roll-es-clients`); `scripts/test-search.sh` and the `differential` job of
`.github/workflows/search.yml` do. A new difference is minimized into a replayable fixture in
`target/differential/failures/`; fixed ones are committed to `tests/differential/cases/`
(replayed by `replay_cases` without Docker), and differences that are by design are
listed with their reason in `tests/differential/known.json`.

| run | cases | steps compared | equal |
|---|---:|---:|---:|
| seed 1 (start of this round) | 20 | 722 | 98.2% |
| seed 2 | 80 | 2669 | 97.9% |
| seed 3 | 80 | 2810 | 98.7% |
| seed 4 | 100 | 3472 | 99.2% |
| seed 5 | 100 | 3423 | 99.3% |
| seed 6 (next round, before its fixes) | 80 | 2844 | 99.5% |
| seed 6 (after) | 80 | 2844 | 99.8% |
| seed 7 (fresh) | 150 | 5182 | 99.2% |
| seed 8 (fresh) | 150 | 5306 | 99.3% |
| seed 8 (after the fixes below) | 150 | 5306 | 99.5% |
| seed 9 (fresh) | 150 | 5358 | 99.6% |
| seed 10 (fresh, after the fixes below) | 150 | 5241 | 99.5% |
| seed 10 (third round, after its fixes) | 150 | 5241 | 99.8% |
| seed 11 (fresh) | 150 | 5206 | 99.6% |
| seed 11 (after) | 150 | 5206 | 99.7% |
| seed 12 (fresh) | 150 | 5073 | 99.7% |
| seed 13 (fresh) | 150 | 5063 | 99.6% |
| seed 1 (the CI default, 60 cases) | 60 | 2056 | 99.6%, known differences only |
| seed 1 with the extended grammar (fourth round, fresh) | 60 | 2329 | 98.2% (20 new signatures) |
| seed 1 extended (after its fixes) | 60 | 2329 | 99.7%, known differences only |
| seed 15 extended (fresh) | 150 | 5552 | 98.7% (34 new signatures) |
| seed 23 extended (review round, fresh) | 150 | 5638 | 99.1% (37 new signatures) |
| seed 1 extended (after the review fixes) | 60 | 2329 | 99.7%, known differences only |
| seed 23 extended (after the review fixes) | 150 | 5638 | 99.5% (15 new signatures, 2 fixed since) |
| seed 1 extended (final integration run, every lane merged) | 60 | 2329 | 99.7%, known differences only |
| seeds 100–124 (round 6, fresh, 25 × 120 cases) | 3000 | ~114,000 | 99.1–99.5% (101 signatures) |
| the 101 minimized signatures replayed (round 6, after its fixes) | 101 | — | 51 equal (committed as `cases/r6-*.json`) |

Fixed from its findings: Elasticsearch's can-match phase (a primary field sort turns it on,
`_shards.skipped`, all-skipped responses, point-in-time searches) and shard-level `bool`
rewrites to `match_none`; `dfs_query_then_fetch` statistics summed over shards (it used each
shard's own), with Lucene's per-weight statistics requests and `phase: dfs` errors; `top_hits`
applying the search's rescorers and reducing in shard order; completion suggestions fetched like
hits (`_source` filtering, `_ignored`, `_routing`, `fields`, versions), completion fields
searchable by `term` / `match` / `query_string` (their keys are indexed terms), fuzzy completion
(`min_length`, `prefix_length`, AUTO, the prefix boost); phrase smoothing validation;
`minimum_should_match` above the clause count matching nothing; `match_only_text` scoring
constantly; `terms` explanations; `combined_fields` requiring fields; `size: 0` with `from`;
`_id` fielddata errors in aggregations; grouped shard failures; empty `suggest`; scrolls
dropping failed shards and freeing contexts on a continuation without `scroll`; collapse inner
hits keeping the post filter; `_msearch` failing whole on a pipeline-aggregation validation
error; `phase: dfs_query` for query-phase failures of DFS searches.

Fixed in the next round (seeds 6–8; fixtures `index-alias-…`, `track-total-hits-…`,
`highlight-weight-matches-…`, `bool-prefix-…`, `inner-hits-extraction-…`): `term(s)` on `_index`
through an alias or wildcard in the can-match / shard rewrite (searchkick's multi-model search
matched nothing); suggest-only searches collecting nothing; `bool_prefix` scoring like
`most_fields` (`tie_breaker` 1.0, `multi_match` and `query_string`) and its last term a prefix
only when it ends the text; open ranges as `exists`; `ids` / `_field_names` explanations
(`_id:([fe 2f])`, Uid-encoded); a `size: 0` total at exactly `track_total_hits` (`gte` when the
collector stopped before the last segment, and always for `track_total_hits: 0`); duplicate
`inner_hits` names rejected before the query is built, `must_not` contributing none; the
collapse field fetched into, and highlighting applied to, completion options; the unified
highlighter's weight matches (clauses that miss the hit highlight nothing; a phrase prefix is
one span); `size: 0` collecting no top docs (no collapse, no rescore window, no scores);
can-match skipped shards counting as successful when the others fail; `half_float` range bounds
and Java's tie-to-even float digits; integral `term` queries as Lucene's exact queries
(explanations and profiles); span term statistics in term order; shard failures in shard
request order, and in `_count`; `_msearch` items not marking `top_hits` sequence numbers;
clearing a scroll whose shards were all skipped; Elasticsearch's `match_none` reasons for
queries on unmapped fields; numeric `terms` explanations; rescorer queries built before the
collapse and in the DFS phase; and a hang: a 0-boosted `match_none` (a filter that matches
nothing) ping-ponged with its constant-score wrapper in the query rewrite, which nesting
multiplied into minutes of CPU per search (found by the minimizer, fixed in search-index).

Fixed in the third round (seeds 10–13; 26 more fixtures, 51 in all, among them hand-written
ones captured with `capture.py`: `wildcard-constant-keyword-query-strings-…`,
`span-queries-highlight-matching-spans-only`, `suggesters-ignore-dfs-statistics`): an integer
`minimum_should_match` on an all-required `match` (`operator: and`) matching nothing; a
`filter` / `filters` aggregation validating its sub-aggregations before building its queries;
the DFS phase building the post filter, and the post filter built before the sort; `nested`
queries filtering their child query only when it may match other documents
(`NestedHelper.mightMatchNonNestedDocs`, which also drops roll's special case for integral
`term` queries); `simple_query_string` per-field queries under a `dis_max` with tie breaker
1.0 in `HashMap` field order, and `query_string` fields in that order too; pattern field
expansion (`*`, `text*`) skipping fields no segment of the shard holds
(`MappedFieldType.mayExistInIndex`); `term` / `terms` / `match` on `constant_keyword` printing
Elasticsearch's rewrite reasons; `size: 0` building no scorer (a `function_score` that would
fail on negative scores, with a `_score` sort too); completion options fetched with the
search's `explain` and `inner_hits`; `wildcard` field queries printing as Elasticsearch's
`BinaryDvConfirmed*Query` and `fuzzy` on `wildcard` fields (it failed); geo point queries bare
(no constant-score wrapper), one circle / rectangle as Lucene's distance / box queries;
`_geo_distance` sort values bit-identical (Lucene's `SloppyMath` tables, which the JVM fills
with HotSpot's `Math.sin` / `Math.cos`: 36 entries differ from libm by an ulp, patched in
`search-index` `util::geo`); suggesters reading the shard's statistics under DFS (the phrase
suggester found nothing) and skipping shards whose query phase failed; span queries
highlighting only the terms of a matching span (unified: Lucene's sub-matches; plain: the
`WeightedSpanTermExtractor` ranges; fvh: `span_term` only; re-analysis drops tokens of terms
the query doesn't extract, so a `span_not` exclude excludes nothing there); date `range`
queries rewritten from the shard's indexed bounds (`isFieldWithinQuery`: none in range →
`match_none`, all → `exists`); a `function_score` whose query rewrites to `match_none` being
that `match_none`; `query_string` `*` as the default field's `exists` (all-fields: `*:*`); a
partial update keeping the document's routing; and Lucene's `Weight.count` rules where roll
answered more often (`FieldExistsQuery`: doc values alone give no count; `boosting`: none),
which decide the `size: 0` `track_total_hits` boundary. The harness learnt: `"open": true` entries in `known.json`
(roll bugs not fixed yet; tolerated unless `ROLL_DIFF_STRICT=1`), `ROLL_DIFF_REPLAY=<dir>`
(replay a run's minimized failures), comparing query descriptions with their clauses sorted
(the clause order of `dis_max` and of its tie-breaker-1.0 boolean rewrite follows hashes
salted per JVM), masking the doc id of a `function_score` invalid-score error, and no
`_doc`-sorted scrolls after deletes (Elasticsearch's delete tombstones shift doc ids).

Fixed in the fourth round (the extended grammar of `tests/differential/extended.rs`: more
field types, the rest of the Query DSL and aggregations, term vectors, `_validate`,
`_terms_enum`, runtime fields; seeds 1 and 15; 6 hand-written fixtures, 64 in all):
`query_string` syntax errors as Lucene's `ParseException`s (JavaCC's "Encountered … at line 1,
column N. Was expecting one of: …" with the expected tokens of each parser state, lexical
errors as `token_mgr_error`, both wrapped as plain Java exceptions so the root cause is the
`query_shard_exception`); root causes stopping before an `XContentParseException` (which is
not an Elasticsearch exception: `pinned` with an empty `organic`); aggregation parse errors
located in the request body (they were located in the re-serialized `aggs` object) and
failing a whole `_msearch`; term vectors' `filter` (`TermVectorsFilter`: tf-idf over the
shard's statistics, Lucene's priority queue ties, the stale document frequency a lone
segment's enum reports for a term it lacks), statistics read through the internal reader a
realtime get refreshes, zero `field_statistics` for fields the shard lacks and no term
statistics for missing terms; `_validate` with `all_shards` (shard ids, explanations), the
non-nested and alias filters in its explanations, and only the "failed to create query"
wrapper printing `[index/uuid]`; `terms_set` (no terms → `match_none`, unmapped fields as
plain terms, a missing `minimum_should_match_field` failing, the script printed as
`script(…)`); `function_score` functions printed as Java's `toString` (masked hashes) and a
`field_value_factor` on an unmapped field with `missing` scoring `missing` (roll matched
nothing); `_source` filtering of a parsed source (patched vectors, `fields` reading the
source) with map semantics, where `*` spans dots, and map filtering (those, and wildcard
excludes) printing every object it filters in Java `HashMap` order as Elasticsearch's
`XContentMapValues.filter` does (objects kept whole keep the document's order); `_shard_doc` named in `search_after`
errors; `numeric_type: double` missing values as infinities; `_terms_enum` counting shards
and selecting indices by their `can_match` (full-text queries on unmapped fields don't
rewrite to `match_none`, in field caps either); `size: 0` with aggregations and
`terminate_after` counting whole segments `Weight.count` answers for until the limit;
`unsigned_long` doc values outside x-pack's allowlist contexts (runtime fields) failing as a
list shortcut; `stored_fields: _none_` keeping `_id` for highlighting; knn queries on `flat`
indices scoring every vector; a `simple_query_string` phrase slop at the end of the query;
`exists` on an object covering multi-fields and `search_as_you_type` subfields; and
`span_near` clauses on different fields failing with Lucene's message. The harness masks
`[index/uuid]` in `_validate` errors, Java identity hashes and `[line:col]` in errors of
bodies with a substituted scroll / PIT id; `capture.py` sends bodies as the suite does
(compact, sorted keys), so locations in hand-written fixtures match.

Fixed in the review round (seeds 23 and 31; 5 hand-written fixtures, 69 in all): by-query
runs with `max_docs` on several shards (`_delete_by_query` / `_update_by_query` interleave
the shards by doc id, as the `_doc`-sorted search merges them; `_reindex` reads them one after
the other, as Elasticsearch 9.5.5 does); nested `inner_hits` sorts (`missing`, `mode`,
`_score`, printed missing values); collapse `inner_hits` beside nested ones and seeing
`runtime_mappings`; conjunctions scoring only docs every required clause matches (a
`function_score` lead no longer fails a shard with a NaN score); `query_string` edge cases
(`field:>` is a plain term, `!` ends a term, empty groups, boost and quote errors); `boosting`
and `function_score` over a query that rewrites to `match_none`; `significant_terms`
background frequencies within one segment; `diversified_sampler` and docs without the field;
term vector statistics after a realtime get; null vectors dropped from filtered `_source`;
completion options with `script_fields`, without `_explanation`, and their shard failures
(a non-completion or unmapped field, a failing fetch: partial results or "all shards
failed", options of a failed fetch kept as text and score); the `exception` type of
`ElasticsearchException`; `terminate_after` counting only the hits that pass `post_filter`
and `min_score`; `terminated_early: false` on count-only requests (size 0, accurate totals,
no aggregations / suggest / knn / profile); `numeric_type: long | date` on `scaled_float`
(truncated longs, `search_after` bounds included; a shard's top hits are still picked by the
scaled value, which only differs on ties at the page boundary); `exists` on a root
`flattened` field printed on `._keyed`; `_count` and `_explain` wrapping body parse errors
as `parsing_exception` "Failed to parse"; "Partial shards failure" without a `caused_by`;
`profile.request` printing `track_total_hits` as an int. The harness no longer sorts the words
of explanations: only the operands of ` | ` groups and runs of clauses sharing a value on
different fields (multi-field expansions) are sorted.

Open from seeds 15, 23 and 31 (not fixed yet): `unsigned_long` sort values in `top_hits`
(Elasticsearch prints the raw sortable long) and with `numeric_type: double`; a composite
`histogram` `after_key` over several indices; empty clauses inside aggregation filters
(`filters`, `adjacency_matrix`: Elasticsearch fails at parse time with the
`x_content_parse_exception` chain, roll fails each shard); `_explain` / `_validate`
descriptions of several rewrites (`ids` rewritten to `match_none`, `combined_fields` on
unmapped fields, `BinaryDocValuesRangeQuery`, `CaseInsensitiveWildcardQuery`, masked fields
in `span_field_masking`); `_msearch` failure order across indices; `rescore` queries' inner hits
(Elasticsearch extracts none); `fields` with `stored_fields` returning `_source`; DFS with a
`knn` query feeding aggregations; `min_score` with a `filter` aggregation; `more_like_this`
on fields of a string type roll calls unsupported; the term suggester's candidates for short
misspellings; empty-clause errors inside `dis_max` and `filters`; a completion suggester with
a `bool` sort and `track_scores` failing a shard in Elasticsearch; `significant_terms`
`background_filter` with `more_like_this` (cachability error in Elasticsearch).

Fixed in round 6 (seeds 23 and 100–124): `query_string` bare-term runs analyzed as one text
(Lucene's `MultiTerm` with `splitOnWhitespace=false` and Lucene 10's `addMultiTermClauses`),
`>x` / `>=x` / `<x` / `<=x` read from the text and only with a parser field (`fields` lists
analyze them); `fuzzy` on numbers and dates failing as Elasticsearch's
`MappedFieldType.fuzzyQuery`; keyword and text ranges printed without `ConstantScore(…)`;
`ids: {}` rewritten to `match_none` everywhere; `top_hits` / `top_metrics` sorts honour
`numeric_type` (long, double, date, date_nanos conversions) and sort `unsigned_long` by its raw
sign-flipped longs (missing values as Long extremes; `top_metrics` prints them shifted);
`numeric_type: double` on `unsigned_long` search sorts prints doubles; `scaled_float` values
rounded like `Math.round` (-22.5 is -22); queries inside `filter`, `filters` and
`adjacency_matrix` parsed with the request, in body order, with the `[filters] failed to
parse field [key]` wrapper and the inner location; `_count` / `_explain` wrap an empty clause in
`Failed to parse`; `_validate`'s detailed message stops at `XContentParseException`; span
queries check their clauses' fields as Lucene's constructors do (`Clauses must have same
field.`, `big and little not same field`); `[inner_hits] already contains an entry for key`
over the query and the post filter, and in `_count`; nested inner hits drop `_id` under
`stored_fields: _none_`; `_explain` looks the document up before building the query (404
first); the `composite` parent check names Elasticsearch's factories
(`DiversifiedAggregatorFactory`, `BinaryRangeAggregatorFactory`, …); by-query and reindex
bodies re-serialized in `HashMap` order (which error comes first, and its location);
`match_only_text` fuzzy and one-term phrase prefix queries score constantly; DFS term
statistics summed over the shards whose weights asked for the term (a phrase prefix without
expansions on a shard); `value_count` and `range` collect under `terminate_after` (only `min` /
`max` and filter-by-filter read whole segments, as in Elasticsearch); the exists-as-
`_field_names` query counted by the total-hits shortcut; the plain highlighter ignores
intervals' pattern sources; phrase prefixes highlight as the span near Elasticsearch rewrites
them to; `more_like_this` highlights its selected terms; a suggest-only search (an empty
`suggest` too) skips the context checks (window, sort with rescore); the `knn` DFS profile
counts the vector rescoring of quantized fields (`search.vectors/210_knn_search_profile`).
Boolean clause order in descriptions compares as a multiset: Lucene's SHOULD-clause dedupe
iterates a `HashMap` of murmur3 hashes seeded per JVM, so Elasticsearch itself prints another
order after a restart (verified).

Open from round 6 (minimized in the run's failures, not committed): a sort of size 1–2 with
ties at the page edge picks the last tied doc (`perf_sort_text.json` #6 regressed with the
in-progress `top_field.rs` queue rewrite); `terminate_after` / `terminated_early` after deletes
of missing ids (Elasticsearch's tombstone segments disable count shortcuts and add a segment);
`composite` `after` keys on a `date_histogram` with `format` and `order: desc`; `_explain` /
`_validate` descriptions (`BinaryDocValuesRangeQuery` for range fields, `pinned` ids encoded
as `[fe 12]`, `FieldExistsQuery` for `text0` and flattened roots, `span_multi` as a term,
`function_score` explanations); the term suggester for `inedx`; the phrase suggester over two
indices; completion options' `fields` and highlighting; `fields` with `stored_fields` returning
`_source`; `collapse` with `fields` on multi-valued keywords; bulk no-op updates'
`_shards.successful`; `_terms_enum` `index_filter` shard counts; `max_score` overflowing to
`Infinity` under `pinned` + `rescore`; the rescore and sort conflict checked before the rescore
query builds; Elasticsearch failures it reports as 500s (`preProcess must be called first`,
a `global` under `date_histogram` NPE). `unsigned_long` sorted with `numeric_type: double` ties
`18446744073709551615` with missing values (both the raw long maximum).

Open differences (most frequent first): the phrase suggester's candidates and scores after
deletes (`options.length`, `options[].score`: Elasticsearch's `maxDoc` counts a tombstone per
delete; by design, see `known.json`); fuzzy `match` under DFS (blended top-terms statistics);
`intervals` highlighting (Elasticsearch highlights the minimal interval's positions only);
`exists` on a field every live doc
has after deletes (Elasticsearch's soft-deleted docs keep it from rewriting to `*:*`); weight
matches stay off for `nested` with `ignore_unmapped` on an unmapped path; `query_string` with
`type: bool_prefix`; `exists` on `*` (Elasticsearch fails on `_doc_count`); query profiles'
per-term children (`TermQuery` under a term set); `collapse` validated before `rescore`;
and, by design (`known.json`), statistics that count
Elasticsearch's soft-deleted documents and delete tombstones (term / phrase suggester
frequencies after updates and merges, `_shard_doc` and `_doc` sort values, Lucene doc ids in
collapse errors).

## Client matrix

`tests/search/clients/run.sh [client…]` builds each client's image and runs it against two
in-memory search-dev instances (the elasticsearch dialect on `$ROLL_PORT`, the opensearch
dialect on `$ROLL_PORT+1`) with `--network host`; `CLIENTS_ES_URL` / `CLIENTS_OS_URL` point it
at running servers instead (a real Elasticsearch makes a baseline). Each client runs its product
check and a representative scenario: index with mappings, bulk (and the bulk helpers), search
with aggregations, scroll / scan and point in time, update and delete by query, errors.
Logs: `target/search-clients/<client>.log`.

| client | version | result |
|---|---|---|
| elasticsearch-py | 9.5.1 | pass |
| opensearch-py (opensearch dialect) | 3.2.0 | pass |
| @elastic/elasticsearch | 9.5.1 | pass |
| @opensearch-project/opensearch (opensearch dialect) | 3.9.0 | pass |
| elasticsearch-java | 9.5.5 | pass |
| go-elasticsearch | v9.5.2 | pass |
| elasticsearch-ruby | ~> 9.5.0 | pass |
| elasticsearch-php | 9.5.* | pass |
| django-elasticsearch-dsl (Django 5.2, elasticsearch 9.0) | 9.0 | pass |
| Laravel Scout 11 with babenkoivan/elastic-scout-driver 6 (Laravel 13, elasticsearch-php 9) | 11.x / 6.x | pass |
| searchkick (its own test suite, v6.1.2) | 6.1.2 | 540 runs, 1693 assertions, 0 failures, 0 errors (17 skips of its own) |

## Tools

The dashboards and log shippers teams already run, pinned and unmodified, each in its own
container against two in-memory search-dev nodes: `tests/search/tools/run.sh [tool…]`
(`scripts/test-search.sh` runs it outside `--unit`; logs in `target/search-tools/<tool>.log`).
The tools log in as users of the cluster's own security, made as a team makes them on a roll
cluster: native users on the elasticsearch dialect (Kibana's `kibana-server` with the
`kibana_system` role, and a superuser that logs in to Kibana and that Grafana and the shippers
use), internal users on the opensearch one (`kibanaserver`, and an `all_access` user). Each tool was first run against a real Elasticsearch 9.5.5
(or OpenSearch 3.9.0) with the same steps, and roll's answers compared through a logging proxy.

| tool | version | what's checked | result |
|---|---|---|---|
| Kibana | 9.5.5 | starts as a `kibana_system` user; its saved-object, task manager, alerting and cases indices migrate; alerting makes its ES\|QL views; a user logs in (basic, `_security/_authenticate`); a data view is saved and lists its fields; Discover's search with a `date_histogram` (async search); ES\|QL in Discover; a restart keeps the data view | pass |
| OpenSearch Dashboards | 3.9.0 | starts as `kibanaserver` with its security plugin; a user logs in (`authinfo`, `dashboardsinfo`); an index pattern is saved in the global tenant's `.kibana` and lists its fields; Discover's search with a `date_histogram`; a saved object made in a custom tenant lands in the tenant's index and is invisible from the global and private tenants and to a user the tenant isn't granted to; a restart keeps the index pattern and the tenant's object | pass |
| Grafana, Elasticsearch data source | 13.3.2 | "Save & test"; a `date_histogram` metric query (count, average); a logs query; a terms (table) query | pass |
| Filebeat | 9.5.5 | checks the cluster (product, version, license), loads its index template and ILM policy, and ships a 20-line log into the data stream `filebeat-9.5.5` | pass |
| Logstash (`elasticsearch` output) | 9.5.5 | checks the cluster and ships into `logs-generic-default` (ECS on: a data stream from the built-in `logs` template) | pass |
| Fluent Bit (`es` output) | 5.2.1 | ships into `fluent-bit` (the line in `log`) | pass, with `Suppress_Type_Name On` as Fluent Bit documents for Elasticsearch 8 and later |
| Vector (`elasticsearch` sink) | 0.63.0 | reads the version, ships into `vector-%Y.%m.%d` | pass |

What the matrix found, fixed (each with a differential fixture from the real servers:
`tests/fixtures/xpack/tools.json`, `tests/fixtures/rest/os_security_dashboards.json`):

- `GET _security/privilege/<application>` answered 404 for an application with no privileges;
  Elasticsearch answers 200 `{}` (404 only for named privileges). Kibana reads its own so before
  registering them, and logged an error on every start.
- `POST _monitoring/bulk` (Kibana, Logstash and Beats send their stats there) was a 501; it's
  now checked and answered `ignored`, as Elasticsearch does with collection off, its default.
- ES|QL refused a source starting with a dot (`FROM .alert-actions`, Kibana's alerting), also as
  an exclusion (`-.ds-x`), a remote's (`c1:.alerts-*`) and in `LOOKUP JOIN .lookup-x`.
- ES|QL views were authorized against every index instead of by their own names, so Kibana's
  `kibana_system` user couldn't make alerting's `$.alert-*` views. Now, as Elasticsearch
  resolves them: each concrete name in a list is checked as given (`_all` in a list is a name),
  wildcards and `_all` or no name alone are narrowed to the views the caller may use (an empty
  list when none), `-name` excludes, and a role granting the action on no view is refused;
  `create_view`, `delete_view`, `read_view_metadata` and `manage_view` grant the view actions.
- OpenSearch Dashboards' security plugin reads `_plugins/_security/dashboardsinfo` and
  `tenantinfo` (404 before).
- Kibana's alerting v2 dispatcher calls ES|QL's `JSON_EXTRACT`, which roll didn't have. It's
  [below](#esql-json_extract).
- OpenSearch Dashboards' multitenancy (private, global and custom tenants) wasn't there: one
  `.kibana` per cluster, the `securitytenant` header unread. It's
  [below](#opensearch-dashboards-multitenancy).

What doesn't work yet:

- **Kibana's own monitoring** isn't collected: `_monitoring/bulk` is ignored, as on
  Elasticsearch by default; Stack Monitoring shows no data.
- Not run: Kibana's Lens and TSVB, alert rules and connectors, Fleet and Elastic Agent,
  Metricbeat and the other Beats, OpenSearch Dashboards' plugins (alerting, query workbench),
  Grafana's alerting.

### ES\|QL `JSON_EXTRACT`

`JSON_EXTRACT(string, path)` as Elasticsearch 9.5.5 answers it
(`search_es::xpack::esql::json_extract`; `tests/fixtures/rest/esql_json_extract.json`, 33 steps
captured from the image). The path is its JSONPath subset (`a.b`, `['a.b']`, `[0]`, an optional
`$`; no wildcards, slices, filters or negative indices) with each of its error messages and
positions: a constant path is parsed while planning (a 400 `illegal_argument_exception`, also
inside `CONCAT`), unless the document is `null`; a path read from a document fails its row with
a warning. Each row reads the document the way Elasticsearch's streaming parser does: lazily
(text after the value found is never read, so `{"a":1` gives `1`, and `{"a":1}x` too), with its
settings (comments, no single quotes, unquoted names, trailing commas, leading zeros or
`NaN`; a duplicate key fails when it's read; nesting at most 1000 deep and numbers at most 1000
digits; a byte order mark skipped). Strings come back decoded (an unpaired surrogate as U+FFFD),
numbers, objects and arrays as the document's own bytes (whitespace and comments inside kept, a
number at the root with the blank after it), `true`/`false` as text, JSON `null` as `null`
without a warning; an invalid document, a missing path and an index past the end are `null` with
Elasticsearch's warnings, and a multi-valued argument with its multi-value warning. The result is
`keyword`; the first argument is `keyword`, `text` or `_source`. The walk is linear and
iterative and allocates nothing from what the document claims.

Differences: a path that Elasticsearch's optimizer propagates as a constant from a `ROW` column
(`ROW p = "a[" | EVAL JSON_EXTRACT(j, p)`) is a 400 there and a per-row warning in roll, which
folds only expressions without columns; `_source` is the document as roll stores it (whitespace
between tokens isn't kept); Jackson's 20 MB limit on one string isn't applied.

### OpenSearch Dashboards multitenancy

The Security plugin's tenants on an opensearch-flavor cluster, as OpenSearch 3.9 runs them
(`search_es::xpack::security::opensearch::tenants`). The fixtures were captured from OpenSearch
3.9.0 with its demo security configuration:
- `tests/fixtures/rest/os_security_tenants.json`, 56 steps.
- `os_security_tenants_more.json`: tenant patterns with `${user_name}`, the user's own name,
  escaped and date-math names, multi-item requests, scroll continuation, the global tenant of
  `kibana_user`, and items decided one by one.

- Dashboards sends its saved-object requests to `.kibana` as the signed-in user, with the
  tenant in a `securitytenant` header (`security_tenant` also counts):
  - none or empty for the global tenant;
  - `__user__`, or the user's own name, for the user's private tenant;
  - otherwise a tenant's name (`global_tenant` is an ordinary tenant name here).

  `authinfo` and `account` report the header as `user_requested_tenant`, and every 403 names it
  (`requestedTenant=…`).
- The tenant needs the user's roles. Each role's `tenant_permissions` grants
  `kibana_all_write`, or `kibana_all_read`, which allows only getting and searching; the
  patterns have `${user_name}` and the user's other variables substituted. A tenant other than
  the private one must exist.
  - A holder of the `kibana_user` role has the global tenant, writable, unless one of its roles
    names `global_tenant` (a copy of `kibana_user`'s permissions under another name doesn't
    get it).
  - The global tenant is `.kibana` itself. Reaching `.kibana`, or an alias over it, needs the
    global tenant for the action as well as the index privileges. This is decided on the names
    a request resolves to, wherever it resolves them: a wildcard (`.kib*na`), a list, an alias,
    a by-query, `_aliases`, a scroll or point in time, a multi-search template, multi term
    vectors, a reindex's destination or its script's `ctx._index`, and a pipeline's `_index`.
    A wildcard that also reaches other indices skips `.kibana` instead.
  - Any other tenant is its index, `.kibana_<Java hashCode of the name>_<name lowercased, only
    [a-z0-9]>`, used without index privileges of its own.
  - A write to a tenant without an index first makes `<index>_1` with the alias `<index>`: one
    shard, `auto_expand_replicas: 0-1`, and no index template applied (a template's aliases,
    settings or pipelines are anyone's who may put a template). No index template applies to
    any name of the dashboards index's family either: `.kibana`, its versions (`.kibana_<n>`),
    and any tenant-shaped name with its versions (Dashboards' migrations make `<index>_2`).
  - The dashboards index's versions (`.kibana_<n>`, which a migration leaves behind) are the
    global tenant's like `.kibana` itself.
  - The dashboards server user (`kibanaserver`) is never moved.
- A request whose path names `.kibana` (date math too) is decided as a whole, before
  authorization. A single document's write also needs `indices:data/write/bulk`. A
  multi-search template needs `indices:data/read/msearch/template`, as on OpenSearch
  (`cluster_composite_ops` doesn't grant it).
- Some requests' `.kibana` items are each decided where the request's own handler has read
  them, as the plugin decides each shard request. These are:
  - each item of a bulk or multi-get;
  - each search of a multi-search;
  - a reindex's source and destination.

  This includes items whose names are written with a JSON escape or as date math, and bodies
  with blank or comment lines. Each item goes to its tenant's index, or stays on `.kibana` for
  the global tenant. If the tenant doesn't allow the item's action, the item gets the plugin's
  403 for that action on its own: `indices:data/write/bulk[s]`,
  `indices:data/read/mget[shard]`, or `indices:data/read/search` for a multi-search's search
  or a reindex's source.

  So a read-only global tenant can't write shared objects, and a user without a tenant can't
  read it, through any of these requests. OpenSearch refuses a multi-search or reindex
  touching a tenant the user lacks as a whole, roll refuses each such search. OpenSearch also
  mishandles two of these cases, and roll doesn't copy them; both are skipped steps in
  `os_security_tenants_more.json`:
  - a tenant user's `.kibana` item in a mixed bulk lands in the global `.kibana`;
  - one in a mixed multi-get is read as a missing index.
- `dashboardsinfo` reports multitenancy and private tenants on (the plugin's defaults).
  `tenantinfo` lists the tenant indices and aliases by name with their tenant (`__private__` for
  a user's), for the dashboards server user only. `authinfo` and `account` list a user's tenants
  in the plugin's order.
- A tenant name only ever becomes that one sanitized index name, and only for a tenant the
  user's roles grant, so no header reaches another index. Deciding a request's items is linear
  in them: the tenant is decided once per request.
- Two rules are roll's own, deliberately stronger than OpenSearch 3.9, so a private tenant
  stays its user's:
  - Index privileges never reach a private tenant's index, whether its user exists yet or
    not. This covers any name shaped like a tenant's index, `.kibana_<int>_<[a-z0-9]*>` and its
    versions (`_<n>`), that isn't a shared tenant's or the caller's own.
    - A name given outright is a 403: a read, a write, making the index, or putting an alias
      named like one.
    - An alias over such an index, however it was made, is refused the same way.
    - A wildcard or an empty expression skips these indices, as Elasticsearch narrows
      wildcards to what the caller may use: searches, `_count`, `_field_caps`,
      `_cat/indices`, `_cat/count`, `_settings`, `_stats`, `_mapping`, `_alias`, `_refresh`
      and `_flush`.
    - A private tenant's index is recorded as its user's when it's made, or when its user
      first uses it, so a user whose name collides with another's (the same Java hash and
      sanitized name) never reaches the other's index.

    On OpenSearch the static `kibana_user` role (`.kibana_*`, given to every Dashboards user)
    reads and writes every user's private tenant. A user can also make the private index of a
    user who doesn't exist yet, or read a deleted user's, and read what lands in it. Only the
    dashboards server user and the security admin (the owner, `all_access`,
    `security_rest_api_access`) are exempt.
  - The plugin gives a private tenant the index a shared tenant of the same name has, and
    Java's hash makes other collisions easy to build. roll refuses a private tenant whose index
    is a shared tenant's or another user's, and a shared tenant whose index is a user's
    private one.
- A request that also names another tenant's index (`.kibana_<hash>_<name>`) is refused as a
  whole on OpenSearch; roll refuses those items one by one and answers the rest.
- A tenant's scroll continues as on OpenSearch: its user may continue it with or without the
  tenant header.
  - Continuing a scroll needs the cluster action `indices:data/read/scroll`, which
    `cluster_composite_ops_ro` grants, and clearing it needs `indices:data/read/scroll/clear`.
  - Another user's continuation is refused as a missing context (404, as Elasticsearch does),
    where OpenSearch answers 403 `Wrong user in reader context`.
- `.kibana` and its tenants' indices aren't hidden on an opensearch-flavor cluster, as on
  OpenSearch (Dashboards' migration reads them through `GET _alias`, which skips hidden
  indices). Before #1659 roll hid them when it made them, and it can't tell that setting from an
  `index.hidden` a request or a template set, so it leaves it. If Dashboards' migration stalls
  with its alias on two indices, un-hide them once:
  `PUT /.kibana*/_settings {"index.hidden": false}`.

## Performance

**How big one cluster can get** on one node: [docs/benchmarks/search.md, "Size ceiling"](../benchmarks/search.md#size-ceiling-2026-12-02).
In short:
- One shard reached 65.9M log documents (9.7 GiB) at 40,000–100,000 docs/s on 4 cores without
  an error.
- Memory stayed under 2 GiB.
- Queries slow down with the segment count while today's single merge thread lags (above
  ~20,000 docs/s a shard).
- Full-range aggregations cost 20–50 ns a document.
- A takeover downloads the whole shard first.
- roll's equivalent of Elasticsearch's 10–50 GB shard guidance is about 10 GiB a shard for now.

Full methodology, hardware and every number: [docs/benchmarks/search.md](../benchmarks/search.md)
(`scripts/bench-search.sh`: both targets in Docker on the same 4 cores / 8 threads and 4 GiB,
runs interleaved, medians over rounds). Final run of the round (2026-10-26, the merged tree on a
quiet host). Micro suite (one shard, 50,000 generated documents, per request, lower is better),
roll `search-dev --release` vs Elasticsearch 9.5.5, wall time and server CPU:

| workload | roll | Elasticsearch 9.5.5 | roll CPU | Elasticsearch CPU |
|---|---:|---:|---:|---:|
| bulk 50k docs (1k-doc batches) | 0.94 s | 1.99 s | 1.29 s | 3.51 s |
| match | 1.517 ms | 2.465 ms | 1.139 ms | 4.300 ms |
| match, 2 terms (or) | 2.139 ms | 3.059 ms | 1.699 ms | 3.614 ms |
| bool_filter_range | 0.567 ms | 2.312 ms | 0.401 ms | 2.834 ms |
| terms_agg (no cache) | 1.846 ms | 7.781 ms | 1.505 ms | 10.272 ms |
| date_histogram (no cache) | 2.118 ms | 7.885 ms | 1.744 ms | 8.089 ms |
| sort_field | 1.745 ms | 2.828 ms | 1.346 ms | 3.275 ms |
| match_all_count (no cache) | 0.299 ms | 1.471 ms | 0.215 ms | 1.069 ms |
| get | 0.365 ms | 1.406 ms | 0.176 ms | 1.303 ms |

roll wins all 17 micro rows (1.4–4.9x wall, 2.1–7.8x CPU). Rally (same pinning, two rounds
each): `http_logs` (2%, 4.95M docs, 10 shards per search) roll wins every query task (sorts
1.2–2.3x, `asc_sort_with_after_timestamp` 1.7 vs 5.5 ms, `hourly_agg` 43.6 vs 67.9 ms, `scroll`
453 vs 479 ms) and indexes at par (240k vs 250k docs/s, Elasticsearch's rounds 193k–307k).
`geonames` (10%, 1.1M docs): roll wins every task but two script scores
(`decay_geo_gauss_script_score` 37.1 vs 34.7 ms, inside Elasticsearch's spread;
`field_value_script_score` 21.8 vs 20.1 ms), loads 1.5x faster (109k vs 75k docs/s), and
`scroll` takes 485 vs 698 ms. Footprint: 24 MiB idle RSS against 2.6 GiB, 192 against 263 store
bytes per document, a wake after idle unload answers in 27 ms (an Elasticsearch node restart
takes 21 s). This run found a per-search cost the lanes had added (`available_parallelism`
re-reading cgroup files several times per request, 28% of a `size: 0` search's CPU), fixed by
looking it up once. Round 6 (fetch phase): stored fields in 2 KiB zstd chunks with a dictionary
in every segment (a random document read 15–21 µs → 3–4 µs; 8–18% more stored bytes), ASCII
fast paths in the unified highlighter's break iterators and `_score` rendering: server CPU of a
10-hit `match` 0.78 → 0.43 ms, a 100-hit one 5.0 → 1.6 ms, a highlighted one 1.0–1.2 → 0.6 ms,
results unchanged (both YAML suites at their thresholds). Then: `_source` includes/excludes
filter the stored text straight into the response (no tree; 10-hit filtered searches −10–12%
CPU), highlighting reuses the hit's stored fields and the leaf weights of its matched-clause
test across a page's hits, and `index.codec: best_compression` stores fields in zstd level 6,
16 KiB chunks (−25–29% stored bytes on geonames / http_logs, 20 µs instead of 3–4 µs per random
document).

Round 6 (query execution; geonames 1.1M docs on 5 shards, roll and a private Elasticsearch
9.5.5 pinned to the same 8 hardware threads, server CPU per request on a saturated host; the
numbers are in the benchmarks' round 6 tuning log): roll answers sooner than Elasticsearch (or
at par: `composite` 23–32 vs 28–31 ms over the runs) on every query family measured, and uses
less CPU on all but one: `match` or/and, `prefix`,
`regexp`, `fuzzy` (at par), `range`, `terms`, `span_near`, `match_phrase`, multi-key and
1,000-hit keyword sorts, `search_after`, `collapse` (51 vs 70 ms), `cardinality` (93 vs 170 ms,
was 305), `composite` (99 vs 113–153 ms, was 291), `percentiles` (157 vs 244 ms), `terms` on a
high-cardinality keyword, `histogram` with sub-aggregations (32 vs 53 ms, was 60),
`significant_terms` (12 vs 13–18 ms, was 31) and every script score. The exception is a
`*infix*` `wildcard` over a 1M-term keyword (86 vs 78 ms CPU, 20 vs 22 ms wall).
`function_score` / `script_score` top hits search a shard in slices when the request has
fewer shards than cores (CPU-neutral, the same hits); aggregations don't split into slices
(that needs a per-shard reduce that keeps every aggregation's shard-level result exact).

Round 6 (indexing, memory, every Rally track; numbers in the benchmarks' round 6 section):
1M `http_logs` documents in 5,000-doc bulks, roll indexes 104k / 246k / 274k docs/s at 1 / 8 /
32 clients against Elasticsearch's 89k / 192k / 227k, with lower bulk p50 (47 / 157 / 545 vs
56 / 189 / 660 ms) and 28 vs 32.5 µs of server CPU per document; Rally `so` 56k vs 32k docs/s.
`_bulk` applies its shards' writes in parallel, as Elasticsearch's shard-level bulks do (each
shard in request order), natural merges BP-reorder only segments of 2^18 docs or more, `ip`
and `match_only_text` take the bulk fast path. `percolate` verifies each distinct stored query
once: Rally `percolator` `ignore_me` 15 ms (was 5.9 s; Elasticsearch 4.6 s), its filter form
5.6 ms (Elasticsearch 8.6 ms). An idle node makes no periodic system calls (the purge governor
parks), RSS stays flat over sustained loads, and a fresh node on object storage (MinIO, 878 MB
index) answers its first search in 582 ms p50, 650 ms max. Rally tracks still lost (handed
to the query lanes): k-NN search (`so_vector` 4–9x, `dense_vector` 2–5x), `range` queries on
range fields (`noaa`, 3.5–12x), date-histogram / histogram aggregations over range filters
(`nyc_taxis`, 2.7–5.5x), nested aggregations and inner hits (`nested`, 1.3–2.6x); `pmc` and
`percolator` win every task.

### Durable writes

Every index, delete and update is one record in the node's group-committed WAL and is
acknowledged per `index.translog.durability` (default `request`: after the fsync that holds
it); a write never cuts a segment, so refresh, flush and merge follow Elasticsearch's policy.
`cargo test --release -p search-server --test bench durable_indexing_throughput -- --ignored
--nocapture` (in-process node, documents per second, higher is better; same busy 16-core
machine, before = the per-write-group segment flush of the previous round):

| workload | before, tmpfs | now, tmpfs | before, disk | now, disk | in memory |
|---|---:|---:|---:|---:|---:|
| single docs, 1 client | 1,079 | 5,197 | 3 | 56 | 32,515 |
| single docs, 16 clients | 3,224 | 13,014 | 232 | 330 | 33,470 |
| bulk, 1k-doc requests | 6,519 | 24,693 | 4,093 | 18,484 | 37,480 |

On disk (a shared, heavily loaded md RAID: 10–18 ms per fsync) a lone client is bound by one
fsync per request; concurrent writers share fsyncs (16 clients: 8,000 writes in 3,471 commits)
and a bulk request is one commit.

Leader commits (round 2): while fsyncs average under 250 µs, a writer commits the WAL batch on
its own thread instead of handing it to the flusher thread and being woken again. Same bench,
tmpfs, release build, after other lanes' engine speedups, machine load 30–65, five runs each
(`WalConfig.leader_commits` off → on): single docs, 1 client 14,000–21,000 → 28,700–30,000/s
(in memory 44,000–48,000/s); 16 clients and bulk unchanged within the noise (103k–170k and
71k–103k docs/s both ways). On slow disks the flusher thread keeps committing as before.

New hardware (round 2, NVMe md RAID: 0.08–0.10 ms per fsync, load 23, release build, docs/s,
flusher thread only → leader commits; in memory for reference):

| workload | tmpfs | disk | in memory |
|---|---:|---:|---:|
| single docs, 1 client | 17,678 → 37,513 | 5,640 → 7,179 | 36,107–39,403 |
| single docs, 16 clients | 110,423 → 142,330 | 43,282 → 45,271 | 192,444–202,477 |
| bulk, 1k-doc requests | 79,650 → 55,752 | 57,274 → 64,992 | 75,945–78,680 |

A lone durable client on disk pays one fsync per write (2,000 writes, 2,000 commits); 16
clients share them (8,000 writes in about 1,600 commits) and a 1,000-document bulk request is
one commit. The tmpfs bulk figures vary run to run by ±30% at this load.

Round 3 (commits now also record the published view and statistics; same disk, release build,
machine load 35, one run): flusher only → leader commits, 1 client 3,127 → 6,112, 16 clients
40,731 → 52,288, bulk 62,108 → 56,121 docs/s; in memory 41,957 / 171,390 / 62,115. Within the
noise of round 2 (the write path is unchanged; the extra work is per commit, not per write).

Round 4 (same disk, release build, machine load 23, two runs; the write path is unchanged, the
new work is per commit and per snapshot): flusher only 1 client 5,602–6,195, leader commits
3,749–6,563 (the leader's first run was an outlier), 16 clients 57,503–61,852, bulk
53,991–86,878 docs/s; in memory 54,578–60,375 / 210,488–210,583 / 81,035–86,857.

Object-storage acknowledgements (`sync_objects`, leased cluster, SeaweedFS S3 on the same busy
machine, `bench sync_objects_ownership_check_cost`): the ownership check adds one LIST after the
WAL upload of each acknowledgement round (concurrent writers share it: 16 clients × 50 writes
took 350–450 checks), so 16 clients reach about half the rate without it (761 vs 1,323–1,558
docs/s); a lone client is bound by upload latency either way (90–320 docs/s).

Wake fidelity: the ES suite against `search-dev --data-dir` passes exactly the tests it passes in
memory (3809 of 3905, rounds 2 to 4). An idle unload is meant to be invisible, as if the node had
never stopped. A commit records what the searcher showed (`roll.instance.published`), so writes
nobody refreshed stay unsearchable across a graceful unload (`refresh_interval: -1`,
`realtime=false`) and become searchable when Elasticsearch would publish them; shard statistics
(indexing, get, search and search groups, request-cache hits, field usage, loaded field data)
carry over in the manifest; trained model deployments are cluster state as on Elasticsearch and
come back at wake, with their counters after a graceful unload. Async results (async search,
EQL, ES|QL, SQL async and cursors) are durable in `.async-search`, acknowledged with the request
that stored them. Since round 4 also: snapshot contents (each snapshotted shard's commit point is
pinned in object storage, sharing the index's segments, before the snapshot is recorded, so a
restore after an unload, a crash, the index's deletion, garbage collection or in a branch gets
every document back with its `_seq_no`, `_version` and `_primary_term`; snapshot deletions or
failed snapshots running at the same time never drop an unfinished snapshot's pins, an index
created while a snapshot is taken is pinned before the snapshot is recorded, deleting a snapshot
a restore is reading answers 503 `concurrent_snapshot_execution_exception` as Elasticsearch
does, pins a crash left unrecorded are swept after a wake once an hour old, and since round 6
empty shards get an empty pin, so a pin lost any other way fails the restore with 500
`snapshot_restore_exception` instead of restoring the shard empty, and before the restore creates
any index); the synonym rules an
analysis chain loaded (a set changed with `refresh=false`, or replaced by rules the chain can't
build, keeps them until a reload, as Elasticsearch's analyzers do); the request cache (its keys:
entries are rebuilt on use and count as hits); the segment order a shard opened with; the
soft-deletes retention lease (a reopened shard no longer merges away deletes a running one
retains); the translog figures (the unload's commit is no flush Elasticsearch would make, unless
the shard was inactive for 5 minutes, when Elasticsearch flushes on idle); and the flush and
search figures of indices without documents. A crash or a handoff still behaves like an
Elasticsearch restart (everything acknowledged is back and searchable). With
`--idle-unload-ms 1` (the cluster unloads after every request and wakes from object storage for
the next) 3809 of 3905 pass in round 4, the same as in memory (3775 in round 1, 3801 in round 2,
3804–3805 in round 3). A merge installed after the last refresh is traced back to the segments
the searcher showed, so unrefreshed writes stay hidden across it too (unless the searcher showed a
doc the merge dropped, or the merge exceeds 2M docs: then the wake shows everything). Still
different after a wake: cross-cluster search statistics, and the segment order of such a merge
(ties between equal scores may come out in another order until the next refresh would reorder
them anyway).

## Operations: tasks, thread pools, HTTP edges

Checked against Elasticsearch 9.5.5 (captures in
`crates/search-server/tests/fixtures/operations.json`, tests in `tests/operations.rs`):

- Searches are tasks. `_search` and `_count` run as `indices:data/read/search`, scrolls as
  `indices:data/read/scroll`, `_msearch`, search templates, point-in-time opens, ES|QL, SQL and
  EQL under their own actions, each with a `[phase/query]` child per shard
  (`shardId[[index][n]]`, scrolls `[phase/query+fetch/scroll]`), and a search an `_msearch` or
  template runs as an `indices:data/read/search` child. Descriptions are
  `SearchRequest.buildDescription` (`indices[..], search_type[..], source[..]` with the
  builder's defaults), `X-Opaque-Id` is copied to every child, search templates are not
  cancellable. `_tasks/_cancel` (by id or by `actions`) stops the search at its next check and
  answers with the cancelled tasks; the search fails with `task cancelled [by user request]`
  exactly as Elasticsearch's; a non-cancellable task answers `doesn't support cancellation`.
  `_cat/tasks` lists the real tasks. A client that disconnects cancels its search; a graceful
  stop lets requests run for 10 s, then cancels what still runs.
- A client that disconnects stops only a search, as on Elasticsearch, which cancels only what
  runs on a `RestCancellableNodeClient`. Everything else that changes something runs to its end.
  roll also stops the other requests that only read, such as `_analyze`, `_transform/_preview`,
  `_sql/translate`, a pipeline's `_simulate` and painless `_execute`. They change nothing, so the client can't tell the
  difference. The rows marked ✓ were checked on Elasticsearch 9.5.5: a mock inference endpoint
  held each call for 15 s, and the client gave up after 2 s.

  | Request | When its client disconnects |
  | --- | --- |
  | `_search`, `_msearch`, `_count`, templates, scrolls, `_knn_search`, `_terms_enum`, `_pit` (opening one; OpenSearch's `_search/point_in_time` too, a read by its action), `_rank_eval`, `_mvt`, ES\|QL, SQL, EQL, `_async_search` submit | stops (task cancelled) |
  | `_bulk`, `_doc` ✓, `_create` ✓, `_update` ✓, `DELETE` of a document | completes, the document lands |
  | `_update_by_query` ✓, `_delete_by_query`, `_reindex` (remote too) | completes |
  | index creation, mappings, settings, aliases, `_refresh`, `_flush`, `_forcemerge`, `_open`/`_close`, resizes, rollovers | completes |
  | `_snapshot` create and restore with `wait_for_completion` | completes |
  | `PUT _inference/…` ✓ (its check call to the endpoint), pipelines | completes |
  | `POST _inference/…` ✓ (a call to the endpoint, streamed ones too), OpenSearch's `_predict` | completes; the upstream call answers |
  | `DELETE` of a scroll, a point in time or an async result | completes |
- A node can cap how long one request computes, so that no tenant's request holds a
  worker of a node that many tenants share. Elasticsearch has no such cap. The cap is the node
  setting `roll.search.max_time` (rolld's `--search-max-time`): 60 s on a daemon with an
  operator token, none on an open daemon, and `0` turns it off. A value that isn't a time
  stops the node from starting. The time is fixed once per request, when it holds its thread
  pool slot, and bounds every phase, shard and nested search of it: the cap is never per shard
  or per phase. A request's own `timeout` (or `search.default_search_timeout`) still applies per
  shard's query phase, as on Elasticsearch, so a caller's larger `timeout` is held to the cap.
  - **The query phase:** when the cap fires, the search answers as Elasticsearch does when its
    timeout fires: the hits and aggregations collected so far, `timed_out: true` and the same
    `_shards`, or a 429 `search_timeout_exception` with `allow_partial_search_results=false`.
    This covers `_search`, `_msearch` (one cap for the whole request), search templates,
    search applications, retrievers (one cap for every child), `knn`, point-in-time pages and
    each cross-cluster part (each node applies its own cap). Async search runs its search as a
    request of its own: on a node with a cap it returns partial results, `timed_out: true`, once
    the cap passes.
  - **Scroll pages:** each page is a request with its own cap. Elasticsearch never times a
    scroll out. A page that passes the cap fails with `search_timeout_exception` and leaves the
    scroll where it was, because a page cut short would leave documents out of the scroll for
    good.
  - **`_count`:** a shard the cap stopped is reported as failed (`search_timeout_exception` in
    `_shards.failures`), so a count is never short without a sign; when every shard failed, the
    count fails. A shard the caller's own `timeout` stopped counts what it reached, as on
    Elasticsearch, and with `allow_partial_search_results=false` a timed-out shard fails the
    count.
  - **Phases without a partial answer:** the DFS and `knn` phases, the reduce (pipeline and
    `scripted_metric` scripts), the fetch phase (`script_fields`, inner hits) and `_explain`
    fail with `search_timeout_exception` once the cap passes. Elasticsearch doesn't time these
    out.
  - **By-query requests** (`_delete_by_query`, `_update_by_query`, `_reindex`, with or without
    `wait_for_completion`): the cap bounds each slice's search, never the run's writes or
    throttle waits, so a long sliced run whose every scan stays under the cap succeeds. A scan
    that passes the cap fails its slice with `search_timeout_exception` before the slice writes
    anything. The other slices run to their end (refreshed with `refresh=true`), and the run
    fails with the first failed slice's error, the others' suppressed, as a run with a failed
    slice does.
  - **Query languages:** ES|QL (`_query` and `_query/async`) and SQL read indices through doc
    values or an internal scroll, both under the request's cap: past it the query fails with
    `search_timeout_exception`. PPL pages over a point in time and fails the same way. EQL's
    searches are capped like any search: with `allow_partial_search_results` (the default) the
    response then says so (`timed_out: true`, `is_partial: true`), and without it the query
    fails.
  - **Background jobs:** each search a job makes is a request with its own cap. Transforms,
    enrich policies' loads, downsampling and the rollup indexer page through their sources with
    `allow_partial_search_results=false`, so a page the cap cut short is a failed search that
    the job reports and retries, never a short page taken as complete.
  - **Other requests that only read** (`_analyze`, painless `_execute`, `_render/template`, a
    pipeline's `_simulate`, previews, …): they end as a whole, with a 429
    `search_timeout_exception`.
  - **Writes** aren't cut off. The cap counts what is computed for a request's documents, all
    together: ingest pipelines, `_update` scripts, index-time scripts and analysis, but no
    waiting (an inference endpoint, a disk). A document that doesn't get done in what is left
    fails, in a `_bulk` as its item's error, and nothing of it is written, whatever its
    pipeline's `ignore_failure` and `on_failure` say: with a 400 `time_exceeded_exception` when it
    took the time itself (sent again, it would take as long), and with a 429
    `es_rejected_execution_exception` when the documents before it did, so that clients send it
    again, as they do what a full queue refused. In a by-query
    run, and in a watch, each document's (each condition's) script has a cap of its own.
  - **What counts:** everything a script does, its library calls too (streams, `BigInteger`,
    `equals` of nested lists), and every step of a pattern that backtracks (`pattern_replace`,
    `gsub`, `grok`, ES|QL's `REPLACE`). Painless's loop limit (`max_loop_counter`) applies besides.
- A `BigDecimal` is brought to another scale with at most 100,000 more digits. Past that it's
  Java's `ArithmeticException: BigInteger would overflow supported range`, which Java raises
  only from 715 million digits on. Comparing decimals and cutting digits off needs none.
- Thread pools gate requests: `search` (int(p * 3 / 2) + 1, queue size * 1000), `write` (p,
  queue max(10000, 750 * p)), `get` and `analyze` (1, queue 16) take a slot per request and
  queue FIFO behind a full pool; a full queue refuses with 429
  `es_rejected_execution_exception` and the executor's description as reason, shaped per API
  (searches: every shard failed; `_msearch` and `_bulk`: 200 with each item refused;
  single-document APIs: the rejection). `thread_pool.<name>.size` / `.queue_size` node
  settings resize them. `_cat/thread_pool`, `_nodes/stats` and `_info/thread_pool` report live
  `threads`, `active`, `queue`, `rejected`, `largest` and `completed`, and list Elasticsearch
  9.5.5's 43 pools with its sizes (checked at 1, 2, 16 and 36 processors; `esql_worker`'s queue
  depends on the heap there and is approximated).
- The indexing throttle is reported as Elasticsearch 9.5.5 reports it (checked against it with
  a shard whose merges were held back): `indexing.is_throttled` is true on a shard while its
  merges are behind and it takes one write at a time, and on every total that shard is part of
  (the index's `primaries` and `total`, `_all`, and `_nodes/stats` at every `level`).
  `indexing.throttle_time_in_millis` (`throttle_time` with `?human`) is the wall-clock time the
  shard has been throttled: it grows while the throttle is on, also when nobody writes, stays
  where it stopped once the merges catch up, and totals are the sum of their shards', also
  inside one response while the clock runs (each shard's is read once a response). OpenSearch
  has the same two fields with the same meaning. `_cat/indices`, `_cat/shards` and `_cat/nodes`
  have no column for either in Elasticsearch, and none here.
  - **Differs:** the time is kept across an unload, as roll keeps a shard's other indexing
    counters (Elasticsearch's start over when a shard's engine does). Elasticsearch 9.1+ starts
    throttling only once its merges' I/O rate limit is at its maximum, while
    `index.merge.scheduler.auto_throttle` is true (its default; roll accepts the setting and
    applies none of it); roll's merges have no such limit, so a shard is throttled as soon as more than `max_merge_count` merges are in
    flight. `index.merge.scheduler.max_merge_count` and `max_thread_count` are accepted and not
    applied: the count is the shard's merge threads + 5.
- HTTP: an `Expect` other than `100-continue` gets an empty 417 and the connection closes; an
  absolute-form request target is routed as written (400 `no handler found`); a corrupt gzip or
  deflate body closes the connection without an answer, as Elasticsearch 9.5.5 does (not a 400);
  bodies over `http.max_content_length` (also with `Expect: 100-continue` or chunked) get the
  empty 413. A connection's first request head is checked as Netty checks it before hyper
  parses it, and answered byte for byte as Elasticsearch 9.5.5 does: a missing version
  (`text is empty (possibly HTTP/0.9)`), `invalid version format: ...`, `Unexpected http
  protocol version: HTTP/2.5` (with that version in the status line), a header name with a
  non-token character, no colon, several `Content-Length` fields, `Transfer-Encoding` on
  HTTP/1.0 (`transfer_encoding_not_allowed_exception`) or next to `Content-Length`
  (`content_length_not_allowed_exception`), a bare line feed
  (`invalid_line_separator_exception`); a non-numeric `Content-Length` closes the connection.
  Still different: roll closes the connections Elasticsearch keeps open after some of these
  answers; later heads on a kept-alive connection are hyper's (it closes on the malformed
  ones and frames a `Content-Length` next to `Transfer-Encoding` by the latter); and roll sends
  `Content-Length` where Elasticsearch streams some responses chunked (`_cat`).
- CORS (`http.cors.*`, set per cluster through roll's API: README, "Search from the
  browser"): diffed against Elasticsearch 9.5.5 with `http.cors.enabled: true`. Preflights are
  answered before authentication (200 with one `Access-Control-Allow-Methods` and one
  `Access-Control-Allow-Headers` line per value, in Elasticsearch's order, and
  `Access-Control-Max-Age`; an empty 403 for another origin); authenticated requests from an
  origin that isn't allowed get an empty 403, unauthenticated ones their 401 without CORS
  headers; answers to an allowed origin, errors included, carry `Access-Control-Allow-Origin`,
  `Vary: origin` and `Access-Control-Expose-Headers: X-elastic-product`; the request's own host
  counts as allowed. Differences: `*` is answered with `Vary: origin` too, a preflight carries no
  `Date` (roll sends none anywhere), `allow-credentials` can't be turned on, and the settings
  apply per cluster without a restart. A browser key's rate limit answers 429
  `es_rejected_execution_exception` with `Retry-After`, which Elasticsearch has no setting for.
- Document level security around a filter, as Elasticsearch keeps it: documents another query
  reads (a terms lookup, an indexed shape, `more_like_this` items, `percolate`'s stored
  document) are read as the caller, so one its filter hides is missing and hidden fields are left
  out; term vectors of a hidden document are `found: false`; `suggest` and `profile` are refused
  (400 `action_request_validation_exception`) where the caller's documents are restricted. A
  `_reindex` is authorized as Elasticsearch authorizes it: its action by name (`write` on some
  index), then its source searched as the caller (wildcards narrowed to what it may read, its
  document and field level security applied, so only what it sees is copied) and each write
  authorized as a bulk item at the index it goes to (a script's `_index` and `ctx.op = 'delete'`
  too); a remote source is read with its own credentials. A `_delete_by_query` and an
  `_update_by_query` need their own action on the indices they name and, because their scan is
  a search made as the caller, `indices:data/read/search` on each of them too: 403 naming the
  search otherwise, as on Elasticsearch 9.5.5 and OpenSearch 3.9. So `index`, `delete` or `write`
  without `read` runs neither (a caller who may write and not read would learn what an index
  holds from `total`), and an API key needs the search on its own descriptors as well as its
  owner's. A wildcard is resolved for the request's own action and then searched as named: one
  index the caller writes and may not search refuses the request, unless `ignore_unavailable`
  drops it. The scan applies the caller's document and field level security. Once it finds
  something to write, the run also needs `indices:data/write/bulk`, as the `_bulk` its writes
  are does (by name on Elasticsearch, a cluster permission on OpenSearch): `index`, `delete`,
  `write` and `all` hold it, and a raw `indices:data/write/update` or `…/delete` with `read` is
  403 naming the bulk, as on both. Each write is then authorized as an item of that bulk, on
  the index the document is in (as observed on Elasticsearch 9.5.5 and OpenSearch 3.9):

  | The write | Needs, on the document's index |
  |---|---|
  | any | `indices:data/write/bulk[s]` |
  | a delete by query's | `indices:data/write/delete` |
  | an update by query's | `indices:data/write/index:op_type/index` (`index`, `create`, `write`, `all`; not `indices:data/write/update`) |
  | an update by query's, its script setting `ctx.op = 'delete'` | `indices:data/write/delete` |

  A write the caller may not make is that document's entry in `failures`
  (`{"index", "id", "cause": {"type": "security_exception", "reason": "action
  [indices:data/write/delete] is unauthorized for user […] with effective roles […] on indices
  […], this action is granted by the index privileges [delete,write,all]"}, "status": 403}`),
  the batch's other writes are made, and the run ends with that batch: a 403 whose body is the
  by-query's, `conflicts=proceed` or not, and the same `failures` in the task's response with
  `wait_for_completion=false`. The items name the index, not what the request reached it by,
  so a grant on an alias alone writes nothing through it (every item fails on the shard
  action). On OpenSearch a shard's writes are one request, authorized as one: the shard action
  and the action of each kind of item in it, so one of them missing fails every item of that
  shard, each naming all that is missing (`no permissions for [indices:data/write/delete,
  indices:data/write/index] and User […]`, the shard action first, then the items' as they
  come); `_bulk` is authorized the same way there, so an index item beside a delete the caller
  may not make isn't written. A run that reads a second batch reads it as its caller's scroll:
  `indices:data/read/scroll` by name on Elasticsearch (`read` and `all` hold it; a raw
  `indices:data/read/search` doesn't), a cluster permission on OpenSearch, else a plain 403
  naming the scroll with the first batch written, as on both. A run that stops at `max_docs`
  or finds nothing reads no second batch.

  A scroll's next page (`GET` or `POST _search/scroll`) is authorized as Elasticsearch 9.5.5
  authorizes it (observed with security on), by the caller's roles as they are at that page:

  | The caller | Its page |
  |---|---|
  | holds `indices:data/read/scroll` by name on some index (`read`, `all`, the raw action), whatever index the scroll reads | the next page of its own scroll |
  | lost it since the scroll opened (a role removed or changed), or never had it (a raw `indices:data/read/search` opens a scroll) | 403 naming the scroll (`…, this action is granted by the index privileges [read,all]`). The scroll stays where it was, and its next page comes once a role grants the action again |
  | an API key | needs it in its own descriptors and in its owner's roles (`… is unauthorized for API key id […] of user […]`) |
  | holds cluster privileges alone | 403: no cluster privilege grants it |
  | sends an id that doesn't parse | the same 403, the parse error (`Cannot parse scroll id`) its `caused_by`, for anyone who signs in. The cluster's own user, which no role is asked about, gets the 400 |
  | somebody else (another user, another key of the same owner, the key's owner) | 404 `search_context_missing_exception`; 403 first for a caller without the action |

  The request's own 400s come first (no `scroll_id`, a keep-alive that isn't a time, an unknown
  body field); a keep-alive past `search.max_keep_alive` comes after the 403. The scroll's
  indices aren't asked about again: `read` on another index continues it, and it keeps the
  document and field level security it opened with, as Elasticsearch's context does. Clearing a
  scroll by id needs no privilege. `_all` (the path's, the body's, or among a list's ids) needs
  the cluster action `cluster:admin/indices/scroll/clear_all` (`manage`, `all`): 403 naming it
  otherwise. A scroll over linked clusters with a part on this cluster is authorized here the
  same way, and each remote authorizes its own part by the `remote_indices` privileges its call
  carries. An OpenSearch-flavor cluster's rule is the plugin's (the cluster permission, above).
  Differences left, each stricter than Elasticsearch:
  - Elasticsearch drops a scroll when somebody else who holds the scroll action sends its id
    (the opener's next page is then the 404), and frees a scroll for anyone who sends its id to
    `DELETE _search/scroll`. On roll a scroll is its opener's to continue and to clear, and
    nobody else's request changes it (their clear is the 404 with `num_freed: 0`).
  - `_all` with the cluster action clears every scroll of the cluster on Elasticsearch, and
    the caller's own on roll.
  - A point in time isn't bound to who opened it on Elasticsearch: anyone who may search its
    indices searches it, and anyone closes it (OpenSearch 3.9.0 the same). A user, an API
    key and roll's per-index route search one someone else opened, under their own role
    queries, field security and scope, on both dialects. Closing it stays its opener's
    (another's close is the 404, or on the OpenSearch dialect its `successful: true` with
    nothing closed). A browser key never searches a point in time (its policy refuses
    `pit`), nor does a key derived from one, and a linked cluster's request finds only what
    it opened. Its searches are authorized as there
    (`indices:data/read/search` on its indices, by the roles as they are then, so a role that
    lost the index gets 403, naming no index, and a raw search action is enough).

  A write an ingest pipeline moves (`_index`, `reroute`; the request's `pipeline` or the
  index's default one) is authorized where it lands as the item it is, as on Elasticsearch
  9.5.5 and OpenSearch 3.9: `indices:data/write/bulk[s]` there, and
  `indices:data/write/index:op_type/index` or `…/index:op_type/create` (a create asked for, or
  an automatic id's), and `indices:admin/auto_create` when nothing is there, before anything is
  created. That holds for the index API, `_bulk`, `_update_by_query` and `_reindex`, and a
  refused write is reported under the index it moved to (`_bulk`'s item `_index`, a by-query's
  `failures[].index`).

  | The caller's privileges on the destination | An index item moved there | A create moved there |
  |---|---|---|
  | `index`, `write`, `all` | written | written |
  | `create_doc` (roll's `append` and `otel` keys) | 403 naming `…/index:op_type/index` | written (409 when the id is there) |
  | a raw `indices:data/write/index` | 403 naming `indices:data/write/bulk[s]` | 403, the same |
  | none | 403 naming `indices:data/write/bulk[s]` | 403, the same |

  A difference that's stricter, and safe: Elasticsearch authorizes a moved write only where it
  lands, so a caller with nothing on the index it named writes through a pipeline that moves
  the document to one it may write; roll asks for the item at the index it named as well.

  The index, create, delete and update APIs each run as a one-item bulk request: after their
  own action on the index they need `indices:data/write/bulk` by name (a cluster permission on
  OpenSearch), so a raw `indices:data/write/delete` with `indices:data/write/bulk[s]` deletes
  nothing (403 naming the bulk), as on both.

  `slices=auto` on a delete or update by query or a reindex counts the shards of the indices
  the request reads, as its caller, before it searches them: `indices:admin/shards/search_shards`
  on one of them at least on Elasticsearch (`read`, `view_index_metadata`, `manage` and `all`
  hold it; a raw `indices:data/read/search` doesn't), else a plain 403 naming them all; on
  every one of them on OpenSearch (`indices_all` holds it there; the `read`, `write` and `crud`
  action groups don't). A number of slices asks for nothing. `read` reads `GET
  {index}/_search_shards` by the same action.

  A by-query's script runs for every document of a batch before any of the batch is written
  (the bulk request is built first, as on Elasticsearch), a reindex's too: a script that fails
  on one document leaves the batch's others as they were, and earlier batches stay written. A
  reindex's writes are authorized as one bulk request a batch, which on OpenSearch fails the
  index items beside a delete the caller may not make (3.9, observed).

  An update reads the whole document
  and writes it back, so where the caller's document or field level security restricts the
  index, `_update` (an upsert too) answers 400 `security_exception` "Can't execute an update
  request if field or document level security is enabled" and a bulk update item fails the
  same way ("… a bulk item request with update requests embedded …", the error repeated as
  `suppressed`, as Elasticsearch prints it), the request's other items unaffected. An update by
  query reads as the caller, as Elasticsearch's scroll does: only the documents it sees, their
  `_source` without the fields it can't see, and it writes them back so: those fields are
  dropped from the documents (a script reading one gets `null`). A
  stored result (async search, ES|QL, EQL, SQL, and SQL cursors) is its opener's (the API key, or
  the user and realm): anyone else gets 404 for it and its delete (a cursor: unknown),
  except that `cancel_task` may delete it. One stored before owners were recorded is the
  cluster's superuser's alone. Its owner gets, stops and deletes it whatever privileges they have,
  as on Elasticsearch. A difference that's stricter, and safe: Elasticsearch's `POST _sql/close`
  closes any cursor it's given (`succeeded: true`), roll only its opener's (`succeeded: false`
  for anyone else's).

  A SQL cursor's next page (`POST _sql` with `cursor`) is authorized as Elasticsearch 9.5.5
  authorizes it (observed with security on), by the caller's roles as they are at that page:

  | The caller | Its page |
  |---|---|
  | doesn't hold `indices:data/read/sql` by name on some index (`read`, `all`, the raw action) | 403 naming the SQL action, for anyone's cursor and for one that doesn't exist |
  | holds it and may no longer search an index the query read (`indices:data/read/search`: a role removed, or `read` on another index) | 403 naming the search and no index |
  | holds both, the SQL action on any index and the search on the query's | the next page |
  | its document or field level security on those indices isn't what it was when the cursor opened | 200 with no rows and no cursor: the cursor ends |

  A 403 leaves the cursor where it was. Closing one asks nothing, as on Elasticsearch. An
  async SQL result is its opener's whatever its roles, and its `cursor` is a cursor as any
  other. EQL and ES|QL have no cursor. Differences left, each stricter than Elasticsearch:
  - Elasticsearch runs each page as a new search under the caller's security of then, so a
    role query added since shows what it still lets through (no rows where it hides the
    rest), field security added since nulls the hidden columns, and a restriction lifted
    since shows more. roll keeps the rows it read at open, which can't be filtered again, so
    any change of the caller's document or field level security ends the cursor.
  - A cursor is its opener's on roll (400 `Unknown or expired cursor` for anyone else who
    holds the SQL action); on Elasticsearch anyone who holds both actions pages it.
  - Opening a SQL query is authorized as the ES|QL query it compiles to
    (`indices:data/read/esql` on its indices), not by `indices:data/read/sql` and the search:
    the same for `read` and `all`, different for a role of raw action names.

  Its status (`GET _async_search/status/{id}`, `_sql/async/status/{id}`,
  `_eql/search/status/{id}`; ES|QL has no status API, `_query/async/status/{id}` is 400 `no
  handler found`) follows Elasticsearch 9.5.5 as observed with security on:

  | The caller's roles | `_async_search/status` | `_sql/async/status`, `_eql/search/status` |
  |---|---|---|
  | cluster `monitor`, `manage` or `all` (no other built-in cluster privilege), or the superuser | anyone's: 200 | anyone's: 200 |
  | the API's own action and `cluster:monitor/async_search/status`, both by name (or by a prefix: below) | anyone's: 200 | anyone's: 200 |
  | the API's own action alone (`cluster:monitor/xpack/sql/async/status`, `cluster:monitor/eql/async/status`) | | its own: 200; anyone else's: 404 |
  | index `read` or `all` on any name, or `indices:data/read/async_search/submit` (or a prefix of it) there | its own: 200; anyone else's: 404 | 403 |
  | anything else (`cancel_task`, index `write`, `indices:data/read/search` alone, no role) | 403 | 403 |

  So an owner with only an index's `read` reads its async search's status and gets 403 for its
  SQL or EQL query's (which it still gets and deletes). The action that opens anyone's status
  is async search's, for the three of them. An id nothing is stored under answers a `monitor`
  user the 404 somebody else's result answers a caller without it (`resource_not_found_exception`,
  the id as its reason), and the 403 comes before either, so neither tells more than
  Elasticsearch does. The results themselves and their deletes stay the opener's: `monitor`
  gets 404 for `GET _async_search/{id}`, `_sql/async/{id}`, `_eql/search/{id}`,
  `_query/async/{id}` and for their deletes, as on Elasticsearch (`manage` deletes through its
  `cancel_task`).

  A raw action name in a role, or in an API key's role descriptors, is a prefix, as on
  Elasticsearch 9.5.5 (which resolves one to the pattern `<name>*`), for cluster and index
  actions alike: `cluster:monitor/async_search/stat` grants `…/status`, `cluster:monitor/heal`
  grants `_cluster/health` and not `_cluster/stats`, `indices:data/read/search` grants
  `indices:data/read/search/template` too, and `indices:data/read/ge` a get and not an `_mget`.
  A named privilege is its own patterns and no more. A cluster privilege's raw name is
  `cluster:…`, `indices:admin/template/…` or `indices:admin/index_template/…`, as on
  Elasticsearch: a template family's name without its slash (`indices:admin/template`,
  `indices:admin/template*`) is refused as an unknown privilege, and a role stored with one
  before that grants nothing by it. `_has_privileges` asked about a raw name
  answers the same way: the name stands for that prefix and is held when all of it is, so a
  holder of `…/async_search/stat` has `…/status` and `…/statusx` and not `…/sta`, `monitor`
  has `cluster:monitor/health` and not `indices:admin/template/get` (which it grants as that one
  action), and `manage`, which leaves out the security actions, has `cluster:monitor/` and
  `cluster:admin/xpack/securitx` and not `cluster:`, `cluster:a` or
  `cluster:admin/xpack/securit` (`manage_security` and `manage_connector` likewise around what
  they exclude). An OpenSearch-flavor role's action patterns match whole names, as OpenSearch
  Security's do.

  The prefix is a wildcard, as Elasticsearch reads it (`Automatons`): `*` is any run of
  characters, `?` any one, and `\` takes the next character as written. The `*` that makes
  the name a prefix is added to its text, so a name that ends in `\` escapes it and grants no
  action. As observed on 9.5.5:

  | The raw name | Grants |
  |---|---|
  | `cluster:monitor/healt?`, `…/heal??`, `…/he?lth` | `cluster:monitor/health` (and what follows it) |
  | `cluster:monitor/health?` | not `…/health`: one more character at least |
  | `cluster:monitor/?????` | every `cluster:monitor/` action of five characters or more (`…/stats`, `…/state`, `…/health`; not `…/main`) |
  | `cluster:monitor/heal\th`, `cluster:monitor/\health` | `cluster:monitor/health` |
  | `cluster:monitor/health\`, `…/\*`, `…/healt\?`, `…/heal\*`, `…/health\\` | nothing roll or Elasticsearch performs (a literal `*`, `?` or `\` no action name has) |
  | `indices:data/read/searc?` | a search and a search template, not a get |
  | `indices:data/read/???` | `…/get`, `…/mget`, `…/search`, `…/explain`; not `…/tv` |

  A raw cluster name still starts with `cluster:` (or a template family's name) as written:
  `cluster?monitor/health` and `cluster\:monitor/health` are unknown privileges.
  `_has_privileges` compares the two wildcards, as Elasticsearch compares the automata: a
  holder of `…/healt?` has `…/health`, `…/healt?`, `…/healt\?` and `…/healthy` and not
  `…/healt`, `…/heal??` or `…/heal*`; `monitor` has `cluster:monitor/?` and not
  `cluster:monito?`; `manage` has `cluster:admin/xpack/securitx` and not
  `cluster:admin/xpack/securit?`, which reaches the security actions it leaves out. A held `?`
  covers an asked `*` when what follows either way is covered: a holder of `cluster:monitor/?`
  has `cluster:monitor/*alth` and `cluster:monitor/a*` and not `cluster:monitor/*`. One
  request compares 16,777,216 pairs of pattern characters at most (ten thousand pairs of names
  as long as actions are, four of 2,000 characters), and answers 400
  `illegal_argument_exception` past that rather than answer from what it left out.
  Elasticsearch has no such number: it refuses a pattern whose automaton takes too long to
  build (500 `too_complex_to_determinize_exception`, at the role's put and in
  `_has_privileges`), which roll accepts. A difference left: a named privilege asked of a
  caller who holds its actions through several raw names (`delete` of a holder of raw
  `…/write/delete` and `…/write/bulk`) is held on Elasticsearch, which adds them up, and not
  held on roll.

  A privilege's name is lowercased before it's resolved, as on Elasticsearch, a named one's
  and a raw one's: `MONITOR` is `monitor`, `Read` is `read`, `CLUSTER:MONITOR/HEAL` the prefix
  `cluster:monitor/heal`. That holds for a role, an API key's descriptors and the names
  `_has_privileges` is asked about (answered under the name as asked). A role keeps its names
  as written (`GET _security/role`), `GET _security/user/_privileges` lists them lowercased,
  and a name nothing resolves is refused by the name it lowercases to (`unknown cluster
  privilege [bogus]`). Index names stay as written (`A1` isn't `a1`). An OpenSearch-flavor
  role's names are as written, as OpenSearch Security's are.

  A role's index names are Elasticsearch's patterns (`Automatons`, `StringMatcher`), for a
  role's and an API key's descriptors alike. The 198 patterns observed on 9.5.5, with the
  indices and aliases each reaches, are `tests/fixtures/security/name_patterns.json`:

  | The name | Reaches |
  |---|---|
  | `a?`, `a??` | `a` and one more character, or two (a character is a code point: `a?b` reaches `a😀b`) |
  | `a*1`, `a**`, `*` | `*` is any run of characters |
  | `a\1*`, `\a1*`, `a\1?` | `a1…`: in a name with `*` or `?`, `\` takes the next character as written (`a1\*` and `a\?` reach nothing an index can be called) |
  | `a\1`, `\a1` | nothing: a name with no `*` and no `?` is compared whole, its `\` a character |
  | `A1` | the alias written so; index names are lowercase, so it never reaches `a1` |
  | `<logs-{now/d}>`, `-a1`, `+a1`, `_all`, the empty name | nothing: a role's names aren't date math, exclusions or `_all`. A request's date math is resolved before it's authorized, so `logs-*` reaches `<logs-{now/d}>` |
  | `/a[0-9]/`, `/a1\|a2/`, `/a.*/` | a Lucene regular expression between the slashes, matched against the whole name |
  | `/~(a1)/`, `/a.*&.*1/`, `/a<1-20>/`, `/a@/`, `/"a.b"/` | Lucene's optional operators are all on: complement, intersection, a numeric interval, any string, a quoted string |
  | `/^a1$/`, `/(?i)a1/`, `/(?:a1)/`, `/[[:alpha:]]1/`, `/a[1&&[^2]]/` | not `a1`: `^`, `$` and `(?` are characters, and classes are Lucene's (`/a1$/` reaches an index called `a1$`) |

  A role is refused (400 `action_request_validation_exception`, one line a name, after its
  entry's unknown privileges) for a name that starts with `/` and isn't a regular expression
  (`invalid regular expression pattern [/a1]`: no closing slash, `/a(/`, `/a\x31/`,
  `/\p{L}1/`, `/a1\b/`), a list (`commas [,] are not allowed in the index name expression
  [a1,a2]`) or a selector (`selectors [::] are not allowed in the index name expression
  [a::failures]`), in `indices` and `remote_indices`, and in an API key's descriptors.
  `_has_privileges` asked about a name that is a pattern compares the two as automata, as
  Elasticsearch does: a holder of `a*` has `a?`, `a\?` and `/a[0-9]/`; a holder of `a?` has
  `/a1/` and not `a*`; a holder of `/a[0-9]/` has `/a\d/` and not `a?`; the names of one entry
  count together (`["a?", "a??"]` has `/a.{1,2}/`); the empty name is never held. There every
  name is the wildcard, as on Elasticsearch: a holder of `a\1` has `a1`, which it can't read.
  Differences left:
  - a pattern past roll's bounds reaches nothing (below);
  - a regular expression with `<name>` in it (`/(?P<n>a1)/`) is stored on both and reaches
    nothing on roll, where Elasticsearch then fails every request of the role's users (400 `The
    set of patterns […] is invalid`);
  - `_has_privileges` counts the names of one entry together and not those of several entries
    or roles (Elasticsearch unites the entries whose privileges cover the asked one): `false`
    where Elasticsearch may answer `true`;
  - an OpenSearch-flavor role's names are read as before (`*`, and a `/regex/` in Rust's
    syntax), where the plugin also reads `?` as one character.

  A field security's `grant` and `except` are the same patterns (`FieldPermissions`), every
  one the wildcard: `except: ["secret?"]`, `["/secret.*/"]` and `["s\1"]` hide what they
  name, `grant: ["a?"]` shows `a1` and `ab`, and `*` and `?` span dots (`o.?1` names `o.s1`).
  A pattern that can't be read refuses the role (400 `failed to parse indices privileges for
  role [r] - unable to compute field permissions`), and an exception stored before that check
  hides every field of its entry. A difference left: Elasticsearch also refuses an exception
  that isn't a subset of its grant (`Exceptions for field permissions must be a subset of the
  granted fields but b is not a subset of a*`), which roll stores (it hides what it names). An
  OpenSearch-flavor role's field patterns are `*` alone, as before.

  A pattern is a tenant's, and reading one is bounded. Elasticsearch 9.5.5 bounds little of
  it and falls over where it doesn't (observed with a 1 GiB heap): a role whose regular
  expression holds 10,000 alternatives, or 5,000 nested groups in a field pattern, ends the
  node with a `StackOverflowError`, and `_has_privileges` against `/.{100000}/` with an
  `OutOfMemoryError`. roll reads every pattern (a role's, an API key's descriptors', a linked
  cluster's access header's, the names `_has_privileges` asks about) under these, and a
  pattern past one **reaches nothing**:

  | Bound | | Whose number |
  |---|---|---|
  | length | 32,766 bytes a pattern | Elasticsearch's, for a role: a longer index name or field pattern is refused when the role is stored (the term limit of its document's keyword field). It has none for an API key's descriptors or a name asked about |
  | determinize work limit | 10,000 | Elasticsearch's (`…would require more than 10000 effort`): `/.*a.{10}/` is read, `/.*a.{15}/` and `*a` with twenty `?` aren't |
  | nesting | 250 levels: open groups, and the height of the parsed tree (`a????…` is as high as it is long) | roll's. Runs of `\|`, `&` and plain characters are lists and cost no nesting |
  | automaton | 100,000 NFA states, 400,000 transitions, a 1 MiB table, each checked while it is built | roll's: `/a{60000}/` and `/.{190000}/` reach nothing, where Elasticsearch reads `/a{1000000}/` in 11 s a request |
  | a wildcard against one name | 4,194,304 steps (a name as long as an index's needs under 100,000) | roll's |
  | `_has_privileges` | 10,000 index names times privileges a request; 2,000,000 steps to compare two patterns, out of 16,777,216 a request (shared with the action patterns' comparisons) | roll's: Elasticsearch took 97 s for 50,000 names |

  Where a pattern past a bound arrives:

  | | roll | Elasticsearch 9.5.5 |
  |---|---|---|
  | a role put with a name or field pattern over 32,766 bytes | 400 `document_parsing_exception` (`failed to parse field [indices.names] of type [keyword] in document with id 'role-r'…`, its cause the immense term in `indices.names`), with the first 120 characters of the value and no position | the same, with the whole value and its position |
  | an API key whose descriptors hold one | 400 `illegal_argument_exception`, roll's words | stored |
  | a role or a key put with a regular expression nested past 250 | 400 `invalid regular expression pattern […]`, as any that doesn't parse (a field pattern: `unable to compute field permissions`) | stored, or the node exits |
  | a role or a key put with a pattern whose automaton is past the work limit or roll's budget | stored, reaches nothing (a field pattern: 400 `unable to compute field permissions`) | stored; every request of its users is then 500 `The set of patterns […] is too complex to evaluate` |
  | a role stored before these bounds, or a linked cluster's access header, with a pattern past one | reaches nothing: its users' requests are 403 where nothing else grants them, and an exception that can't be read hides its entry's fields | |
  | `_has_privileges` asked about a name over 32,766 bytes, or a pattern whose automaton is past a bound | 400 `illegal_argument_exception` `the provided index pattern [/.*a.{17}/] is too complex to be evaluated` (the first 80 characters of a longer one), its cause a `too_complex_to_determinize_exception` | the same for a pattern past the work limit; it has no limit on length |
  | `_has_privileges` asked about more than 10,000 index names times privileges | 400 `the index privileges to check are too many: […]` | answers |
  | `_has_privileges` whose comparisons take more steps than a request has | 400 `the privileges to check are too many or too long…` | answers, or runs out of heap |

  A wildcard is matched against a name without an automaton, so `*a` with twenty `?` still
  reads the indices it names on roll, where every request of its role's users fails on
  Elasticsearch. A compiled regular expression is kept (1,024 of them, 16 MiB, the ones used
  longest ago dropped first) and compiled once however many requests ask for it at once; a
  name `_has_privileges` asks about is never kept. Comparing two patterns builds no product
  automaton: the answer is searched for and the search stops at the first name that tells
  them apart.

  A status holds Elasticsearch's fields and no more, since `monitor` reads anyone's: `id`,
  `is_running`, `is_partial`, the times, `completion_status` and, for an async search, `_shards`
  as its four counts (`total`, `successful`, `skipped`, `failed`). Never the search's `error` or
  its shards' `failures` (they quote the query, a script's source, index names and uuids), for
  the opener either: those are in the result, which is the opener's. An API key reads what its
  own descriptors and its owner's roles both allow (`monitor` on one side alone is 403), and a
  request run as another user (`es-security-runas-user`) what that user may. SQL's and EQL's
  status of a finished query has `id`, `is_running`, `is_partial`, `expiration_time_in_millis`
  and `completion_status` (no start time, which is a running query's). An async search's always
  has `_shards`. One that failed once its shards were known has the shards it had (`total`,
  `skipped`, every `failed` one counted, `successful` 0, as Elasticsearch keeps them) and
  `completion_time_in_millis`: all its shards failing, a failure with partial results not
  allowed, a failed reduce (`failed` 0). One that failed before that (a missing index: 404) has
  zeros and no completion time. The opener's `GET _async_search/{id}` of a failed search holds,
  beside `error`, the `response` Elasticsearch has by then (no hits, `_shards` with the grouped
  `failures`), and `completion_time_in_millis`, in the same cases. Differences left: a search
  whose body doesn't parse is Elasticsearch's plain 400 with nothing stored, and on roll a stored
  failure (an id, zeros in its status); a cross-cluster search that fails on a linked cluster
  reports zeros and no completion time (not checked against Elasticsearch).

  `keep_alive` on `GET _async_search/status/{id}` and `GET _async_search/{id}` moves the
  opener's result to end that long from now, sooner as well as later, as on Elasticsearch: any
  time over 0 ms (a second at least is the submit's rule; `0`, `-1` and a time under a
  millisecond leave it), 400 for one that doesn't parse, and the answer shows the new expiry. A
  result past its expiry is gone (404). A `keep_alive` past the clock's range (`106751991167d`)
  keeps the result until it's deleted, on a submit too (SQL's, EQL's and ES|QL's as well);
  Elasticsearch's sum wraps, so there the result is gone at once and a submit answers a negative
  expiry. A difference that's stricter, and safe: Elasticsearch
  applies it before it checks who asks, so there any caller let in (index `read` somewhere is
  enough, and `monitor`) moves the expiry of somebody else's async search, to a millisecond
  from now too, while a reader is answered 404. On roll nobody's `keep_alive` but the opener's
  changes anything: `monitor` reads the status it asked for with the expiry as it was.

  `keep_alive` on `GET _sql/async/{id}`, `GET _eql/search/{id}` and `GET _query/async/{id}`
  moves the opener's result the same way, as observed on Elasticsearch 9.5.5: a millisecond or
  more ends it that long from now, sooner as well as later (a minute at least is the submit's
  rule); `0`, `-1` and a time under a millisecond leave it; one that doesn't parse is 400. A
  result a millisecond from its end is gone: its get and its status answer 404. The answer
  shows no new expiry (SQL's and EQL's have none, and ES|QL's keeps the one the query was
  stored with, as Elasticsearch's does); `GET _sql/async/status/{id}` and `GET
  _eql/search/status/{id}` show it, and take no `keep_alive` of their own (400 `contains
  unrecognized parameter: [keep_alive]`). The same stricter rule holds: somebody else's
  `keep_alive` is answered 404 and moves nothing, where Elasticsearch moves the expiry first.

  A durable result a wake found no room for (roll's own state: it stays stored until its opener
  asks) answers its opener the breaker's 429 while there is still no room, and `monitor` for its
  status too; anyone who may not have it gets the 404 any other id answers, without it being
  read back or charged, and `cancel_task` deletes it as it is.
- Slow logs: `index.search.slowlog.threshold.{query,fetch}.*` and
  `index.indexing.slowlog.threshold.index.*` log a shard's query or fetch phase, or an index
  operation on the primary, that took longer than a threshold (`took > threshold`, the highest
  level passed), as Elasticsearch's JSON slow log lines; they are read through
  `GET /v1/search/clusters/{id}/slowlog` (the newest 500), not from a node's log files. Still
  different: a search's source is cut at 1,000 characters where Elasticsearch logs all of it
  (9.5.5 has no `index.search.slowlog.source` and refuses it as unknown, so roll doesn't add
  one), and is the request body as sent rather than Elasticsearch's re-serialized source (a
  search with no body logs no source); `index.indexing.slowlog.source: true` keeps at most
  1,000 characters too; indexing entries don't carry `X-Opaque-Id`;
  `index.search.slowlog.include.user`, `.level` and `index.indexing.slowlog.reformat` are
  accepted and have no effect; searches an API runs inside roll (by-query, terms enum, ES|QL's
  reads) aren't logged.
- A request waiting for its pool holds no node-wide running slot (`max_running`): the server
  queues it for the pool between the tenant's in-flight permit and the running slot. A pool
  slot is taken per request where Elasticsearch takes one per shard and phase.
- Snapshots being taken show as Elasticsearch's `SnapshotsInProgress` entries: `IN_PROGRESS`
  (no end time, the shards done so far successful, none failed) to `GET _snapshot`, `_current`
  and `_cat/snapshots`; `STARTED` to `_status` with each shard's stage (`INIT`, `STARTED`,
  `DONE`) and node, also without snapshot names (`_snapshot/_status`, `_snapshot/{repo}/_status`,
  which list only running snapshots and don't check the repository); `_cluster/stats` counts
  them and their shards. Their name is taken (400 `snapshot_name_already_in_use_exception`,
  `... is already in-progress`; an existing name is that exception too). `_status` and
  `index_details` report each shard's real files: its segments, live docs and commit point
  (an empty shard is one 227-byte commit point, as on Elasticsearch), with `incremental` the
  files no earlier snapshot of the shard in the repository references (0 for an unchanged
  index and for a clone), per-shard times and `max_segments_per_shard`. Snapshots recorded
  before round 6 report one 227-byte file per shard. Still different: a started shard reports
  no file counts until it is captured (Elasticsearch lists its files first, then `processed`
  grows), and deleting a running snapshot answers 404 where Elasticsearch aborts it.
- `s3` repositories take `chunk_size`, `buffer_size` and `max_multipart_parts` with
  Elasticsearch 9.5.5's bounds and messages (checked against it), and every blob store type
  validates `max_snapshot_bytes_per_sec` and `max_restore_bytes_per_sec` first, as it does. The
  throttles pace bucket traffic at no more than the set rate, restores also at
  `indices.recovery.max_bytes_per_sec` (measured on a release build of the throttling test, 6.3 MB
  against MinIO and an in-memory bucket: snapshots at 0.97-0.98 of a 2mb setting, restores at
  0.94 of 2mb and 0.89-0.90 of a 4mb recovery limit, the rest being reindexing; never faster),
  and `_nodes/stats/repositories` has Elasticsearch's
  fields (throttled read and write time, shard snapshots, uploaded blobs and bytes, upload and
  read time). Still different: roll's objects are its own (a segment's records, gzipped), so
  file counts, `uploaded_blobs` and sizes differ from Elasticsearch's for the same index, and
  dangling multipart uploads are also aborted by `_cleanup` (Elasticsearch aborts them only
  after snapshot deletions).
- `gcs` and `azure` repositories keep snapshots in a tenant's GCS bucket or Azure container,
  as `s3` ones do, with Elasticsearch 9.5.5's settings, defaults, messages and their order
  (checked against it): `gcs` checks `bucket` first (`Setting [bucket] is empty for
  repository`), then `compress`, the throttles and `chunk_size` (1b..5tb); `azure` checks
  `compress`, the throttles, `chunk_size` (1b..2684354550000b) and `location_mode` (`No enum
  constant ...LocationMode.<VALUE>`), defaults `container` to `elasticsearch-snapshots`, and
  `secondary_only` makes it read-only. `compress` and `readonly` are now validated for every
  blob store type, `compress` before the throttles and `readonly` after the type's settings, as
  Elasticsearch does. A client is made when the repository is first used, as Elasticsearch
  makes it, so `PUT` with `verify` and `_verify` answer its errors in its shape: an `azure`
  repository without an account `Unable to find client with name [default]`, a key and a SAS
  token together `Both a secret as well as a shared access token were set for account [...]`,
  an endpoint suffix with an endpoint, a secondary endpoint without a primary one, a secondary
  `location_mode` without a secondary endpoint (all `settings_exception`); a `gcs` client
  `cannot create blob store`. Analysis fails with `BlobStoreRepository`'s text on both (not
  S3's), and on `azure` the register checks need `location_mode: primary_only`, as
  Elasticsearch's do. Still different: a client's settings (`gcs`: `credentials_file`,
  `endpoint`, `token_uri`, `project_id`; `azure`: `account`, `key`, `sas_token`,
  `endpoint_suffix`, `endpoint`, `secondary_endpoint`) come with the repository's settings, as
  roll has no keystore or node settings a tenant writes, so `client` only names it; the
  secure ones are never shown, where Elasticsearch never had them in the repository. roll
  refuses a bucket or container name the store would refuse, and a `base_path` with empty,
  `.` or `..` segments, at `PUT` (Elasticsearch accepts them and fails on use). Without a
  service account a `gcs` repository is anonymous (Elasticsearch would use the node's
  application default credentials; roll never uses its own), as is an `azure` one with an
  account and neither key nor SAS token. Objects past 8 MiB go up as resumable uploads in
  8 MiB chunks or in 8 MiB staged blocks (Elasticsearch has no `buffer_size` for either), so an
  `azure` object holds at most 400,000 MiB whatever `chunk_size` says.
- Repository analysis (`_analyze`) on an `s3` repository writes, reads, overwrites, lists and
  deletes real blobs with Elasticsearch's blob sizes (`summary.write.total_size` matches it for
  the same parameters), register and overwrite-protection checks, and its failure chain
  (`repository_verification_exception`: the S3-compatible-storage text, then `failure processing
  [blob analysis [...]]`, then the node's finding, as Elasticsearch 9.5.5 answers on a bucket
  that drops writes); the request is validated in Elasticsearch's order (`blob_count` at most
  100,000, `early_read_node_count` may be 0). Still different: the order of blobs and which
  ones get the rare actions follow roll's generator, not Java's `Random`, so `details` differ
  for the same `seed`; there is one node, so each blob is read once; and roll runs at most 16
  blobs at once whatever `concurrency` asks.
- Circuit breakers: every request body is charged to `inflight_requests`
  (`network.breaker.inflight_requests.limit`, 100% of the heap, overhead 2) until it is
  answered, refused past the limit with Elasticsearch's 429 `circuit_breaking_exception`, text
  (with its documentation link), `bytes_wanted`, `bytes_limit` and `durability`, except on the
  APIs Elasticsearch 9.5.5 never refuses (`/`, health, node info/stats/usage/hot threads,
  cluster stats/state/settings, task listing and cancelling, index stats, health report,
  allocation explain, remote info, voting exclusions). Each charge is checked against `parent`
  (`indices.breaker.total.limit`, 95%) with Elasticsearch's message, which sums the children's
  usage where Elasticsearch measures the real heap (so a body-less request never trips it).
  `_nodes/stats` and `_cat/circuit_breaker` list `fielddata`, `request`, `inflight_requests`,
  `model_inference`, `eql_sequence` and `parent` in Elasticsearch's order with live numbers.
  The `request` breaker's messages carry the documentation link too. `fielddata` accounts
  nothing yet.
- ES|QL's memory (and SQL's, which runs on it) is charged to `request` as Elasticsearch charges
  its blocks: each page of rows while the commands work on it; `STATS` group tables and
  aggregate states as they grow; `SORT` buffers, keys and merge buffers; what `EVAL`, `DISSECT`,
  `GROK`, `MV_EXPAND`, `ENRICH` and `LOOKUP JOIN` build, row by row as it is built; lookup
  tables; `INLINE STATS`; `FORK` branches' and subqueries' results (once each); and the result,
  its JSON or text rendering until the response is built, and a result kept with
  `keep_on_completion` until it is deleted or expires. Aggregate states are bounded as
  Elasticsearch's are, with the same results: `VALUES` keeps each distinct value once, `TOP` the
  best `n`, `SAMPLE` a reservoir of `n`, `MEDIAN`, `PERCENTILE` and `MEDIAN_ABSOLUTE_DEVIATION`
  the t-digest `QuantileStates` builds (compression 1000, exact up to 20,000 values), `STD_DEV`
  and `VARIANCE` Welford's sums. Everything comes back when the query ends, however it ends
  (`_nodes/stats` shows `request` at 0 after a refusal). Past the limit, `_query` and
  `_query/async` answer Elasticsearch's 429 `circuit_breaking_exception` (checked against
  9.5.5). Sizes are what roll allocates, so a query crosses the limit at a different point than
  on Elasticsearch, and `data for [...]` names where roll's query was (`<reused_arrays>`, `load
  blocks`; Elasticsearch's varies too: `ords`, `<reused_arrays>`, `load blocks`). The internal
  `_search` reads keep their own accounting.
- ES|QL's functions build strings and multi-values through one bounded builder that counts
  each append before making it, so none allocates past its limit. Elasticsearch 9.5.5's own
  limits apply exactly: `CONCAT` past 1 MiB fails the query (400 `esql_client_exception`,
  `concatenating more than [1048576] bytes is not supported`), `REPLACE` past 1 MiB is null with
  Elasticsearch's two warnings (it stops as it builds: an empty pattern with a large replacement
  never gets far), `REPEAT` and `SPACE` as before. Elasticsearch charges what its other
  functions build to the breaker as it builds it (a 1 MB delimiter between 100,000 values gets
  its 429); roll holds them to 1 MiB or their largest input, whichever is larger, null with a
  warning (`Creating strings with more than [1048576] bytes is not supported`, or
  `multi-values` for a list): `MV_CONCAT` and `MV_ZIP` (refused before building when the
  delimiter between each pair already passes), `MV_APPEND`, `MV_UNION`, `SPLIT` (each part
  counts its value's slot, so at most about 32,000 one-byte parts per MiB), `URL_ENCODE`,
  `URL_ENCODE_COMPONENT` and `TO_BASE64`; `TO_UPPER`, `TO_LOWER` and `TO_STRING` of a multi-value
  convert each value within their input's size plus 1 MiB (a number's text adds its digits to
  its slot, so a multi-value of more than about 55,000 longs of 19 digits is null with the
  warning).
  The others build no more than one of their inputs (`MV_SLICE`, `MV_SORT`, `MV_DEDUPE`,
  `MV_INTERSECTION`, `MV_DIFFERENCE`, `LEFT`, `RIGHT`, `SUBSTRING`, the trims, `REVERSE`,
  `FROM_BASE64`, `URL_DECODE`, `TOP_SNIPPETS`) or a fixed size (hashes, dates, numbers).
  `MV_DEDUPE`, `MV_CONTAINS` and the set functions use a hash index, not a scan per value.
- Kept async results (async search, ES|QL, SQL, EQL, SQL cursors) are charged to `request` at
  what they hold in memory until they are deleted, expire or are pushed out, so a client that
  keeps results can't hold memory the breakers don't see; expired ones are swept even on a
  cluster nobody calls. One the breaker refuses is not kept and the request fails with its 429.
  A durable cluster's results read back on a wake that finds no room stay stored (never deleted
  for memory) and are read and charged on their first get (the breaker's 429 while there is
  still no room). One larger than the store (256 MiB) fails with
  `illegal_argument_exception` (`Can't store an async search response larger than [268435456]
  bytes.`). Async search also enforces `search.max_async_search_response_size` (10mb) on a kept
  response, with Elasticsearch's error. Elasticsearch 9.5.5 applies no such limit to ES|QL.
- Cross-cluster scroll and point-in-time contexts hold their parts' buffered hits on `request`,
  at what they hold in memory, for as long as they live (`keep_alive`); local contexts hold
  shard searchers, charged 64 KiB per shard they hold. Their number is bounded by
  `search.max_open_scroll_context` (500) and their memory by the cluster's share of the node's
  budget (below). A tenant's `search.max_keep_alive`, `search.max_open_scroll_context` (and
  OpenSearch's `point_in_time.max_keep_alive`, `search.max_open_pit_context`) read as written but
  can't raise the limits past their defaults (24h, 500 scrolls, 300 points in time). Contexts
  keep a cluster loaded until the last expires, but at most 10 minutes past its last request:
  then an idle cluster unloads and drops them, and a later page answers
  `search_context_missing_exception`, as after an Elasticsearch node restart. Expired contexts
  are dropped on every round of the node's reaper, busy cluster or not.
- A point in time keeps only its alias filters: each search on it applies its reader's document
  and field level security as the roles are then, as Elasticsearch does (a scroll keeps its
  opener's, as Elasticsearch's scroll context does).
- A filtered alias bounds a reader that reaches its index only through filtered aliases (roll's
  per-index routes on an alias, a role or API key naming only the alias), where Elasticsearch
  applies the filter to searches alone. The bound is asked per action, as document level security
  is: a grant of gets alone on the alias is bounded, and a get of the index by a grant on its
  name isn't. A reader of the index by name, or through an alias without a filter, gets
  Elasticsearch's behaviour. For a bounded reader:
  - gets, `_mget`, `_explain`, term vectors and queries' lookups don't read a document outside
    the filters (not found);
  - `suggest`, `profile` and `_validate` with `explain` or `rewrite` are refused (400), and
    `_terms_enum` answers no terms;
  - a change to the index's mapping or settings through the alias is refused (403).
- Document level security, a role's query or an alias bound alike, differs from Elasticsearch
  9.5.5 in eleven places, each checked against it:
  - **Runtime fields in a restriction.** A role query, or the filter of an alias that bounds
    the reader, runs the script of a runtime field of the mapping, as Elasticsearch's role
    queries do (`dls_runtime_fields.json`): a term-level or `match` query on its name, a
    composite's sub-field (`comp.flag`), a `fields` pattern or free text over the default
    fields (`query_string`, `multi_match`, `simple_query_string`), and `doc['f']` in a `script`
    query. A request's `runtime_mappings` never reach it, as on Elasticsearch. These
    differ, each on the closed side:
    - **A runtime field mapped over an indexed field never stands in for it.** The restriction
      reads the indexed field, by its name and in a script or another runtime field's script
      it runs. On Elasticsearch the runtime field decides what the reader sees: a role that
      holds `manage` beside its query maps one over the field the query reads and reads every
      document (checked on 9.5.5).
    - **What roll doesn't evaluate doesn't build.** `exists` on an object path or a pattern
      that reaches a runtime field (`obj`, `obj.fl*`; roll's `exists` expands over indexed
      fields, Elasticsearch's over runtime fields too), a composite's own name (no field on
      Elasticsearch, where a negated clause on it shows every document), a `lookup` field
      (Elasticsearch refuses a query on one too, 400, and takes its `exists` for nothing),
      and a query with no runtime form (`span_term`, `more_like_this`). The reader's
      searches on the index fail (400), its reads by id answer not found for every id, and
      it reads nothing there, whatever the clause (a negated clause on a field taken for
      unmapped would show every document). A field no mapping has is unmapped, as on
      Elasticsearch.
    - **A restricted reader decides no runtime field.** A restriction reads runtime fields, so
      whoever defines one, or puts an indexed field under one's name, decides what a
      restriction on it matches. A caller whose own reads of an index are under a document
      restriction changes no mapping at all (the invariant below). On Elasticsearch a role
      that holds `manage`, `create_index` or `manage_index_templates` beside a role query
      redefines the field, or makes the index or the template with it, and reads every
      document (checked on 9.5.5).
    - **An operator's own switch.** Mapping an indexed field under a runtime field a
      restriction names, by a caller that reads every document, switches the restriction to
      the indexed field at once; documents indexed before hold no value for it, so a
      negated clause shows them all (Elasticsearch keeps reading the runtime field).
      Reindex first, or change the role.
  - **What a restriction can read is changed only by a caller that reads every document of
    the index** ([dls-invariant.md](dls-invariant.md)). Elasticsearch has no such rule: a
    role that holds `manage`, or only `index`, beside its query changes what the query reads
    and reads every document (checked on 9.5.5: a runtime field over the query's field, a
    field over a pass-through leaf's name by a mapping update or by a write, a search
    analyzer, `ignore_above`, `index.query.default_field`, analysis on a closed index, a
    default pipeline, a data stream's own mappings, a template). On roll a caller whose own
    reads of an index are under a document restriction is refused (403) whatever it holds:
    - **a mapping change**, by the mapping API or a data stream's own mappings, of any kind;
      and by **a write**, anything but new fields. A document may add fields where the
      mapping is dynamic, as on Elasticsearch (its shared-index pattern with
      `set_security_user` has readers' first documents map the index). It changes no field
      that is mapped (a `constant_keyword` takes no value from it) and no field a name reads:
      a document whose leaf under a pass-through object of a higher priority would take a
      bare name is refused and maps nothing, by an index or create request, a bulk item, an
      update, an upsert, an update by query, a reindex into the index or a pipeline's
      result. **A field that a restriction reaching the index names is not among them**: a
      document that would map one (the field, a runtime field of a `dynamic: runtime`
      mapping, a leaf under an object the restriction names, a pass-through leaf whose bare
      name it names) is refused, for the writer's own restriction or another reader's (a
      role's, an API key's, an alias's filter). The first value of a field picks its type,
      and on Elasticsearch a restricted writer picks `text` for the field of a `range`, a
      `long` for the field of a `must_not exists` on an index that ignores malformed values,
      or a runtime `keyword`, and its readers read what the restriction hides (checked on
      9.5.5). A restriction whose fields can't be listed (`query_string`, `kql`,
      `multi_match`, a script, a join, a template with a section) names every field: under
      it a restricted writer's document maps none. One field such a document does map: a
      name restrictions use only as a string of a `term` or `terms` (the shared-index
      pattern's stamped field), which gets the mapping the index's own dynamic rules give
      that string, `text` with a `keyword` sub-field by default, as on Elasticsearch,
      whatever the document's own value is; not when the restriction names a sub-field
      (`owner.keyword`), and not for a root field on an index with a pass-through object,
      where the document is refused. An API key's descriptors count on an index only where
      the key reads it (a live key whose owner's roles read the index). **Every other field
      a restricted writer's document maps is on record with the index, and a restriction
      that names one later** (a role made after, an alias added after) **reads nothing of
      the index until a caller under no restriction puts that field's mapping**; on
      Elasticsearch it reads the field as the writer typed it (checked on 9.5.5: a
      `range level lte "5"` role made after reads 10 and 40 on the writer's `text`). A
      restriction that runs a script (a `script` query, a scripted runtime field) reads
      nothing of an index with any such field on record, until each is stated: a script
      names no field to ask about. A caller under no restriction maps every field as
      before, a write-only one too;
    - **a setting a query or a document's indexing reads**: every index setting but the
      operational ones (replicas, allocation, refresh, translog, merge, blocks, slow logs),
      so `index.query.*`, `index.analysis.*`, `index.mapping.*`, the pipelines, the mode and
      sort, the lifecycle policy, and any setting added later;
    - **an index made another way than its templates make it**: a create, a rollover, a
      clone, `_create_from` or a restore with mappings, such settings or aliases of its own.
      With nothing of its own (or only shards and replicas) the caller creates and rolls
      over as before;
    - **an alias** (Elasticsearch refuses an alias request by a user under document level
      security too), **a template** of any of the three kinds, **an ingest pipeline**, **a
      stored script**, **a synonym set**, **a query ruleset** and **a cluster setting**:
      these are every index's at once, so they are refused for a caller with a role query on
      any index. A job such a caller owns (a watch, a transform, an ILM policy's steps) is
      refused the same changes when it runs.

    The same rule refuses, for such a caller: an index's delete, and a data stream's, unless
    the templates alone make it again as it was (the next index under the name is mapped by
    its first documents); a rollover (its own request, a `lazy` one, or its lifecycle
    policy's) of an index that has anything beyond its templates, a field put by hand or
    mapped by a document, since the next index wouldn't have it, and a rollover to a name
    the templates make another way than the index it takes over from; a lifecycle policy
    (ILM or ISM), a move of the step an index is at (`_ilm/move`, `_ilm/retry`, ISM's
    `change_policy`) and a data stream's lifecycle; any other x-pack record a query or a
    pipeline reads (an enrich policy and its execution, a trained model or its alias, an
    inference endpoint); and a rollover with a body by a caller that reaches the index
    only through a filtered alias.

    It is one check, where the cluster state is committed, on what the change left, so it
    doesn't depend on the route a change came by. Whoever reads every document of the index
    does all of this as before, a writer among them: one that reads every document still
    moves a pass-through name with a write, as on Elasticsearch, and a role's query that
    must not move names the leaf by its full path.
  - **A restriction on a field it can't read as written matches nothing.** On Elasticsearch
    a restriction is a query like any other, so a negated clause on a field an index doesn't
    map matches every document, and a numeric range on a string field compares strings. On
    roll a role's query (or the filter of an alias that bounds the reader) matches nothing,
    whatever clause the field is under, when it names a field the index doesn't map (a
    name, or a pattern that reaches no field; a metadata field by its exact name, a runtime
    field, and for `exists` an object with a mapped leaf are mapped; an object's path in
    any other query, an object with no leaf, and a `nested` or `parent_id` query that
    forgives a missing path with `ignore_unmapped` are not), or when a `range` has a number
    or date math for a bound and the field is a string type. And its `exists` also finds a
    document whose value the mapping dropped (`_ignored`: malformed, longer than
    `ignore_above`, and under an object's path a leaf past the field limit). So a role with
    `must_not` on an optional field, granted on a pattern of indices, **reads nothing of
    the indices that don't map the field**, where on Elasticsearch it reads all of them:
    map the field there (an empty `keyword` is enough). The reason is the first document:
    a document can keep a field from being mapped at all (a field limit that ignores what
    is past it), and an operator's own first document picks a type
    ([dls-invariant.md](dls-invariant.md); each shape reads the hidden document on
    Elasticsearch 9.5.5).
  - **A rollover keeps its alias's filter and routing.** Elasticsearch's rollover adds the
    alias to the new index with neither, and drops them from the old one too (checked on
    9.5.5: after `POST /al-view/_rollover` both indices show `al-view` with no filter). On
    roll a filtered alias bounds a reader that reaches the index only through it, so the
    alias moves with its filter and routing: what such a reader sees of the indices written
    after a rollover is what it saw before.
  - **A key an API key makes.** Elasticsearch refuses an API key that creates an API key
    unless the new key's descriptors grant nothing (400, "creating derived api keys requires
    an explicit role descriptor that is empty"). roll makes it (chat's budgets count a key's
    key as its person's), limited as its maker is: by its owner's roles, by its own
    descriptors, and by what limited every key in the line that made it (their descriptors
    with their role queries, a derived key's filter). So a key held to a role query makes no
    key that reads past it, and a key with `read` makes none that writes. It lives no longer
    than they do: once a key in that line is invalidated, expired or deleted, it answers 401
    ("can no longer act", naming the maker) and its stored jobs fail. Its person lists and
    invalidates it with `owner=true`, as their own key. **A maker's expiry ends its keys
    too**, so a key that makes keys for others to hold (one a chat application hands each
    session, a browser key with its derived keys) wants no expiry of its own, or one past
    theirs: when it expires, every key it made answers 401, and so does every key derived
    from a browser key it made.
  - **`now` in a role's query.** Elasticsearch refuses it (400, "could not read the current
    timestamp"). roll accepts it and reads the clock at each request, for searches and
    gets alike: `range publish_at lte now` shows a document from the moment it is due.
  - **Role entries on one index, split across privileges.** Each action is restricted by the
    role entries that grant it. A `write`, `index`, `delete`, `manage` or `monitor` entry with
    no query beside a `read` entry with one leaves reads under the query: searches, counts,
    gets and a by-query's scan (a delete by query then deletes the documents the caller's
    searches read). Field level security splits the same way. Elasticsearch first merges the
    entries of a user's roles that name the same set of indices into one, privileges and
    queries alike, and an entry without a query (or without `field_security`) lifts the
    restriction for every action. So there such a role reads every document and field of the
    index, and two entries with different queries read both queries' documents whatever each
    grants (checked on 9.5.5, 19 shapes). roll reads the same or less in every one of them:
    the same where the entries both grant the read (a union, and an entry without a query
    lifts it, which is what Elasticsearch documents for several roles), where one entry holds
    both privileges, and where the entries name the index differently (a pattern and a name),
    which Elasticsearch keeps apart too. A role that relied on a write entry to lift its read
    entry's query reads less on roll: give the read entry no query, or add `read` to the
    other.
  - **Term vectors' statistics.** Under a role query both dialects answer
    `term_statistics`, `field_statistics` (on by default) and `filter` as 9.5.5 and OpenSearch
    3.9.0 do: the shard's numbers, which count the documents hidden from the reader too (so
    they say how many hold a term the caller types). They stay refused (400) for a reader a
    rule of roll's own hides documents from (an alias's filter that bounds it; a browser key
    and a derived key never reach term vectors at all), where `field_statistics` is off by
    default. A vector with no positions,
    offsets or payloads to print has no `tokens`.
  - **`_validate` with `explain`.** It prints the reader's query without its restriction, as
    Elasticsearch does; `rewrite` is refused, with Elasticsearch's message.
  - **Refusals' shape.** `suggest` and `profile` answer Elasticsearch's 400
    `security_exception` (roll answered a validation exception before).
  - **`suggest_field` in the URL.** `_search` takes `suggest_field` with `suggest_text` (else
    `q`), `suggest_mode` and `suggest_size`: one term suggestion named after the field, in
    place of the body's suggesters, refused under a role query like any suggester. As on
    9.5.5, leaving `suggest_mode` out is its 500 (`null_pointer_exception`), and the others
    without `suggest_field` are a 400 naming them. A term suggester on a field no mapping has
    fails the shard (`no mapping found for field`; it answered no entries), on the OpenSearch
    dialect too, as 3.9.0 does. The OpenSearch dialect ignores the URL parameters, as before.
  - **What field level security hides, by every road** (review 6 of #2796). A `flattened`
    field's key is hidden by an exception on it, by name or by pattern (`flat.k`,
    `flat.*`), for queries and aggregations; an exception on the root hides its keys too,
    where 9.5.5 still finds `flat.k`. The root holds every key's values, so a reader one key
    is hidden from doesn't read the root either: with `except: ["flat.secret"]` (or any rule
    that could name a key there, `*secret*` included) `flat` is unmapped to queries and
    aggregations, and mapped with no value to a script, a sort, a collapse
    and a suggester, while `flat.open` is still read by its own path. roll read the root, as
    9.5.5 does (its field security goes by the index's field names, and `flat.secret` isn't
    one): a term suggester listed the hidden values, `doc['flat']` answered them and a `term`
    query on `flat` confirmed a guess. The OpenSearch dialect's `flat_object` the same, for
    an `fls` exclusion and for a mask of a key (`masked_fields: ["flat.secret"]`, `flat.s*`). An alias of a hidden field is hidden with it whatever
    its own name: `_terms_enum` lists no term through it, field caps doesn't list it,
    ES|QL, SQL and EQL answer `Unknown column`, and a get's or `_mget`'s `stored_fields`
    answer nothing through it (they answered the hidden field's stored value under the
    alias's name, on both dialects). An `index_filter` (field caps,
    `_terms_enum`, a point in time) on a hidden field answers the same wherever the field's
    values end, as 9.5.5 answers it: a range on a hidden date matches no index, and any other
    query on a hidden field (a range on a number, a term, `exists`) every index. A sort on a
    hidden field sorts every document as missing, a `collapse` on one makes one group of no
    value, and a term, phrase or completion suggester on one has no options (each was a 400).
    To a script a hidden field is mapped and no document
    has a value of it, as on 9.5.5: `doc['hidden'].size()` is 0, `doc.containsKey` is true,
    `.value` is Elasticsearch's 400, and a mapped runtime field whose script reads one has
    no value while the rest of the request answers (roll answered every such read with a
    400, wildcard reads of the index included). An alias of a hidden field is the same to
    a script, whatever the alias's own name, and an aggregation's script reads as a
    search's does. The OpenSearch dialect reads a hidden field the same way, as OpenSearch
    3.9.0 does (`size()` 0, `containsKey` true, `.value` its script error; a field under an
    excluded object too). A masked string field's `doc[...]` is its hash there, as on
    OpenSearch; a field that field security hides and a mask also names stays hidden.
  - **A rule is asked of the field's own path.** An exception, an exclusion or a mask on
    `meta._secret` (a field whose name starts with an underscore, under an object) hides or
    masks `meta._secret`, on both dialects. roll took such a name for an internal sub-field
    of `meta` and judged it by `meta`, so the rule changed `_source` and nothing else:
    aggregations, queries, scripts, sorts, doc values, highlights, suggesters and term
    vectors read the field in clear. Only a leaf field's real internal sub-fields
    (`title._index_prefix`, `title._index_phrase`, a `search_as_you_type`'s `._2gram`) go
    with their field, decided from the field's own record. A multi-field named that way
    (`title._raw`) is now reached by patterns (`fields: ["title.*"]`, a highlight on `*`)
    like any other.
  - **A bounding alias and field level security.** A restriction is built on the index's
    fields, never on the ones the reader's field level security leaves it, as Elasticsearch
    builds a role query. That holds for the filter of an alias that bounds the reader too: a
    role naming only the alias, whose `field_security` hides the field the alias's filter
    reads, still reads only what the alias shows. On Elasticsearch the alias's filter sees the
    field as unmapped there, and a negated one shows every document.
  What matches it, and was wrong before: a `passthrough` object's leaf whose bare name is a
  runtime field's (`attrs.hidden` beside a runtime `hidden`) is mapped by a write or a mapping
  update, and searched by its full path, while the bare name stays the runtime field's for
  every reader of it (queries, aggregations, `fields`, field caps, ES|QL, SQL and a role's
  query), whichever was mapped first (`passthrough_runtime_name.json`; roll left the leaf
  unmapped on a write, and read the leaf by the bare name otherwise). So a restriction on the
  runtime field reads the runtime field before and after such a write, and an operator who
  maps a runtime field over a leaf's bare name switches a restriction on that name to the
  runtime field, as on Elasticsearch. A write maps nothing at a path that already names a
  field (`DocumentParser.getLeafMapper`): a runtime field's own path, and a pass-through
  leaf's bare name (a root `hidden` beside `attrs.hidden`; roll mapped it, and the name then
  read the new field). A role's query on a field the same role's
  `field_security` hides restricts searches as it does gets (searches took the field for
  unmapped, so a negated clause showed every document); a `terms` or `multi_terms` aggregation with
  `min_doc_count: 0` lists only the terms of documents the reader sees; `has_child`,
  `has_parent`, their inner hits and the `children` and `parent` aggregations don't reach a
  hidden parent or child; a role granting gets alone restricts gets by its query and fields; and
  a role's query or field security granted on a data stream alias applies to the data stream's
  backing indices. On the Elasticsearch dialect an `index_filter` (field caps, `_terms_enum`,
  a point in time) leaves a shard out as 9.5.5's can-match does, for every reader: a `range`
  on a date field is decided on the smallest and largest value the shard holds, a query on a
  field no mapping has matches nothing, and `bool`, `constant_score` and `boosting` follow
  their clauses; a numeric range past the field's values, a term or a prefix no document holds
  and `dis_max` leave nothing out (roll's own rewrite did, and a point in time counted
  matching documents). Under a role query the shard's dates decide all the same, the hidden
  documents' too, as on 9.5.5, and nothing else of the shard does; `_terms_enum` reads no
  shard there and counts none in `_shards`. Its wildcards (`_all` and `*` too) are narrowed
  to the indices the reader may read, as a search's are and as on 9.5.5: a reader of one
  index of three enumerates that one, a reader of none gets no terms over 0 shards, and a
  name it may not read refuses the request wherever it stands (roll refused every wildcard
  that reached an index the reader couldn't read; `security_terms_enum_wildcards.json`).
  A reader a rule of roll's own hides documents from
  (an alias's filter that bounds it, a browser key or a derived key under a role query) never
  has an index left out of field caps or `_terms_enum`, and its point in time counts over
  what it sees; so does the OpenSearch dialect for every reader documents are hidden from.
  `_cat/count` counts as a search, so an alias's filter and document level security apply to it
  (it summed the shards' documents before), and it counts a query as Elasticsearch's does: `q`
  with `df`, `analyzer`, `analyze_wildcard`, `lenient` and `default_operator`, or a body's
  `query` (the `source` parameter isn't read). An alias request from a user under document or
  field level security answers Elasticsearch's 400 (it was a 403). `significant_terms`' background stays inside an
  alias's filter and the reader's restriction. Scores and `explain` use the shard's statistics,
  as on Elasticsearch.
- A segment's caches of filters (the filter cache, as Lucene's `LRUQueryCache`, and the bit
  sets of filters that joins, function scores and zero-count buckets ask for) are shared by
  every reader of the index, a reader's document restriction being a filter like any other.
  Each entry holds the whole identity of its filter (its type, field numbers and bytes) and a
  hit compares all of it, as Lucene's cache asks the query's `equals`: two filters under one
  64-bit hash never answer for each other, the second is evaluated. (The filter cache compared
  two fixed 64-bit hashes before; the second, foldhash at a public seed, is no obstacle to
  someone choosing both filters.)
- The `include` and `exclude` patterns of a search's aggregations are compiled once for all its
  shards and together take the size and the work one pattern may: past those the shards fail
  with `too_complex_to_determinize_exception`. A pattern longer than that many states is refused
  with it as it's read. What they take is charged to the `request` breaker before it's built, and
  until the search is answered. A shard without room for them fails, and the next one tries again
  with the work that is left.
- The shard request cache charges each entry what it holds (its aggregations and key) until it
  goes, and the cluster's entries together hold at most `indices.requests.cache.size` (1% of the
  node's budget), the least recently used going first. Searches on a point in time don't use
  it. Compiled scripts hold at most 32 MiB per cluster. Both are caches, charged to no breaker
  (as in Elasticsearch) but to the node's cache budget, which every cluster's caches share: 2%
  of the node's budget (`cache_memory`), taken out of its budget for requests, so caches never
  crowd out requests and requests, residents and caches together stay within the node's
  memory. An entry that doesn't fit is answered uncached. Node stats show the request cache's
  limit (`indices.request_cache.limit_size_in_bytes`: the cluster's cap within the node's cache
  budget). Stored `_tasks` results hold at most 64 MiB per cluster on `request` and the node's
  budget (a by-query result keeps its first 100 `failures`, with `failures_truncated` counting
  the rest).
- What a search's `terms` queries hold beyond their request (a looked-up document and its values,
  a bitmap's numbers, a `flattened` field's key before each value) is charged to `request` until
  the search is answered.
- What matching a wildcard, a regular expression, a fuzzy word or a term in any case takes is
  charged to `request` before it's built and until the search is answered, in a query, a
  suggester and ES|QL's `LIKE` and `RLIKE`. A regular expression in a query takes at most the
  work a search's `include` and `exclude` patterns may, and so do the patterns of an ES|QL query
  together. A heavier one is refused with `too_complex_to_determinize_exception` (ES|QL: `Pattern
  was too complex to determinize`), also where Elasticsearch would answer it: an `RLIKE` that
  looks for some 500 quite different names anywhere in a value, for example. A stored
  `percolator` query with a pattern too large to build matches nothing.
- roll's differences in the `request` breaker, because one node serves many clusters:
  - everything charged to it (aggregations, ES|QL, kept results and contexts, buffered
    `_msearch` responses, snapshot transfers) is also charged to the node's budget, which only
    the operator sets: `--search-memory-mb`, shared with what the loaded clusters hold resident
    (else half of the host's memory, or of its cgroup's `memory.max` when lower). The node divides what residents leave fairly: a cluster
    holding more than its share (that room over the clusters holding request memory, at least
    two) may grow only while an eighth of it stays free, so one busy tenant never takes the last
    of it from the others. A refusal is Elasticsearch's `[parent]` breaker
    (`circuit_breaking_exception`, 429, counted in `parent.tripped`), told in the cluster's own
    numbers only: `bytes_wanted` is what it would hold, `bytes_limit` its own effective `request`
    limit (never the node's free memory or how many tenants share it), `real usage` what it
    held, and `usages` lists `request` only;
  - its effective limit is `indices.breaker.request.limit` held to an operator maximum
    (`--search-request-memory-max`, node setting `roll.breaker.request.max_limit`: a byte size,
    or a percentage of the node's budget, `25%` by default; `-1` for none). The setting still
    reads and writes as on Elasticsearch (`-1` included); `_nodes/stats` and
    `_cat/circuit_breaker` show the effective limit, and refusals carry it as `bytes_limit`.
- An answer's hits (inner hits too), `_mget`'s documents and rendered aggregations are charged to
  `request` a MiB at a time while they're built and until they're written: an answer under a MiB
  never asks for any. So are a shard's aggregation results of a MiB or more, before they're built
  and until they're reduced, and the empty buckets a histogram's reduce fills in.
- A text an aggregation prints with every bucket (its `format`, a `range` or `filters` bucket's
  key, `other_bucket_key`, `separator`, a `composite` source's name) has at most 4,096
  characters, else a 400 `illegal_argument_exception`; Elasticsearch has no limit.

## OpenTelemetry (`_otlp`, and OTLP over gRPC, an extension)

`POST /_otlp/v1/logs`, `/_otlp/v1/traces` and `/_otlp/v1/metrics` take OTLP/HTTP as Elastic's
managed OTLP endpoint does (the documents and where roll differs: [guides/logs.md](guides/logs.md);
the design: [logs-end-to-end.md](logs-end-to-end.md)). Metrics are written as Elasticsearch
9.5.5's own `/_otlp/v1/metrics` writes them, checked against a capture from it.

**OTLP over gRPC is roll's own surface.** Elasticsearch 9.5.5's `_otlp` is HTTP only (Elastic's
managed endpoint takes gRPC, so its clients' configuration carries over); roll serves
`opentelemetry.proto.collector.logs.v1.LogsService/Export`,
`…trace.v1.TraceService/Export` and `…metrics.v1.MetricsService/Export` on the REST port over
HTTP/2, in the clear with prior knowledge or over TLS with the `h2` ALPN, on both flavors as
the HTTP intake is. A call is the OTLP/HTTP request by another transport: the same
keys (an `otel` key writes and never reads), limits, documents and `partial_success`, with
the HTTP status as a gRPC one (401 `UNAUTHENTICATED`, 403 `PERMISSION_DENIED`, 400
`INVALID_ARGUMENT`, 413 `RESOURCE_EXHAUSTED`, 429 `RESOURCE_EXHAUSTED` with `RetryInfo`, 503
`UNAVAILABLE`) and Elasticsearch's error reason as `grpc-message`. Not served: gRPC on roll
cloud's `<cluster>.search.<domain>` hostnames (the edge is HTTP/1.1), the REST API over HTTP/2
(a client that offers both `http/1.1` and `h2` gets HTTP/1.1, as before), server reflection,
the health service and `grpc-web`.

## Inference (`_inference`)

The inference API of Elasticsearch 9.5.5's inference plugin (`crates/search-es/src/xpack/inference`):
`PUT/GET/DELETE _inference[/{task_type}]/{id}`, `PUT …/_update`, `POST _inference[/{task_type}]/{id}`
to run one, `POST …/_stream` (completion and the unified `chat_completion`), `GET _inference/_services[/{task_type}]`,
the region policy (`_inference/_region_policy`) and the `inference` section of `_xpack/usage`.

A `semantic_text` field that names no `inference_id` defaults to Elasticsearch's ELSER
(`.elser-2-elasticsearch`), which needs ML nodes roll doesn't run. On a node that runs E5, roll
records `.multilingual-e5-small-elasticsearch` instead, as a new index's
`index.semantic_text.default_inference_id` (shown in `GET _settings`) and in the field's mapping,
the way Elastic Cloud picks its own service's default: a mapping copied from Elasticsearch's docs
works as written. An index that sets the setting, a field that names its endpoint, and a node
without the model (or whose operator sets `roll.semantic_text.default_inference_id`; empty:
Elasticsearch's) keep the other. The setting is honoured as given either way.
Task types `text_embedding`, `sparse_embedding`, `rerank`, `completion`, `chat_completion`.
The services after `anthropic` were measured the same way, on a private Elasticsearch 9.5.5 whose
provider hosts (`*.openai.azure.com`, `bedrock-runtime.*.amazonaws.com` over HTTP/2,
`*-aiplatform.googleapis.com`, `oauth2.googleapis.com`, `generativelanguage.googleapis.com`,
`api.mistral.ai`, …) resolved to a mock with a certificate from a CA the node trusted: each
scenario (create with its validation call, get, run, stream, update, delete, and the error cases:
missing and malformed settings, the wrong secret, 401, 403, 429, 500, a dimensions mismatch) was
recorded with Elasticsearch's answers, every request it sent upstream and the mock's answers. The
recordings are `crates/search-es/tests/fixtures/inference/*.json`, and
`crates/search-es/tests/inference_services/` replays them against roll with a mock that gives the
same answers: roll sends the same requests (method, path, body byte for byte, headers apart from
transport ones (`Host`, `Content-Length`, `User-Agent`, `Accept`, `Accept-Encoding`) and the
values of signatures, dates and SDK invocation ids) and answers the same. Steps marked `differs`
compare the status only; their differences are listed below.

Measured against a private Elasticsearch 9.5.5 calling a mock of the services: the OpenAI flows
(create with its validation call, get, run, stream, update, delete), 42 error and update cases and
the region policy CRUD answer the same, and the requests sent upstream are byte for byte
Elasticsearch's (headers, `encoding_format: base64`, `n: 1`, `stream_options`).

| service | task types | notes |
|---|---|---|
| `openai` | `text_embedding`, `completion`, `chat_completion` | `url` points it at any OpenAI-compatible server (vLLM, Ollama, LiteLLM, roll's model gateway). Not supported: OAuth2 client credentials (`client_secret`) and the multimodal `embedding` task type |
| `cohere` | `text_embedding`, `rerank`, `completion` | the V2 API Elasticsearch uses for new endpoints; `service_settings.url` (Elasticsearch reads it too) or the node's `roll.inference.cohere.url` move the host off `api.cohere.ai` |
| `anthropic` | `completion`, `chat_completion` | the Messages API; the unified chat stream is translated to and from it. The node's `roll.inference.anthropic.url` moves the host off `api.anthropic.com` |
| `azureopenai` | `text_embedding`, `completion`, `chat_completion` | `https://<resource_name>.openai.azure.com/openai/deployments/<deployment_id>/…?api-version=…`; `api_key` (sent as `api-key`) or `entra_id` (a Microsoft Entra token, sent as a bearer token), exactly one, and an update replaces it only with one of the same kind. `resource_name` must be a host name label. Not supported: OAuth2 client credentials (`client_secret`, `client_id`, `tenant_id`, `scopes`) |
| `amazonbedrock` | `text_embedding`, `completion` | Bedrock Runtime's `InvokeModel` (Amazon Titan's and Cohere's embedding bodies) and `Converse` (every provider: `amazontitan`, `cohere`, `anthropic`, `ai21labs`, `meta`, `mistral`), signed with SigV4 by `aws-sigv4` (service `bedrock`) with the AWS SDK's `amz-sdk-*` headers; `access_key` and `secret_key` are secrets and are updated together. Not supported: `chat_completion` and streamed completions (`ConverseStream` answers in AWS's binary event stream) |
| `googlevertexai` | `text_embedding`, `rerank`, `completion`, `chat_completion` | embeddings (`:predict`), Discovery Engine's ranking API, Gemini (`:generateContent`, `:streamGenerateContent?alt=sse`). The `service_account_json` is a secret; roll signs an RS256 JWT with its key (`jsonwebtoken`) and trades it at `https://oauth2.googleapis.com/token`, never at the JSON's own `token_uri`, keeping the access token per endpoint until five minutes before it expires. Not supported: Model Garden providers (`provider` other than `google`, `url`, `streaming_url`) |
| `googleaistudio` | `text_embedding`, `completion` | `:batchEmbedContents`, `:generateContent`, `:streamGenerateContent`; the key travels in the `key` query parameter, as Elasticsearch sends it, and errors print URLs without their query |
| `mistral` | `text_embedding`, `completion`, `chat_completion` | `api.mistral.ai`'s embeddings (`encoding_format: float`) and chat completions |
| `voyageai` | `text_embedding`, `rerank` | `api.voyageai.com`; `embedding_type` `float`, `int8` or `bit` |
| `jinaai` | `text_embedding`, `rerank` | `api.jina.ai`; `embedding_type` `float` or `bit`. Not supported: the multimodal `embedding` task type |
| `deepseek` | `completion`, `chat_completion` | `https://api.deepseek.com/chat/completions` or the endpoint's `url` |
| `hugging_face` | `text_embedding`, `sparse_embedding`, `rerank`, `completion`, `chat_completion` | the endpoint's `url`: an Inference Endpoint, Text Embeddings Inference or Text Generation Inference server (`{"inputs": …}`, `{"texts": …, "query": …}`, OpenAI-shaped chat) |
| `custom` | `text_embedding`, `sparse_embedding`, `rerank`, `completion` | Elasticsearch 9's generic service: `url`, `headers`, `query_parameters` and a `request` template filled from `${input}`, `${query}`, `${top_n}`, `${return_documents}`, `${input_type}` (through `input_type.translation`), the task settings' `parameters` and the endpoint's `secret_parameters`; `response.json_parser` JSON paths per task type; `batch_size`. Templates reach only the endpoint's own secrets, and the URL and query parameters are filled only from what the endpoint's manager stored (its secrets and stored `parameters`), never from a caller's per-request `task_settings`, so a caller can't send the endpoint's secrets to a host of its choosing. Not supported: `response.error_parser` (errors are read the OpenAI way). Like Elasticsearch, `_services` doesn't list it |
| `elasticsearch` | `text_embedding` (E5); the rest needs ML nodes | the three preconfigured endpoints (`.elser-2-elasticsearch`, `.multilingual-e5-small-elasticsearch`, `.rerank-v1-elasticsearch`) are listed. E5 runs on the node ("E5 on the node" below): the preconfigured endpoint, and endpoints created with `model_id` `.multilingual-e5-small` or `.multilingual-e5-small_linux-x86_64`. ELSER, the reranker and other trained models answer what a cluster without ML nodes answers (captured: 429, `Could not start deployment because no ML nodes with sufficient capacity were found`; such an endpoint is stored first, as there), and so does E5 on a node whose operator turned it off. roll never makes up their output |

Creating and updating an endpoint calls the service once (`how big`, as Elasticsearch's model
validators do), which also learns a text embedding model's dimensions and similarity;
`xpack.inference.skip_validate_and_start` (node setting) skips the call.

Security: API keys are secrets, stored apart from the endpoint (`.secrets-inference`) and sealed
with the deployment key (`seal.rs`, kind `inference api key`); nothing prints them (`GET` shows the
service settings without `api_key`, as Elasticsearch does) and they're opened only to send a
request. So are the other credentials: Azure's `entra_id`, Bedrock's `access_key` and
`secret_key`, Vertex AI's `service_account_json` and `custom`'s `secret_parameters`. Each goes only
to its provider's host (a resource name, region or location must be a host name label before it
becomes part of one), and the replay tests check that none appears in a listing, an answer, an
error or an endpoint's `Debug` form. Every URL is fetched through the node's egress check
(`search_es::egress`: public addresses only, never one the node denies) with no redirects and no proxy,
refusing private and denied IP literals and `localhost`, reading at most 32 MiB
(`roll.inference.allow_private_hosts` lifts the address rule, for test clusters only). A call
waits at most the node's `roll.inference.max_timeout` (default 120s), retries and the rate
limiter's wait included: a larger `timeout` is accepted and clamped to it. Elasticsearch 9.5.5
accepts any `timeout` (`1000d`, `9223372036854775807ms`) and waits that long (checked: a `PUT`
whose validation call went to a server that never answers was still waiting after 100 s), so
one tenant could hold a shared node's connection and worker with an endpoint that never
answers. Below the cap nothing differs; above it the call times out sooner, with the same
`request timed out` error. Calls are
authorized by the one security evaluator (`monitor_inference`, `manage_inference`). Answers are
parsed as untrusted data: shapes are checked (a rerank index outside the inputs, a missing field
or a wrong embedding count fail the call).

Streamed answers (`…/_stream`) go out as they come, each read of the upstream becoming the
events Elasticsearch makes of it (a completion's text deltas together in one event, a chat
completion's chunks one event each), and a failure after the stream started ends it with
`event: error` and no `[DONE]`, in Elasticsearch's error shape for completions and the unified
API's for chat completions. Checked against a recording of a private Elasticsearch 9.5.5 whose
mock answered piece by piece, failed with an error chunk and cut its connection
(`tests/inference_services/streams.rs`). A client that goes away closes the upstream request.

Differences: a stream may hold at most 16 MiB, one event at most 1 MiB, each read must come
within the request's `timeout` of the one before, and the stream must end within the node's
`roll.inference.max_timeout` (the request's `timeout`, as in Elasticsearch, otherwise covers only
the wait for the upstream's status); past any of these it ends with `event: error`, where
Elasticsearch reads on without a bound. While it streams, the request keeps its cluster's
concurrency permit (and a browser key's slot), 1 MiB of the cluster's in-flight bytes for its
buffer, and its latency in the metrics runs to the stream's end. A connection cut inside a body with a `Content-Length`
reports roll's HTTP client's message. `rate_limit.requests_per_minute` is enforced per node as Elasticsearch enforces it (a
one-token bucket per cluster and endpoint, requests waiting their turn, timing out when the wait
would outlast them; a cluster runs on one node at a time, so it is the cluster's limit), and the
service's own 429s are retried at most twice; a `custom` endpoint's `_update` that changes a
stored `parameters` value its `url` or `query_parameters` name must give `secret_parameters` again
(400 otherwise: the stored secrets never go to a new host on their own); `max_input_tokens` doesn't truncate inputs;
Cohere's settings are read with roll's settings reader, so a malformed one fails with
`validation_exception` instead of Cohere's object parser's `x_content_parse_exception` (so does
Azure OpenAI's `task_settings.user`). Amazon Bedrock embeds Titan inputs one request each, where
Elasticsearch 9.5.5 times out on a request with more than one; Vertex AI fetches a token only when
the cached one is about to expire (Elasticsearch's client fetched one per call in the recording);
a service account JSON that isn't JSON fails with roll's message, not Gson's; after an update stores Vertex AI's `auto_truncate`, roll sends it at once (Elasticsearch 9.5.5 left it out of the next request in the recording); Azure's
`client_secret` and Vertex AI's Model Garden settings answer that roll doesn't support them.

Left: `alibabacloud-ai-search`, `watsonxai` (an IBM Cloud IAM token flow), `amazon_sagemaker`,
`azureaistudio`, `ai21`, `contextualai`, `fireworksai`, `groq`, `llama`, `nvidia`,
`openshift_ai`; Bedrock's `chat_completion` and streamed completions; Azure OpenAI's and OpenAI's
OAuth2 client credentials; Vertex AI's Model Garden providers; Jina AI's and OpenAI's multimodal
`embedding` task; `custom`'s `error_parser`. Out of scope: `elastic` (the Elastic Inference
Service needs Elastic Cloud credentials), and running ELSER (its weights are under Elastic's
terms) or the Elastic reranker on the cluster; an open sparse model and an open reranker are
follow-ups.

### E5 on the node

roll runs `intfloat/multilingual-e5-small` (MIT, 384 dimensions, about 100 languages) itself, as
Elasticsearch 9.5.5 runs its `.multilingual-e5-small` deployment, so `semantic_text` with
`inference_id: .multilingual-e5-small-elasticsearch`, `_inference/text_embedding/.multilingual-e5-small-elasticsearch`
and the clients and YAML tests that use them work unchanged, with no provider key
(`crates/search-embed`: Hugging Face's `tokenizers` and the BERT encoder in Rust on the CPU, its
products through `gemm`; no Python, no GPU). Checked against a private Elasticsearch 9.5.5 with
an ML node on Linux x86-64 deploying both of the model's builds:

- Prefixes, the model's `prefix_strings`: `input_type` `ingest` puts `passage: ` before each
  input, `search` puts `query: `, `classification`, `clustering`, `unspecified` and none put
  nothing (in any case: `INGEST` is `ingest`). `semantic_text` embeds documents as `ingest` and its
  `semantic`, `match` and `knn` queries as `search`.
- Tokens: XLM-RoBERTa's (`tokenizer.json` of the pinned revision), trailing whitespace dropped
  first as Elasticsearch's tokenizer drops it, `<s>` and `</s>` around them, cut to 512
  (`truncate: first`): a longer input is embedded from its first 510 tokens, no error. Each input
  is embedded on its own (Elasticsearch's answers don't depend on what else is in the call
  either: checked).
  `semantic_text` chunks first, with the endpoint's default sentence chunking (250 words, one
  sentence of overlap), so chunks stay under the cut.
- The model build: Elasticsearch deploys the 8-bit `.multilingual-e5-small_linux-x86_64` on
  Linux x86-64 ML nodes and the float `.multilingual-e5-small` everywhere else. roll runs the
  float build on every platform: its embeddings equal that build's (every fixture case to a
  cosine of 1.000000), and against the x86-64 build they agree as well as Elasticsearch's own
  two builds agree with each other (numbers below). The 8-bit build is reproduced too
  (`search_embed::quant` and `model.rs`: Elastic's selective dynamic quantization layer by
  layer, read from the build's TorchScript code and constants; the 8-bit weights derived from
  the MIT weights with the same observers give its scales and weights exactly; activations
  quantized per call to `quint8` over `[0, 127]`, fbgemm's rounding), but it isn't used yet: its
  activations are rounded to 7 bits per call, so where a float operation before them rounds
  differently from Elasticsearch's (MKL's summation order) a value lands on the other side of a
  step, and a few inputs then agree only to 0.993. It becomes the default on x86-64 once every
  case reaches 0.999.
- Embeddings: the mean of the last hidden states over every token, `<s>` and `</s>` included,
  normalized to length 1, as 384 floats; `model_settings` `{"service":"elasticsearch",
  "task_type":"text_embedding","dimensions":384,"similarity":"cosine","element_type":"float"}`,
  recorded when the first document is embedded.
- Answers: `{"text_embedding":[{"embedding":[…]}]}`; `GET _inference` lists the endpoint with
  `model_id` `.multilingual-e5-small`, the build roll runs (Elasticsearch on a Linux x86-64 ML
  node names `_linux-x86_64`); `_inference/_services` is unchanged. An endpoint created with
  either `model_id` runs the float build. Creating an
  endpoint needs `num_allocations` or `adaptive_allocations` and refuses other settings, as there.
  Past a cluster's queue: 429 `es_rejected_execution_exception` (`inference process queue is full.
  Unable to execute command`, what a deployment with a full queue answers); past the request's
  `timeout`: 408 (`timeout [30s] waiting for inference result`).
- `crates/search-es/tests/e5.rs` replays the REST flows against Elasticsearch's answers
  (`tests/fixtures/e5/es-9.5.5.json`) and checks what reaches the model;
  `crates/search-embed/tests/agreement.rs` (opt-in: `ROLL_E5_WEIGHTS=<dir with the pinned
  files>`) embeds the texts of `tests/fixtures/e5-es-9.5.5.json` and compares with the vectors
  Elasticsearch answered (68 cases: 17 short texts in 12 languages, each with no `input_type`,
  `ingest` and `search`; long passages in English, Japanese and German; inputs of 508 to 514
  tokens and far over 512; and four past the 96 KiB cut: 120 KB of words, and an article after
  33,000 zero-width spaces, 40,000 deleted control characters or 40,000 no-break and
  ideographic spaces, which Elasticsearch embeds as the bare article). roll's float build
  against Elasticsearch's float build: every case at cosine 1.000000 (identical to six digits).
  Against the x86-64 8-bit deployment: roll's float build mean 0.994857, lowest 0.990233, the
  same as Elasticsearch's own float build against it; roll's 8-bit reproduction mean 0.999010,
  lowest 0.993876, 35 of 68 cases identical to six digits.

On a node serving many tenants: one pool per node (`--search-embed-workers`, a third of the CPUs
by default, `--search-embed-cpus` to pin them). Each input is cut to the start its 512 tokens
come from: characters the tokenizer's normaliser deletes (C0 and C1 controls, read from the
normaliser at load) are skipped, runs of whitespace and of characters it turns into spaces
(zero-width spaces, U+FEFF, no-break and ideographic spaces) are shortened to 16, then at most
96 KiB (four times 512 times the longest vocabulary piece) are kept. So a long input is
truncated as Elasticsearch truncates it, never refused, costs bounded time and memory whatever
its spacing, and a long run of invisible characters before the text still embeds the text
(agreement cases below). Inputs queue in jobs of about 1,024
estimated tokens, and turns go by owner first, then by cluster within an owner, so one person's
many clusters get the turns one cluster of another person gets (clusters with no owner, the
operator's, share one turn), and within a cluster searches go before ingest, so a query doesn't
wait behind its own cluster's bulk (Elasticsearch has one queue). A caller that goes away (the
client disconnected) cancels its inputs not yet started. Caps, past which a call gets
429 `es_rejected_execution_exception` whole: per cluster `--search-embed-queue` inputs (4,096)
and `--search-embed-queue-mb` (64 MiB) queued; per node `--search-embed-node-queue-mb` (512
MiB) and about a million estimated tokens queued; 2,048 inputs per call (400). The model, a load
in progress (about twice the weights at its peak), the queued inputs and the running jobs count
against the node's memory budget, and each cluster is billed the CPU time its inputs took: the
cluster whose request runs the inference, also when a linked cluster's query (cross-cluster
search) or a browser key started it (the browser keys of #358 will cap inference per request).
The weights are the operator's: fetched once per node from the pinned revision (or a mirror,
`--search-embed-url`), each download into a file of its own checked for size and SHA-256 as it's
written, a cached file whose digest is wrong fetched again; or read from `--search-embed-dir` on
air-gapped nodes; never from a URL a tenant chooses. Download parts a dead process left are
removed after an hour, and a corrupt cached file is removed only if it's still the copy that was
checked (the cache may be shared). One task fetches, checks and loads; callers wait for it with
their own timeouts, and one that gives up doesn't stop or restart it. A load that fails is
answered from a backoff (30 s, doubling to 10 minutes) with its reason, not tried again by every
call; a load counts its memory from when it reads the weights, not while it downloads. A call
when no worker can be started fails at once. Loaded on
first use, dropped after `--search-embed-idle` seconds with nothing queued or running. A job
that panics answers 500 (`an internal error`) and its worker carries on.
`--search-embed-model off` turns it off (the endpoint then answers as without ML nodes).
README, "Run it".

`semantic_text` sends the node's model batches of 10 inputs (`ElasticsearchInternalService`'s
`EMBEDDING_MAX_BATCH_SIZE`) with no deadline, as Elasticsearch's `ShardBulkInferenceActionFilter`
calls with `TimeValue.MAX_VALUE`, so a large bulk or reindex waits its turns instead of timing
out; the client going away cancels what hasn't started. Elasticsearch runs one batch after
another so they don't fill its queue; roll keeps up to four of an endpoint's batches in flight,
since the pool's caps and turns protect it. Remote services keep their batch sizes and the
node's `roll.inference.max_timeout`.

Differences: on Linux x86-64 Elasticsearch's preconfigured endpoint runs the 8-bit build and
roll the float build (above): their vectors differ by what Elasticsearch's two builds differ by,
so an index embedded by one and searched through the other ranks the same way to within that.
A deployment
on Elasticsearch caches answers by input text (`cache_size`); roll recomputes them. `GET
_inference` prints an endpoint's `service_settings` as created
(Elasticsearch adds `num_allocations`, the deployment's current count, once it has started);
an `input_type` Elasticsearch's parser rejects (`internal_ingest`, a misspelling) is taken as no
prefix instead of a 400; `_stream` on the endpoint answers roll's 400 for any service that can't
stream (Elasticsearch answers a 405 error event); there is no deployment to start, stop or
scale (`_ml/trained_models`), and a cold node answers its first call after loading the model
(about a second) where Elasticsearch may answer 408 while its deployment starts.
`semantic_text` keeps the float embeddings it was given in `_inference_fields`, where
Elasticsearch 9.5.5 returns them rebuilt from its index at bfloat16 precision (the same vector to
a cosine of 0.99999).

Performance, against Elasticsearch's deployments of both builds on the same 6 cores (12
threads) of a shared host (other tenants' load 40 to 100), each side alone on them in turn,
inputs unique (Elasticsearch caches answers by text). Milliseconds per input, one worker
against one allocation of one thread, medians of 15 calls in two pairs:

| input | roll (float) | Elasticsearch float | Elasticsearch x86-64 8-bit |
|---|---:|---:|---:|
| short query (≈11 tokens), alone | 46, 42 | 53, 50 | 32, 26 |
| short, in a call of 64 | 41, 39 | 39, 39 | 17, 16 |
| 512 tokens, alone | 874, 876 | 537, 522 | 407, 399 |
| 512 tokens, in a call of 64 | 872, 845 | 504, 513 | 441, 371 |

`semantic_text` bulk of 10,000 documents (4 to 8 sentences each, 50 per request), 12 workers
against 12 allocations, documents per second:

| clients | roll (float) | Elasticsearch float | Elasticsearch x86-64 8-bit |
|---|---:|---:|---:|
| 1 | 17.6 | 38.2 | 41.8 |
| 8 | 27.9 | 54.8 | 79.3 |

Short inputs cost the same as on Elasticsearch's float build; long ones about 1.7 times as much
CPU (the attention products and softmax), and bulks embed at about half Elasticsearch's rate
(measured before batches of 10 and jobs by tokens: a bulk request then kept at most 7 workers
busy). roll's 8-bit build, when
it ships, measured 678 ms per 512-token input and 24.2 and 28.2 documents per second.

YAML: `platinum/inference` 22 of the 23 tests that pass on Elasticsearch (the last needs the
`random_reranker` retriever). The `inference` extended suite runs the
same directory on a cluster with the `inference-service-test` plugin's services, which
`search-dev --yaml-test-cluster` provides (`services/test.rs`: `test_service`,
`text_embedding_test_service`, `test_reranking_service`, `completion_test_service`,
`streaming_completion_test_service`, reproduced exactly) and real clusters never have; the plugin
isn't in Elasticsearch's release, so there is no Elasticsearch baseline (roll 161 of 305).
Tests: `crates/search-es/tests/inference.rs` runs `openai`, `cohere` and `anthropic` against a
mock server; `crates/search-es/tests/inference_services/` replays the recorded scenarios of the
other services, one file per family (Azure OpenAI, Amazon Bedrock, Google, the OpenAI-compatible
services, `custom`).

### `semantic_text`

`semantic_text` fields (`xpack/inference/semantic.rs`, `query.rs`, `chunking.rs`) as Elasticsearch
9.5.5 has them with `index.mapping.semantic_text.use_legacy_format: false` (its default):

- Mapping: `inference_id` (default `.elser-2-elasticsearch`, which answers as a cluster without
  ML nodes), `search_inference_id`, `chunking_settings`, `index_options`, `meta`; the first
  embedded document records `model_settings` (service, task type, dimensions, similarity, element
  type), and settings that differ later fail the document (`Incompatible model settings`). Field
  caps report the field as an inference `text` field. `_xpack/usage` counts the fields per
  endpoint, service and preconfigured model.
- Indexing: a bulk request embeds the values of all its documents together, one call per endpoint
  per batch (2,048 inputs for OpenAI, 96 for Cohere, 512 otherwise); single writes, documents an
  ingest pipeline produced and updates are embedded one by one after their pipeline. An update
  re-embeds only fields whose text changed. A failed endpoint fails the item with
  `inference_exception` (`Exception when running inference id [x] on field [f]`, the cause's
  status). Values are chunked by the field's chunking settings, else the endpoint's: word and
  sentence chunking follow Elasticsearch's chunkers with Unicode segmentation in place of ICU's
  break iterators, recursive chunking takes the separators as regular expressions without
  lookarounds; offsets count UTF-16 units over the values joined by one separator, as there.
- Storage: the chunks' embeddings are hidden nested documents (`<field>.inference.chunks`, a
  `sparse_vector` or `dense_vector` shaped by the model settings), and the results are kept in the
  stored source under `_inference_fields` (Elasticsearch rebuilds that object from the index;
  roll stores it), left out of `_source` unless the request sets `exclude_vectors: false` or
  names it in its includes. Branches, snapshots and reindexing carry them: nothing is embedded
  again unless its text changed.
- Queries: `semantic`, and `match`, `knn` (a `text_embedding` `query_vector_builder`, or a
  `query_vector`) and `sparse_vector` (a `query` text) on `semantic_text` fields are embedded on
  the coordinator, each endpoint and text once, and run as Elasticsearch runs them: `nested`
  (`score_mode: max`) over the chunks with `sparse_vector` or `knn` (`k` at least 10). Targets that
  map the field differently each get their clause, limited by `_index`. `sparse_vector` queries
  with `inference_id` and `query`, and `knn` builders naming an endpoint, work on any field too,
  also inside `pinned` and `rule` queries. An `inference_id` may name a deployed `text_expansion`
  trained model instead: roll runs no PyTorch models, so it expands the text into the words of
  the model's vocabulary the text holds, each weighted 1 (what Elasticsearch's tiny test models
  do).
  `sparse_vector` queries themselves are new in roll (linear feature queries boosted by the
  tokens' weights; query-time token pruning isn't applied).
- Authority: embedding documents and queries runs with the cluster's authority, as Elasticsearch
  runs its inference filter and the semantic query's inference under its own origin: a writer
  needs only its index privileges, a reader its read privileges, and neither gets the inference
  API (`crates/search-es/tests/inference.rs` runs this as a user with `read` and `write` on one
  index).

- Highlighting: the `semantic` highlighter, the default for `semantic_text` fields, scores each
  chunk against the field's query embedding (taken from the rewritten query, no extra call) and
  returns the best `number_of_fragments` (5) chunks' text, by score with `order: score` and in
  text order otherwise; without a semantic query on the field, the first chunks.
- `copy_to` into a `semantic_text` field embeds every source's values, chunks kept per source as
  Elasticsearch keeps them; multi-fields under `semantic_text` are indexed as usual.
- Retrievers: `rrf` and `linear` take the simplified `query`/`fields` form, expanded against the
  targets' mappings as `MultiFieldsInnerRetrieverUtils` expands it (a lexical `multi_match`,
  `most_fields`, over the text fields; a semantic query per `semantic_text` field, fused with the
  fields' weights; `index.query.default_field` when no fields are given), with Elasticsearch's
  validation (rank-rrf's simplified-form tests, run against the test services: 32 of 36). A
  `text_similarity_reranker` at the top of the request reranks its child's `rank_window_size` hits
  with a rerank endpoint (each value of `field` an input, a document scoring its best;
  `min_score`, `allow_rerank_failures`, the endpoint's `top_n` checked), and queries inside
  compound retrievers are embedded like the top-level query.
- `exists` on a `semantic_text` field matches documents with chunks.

Not yet: `semantic_text` as a multi-field of a `text` field, validation of `index_options` (kept
as given), the multimodal `embedding` task type and the new `semantic` field type, the
`random_reranker` retriever (its scores are seeded by Lucene doc ids, which roll's don't match),
a `text_similarity_reranker` inside a compound retriever, its `chunk_rescorer`, and the reranker's
explanation and profile details.

### Chat (`/_roll/chat`, an extension)

Elasticsearch 9.5.5 has no API that retrieves and generates in one call, so conversational
search is roll's own, under `/_roll/` (no Elasticsearch or OpenSearch API uses it, and no index
can be named `_roll`), served on both flavors: profiles (`PUT/GET/DELETE /_roll/chat/{name}`),
answers with citations (`POST /_roll/chat/{name}/_answer`) and OpenAI's chat completions over
them (`/_roll/openai/v1/chat/completions`, `/_roll/openai/v1/models`). An answer's text is made
literal for markdown renderers (its markdown characters as numeric entities, U+2060 inside
link-shaped words, U+FEFF after a kept link). The design and its bounds
are [rag.md](rag.md). Retrieval runs as the caller, so a role, document and field level security
and a browser key's filter decide what the model sees; managing profiles needs
`manage_search_application` and `manage_inference`.

### A/B tests on search applications (an extension)

Elasticsearch's search applications have no experiments; roll's are an extension of the same
APIs ([relevance-experiments.md](relevance-experiments.md), "First slice as built"):

- `PUT _application/search_application/{name}` takes `experiments`, and `GET` prints them; an
  application without them answers exactly as on Elasticsearch.
- `POST _application/search_application/{name}/_search` with a running experiment renders the
  visitor's variant and answers with `X-Roll-Experiment` and `X-Roll-Variant` headers; the body is
  Elasticsearch's.
- `POST _application/analytics/{collection}/event/roll_conversion` is a fourth event type
  (`page_view`, `search` and `search_click` as Elasticsearch has them).
- A browser key with `limits.events` may post `search_click` and `roll_conversion` events, which
  are counted and not stored.
- `POST _application/search_application/{name}/_roll/experiments/{id}/_promote` writes a
  variant into the application and ends the experiment (roll's own route, under `_roll`).

## Connectors (`_connector`)

roll runs the syncs of Elastic-managed (`is_native: true`) `postgresql` and `s3` connectors
(docs/search/architecture.md, "Connectors"); every other connector behaves as on Elasticsearch
9.5.5, its jobs moved by the tenant's own connector service. Where a connector roll runs differs:

- Its `sensitive` configuration values (`password`, `aws_secret_access_key`) are sealed at rest
  and shown as `********` in `GET _connector`, its list and job snapshots; writing `********`
  back keeps the stored value. Elasticsearch returns them in the clear. A node without
  `ROLL_SECRET_KEY` refuses to store one (400, naming `ROLL_SECRET_KEY`). Changing where a
  credential goes (a Postgres `host`, `port`, `username`, `database` or TLS setting; an S3
  `endpoint`, `region`, access key id or `buckets`) without giving it again clears it and sets
  the connector to `needs_configuration`.
- A self-managed connector (`is_native: false`, or a service roll doesn't run) keeps its
  configuration values as Elasticsearch does: stored and returned in the clear, since the
  tenant's connector service reads them. The dashboard's Connectors tab blanks `sensitive` ones.
- A connector roll runs reaches its source through the node's egress check, as reindex from
  remote does: an address the node denies (its own, the operator's networks) fails the job, even
  with private hosts allowed. Elasticsearch's connectors run in the tenant's service and reach
  whatever it can.
- `postgresql` has incremental syncs (Elastic's has none) through roll's `incremental_column`;
  advanced sync rules (custom SQL) aren't supported yet and make a draft `invalid`.
- `s3` takes roll's `endpoint` and `region` (any S3-compatible store), not `buckets: *`, and
  incremental syncs (objects modified since the last sync). Text comes from plain text, JSON,
  HTML and XML only: roll has no `attachment` processor, so PDFs and Office files are indexed
  by their metadata.
- A connector a branch inherited, or a native one a cluster held before roll ran syncs, waits:
  its jobs stay `pending` until the connector is put again or its configuration written, and
  that write keeps only the credentials it gives.
- Access control syncs fail (neither service syncs permissions on Elastic either). A job's
  `indexed_document_volume` is in MiB, as Elastic's connectors report it.

### The web crawler (`roll_web_crawler`)

Elasticsearch 9.x has no crawler (Elastic's hosted one was discontinued in 9.0), so the reference
is Elastic Open Crawler: its config's shape, crawl rules, robots directives, canonical URLs,
document fields and ids (the hex SHA-1 of the normalised URL), so an Open Crawler index can be
taken over by roll's crawler. Where roll's differs ([crawler.md](crawler.md)):

- **robots.txt** is read for the product token `roll-crawler`, not `Elastic-Crawler`: a site's
  `Elastic-Crawler` group doesn't apply (the job's `metadata.robots_elastic_crawler_group_ignored`
  names the origins that have one and no `roll-crawler` group). A 429 for robots.txt disallows the
  origin for the crawl, as a 5xx does; redirects are followed up to 5 times, to other origins too.
- **The purge** deletes a document only for proof the page is gone (a 404 or 410, `noindex`, a URL
  now excluded by the crawl's domains, rules or robots.txt). Errors (5xx, other 4xx, timeouts,
  network errors, a robots.txt that's unreadable or disallows the whole site) and what may only be
  an outage (a redirect off the crawl, onto a URL it already has or onto a new one, a body that
  isn't HTML, an empty page) keep it, until it has gone unrefreshed through three full crawls in
  a row, the last keeping it, and it's a week old. A crawl that didn't refresh more than half the index's documents, or whose re-checked
  redirects mostly led to one URL, deletes nothing (`metadata.purge_skipped`), and nothing of an
  origin most of whose documents weren't refreshed, so an outage, an expired login redirecting to
  SSO, or a maintenance page can't empty the index. `force_purge` lifts the guards once. Open
  Crawler deletes anything that doesn't answer 200.
- **Canonical URLs** are honoured only once the crawl has fetched the canonical URL and indexed it
  as itself; until then a page is stored under its own URL. Open Crawler stores a page under its
  canonical URL at once.
- **Deep pages**: a page nesting more than 512 elements deep is a failed document.
- **Limits** keep Open Crawler's names and defaults, except `max_unique_url_count` (10,000, not
  100,000) and `max_duration` (6 hours, not 24), and each has a node ceiling: a value over it fails
  validation. A connector holds at most 1,000 crawl rules across its domains. Until domain
  verification lands every domain is unverified: at most 1,000 URLs a crawl, a second between
  requests to one site across every crawl on the node, and 4 crawls a day per connector and per
  owner and site on the node. Politeness is per server (the address a host resolves to), not per
  site: one turn per server across every crawl on the node, and a crawl fetches up to
  `roll.crawler.max_parallel_fetches` (4) URLs at once, each from another server and origin
  (`threads_per_crawl` doesn't apply).
- **Credentials** are the connector's sealed `auth_header` or basic auth, sent only to
  `auth_origin` over https, never after a redirect to another origin; one per connector.
  `http_auth_allowed`, proxies and `domains[].auth` in the snippet aren't taken (the CLI import
  moves `auth` to the sealed fields).
- **Extraction rules** are Open Crawler's rulesets; `html` selectors are CSS Selectors Level 3
  without `:has()`, states, pseudo-elements or escapes (each refused at validation), and a rule's
  text is gathered as the body's is, not Jsoup's `text()`.
- **Conditional requests and incremental crawls** are roll's: Open Crawler has neither. Each
  document keeps its page's `ETag` and `Last-Modified` (`http_etag`, `http_last_modified`), the
  link depth it was found at (`crawl_depth`) and a digest of the extraction configuration it was
  made with (`crawl_fingerprint`), and every crawl asks for the page again with `If-None-Match` and
  `If-Modified-Since` while the digest matches (a configuration change reads every page in full). A 304 leaves the document as it was (its
  `last_crawled_at` is when it was last read) and counts as seen (`metadata.not_modified_count`);
  the purge's re-check asks the same way and follows the links of a page that changed. An
  `incremental` job crawls the same way and deletes nothing.
- **The docs preset** (`preset: docs`) is roll's too, after Algolia DocSearch and Meilisearch's
  docs-scraper: one record per section (`hierarchy.lvl0` to `lvl6`, `content`, `url` with the
  heading's `#anchor`, `url_without_anchor`, `type`, `weight`), from CSS selectors on the page,
  with its own mappings and a stored search template (`<index>-docs-search`). DocSearch also makes
  a record per paragraph; roll makes one per section.
- **Not yet**: XPath selectors, binary content extraction (only `text/html` and
  `application/xhtml+xml` are indexed), `data-elastic-name` and `meta.elastic` beyond 100 fields a
  page, and `full_html` is the page as decoded, not Jsoup's re-serialisation.
- **Charsets** are sniffed as browsers sniff them (WHATWG: BOM, `Content-Type`, a `<meta>` in the
  first 1,024 bytes, else windows-1252), except that a body that is valid UTF-8 is read as UTF-8
  before the windows-1252 fallback.
- **URLs** are normalised with the WHATWG URL parser plus RFC 3986's percent-encoding rules, where
  Open Crawler uses Addressable's `normalize!`: IDNs, case, default ports, dot segments and
  percent-encoding agree; `links` and `url` hold the normalised URL rather than the link as written.

## Per area

`roll` = baseline tests roll passes, `ES` = tests passing on Elasticsearch 9.5.5. The most
common remaining failure is listed where an area is not complete.

| suite:area | roll | ES | % | main remaining failure |
|---|---:|---:|---:|---|
| clients: | 11 | 11 | 100 |  |
| clients:async_search | 1 | 1 | 100 |  |
| clients:bulk | 1 | 1 | 100 |  |
| clients:cat | 22 | 22 | 100 |  |
| clients:cluster | 12 | 12 | 100 |  |
| clients:count | 1 | 1 | 100 |  |
| clients:create | 1 | 1 | 100 |  |
| clients:dangling_indices | 1 | 1 | 100 |  |
| clients:delete | 1 | 1 | 100 |  |
| clients:delete_by_query | 1 | 1 | 100 |  |
| clients:enrich | 2 | 2 | 100 |  |
| clients:entsearch | 5 | 5 | 100 |  |
| clients:eql | 1 | 1 | 100 |  |
| clients:esql | 4 | 4 | 100 |  |
| clients:exists | 1 | 1 | 100 |  |
| clients:exists_source | 1 | 1 | 100 |  |
| clients:explain | 1 | 1 | 100 |  |
| clients:features | 1 | 1 | 100 |  |
| clients:field_caps | 1 | 1 | 100 |  |
| clients:get | 1 | 1 | 100 |  |
| clients:get_source | 1 | 1 | 100 |  |
| clients:graph | 1 | 1 | 100 |  |
| clients:ilm | 1 | 1 | 100 |  |
| clients:index | 2 | 2 | 100 |  |
| clients:indices | 39 | 39 | 100 |  |
| clients:ingest | 3 | 3 | 100 |  |
| clients:logstash | 1 | 1 | 100 |  |
| clients:machine_learning | 27 | 27 | 100 |  |
| clients:migration | 4 | 4 | 100 |  |
| clients:mtermvectors | 1 | 1 | 100 |  |
| clients:nodes | 1 | 1 | 100 |  |
| clients:ping | 1 | 1 | 100 |  |
| clients:point_in_time | 1 | 1 | 100 |  |
| clients:query_rules | 3 | 3 | 100 |  |
| clients:reindex | 1 | 1 | 100 |  |
| clients:script | 2 | 2 | 100 |  |
| clients:scroll | 1 | 1 | 100 |  |
| clients:search | 1 | 1 | 100 |  |
| clients:search_application | 4 | 4 | 100 |  |
| clients:search_mvt | 1 | 1 | 100 |  |
| clients:search_template | 1 | 1 | 100 |  |
| clients:searchable_snapshots | 1 | 1 | 100 |  |
| clients:security | 14 | 14 | 100 |  |
| clients:simulate | 1 | 1 | 100 |  |
| clients:snapshot | 1 | 1 | 100 |  |
| clients:sql | 2 | 2 | 100 |  |
| clients:streams | 1 | 1 | 100 |  |
| clients:synonyms | 1 | 1 | 100 |  |
| clients:terms_enum | 1 | 1 | 100 |  |
| clients:termvectors | 1 | 1 | 100 |  |
| clients:text_structure | 1 | 1 | 100 |  |
| clients:transform | 3 | 3 | 100 |  |
| clients:update | 1 | 1 | 100 |  |
| clients:update_by_query | 1 | 1 | 100 |  |
| clients:validate_query | 1 | 1 | 100 |  |
| clients:watcher | 1 | 1 | 100 |  |
| free:aggregations | 640 | 640 | 100 |  |
| free:analysis-common | 131 | 131 | 100 |  |
| free:bulk | 20 | 20 | 100 |  |
| free:capabilities | 1 | 1 | 100 |  |
| free:cat.aliases | 15 | 15 | 100 |  |
| free:cat.allocation | 9 | 9 | 100 |  |
| free:cat.circuit_breaker | 2 | 2 | 100 |  |
| free:cat.component_templates | 3 | 3 | 100 |  |
| free:cat.count | 2 | 2 | 100 |  |
| free:cat.fielddata | 2 | 2 | 100 |  |
| free:cat.health | 3 | 3 | 100 |  |
| free:cat.indices | 11 | 11 | 100 |  |
| free:cat.nodeattrs | 2 | 2 | 100 |  |
| free:cat.nodes | 4 | 4 | 100 |  |
| free:cat.plugins | 1 | 1 | 100 |  |
| free:cat.recovery | 2 | 2 | 100 |  |
| free:cat.repositories | 3 | 3 | 100 |  |
| free:cat.segments | 6 | 6 | 100 |  |
| free:cat.shards | 5 | 5 | 100 |  |
| free:cat.snapshots | 2 | 2 | 100 |  |
| free:cat.tasks | 2 | 2 | 100 |  |
| free:cat.templates | 11 | 11 | 100 |  |
| free:cat.thread_pool | 1 | 1 | 100 |  |
| free:cluster.allocation_explain | 25 | 25 | 100 |  |
| free:cluster.component_template | 14 | 14 | 100 |  |
| free:cluster.desired_balance | 11 | 11 | 100 |  |
| free:cluster.desired_nodes | 42 | 42 | 100 |  |
| free:cluster.health | 10 | 10 | 100 |  |
| free:cluster.info | 6 | 6 | 100 |  |
| free:cluster.pending_tasks | 2 | 2 | 100 |  |
| free:cluster.prevalidate_node_removal | 4 | 4 | 100 |  |
| free:cluster.put_settings | 3 | 3 | 100 |  |
| free:cluster.remote_info | 1 | 1 | 100 |  |
| free:cluster.reroute | 6 | 6 | 100 |  |
| free:cluster.state | 15 | 15 | 100 |  |
| free:cluster.stats | 19 | 19 | 100 |  |
| free:cluster.voting_config_exclusions | 7 | 7 | 100 |  |
| free:count | 10 | 10 | 100 |  |
| free:create | 9 | 9 | 100 |  |
| free:data_stream | 141 | 141 | 100 |  |
| free:data_stream/lifecycle | 18 | 18 | 100 |  |
| free:delete | 14 | 14 | 100 |  |
| free:delete_by_query | 32 | 32 | 100 |  |
| free:exists | 4 | 4 | 100 |  |
| free:explain | 5 | 5 | 100 |  |
| free:features.get_features | 1 | 1 | 100 |  |
| free:features.reset_features | 1 | 1 | 100 |  |
| free:field_caps | 29 | 29 | 100 |  |
| free:get | 41 | 41 | 100 |  |
| free:get_source | 9 | 9 | 100 |  |
| free:health | 3 | 3 | 100 |  |
| free:index | 33 | 33 | 100 |  |
| free:indices.analyze | 17 | 17 | 100 |  |
| free:indices.blocks | 2 | 2 | 100 |  |
| free:indices.clear_cache | 3 | 3 | 100 |  |
| free:indices.clone | 4 | 4 | 100 |  |
| free:indices.create | 81 | 81 | 100 |  |
| free:indices.delete | 10 | 10 | 100 |  |
| free:indices.delete_alias | 11 | 11 | 100 |  |
| free:indices.exists | 3 | 3 | 100 |  |
| free:indices.exists_alias | 1 | 1 | 100 |  |
| free:indices.exists_template | 2 | 2 | 100 |  |
| free:indices.flush | 2 | 2 | 100 |  |
| free:indices.forcemerge | 3 | 3 | 100 |  |
| free:indices.get | 13 | 13 | 100 |  |
| free:indices.get_alias | 30 | 30 | 100 |  |
| free:indices.get_field_mapping | 13 | 13 | 100 |  |
| free:indices.get_index_template | 12 | 12 | 100 |  |
| free:indices.get_mapping | 24 | 24 | 100 |  |
| free:indices.get_settings | 15 | 15 | 100 |  |
| free:indices.get_template | 8 | 8 | 100 |  |
| free:indices.open | 8 | 8 | 100 |  |
| free:indices.put_alias | 13 | 13 | 100 |  |
| free:indices.put_index_template | 24 | 24 | 100 |  |
| free:indices.put_mapping | 15 | 15 | 100 |  |
| free:indices.put_settings | 13 | 13 | 100 |  |
| free:indices.put_template | 7 | 7 | 100 |  |
| free:indices.recovery | 6 | 6 | 100 |  |
| free:indices.refresh | 3 | 3 | 100 |  |
| free:indices.resolve_cluster | 7 | 7 | 100 |  |
| free:indices.resolve_index | 6 | 6 | 100 |  |
| free:indices.rollover | 15 | 15 | 100 |  |
| free:indices.segments | 4 | 4 | 100 |  |
| free:indices.shard_stores | 3 | 3 | 100 |  |
| free:indices.shrink | 3 | 3 | 100 |  |
| free:indices.simulate_index_template | 7 | 7 | 100 |  |
| free:indices.simulate_template | 5 | 5 | 100 |  |
| free:indices.sort | 11 | 11 | 100 |  |
| free:indices.split | 16 | 16 | 100 |  |
| free:indices.stats | 71 | 71 | 100 |  |
| free:indices.update_aliases | 18 | 18 | 100 |  |
| free:indices.validate_query | 3 | 3 | 100 |  |
| free:indices/validate_query | 1 | 1 | 100 |  |
| free:ingest | 10 | 10 | 100 |  |
| free:logsdb | 24 | 24 | 100 |  |
| free:mapping | 54 | 54 | 100 |  |
| free:mget | 26 | 26 | 100 |  |
| free:mlt | 4 | 4 | 100 |  |
| free:msearch | 8 | 8 | 100 |  |
| free:mtermvectors | 6 | 6 | 100 |  |
| free:nodes.hot_threads | 6 | 6 | 100 |  |
| free:nodes.info | 18 | 18 | 100 |  |
| free:nodes.reload_secure_settings | 2 | 2 | 100 |  |
| free:nodes.stats | 35 | 35 | 100 |  |
| free:range | 15 | 15 | 100 |  |
| free:reindex | 98 | 98 | 100 |  |
| free:repositories | 9 | 9 | 100 |  |
| free:scripts | 2 | 2 | 100 |  |
| free:scroll | 16 | 16 | 100 |  |
| free:search | 473 | 473 | 100 |  |
| free:search.highlight | 48 | 48 | 100 |  |
| free:search.inner_hits | 6 | 6 | 100 |  |
| free:search.query | 16 | 16 | 100 |  |
| free:search.retrievers | 21 | 21 | 100 |  |
| free:search.retrievers/result-diversification | 10 | 10 | 100 |  |
| free:search.suggest | 6 | 6 | 100 |  |
| free:search.vectors | 395 | 395 | 100 |  |
| free:search_shards | 2 | 2 | 100 |  |
| free:simulate.ingest | 10 | 10 | 100 |  |
| free:snapshot.clone | 1 | 1 | 100 |  |
| free:snapshot.create | 3 | 3 | 100 |  |
| free:snapshot.delete | 3 | 3 | 100 |  |
| free:snapshot.get | 10 | 10 | 100 |  |
| free:snapshot.get_repository | 6 | 6 | 100 |  |
| free:snapshot.restore | 2 | 2 | 100 |  |
| free:snapshot.status | 3 | 3 | 100 |  |
| free:streams/logs | 25 | 25 | 100 |  |
| free:suggest | 22 | 22 | 100 |  |
| free:synonyms | 69 | 69 | 100 |  |
| free:tasks.cancel | 1 | 1 | 100 |  |
| free:tasks.get | 1 | 1 | 100 |  |
| free:tasks.list | 2 | 2 | 100 |  |
| free:termvectors | 4 | 4 | 100 |  |
| free:tsdb | 160 | 160 | 100 |  |
| free:update | 18 | 18 | 100 |  |
| free:update_by_query | 54 | 54 | 100 |  |

## Skipped tests

Tests the runner skips, with the reason (counts are from the run above). Environment skips
come from `crates/search-yaml/baseline/es-9.5.5.skips.txt` and apply to Elasticsearch too;
the rest are skipped by the tests' own prerequisites.

| tests | reason |
|---:|---|
| 25 | needs capability `GET /_streams/status` that roll does not advertise |
| 18 | test is skipped on clusters with feature `index.time_series_synthetic_id` (like on Elasticsearch 9.5.5) |
| 12 | serverless-only test (`requires.stack: false`) |
| 11 | test is skipped on clusters with feature `gte_v8.13.0` (like on Elasticsearch 9.5.5) |
| 10 | skip list: needs two nodes (waits for green with one replica) |
| 5 | test is skipped on clusters with feature `gte_v7.4.0` (like on Elasticsearch 9.5.5) |
| 4 | skip list: ML native processes need more memory than the 1.5 GB container |
| 4 | test is skipped on clusters with feature `gte_v6.7.0` (like on Elasticsearch 9.5.5) |
| 4 | skip list: needs the ingest-geoip test fixture (custom databases in the config dir, a download service) |
| 3 | test is skipped on clusters with feature `gte_v7.2.0` (like on Elasticsearch 9.5.5) |
| 3 | test is skipped on clusters with feature `gte_v7.3.0` (like on Elasticsearch 9.5.5) |
| 2 | skip list: expects shards on the node before the test creates any |
| 2 | needs capability `POST /_search` that roll does not advertise |
| 2 | needs capability `PUT /{index}` that roll does not advertise |
| 1 | skip list: expects shards in the cluster before the test creates any |
| 1 | skip list: deploys the ELSER model (download + ML memory) |
| 1 | skip list: installs a license signed with Elastic's test key, invalid on release builds |
| 1 | skip list: needs the .security index to exist before the test starts |
| 1 | test is skipped on clusters with feature `gte_v8.10.0` (like on Elasticsearch 9.5.5) |
| 1 | awaits fix https://github.com/elastic/elasticsearch/issues/78677 |
| 1 | needs capability `GET /_get_index_template` that roll does not advertise |
| 1 | capability POST /logs_search/_rollover present |
| 1 | test is skipped on clusters with feature `gte_v8.15.0` (like on Elasticsearch 9.5.5) |
| 1 | test is skipped on clusters with feature `gte_v8.0.0` (like on Elasticsearch 9.5.5) |
| 1 | test is skipped on clusters with feature `gte_v8.11.0` (like on Elasticsearch 9.5.5) |
| 1 | awaits fix https://github.com/elastic/elasticsearch/issues/92058 |
| 1 | awaits fix https://github.com/elastic/elasticsearch/issues/107466 |

## Known gaps in the document and search APIs

- A search application's dictionary is checked with networknt's keywords and messages
  (`type`, `enum`, `const`, `required`, `additionalProperties`, `properties`, `items`, `minItems`,
  `maxItems`, `uniqueItems`, `minLength`, `maxLength`, `pattern`, `minimum`, `maximum`,
  `exclusiveMinimum`, `exclusiveMaximum`, `multipleOf`, `minProperties`, `maxProperties`), but
  not `format`. Saving one checks it as Elasticsearch's meta-schema does (the length and count
  keywords non-negative integers, the bounds numbers, `multipleOf` above 0, `pattern` a string
  that compiles). `pattern` runs on Rust's linear-time `regex` with Java's ASCII `\d`, `\w` and
  `\s`: a pattern with lookaround, backreferences or possessive quantifiers, which Java runs, is
  refused when the application is saved (`pattern_syntax_exception`, roll's reason), never
  skipped. With several failures, Elasticsearch lists them in an order its hashed sets decide;
  roll's order matches it on the cases compared, and may differ on others.

- A search application's `_render_query` renders the template, checks it and puts the query and
  sorts in their canonical form, but not aggregations or the highlight: Elasticsearch fills in a
  `terms` aggregation's defaults (`min_doc_count`, `order` …), and writes `highlight_query` in
  canonical form, first among the highlight's options. The search it runs is the same.

- roll adds one index setting Elasticsearch and OpenSearch don't have,
  `index.roll.analytics.enabled` (search analytics, README "Search analytics"; dynamic, boolean,
  no default, so `include_defaults` lists nothing new). Elasticsearch refuses it as an unknown
  setting. A `search_click` behavioral analytics event is indexed as on Elasticsearch, and also
  counts as a click for the index's analytics when they're on.

- Query languages nest only so deep, because a stack overflow aborts a node every tenant
  shares:
  - **ES|QL, SQL and EQL:** counted as Elasticsearch counts them, with its messages. Before
    parsing, parentheses (every `(`, `FORK`'s included) plus each run of `NOT`s and signs may
    nest 300 levels in ES|QL (Elasticsearch's own limit), 150 in SQL and 50 in EQL
    (Elasticsearch allows 250 in both). Whatever else nests in an expression is held to the
    same number as it parses; there `NOT (` is two levels. ES|QL also bounds the expression
    tree's height at 300 (an operator chain is as tall as it is long).
  - **SQL and EQL operator chains:** Elasticsearch doesn't bound these. roll allows trees up to
    1,000 levels (SQL) and 1,000 chained operators in one expression (EQL), because the trees
    are walked and dropped recursively.
  - **SQL and ES|QL copies:** what a statement repeats as it's parsed may take 16 MiB together
    (roll's own): the left side of `BETWEEN` and of a list of `LIKE` or `RLIKE` patterns, a
    `SELECT` alias that's grouped by (its name too), a parameter used again.
  - **ES|QL subqueries and views:** these nest at most 16 levels, and one query splices at
    most 1,000 views (roll's own).
  - **PPL:** the same count with 50 levels, 1,000 chained operators per expression, 1,000 terms
    after `search`, and searches in brackets 16 levels deep (roll's own).
  - **KQL and PromQL:** 300 levels (roll's own; Elasticsearch and OpenSearch fail with a
    `StackOverflowError` somewhere deeper).
  - **`query_string` and `simple_query_string`:** 50 levels of groups. In `simple_query_string`
    every change between `+` and `|` is a level too (roll's own). A list of words joined by one
    operator is one level, however long it is.
  - **`intervals`:** rules nest 40 levels (roll's own).
  - **Text and `intervals` queries stored deeper than that:** a percolator query is passed over,
    and a search through an alias or a role with such a filter is a 400.
- **Painless memory per execution.** One Painless execution may hold at most the node's
  `--search-script-memory-mb` (`ROLL_SEARCH_SCRIPT_MEMORY_MB`, 64 MiB on roll's hosted
  nodes; 0 turns it off). It's an operator setting, and no cluster or index setting can raise
  it. Elasticsearch 9.5.5 has no limit by default: a script that keeps copies of a large
  string (each under the object size cap) runs the JVM out of heap and the node exits. Its
  opt-in guard, `script.painless.max_allocation_bytes.context.<context>.limit`, counts every
  allocation the script's bytecode makes and never gives any back. roll counts what the
  execution holds: what its code and the library calls it makes allocate (`def` conversions
  and stored fields it reads included), minus what it frees. What the host allocates for itself
  (doc-values buffers, a segment's fielddata) doesn't count. A document's `_source` is parsed
  once per document, as Elasticsearch's `SourceLookup` does, so changes persist across reads.
  It's charged, but left out of the limit. So a script can churn through temporaries far beyond
  the limit, as long as it doesn't keep them. Freeing data the execution didn't make never
  lets it grow the thread by more than the limit. That covers `params` and an earlier
  document's leftovers. Such frees can offset what it
  allocates, but never take its balance below zero. A script run inside another one counts
  against the caller once it ends. That covers a runtime field another script reads, up to 5
  levels deep. While it runs, it also has an account of its own, and it reads its own copy of
  `_source`. So one thread holds at most about six times the limit plus the document's
  `_source`, counting each nesting level. What a runtime field is charged to the script
  reading it leaves out the part of the document's `_source` it keeps. That part is measured as
  what dropping the `_source` didn't free, so data the field took out of the `_source` can go
  uncharged up to one document's `_source` per field. A lenient runtime field
  (`on_script_error: continue`) skips the documents its script fails on. That includes this
  limit's `painless_error`, as Elasticsearch 9.5.5 skips a document for any failure there, a
  `painless_error` or a stack overflow too. Only failures that aren't the script's stop the
  request: the breaker refusing what the field keeps (429), even when the script also failed
  on that document, and a cancelled or timed-out search. After such a failure no script of the
  search runs again in that segment, a runtime field's or a sort key's (`top_hits` included). Past the limit roll
  answers like that guard: a
  `script_exception` caused by an uncatchable `painless_error`, `script allocation limit
  exceeded: allocation of [N] bytes brings the running total to [T] bytes, over the limit of
  [L] bytes`, without a script portion. Both guards apply in every context (`_execute`,
  ingest, `_update`, by-query, searches, watches), and each execution has its own account.
  Search and aggregation scripts that run once per document also charge what their executions
  hold, at each one's peak and including what they keep between documents (`params`, a
  scripted metric's state), to the `request` breaker under `<script>`. Past its limit they fail
  with a `circuit_breaking_exception`, as the regex breaker does. Elasticsearch doesn't charge
  scripts to any breaker.
- `index.max_ngram_diff` and `index.max_shingle_diff` go up to 50 (roll's own; Elasticsearch
  and OpenSearch allow up to `Integer.MAX_VALUE`): past it, the settings' usual range error
  (`must be <= 50`), and indices made before the bound are analyzed as if it were 50. An `ngram`
  or `edge_ngram` tokenizer or filter's `max_gram` goes up to 1,000 characters (Elasticsearch has
  no bound; `[max_gram] may be at most [1000] on roll`). One document, its nested children
  included, may add at most 256 MiB to the indexing buffer while its fields are inverted (the
  buffer's real growth: its byte pool, term hashes and postings; multi-fields and `copy_to` targets
  included; `search_index::buffer::MAX_DOC_ANALYSIS_BYTES`; Elasticsearch has only Lucene's
  per-thread RAM limit near 2 GB): the analysis stops there and the document fails with a 400
  `illegal_argument_exception` naming the field that passed it. Documents being inverted at once
  on a node share a budget for it too (a quarter of `--search-memory-mb`, or 1 GiB): past it a
  429 `circuit_breaking_exception`; a refused document's partial postings stay charged until
  its buffer goes. `index.analyze.max_token_count` goes up to 100,000 and
  `index.highlight.max_analyzed_offset` to 10,000,000 (Elasticsearch: `Integer.MAX_VALUE`).
- An analyzer or normalizer of a new index or template, and the one an `_analyze` request brings,
  has at most 1,000 char and token filters. Those inside its `multiplexer` and `condition` filters
  count wherever they are named (at most 100,000 over the analyzers of an index), and these two go
  at most 100 deep into one another. Past it, a 400 `illegal_argument_exception` naming the
  analyzer and the limit (Elasticsearch has none). Indices made before the limit keep their
  analyzers, up to 1,000 deep into one another and 1,000,000 inside others in an index (past that
  the index doesn't open: requests for it say why, and it can be deleted). A clone, split or
  shrink of one, a change of its analysis settings, an index made from an older template and one
  restored from an Elasticsearch snapshot count as new. `_analyze` with `explain` lists at most
  1,000,000 tokens over the tokenizer and all filters.
- An Elasticsearch-flavor cluster holds at most 1,000 open points in time (roll's own;
  Elasticsearch has no limit). The 1,001st fails as OpenSearch 3.9 refuses one past
  `search.max_open_pit_context` (a 429 `rejected_execution_exception`), which
  OpenSearch-flavor clusters now enforce.
- By-query tasks (`wait_for_completion=false`) run in the background on a served cluster, as
  in Elasticsearch: `_tasks` shows their status, `_rethrottle` changes their rate and a cancel
  stops them at once (also mid-throttle or while a remote is slow to answer); their results are
  stored in the `.tasks` system index. Only a cluster embedded without a background handle
  (search-es' own tests) runs them before returning the task id.
- Reindex from remote reads the remote as Elasticsearch 9.5.5 does: a point in time with
  `search_after` from 7.10 on (`_shard_doc` from 7.12), a scroll before that and for OpenSearch
  (whose version numbers read as old Elasticsearch ones), one page in memory at a time, over HTTP
  or HTTPS (the platform's roots plus `reindex.ssl.certificate_authorities`, with
  `reindex.ssl.verification_mode`). A remote must be in `reindex.remote.whitelist`, as in
  Elasticsearch (unset or empty refuses every remote); on roll it's the cluster's own setting
  (README.md, "Migrating into roll"), the node setting otherwise. Differences, because the remote
  is a URL a tenant chose and a node serves many tenants:
  - names resolve to public addresses only, and private literals and `localhost` are refused,
    unless the node sets `roll.reindex.remote.allow_private_hosts` (rolld's
    `--search-reindex-allow-private`); `reindex.remote.blocklist` also holds rolld's own
    endpoints;
  - no redirect is followed (its status comes back as the `status_exception`);
  - each answer is read to at most `roll.reindex.remote.buffer_limit`, 16 MiB rather than the
    REST client's 100 MiB (past it, Elasticsearch's own error), and charged to a node-wide budget
    rather than the request breaker (past it, a 429 `circuit_breaking_exception`); a page's hits
    are scanned, never parsed into a tree; a scroll or point-in-time id is kept up to 4 KiB;
  - addresses the node denies (`roll.egress.deny_addresses` and the names in
    `roll.egress.deny_names`: rolld's own, for every outbound call) are refused, checked on the address each
    connection uses; the lists match the host as the client connects to it (percent-decoded,
    IDNA-mapped); `source.remote.headers` can't set `Host` or a pseudo-header;
  - a page with more hits than the `size` asked for is refused;
  - at most 2 tasks per cluster, 2 per owner and 4 per node run at once, taken in turn (a 429
    `es_rejected_execution_exception` past them), and a task stops after
    `roll.reindex.remote.max_duration` (24h; its `canceled` reason says so);
  - a request's whole exchange is capped at 10 minutes, whatever `socket_timeout` (which bounds
    each read) says; an HTTPS remote's default `connect_timeout` is 5s rather than 1s (it covers
    the TLS handshake too);
  - an error never quotes the remote's answer to a request that carried credentials: the
    `status_exception`'s reason and its `response_exception` cause say the answer isn't shown
    (Elasticsearch puts the body there, `body=…`); status, types and the status line are as
    Elasticsearch's.
  `search-dev --yaml-test-cluster` sets the whitelist to `127.0.0.1:*` and allows private hosts.
- Segment generations in `_segments` / `_cat/segments` number the current segments.
- Remote clusters (`cluster.remote.<alias>.*`) reach another roll search cluster of the same
  owner with API key based security (README.md, "Cross-cluster search"), or the node itself
  (the YAML suites' loopback); roll speaks no transport protocol, so a seed or proxy address
  outside roll is never connected. A remote's `credentials` are set through roll's API, not a
  keystore. Exclusions are Elasticsearch's: `-alias:*` leaves a remote out, `-alias:index`
  excludes `index` there, with its errors for a remote not included before and for excluding
  everything; an alias holding `:` isn't a setting. On a loopback, `_index` in a query, sort or
  aggregation is `alias:index`, as on Elasticsearch's remote shards. A loopback's indices
  are read under the reader's own roles by `_search`, `_search/template`, `_count`, a scroll,
  a point in time (opened over `loop:items`, its searches' hits name `loop:items`),
  `_terms_enum`, `_mvt` and `_graph/explore`, as 9.5.5 reads a remote that is itself: the
  answer is the one the local name gives that reader (a role query, field level security,
  roll's per-index route and a browser or derived key bound it the same; `read_security`'s
  `a_loopback_remote_reads_exactly_as_the_local_request` compares the two answers). One
  thing differs by design, as on 9.5.5: `_index` is `alias:index` on a remote's shard, in
  the request's own query and in an alias's filter alike, so an alias filtered on
  `{"term": {"_index": "items"}}` counts its documents by the local name and none through
  the loopback (`security_remote_loopback.json`). A restriction that reads `_index` (a role
  query, a bounding alias of the per-index route) is the index's own and answers the same
  on both names.
  `_count`, a scroll and a point in time read the loopback's shards as a search does; the
  other three are the local request, authorized as their own action on the local names,
  and cross no link: naming a link beside the loopback (or a pattern matching both) is a
  400 for them, whatever the reader's roles. A linked cluster's own request names no
  further remote, a loopback included, on both dialects and for every API that reads one
  (a 403; the Elasticsearch dialect's `_search` read it under the link's ceiling before).
  Different on purpose: a reader with no privilege on a loopback's index is refused (403), as
  on the local name, where Elasticsearch skips the remote and answers 200 with nothing
  (`skip_unavailable`). `_rank_eval` is authorized on its names as written, as on 9.5.5: a
  request naming a remote, linked or loopback, is a 403 for everyone but a superuser (it
  was a 200), whose request is searched there, its hits rated and listed as unrated by the
  index's own name while each hit shows `alias:index` (roll rated by `alias:index`, so a
  rating never matched). `_field_caps` and `_resolve/index` answer a loopback's indices as
  this cluster's own, named `alias:index` beside the local names (`items,loop:items` lists
  both), a loopback's group authorized as the request's own action on the local names
  where it is resolved, and a wildcard there listing what the reader may see. EQL, SQL and
  ES|QL read through them and through `_search`, so `FROM loop:items` and
  `SELECT … FROM "loop:items"` answer the reader's rows, an EQL event's and ES|QL's
  `_index` are `loop:items`, and a field hidden from the reader is no column
  (`security_remote_loopback.json`). An index the reader may not read is refused
  as the local name is: a 403 from `_field_caps`, `_resolve/index` and EQL (EQL's local
  answer is its `Unknown index` 404), `Unknown index` from SQL and ES|QL. roll's per-index
  route reads no remote name in SQL or ES|QL, a loopback's included (403), as before.
  Searches merge as `ccs_minimize_roundtrips: true` does whatever the parameter says
  (aggregations from each cluster's partially reduced state, so they equal one cluster's; a
  `geo_centroid` may differ in its last digit, as Elasticsearch's does). A scroll over several
  clusters is a set of per-cluster scrolls under one id, paged as one cluster's would be, where
  Elasticsearch scrolls across clusters without minimizing round trips; the pages hold the same
  hits. A remote that fails a later scroll page while it may not be skipped
  (`skip_unavailable: false`) fails that page, and the hits the clusters after it sent for that
  page are lost to the scroll (Elasticsearch fails the shards' parts alike). The documents a
  query names, a terms lookup's, a `percolate`'s stored document and an `indexed_shape`'s,
  are the coordinating cluster's, read there as the request's reader (its document and
  field level security) before any cluster searches, as on 9.5.5: a remote is sent the
  values, and a name that isn't there is a 404 whatever the remote holds (roll sent the
  remote the name, which it resolved against its own indices). On the OpenSearch dialect a
  remote is still sent the query as written. `_search/template` and `_count` cross a link as
  the searches they are, as on 9.5.5 (run on two linked nodes): the remote's part is read
  under the reader's `remote_indices` there, their role query and field security too; a
  reader with none is a 200 with the remote skipped (`_clusters.skipped: 1`, a count of 0
  over 0 shards), never a 403; an index the remote lacks is its part skipped; a count's
  `q`, `min_score` and `terminate_after` go with it. roll answered a template with nothing
  searched there and a count with a 400. `_terms_enum` asks each linked remote for its part
  (the remote authorizes `indices:data/read/xpack/termsenum/list` under the link's key and
  the reader's `remote_indices`, both) and merges the lists in term order, `size`,
  `search_after` and `string` holding across them; as on 9.5.5, a role query there keeps the
  remote's shard out of the request and of `_shards`, a field hidden there leaves the shard
  counted with no term of it, and a reader with no `remote_indices` gets the remote left out
  (no terms over 0 shards, or the local terms alone), not a refusal. So does every remote
  `_terms_enum` can't ask or that refuses its leg (unreachable, or one name of the leg the
  reader may not read there: the remote refuses the leg whole, so the terms of the names it
  may read are missing too): the answer is a 200 with `complete: true` and `failed: 0`
  that says nothing of the remote, whether or not `skip_unavailable` is `false` (measured
  on 9.5.5, where only a search fails on such a remote). An exclusion on a link
  (`far:items*,-far:items`) is the link's own; one of a whole link that nothing before it
  named (`items,-far:*`), or that leaves the request nothing, is 9.5.5's 403 with no index
  named, the superuser's too. A remote that is neither a link nor this cluster (nothing roll can reach) is skipped as a
  search skips it, for `_terms_enum`, a tile and `_graph/explore`: named alone it reads
  nothing (no terms over 0 shards, as on 9.5.5; an empty tile; `_graph/explore`'s 404 for a
  request that names no index), beside the local index it is the local request; one that may not be skipped (`skip_unavailable: false`) refuses the request,
  where 9.5.5's `_terms_enum` leaves it out too. A browser key's five seconds go with each leg. A vector tile
  is a search of its indices, a link's too, so it follows `_search` (it fails on a remote
  that may not be skipped): nothing of the remote is in it for a reader with no privilege
  there. Both were a 403. Beside a loopback each part is read by its own rule
  (`loop:items,far:items`), where #3044 refused the pair; one pattern naming a link and a
  loopback at once (`*:items`) is still refused for these two, and `_graph/explore` crosses
  no link. Not across clusters yet: suggesters.
- ES|QL across clusters (README.md, "Cross-cluster search") differs from Elasticsearch 9.5.5
  where roll plans per cluster rather than sending one physical plan: a field mapped with
  different types on different clusters is unsupported (null) in every cluster's part, where
  Elasticsearch resolves the union type and its conversion functions across clusters;
  `FORK`, subqueries, views, `TS`, `PROMQL` and `SET unmapped_fields` over remote indices read
  the remotes' rows through cross-cluster search on the coordinating cluster (no `_clusters`).
  There, a command Elasticsearch runs with each cluster's own resources (`LOOKUP JOIN`,
  `ENRICH _remote`, `ENRICH` in `_any` mode before any `LIMIT`, `STATS`, `FORK` or
  `ENRICH _coordinator`; inside a `FORK` branch or a subquery too) is refused, with
  Elasticsearch's placement error where it has one; `ENRICH _coordinator`, and `_any` after one
  of those commands, use the local policy, as in Elasticsearch. A quoted `METADATA` name is unresolved as in Elasticsearch, but one holding
  characters Elasticsearch's lexer refuses there (a `|`) is that verification error rather than
  Elasticsearch's lexer error. A command that reads each cluster's own resources (`ENRICH _remote`, `ENRICH` in
  `_any` mode before any `LIMIT`, `STATS` or `ENRICH _coordinator`, `LOOKUP JOIN`) runs in the
  clusters' parts or is refused: Elasticsearch first drops an `INLINE STATS` whose columns
  nothing reads, and then runs such a command after it, where roll refuses it as after one
  that's read (`… can't be executed after [INLINE STATS …]`), runs an `ENRICH` in `_any` mode
  after an `INLINE STATS` with each cluster's policy, where roll refuses it, and drops a `SORT`
  before a `STATS`, where roll refuses an `ENRICH _remote` between them. Elasticsearch also runs
  `SORT | WHERE ... | ENRICH _remote | LIMIT` in each cluster; roll refuses an `ENRICH _remote`
  after a `SORT` whose `LIMIT` a `WHERE` (or another command that isn't `EVAL`, `KEEP`, `DROP`,
  `RENAME` or `ENRICH`) separates it from. A lookup index's field the clusters map with
  different types is a union type, as in Elasticsearch: using it after the `LOOKUP JOIN` is
  Elasticsearch's 400 (`Cannot use field [lab] due to ambiguities ...`) before any part runs.
  An enrich field the clusters' policy indices map with different types is found once the
  parts answer: the commands after the merge can't use it (the same 400, and a `STATS` over it
  in the parts is a 400 too), but the parts' own commands after the `ENRICH` still read it on
  each cluster, where Elasticsearch refuses any use. roll doesn't require the local
  `monitor_enrich` an ENRICH's policy resolution
  needs in Elasticsearch (the remote's is required, as there). A
  remote that can't be reached while it may not be skipped fails the query with roll's own
  `connect_transport_exception` reason (502, as Elasticsearch's status). A policy a remote lacks
  is reported once that remote's part answered (it fails before reading anything), not before
  any part starts, and so is a policy whose enrich fields differ between clusters. `_clusters.details.*._shards` counts each part's indices' primary shards,
  and a remote's `took` is its part's.
- OpenSearch-flavor clusters' `cluster.remote.*` and `_remote/info` follow OpenSearch 3.9
  (`skip_unavailable` defaults to `false`, a seed or proxy address must be `host:port`, no
  `cluster_credentials`). Linked ones search each other as OpenSearch 3.9's do (checked on a
  private 3.9.0 pair; architecture.md, "Cross-cluster search"): the remote authorizes the user
  sent (name, backend roles, security roles, attributes) with its own mappings and roles, and
  refuses one it doesn't map with its own 403 for the whole request, or skips that cluster with
  `skip_unavailable: true`. `_clusters` has `total`, `successful` and `skipped` only. A point in
  time on a remote index is a 400 (`invalid id: [null]`), and SQL and PPL don't reach remotes,
  as there. What differs: the link authenticates with an internal user roll makes on the remote
  (OpenSearch's clusters trust each other's node certificates instead), and that user's role
  bounds what the link reaches, which never includes the remote's dot-prefixed, hidden or system
  indices or data streams (or aliases over them), and runs no inference there. Loopback remotes
  are searched as OpenSearch 3.9 searches them, their index part authorized as local indices:
  `-x:y` is a remote expression of an alias `-x` (OpenSearch has no remote exclusions; an
  expression whose alias matches no remote is a local one there, and
  `no_such_remote_cluster_exception` here, as in Elasticsearch), and
  `_index` in a query, sort or aggregation is `alias:index`. A role's document query sees the
  real index there.
- Aggregations and sorting on keyed flattened sub-fields, `_index_mode` aggregations,
  nested sorts inside `top_hits`, and shard-level aggregation failures as partial results.
- Compound retrievers (`rrf`, `linear`, `pinned`, `rule` and `rescorer` over them) follow
  Elasticsearch's rank-docs final phase, explanations and profiles (a `rule` retriever over a
  compound one applies its rules to the child's rank docs: pins on top, exclusions dropped from
  the hits and the total); the `rrf`/`linear`
  simplified `query`/`fields` form needs inference endpoints for `semantic_text` fields, and
  a `knn` child's explanation reports its search score as the similarity (Elasticsearch
  recomputes it exactly) without its pre-filters.
- Percolation pre-selects candidates by the terms each stored query requires (per-segment
  cache); stored queries without extractable terms (ranges, wildcards, scripts) are always
  verified.
- Highlighting: weighted unified matches, `matched_fields` masks, inner hits of nested-in-
  nested objects. `exists` on fields without doc values or norms reads roll's own field-names
  terms (printed and counted as Elasticsearch's `_field_names` term query).
- Transforms run in the background on the cluster's job scheduler, like Elasticsearch's, and
  keep their schedule in the stored transform: a cluster sleeping with a started transform is
  woken when its next trigger comes due (architecture.md, "Idle cost"). A continuous
  checkpoint recomputes every bucket up to its bound (Elasticsearch recomputes only the
  buckets whose documents changed); `_start` of a continuous transform answers after its
  first checkpoint (or its `timeout`), a batch transform's at once.
- Rollup jobs (`_rollup/job`, deprecated in Elasticsearch but working) also run on the job
  scheduler at their cron times (Quartz syntax, UTC) and keep the next trigger in the stored
  job, so a sleeping cluster is woken for a started one. Each trigger pages a composite
  aggregation from the stored position up to the current interval and writes Elasticsearch's
  rollup documents and ids. The caps APIs and `_rollup_search` read the jobs from the rollup
  index's `_meta`, as Elasticsearch does. `_rollup_search` merges results in JSON: with more
  than one job or live indices in one search, a date histogram's empty buckets are those each
  response filled itself, and a live index's `avg` keeps the rolled average where both have
  one.
- The lifecycles run on the job scheduler too (`xpack/ilm_run.rs`,
  `api/data_stream_lifecycle.rs`). The data stream lifecycle rolls a write index (and a
  failure store's) over with `cluster.lifecycle.default.rollover` (`max_age=auto` from the
  effective retention, as `RolloverConfiguration` derives it) and deletes the backing and
  failure indices whose generation date (`index.lifecycle.origination_date`, else the rollover
  time, else the creation time) is past the effective retention (`data_retention` within
  `data_streams.lifecycle.retention.max`/`.default`; failure stores keep 30 days unless
  configured). It never deletes a write index, and leaves `index.lifecycle.skip`, ILM-preferred,
  still-writable time series and downsampling indices alone. It also gives each other managed
  backing and failure index (a time series one once its end time has passed) the
  `data_streams.lifecycle.target.merge.policy.floor_segment`/`merge_factor` settings and one
  force merge, and runs the `downsampling` rounds: a time series backing index whose round is due
  (`after` counted from its generation date, not before its end time; only rounds coarser than
  an index already downsampled) is write-blocked and downsampled with the last due round to
  `downsample-<interval>-<origin index>`, which takes its place among the backing indices with
  the source's generation date as `index.lifecycle.origination_date`; the source is deleted.
  Elasticsearch keeps the force merge in the index's custom metadata
  (`force_merge_completed_timestamp`, shown by `_cluster/state`); roll keeps it with the
  lifecycle's own state, so `_cluster/state` doesn't show it. Failures go to the error store that
  `_lifecycle/explain` (`error`) and `_lifecycle/stats` print. ILM moves managed indices through hot, warm, cold, frozen and delete as
  `min_age` passes (from the creation date, the rollover date, or
  `index.lifecycle.origination_date`), with Elasticsearch's step names and order (`unfollow`
  and `migrate` injected as it injects them). It runs `rollover` (all conditions, `min_*`
  included, with the `min_docs: 1` and `max_primary_shard_docs` defaults; aliases and data
  streams), `set_priority`, `readonly`, `forcemerge` (`index_codec` too), `allocate`,
  `migrate`, `delete` (a data stream's last index deletes the stream) and `freeze` (a no-op, as
  in Elasticsearch 8 and later), and the actions that make a new index and swap it in for the
  managed one, with Elasticsearch's steps (`xpack/ilm_targets.rs`): `shrink` (to
  `shrink-<4 random>-<index>` through `_shrink`, `allow_write_after_shrink` too), `downsample` (to
  `downsample-<interval>-<origin index>` through `_downsample`) and `searchable_snapshot` (a
  snapshot named `<yyyy.MM.dd>-<index>-<policy>-<random>` in the action's repository, of the index
  or, when it has replicas, of a force merged `fm-clone-<4 random>-<index>`, mounted as
  `restored-<index>`, or `partial-<index>` in the frozen phase). The new index takes the
  execution state (`is-shrunken-index` after a shrink, else the step after the action) and the
  policy, then the source's place among its data stream's backing indices (the source is deleted
  after) or its aliases (without `is_write_index`; shrink and searchable snapshot add one named
  after the source) in the request that deletes the source. Steps that wait on shard allocation,
  colours or data tiers go on at once, as on a single green node; the delete action's
  `cleanup-snapshot` deletes the snapshot a mounted index came from. `_ilm/explain` shows
  `shrink_index_name`, `repository_name`, `snapshot_name` and `force_merge_clone_index_name`.
  `_ilm/explain` prints the execution state (`phase_execution` with the cached
  phase, `step_info`, `failed_step`, retry counts; a missing policy reads as `ERROR`). Failed
  steps are retried on each poll; `_ilm/retry`, `_ilm/move` and `_ilm/stop` (`STOPPING`, then
  `STOPPED`) act on that state. A new managed index is initialized in the state change that
  made it managed. Steps run as the user who last put the policy. `wait_for_snapshot` waits until
  its snapshot lifecycle policy has taken a snapshot including the index since the action began
  (a policy it names must exist when the ILM policy is put). Each run writes the ILM history to
  the hidden `ilm-history-7` data stream (Elasticsearch's template, 90 days of data stream
  lifecycle retention; `indices.lifecycle.history_index_enabled`) where Elasticsearch's runner
  writes it: an item after each step that runs outside a cluster state update, where a row of
  cluster state steps stopped, at each phase change, at each failure and retry that fails again
  (`error_details` without Elasticsearch's stack trace), and when a step deletes the index (its
  state with the step `complete`). Elasticsearch polls
  every `indices.lifecycle.poll_interval` and `data_streams.lifecycle.poll_interval`. roll runs
  time-based work (a phase's `min_age`, a rollover's `max_age`, a retention running out, a time
  series end time) at its due time, and wakes a sleeping cluster for it. It polls at those
  intervals only while a write could meet a size or document condition, or a failure is
  retried, and that poll never wakes a cluster.
- Cross-cluster replication (`xpack/ccr.rs`; [cross-cluster-replication.md](cross-cluster-replication.md)):
  `PUT /<index>/_ccr/follow`, `POST …/_ccr/pause_follow`, `POST …/_ccr/resume_follow`,
  `GET …/_ccr/info`, `GET …/_ccr/stats`, `GET /_ccr/stats` and
  `POST …/_ccr/unfollow`, with Elasticsearch's answers and errors as observed on a 9.5.5 pair
  (security off). A follower index is read-only by its follow record, with Elasticsearch's
  refusals for writes, `PUT _mapping` and alias actions, and shows
  `index.xpack.ccr.following_index`. Differences:
  - `remote_cluster` must be a link to another roll search cluster in the same object store. The
    link's cross-cluster key must have `replication` access to the leader index, and the caller
    must hold `cross_cluster_replication` on it in its `remote_indices` for the remote (a 403
    on the follow otherwise, the same whether or not the index exists; the text is roll's until
    the secured reference runs). A `remote_indices` entry with a `query`, or with a
    `field_security` that hides a field, authorizes no follow (the same 403): a follower is a
    copy of every document and field.
  - The caller's privilege is checked when the follow is made. Afterwards the follower reads
    for as long as the link's key replicates the leader index: removing the caller's
    `remote_indices` privilege later doesn't stop it (pause or unfollow the index, or revoke
    the key).
  - Answers that aren't Elasticsearch's: 503 `has no state a follower can trust yet` on a
    follow whose leader is changing owner; 503 `hasn't finished pausing yet` on an unfollow
    whose pause is still being finished; 400 when the cluster has its most follower indices
    (64). `data_stream_name` is accepted and does nothing.
  - The follower shares its leader's segments and replays its write-ahead log from object
    storage: nothing is copied, and the leader does no work for it. The ten tuning fields are
    validated and echoed by `_ccr/info`, and change nothing.
  - The follower copies the leader's mapping before the operations that need it, its aliases
    (each with `is_write_index: false`) and its parse-time settings (every `index.mapping.*`
    setting, `index.max_ngram_diff`, `index.max_shingle_diff`, as 9.5.5 does), at the look that
    sees them rather than with the next operation read. A resume asks the leader as a follow
    does, so it needs the same remote privileges, and is refused, as on 9.5.5, when the leader
    changed one of those settings while the follower was paused. `forget_follower`, the leader's retention leases
    in `_stats` and auto-follow answer as not implemented.
  - `_ccr/stats` counts reads of the leader's WAL objects, not read requests to a primary:
    `outstanding_read_requests` is 1, the write buffer fields 0, and the leader's checkpoint is
    the highest `seq_no` the follower has seen. Its counters start again when the follower's
    cluster loads.
  - A follower held by an operation it can't apply shows `paused` in `_ccr/info`, with the
    reason as `fatal_exception` (Elasticsearch's field of `_ccr/stats`), until it applies it.
    It can still be paused. Unfollowing it answers 409 `illegal_state_exception` with that
    reason, unless `drop_held_operations=true` (roll's parameter) chooses to drop what it can't
    apply; the answer then counts the dropped operations and names the first 100. A document
    whose last operation was dropped keeps its previous version, or is missing if it was new.
  - A follower index looks at its leader when the leader's owner says it shipped something the
    follower reads, about a second after the write; a look every 1 s to 30 s is the fallback
    when such a message is lost.
  - `index.xpack.ccr.following_index` is a private setting: it can't be set or changed.
  - A `_flush` or force merge on a following index answers 200; while it follows, the index
    commits nothing of its own (its commit points are its leader's segments and its cursor).
- Snapshot lifecycle management (`xpack/slm.rs`) runs on the same scheduler. A policy takes its
  snapshot (its `config`, `metadata.policy` added, named from its date-math `name` plus a random
  suffix) on its Quartz cron schedule in UTC or its interval, as the user who last put it, and
  records `last_success` or `last_failure` (the error as JSON), the failures since the last
  success, its counters (`_slm/stats`, `_xpack/usage`) and a `CREATE` item in the hidden
  `.slm-history-7` data stream (Elasticsearch's template, 90 days of data stream lifecycle
  retention; `slm.history_index_enabled`). Retention runs on `slm.retention_schedule` and on
  `_slm/_execute_retention`, with Elasticsearch's eligibility rules (`expire_after`,
  `min_count`, `max_count`, unsuccessful snapshots first) within `slm.retention_duration`, each
  deletion counted and recorded as a `DELETE` item. `_slm/stop` stops through `STOPPING` while a
  snapshot is being taken; runs missed while stopped are skipped, as Elasticsearch reschedules on
  start. The health report's `slm` indicator reports a stopped SLM and policies that failed
  `slm.health.failed_snapshot_warn_threshold` times in a row. A policy's next run and the next
  retention (only while a policy has a retention) are due times that wake a sleeping cluster.
  Not shown: `in_progress` in `GET _slm/policy` (roll takes the snapshot within the run). On
  roll's fleet policies use the default repository (below) or an `s3` one.
- Repositories: `fs` and `url` under `path.repo` (a node setting; fleet clusters have none),
  `source` over either, and `s3`. Every cluster with object storage also has
  `found-snapshots`, an `s3` repository with client `roll` kept in the cluster's own storage,
  as Elastic Cloud registers its own; changing or unregistering it answers 400
  `illegal_argument_exception` (wildcard deletes pass over it), and no other repository may use
  client `roll`. An `s3` repository takes `bucket`, `base_path`, `endpoint`, `protocol`,
  `region`, `path_style_access` and `readonly` as Elasticsearch's client and repository settings
  do, and its credentials (`access_key`, `secret_key`, `session_token`) as repository settings,
  since a roll cluster has no keystore: they are sealed and never shown back, where
  Elasticsearch prints repository settings as given. `PUT` with `verify` (the default) and
  `_verify` write, read and delete a test object before answering (500
  `repository_verification_exception` when the bucket can't be reached; the repository stays
  registered, as on Elasticsearch). Its layout is roll's own
  (`<base_path>/roll/`), so Elasticsearch can't read roll's snapshots (roll reads Elasticsearch's:
  below). Someone else's repository under that prefix (an `index.latest` that isn't a decimal
  generation; without one, `snap-` or `meta-` blobs at its root, an `index-0`, a newest
  `index-N` that isn't roll's gzip, or anything under `indices/` roll doesn't name so, finished
  or still being uploaded (an S3 upload in parts, an Azure blob with uncommitted blocks; GCS
  can't list resumable uploads in progress, so Elasticsearch's first blob still going up there
  isn't seen), such as the shard files of Elasticsearch's first snapshot before it's finalized;
  the scan stops at the first such key, or after 10,000 of roll's own) is never
  read or written: `PUT` with `verify` refuses to register the repository, and reads,
  snapshots, `_verify`, `_analyze` and `_cleanup` answer 500 `repository_exception` (so does
  listing snapshots across repositories that include it, as Elasticsearch fails such a
  listing; the OpenSearch dialect lists one repository named exactly, as OpenSearch does, so
  `_all`, a list or a pattern is 404 `repository_missing_exception`). Writing `index-N` commits
  a snapshot: when `index.latest` can't be moved after it, the snapshot stays (readers find it
  past `index.latest`, or from the newest `index-N` listed when the generation it names is
  gone) and the request answers with a warning, as Elasticsearch only logs it; once
  `index.latest` lags 8 generations, the next commit first moves it to the newest generation,
  and when that fails too nothing more is committed until it moves.
  `index.latest` is only ever replaced at the version roll read: another roll writer's written
  meanwhile is moved on from (or, when it's already past, built on this snapshot), and someone
  else's takes roll's `index-N` back out (a delete conditional on what roll wrote) and fails it
  instead of being overwritten. A snapshot that fails deletes its own shard files once the
  repository data shows it isn't there; its chunks, named by segment and so possibly uploaded
  by a snapshot taken at the same time, are left to `_cleanup`, which keeps every generation
  readers may start from. Elasticsearch drops a shard's unreferenced blobs on its next snapshot
  of that shard; roll doesn't, because a snapshot running elsewhere (on another node, or a
  cluster writing the same bucket) records the chunks it uses only when it commits, so a commit
  can't tell another snapshot's chunks from leftovers. As on Elasticsearch, deleting snapshots
  waits for the snapshots running in the repository, which may reuse what it would delete, and
  a snapshot starting while a deletion or `_cleanup` runs there waits for it to end (a running
  snapshot makes `_cleanup` refuse), so it never takes a removed snapshot as its base;
  `_cleanup` deletes what no snapshot references, and only objects of the names roll writes
  (`index-N` from 1, `tests-<uuid>`, its shard files and chunks under `indices/`; nothing when
  the bucket holds no repository data), and aborts only its own dangling uploads,
  `_verify_integrity` checks every shard
  snapshot is in the bucket. Not supported: `chunk_size`, `server_side_encryption`,
  `canned_acl`, `storage_class` (accepted, not applied), throttling of bucket traffic, `gcs` and
  `azure`.
- Restoring snapshots Elasticsearch wrote (`api/snapshots/elastic.rs`, `elastic_restore.rs`,
  the Lucene readers in `search-lucene`). Register the location Elasticsearch snapshots to (an
  `fs` directory under `path.repo`, or the `s3`, `gcs` or `azure` bucket and `base_path`, with
  read credentials) and run Elasticsearch's own `POST _snapshot/{repo}/{snapshot}/_restore`; no
  network route to the old cluster is needed (reindex from remote is the live path). A
  repository whose base path holds Elasticsearch's `index.latest` is Elasticsearch's, unless roll
  keeps snapshots there (snapshots recorded for the location, or a bucket's `roll/`), which stay
  roll's whatever someone puts beside them. Whose it is is decided each time it's read: a
  location whose `index.latest` is gone (wiped to be reused) is roll's again, and the snapshots
  listed from it go:
  - **Listing** (`GET _snapshot/{repo}/_all`, `_cat/snapshots`) answers from its `index-N` and
    each snapshot's `SnapshotInfo` (`snap-<uuid>.dat`): names, uuids, states, indices, data
    streams, times, shard counts, metadata. `_status` reports one small file per shard (the
    shard snapshots aren't read for it).
  - **Read only, whatever the registration says**: creating, deleting or cloning snapshots,
    `_cleanup`, `_analyze` and `_verify_integrity` are refused, `PUT` with `verify` and `_verify`
    read it without writing a test object. Nothing is ever written where Elasticsearch keeps its
    snapshots.
  - **Restoring** indexes every live document again from `_source`, with its `_id` (decoded from
    Elasticsearch's Lucene encoding), routing, `_seq_no`, `_version` and `_primary_term` (their
    doc values), as a task (`cluster:admin/snapshot/restore`), one shard after another;
    `_recovery` and `_cat/recovery` show each shard's files and bytes as they're read (type
    `SNAPSHOT`, stage `INDEX` then `DONE`). `indices`, `ignore_unavailable`, `rename_pattern` and
    `rename_replacement`, `include_aliases`, `partial`, `index_settings` and
    `ignore_index_settings` apply as on Elasticsearch: Elasticsearch's own private settings are
    taken there (only creation refuses them), roll's own (`index.roll.*`) aren't, and
    `RestoreService`'s unmodifiable settings answer its 500 (`cannot modify setting`, and
    `cannot remove setting` for those and `index.number_of_replicas` in
    `ignore_index_settings`); a null pattern in `index_settings` removes nothing. A mount's own
    settings win over any spelling of them in its `index_settings`. `include_global_state` restores the
    snapshot's component and index templates, legacy templates, ingest pipelines and lifecycle
    policies one by one through the APIs that set them (as the requester; those Elasticsearch
    manages itself, `_meta.managed`, and dot-names are left out); what roll refuses is reported
    in a `Warning` header and the rest goes on.
  - **Formats**: segments Lucene 9 and 10 wrote (Elasticsearch 8.0 to 9.x; checked against
    8.19.7 and 9.5.5): segment infos, compound files, `Lucene94FieldInfos` (and Lucene 9.0 to
    9.3's `Lucene90FieldInfos`), stored fields in
    LZ4 (`index.codec: default`), DEFLATE (`best_compression` before 8.14) and Elasticsearch's
    zstd (`best_compression` since 8.14), live docs, `Lucene90` numeric doc values for soft
    deletes and sequence numbers, `Lucene99` flat vectors. Shard snapshots' files in parts
    (`chunk_size`), small files kept inside the shard snapshot, metadata compressed or not.
  - **Refused, per index, with the reason** (`partial: true` restores the others; without it
    nothing is restored): no stored `_source` (`_source.enabled: false`, synthetic `_source`,
    `index.mode` `logsdb` or `time_series` unless they store it), a `sparse_vector` or
    `rank_vectors` field Elasticsearch 9 may have left out of `_source`, dense vectors left out
    of `_source` inside nested objects, an index roll's index creation refuses (its mapping or a
    setting; the error names it). Refused for the whole shard: segments Lucene 8 or older wrote
    (Elasticsearch 7.x indices never merged since, named as such), doc values for soft deletes in a format other than `Lucene90`, any file whose
    checksum doesn't match.
  - **What differs**: `_source` is the one Elasticsearch stored, byte for byte, except that the
    dense vectors Elasticsearch 9 leaves out of it (`index.mapping.exclude_source_vectors`) are
    read from the vector files and appended (shortest `float` text, as Elasticsearch prints
    them; cosine vectors, which Elasticsearch keeps normalized, multiplied back by the magnitude
    it keeps in `<field>._magnitude`); fields `_source.excludes` left out don't come back (the restore warns). Sequence
    numbers, versions and primary terms are Elasticsearch's, so the next write of a document
    gets the next version; `index.uuid`, `index.creation_date` and `index.version.created` are
    the restoring cluster's, and the settings Elasticsearch set for its cluster (allocation,
    blocks, lifecycle, `index.store.*`, the made-by-the-cluster ones) are dropped with a warning,
    as the migration from a live cluster drops them; `index.mapping.exclude_source_vectors` is set
    explicitly to what the index had. Data streams restore as their backing indices (the data
    stream itself isn't recreated), and feature states aren't restored. At most one such restore
    runs per cluster (a second answers 503 `concurrent_snapshot_execution_exception`) and two per
    node; a restore is a full reindex, at roll's indexing rate (docs/search/README.md, "Next").
  - **Hostile input**: everything is read as a tenant's bytes. No allocation is sized from a count
    or length in a file (counts are bounded by the bytes present, lengths checked before
    anything is copied), every CodecUtil checksum is checked (large files as they stream), a
    stored fields chunk may not decompress past `http.max_content_length` plus 1 MiB nor have
    more than 64 compressed blocks a piece, metadata blobs are capped before (64 MiB) and after
    (256 MiB) inflating, SMILE nesting at 100 levels and its numbers at 1,000 digits (Jackson's
    limit), doc values and vector ordinals must name documents of the segment in order, sequence
    numbers must be in `[0, 2^62)` and primary terms and versions at least 1, and what is read
    (metadata as read, inflated and parsed; the doc values and vector ordinals kept per segment,
    at most 512 MiB; read windows; every document from when it is read until it is indexed) is
    charged to the `request` breaker. A repository's `index-N` is parsed once per generation. Blob
    names that become keys or paths are checked. Reads pay `max_restore_bytes_per_sec` and
    `indices.recovery.max_bytes_per_sec`; the task obeys cancellation between documents.
  - **On the fleet**, the restore runs on the cluster's owner and its writes are logged and fenced
    like any write; each index's recovery source records the restore, and an owner that opens a
    cluster with one still running restores those indices again from the start (the documents
    already there are written again under the same ids; one deleted on roll meanwhile comes back
    once its tombstone is gone), or records why it can't; a task that stops on a panic marks its
    indices failed. The old owner's task isn't stopped; its writes fail the write-ahead log's
    ownership check like every write of a node that lost the cluster.
- Searchable snapshots mount through the snapshot restore API, so a mounted index holds its own
  copy of the snapshot's documents (as `full_copy` does), not one that reads the snapshot's
  segments: roll's snapshots already share segments with the index they were taken of, but a
  restore indexes the documents again. This is how far roll goes for ILM's `searchable_snapshot`
  too: it runs the whole action as Elasticsearch does (snapshot, mount, swap, delete the source),
  so clients see what they see there (`index.store.type: snapshot`, the `index.store.snapshot.*`
  settings, read-only, `_searchable_snapshots/stats`, the snapshot in the repository), and the
  mounted index costs one restore, not a cheaper tier. Every roll cluster's data already lives in
  object storage behind a local cache, which is what Elasticsearch's frozen tier buys, so a
  zero-copy mount would save the restore only. Elasticsearch gates searchable snapshots behind an
  enterprise licence; roll's licence is always `enterprise`, so the action never fails for it.
  Mounted indices keep the
  repository from being unregistered or moved (409 `repository_conflict_exception`). The
  statistics list the mounted shards' files by Lucene extension with their sizes but no blob
  cache traffic (roll reads no blobs through a cache), the shared cache reports its configured
  size and regions, and a frozen (`shared_cache`) index's files count in `_stats` file sizes
  only with `include_unloaded_segments`. `_snapshot/<repo>/_verify_integrity` checks every
  shard each snapshot records still has its durable copy; `_analyze` (the repository test kit)
  validates and plans as Elasticsearch does, and times out when the repository's
  `max_snapshot_bytes_per_sec`/`max_restore_bytes_per_sec` couldn't move the data within
  `timeout`; it doesn't exercise a blob store: roll's own repositories keep snapshot contents
  in the cluster's storage, and an `s3` repository's bucket isn't touched by it (`_verify` is).
- x-pack (`crates/search-es/src/xpack/`): security (native realm, API keys, tokens, the `jwt`
  realm configured per cluster through `_roll/security/realm` (sso.md), role mappings with
  Elasticsearch's rules and templates, privileges, request authorization), ES|QL, SQL, EQL, enrich, transforms, async
  search, ILM, search applications, query rules, connectors, graph, terms enum, text structure
  and watcher run for real (roll runs the syncs of Elastic-managed `postgresql` and `s3`
  connectors, on demand and on their schedules, as Elastic Cloud runs native connectors:
  architecture.md "Connectors"; self-managed connectors are left to the tenant's connector
  service; watches fire on the cluster's job scheduler and wake a sleeping
  cluster; `http` inputs, webhooks and Slack, PagerDuty and email actions reach public addresses
  only, the accounts' secrets as sealed secure settings (above); Jira actions are simulated but
  never sent); ML jobs/datafeeds/trained models, logstash pipelines, searchable
  snapshots, migration, SSL certificates and streams keep their stored objects, validation,
  state transitions and stats shapes as Elasticsearch reports them, without the native
  processes behind them. ES|QL: ~110 scalar functions with Elasticsearch's arity/type errors and
  evaluation warnings; `FROM ROW SHOW WHERE EVAL STATS (… WHERE, BY BUCKET) INLINE STATS SORT
  LIMIT KEEP DROP RENAME MV_EXPAND DISSECT GROK ENRICH LOOKUP JOIN SAMPLE`, `SET` query settings
  (`unmapped_fields` nullify/load, `time_zone` with zoned date functions and output,
  `column_metadata`) and the body `settings`, `METADATA _source`, constant folding of function
  and aggregation parameters, spatial types (`geo_point`, `cartesian_point`, `geo_shape`,
  `cartesian_shape` as Elasticsearch's WKT, `TO_GEOPOINT` and its siblings, `ST_X`/`ST_Y` on
  the index's quantized coordinates, `ST_GEOMETRYTYPE`, `ST_DIMENSION`, `ST_ISEMPTY`, a WKT
  reader with Elasticsearch's grammar, coordinate checks and per-value warnings, `geo_match`
  `ENRICH` on any shape with `INTERSECTS` semantics), union types (fields typed differently per index are
  `unsupported` with `original_types`/`suggested_cast` until a conversion function or `::` cast
  that takes every type resolves them) and an emulated `profile` (Elasticsearch's drivers and
  phases with roll's counts, two-phase aggregation, projection and limit operators, plans).
  `COUNT_DISTINCT` is Elasticsearch's HyperLogLog++ (same hashes, so the same estimates and
  fixed memory), doubles group and dedupe by their bits like Elasticsearch's block hashes
  (`-0.0` and `0.0` apart, but `-0.0 == 0.0`). `PERCENTILE`/`MEDIAN`/`MEDIAN_ABSOLUTE_DEVIATION` use
  Elasticsearch's hybrid t-digest (compression 1000), `STD_DEV`/`VARIANCE` Welford's algorithm,
  `VALUES` first-appearance order. `FROM` reads doc values straight from the shards
  (`esql/columnar.rs`; text and fields without doc values come from the stored `_source`, text
  through its keyword multi-field or own doc values as Elasticsearch loads it); `SORT | LIMIT`
  over source fields selects the top `n` documents from the sort columns alone and reads only
  those whole (Elasticsearch's Lucene top-n pushdown), and `STATS` groups hash values in place.
  On a 50k-document index (release build, same machine) every benchmark query is at or below
  Elasticsearch 9.5.5: `STATS` 9–30 ms against 18–40 ms, `SORT n DESC | LIMIT 10` 7 ms against
  19 ms, `EVAL` + `STATS BY` 21 ms against 23 ms, a filtered `STATS` 2–12 ms against 17–20 ms.
  `TS` computes bucketed `rate`/`increase` across adjacent buckets (Elasticsearch's
  interpolation, PromQL's extrapolation at the edges) and reads grouping keys per series;
  `PROMQL` (`esql/promql.rs`) is its translation to `TS` for aggregations over a range function
  whose range is the step, or over an instant selector, with label matchers and parameters.
  `LOOKUP JOIN ... ON <expression>` keys the lookup rows on the condition's equalities between
  left and lookup fields and checks the rest per row (several matches keep the lookup index's
  order, which Elasticsearch doesn't define).
  `TOP_SNIPPETS` cuts the text into sentence chunks of `num_words` (default 300) and returns the
  `num_snippets` (default 5) that score best for the query's words (BM25 over the chunks, words
  lowercased; Elasticsearch scores with the field's analyzer). `CATEGORIZE` groups messages by
  their words without digits, printed as Elasticsearch's category regex (`.*?Connected.+?to.*?`);
  Elasticsearch also merges similar categories (its ML categorizer), roll doesn't.
  `SET approximation` computes exactly and says so: each approximable aggregate (`COUNT`, `SUM`,
  `AVG`, `MEDIAN`, `PERCENTILE`) of the last `STATS` gets `_approximation_confidence_interval(x)`
  (`[x, x]`) and `_approximation_certified(x)` (`true`) with their `_meta`. `LIMIT n BY keys`
  keeps the first `n` rows of each key. `METRICS_INFO` and `TS_INFO` after `TS` list the
metric fields the client's field caps show (field level security hides the others): per data
stream and metric its unit (`meta.unit`), metric and field type and the dimension fields,
`TS_INFO` once per time series holding it, with its `dimensions` as a JSON object. `unsigned_long` values above `i64::MAX` keep their
  value (sorting, grouping, output; arithmetic on them answers `null`).
  Not yet: PromQL ranges other than the step, binary operators and unaggregated expressions,
  `CHANGE_POINT`, `COMPLETION`/`RERANK`, `EXPLAIN`, other `ST_*` functions
  (distance, relations, centroid/extent aggregations). roll claims the ES|QL capabilities whose tests pass; of the 619 tests of the `esql`
  extended suite (run with Elasticsearch's `is_partial` check, `--esql-not-partial`), 549 pass
  on Elasticsearch 9.5.5 and 549 on roll (all of Elasticsearch's). `_terms_enum` reads
  the segments' term dictionaries (keyword, version, flattened subfields; ip from its doc
  values dictionary), so `search_after` reaches any term.
  Differential fixtures against Elasticsearch 9.5.5:
  `crates/search-es/tests/fixtures/xpack/` (`xpack_fixtures.rs`).
