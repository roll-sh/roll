//! An upstream's limits and health (docs/mcp.md, "Limits and health"), all of it in memory on this
//! node, as a grant's own rate limit is (`roll_access::rate`): nothing here is shared state, and a
//! restart starts from nothing.
//!
//! - **Limits.** The operator's `calls_per_minute` and `per_caller_per_minute` are counted by the
//!   limiter a grant's rate uses, each node allowing its share (`Access::rate_share`).
//! - **Holds.** An upstream that answers 429 with `Retry-After` is left alone for that long (at
//!   most [`HOLD_MAX`]), in the lane that was refused: nothing more is sent there meanwhile.
//! - **Stats.** Calls, how they failed and how long the answered ones took, over the last
//!   [`WINDOW_MINUTES`] minutes in one-minute buckets, with the last failure and why.

use super::clip;
use roll_access::rate::{Limiter, Verdict};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The longest an upstream's own `Retry-After` is believed.
pub(super) const HOLD_MAX: Duration = Duration::from_secs(5 * 60);
/// How far back the stats an answer carries go.
pub(super) const WINDOW_MINUTES: u64 = 15;
/// Buckets of answer times: bucket `i` holds up to 2^((i+1)/4) ms (about 19% each; the last, the
/// rest: past four minutes). apps-control's `Served::lat`, for a call's longer wait.
const LAT_BUCKETS: usize = 72;
/// A last error's reason, at most.
const REASON_MAX: usize = 300;

