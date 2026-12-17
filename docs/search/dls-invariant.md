# The document level security invariant

Document level security hides documents from a reader: a role's `query`, an API key's, or the
filter of an alias that bounds the reader ([compatibility.md](compatibility.md) says where roll
differs from Elasticsearch). This note is the one rule that keeps a restriction meaning what
its author wrote, where it is enforced, and how it stays complete.

## The invariant

**What a restriction on an index can read is changed by no caller that reads the index under
a document restriction.**

A restriction's meaning is fixed by its role or key and by the index as its operators made
it. Nothing a caller under a document restriction on that index does (a request, a write, a
job it started) changes what any restriction on the index matches.

Two words in it:

- **The operator** of an index is any caller under no document restriction on it: the
  cluster's owner, a superuser, a role with no `query` there, **and a caller that only
  writes** (a log shipper's key with `index` and no `read`). Field level security alone
  isn't a document restriction. Earlier versions of this note said "a caller that reads
  every document", which a write-only caller doesn't; the rule was never that, and
  "What it doesn't cover" says why a write-only caller is left the operator's.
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
  doesn't take a bare name, and no runtime field takes a name an indexed field answered to;
- **no field a restriction reaching the index names is among them** (the next section).

It is there because Elasticsearch's own pattern for a shared index depends on it: a
`set_security_user` pipeline stamps each document with its writer, the role's query reads the
stamped field, and the readers' first documents map the index (its `platinum` suite tests
exactly this).

