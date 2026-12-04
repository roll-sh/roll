# Logs end to end: design

`## Next` item 18 in [README.md](README.md). Status: the OTLP/HTTP logs intake and `otel` keys landed in #1178 and #1213, the shard limit
in #1224, Watcher's Alerts tab in #1180, and OTLP traces in #1236 (`otlp/traces.rs`): spans
become `traces-*.otel-*` documents, and their events log documents beside them, as Elastic's
exporter writes them, on the same budget and limits as logs. OTLP metrics landed in #1265
(`otlp/metrics.rs`, below), and OTLP over gRPC is built ("gRPC", below). The rest is design.

As built, where the design left a choice: protobuf is read by a decoder of its own
(`otlp/wire.rs`, the wire format OTLP needs, every length checked against the bytes present)
rather than `prost`, one record at a time, off the reactor.
- **Memory.** Every value is charged to the request breaker as it's built, and given back once its
  record is written, so a wide array is stopped before it's built. A record holds at most 10,000
  values. A resource's and a scope's part of the documents is rendered once, charged once and
  spliced into each record's text, so a record costs its own size. The whole request's `_bulk`
  NDJSON is built and charged before the first `_bulk` goes out; it's sent in chunks of at most
  5 MiB, each released once sent. The JSON form's parsed tree is charged at 80× its text before
  it's parsed (a parsed value's worst case per byte), which is why OTLP/JSON bodies stop at 4 MiB.
- **Limits.**
  - Attributes past 128 are dropped and counted, as SDK limits do; the routing attributes always
    stay.
  - A value past 1 MiB is cut and counted (a `partial_success` warning), rather than rejecting the
    record.
  - Nesting past 8, or 10,000 values, rejects the record.
  - A request writes at most 64 data streams, so a leaked `otel` key can't create thousands.
  - Ids of the wrong length are left out.
  - A malformed message is a 400, and another content type a 415.
- **Writes and answers.** Records are written as the client, so the key's privileges decide each
  target. Every record refused for the same 401, 403 or 429 answers that status, not a partial
  success a Collector would drop. Errors are Elasticsearch's JSON, not `google.rpc.Status`
  (Collectors read the status code).
- **Routing follows the exporter.** `.otel` is added to the dataset unless it's there, and the
  dataset is at most 100 bytes with it.
- **Retries.** A request refused after part of it was written (a 429 on its second chunk) may be
  written twice when the client retries: OTLP is at least once, and `create` with generated ids
  doesn't recognise a record it already wrote.
- **Metrics** (`otlp/metrics.rs`) match what Elasticsearch 9.5.5's own `/_otlp/v1/metrics`
  writes. That was observed from a private 9.5.5, never read from its source.
  `otlp/fixtures/capture.py` builds one request covering every case and captures 9.5.5's
  answer, documents and field types. `documents_are_elasticsearch_955s_own` replays it and
  must match document for document.
  - **Grouping.** Data points are grouped across the whole request: one document per data
    stream, resource, scope, timestamp, start, unit, temporality and attributes. Sums carry
    `temporality` too. A document's identity is an xxh3-128 hash streamed over its parts as
    they're read, so no key text is built.
  - **Values and types.** Each `create` line carries `dynamic_templates` and
    `dynamic_template_params` (the unit) for the built-in `metrics-otel@mappings`. Any monotonic
    sum is a counter. NaN and infinities are written as `"NaN"`, `"Infinity"` and `"-Infinity"`,
    which the field ignores. Staleness markers aren't skipped.
  - **Histograms.** Both kinds are `exponential_histogram` fields, cumulative ones included. An
    explicit histogram's buckets are centroids at scale 38, a delta histogram's `min` and `max`
    are split into buckets of their own, and the indices use a `log`-based `computeIndex`. The
    reviewer recomputed seven cases, and every index matches 9.5.5's.
  - **Mapping hints.** `aggregate_metric_double` (a summary) and `_doc_count` are read.
  - **Attributes.** A key-value list stays an object (`flattened`).
    `data_stream.*`, `elasticsearch.index` and `elasticsearch.mapping.hints` are left out of
    attributes, a resource's included. Contexts have no `dropped_attributes_count` when it's 0.
  - **Where roll differs.**
    - It takes OTLP/JSON. 9.5.5 answers 406.
    - It rejects and counts what 9.5.5 drops silently: a point with no timestamp, a nameless
      metric, a key-value list inside an array attribute.
    - It refuses an exponential histogram's scale outside -11 to 38, which 9.5.5 writes for the
      field to ignore.
    - The answer lists at most 10 distinct reasons.
    - `_metric_names_hash` is 32 bits in unpadded hex like 9.5.5's, but the values differ. Its
      function wasn't found from the observed values, and they aren't seeded per process.
    - Whether `elasticsearch.index` on a scope or a resource routes wasn't checked. roll reads
      a point's, then its scope's.
  - **Memory.** The limits are logs', per data point. Points are held, charged, until the
    request's documents are written (`Budget::keep`). Each new document is charged
    `GROUP_COST` plus its strings, each point its value and both copies of its metric's name. A
    point that joins a document gives back what else it decoded. A resource's or scope's
    rendered context goes when its block ends. It's held for the request only once a document
    uses it, once per identity (its JSON and routing), and then only its JSON, charged
    `CONTEXT_COST` plus that JSON, so empty or repeated blocks hold nothing. An
    `elasticsearch.index` past 255 bytes is never copied, on a point, scope or resource. Names and units are cut at 1 KiB. An
    `elasticsearch.index` over 255 bytes is refused. A refused document counts all of its data
    points in `rejectedDataPoints`, and the answer's "Ignored N data points" counts them too.
  - A `_doc_count` hint on a histogram with no count writes no `_doc_count`, which takes a
    positive count. 9.5.5's behaviour for that case wasn't captured. Nested key-value lists
    are compared without regard to key order when points are grouped.
