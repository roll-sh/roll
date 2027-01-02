//! One environment's meter: what the proxy and the reaper see, gathered per minute into a
//! [`MinuteRow`] (metrics) and a [`UsageAdd`] (metering). Latency is a fixed-bucket histogram,
//! so a minute costs the same however busy it was.

use crate::store::{MinuteRow, UsageAdd};
use serde::Serialize;

/// Upper bounds of the latency buckets, in milliseconds (the last is everything slower).
const BUCKETS_MS: [f64; 16] = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 300.0, 500.0, 1000.0, 2000.0, 5000.0, 10_000.0, 30_000.0, f64::INFINITY];

#[derive(Clone, Debug, Default)]
pub struct Minute {
    pub minute: i64,
    pub requests: i64,
    pub errors: i64,
    hist: [u64; 16],
    /// What's metered: what was measured, and what the instances nothing measures were given.
    pub cpu_seconds: f64,
    pub gb_seconds: f64,
    /// The measured part of `cpu_seconds`, and the most memory measured.
    cpu_measured: f64,
    pub memory_max: i64,
    pub instances_max: i64,
    pub cold_starts: i64,
    pub cold_ms_sum: f64,
    pub egress_bytes: i64,
    pub build_seconds: f64,
    /// Requests that found every instance busy at `max_instances` (saturation).
    pub over_capacity: i64,
}

impl Minute {
    fn new(minute: i64) -> Minute {
        Minute { minute, ..Default::default() }
    }

    fn quantile(&self, q: f64) -> f64 {
        let total: u64 = self.hist.iter().sum();
        if total == 0 {
            return 0.0;
        }
        let want = (total as f64 * q).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (i, n) in self.hist.iter().enumerate() {
            seen += n;
            if seen >= want {
                // The last bucket has no upper bound: report its lower one.
                return if BUCKETS_MS[i].is_finite() { BUCKETS_MS[i] } else { BUCKETS_MS[i - 1] };
            }
        }
        BUCKETS_MS[14]
    }

    pub fn row(&self) -> MinuteRow {
        MinuteRow {
            minute: self.minute,
            requests: self.requests,
            errors: self.errors,
            p50_ms: self.quantile(0.5),
            p95_ms: self.quantile(0.95),
            p99_ms: self.quantile(0.99),
            // Cores used on average over the minute, as measured.
            cpu: self.cpu_measured / 60.0,
            memory_bytes: self.memory_max,
            instances: self.instances_max,
            cold_starts: self.cold_starts,
            cold_start_ms: if self.cold_starts > 0 { self.cold_ms_sum / self.cold_starts as f64 } else { 0.0 },
            egress_bytes: self.egress_bytes,
            over_capacity: self.over_capacity,
        }
    }

    pub fn usage(&self) -> UsageAdd {
        UsageAdd { cpu_seconds: self.cpu_seconds, gb_seconds: self.gb_seconds, requests: self.requests, egress_bytes: self.egress_bytes, build_seconds: self.build_seconds, stored_gb_hours: 0.0 }
    }

    fn is_empty(&self) -> bool {
        self.requests == 0 && self.egress_bytes == 0 && self.cpu_seconds == 0.0 && self.gb_seconds == 0.0 && self.cold_starts == 0 && self.instances_max == 0 && self.build_seconds == 0.0
    }
}

/// A finished minute as the gauges a search drain's metrics data stream gets
/// (docs/apps/README.md, "Log drains"): the scraper endpoint's names where they say the same
/// thing, each with its unit in its name. Latency is left out of a minute without requests, the
/// cold start time out of one without cold starts, and CPU and memory where nothing measured the
/// instances: a 0 there would read as a measurement.
pub fn gauges(r: &MinuteRow) -> Vec<(&'static str, f64)> {
    let mut g = vec![("roll_apps_requests_per_minute", r.requests as f64), ("roll_apps_errors_per_minute", r.errors as f64)];
    if r.requests > 0 {
        g.extend([("roll_apps_latency_p50_ms", r.p50_ms), ("roll_apps_latency_p95_ms", r.p95_ms), ("roll_apps_latency_p99_ms", r.p99_ms)]);
    }
    if r.measured() {
        g.extend([("roll_apps_cpu_cores", r.cpu), ("roll_apps_memory_bytes", r.memory_bytes as f64)]);
    }
    g.extend([("roll_apps_instances", r.instances as f64), ("roll_apps_cold_starts_per_minute", r.cold_starts as f64)]);
    if r.cold_starts > 0 {
        g.push(("roll_apps_cold_start_ms", r.cold_start_ms));
    }
    g.extend([("roll_apps_egress_bytes_per_minute", r.egress_bytes as f64), ("roll_apps_over_capacity_per_minute", r.over_capacity as f64)]);
    g
}

/// The current minute, and the minutes that ended and wait to be written.
#[derive(Default)]
pub struct Meter {
    cur: Option<Minute>,
    done: Vec<Minute>,
}