/// How one call of an upstream's tool went.
pub(super) enum Outcome<'a> {
    /// The upstream answered a result.
    Answered(Duration),
    /// The upstream answered its own error (a result marked `isError`, or a JSON-RPC error): its
    /// words, text from outside roll.
    ToolError(Duration, &'a str),
    /// It couldn't be reached, timed out or didn't speak MCP: roll's words.
    Unreachable(&'a str),
    /// Refused before or by a limit: roll's own, a hold, or the upstream's 429. roll's words.
    Limited(&'a str),
}

/// What was counted for an upstream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Every call of a pinned tool that got as far as the limits, however it went.
    pub calls: u64,
    pub tool_errors: u64,
    pub unreachable: u64,
    pub limited: u64,
}

struct Minute {
    /// Minutes since this node's gateway started.
    at: u64,
    counts: Counts,
    lat: [u32; LAT_BUCKETS],
}

struct LastError {
    at_ms: i64,
    kind: &'static str,
    reason: String,
    /// The reason is the upstream's own words.
    outside: bool,
}

#[derive(Default)]
struct Record {
    /// The newest last, at most [`WINDOW_MINUTES`] of them.
    minutes: VecDeque<Minute>,
    /// Since this node started.
    total: Counts,
    last_error: Option<LastError>,
    /// People's enterprise sign-ins it refused (or that couldn't be traded) since this node
    /// started, and the last one: they got the Connect prompt instead.
    ema_refusals: u64,
    last_ema_refusal: Option<LastError>,
    /// What its hook decided since this node started (docs/mcp.md, "Hooks"): calls it refused,
    /// calls refused because it failed, and answers it redacted; and its last failure, in roll's
    /// words.
    hook_denied: u64,
    hook_failed: u64,
    hook_redacted: u64,
    last_hook_failure: Option<LastError>,
}

pub(super) struct Health {
    started: Instant,
    limiter: Limiter,
    /// Until when each lane is left alone.
    holds: Mutex<HashMap<String, Instant>>,
    /// By upstream id.
    records: Mutex<HashMap<String, Record>>,
}

impl Default for Health {
    fn default() -> Self {
        Health { started: Instant::now(), limiter: Limiter::default(), holds: Default::default(), records: Default::default() }
    }
}

/// The value at quantile `q` of answer times in `lat`, read between its bucket's ends by rank.
fn quantile(lat: &[u64; LAT_BUCKETS], q: f64) -> Option<f64> {
    let n: u64 = lat.iter().sum();
    if n == 0 {
        return None;
    }
    let want = ((n as f64 * q).ceil() as u64).max(1);
    let mut seen = 0;
    for (i, &c) in lat.iter().enumerate() {
        if c > 0 && seen + c >= want {
            let (lo, hi) = (if i == 0 { 0.0 } else { 2f64.powf(i as f64 / 4.0) }, 2f64.powf((i + 1) as f64 / 4.0));
            return Some(lo + (hi - lo) * (want - seen) as f64 / c as f64);
        }
        seen += c;
    }
    None
}

impl Health {
    fn minute(&self) -> u64 {
        self.started.elapsed().as_secs() / 60
    }

    /// One more call to `key` at `per_minute`: `Err` with how long to wait when it's over.
    pub(super) fn take(&self, key: &str, per_minute: u32) -> Result<(), Duration> {
        match self.limiter.check(key, per_minute, Instant::now()) {
            Verdict::Allowed { .. } => Ok(()),
            Verdict::Over { retry_after } => Err(retry_after),
        }
    }

    /// Leave a lane alone for as long as its upstream asked, within [`HOLD_MAX`]: how long that is.
    pub(super) fn hold(&self, lane: &str, asked: Duration) -> Duration {
        let held = asked.min(HOLD_MAX);
        let now = Instant::now();
        let mut holds = self.holds.lock().unwrap_or_else(|e| e.into_inner());
        if holds.len() >= super::LANES_MAX {
            holds.retain(|_, until| *until > now);
        }
        // With that many lanes held at once a new hold isn't kept: each lapses within `HOLD_MAX`.
        if holds.len() < super::LANES_MAX && !held.is_zero() {
            let until = holds.entry(lane.to_string()).or_insert(now);
            *until = (*until).max(now + held);
        }
        held
    }

    /// How much longer a lane is left alone, if it is.
    pub(super) fn held(&self, lane: &str) -> Option<Duration> {
        let now = Instant::now();
        let mut holds = self.holds.lock().unwrap_or_else(|e| e.into_inner());
        match holds.get(lane).map(|until| until.saturating_duration_since(now)) {
            Some(left) if !left.is_zero() => Some(left),
            Some(_) => {
                holds.remove(lane);
                None
            }
            None => None,
        }
    }

    /// Count one call of `upstream`'s.
    pub(super) fn record(&self, upstream: &str, outcome: Outcome<'_>) {
        let at = self.minute();
        let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        let r = records.entry(upstream.to_string()).or_default();
        if r.minutes.back().is_none_or(|m| m.at != at) {
            r.minutes.push_back(Minute { at, counts: Counts::default(), lat: [0; LAT_BUCKETS] });
        }
        while r.minutes.front().is_some_and(|m| m.at + WINDOW_MINUTES <= at) {
            r.minutes.pop_front();
        }
        let Some(m) = r.minutes.back_mut() else { return };
        let took = match &outcome {
            Outcome::Answered(d) | Outcome::ToolError(d, _) => Some(*d),
            _ => None,
        };
        if let Some(d) = took {
            let ms = d.as_secs_f64() * 1000.0;
            let i = if ms <= 1.0 { 0 } else { ((ms.log2() * 4.0).ceil() as usize).saturating_sub(1).min(LAT_BUCKETS - 1) };
            m.lat[i] = m.lat[i].saturating_add(1);
        }
        let failed = match outcome {
            Outcome::Answered(_) => None,
            Outcome::ToolError(_, why) => Some(("tool_error", why, true)),
            Outcome::Unreachable(why) => Some(("unreachable", why, false)),
            Outcome::Limited(why) => Some(("limited", why, false)),
        };
        for c in [&mut m.counts, &mut r.total] {
            c.calls += 1;
            match failed.map(|f| f.0) {
                Some("tool_error") => c.tool_errors += 1,
                Some("unreachable") => c.unreachable += 1,
                Some(_) => c.limited += 1,
                None => {}
            }
        }
        if let Some((kind, why, outside)) = failed {
            let at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            r.last_error = Some(LastError { at_ms, kind, reason: clip(why, REASON_MAX), outside });
        }
    }

    /// Count a person's enterprise sign-in that got no token at `upstream` (roll's words).
    pub(super) fn ema_refused(&self, upstream: &str, why: &str) {
        let at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        let r = records.entry(upstream.to_string()).or_default();
        r.ema_refusals += 1;
        r.last_ema_refusal = Some(LastError { at_ms, kind: "ema_refused", reason: clip(why, REASON_MAX), outside: false });
    }

    /// Count what `upstream`'s hook decided about a call: `denied`, `failed` (with why, roll's
    /// words) or `redacted`. Apart from `calls`: a call a hook refused before it was sent never
    /// reached the upstream.
    pub(super) fn hook(&self, upstream: &str, outcome: &str, why: Option<&str>) {
        let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        let r = records.entry(upstream.to_string()).or_default();
        match outcome {
            "denied" => r.hook_denied += 1,
            "redacted" => r.hook_redacted += 1,
            _ => {
                r.hook_failed += 1;
                let at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
                r.last_hook_failure = Some(LastError { at_ms, kind: "hook_failed", reason: clip(why.unwrap_or_default(), REASON_MAX), outside: false });
            }
        }
    }

    /// Forget a removed upstream's counts.
    pub(super) fn forget(&self, upstream: &str) {
        self.records.lock().unwrap_or_else(|e| e.into_inner()).remove(upstream);
    }

    /// An upstream's stats on this node over the window, as `GET /v1/mcp/upstreams/{id}` answers
    /// them. A last error in the upstream's own words is marked as its answers are (`upstream_text`,
    /// `outside`); one in roll's is `text`.
    pub(super) fn stats(&self, upstream: &str) -> Value {
        let at = self.minute();
        let records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        let mut counts = Counts::default();
        let mut lat = [0u64; LAT_BUCKETS];
        let record = records.get(upstream);
        for m in record.into_iter().flat_map(|r| r.minutes.iter()).filter(|m| m.at + WINDOW_MINUTES > at) {
            counts.calls += m.counts.calls;
            counts.tool_errors += m.counts.tool_errors;
            counts.unreachable += m.counts.unreachable;
            counts.limited += m.counts.limited;
            for (a, b) in lat.iter_mut().zip(m.lat.iter()) {
                *a += *b as u64;
            }
        }
        let ms = |q: f64| quantile(&lat, q).map(|v| v.round() as u64);
        let last = record.and_then(|r| r.last_error.as_ref());
        let ema = record.and_then(|r| r.last_ema_refusal.as_ref());
        json!({
            "ema_refusals": record.map_or(0, |r| r.ema_refusals),
            "last_ema_refusal": ema.map(|e| json!({ "at": e.at_ms, "text": e.reason })),
            "hook_denied": record.map_or(0, |r| r.hook_denied),
            "hook_failed": record.map_or(0, |r| r.hook_failed),
            "hook_redacted": record.map_or(0, |r| r.hook_redacted),
            "last_hook_failure": record.and_then(|r| r.last_hook_failure.as_ref()).map(|e| json!({ "at": e.at_ms, "text": e.reason })),
            "window_minutes": WINDOW_MINUTES,
            "calls": counts.calls,
            "tool_errors": counts.tool_errors,
            "unreachable": counts.unreachable,
            "limited": counts.limited,
            "p50_ms": ms(0.5),
            "p95_ms": ms(0.95),
            "last_error_at": last.map(|e| e.at_ms),
            "last_error": last.map(|e| if e.outside { json!({ "kind": e.kind, "upstream_text": e.reason, "outside": true }) } else { json!({ "kind": e.kind, "text": e.reason }) }),
        })
    }

    /// Every upstream's counts since this node started, by id: what rolld's metrics publish the
    /// change of each minute.
    pub(super) fn totals(&self) -> Vec<(String, Counts)> {
        self.records.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(id, r)| (id.clone(), r.total)).collect()
    }
}

