# A cluster's metrics in Prometheus, Grafana or Datadog

Each roll search cluster is a Prometheus scrape target. Point Prometheus, Grafana Alloy or
Datadog's OpenMetrics check at it and the numbers from the cluster's Performance tab appear next
to the rest of your systems: requests, errors, latency, CPU, awake time, documents and storage.
A cluster can also push its metrics, slow log and audit log to an OpenTelemetry collector (Grafana
Alloy, the OpenTelemetry Collector, Datadog): see [Push over OTLP](#push-over-otlp-metrics-slow-logs-and-the-audit-log).

The endpoint is:

```
GET https://api.roll.sh/v1/search/clusters/<cluster id or name>/metrics/prometheus
Authorization: Bearer rlt_…
```

The cluster's **Performance** tab (in **Operate**) shows this URL under **Export**, with a copy
button. On your own roll, use its API host instead of `api.roll.sh`. The answer is OpenMetrics 1.0 text
(`application/openmetrics-text; version=1.0.0`), which Prometheus 2.5 or later, Grafana Alloy and
Datadog Agent 7 parse.

## 1. Make a token that can read one cluster

A scraper needs only `read` on the cluster. Make a token for it in the dashboard
(**Connections → Make a key → Choose exactly what it can do**: product Search, the cluster, Read) or
from a terminal:

```sh
roll token create prometheus --product search --resource srch_… --allow read
```

The token is shown once. A token for one cluster gets a 403 from every other cluster's scrape.
Each scrape is one request of the token, so it shows in roll's audit log like any other.

## 2a. Prometheus

One cluster:

```yaml
scrape_configs:
  - job_name: roll-search
    scheme: https
    metrics_path: /v1/search/clusters/srch_…/metrics/prometheus
    scrape_interval: 60s
    authorization:
      credentials: rlt_…        # sent as "Bearer rlt_…"
    static_configs:
      - targets: [api.roll.sh]
```

Several clusters under one job: list the cluster ids as targets and build the path from each.

```yaml
scrape_configs:
  - job_name: roll-search
    scheme: https
    scrape_interval: 60s
    authorization:
      credentials: rlt_…        # a token that reads each of these clusters
    static_configs:
      - targets: [srch_aaa, srch_bbb]
    relabel_configs:
      - source_labels: [__address__]
        target_label: instance
      - source_labels: [__address__]
        target_label: __metrics_path__
        replacement: /v1/search/clusters/$1/metrics/prometheus
      - target_label: __address__
        replacement: api.roll.sh
```

## 2b. Grafana Cloud or Grafana Alloy

```alloy
prometheus.scrape "roll_search" {
  targets         = [{ "__address__" = "api.roll.sh" }]
  scheme          = "https"
  metrics_path    = "/v1/search/clusters/srch_…/metrics/prometheus"
  scrape_interval = "60s"
  bearer_token    = "rlt_…"
  forward_to      = [prometheus.remote_write.default.receiver]
}
```

Queries to start a dashboard with:

| Panel | PromQL |
| --- | --- |
| Requests per second | `sum by (cluster, kind) (rate(roll_search_requests_total[5m]))` |
| Errors and rejections | `sum by (cluster, outcome) (rate(roll_search_requests_total{outcome!="ok"}[5m]))` |
| Search latency, p95 | `histogram_quantile(0.95, sum by (cluster, le) (rate(roll_search_request_duration_seconds_bucket{kind="search"}[5m])))` |
| CPU used (cores) | `rate(roll_search_request_cpu_seconds_total[5m])` |
| Share of time awake | `rate(roll_search_awake_seconds_total[1h])` |
| Documents, storage | `roll_search_documents`, `roll_search_stored_bytes` |

Use a `rate` window of 2 minutes or more: the counters move once a minute.

## 2c. Datadog

Use the Agent's OpenMetrics check. In `conf.d/openmetrics.d/conf.yaml`:

```yaml
instances:
  - openmetrics_endpoint: https://api.roll.sh/v1/search/clusters/srch_…/metrics/prometheus
    namespace: roll
    metrics:
      - roll_search_.*
    headers:
      Authorization: Bearer rlt_…
    min_collection_interval: 60
```

Add one instance for each cluster. The metrics arrive under the `roll.` namespace. Counters come
in as `.count` metrics and the latency histogram's buckets as `.bucket` metrics.
`histogram_buckets_as_distributions: true` turns the buckets into a distribution, which gives
percentiles in Datadog.

## What the scrape holds

Every sample has the labels `cluster` (the name) and `cluster_id`.

| Metric | Type | What |
| --- | --- | --- |
| `roll_search_requests_total` | counter | requests the cluster answered, by `kind` (`search`, `index`, `other`) and `outcome` (`ok`, `client_error`, `server_error`, `rejected`: a 429) |
| `roll_search_request_duration_seconds` | histogram | latency of the requests that ran, by `kind`, from 1 ms to 10 s |
| `roll_search_request_cpu_seconds_total` | counter | CPU the cluster's requests took, embedding excluded |
| `roll_search_inference_cpu_seconds_total` | counter | CPU spent embedding the cluster's inputs |
| `roll_search_awake_seconds_total` | counter | seconds the cluster was loaded |
| `roll_search_awake` | gauge | 1 while the cluster is loaded, 0 while it sleeps |
| `roll_search_requests_in_flight` | gauge | requests running now (only while awake) |
| `roll_search_documents` | gauge | documents, nested ones included |
| `roll_search_indices` | gauge | indices |
| `roll_search_stored_bytes` | gauge | bytes stored (what storage is billed on) |

How to read them:

- **The counters start again at 00:00 UTC**, and their `_created` sample says when.
  `rate()`, `increase()` and Datadog's counts treat this as a counter reset.
- **The counters lag by up to a minute.** They come from what roll has written down, so they only
  rise during the day, whichever node answers the scrape. The Performance tab also shows the
  minute in progress.
- **Latency buckets read slightly low.** roll keeps latency in log buckets 12.5% wide. A request
  counts under a bound only when its whole log bucket is under it. So a bound may leave out
  requests that took a little less than it, but never counts a slower one. There's no `_sum` or
  `_count`. The `+Inf` bucket holds the number of requests that ran (a 429 at the door has no
  latency).
- **A scrape never wakes a sleeping cluster** and costs it nothing.

## Push over OTLP: metrics, slow logs and the audit log

A cluster can also push to an OpenTelemetry collector: its metrics once a minute, and its slow
log and security audit log as they're written, over OTLP/HTTP (JSON, or protobuf where a
collector needs it). Set it per cluster with
the collector's base URL, the one you'd give `OTEL_EXPORTER_OTLP_ENDPOINT`: roll adds
`/v1/metrics` and `/v1/logs`. A cluster can push to up to four collectors, and send metrics and
logs to URLs of their own ([More than one collector](#more-than-one-collector)).

In the dashboard: open the cluster's **Performance** tab (in **Operate**). Under **Export**, select
**Set up push**, then:

1. Enter the collector's URL.
2. Select the streams to send.
3. Add the collector's headers (its key). Header values are write-only: the panel shows only their
   names.
4. Select **Start pushing**.

From a terminal, `roll search export set` reads the headers from a file or from stdin, one
`Name: value` a line, so the key never goes on a command line:

```sh
printf 'Authorization: Bearer %s\n' "$COLLECTOR_KEY" | roll search export set srch_… --url https://otlp.example.com:4318 --header-file -
```

Or over the API:

```sh
curl -X PUT https://api.roll.sh/v1/search/clusters/srch_…/export \
  -H "Authorization: Bearer rlt_…" -H "Content-Type: application/json" \
  -d '{"url": "https://otlp.example.com:4318", "headers": {"Authorization": "Bearer <collector key>"}}'
```

- **Who can set it.** Setting or stopping an export takes `admin` on the cluster, since it sends
  the slow log (queries and document sources) and the audit log out of roll. Reading its state
  takes `read`, and a test send takes `write`.
- **The collector** has to be on a public address over https. roll checks the URL when you set
  it and the address it resolves to on every send, and never follows a redirect.
- **Headers** (`headers`, at most 8) carry the collector's key. roll seals them and never answers
  them back: `GET …/export` shows their names only, and the URL without its query. Leave
  `headers` out when you change something else on the same collector and the ones it has stay.
  Moving the export to another collector (another scheme, host or port) needs that collector's
  headers in the same call (`{}` for none; in the dashboard, **Replace headers**; with the CLI,
  `--header-file` or `--no-headers`): a key is only ever sent where it was given for. A
  new path on the same host keeps them, which suits collectors that tell tenants apart by host
  or key. Behind a gateway that tells tenants apart by path, give the headers again whenever you
  change the path.
- **Streams** (`streams`) are `metrics`, `slowlog` and `audit`, all three on a new export. A
  change that leaves `streams` out keeps the ones it has. A stream you turn on starts from that
  moment.
- **Encoding** (`encoding`) is `json` or `protobuf`: OTLP/HTTP JSON (the default, which most
  collectors take) or OTLP/HTTP protobuf (`Content-Type: application/x-protobuf`), what
  `OTEL_EXPORTER_OTLP_PROTOCOL` calls `http/json` and `http/protobuf`. Both carry the same
  records. Select **Protobuf** under **Encoding** in the dashboard, or pass `--encoding protobuf`,
  for an intake that takes only that, such as [Datadog's logs intake](#datadog). A change that
  leaves `encoding` out keeps the one the target has. roll doesn't push over gRPC.

### More than one collector

A cluster can push to up to four collectors. Each is a *target* with a name (`a-z`, `0-9` and
`-`), its own URL, headers and streams, and its own place in each stream: one collector that
fails holds only its own batches, and the others go on. The calls above act on the target named
`default`; name another with `?target=<name>` on each call (`--target <name>` with the CLI). In
the dashboard, select **Add a collector**.

```sh
printf 'Authorization: Bearer %s\n' "$SECOND_KEY" | roll search export set srch_… --target backup --url https://otlp.backup.example.com --header-file -
roll search export get srch_…   # every target
```

`GET …/export` answers `targets`, every target with its streams' state, `export`, the one
`?target=` names, and `other_targets`, how many push besides it. A fifth target is refused
(409); remove one first (`DELETE …/export?target=<name>`, `roll search export delete srch_…
--target <name>`). A query parameter other than `target` is refused (400), so a misspelt one
never acts on `default`.

Upgrade the `roll` CLI (and reload the dashboard) before you add a second target. An older one
reads only `default`: it prints "no export" for a cluster whose only targets have other names,
while they push, and its `delete` stops only `default`. Its `--json` still shows
`other_targets`. A change that leaves `streams` out now keeps the target's streams, so an older
CLI's `set` without `--streams` no longer turns all three back on: give `--streams` with it.

Some intakes take a signal at a URL whose path isn't OTLP's `/v1/metrics` or `/v1/logs`, each
with its headers. Set each as a target whose URL is used as is (`"exact": true`, `--exact`, or
**Use the URL as is** in the dashboard), as `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` and
`OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` would be: roll adds nothing to the path. Such a URL takes one
signal, so its streams are `metrics` alone, or `slowlog` and/or `audit`. A change that leaves
`exact` out (`roll search export set` without `--exact` or `--no-exact`) keeps what the target
has. A test to a target that sends metrics alone goes as one metric point
(`roll.search.export.test`) instead of a log record.

What arrives:

| Stream | OTLP | What |
| --- | --- | --- |
| `metrics` | `roll.search.requests` (sum, delta, monotonic) | requests per finished minute, by `kind` and `outcome`, as the scrape's counter |
| `metrics` | `roll.search.request.duration` (histogram, delta, seconds) | latency per finished minute, by `kind`, the scrape's bounds |
| `slowlog` | log records, scope `roll.search.slowlog` | each slow log entry, its Elasticsearch fields as attributes |
| `audit` | log records, scope `roll.search.audit` | each audit entry (`authentication_failed`, `access_denied`, …), its fields as attributes and who did it through roll as `roll.actor` |

Every batch's resource has `service.name=roll-search`, `roll.search.cluster` (the name) and
`roll.search.cluster_id`. A minute is sent two minutes after it ends, once every node has handed
it over. Log records go after the next metering pass (about a minute).

### Check that it works

In the dashboard, select **Send test** under **Export**. The panel shows whether the collector took
the record, and each stream's state, last delivery, last error and the records sent. From a
terminal:

```sh
roll search export test srch_…   # waits for the collector's answer; fails if it refuses
roll search export get srch_…
```

Or over the API:

```sh
curl -X POST https://api.roll.sh/v1/search/clusters/srch_…/export/test -H "Authorization: Bearer rlt_…"
curl https://api.roll.sh/v1/search/clusters/srch_…/export -H "Authorization: Bearer rlt_…"
```

The test sends one log record (`roll search export test`) at once, and `test` in the answer says
whether the collector took it. The export's `status` is `ok`, `failing` (a stream is held) or
`paused`, and each stream shows its `state` (`ok`, `partial`, `error`, `paused`),
`last_success_at`, `last_error` (the collector's own words, without your headers' values),
`failures` in a row, `retry_at`, and the `records` and `bytes` sent so far.

### When the collector fails

A batch the collector refuses is held and sent again later: 30 seconds after the first failure,
then three times longer each time, up to six hours, or as long as a 429's or 503's `Retry-After`
asks. Nothing behind it is skipped. Setting the export again (the same body is enough) tries at
once. A batch that can't be put together (an audit object that won't read) is held the same way,
and its stream says why. A batch the collector took only in part (OTLP's `partialSuccess`) isn't
sent again, as OTLP asks; `rejected` counts what it dropped.

A batch the collector calls too large (413) is halved and sent again at once, down to a single
record, and batches grow back to full size as the collector takes them. A batch the collector
will never take (a 400 for its content, or a single record it still calls too large) holds its
stream until the cluster's admin moves it past exactly that batch, which the collector then
never gets (whatever came in after it is sent as usual):

In the dashboard, select **Skip held batch** on the stream and confirm. From a terminal, run
`roll search export skip srch_… slowlog`. Over the API:

```sh
curl -X POST https://api.roll.sh/v1/search/clusters/srch_…/export/streams/slowlog/skip -H "Authorization: Bearer rlt_…"
```

The answer, and the cluster's audit log, say how many records were skipped and up to where.
roll never skips a batch on its own.

To stop pushing to a collector, select **Remove** on it under **Export**, or run
`roll search export delete srch_…` (`DELETE …/export`; `--target <name>` and `?target=<name>`
for another target than `default`). Each of its streams' places goes with it: a target set again
starts from then. The other targets go on.

The export keeps its place in each stream in roll's catalog, so a restart or a move of the cluster
to another node carries on from the last batch the collector took. Delivery is at least once: a
node that stops between sending a batch and writing down that it was taken sends it again about
two minutes later, so a collector may see a batch twice. What the export can miss:

- roll keeps the newest 500 slow log entries per cluster, and 24 hours of minutes: an export
  further behind than that loses the oldest;
- the audit log keeps 7 days and 32 MiB per cluster: an export further behind loses what it
  dropped, and an audit object that object storage took more than 10 minutes to write is past
  the export's place;
- a stream turned off and on again starts from then.

A pass gives each target about 45 seconds (plus the send under way when they run out), so a
slow collector only delays its own target, and the stream that goes first changes every minute,
so one stream's backlog doesn't hold the others back. A cluster's targets run side by side and
take one of a node's places together, so a cluster with four slow collectors holds up no more
of other clusters' exports than a cluster with one.
A cluster that isn't awake has its audit log looked at every 10 minutes.

A sleeping cluster isn't woken to export: what it wrote before it slept goes, from the catalog and
object storage, and nothing new comes until it wakes. If the person or token that set the export
can no longer administer the cluster, the export pauses (`status: paused`, and `paused` says why)
until they can again; each stream keeps what it holds meanwhile, a batch held for a skip too.
The operator's never pauses.

### OpenTelemetry Collector

```yaml
receivers:
  otlp:
    protocols:
      http:
        endpoint: 0.0.0.0:4318
        tls:
          cert_file: /etc/otelcol/tls.crt
          key_file: /etc/otelcol/tls.key
        auth:
          authenticator: bearertokenauth
extensions:
  bearertokenauth:
    token: <collector key>
exporters:
  debug: {}
service:
  extensions: [bearertokenauth]
  pipelines:
    metrics: { receivers: [otlp], exporters: [debug] }
    logs: { receivers: [otlp], exporters: [debug] }
```

Point the export at `https://<collector host>:4318` with `{"Authorization": "Bearer <collector key>"}`.
Swap `debug` for your exporters. The metrics are deltas: a Prometheus-based backend wants
cumulative ones, which the `deltatocumulative` processor makes.

### Grafana Alloy and Grafana Cloud

Grafana Cloud's OTLP endpoint takes the export directly. Use the URL and instance id from your
stack's **OpenTelemetry** page and a Cloud access policy token:

```json
{"url": "https://otlp-gateway-prod-eu-west-2.grafana.net/otlp",
 "headers": {"Authorization": "Basic <base64 of instance-id:token>"}}
```

Or receive in your own Alloy, and turn the deltas into the cumulative series Mimir and Prometheus
expect:

```alloy
otelcol.receiver.otlp "roll" {
  http {
    endpoint = "0.0.0.0:4318"
    tls {
      cert_file = "/etc/alloy/tls.crt"
      key_file  = "/etc/alloy/tls.key"
    }
    auth = otelcol.auth.bearer.roll.handler
  }
  output {
    metrics = [otelcol.processor.deltatocumulative.roll.input]
    logs    = [otelcol.exporter.loki.default.input]
  }
}

otelcol.auth.bearer "roll" {
  token = "<collector key>"
}

otelcol.processor.deltatocumulative "roll" {
  output { metrics = [otelcol.exporter.prometheus.default.input] }
}
```

Leave the `metrics` stream out (`"streams": ["slowlog", "audit"]`) if you already scrape the
cluster as above. Sending both counts the same requests twice.

### Datadog

Datadog's agentless OTLP intakes are on one host per site, at OTLP's own paths
(`https://otlp.<site>/v1/metrics` and `/v1/logs`), and take your API key as the `dd-api-key`
header.

**Metrics.** The [metrics intake](https://docs.datadoghq.com/opentelemetry/setup/otlp_ingest/metrics/)
takes OTLP/JSON, and it wants the delta sums and histograms roll sends. Push the metrics stream
straight to it, as one plain target (no `--exact`):

```sh
printf 'dd-api-key: %s\n' "$DD_API_KEY" | roll search export set srch_… --target datadog \
  --url https://otlp.datadoghq.com --streams metrics --header-file -
roll search export test srch_… --target datadog
```

Use your site's host (`otlp.datadoghq.eu`, `otlp.us5.datadoghq.com`, …). The test sends one
metric point, `roll.search.export.test`, which Datadog counts as a custom metric. Leave this
target out if you already scrape the cluster with Datadog's OpenMetrics check: both count the
same requests.

**Logs.** Datadog's
[logs intake](https://docs.datadoghq.com/opentelemetry/setup/otlp_ingest/logs/) takes OTLP's
protobuf encoding over HTTP, not its JSON. Push the slow log and the audit log straight to it
from a second target whose encoding is protobuf:

```sh
printf 'dd-api-key: %s\n' "$DD_API_KEY" | roll search export set srch_… --target datadog-logs \
  --url https://otlp.datadoghq.com --streams slowlog,audit --encoding protobuf --header-file -
roll search export test srch_… --target datadog-logs
```

Or over the API:

```sh
curl -X PUT 'https://api.roll.sh/v1/search/clusters/srch_…/export?target=datadog-logs' \
  -H "Authorization: Bearer rlt_…" -H "Content-Type: application/json" \
  -d '{"url": "https://otlp.datadoghq.com", "streams": ["slowlog", "audit"], "encoding": "protobuf", "headers": {"dd-api-key": "<api key>"}}'
```

The test sends one log record (`roll search export test`), and fails with Datadog's answer if the
intake refuses it: a 403 means the host isn't your site's. Datadog's optional
`dd-otel-log-config` header goes in the header file beside `dd-api-key`.

The metrics intake takes protobuf too, so one target can carry all three streams instead of the
two above: set it without `--streams`, with `--encoding protobuf`. Its test then goes as a log
record.

You can still send through the Datadog Agent (7.x,
`otlp_config.receiver.protocols.http.endpoint: 0.0.0.0:4318` in `datadog.yaml`, behind a TLS
proxy) or an OpenTelemetry Collector with the `datadog` exporter, in either encoding.
