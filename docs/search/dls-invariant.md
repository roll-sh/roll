# The document level security invariant

Document level security hides documents from a reader: a role's `query`, an API key's, or the
filter of an alias that bounds the reader ([compatibility.md](compatibility.md) says where roll
differs from Elasticsearch). This note is the one rule that keeps a restriction meaning what
its author wrote, where it is enforced, and how it stays complete.

## The invariant

**What a restriction on an index can read is changed only by a caller that reads every
document of the index.**

A restriction's meaning is fixed by its role or key and by the index as its operators made
it. Nothing a caller under a document restriction on that index does (a request, a write, a
job it started) changes what any restriction on the index matches.

Two words in it:

- **The operator** of an index is any caller under no document restriction on it: the
  cluster's owner, a superuser, a role with no `query` there. Field level security alone
  isn't a document restriction.
- **A caller under a restriction** reads the index by a role entry with a `query`, or only
  through filtered aliases. It is asked by every read a restriction applies to (search, get,
  multi get, term vectors, explain), so a role split across entries counts
  ([compatibility.md](compatibility.md), "Role entries on one index").

Documents are not part of it. A writer with `index` writes documents that match its
restriction or don't; that is what the privilege is for. The invariant is about the predicate,
not the data it is applied to.

### The one exception: a document adds fields

A document with a field the index doesn't map gets the field mapped, where the operator's
mapping says documents may (`dynamic`, its dynamic templates). A writer under a restriction
may do that, and only that:

- everything that was mapped is mapped the same after: each field with its parameters,
  multi-fields and `copy_to`, each field alias, each object's own parameters, each runtime
  field, the dynamic templates and the rest of the mapping;
- no new field copies into one that was mapped;
- every name that read a field reads the same field. A pass-through leaf of a higher priority
  doesn't take a bare name, and no runtime field takes a name an indexed field answered to.

So the first writer to send a field decides its type by the value it sends, within the
operator's dynamic rules. That is weaker than the sentence at the top, and it is there
because Elasticsearch's own pattern for a shared index depends on it: a `set_security_user`
pipeline stamps each document with its writer, the role's query reads the stamped field, and
the readers' first documents map the index (its `platinum` suite tests exactly this). An
operator who wants none of it maps the fields a restriction names, or sets `dynamic: false`
or `strict`.