/// An upstream's `Retry-After` as it's believed: whole seconds (the form a 429 carries; a date is
/// not read, so nothing is held for it).
pub(super) fn retry_after(value: Option<&str>) -> Option<Duration> {
    value.and_then(|v| v.trim().parse::<u64>().ok()).map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window's percentiles are read from its buckets, a hold is never longer than the bound,
    /// and a failure's reason is kept cut, marked when the words are the upstream's.
    #[test]
    fn stats_holds_and_reasons() {
        let h = Health::default();
        for ms in [10, 10, 10, 10, 10, 10, 10, 10, 10, 400] {
            h.record("mcpu_1", Outcome::Answered(Duration::from_millis(ms)));
        }
        h.record("mcpu_1", Outcome::ToolError(Duration::from_millis(10), &"x".repeat(1000)));
        let s = h.stats("mcpu_1");
        assert_eq!((s["calls"].as_u64(), s["tool_errors"].as_u64(), s["unreachable"].as_u64()), (Some(11), Some(1), Some(0)), "{s}");
        assert!((8..=12).contains(&s["p50_ms"].as_u64().unwrap()) && (300..=480).contains(&s["p95_ms"].as_u64().unwrap()), "{s}");
        assert_eq!((s["last_error"]["outside"].as_bool(), s["last_error"]["upstream_text"].as_str().map(str::len)), (Some(true), Some(REASON_MAX)), "{s}");
        h.record("mcpu_1", Outcome::Unreachable("it timed out"));
        assert_eq!(h.stats("mcpu_1")["last_error"], json!({ "kind": "unreachable", "text": "it timed out" }));
        assert_eq!(h.stats("mcpu_2")["p95_ms"], Value::Null, "nothing was timed");

        assert_eq!(h.hold("lane", Duration::from_secs(86_400)), HOLD_MAX);
        assert!(h.held("lane").is_some_and(|left| left <= HOLD_MAX) && h.held("another").is_none());
        assert_eq!((retry_after(Some(" 30 ")), retry_after(Some("Wed, 21 Oct 2026 07:28:00 GMT")), retry_after(None)), (Some(Duration::from_secs(30)), None, None));
    }
}
