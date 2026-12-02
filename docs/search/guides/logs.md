# Log search

Application logs in roll search: a data stream that rolls over by itself, retention that deletes
old data, an ingest pipeline that parses raw lines, browsing in the dashboard, ES|QL queries and
snapshots. About fifteen minutes.

roll search stores logs in object storage and unloads a cluster nobody is querying, so a log
cluster that is written to all day but searched only during incidents pays for memory mostly
while it's written to and searched.

## What's missing

So you know before you start:

- **OTLP over gRPC isn't on roll cloud's hostnames.** OpenTelemetry logs, traces and metrics
  go straight in over OTLP/HTTP everywhere, and over gRPC on a rolld you run (below).
- **Only these shippers are tested.** Filebeat 9.5.5, Logstash 9.5.5, Fluent Bit 5.2 and Vector
  0.63 ship into roll with their defaults, as they do into Elasticsearch: Filebeat sets up its
  template, ILM policy and data stream, Logstash writes to `logs-generic-default`. Fluent Bit
  needs `Suppress_Type_Name On`, as it does for Elasticsearch 8 and later. Other versions and
  other shippers aren't tested. See [the tools matrix](../compatibility.md#tools).
- **No alerting UI.** Watcher's API and, on OpenSearch-flavor clusters, the Alerting plugin's
  (`_plugins/_alerting`) are served but have no screen, and Discover-style browsing has no saved
  searches or visualizations. Kibana 9.5.5,
  OpenSearch Dashboards 3.9 and Grafana's Elasticsearch data source connect to a cluster for
  those (the same matrix; Kibana's alerting v2 preview and OpenSearch Dashboards' tenants don't
  work).

The first and the last are `## Next` item 18 in [../README.md](../README.md).

## Before you start