- **gRPC** (`search-server/src/grpc.rs`): OTLP's three unary methods,
  `opentelemetry.proto.collector.{logs,trace,metrics}.v1.{Logs,Trace,Metrics}Service/Export`,
  which Collectors and SDKs export over by default. It's roll's own surface: Elastic's managed
  endpoint takes gRPC, Elasticsearch 9.5.5's `_otlp` doesn't.
  - **A transport, not a second intake.** A call is turned into the request the HTTP intake
    takes (`POST /_otlp/v1/{logs,traces,metrics}` in protobuf, the caller's headers kept, the
    message's length as `Content-Length`, a gzip message as `Content-Encoding: gzip`) and goes
    down the listener's own request path. So the IP allowlist, authentication, the rate and
    byte budgets, the bounded inflate, the decoders, routing, metering and the audit log are
    the HTTP intake's, in its order, and the two can't drift. The intake's 200 body is the
    call's answer (`partial_success` and its rejected counts included).
  - **Where it listens.** The cluster's REST port (rolld's `--search-http`), not a port of its
    own: one address, one allowlist, one TLS setup. A connection that opens with HTTP/2's
    preface is HTTP/2, in the clear with prior knowledge (a Collector's `tls.insecure: true`)
    or over TLS with the `h2` ALPN. The listener offers `http/1.1` before `h2` and the server's
    order decides, so a client that offers both (curl, a browser) keeps HTTP/1.1 and only one
    that offers `h2` alone, as gRPC clients do, gets it. On a node alone HTTP/2 carries gRPC
    and nothing else (another request gets gRPC's 415): the REST API stays HTTP/1.1, with its
    Netty-exact edges. On a node alone, one connection runs at most 64 calls at once, takes
    16 KiB of headers a call, is pinged every 30 s so a peer that vanished doesn't hold it, and
    is closed (GOAWAY) once it has had no call open for 30 s, the bound an idle HTTP/1.1
    connection has, since answering pings costs a client nothing. Every connection sends its
    first request head within 30 s of being accepted, whichever protocol it speaks, and a
    graceful stop closes one that hasn't yet. On a fleet the REST port is the front's axum
    server, with hyper's defaults; giving it the node listener's limits is a follow-up.
  - **Auth** is the HTTP intake's `Authorization` header (`ApiKey …`, `Bearer …`, Basic), which
    gRPC sends as metadata, checked by the same `Node::enter` before any of the message is
    read on a node alone. The key names its cluster (`<key id>@<cluster>`), so the call's
    `:authority` needn't.
  - **On a fleet** the front turns the call into the HTTP request before it routes it
    (`search_control::cluster::rest`), so it's forwarded to the cluster's owner, signed, with
    the client's address, exactly as OTLP/HTTP is, and the owner sees nothing of gRPC. The
    front makes the gRPC answer from the owner's HTTP answer, because roll-cluster's forward
    carries no trailers.
  - **Framing.** Before the request is handed on, only the call's headers and the message's
    five-byte prefix are read (within the body's idle timeout): the compressed flag and the
    length, with whatever else of the message came in the same DATA frame (at most 16 KiB),
    which isn't looked at. Nothing is allocated from the length. It becomes `Content-Length`, so a message
    over the cluster's `max_body_mb` is refused before any of it is read, and the body is the
    stream's own chunks, checked against it: the newest chunk is held back until the next
    arrives or the client half-closes, so a stream that ends early or holds more than its one
    message fails before the body is complete, and that request never runs. A compressed
    message is gzip (`grpc-encoding: gzip`, what Collectors send by default), inflated by the
    HTTP path's bounded, budget-charged inflate; answers aren't compressed. `grpc-timeout` is
    ignored: a call takes as long as the HTTP request would.
  - **Statuses**, from the intake's HTTP status:

    | Intake | `grpc-status` |
    | --- | --- |
    | 200 | `OK`, the answer's message the intake's body |
    | 400, 415, 422; a stream shorter or longer than its prefix | `INVALID_ARGUMENT` |
    | 401 | `UNAUTHENTICATED` |
    | 403 (a key that may not write there, the IP allowlist) | `PERMISSION_DENIED` |
    | 404 | `NOT_FOUND` |
    | 408 (the body's timeouts) | `DEADLINE_EXCEEDED` |
    | 413 | `RESOURCE_EXHAUSTED`, without retry details: the same message never fits |
    | 429 | `RESOURCE_EXHAUSTED` with `RetryInfo` (its `Retry-After`, else 1 s) |
    | 502, 503, 504, 508 (a cluster changing owner) | `UNAVAILABLE`, with `RetryInfo` when the answer has `Retry-After` |
    | another 5xx | `INTERNAL` |
    | a method that isn't OTLP's, another `grpc-encoding`, `application/grpc+json` | `UNIMPLEMENTED` |
    | a compressed flag without `grpc-encoding` | `INTERNAL` (gRPC's rule) |

    `grpc-message` is Elasticsearch's error reason, cut at 1 KiB. `RetryInfo` goes in
    `grpc-status-details-bin` (a `google.rpc.Status`), which is what makes OTLP clients retry a
    `RESOURCE_EXHAUSTED`. Every answer is HTTP 200 with the status in trailers.
  - **Left.** roll cloud's edge speaks HTTP/1.1 to clients and to Cloudflare, so
    `<cluster>.search.<domain>` doesn't take gRPC yet: it needs `h2` at the edge's HTTPS
    listener (and Cloudflare's gRPC to the origin). Until then gRPC reaches a cluster through
    rolld's own search port. No server reflection, health service, `grpc-web` or streaming:
    OTLP uses none of them.
- **Left.**
  - A per-item 429 inside the `_bulk` is reported in `partial_success` rather than retried (roll's
    `_bulk` doesn't make per-item 429s today).
  - `MAX_TARGETS` guards one request against accidental cardinality, not a key's holder. What
    bounds an `otel` key's data streams is `cluster.max_shards_per_node` (1000 by default, two
    shards a data stream), enforced on auto-create as Elasticsearch does, which only someone with
    the cluster privilege can raise.

## Why

Logs are the biggest Elasticsearch workload, and the managed products sell the whole path:
- **Elastic Observability:** a managed OTLP endpoint, Discover with saved searches,
  visualizations, and alerting rules.
- **AWS:** OpenSearch Ingestion pipelines and the Alerting plugin's monitors.

roll serves the storage half well: data streams, lifecycles, ES|QL, Watcher, the built-in `logs`
template, and Elasticsearch's OpenTelemetry templates (`logs-*.otel-*`, `traces-otel`, the
`metrics-*.otel` family, `meta/otel_templates.json`). Today's guide (`guides/logs.md`) has the
customer run their own shipper.

roll apps' drain (#735) writes ECS documents into `logs-roll.apps-*` through `_bulk` with an
`append` key, so apps' logs already land.

Missing:
- an OTLP intake, so any OpenTelemetry SDK or Collector can point at a cluster;
- an alerting API OpenSearch customers know, and a UI for Watcher;
- alerts on a cluster's own health;
- saved searches and visualizations in Discover.

## 1. An OTLP intake on the cluster's endpoint

- **Routes.** On the data plane, beside Elasticsearch's API:
  - `POST /_otlp/v1/logs`, `/_otlp/v1/traces` and `/_otlp/v1/metrics`;
  - OTLP/HTTP with protobuf (`application/x-protobuf`) or JSON, gzip allowed.

  A Collector's `otlphttp` exporter points at `https://<cluster>.search.<domain>/_otlp` with an
  API key header. gRPC came later, on the same port ("gRPC", above).
- **Who may write.** A key with a new `otel` access level: `create_doc` and `auto_configure` on
  exactly `logs-*.otel-*`, `traces-*.otel-*` and `metrics-*.otel-*`, no cluster privileges.
  #677's `append` takes exact names only, so it can't cover OTel's dataset routing. Any other key
  with `create_doc` on the target works too. OTLP never creates indices outside those patterns.
- **The documents** are what Elastic's managed endpoint writes (OTel-native, not ECS), so Kibana's
  and roll's OTel views read them:
  - a log record becomes `@timestamp`, `observed_timestamp`, `severity_text`/`severity_number`,
    `body.text` (or `body.structured`), `attributes.*`, `resource.attributes.*`, `scope.*`,
    `trace_id`, `span_id`;
  - spans and metrics follow the same mapping;
  - the built-in OTel templates already map those fields.
- **Routing.** The target is `<type>-<dataset>.otel-<namespace>`. The dataset and namespace come
  from the `data_stream.dataset` / `data_stream.namespace` attributes, defaulting to `generic` and
  `default`. The names are validated: lowercase, no `-` in the dataset, length-capped.
- **Limits** ("charge what you build"):
  - the body is capped at the cluster's `max_body_bytes`, with gzip counted as decompressed;
  - protobuf decoding is charged to the request breaker as it allocates (`prost` into owned
    messages, at most a fixed multiple of the bytes, checked);
  - attributes are capped at 128 per record and their values at 32 KiB;
  - nesting is capped;
  - documents are written as one internal `_bulk` of `create` actions per request.
- **Answers.** Per the OTLP specification: `200` with `partial_success` naming rejected records.
  A `429` from the breaker or rate limit carries `Retry-After`, which Collectors back off on.
- **Metering.** Like any bulk write. Apps' drain could move to OTLP later. Its ECS stream keeps
  working either way.

## 2. Alerting OpenSearch customers know, and Watcher with a UI

- **Elasticsearch-flavor clusters** keep Watcher, which roll already runs on the owner node's
  scheduler. The dashboard gains a Watcher page: list, create from a template, run once, history.
- **OpenSearch-flavor clusters** get the Alerting plugin's routes mapped onto the same scheduler and
  execution as watches:
  - `_plugins/_alerting/monitors` with query, bucket and document monitors, triggers,
    acknowledgements and the `_execute` dry run;
  - `_plugins/_notifications/configs` with webhook, Slack and Chime channels.
- **Actions.** Both dialects' actions go out through roll's egress check: public addresses only,
  no redirects, and the deny lists from the egress fix in progress. Webhook secrets are sealed
  through the single `seal_given` path and never returned.
- **Chat ops.** A roll-native action, `roll_chatops`, posts to a Slack or Discord channel the owner
  already connected to roll code's chat ops, without copying the webhook URL into the cluster.

## 3. Alerts on a cluster's own health

Status: built (README.md, "Health alerts"): rules over the metrics and the month's cost, delivered
by signed webhook and roll code's chat installs from search's own outbox.

- **The rules.** The control plane already keeps per-cluster request metrics (`GET
  …/metrics`: rates, p50/p95/p99, 5xx, 429s) and usage. Owners set rules there: `{metric, op,
  threshold, window}`, for example `p99 > 500 ms for 5 min` or `429s > 1%`. They live in roll's
  catalog, not in the cluster, so they work while the cluster sleeps and can't be edited through
  the cluster's API.
- **Delivery.** Rules deliver through roll's webhook delivery (signed, retried, with the same
  SSRF guard) and through chat ops.
- **The dashboard.** The Performance tab shows a rule's state next to its chart. Usage alerts
  ("this month's cost passes $X") reuse the same rules.

## 4. Discover: saved searches and visualizations

- **Saved searches.** A saved search stores a query (KQL or ES|QL), its time range, its columns
  and its index pattern, kept in a hidden index of the cluster (`.roll-saved-objects`). So it
  branches and snapshots with the cluster, and its query text, which is tenant data, never
  leaves it.
- **Visualizations.** Saved charts from ES|QL `STATS … BY` results: line, bar, metric and table.
  They're rendered by the dashboard's chart components and shared by URL within the project.
- **Imports.** Kibana's saved-objects import (`.ndjson`) is phase 3: index patterns and saved
  searches map directly, but Lens and TSVB visualizations don't, and the import lists what it
  dropped.

## 5. Discover: following and exporting

What README's item 33 (slice 3) built, and why it's shaped so:

- **Live.** Discover's Live follows a KQL or DQL view as documents arrive, newest at the top,
  the last 500 kept, like Vercel's live logs and Kibana's Logs stream. A poll reads the view's
  query from 10 s before the newest row shown to `now+5s` on the cluster's clock (under the
  overlap, so one fast host can't hide the others), 100 at a time, each page leaving out the
  rows already shown by index and id: the newest lines not shown yet, new and late alike. A drain or a
  shipper (roll apps, Filebeat, Vector) writes a batch after its lines' own times, so a strict
  `search_after` cursor past the newest time would skip late lines; reading the overlap again,
  minus what's shown, catches them. A poll reads at most 4 pages; what it can't reach (a burst,
  a long pause) is a gap row where the lines are missing, counted without the lines shown, one
  row however many polls it takes, shrinking as its lines show, with the range one click away.
  A drain's traffic of 200 lines/s shows no gap at 4 searches a poll. The interval is 1.5 s
  while documents arrive, slower when quiet (to 10 s) or failing (to 30 s), nothing while the
  tab is hidden or Live is paused. Live stops after 15 quiet minutes and asks "Still watching?"
  after an hour, so a forgotten tab doesn't keep the cluster awake; the bar says it does. The
  rows hold still while someone reads them (the pointer or the keyboard on them, the newest
  scrolled away, a document open) and count what came meanwhile.
- **Export.** CSV or NDJSON of the view's documents, its visible columns and the time in UTC, at
  most 100,000 rows, paged with `search_after` through the same search route Discover uses, so
  the caller's read access decides. The range is pinned on the cluster's clock when it starts,
  and pages start at their edge inclusively, so ties at an edge are neither skipped nor written
  twice. The browser writes the file page by page where it can (a save picker), and never holds
  more than 200 MB where it can't. Only Cancel stops it: not closing the panel or leaving the
  tab (the browser asks before the tab itself closes); its panel and Cancel are on its own
  cluster's Discover, with a note on the others.
- **From an app.** A roll apps service's Logs tab links to Discover on its search drain's data
  stream, filtered to the service, environment and deployment, in Live mode.

## Phases

1. **Phase 1:** the OTLP/HTTP intake (logs and traces), the `otel` access level, a logs guide section
   with an OpenTelemetry Collector config, and the Watcher page.
2. **Phase 2:**
   - health alerts on the control plane, delivered by webhook and chat ops;
   - saved searches;
   - OTLP metrics and gRPC;
   - the Alerting plugin's monitors on OpenSearch-flavor clusters.
3. **Phase 3:** visualizations, Kibana saved-object imports, and notification channels beyond
   webhook and chat.

## Tests

- **Documents:** search-es tests compare OTLP JSON and protobuf fixtures (from the
  OpenTelemetry proto repo's examples) with the documents Elastic's managed endpoint writes for
  them. Those are recorded once, and only shapes go in the repo.
- **Hostile bodies:** a gzip bomb, deep nesting, 10,000 attributes and a huge attribute value
  under a small breaker each get a 413 or 429, never growth.
- **Routes and rules:** search-control tests cover the intake's auth matrix and health rules
  firing and recovering. A collector config in the guide is run once against a local cluster in
  the guide's check.