It is given to one update only (`invariant::document_adds_fields`, around the merge of a
document's dynamic mapping in `write.rs`), and the check still runs on the result. A write
path that forgot to say so is refused, never let through.

### A field a restriction names gets no type from a writer under a restriction

The first document to carry a field picks its type by the value it sends, and the type decides
what a restriction on the field compares. Two reviews of #2796 ran the shapes; in each a
restricted writer sent one document first and a reader under the same restriction then read a
document it was to be kept from, on roll and on Elasticsearch 9.5.5 alike:

| The restriction | The writer's first document | What happened |
| --- | --- | --- |
| `range level lte 5`, the bound a number, a string, in `query_string` or in `kql` | `"level": "1"`, so `level` is `text` | the range compared strings, and `"10" <= "5"` |
| `range publish_at lte "2025-01-01"` or `lte now` | `"publish_at": "tbd"`, so `text` | the same over the tokens of a date |
| `must_not exists classified`, `ignore_malformed` on | `"classified": 1`, so `long` | a later `"top-secret"` was dropped as malformed, so the field didn't exist |
| `must_not match status secret`, lenient (`query_string` and `kql` always are) | `"status": 1`, so `long` | `secret` isn't a number, and a lenient query forgives that by matching nothing |
| `range level lte 5`, the mapping `dynamic: runtime` | `"level": "1"`, a runtime `keyword` | the runtime field compared strings, and a runtime field refuses no later value |
| `must_not term level secret`, two pass-through objects | `{"res": {"level": "x"}}`, the object of the higher priority | `level` read `res.level` for good, and the operator's `attrs.level` never answered it |
| `must_not exists classified`, an object | `{"classified": {"a": 1}}` and a full field limit | the object had a leaf, and the leaf that mattered was never mapped |

They are one hole: the exception let a writer under a restriction choose the type a
restriction compares against. Patching each comparison (the first fix) left the next spelling
open, so the rule is at the root:

**A field that a restriction reaching the index names doesn't get its type from a caller
under a restriction.** A document of such a caller that would map one is refused (403) and
nothing is indexed; in a bulk, that item. It holds for a field, a runtime field of a
`dynamic: runtime` mapping, a `copy_to` target, a leaf under an object the restriction names,
and a pass-through leaf whose bare name the restriction names.

- **What a restriction names** is read off the query's structure
  (`xpack/security/named.rs`): the field of a `term`, `terms`, `range`, `exists`, `prefix`,
  `wildcard`, `regexp`, `fuzzy` and `match*` clause, a `nested` path, inside `bool`,
  `constant_score`, `dis_max` and `boosting`. The list is closed. **Any other query names
  every field**: `query_string`, `kql`, a script, `multi_match`, a join, and whatever is
  added to the parser later (the match has no default arm, so a new kind doesn't compile
  until it is placed). Under such a restriction a restricted writer maps no field at all.
  A role query's template is read as text, never rendered: each variable is replaced by a
  mark, and a template with a section, with a variable outside a string (a clause of the
  user's, `{{{_user.metadata.f}}}`) or with one in a field's name names every field. So does
  a restriction that names a runtime field with a script, a field under it or a pattern that
  reaches it: the script reads fields its name doesn't spell (`doc['visibility.keyword']`).
- **What a name reaches** is compared before and after, on the field tables a query resolves
  names with: the field the name reads (its own path, a field alias, a pass-through leaf's
  bare name, a `flattened` key), and every field, alias, object and runtime field under it
  or that it matches as a pattern. Any difference is the writer mapping what the restriction
  names.
- **Which restrictions reach an index**: every role's query (native and file roles) and
  OpenSearch Security's `dls`, whose index names match the index, its data stream or an
  alias of either; the filters of its aliases; whatever restricts the request's own
  callers; and an API key's descriptors **where the key reads**. A key's descriptors are cut
  down to its owner's rights when it reads, so they count on an index only when the key is
  live (not invalidated, not expired) and its owner's roles read that index; a cross-cluster
  key counts by its `access` alone. Otherwise anyone who may make a key (a descriptor of
  `*` with a `query_string`) would stop every restricted writer of the cluster from mapping
  a field. A writer is refused for another reader's restriction as for its own. The roles'
  and keys' records are read once for each state of them, not once a write, and a record
  once for as long as it stays the same (`named::Sources`): a role put or a key made reads
  that record again, and every other record keeps what was read from it (the sources read
  before are freed on another thread: they are the last holder of the families they were
  read from). A record is the
  same when it compares equal to the one its sources were read from, so a put, an update, a
  delete, an invalidation and a restored state each read what they changed; expiry is
  asked of the clock at every check. The lists of index names the records hold are kept
  once each and matched once a check; one no record holds any more is emptied and its
  number given to the next, so a role or a key put again and again leaves nothing behind.
- **The one field a restricted writer's document maps.** A name every restriction uses only
  as a string of a `term` or `terms` is mapped **as the index's own dynamic rules map that
  string**: what an operator's first document carrying the restriction's value would have
  made (`invariant::typed_by_its_literals`). By default that is `text` with a `keyword`
  sub-field, as on Elasticsearch; where a dynamic template matches, the template's mapping
  (a `keyword` with a normalizer, say); where the string is a date and the index detects
  dates, a `date`. The document's own value decides nothing, so the field is the same
  whoever writes first, and a value the type refuses fails its own document (400). The
  document is refused instead when the restrictions' strings map differently (`"x"` and
  `"2026-01-01"`), when the mapping the index makes copies its values elsewhere, when the
  restriction names a sub-field (`owner.keyword`, which only `owner`'s own mapping makes),
  **on an index with a pass-through object the field is under none of** (a field
  answers its own path before any leaf's bare name, so the operator's later
  `attributes.owner` would never answer `owner` again), and **when the write makes an
  object above the field another way than the index's own rules do**: a bulk item's named
  dynamic template makes the parent `nested`, and a `term` outside a `nested` query matches
  no nested document, so `must_not term meta.cls secret` would hide nothing (review 4, M2).

  #2838 mapped such a field as a plain `keyword` instead. That was the writer's choice of
  type after all (`keyword` when it wrote first, `text` when the operator did), and it is
  gone (review 3 of #2796, H1). What is left of that kind:
  - a templated value (`"{{_user.username}}"`) is not known when a role is read for nobody,
    so it maps as a plain string. On an index that detects dates or numbers, a user whose
    value looks like one gets `text` where an operator's document with that value gets a
    `date`. The writer's own rendering is counted, so its own value is right;
  - an operator whose own first value isn't a string (`5` where the restriction says `"5"`)
    gets its value's type, a `long`, where a restricted writer who is first gets the
    string's. The operator picked it.

A writer that reads every document maps any field as its value says, as before. An operator
maps the fields a restriction names, and nothing here is in their way.

### What a restricted writer typed is on record

The rule above is asked once, at the write, of the restrictions there are then. A restriction
that comes later was not asked: a role made after, a key changed after, an alias added to the
index after (a role may name only the alias), and the ones that are never in the cluster's
state (a derived key's filter, the roles a linked cluster sends). Each would read a field as
a restricted writer typed it.

So the index keeps the paths whose mapper a document of a writer under a restriction added
by its own value (`IndexMeta::typed_by_restricted`: fields, their multi-fields, runtime
fields). **A restriction that names one matches nothing**, by the same rule as below,
**until a caller under no restriction states the field's type**: a mapping update whose
body names the field (`PUT <index>/_mapping` with the field as it is does). The same body by
a caller under a restriction is refused: taking a path off the record is part of the
fingerprint. Every change of the record moves the index's mapping version, a mapping
update that only takes paths off it too, so a follower, which copies the mapping and the
record when its leader's mapping version moved, follows the record both ways.

- **What stays off it**: a field mapped as a restriction's literal says, when the
  restrictions no caller under one writes say it by themselves: the roles and the alias
  filters. A literal that only an API key's descriptor or a caller's own query holds (a
  derived key's, a linked cluster's) still types the field, one rule for every reader, but
  the field is recorded: a writer with `manage_own_api_key` would otherwise name a field in
  a key of its own for one write, and a role made later would read its type (review 4, M1).
  Mappers are compared, not sources, so a key that names an operator's field the same way
  records nothing.
- **A script reads it too.** A restriction that runs a script (a `script` query, a scripted
  runtime field of the mapping) on an index with anything on the record matches nothing: a
  script names no field for the record to be asked about (review 4, M3). It costs a role
  with a script more than a role with a name: it reads nothing of such an index until every
  recorded field is stated.
- **Where it goes with the mapping**: it is stored with the index and goes with a snapshot;
  a clone, a shrink, a split, `_create_from`, a followed index (with each mapping it takes
  from its leader) and a downsample's target keep it, for the paths the new mapping has. A
  rollover's next index is its templates', so it starts empty. A reindex into a new index
  makes a new mapping from documents: that one isn't carried ("What it doesn't cover").
- **Stating a type clears only what the body names**, and each path cleared is written to
  the node's log (the index's uuid and the path): a tool that reads a mapping and puts it
  back states every field at once, and the record was the only trace.

What it costs: a role written after the fact for a field restricted writers mapped reads
nothing until the operator puts that field's mapping.

**The fields #2838's keyword may have typed are put on the record once**
(`invariant::seed_typed_by_restricted`, when a cluster is next loaded). While that exception
was live (roll.sh: 00:46 to 03:44 UTC on 2026-12-16), a restricted writer who sent the first
document made a string term's field a plain `keyword`, and the restriction read values it
hides after an operator's first document. Nothing records who mapped a field or when, so the
seed goes by what such a field must look like. A field is marked when all of this holds:

- a restriction reaching the index names it only as a string of a `term` or `terms`;
- it is a plain `keyword`, with no parameter and no multi-field;
- the index's own dynamic rules map the restriction's string another way, and the index has
  no `ignore_above` of its own (the exception never ran there);
- the index's mapping changed after it was made (`mapping_version` above 1), and its
  templates alone don't make the field;
- a writer under a restriction on the index is known now: a role that reaches it with a
  query and lets its holder map fields by writing, or a native user or API key that does.

Each marked field is written to the node's log once, as the index's uuid and the field's
path, so an operator sees why reads went empty: putting the field's mapping again ends it.
It runs once per cluster (a marker in the state), so it never undoes that. A seed that fails
writes no marker, so it runs again at the cluster's next load, and the node logs the failure
at warn each time. An index restored from a snapshot taken before the seed ran comes back
without its marks: the restore seeds it by the same conditions, in its own update. A
restore under another name asks for the restricted writer under the name the index had in
the snapshot too: the writers' role names that one.

- **A known false positive:** an operator's own explicit plain `keyword` (a create body, a
  mapping update) on an index that has restricted writers and whose mapping changed since.
  It is byte for byte what the exception made. Its restricted readers read nothing until the
  mapping is put again.
- **Known misses:** a restricted writer that exists only through a role mapping, a JWT realm
  or a file user holding two roles, one with the query and one with the write (the state
  lists roles, native users and keys, not who a realm maps to what); a role or key changed
  or deleted since; a field whose index's rules changed since (a template or a dynamic
  template added after). An operator checks those by hand: any index that restricted
  writers wrote to in that window, for a plain `keyword` a `term` role names.

### The second line: a restriction fails closed

A restriction is built by one rule wherever it is built (`QueryCtx::restriction_filter`:
searches, gets, a k-NN pre-filter), and its whole filter matches nothing, whatever clause the
field is under, when it can't be read as written. With the rule above this no longer guards
against a restricted writer's choice of type; it covers what is left, and an operator's own
mapping that reads a restriction another way:

- **an unmapped field**: a name the index doesn't map, or a pattern that reaches no field. A
  writer can keep a field from ever being mapped by filling a field limit that ignores what
  is past it, with fields no restriction names. Not unmapped: a metadata field by its exact
  name (`_flag` is a field like any other), a runtime field, and, for `exists`, an object
  with a mapped leaf. An object's path in any other query, an object with no leaf, a name
  with a `*` in a query that takes no pattern, and a `nested` or `parent_id` query that
  forgives a missing path (`ignore_unmapped`) all count as unmapped. On Elasticsearch a
  negated clause on an unmapped field matches every document. This is the visible
  difference: a role with `must_not` on an optional field reads nothing of an index that
  doesn't map the field, where it read everything ([compatibility.md](compatibility.md));
- **a field a restricted writer's document typed** (the record above);
- **a `range` whose bound is a number or date math, on a string field**;
- **`exists` counts a value the mapping dropped**: the field's name in `_ignored`
  (malformed, longer than `ignore_above`), and under an object's path any leaf recorded
  there (one past the field limit is).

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
  none. A family is a string, so nothing fails to compile when one is added, and one under
  an inert prefix (`roll.`, `security.`) would be inert with nobody having decided. So
  every family has a decision by name in `invariant::FAMILIES`: **inert**, **read** (a
  query, a pipeline's processor or an analyzer reads it, so a restriction's query may:
  inference endpoints and their secrets, query rulesets, GeoIP databases, enrich policies,
  trained models, OpenSearch's ML models and connectors) or **denied** (the cluster acts
  on indices by it with its own rights: ILM and ISM policies, logs streams). A test finds
  every family the source hands to the store and fails on one without a decision, saying
  which list it goes in; another fails when the table says other than the check does. At
  run time a family nobody listed inert, one whose name is built there too, is in the
  fingerprint.

Which fields a restriction names isn't asked for any of this. A script, a runtime field's
script, a field pattern and `query_string`'s text reach fields the query's JSON doesn't
spell. So no caller under a restriction changes any of it, whatever its own query says. The
names are asked for in one place, the exception, and there a query whose fields can't be
listed names all of them.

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
  by nobody. **A restore over a closed
  index is a delete of the one it replaces** (the name stays and the index is another): it
  is asked by the same rule, beside what a new index is asked. Closing is anyone's, so a
  caller refused the delete closed the operator's index and restored a bare one over it,
  and the operator's stated types, its `dynamic`, its pipelines and its aliases were gone
  (review 5 of #2796, H1).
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
| A new index | `api/indices.rs` (create), `api/rollover.rs`, `api/resize.rs`, `xpack/migration.rs` (`_create_from`), `api/snapshots*.rs` (restore), `xpack/ccr.rs` (follow), `xpack/downsample`, `xpack/rollup`, `xpack/transform` (a destination), `xpack/enrich.rs`, `branch.rs`, `failure_store.rs` | compared with what its templates alone make | create with mappings, a setting, analysis, an alias; `_create_from`; a clone; a rollover with a body; a restore over a closed index; a shrink, a split, a downsample, a rollup job's index and a transform's destination, each into a name a restriction reaches (refused) and into one none reaches (made); a follow (`search-server/tests/follow.rs`); allowed: a create and a rollover with nothing of their own |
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

Not driven by a test, though the same check covers them: inference endpoints (a put asks
its service), enrich policies and trained models as x-pack records, a data stream alias.

The rest of `tests/dls_invariant.rs`: an alias-bounded caller's rollover; a data stream's
lifecycle; a role that restricts gets alone; the chain (a job's owner changing the state
itself, a spawned task, an operator's request inside a restricted owner's job); an alias's
routing, and a rollover carrying it; a bulk and a by-query on a multi-threaded runtime;
`a_field_a_restriction_names_gets_no_type_from_a_restricted_writer` (each shape of the table
above, what names every field, a string `term`'s field, a restriction kept in another
role, an API key (one that reads the index, one that doesn't, one invalidated) and an
alias, and the shared index);
`a_named_field_is_mapped_as_the_index_maps_the_restrictions_literal` (the default, a
dynamic template with a normalizer, date and numeric detection, each with the operator
first and with the writer first: one mapping, one answer); and
`a_restriction_matches_nothing_on_a_field_it_cannot_read_as_written` (the shapes again, with
the operator sending the first document, then the fail-closed rules one by one, by a search
and by a k-NN search); and
`a_restriction_changed_since_the_last_check_is_the_one_the_next_check_reads` (the records
are read once and kept, so each way a role or a key changes between two checks: a query
naming another field, an entry or a descriptor more and less, a role made and deleted, a
key invalidated; the next document of a restricted writer is refused for the field named
now and maps the field named no more); and
`an_index_made_from_another_is_made_under_the_check` (a shrink, a split, a downsample, a
rollup job's index, a transform's destination: by a caller that reads the source whole, so
nothing older than the check refuses first; refused and nothing made where a restriction
reaches the new name, made where none does, and made by the operator).

Three tests keep the inventory from going stale without anyone reading it:

- `every_x_pack_family_the_code_defines_has_a_decision`: every family the source hands to
  the store has a row in `invariant::FAMILIES`, and every row is a family the source names.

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
- **A document that maps a field a restriction reaching the index names**, the writer's own
  restriction or another reader's: refused the same way, unless every restriction names the
  field only as a string of a `term` or `terms`, where it is mapped as the index maps that
  string. On an
  index a restriction with a `query_string`, `kql`, `multi_match` or script query reaches, a
  document that maps any new field. The operator maps those fields, or sends the first
  document.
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
- **A field a restriction names that nobody has mapped.** Until a caller that reads every
  document maps it, or sends the first document that carries it, the restriction matches
  nothing. That caller picks the type, and an operator's `text` under a restriction's range
  is the operator's mistake (the second line above catches the cases it knows).
- **A restriction that isn't in the cluster's state.** A derived key's narrowing lives in
  the key, and a linked cluster sends its users' roles with each request. They are counted
  for the callers of the request that writes, not for a reader that arrives later. A
  restricted writer can still map a field only such a restriction names, but the field is
  then on the record, and that restriction reads nothing of it until the operator states its
  type.
- **A caller that only writes.** A key with `index` and no `read` is under no restriction,
  so its documents type any field, one a restriction names too, and nothing is recorded.
  Refusing it would stop every log shipper on an index a `query_string` role reaches, and
  such a caller reads nothing by itself: to widen a restriction it needs a second identity
  that reads under one. A restricted user's own key is not one: its owner's roles restrict
  it, whatever its descriptor grants (tested). **A key's own key was one**: a key made by an
  API key was limited by its owner's roles alone, never by its maker's descriptors, so a key
  narrowed to a role query made itself a key that read every document and typed fields
  unrecorded (review 4 of #2796, H1; open since API keys could make keys). A key an API key
  makes is now limited as its maker is: what limited every one of its makers (their own
  descriptors with their queries, a derived maker's narrowing) is kept on the new key
  (`limited_by_makers`), each one more set every permission must pass, and the maker's id is
  on record (`roll_made_by`). **A key lives no longer than the keys that made it**
  (review 5, M1): with a maker, at any remove, invalidated, expired or gone, the key no
  longer authenticates (401), makes no key, runs no stored job (a watch fails, naming the
  maker) and its descriptors no longer count as a restriction reaching an index
  (`api_keys::maker_problem`, asked on every request; a browser key's derived keys ask it
  of their parent too). And a key's key is its person's own:
  their `owner=true` listing and invalidation reach it (`roll_payer_realm`). An update of a
  maker's descriptors is not carried to the keys it made: what limited the maker when it
  made them stays on their record, a snapshot as a key's `limited_by` is. Keys made by a
  key before the id was recorded are settled when their cluster is next loaded
  (`api_keys::settle_keys_made_by_keys`), and creation times play no part in it (two
  nodes' clocks decided which key came first: review 5, L1): a key that grants nothing, or
  whose person's other keys all pass on no limit, is kept as it is; one whose person has
  exactly one other key gets that key's limits and its id; any other is invalidated, a key
  with no realm of its person on record among them. The keys the first settlement (#2871)
  left with no limit are settled once more by this rule
  (`api_keys::resettle_keys_made_by_keys`: once per cluster, behind a note in the state,
  each key it changes in the node's log by its id): that one asked the records' clocks. A
  person who made a narrowed key since loses the keys of theirs it had left unlimited:
  which key made them can't be told now.
  Elasticsearch refuses a key that makes a key (400). The twin, by reading: a reindex, a transform
  or a restore run by an operator carries a restricted writer's types from an index where
  no restriction names the field into one where a restriction does (a copy of the mapping
  keeps the record; these make a new mapping from documents).
- **A lazy rollover** an operator asked for is performed by the next write, whoever sends
  it, as on Elasticsearch: the flag is the operator's request, and only a caller the check
  lets through sets it.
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
  filling a field limit so the restriction's field is never mapped. That is availability,
  and it is the price of failing closed.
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
- **An x-pack family wrongly listed inert.** The decision is a person's, one by name for
  every family the source names (`invariant::FAMILIES`). A family whose name is built at
  run time, or handed to the store through a helper the scan doesn't follow, has no row: it
  is decided by `INERT_FAMILIES`' prefixes alone.
- **A request made for a caller the chain doesn't know.** The chain is built where requests
  are dispatched. Code that changed the state for a user without going through a request, or
  from a task spawned without the chain, would be the cluster's own to the check.