You need a cluster, its URL and a key, as in [the first query](README.md#the-first-query-in-a-minute).
Snapshot policies need an admin key, so use one for setup; your shippers can use `append` keys.

```sh
roll search clusters create logs
roll search keys create logs setup --access admin --expires-in 1d
export ELASTICSEARCH_URL=…        # printed by the commands above
export ELASTICSEARCH_API_KEY=…
```

The requests use the `es` helper from [the guides' README](README.md#a-shorter-way-to-send-requests).

## Parse lines with an ingest pipeline

Your app writes lines like `2026-11-21T10:04:12Z GET /checkout 200 31.5`. This pipeline splits
them into fields with `grok` and sets `@timestamp` from the line with `date`:

```sh
es PUT /_ingest/pipeline/app-logs '{
  "description": "Parse access lines",
  "processors": [
    {"grok": {
      "field": "message",
      "patterns": ["%{TIMESTAMP_ISO8601:ts} %{WORD:http.method} %{URIPATHPARAM:url.path} %{NUMBER:http.status:int} %{NUMBER:duration_ms:float}"]
    }},
    {"date": {"field": "ts", "formats": ["ISO8601"], "target_field": "@timestamp"}},
    {"remove": {"field": "ts"}}
  ],
  "on_failure": [
    {"set": {"field": "error.message", "value": "{{ _ingest.on_failure_message }}"}}
  ]
}'
```

Try it on a line before using it:

```sh
es POST /_ingest/pipeline/app-logs/_simulate '{
  "docs": [{"_source": {"message": "2026-11-21T10:04:12Z GET /checkout 200 31.5"}}]
}'
```

A line that doesn't match keeps its `message` and gets `error.message`, instead of being dropped.
The dashboard's **Pipelines** tab lists pipelines, edits them and runs the same simulation.

## Keep 30 days with a lifecycle policy

```sh
es PUT /_ilm/policy/logs-30d '{
  "policy": {
    "phases": {
      "hot": {"actions": {"rollover": {"max_age": "1d", "max_primary_shard_size": "50gb"}}},
      "delete": {"min_age": "30d", "actions": {"delete": {}}}
    }
  }
}'
```

Each day (or at 50 GB) the data stream starts a new backing index; a backing index is deleted 30
days after it rolled over. A sleeping cluster is woken when a lifecycle step is due, then sleeps
again.

If you only need retention, the data stream lifecycle is simpler: put
`"lifecycle": {"data_retention": "30d"}` in the template below instead of the ILM setting.

On an OpenSearch-flavor cluster use Index State Management instead:

```sh
es PUT /_plugins/_ism/policies/logs-30d '{
  "policy": {
    "description": "Roll over daily, delete after 30 days",
    "default_state": "hot",
    "states": [
      {"name": "hot", "actions": [{"rollover": {"min_index_age": "1d"}}],
       "transitions": [{"state_name": "delete", "conditions": {"min_index_age": "30d"}}]},
      {"name": "delete", "actions": [{"delete": {}}], "transitions": []}
    ],
    "ism_template": [{"index_patterns": ["logs-myapp-*"], "priority": 100}]
  }
}'
```

## Create a data stream template

A data stream is an append-only name (`logs-myapp-default`) backed by indices that roll over. An
index template says which names become data streams and how their indices look:

```sh
es PUT /_index_template/logs-myapp '{
  "index_patterns": ["logs-myapp-*"],
  "data_stream": {},
  "priority": 500,
  "template": {
    "settings": {
      "index.lifecycle.name": "logs-30d",
      "index.default_pipeline": "app-logs"
    },
    "mappings": {
      "properties": {
        "@timestamp":  {"type": "date"},
        "message":     {"type": "text"},
        "http.method": {"type": "keyword"},
        "url.path":    {"type": "keyword"},
        "http.status": {"type": "short"},
        "duration_ms": {"type": "float"}
      }
    }
  }
}'
```

`priority: 500` puts it above the built-in `logs-*-*` template. `index.default_pipeline` runs
`app-logs` on every document, so shippers don't have to name it. The **Indices** tab lists index
templates and data streams.

## Send logs with _bulk

Data streams only take new documents, so each action line is `create`. Save as `batch.ndjson`:

```json
{"create": {}}
{"message": "2026-11-21T10:04:12Z GET /checkout 200 31.5"}
{"create": {}}
{"message": "2026-11-21T10:04:13Z POST /api/cart 500 812.0"}
{"create": {}}
{"message": "2026-11-21T10:04:15Z GET /health 200 0.4"}
```

```sh
es POST /logs-myapp-default/_bulk @batch.ndjson
```

The first write creates the data stream. Check the answer's `errors` flag; a shipper retries
items that failed with 429. For high volume, batch a few thousand lines or a few MB per call. A
cluster accepts bodies up to `max_body_mb` (100 MB by default; `--max-body-mb` on
`roll search clusters update`).

## Send OpenTelemetry logs over OTLP

A cluster takes OTLP/HTTP logs at `/_otlp/v1/logs`, traces at `/_otlp/v1/traces` and metrics at
`/_otlp/v1/metrics`, in protobuf or JSON, gzip allowed, as Elastic's managed OTLP endpoint does. Make a key that can only write OpenTelemetry's data streams:

```sh
roll search keys create logs collector --access otel
```

Then point an OpenTelemetry Collector's `otlphttp` exporter at the cluster:

```yaml
exporters:
  otlphttp/roll:
    endpoint: ${env:ELASTICSEARCH_URL}/_otlp
    headers:
      Authorization: "ApiKey ${env:OTEL_KEY}"   # the collector key's api_key
service:
  pipelines:
    logs:
      receivers: [otlp]
      exporters: [otlphttp/roll]
    traces:
      receivers: [otlp]
      exporters: [otlphttp/roll]
    metrics:
      receivers: [otlp]
      exporters: [otlphttp/roll]
```

An SDK's OTLP/HTTP log exporter works the same way, with `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` set
to `$ELASTICSEARCH_URL/_otlp/v1/logs` and
`OTEL_EXPORTER_OTLP_LOGS_HEADERS=Authorization=ApiKey%20<key>`.

A rolld you run takes OTLP over gRPC too, on the same port as the REST API (`--search-http`),
with the same key. The key names its cluster, so the address is the node's:

```yaml
exporters:
  otlp/roll:
    endpoint: search.internal:59200           # host:port of rolld's --search-http
    tls:
      insecure: true                          # leave out when rolld has --search-tls-cert
    headers:
      authorization: "ApiKey ${env:OTEL_KEY}"
```

Everything below holds for both: gRPC writes the same documents within the same limits, and
answers them in gRPC's codes (a 403 is `PERMISSION_DENIED`, a 429 `RESOURCE_EXHAUSTED` with the
retry delay Collectors back off on). roll cloud's `<cluster>.search.<domain>` hostnames take
OTLP/HTTP only for now.

Records land as OpenTelemetry-native documents (`body.text`, `severity_text`, `attributes.*`,
`resource.attributes.*`, `trace_id`, …) in `logs-<dataset>.otel-<namespace>`. The dataset and
namespace come from a `data_stream.dataset` or `data_stream.namespace` attribute on the record,
its scope or its resource, else `generic` and `default`. The built-in `logs-otel@template` maps
them, so ES|QL and Discover read `message`, `log.level` and `service.name` as ECS names too.
Spans land in `traces-<dataset>.otel-<namespace>` (`name`, `kind`, `duration` in nanoseconds,
`status.code`, `trace_id`, `span_id`, `parent_span_id`, `links`), and a span's events (an
exception it recorded) as log lines with the span's `trace_id` and `span_id`, so a trace's errors
are found in the logs.