impl Meter {
    fn at(&mut self, minute: i64) -> &mut Minute {
        if self.cur.as_ref().is_some_and(|m| m.minute != minute) {
            let m = self.cur.take().expect("some");
            if !m.is_empty() {
                self.done.push(m);
            }
        }
        self.cur.get_or_insert_with(|| Minute::new(minute))
    }

    pub fn request(&mut self, now_ms: i64, latency_ms: f64, status: u16, egress: u64) {
        let m = self.at(now_ms / 60_000);
        m.requests += 1;
        if status >= 500 {
            m.errors += 1;
        }
        let i = BUCKETS_MS.iter().position(|b| latency_ms <= *b).unwrap_or(15);
        m.hist[i] += 1;
        m.egress_bytes += egress as i64;
    }

    /// What went out of a connection that goes on.
    pub fn egress(&mut self, now_ms: i64, bytes: u64) {
        self.at(now_ms / 60_000).egress_bytes += bytes as i64;
    }

    /// A request given to an instance already at its concurrency, every one being busy at
    /// `max_instances`: what saturation counts.
    pub fn over_capacity(&mut self, now_ms: i64) {
        self.at(now_ms / 60_000).over_capacity += 1;
    }

    pub fn cold_start(&mut self, now_ms: i64, ms: f64) {
        let m = self.at(now_ms / 60_000);
        m.cold_starts += 1;
        m.cold_ms_sum += ms;
    }

    /// What the instances used over the last `seconds`.
    pub fn sample(&mut self, now_ms: i64, cpu_seconds: f64, memory_bytes: u64, seconds: f64, instances: usize) {
        let m = self.at(now_ms / 60_000);
        m.cpu_seconds += cpu_seconds;
        m.cpu_measured += cpu_seconds;
        m.gb_seconds += memory_bytes as f64 / 1e9 * seconds;
        m.memory_max = m.memory_max.max(memory_bytes as i64);
        m.instances_max = m.instances_max.max(instances as i64);
    }

    /// What instances nothing can measure (Fargate's) were given over the last `seconds`: metered,
    /// and never told as what they used (a memory at its limit reads as an app about to fail).
    pub fn given(&mut self, now_ms: i64, cpu_seconds: f64, memory_bytes: u64, seconds: f64) {
        let m = self.at(now_ms / 60_000);
        m.cpu_seconds += cpu_seconds;
        m.gb_seconds += memory_bytes as f64 / 1e9 * seconds;
    }

    pub fn build(&mut self, now_ms: i64, seconds: f64) {
        self.at(now_ms / 60_000).build_seconds += seconds;
    }

    /// Minutes that ended (and, with `all`, the current one too), to write.
    pub fn take(&mut self, now_ms: i64, all: bool) -> Vec<Minute> {
        self.at(now_ms / 60_000);
        let mut out = std::mem::take(&mut self.done);
        if all && let Some(m) = self.cur.take().filter(|m| !m.is_empty()) {
            out.push(m);
        }
        out
    }

    /// The current minute so far (live numbers for the API, merged over the stored ones).
    pub fn current(&self) -> Option<MinuteRow> {
        self.cur.as_ref().filter(|m| !m.is_empty()).map(Minute::row)
    }
}

/// The minutes of the routes an objective names (`slo.routes`), counted as their requests are
/// answered (where the access line is written) and written each minute beside the environment's.
#[derive(Default)]
pub struct RouteMeter {
    minutes: std::collections::HashMap<(i64, String), Minute>,
}

impl RouteMeter {
    /// A request to the route `label` (`POST /api/checkout`).
    pub fn request(&mut self, now_ms: i64, label: String, latency_ms: f64, status: u16) {
        let minute = now_ms / 60_000;
        let m = self.minutes.entry((minute, label)).or_insert_with(|| Minute::new(minute));
        m.requests += 1;
        if status >= 500 {
            m.errors += 1;
        }
        let i = BUCKETS_MS.iter().position(|b| latency_ms <= *b).unwrap_or(15);
        m.hist[i] += 1;
    }

    /// The minutes that ended (and, with `all`, the current ones too), to write: each route's
    /// label and its minute's requests, 5xx and p95.
    pub fn take(&mut self, now_ms: i64, all: bool) -> Vec<(String, MinuteRow)> {
        let now = now_ms / 60_000;
        let done: Vec<(i64, String)> = self.minutes.keys().filter(|(m, _)| all || *m < now).cloned().collect();
        let mut out: Vec<(String, MinuteRow)> = done.into_iter().filter_map(|k| self.minutes.remove(&k).map(|m| (k.1, m.row()))).collect();
        out.sort_by(|a, b| (a.1.minute, &a.0).cmp(&(b.1.minute, &b.0)));
        out
    }
}

/// A month's hours, as storage is priced (365 × 24 / 12).
const HOURS_A_MONTH: f64 = 730.0;

/// The prices of a second of real use (docs/apps/README.md, "Prices").
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Prices {
    pub cpu_second: f64,
    pub gb_second: f64,
    pub egress_gb: f64,
    pub build_minute: f64,
    /// A GB-month stored: logs kept past the first week (an environment's 30 or 90 days) and
    /// build caches.
    pub stored_gb_month: f64,
}

