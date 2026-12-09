//! Renewing dynamic credentials' leases while a watch runs (docs/secrets.md, "Renewing leases"):
//! `roll run --watch`, `roll secrets render --watch` and the local agent. The six runtime clients
//! follow the same schedule; `sdk/testdata/lease-schedule.json` holds the cases all of them check.

use super::{Client, Method, refused_ends_watch};
use serde_json::Value;
use tokio::time::{Duration, Instant};

/// How often a lease whose end the answer didn't say (a server before `lease_ends`) is renewed:
/// every 10 minutes, until a renewal's answer says when it ends.
pub(super) const RENEW_EVERY: Duration = Duration::from_secs(600);
const RETRY_FIRST_MS: f64 = 1000.0;
const RETRY_MAX_MS: f64 = 60_000.0;

/// The wait (ms) before renewing a lease that ends at `end`, from `now`: two thirds of the life it
/// has left (as Vault Agent's), at least a second. `None` once it has ended. Without an end, 10
/// minutes.
pub(super) fn renew_in(end: Option<i64>, now: i64) -> Option<u64> {
    match end {
        None => Some(RENEW_EVERY.as_millis() as u64),
        Some(end) if end <= now => None,
        Some(end) => Some(((end - now) as u64 * 2 / 3).max(1000)),
    }
}

/// The wait (ms) before trying a renewal again after `failures` in a row: 1 s doubling up to a
/// minute, with jitter (`random` in [0, 1): between half and all of it), at least a 429's
/// `Retry-After`, and never past half the life left, so a lease is tried several times before it
/// ends. `None` once it has ended.
pub(super) fn retry_in(failures: u32, end: Option<i64>, now: i64, retry_after: Option<u64>, random: f64) -> Option<u64> {
    let d = (RETRY_FIRST_MS * 2f64.powi(failures.saturating_sub(1).min(20) as i32)).min(RETRY_MAX_MS);
    let mut wait = (d / 2.0 + random * d / 2.0).floor() as u64;
    if let Some(after) = retry_after {
        wait = wait.max(after);
    }
    match end {
        None => Some(wait),
        Some(end) if end <= now => None,
        Some(end) => Some(wait.min(((end - now) as u64 / 2).max(1000))),
    }
}

/// Whether a renewal that failed with `status` (0: no answer) is tried again: no answer, a 429 or
/// a 5xx. Any other refusal won't change by asking again (the lease ended, can't live longer, or
/// isn't the caller's to renew): it ends when it's due.
pub(super) fn retryable(status: u16) -> bool {
    status == 0 || status == 429 || status >= 500
}

/// Whether a renewal refused with `status` means the lease can't be renewed but a new read can
/// issue another credential: a 400 (GitHub App tokens, cloud access tokens and AWS sessions don't
/// renew) or a 409 (it has ended, or would outlive its 30 days). The watch then reads its folder
/// again, at the renewal's time, well before the lease ends.
pub(super) fn rereads(status: u16) -> bool {
    status == 400 || status == 409
}

/// A lease a watch holds: its route (`…/leases/{id}`, at its own project) and when it ends (ms),
/// if the answer said.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Lease {
    pub(super) route: String,
    pub(super) end: Option<i64>,
}