Metrics land in `metrics-<dataset>.otel-<namespace>`, a time series data stream (the built-in
`metrics-otel@template`), written as Elasticsearch 9.5.5's own `/_otlp/v1/metrics` writes them:
- One document holds every data point in the request that shares a resource, scope,
  attributes, timestamp, unit and temporality, each under `metrics.<name>`. `@timestamp`,
  `start_timestamp`, `unit`, `temporality`, `attributes.*`, `resource.attributes.*` and
  `scope.*` sit beside them. A key-value list attribute stays an object, so
  `attributes.labels.region: eu` finds it.
- Gauges map as `double` or `long`, and monotonic sums as counters, whatever their temporality.
  Other sums map as gauges. A NaN or infinite value is kept in `_source` and not indexed.
- An exponential histogram becomes an `exponential_histogram` field with its own buckets. A
  histogram with explicit buckets becomes one too, with each bucket at its midpoint. Delta and
  cumulative histograms are both kept, and their `temporality` field tells them apart. A summary
  becomes `{sum, value_count}`, without quantiles, and so does a histogram with the
  `aggregate_metric_double` mapping hint.
- A point's `data_stream.dataset` and `data_stream.namespace` attributes pick its data stream,
  else its scope's do. A resource's are dropped and don't route. Without either, a Collector
  receiver's scope goes to its receiver's name (`metrics-hostmetricsreceiver.otel-default`),
  else to `generic`. An `elasticsearch.index` attribute names the index outright.
- Timestamps must be near now. A time series data stream takes 2 hours back and 30 minutes
  ahead by default, and refuses points outside that in `partial_success`.

roll differs from Elasticsearch in a few places:
- It also takes OTLP/JSON. Elasticsearch takes protobuf only.
- It counts the points Elasticsearch drops without saying so: a point with no timestamp, a
  metric with no name, and a key-value list inside an array attribute.
- It refuses an exponential histogram whose scale is outside -11 to 38, instead of writing a
  field that's then ignored.
- `_metric_names_hash` has Elasticsearch's form but other values. A series written by both
  gets two ids.

Limits:
- a record keeps 128 attributes, and the rest count in its `dropped_attributes_count`;
- a value over 1 MiB is cut there, and the answer's `partial_success` says how many were;
- a record nested more than 8 deep or holding more than 10,000 values is rejected, and
  `partial_success` counts it (for metrics, a data point, buckets included);