impl Default for Prices {
    fn default() -> Self {
        Prices { cpu_second: 0.000012, gb_second: 0.000004, egress_gb: 0.05, build_minute: 0.005, stored_gb_month: 0.10 }
    }
}

impl Prices {
    pub fn cost(&self, u: &UsageAdd) -> f64 {
        u.cpu_seconds * self.cpu_second + u.gb_seconds * self.gb_second + u.egress_bytes as f64 / 1e9 * self.egress_gb + u.build_seconds / 60.0 * self.build_minute + u.stored_gb_hours / HOURS_A_MONTH * self.stored_gb_month
    }

    /// What a service run as `run` costs at most (`POST /v1/apps/quote`; Supabase's cost
    /// confirmation, PlanetScale's): instances are metered on what they use, so an instance's
    /// hour at its whole CPU and memory (its sidecars' too) is the ceiling. Nothing runs while it
    /// sleeps; `min_instances` always do (a cron service's only while a run is on).
    pub fn quote(&self, run: &crate::model::Run) -> serde_json::Value {
        let round = |x: f64| (x * 10_000.0).round() / 10_000.0;
        let cpu = run.cpu + run.sidecars.iter().map(|s| s.cpu).sum::<f64>();
        let mb = run.memory_mb as f64 + run.sidecars.iter().map(|s| s.memory_mb as f64).sum::<f64>();
        let hour = cpu * 3600.0 * self.cpu_second + mb * 1_048_576.0 / 1e9 * 3600.0 * self.gb_second;
        let floor = if run.kind == crate::model::RunType::Cron { 0 } else { run.min_instances };
        // Floors by the clock: the highest of them, for the hours it holds (as a ceiling).
        let busiest = run.schedule_scale.iter().map(|w| w.min_instances).max().unwrap_or(0).max(floor);
        serde_json::json!({
            "instance_hour": round(hour),
            "idle_hour": round(hour * floor as f64),
            "scheduled_idle_hour": (busiest > floor).then(|| round(hour * busiest as f64)),
            "month": { "least": round(hour * floor as f64 * HOURS_A_MONTH), "most": round(hour * run.max_instances as f64 * HOURS_A_MONTH) },
            "scales_to_zero": floor == 0,
            "currency": "USD",
            "note": "a ceiling: instances are metered on the CPU and memory they use, at most these; egress, builds and stored logs are extra (prices)",
            "prices": self,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minutes_roll_over_and_idle_costs_nothing() {
        let mut m = Meter::default();
        for i in 0..100 {
            m.request(60_000, if i < 95 { 4.0 } else { 800.0 }, if i == 0 { 502 } else { 200 }, 1000);
        }
        m.cold_start(60_000, 420.0);
        m.sample(60_500, 0.3, 200_000_000, 1.0, 1);
        assert!(m.take(61_000, false).is_empty(), "the minute is still going");
        let done = m.take(120_000, false);
        assert_eq!(done.len(), 1);
        let row = done[0].row();
        assert_eq!((row.requests, row.errors, row.cold_starts), (100, 1, 1));
        assert_eq!((row.p50_ms, row.p99_ms), (5.0, 1000.0));
        let p = Prices::default();
        assert!(p.cost(&done[0].usage()) > 0.0);
        // Instances nothing measures are metered by what they were given, and not said to use it.
        m.sample(120_500, 0.0, 0, 1.0, 1);
        m.given(120_500, 0.5, 512 << 20, 1.0);
        let done = m.take(180_000, false);
        assert!(p.cost(&done[0].usage()) > 0.0);
        assert_eq!((done[0].row().cpu, done[0].row().memory_bytes, done[0].row().measured()), (0.0, 0, false));
        // A minute where nothing ran isn't even written.
        m.sample(180_000, 0.0, 0, 0.0, 0);
        assert!(m.take(240_000, true).is_empty());
        assert_eq!(p.cost(&UsageAdd::default()), 0.0);
        // A route's minutes are counted apart, and taken once they're finished.
        let mut m = super::RouteMeter::default();
        m.request(60_000, "POST /checkout/:id".into(), 40.0, 500);
        m.request(61_000, "POST /checkout/:id".into(), 60.0, 200);
        m.request(62_000, "/api/*".into(), 120.0, 200);
        m.request(125_000, "/api/*".into(), 80.0, 200);
        let rows: Vec<(String, i64, i64, i64)> = m.take(125_000, false).into_iter().map(|(r, x)| (r, x.minute, x.requests, x.errors)).collect();
        assert_eq!(rows, [("/api/*".to_string(), 1, 1, 0), ("POST /checkout/:id".to_string(), 1, 2, 1)]);
        assert!(m.take(125_000, false).is_empty(), "taken once");
        assert_eq!(m.take(125_000, true).len(), 1, "a shutdown takes the current one too");
    }
}