It is given to one update only (`invariant::document_adds_fields`, around the merge of a
document's dynamic mapping in `write.rs`), and the check still runs on the result. A write
path that forgot to say so is refused, never let through.

### What keeps the exception from widening a restriction: it fails closed

Picking a field's type is enough to change what a restriction matches, if the restriction
is read the way Elasticsearch reads it. Review 1 of #2796 ran four shapes; in each a
restricted writer sent one document first and a reader under the same restriction then read
a document it was to be kept from, on roll and on Elasticsearch 9.5.5 alike:

| | The restriction | The writer's first document | What happened |
| --- | --- | --- | --- |
| A | `range level lte 5` | `"level": "1"`, so `level` is `text` | the range compared strings, and `"10" <= "5"`. **Open** for a bound written as a string (`lte "5"`), in `query_string` or in `kql` |
| B | `range publish_at lte now` | `"publish_at": "tbd"`, so `text` | the same, with a date. **Open** for an absolute date (`lte "2025-01-01"`) |
| C | `must_not exists classified`, `ignore_malformed` on | `"classified": 1`, so `long` | a later `"top-secret"` was dropped as malformed, so the field didn't exist |
| D | `must_not term flag yes`, a field limit that ignores what is past it | twenty other fields, filling the limit | `flag` was never mapped, and a negated clause on an unmapped field matches everything |

So a restriction is built to fail closed where its field can't be read as written
(`QueryCtx::restriction_filter`, the one place every restriction is built: searches, gets, a
k-NN pre-filter). The whole filter matches nothing, whatever clause the field is under:

- **an unmapped field** (D): a name the index doesn't map, or a pattern that reaches no
  field. Not unmapped: a metadata field, an object's path, a runtime field. On Elasticsearch
  a negated clause on an unmapped field matches every document. This is the visible
  difference: a role with `must_not` on an optional field reads nothing of an index that
  doesn't map the field, where it read everything ([compatibility.md](compatibility.md));
- **a `range` whose bound is a number or date math, on a string field** (A, B);
- and **`exists` counts a value the mapping dropped** (C): the field's name in `_ignored`
  (malformed, longer than `ignore_above`).

**Shapes A and B are open** (review 2 of #2796): the range rule sees a bound that is a JSON
number or `now`, and nothing else that reads as a number or a date. A bound written as a
string, a templated bound, and a range inside `query_string` or `kql` still compare as text
on a field the writer made `text`. Also open, of the same root: a value the writer's type
can't parse is an error (400, the reader reads nothing) for `term`, `match`, `range` and
their like, but not for `query_string`, `kql` or a `lenient` query, which read on; and a
`dynamic: runtime` index lets the first document pick a runtime field's type. The fix for
the root is its own change: a field a restriction names doesn't get its type from a
restricted writer. Until it lands, an operator maps the fields a restriction names.

## What a restriction reads

A restriction is a predicate over documents, and what it matches follows from more than its
text. Everything below is index metadata, and together it is the **fingerprint** of an index:

| What | Why a restriction reads it |
| --- | --- |
| The index's mapping, all of it | Each name in a query resolves to a field (its own path, a field alias, a pass-through leaf's bare name by priority, a runtime field). Each field decides what it indexes of a value (`ignore_above`, a normalizer, `null_value`, `copy_to`), how a query on it analyzes its text (`search_analyzer`), and how values compare (a `range` on a `keyword` isn't one on a `long`). Dynamic templates and `dynamic` decide how the next unmapped field is mapped. |
| The index's settings, except the ones listed as inert | Analysis (`index.analysis.*`), the default fields and leniency of free-text queries (`index.query.*`), limits a query is built under, `index.mapping.*`, the index mode and sort, the default and final pipelines, and the lifecycle policy (`index.lifecycle.*`, or the ISM policy attached to the index): its steps roll the index over, shrink it or downsample it. |
| The index's aliases: filter, routing, hidden | A filtered alias bounds a reader that reaches the index only through it, and a role entry may name the alias. |
| Whether it is a system index, and which data stream it is in | Both decide which role entries reach the index. |
| Its data stream's own mappings, settings and lifecycle, and the stream's aliases with their filters | Every later backing index takes the mappings and settings, and the cluster runs the lifecycle (retention, downsampling) on the stream's indices. |
| Index, component and legacy templates | The next index is made from them. A component template has no pattern, and a pattern is matched against names not made yet, so all of them count for every index. |
| Ingest pipelines | A pipeline rewrites the fields of every document of an index that names it, now or through a template. |
| Stored scripts | A restriction's `script` query, a runtime field's or a pipeline's script may be one. |
| Synonym sets | They are part of the search analyzers that name them, and change without a mapping change. |
| Cluster settings | What a query may do (`search.allow_expensive_queries`), how indices are made, which scripts run. |
| Every x-pack record but the ones listed as inert | A `semantic` query embeds with an inference endpoint, a `rule` query reads a ruleset, a pipeline's processors read GeoIP databases, enrich policies and the tables built from them, trained models and their aliases, OpenSearch's ML models and connectors. An ISM policy is run by the cluster, with the cluster's rights, on every index it matches. |

The rule for the list is deny by default. The fingerprint is everything in the cluster state
except what is named as inert, so something added later is read until someone says it isn't:

- **State fields.** `Metadata`, `IndexMeta`, `DataStream` and `AliasMeta` are destructured with
  no `..` in `xpack/security/invariant.rs`. A field added to one doesn't compile until it is
  put on one side.
- **Index settings.** `INERT_SETTINGS` lists what no restriction reads: shard and replica
  counts, allocation, refresh, translog, merge, blocks, slow logs, and what the system
  stamps on an index it makes. Any other setting, a new one included, is in the fingerprint.
- **x-pack records.** `INERT_FAMILIES` lists the families no query and no document's indexing
  reads: security objects, jobs and their state (a job that changes an index does so as its
  owner, by the chain below), what only a request's own query reads. Any other family, a new
  one included, is in the fingerprint of every index: a caller with a role query changes
  none. A family is a string, so nothing fails to compile when one is added; it is refused
  for such callers until someone lists it.

Which fields a restriction names isn't asked. A script, a runtime field's script, a field
pattern and `query_string`'s text reach fields the query's JSON doesn't spell, and roles, API
keys, their owners' roles and alias filters would all have to be read to know. So no caller
under a restriction changes any of it, whatever its own query says.

## One enforcement point

Every change of index metadata is a new cluster state, and the cluster state has one writer:
`Cluster::update` (`crates/search-es/src/cluster.rs`). The check is there
(`xpack::security::invariant::check`), after the caller's change is applied to a copy of the
state and before the copy is saved:

1. `Moves::between(prev, next)` lists what moved of the fingerprint: per index, and for every
   index at once (templates, pipelines, scripts, synonyms, cluster settings, x-pack records).
2. If something moved for an index and a caller in the request's chain is under a document
   restriction on it, the update is refused (403) and nothing is saved. What moved for every
   index at once is refused for a caller with a role query on any index.

It runs under the update's lock, on the state about to be committed. There is no gap between
the check and the commit for another change to slip into, and no route to forget: a write
whose document needs a new field, a mapping or settings update, a create, a rollover, a
resize, a restore, a template, an alias, a pipeline all end in the same call.

**A new index** has no state before to compare with. It is compared with the index the state
before alone makes under its name: its templates', with nothing a request said (a data
stream's index: its stream's template and the stream). A restricted caller makes an index
exactly as its templates do, and chooses only what is inert (shards, replicas). A rollover's
new index may carry an alias the state before already has, read the same.

- **Who is asked about a new index.** A caller bounded by a filtered alias has no bound on
  a name that isn't in the state yet. So an index made with an alias the state before has
  (a rollover's) is reached as the indices that held the alias are, and the bounded caller
  rolls over to what the templates make.
- **A new data stream** is compared the same way, with the stream its template alone makes:
  a template's lifecycle is the stream's from the start.
- **An index that takes over from another** (a rollover's, a data stream's next index) is
  compared with the one it takes over from as well. Its caller may name it, and the name
  picks the templates, so the templates must make both names alike. And what the old index
  has beyond its templates (a field put on it by hand or mapped by a document, a setting
  set on it) must be in the new one, which it never is: the next index is the templates'
  alone. So a caller under a restriction rolls over only an index its templates still make
  as it is, by its own request, by asking a stream to roll over at its next write, or by a
  lifecycle policy it owns. An operator who wants a restricted field to last maps it in the
  template.
- **A deleted index.** The next index under its name is made from the templates, and its
  first documents map it again. So a caller under a restriction deletes an index only when
  the templates alone make it again as it was (one it made bare, say). The same for an
  index that goes with its data stream: a mapping put on a stream reaches its indices and
  never its template. An index that goes while its stream stays (retention) is made again
  by nobody.
- **Where an index's lifecycle stands.** A policy's next steps run as its owner, or (ISM) as
  the cluster, so whoever moves the step chooses what they do: a move to a delete phase is
  a delete. ILM's step and ISM's policy and `change_policy` of an index are its
  fingerprint: `_ilm/move`, `_ilm/retry` and ISM's `add`, `remove` and `change_policy` are
  refused for a caller under a restriction on the index. The runner's own progress has no
  caller. ILM policies are in the fingerprint of every index, as ISM's are.

**The chain** is everyone a change is made for (`invariant::in_request`, set where a request
is dispatched):

- the request's own principal (the run-as user when it runs as one, an API key with both its
  own descriptors and its owner's roles);
- the principals of the requests it runs inside: a request's internal calls;
- the owner of the job that is running (`internal::as_principal`, `invariant::as_owner`): a
  watch, a transform, a rollup job, a connector's sync, a snapshot policy, an alerting
  monitor and an ILM policy's steps run as the user who stored them, and what they change,
  by a request of their own or straight on the cluster state, is changed for that user;
- carried into a task the request hands work to (`rest::spawn_charged`: a by-query or a
  restore in the background).

A change is refused when any of them is under a restriction on the index. Work with no
caller is the cluster's own: the template registry, data stream lifecycles and OpenSearch's
ISM steps (which is why a stream's lifecycle and the ISM policies are in the fingerprint),
and a job a superuser stored.

## Why the per-route checks kept missing paths

Four pull requests in a row (#2679, #2757, #2767, #2773) closed the routes a review had
found, and each review after found another: a rollover through an alias, a data stream's own
mappings, a template, a write under a pass-through object, a search analyzer, a pipeline.

They were built the wrong way round. Each added a check to a route, for a thing a restriction
was known to read. So the set of protected changes was the product of two lists kept by hand,
the routes and the things, and a hole was any pair nobody had written down. Both lists grow
on their own: a new API, a new mapping parameter, a new setting. The checks also ran before
the change was merged into the state, on the caller's view of it, so each had to reason about
what the merge would do.

The invariant turns both around. It is checked where there is one place instead of many (the
commit), on the result instead of the request, and it lists what is safe to change instead of
what is dangerous.

## The inventory

Every path that changes the cluster state calls `Cluster::update`; there are about 300 call
sites in `crates/search-es` and none elsewhere that changes anything (`search-server` saves
the state unchanged). By what they write:

| What changes | Where (under `crates/search-es/src`) | In the fingerprint | Test row (`tests/dls_invariant.rs`) |
| --- | --- | --- | --- |
| A mapping, by its API | `api/indices.rs` (`put_mapping`) | yes | 12 rows: a new field, a runtime field, a mapped field changed, an analyzer, a multi-field, `copy_to`, a dynamic template, `dynamic`, a field over a pass-through name, a pass-through object, a field alias |
| A mapping, by a write | `write.rs` (the dynamic update, a vector's dimensions, a `semantic_text` model), reached from `api/document.rs`, `api/update.rs`, `api/bulk.rs`, `api/by_query.rs`, reindex, pipelines, `tsds.rs` | yes; the dynamic update may add fields | a name-taking leaf by a document, `_create`, an id of roll's own, a pipeline, an update, an upsert, a scripted update, a bulk item, an update by query (and in the background), a reindex, a data stream; a `constant_keyword`'s value; allowed: a new field that takes no name |
| Settings | `api/indices.rs` (`put_settings`) | all but the inert list | 8 rows refused, 4 allowed |
| A new index | `api/indices.rs` (create), `api/rollover.rs`, `api/resize.rs`, `xpack/migration.rs` (`_create_from`), `api/snapshots*.rs` (restore), `xpack/ccr.rs` (follow), `xpack/downsample`, `xpack/rollup`, `xpack/transform` (a destination), `xpack/enrich.rs`, `branch.rs`, `failure_store.rs` | compared with what its templates alone make | create with mappings, a setting, analysis, an alias; `_create_from`; a clone; a rollover with a body; allowed: a create and a rollover with nothing of their own |
| Aliases | `api/aliases.rs`, create and rollover bodies | filter, routing, hidden | 2 rows, and the create with an alias |
| Data streams | `api/data_streams.rs`, `api/data_stream_lifecycle.rs`, `xpack/streams.rs` | own mappings and settings, membership, aliases | the stream's mappings, an index moved in; allowed: creating one, a rollover |
| Templates | `api/templates.rs` | yes, for every index | index, component, legacy, a delete |
| Pipelines, GeoIP databases | `api/ingest.rs`, `api/geoip.rs` | yes, for every index | a pipeline, a delete |
| Stored scripts | `api/scripts.rs` | yes, for every index | 1 row |
| Synonym sets | `api/synonyms.rs` | yes, for every index | 1 row |
| x-pack records a query or a pipeline reads | `xpack/entsearch/query_rules.rs`, `xpack/inference/`, `xpack/enrich.rs`, `xpack/ml/models.rs`, `opensearch/ml/`, `opensearch/ism.rs`, and any family not listed inert | yes, for every index | a ruleset |
| Cluster settings | `api/cluster.rs` | yes, for every index | 1 row |
| Open, close | `api/indices.rs` | no: a closed index is read by nobody | 2 rows, allowed |
| Delete | `api/indices.rs` | compared with what the templates make again | the operator's index refused; one made bare allowed |
| Lifecycle policies and their steps | `xpack/ilm*.rs`, `xpack/slm.rs`, `opensearch/ism*.rs`, `opensearch/sm.rs`, `api/data_stream_lifecycle.rs` | ILM and ISM policies yes, for every index. The step an index is at (ILM), its ISM policy and `change_policy`, `index.lifecycle.*`, a stream's lifecycle and its `rollover_on_write`: the index's own. SLM policies no | a policy, a move to the delete phase, a lifecycle policy's name, a stream's lifecycle, a lazy rollover |
| Security objects | `xpack/security/` (users, roles, keys, tokens, realms), `xpack/security/opensearch/` | no: they are the restrictions and who holds them, which the security privileges decide | none |
| Other records | `xpack/watcher`, `xpack/transform`, `xpack/ml`, `xpack/entsearch` (connectors, search applications, experiments), `xpack/fleet.rs`, `xpack/logstash.rs`, `xpack/autoscaling.rs`, `xpack/chat`, `xpack/esql` (views, data sources), `opensearch/` (alerting, ML, notifications, search pipelines, relevance), `api/snapshots.rs` (repositories), `api/desired_nodes.rs`, `api/tasks.rs`, `seal.rs`, `query_suggestions.rs` | no | none |

Not driven by a test, though the same check covers them: restore, follow, downsample, rollup,
transform destinations, shrink and split, inference endpoints, GeoIP databases, a data
stream alias.

The rest of `tests/dls_invariant.rs`: an alias-bounded caller's rollover; a data stream's
lifecycle; a role that restricts gets alone; the chain (a job's owner changing the state
itself, a spawned task, an operator's request inside a restricted owner's job); an alias's
routing; a bulk and a by-query on a multi-threaded runtime; and the four shapes above with
the fail-closed rules one by one.

Two tests keep the inventory from going stale without anyone reading it:

- `the_cluster_state_is_committed_in_one_place_behind_the_check`: the state has one writer,
  and the check runs in it before the save.
- `work_a_request_hands_to_another_task_carries_its_callers`: every file that spawns a task
  is listed with what the task is. A request's own work goes through `rest::spawn_charged`,
  which carries the chain.

## What it costs a caller under a restriction

Each of these was possible before and is a 403 now, for a caller that reads the index under a
document restriction. A caller that reads every document does all of it as before.

- **A document whose new field changes more than it adds**: one whose leaf takes a name
  another field answers to (under a pass-through object of a higher priority). The write is
  refused and nothing is indexed; in a bulk, that item. A document that only adds fields is
  written as before.
- The first document into an index whose mapping waits on it: a `constant_keyword` with no
  value, a `dense_vector` with no `dims`, a `semantic_text` field's model settings.
- Any mapping update, any settings update outside the inert list (a lifecycle policy's name
  among them), an index with mappings, settings or aliases of its own, a data stream's
  lifecycle, any template, pipeline, stored script, synonym set, cluster setting, or x-pack
  record outside the inert list (a query ruleset, an enrich policy or its execution, a
  trained model or its alias, an inference endpoint, an ISM policy).
- Deleting an index the templates alone wouldn't make again as it was: most indices outside
  data streams.
- **For readers:** a restriction that names a field an index doesn't map reads nothing of
  that index, under a negation too.
- A job it owns (a watch, a transform, an ILM policy) changes nothing it couldn't: the job's
  step fails with the same 403.

Elasticsearch has no such rule. A role there that holds `manage`, or only `index`, beside its
query changes what the query reads and reads every document.

## What it doesn't cover

- **The operator's own changes.** An operator who remaps a field a restriction reads has
  changed the restriction. That is theirs to do, and [compatibility.md](compatibility.md)
  says which changes switch what a restriction reads.
- **A writer that reads every document.** It still moves a pass-through name with a write, as
  on Elasticsearch. A role's query that must not move names the leaf by its full path.
- **A field a restriction names that nobody has mapped.** The first document that carries it
  maps it, a restricted writer's too (the exception above). Until then the restriction
  matches nothing, and after it the writer chose among the types the restriction's literal
  fits.
- **A remote cluster's mappings.** They are the remote's operators' to change, and the
  remote keeps its own invariant for whoever a linked request runs as. The local check
  doesn't see a remote's state.
- **A superuser who starts or runs a restricted caller's job** makes what the job says: a
  transform a restricted caller stored and a superuser started creates its destination with
  the mappings it deduced. The request is the superuser's.
- **Documents copied out.** Reindex, transforms and enrich execution read under their
  caller's restriction, and a clone is refused. A restore renamed into an index the caller
  reads whole is the snapshot privileges' question.
- **A restricted writer can make a restriction read nothing**, for every reader: by
  filling a field limit so the restriction's field is never mapped, or by picking a type
  its literal can't be read as. That is availability, and it is the price of failing closed.
- **`exists` has stand-ins.** `range gte <the least value>` and `wildcard *` find what
  `exists` finds, and don't count a value the mapping dropped.
- **When the operator's changes become searchable.** `index.refresh_interval` and write
  blocks are inert: a restricted caller with `manage` can delay when a document the
  operator updated to hide stops being found. That is freshness, not the predicate.
- **The clock.** `now` in a role query follows the clock at each request (Elasticsearch
  refuses it; compatibility.md).
- **Roles, keys and role mappings.** Changing one changes a restriction outright. Who may is
  the security privileges' question (`manage_security`, `manage_own_api_key`).
- **Which restriction applies.** The invariant doesn't decide how role entries combine, or
  what a by-query's scan may read; those are `xpack/security/dls.rs`.
- **Documents a restriction's query looks up.** A `terms` lookup, a `percolate` query's
  stored queries, an `indexed_shape`, a `lookup` runtime field and a pipeline's `enrich`
  processor read documents of another index. Whoever may write those documents decides what
  such a restriction matches, and writing documents is not a change of metadata. A role
  whose query looks documents up must not give its readers write on the index it reads.
  The same holds for `_user` metadata in a templated role query.
- **An x-pack family wrongly listed inert.** The list is by hand.
- **A request made for a caller the chain doesn't know.** The chain is built where requests
  are dispatched. Code that changed the state for a user without going through a request, or
  from a task spawned without the chain, would be the cluster's own to the check.