- one request writes at most 64 data streams (a metrics data stream's past backing indices,
  when `data_stream.past_tsdb_index_creation_enabled` is on, aren't counted; the shard limit
  below still bounds them);
- a metric's name or unit over 1 KiB is cut there, and counted with the cut values;
- an OTLP/JSON body is at most 4 MiB, while protobuf, which Collectors send, goes to the cluster's
  `max_body_mb`;
- a key that may not write a record's data stream gets a 403, and a busy cluster a 429 with
  `Retry-After`, which Collectors back off on;
- a request refused after part of it was written may be written twice when the Collector retries
  it.

An `otel` key can create data streams under `logs-*.otel-*`, `traces-*.otel-*` and
`metrics-*.otel-*` as it writes, up to the cluster's `cluster.max_shards_per_node` (1000 shards by
default, two a data stream; records for more are refused in `partial_success`). Only a key with
the cluster privilege can raise it.

An `otel` key writes and can't read: search with another key. Its `create_doc` privilege is
Elasticsearch's, so OpenSearch-flavor clusters don't have `otel` keys; use a `data` key narrowed
to `logs-*.otel-*` there.

## Browse logs in the dashboard

Open the cluster's **Indices** tab and pick `logs-myapp-default` under data streams. A time-based
index gets a time range (presets or your own), a histogram of documents over time like Kibana's
Discover, and the documents newest first, with a query string box (`http.status:>=500`) and a
column picker. Any view opens in the **Console** as a request.

## Query with ES|QL

ES|QL is a piped query language for exploring and aggregating. Errors in the last hour, by path:

```sh
es POST /_query '{
  "query": "FROM logs-myapp-default | WHERE @timestamp > NOW() - 1 hour AND http.status >= 500 | STATS errors = COUNT(*) BY url.path | SORT errors DESC | LIMIT 10"
}'
```

Slowest paths by 95th percentile:

```sh
es POST /_query '{
  "query": "FROM logs-myapp-default | STATS p95 = PERCENTILE(duration_ms, 95), hits = COUNT(*) BY url.path | SORT p95 DESC | LIMIT 10"
}'
```

The answer is `columns` and `values`. Add `?format=txt` for a table you can read in a terminal.
The **Console** tab runs ES|QL too. Plain `_search` with aggregations (`date_histogram`, `terms`,
`percentiles`) works as on Elasticsearch, if your tools already speak it.

## Take snapshots

Every Elasticsearch-flavor cluster has a snapshot repository, `found-snapshots`, kept in the
cluster's own storage. Take a snapshot every night and keep 30 days of them:

```sh
es PUT /_slm/policy/nightly '{
  "schedule": "0 30 1 * * ?",
  "name": "<nightly-{now/d}>",
  "repository": "found-snapshots",
  "config": {"indices": ["logs-*"], "include_global_state": false},
  "retention": {"expire_after": "30d", "min_count": 5, "max_count": 50}
}'

es POST /_slm/policy/nightly/_execute      # take one now
es GET /_snapshot/found-snapshots/_all
```

To restore a data stream from a snapshot, delete it (or restore it under a new name with
`rename_pattern` and `rename_replacement`) and call
`POST /_snapshot/found-snapshots/<snapshot>/_restore` with `{"indices": "logs-myapp-default"}`.
The **Snapshots** tab lists snapshots and policies and restores from them. You can also register
your own S3, GCS or Azure repository with `PUT /_snapshot/<name>`.

For "what did the logs look like an hour ago" you often don't need a snapshot: branch the cluster
as it was then (within the history window, a day by default) and query the branch:

```sh
roll search clusters branch logs logs-before-incident --at 1h
```

## Next steps

- Watch volume and latency: the **Performance** tab shows requests, errors, 429s, p50/p95/p99
  latency and the slow logs; `roll search clusters usage logs` shows the cost.
- Keep shippers' keys narrow: an `append` key per shipper, which adds to its data stream and can't
  read it or write anywhere else
  (`roll search keys create logs fluent-bit --access append --indices logs-myapp-default`), revoked
  on its own.