/// The leases of a values answer `v`, each as its route under `list` (`…/projects/{p}/leases`).
pub(super) fn of_answer(v: &Value, list: &str) -> Vec<Lease> {
    v["leases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str())
        .map(|id| Lease { route: format!("{list}/{}", super::enc(id)), end: v["lease_ends"][id].as_i64() })
        .collect()
}

pub(super) fn routes(leases: &[Lease]) -> Vec<String> {
    leases.iter().map(|l| l.route.clone()).collect()
}

/// A watch's leases, each with when it's next renewed.
pub(super) struct Renewals {
    due: Vec<Due>,
}

struct Due {
    lease: Lease,
    at: Instant,
    failures: u32,
}

impl Renewals {
    pub(super) fn new(leases: &[Lease]) -> Renewals {
        let mut r = Renewals { due: vec![] };
        r.replace(leases);
        r
    }

    /// The leases of a new answer: those already held keep their schedule.
    pub(super) fn replace(&mut self, leases: &[Lease]) {
        let (now, ms) = (Instant::now(), super::now_ms());
        let mut old = std::mem::take(&mut self.due);
        for l in leases {
            if let Some(i) = old.iter().position(|d| d.lease.route == l.route) {
                self.due.push(old.swap_remove(i));
            } else if let Some(wait) = renew_in(l.end, ms) {
                self.due.push(Due { lease: l.clone(), at: now + Duration::from_millis(wait), failures: 0 });
            }
        }
    }

    /// When the next lease is due, if any is held.
    pub(super) fn next(&self) -> Option<Instant> {
        self.due.iter().map(|d| d.at).min()
    }

    /// Renews every lease that's due, scheduling each again from what its answer says. A renewal
    /// that got no answer, a 429 or a 5xx is tried again after a backoff, well before the lease
    /// ends; one that can't be renewed ([`rereads`]) answers `true`, for the watch to read its
    /// folder again for a fresh credential; any other refusal leaves it to end when it's due. A
    /// refusal of roll's own token is returned, for the watch to end.
    pub(super) async fn renew_due(&mut self, c: &Client<'_>, who: &str) -> anyhow::Result<bool> {
        let now = Instant::now();
        let mut reread = false;
        let mut keep = Vec::with_capacity(self.due.len());
        for mut d in std::mem::take(&mut self.due) {
            if d.at > now {
                keep.push(d);
                continue;
            }
            let route = d.lease.route.clone();
            match c.call(Method::POST, &format!("{route}/renew"), None).await {
                Ok(v) => {
                    d.lease.end = v["expires_at"].as_i64().or(d.lease.end);
                    d.failures = 0;
                    match renew_in(d.lease.end, super::now_ms()) {
                        Some(wait) => {
                            d.at = Instant::now() + Duration::from_millis(wait);
                            keep.push(d);
                        }
                        None => eprintln!("{who}: lease {route} has ended"),
                    }
                }
                Err(e) => {
                    if refused_ends_watch(&e).is_err() {
                        self.due = keep.into_iter().chain([d]).collect();
                        return Err(e);
                    }
                    let status = e.chain().find_map(|c| c.downcast_ref::<crate::ApiStatus>()).map_or(0, |s| s.status.as_u16());
                    d.failures += 1;
                    let again = if retryable(status) { retry_in(d.failures, d.lease.end, super::now_ms(), None, jitter()) } else { None };
                    let ends = d.lease.end.map(|end| format!("it ends {}", super::utc_ms(end))).unwrap_or_else(|| "it ends with its TTL".into());
                    match again {
                        Some(wait) => {
                            eprintln!("{who}: couldn't renew lease {route} ({e}); trying again in {} ({ends})", super::secs(Duration::from_millis(wait)));
                            d.at = Instant::now() + Duration::from_millis(wait);
                            keep.push(d);
                        }
                        None if rereads(status) => {
                            eprintln!("{who}: lease {route} can't be renewed ({e}); reading again for a new credential ({ends})");
                            reread = true;
                        }
                        None => eprintln!("{who}: couldn't renew lease {route} ({e}); {ends}"),
                    }
                }
            }
        }
        self.due = keep;
        Ok(reread)
    }
}

/// A number in [0, 1) for a backoff's jitter.
fn jitter() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    (std::collections::hash_map::RandomState::new().build_hasher().finish() % 1_000_000) as f64 / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases every client checks (sdk/testdata/lease-schedule.json).
    #[test]
    fn the_schedule_matches_the_clients_fixture() {
        let f: Value = serde_json::from_str(include_str!("../../../../sdk/testdata/lease-schedule.json")).unwrap();
        for c in f["renew"].as_array().unwrap() {
            assert_eq!(renew_in(c["end"].as_i64(), c["now"].as_i64().unwrap()), c["in"].as_u64(), "{c}");
        }
        for c in f["retry"].as_array().unwrap() {
            let got = retry_in(c["failures"].as_u64().unwrap() as u32, c["end"].as_i64(), c["now"].as_i64().unwrap(), c["retry_after"].as_u64(), c["random"].as_f64().unwrap());
            assert_eq!(got, c["in"].as_u64(), "{c}");
        }
        for c in f["retryable"].as_array().unwrap() {
            assert_eq!(retryable(c["status"].as_u64().unwrap() as u16), c["retry"].as_bool().unwrap(), "{c}");
            assert_eq!(rereads(c["status"].as_u64().unwrap() as u16), c["reread"].as_bool().unwrap(), "{c}");
        }
    }
}
