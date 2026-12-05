//! A cluster's metrics as a Prometheus scrape target (`GET /v1/search/clusters/{id}/metrics/prometheus`;
//! docs/search/guides/metrics-prometheus-datadog.md): the numbers the Performance tab and the
//! cluster's overview show, in the OpenMetrics 1.0 text format, for Prometheus, Grafana Alloy,
//! Datadog's OpenMetrics check or anything else that scrapes.
//!
//! - **Counters count since 00:00 UTC** and start again there, each with its `_created` sample
//!   saying so (what `rate()` and Datadog's monotonic counts expect of a restart). They're read
//!   from the catalog only, never from what the node holds before its next metering pass, so they
//!   only ever go up within a day, on whichever node answers: a scrape lags by at most one pass
//!   (a minute in rolld).
//! - **Latency** is a histogram of the request metrics' log buckets folded into fixed bounds: a
//!   log bucket counts under a bound once it ends there, so a bound reads up to one log bucket
//!   (about 12%) low, never high. It has no `_sum` (roll keeps none), so no `_count` either:
//!   the `+Inf` bucket is the count.
//! - **A scrape never wakes the cluster**, and costs one read of today's hour buckets (at most
//!   24 rows) and its usage rows.

use crate::control::{Control, Result};
use crate::store::SearchCluster;
use search_server::metrics::{KINDS, KindStats, Stats};
use std::fmt::Write as _;

/// The answer's `Content-Type`.
pub const CONTENT_TYPE: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";

/// The latency histogram's bounds, in seconds.
const BOUNDS_S: [f64; 13] = [0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

/// What a scrape shows of one cluster.
pub struct Scrape<'a> {
    pub cluster: &'a SearchCluster,
    /// 00:00 UTC today, unix seconds: when every counter started.
    pub since: i64,
    /// Today's request metrics, every hour merged.
    pub stats: Stats,
    pub loaded: bool,
    pub in_flight: Option<u64>,
    pub docs: i64,
    pub loaded_seconds: i64,
    pub request_cpu_seconds: f64,
    pub inference_cpu_seconds: f64,
}

impl Control {
    /// Cluster `id`'s scrape (see the module docs).
    pub async fn openmetrics(&self, id: &str) -> Result<String> {
        let c = self.get(id).await?;
        let now = crate::control::now();
        let since = now - now.rem_euclid(86_400);
        let mut stats = Stats::default();
        for (_, s) in self.store.metrics_since(&c.id, 3600, since).await? {
            stats.merge(&s);
        }
        let usage = self.store.usage_since(&c.id, since, now).await?;
        let (mut loaded, mut in_flight, mut docs) = (false, None, c.docs);
        if let Some(l) = self.node.get_loaded(&c.name) {
            loaded = true;
            in_flight = Some(l.in_flight() as u64);
            let f = crate::meter::engine_figures(&l.cluster);
            if f.complete_for_display() {
                docs = f.docs as i64;
            }
        }
        Ok(render(&Scrape {
            cluster: &c,
            since,
            stats,
            loaded,
            in_flight,
            docs,
            loaded_seconds: usage.loaded_seconds,
            request_cpu_seconds: usage.request_cpu_seconds,
            inference_cpu_seconds: usage.inference_cpu_seconds,
        }))
    }
}

/// A label value, escaped as OpenMetrics asks (`\\`, `\"`, `\n`).
fn escape(v: &str) -> String {
    v.replace('\\', r"\\").replace('"', "\\\"").replace('\n', r"\n")
}

/// The scrape's text.
pub fn render(s: &Scrape) -> String {
    let c = s.cluster;
    let base = format!("cluster=\"{}\",cluster_id=\"{}\"", escape(&c.name), escape(&c.id));
    let mut o = String::new();
    let family = |o: &mut String, name: &str, kind: &str, unit: Option<&str>, help: &str| {
        let _ = writeln!(o, "# TYPE {name} {kind}");
        if let Some(u) = unit {
            let _ = writeln!(o, "# UNIT {name} {u}");
        }
        let _ = writeln!(o, "# HELP {name} {help}");
    };
    let counter = |o: &mut String, name: &str, labels: &str, v: f64| {
        let _ = writeln!(o, "{name}_total{{{labels}}} {v}");
        let _ = writeln!(o, "{name}_created{{{labels}}} {}", s.since);
    };

    family(&mut o, "roll_search_requests", "counter", None, "Requests the cluster answered since 00:00 UTC, by kind and outcome.");
    for k in KINDS {
        let ks = s.stats.kind(k);
        for (outcome, n) in [("ok", ks.ok), ("client_error", ks.client_errors), ("server_error", ks.server_errors), ("rejected", ks.rejected)] {
            counter(&mut o, "roll_search_requests", &format!("{base},kind=\"{}\",outcome=\"{outcome}\"", k.name()), n as f64);
        }
    }

    family(&mut o, "roll_search_request_duration_seconds", "histogram", Some("seconds"), "Latency of the requests that ran since 00:00 UTC, by kind; the +Inf bucket is their count.");
    for k in KINDS {
        histogram(&mut o, &format!("{base},kind=\"{}\"", k.name()), s.stats.kind(k), s.since);
    }

    family(&mut o, "roll_search_awake_seconds", "counter", Some("seconds"), "Seconds the cluster was loaded (awake) since 00:00 UTC.");
    counter(&mut o, "roll_search_awake_seconds", &base, s.loaded_seconds as f64);
    family(&mut o, "roll_search_request_cpu_seconds", "counter", Some("seconds"), "CPU seconds the cluster's requests took since 00:00 UTC, embedding excluded.");
    counter(&mut o, "roll_search_request_cpu_seconds", &base, s.request_cpu_seconds);
    family(&mut o, "roll_search_inference_cpu_seconds", "counter", Some("seconds"), "CPU seconds embedding the cluster's inputs took since 00:00 UTC.");
    counter(&mut o, "roll_search_inference_cpu_seconds", &base, s.inference_cpu_seconds);

    let gauge = |o: &mut String, name: &str, unit: Option<&str>, help: &str, v: f64| {
        family(o, name, "gauge", unit, help);
        let _ = writeln!(o, "{name}{{{base}}} {v}");
    };
    gauge(&mut o, "roll_search_awake", None, "1 while the cluster is loaded, 0 while it sleeps.", if s.loaded { 1.0 } else { 0.0 });
    if let Some(n) = s.in_flight {
        gauge(&mut o, "roll_search_requests_in_flight", None, "Requests running on the cluster now.", n as f64);
    }
    gauge(&mut o, "roll_search_documents", None, "Documents the cluster holds, nested ones included.", s.docs as f64);
    gauge(&mut o, "roll_search_indices", None, "Indices the cluster holds.", c.indices as f64);
    gauge(&mut o, "roll_search_stored_bytes", Some("bytes"), "Bytes the cluster stores (what storage is billed on).", c.stored_bytes as f64);
    o.push_str("# EOF\n");
    o
}

/// One kind's latency: cumulative buckets and `_created`. No `_count`: OpenMetrics has one only
/// beside a `_sum`, so the `+Inf` bucket is the count.
fn histogram(o: &mut String, labels: &str, k: &KindStats, since: i64) {
    let name = "roll_search_request_duration_seconds";
    for b in BOUNDS_S {
        let _ = writeln!(o, "{name}_bucket{{{labels},le=\"{b:?}\"}} {}", k.latency.count_le((b * 1e6).round() as u64));
    }
    let _ = writeln!(o, "{name}_bucket{{{labels},le=\"+Inf\"}} {}", k.latency.count());
    let _ = writeln!(o, "{name}_created{{{labels}}} {since}");
}
