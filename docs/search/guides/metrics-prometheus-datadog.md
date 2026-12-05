# A cluster's metrics in Prometheus, Grafana or Datadog

Each roll search cluster is a Prometheus scrape target. Point Prometheus, Grafana Alloy or
Datadog's OpenMetrics check at it and the numbers from the cluster's Performance tab appear next
to the rest of your systems: requests, errors, latency, CPU, awake time, documents and storage.

The endpoint is:

```
GET https://api.roll.sh/v1/search/clusters/<cluster id or name>/metrics/prometheus
Authorization: Bearer rlt_…
```

On your own roll, use its API host instead of `api.roll.sh`. The answer is OpenMetrics 1.0 text
(`application/openmetrics-text; version=1.0.0`), which Prometheus 2.5 or later, Grafana Alloy and
Datadog Agent 7 parse.

## 1. Make a token that can read one cluster

A scraper needs only `read` on the cluster. Make a token for it in the dashboard
(**Access → New token**: product Search, the cluster, Read) or from a terminal:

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

## Slow logs and the audit log

These can't be pushed out of roll yet: OTLP export of metrics, slow log entries and audit entries
to a collector you name is planned (the README's `## Next`, gap 14). Until then:

- Poll `GET …/slowlog` and `GET …/audit?from=<ms>`. Both answer JSON as Elasticsearch writes the
  entries.
- On your own roll, the operator's audit sinks (docs/permissions.md, "Audit") already stream
  everything people do to clusters through roll (`roll_control` entries, product `search`) to a
  SIEM, as signed webhooks or OTLP/HTTP logs.
