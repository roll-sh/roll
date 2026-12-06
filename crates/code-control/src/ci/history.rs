//! A check's history in one repo, and the small decision tree that reads it
//! (docs/code/ci-decisions.md, "History"): what runs first, what is retried as flaky, and what
//! a change may leave to a later stage. Pure and deterministic: the same statistics always give
//! the same answer and the same reason.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Counts are halved once a check passes this many runs, so old history fades (the statistics
/// describe roughly its last 200 to 400 runs).
const HALVE_AT: u32 = 400;
/// Path prefixes kept per check (the least seen go first).
const MAX_PREFIXES: usize = 64;
/// Recent failing inputs kept to notice a pass on the same inputs (a flake).
const MAX_FAIL_KEYS: usize = 16;
/// A check is flaky once it failed then passed on the same inputs this often...
const FLAKY_MIN: u32 = 2;
/// ...in at least this share of its failures (as a fraction: flakes * 4 >= failures).
const FLAKY_SHARE_DIV: u32 = 4;
/// A check whose retries hid this many failures within [`HIDE_WINDOW_S`] isn't retried again
/// until they age out: it shows as failing instead.
pub const HIDE_MAX: usize = 3;
pub const HIDE_WINDOW_S: i64 = 24 * 3600;
/// Deferring needs this much history...
pub const DEFER_MIN_RUNS: u32 = 50;
/// ...a failure rate at most this (per mille), overall and for every prefix the change touches...
pub const DEFER_MAX_FAIL_PER_MILLE: u32 = 20;
/// ...and every touched prefix seen with it at least this often.
pub const DEFER_MIN_PREFIX_RUNS: u32 = 5;

/// How often a check failed and then passed on the same inputs, counted apart for change heads
/// and for what decides a landing (the merge queue, the default branch): a retry while landing
/// leans only on landing runs, so nothing an unlanded change ran can let a batch through.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Flakes {
    pub failures: u32,
    /// Times it failed and then passed on the same inputs.
    pub flakes: u32,
    /// Inputs of recent failures (a pass on one of them is a flake).
    #[serde(default)]
    pub fail_keys: Vec<String>,
    /// When a retry passed where the first run failed (the newest few).
    #[serde(default)]
    pub hid: Vec<i64>,
}

/// One check's running statistics in one repo.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub runs: u32,
    pub failures: u32,
    #[serde(default)]
    pub change: Flakes,
    #[serde(default)]
    pub landing: Flakes,
    /// How long a run takes (an exponential average).
    pub mean_ms: u64,
    /// Per path prefix a change touched: [runs, failures].
    #[serde(default)]
    pub prefixes: BTreeMap<String, [u32; 2]>,
    /// The inputs and changeset of the default branch's last pass of it.
    #[serde(default)]
    pub main_key: Option<String>,
    #[serde(default)]
    pub main_cs: Option<String>,
    /// The customer's runner that pass ran on (`None`: roll's own): it stands only for runs that
    /// may take that runner's passes, and goes when the runner is disabled or revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_runner: Option<String>,
}

/// The prefixes a set of changed paths counts under: a file's first two directories
/// (`crates/code-store/src/x.rs` → `crates/code-store`), one for a file one level down
/// (`docs/a.md` → `docs`), and a file at the root as itself.
pub fn prefixes_of(paths: &[String]) -> Vec<String> {
    let mut out: Vec<String> = paths
        .iter()
        .map(|p| {
            let parts: Vec<&str> = p.split('/').collect();
            match parts.len() {
                1 => parts[0].to_string(),
                2 => parts[0].to_string(),
                _ => format!("{}/{}", parts[0], parts[1]),
            }
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn per_mille(n: u32, of: u32) -> u32 {
    if of == 0 { 0 } else { ((u64::from(n) * 1000 + u64::from(of) / 2) / u64::from(of)) as u32 }
}

fn percent(n: u32, of: u32) -> String {
    let pm = per_mille(n, of);
    if pm > 0 && pm < 10 { format!("{:.1}%", f64::from(pm) / 10.0) } else { format!("{}%", (pm + 5) / 10) }
}

pub fn secs(ms: u64) -> String {
    if ms >= 60_000 { format!("{}m{}s", ms / 60_000, (ms % 60_000) / 1000) } else { format!("{}s", ms.div_ceil(1000).max(1)) }
}

impl Stats {
    /// Count one run: whether it passed, how long it took, the prefixes the change touched (empty
    /// outside a change), its inputs (`None`: not comparable), and whether it decided a landing.
    pub fn record(&mut self, passed: bool, ms: u64, prefixes: &[String], key: Option<&str>, landing: bool) {
        self.runs += 1;
        self.mean_ms = if self.runs == 1 { ms } else { (self.mean_ms * 4 + ms) / 5 };
        if !passed {
            self.failures += 1;
        }
        for p in prefixes.iter().take(MAX_PREFIXES) {
            let e = self.prefixes.entry(p.clone()).or_insert([0, 0]);
            e[0] += 1;
            if !passed {
                e[1] += 1;
            }
        }
        if self.prefixes.len() > MAX_PREFIXES {
            let mut seen: Vec<(u32, String)> = self.prefixes.iter().map(|(p, [r, _])| (*r, p.clone())).collect();
            seen.sort();
            for (_, p) in seen.into_iter().take(self.prefixes.len() - MAX_PREFIXES) {
                self.prefixes.remove(&p);
            }
        }
        let f = if landing { &mut self.landing } else { &mut self.change };
        if !passed {
            f.failures += 1;
        }
        if let Some(key) = key {
            if passed {
                if let Some(i) = f.fail_keys.iter().position(|k| k == key) {
                    f.fail_keys.remove(i);
                    f.flakes += 1;
                }
            } else if !f.fail_keys.iter().any(|k| k == key) {
                f.fail_keys.push(key.to_string());
                if f.fail_keys.len() > MAX_FAIL_KEYS {
                    f.fail_keys.remove(0);
                }
            }
        }
        if self.runs > HALVE_AT {
            self.runs /= 2;
            self.failures /= 2;
            for f in [&mut self.change, &mut self.landing] {
                f.failures /= 2;
                f.flakes /= 2;
            }
            for v in self.prefixes.values_mut() {
                v[0] /= 2;
                v[1] /= 2;
            }
            self.prefixes.retain(|_, v| v[0] > 0);
        }
    }

    /// Why a failure of it is worth one retry, when its history says it's flaky: from landing
    /// runs alone when `landing`.
    pub fn flaky(&self, landing: bool) -> Option<String> {
        let f = if landing { &self.landing } else { &self.change };
        (f.flakes >= FLAKY_MIN && f.flakes * FLAKY_SHARE_DIV >= f.failures).then(|| {
            format!("it's flaky: {} of its last {} failures passed on the same inputs", f.flakes, f.failures.max(f.flakes))
        })
    }

    /// A retry passed where its first run failed, at `at`.
    pub fn record_hidden(&mut self, landing: bool, at: i64) {
        let f = if landing { &mut self.landing } else { &mut self.change };
        f.hid.push(at);
        let n = f.hid.len();
        if n > HIDE_MAX * 2 {
            f.hid.drain(..n - HIDE_MAX * 2);
        }
    }

    /// When retries have hidden [`HIDE_MAX`] failures within the window before `now`: since when.
    pub fn hid_too_often(&self, landing: bool, now: i64) -> Option<i64> {
        let f = if landing { &self.landing } else { &self.change };
        let recent: Vec<i64> = f.hid.iter().copied().filter(|t| now - t < HIDE_WINDOW_S).collect();
        (recent.len() >= HIDE_MAX).then(|| recent.iter().copied().min().unwrap_or(now))
    }

    /// Failures found per second of running it: what runs first. A check with no history ranks
    /// as one that fails half the time and takes a minute, so it isn't left last.
    pub fn rank(&self) -> f64 {
        let fail = (f64::from(self.failures) + 1.0) / (f64::from(self.runs) + 2.0);
        let secs = if self.runs == 0 { 60.0 } else { (self.mean_ms as f64 / 1000.0).max(1.0) };
        fail / secs
    }

    /// How it usually goes, for a reason ("fails 6% of runs, ~40s"), once there's enough of it.
    pub fn brief(&self) -> Option<String> {
        (self.runs >= 10).then(|| format!("fails {} of runs, ~{}", percent(self.failures, self.runs), secs(self.mean_ms)))
    }

    /// Whether a change that touches `touched` (path prefixes) may leave this check to a later
    /// stage: `Ok(why)` to defer it, `Err(why not)` to run it. The tree, top to bottom:
    ///
    /// 1. fewer than 50 runs → run (not enough history);
    /// 2. fails more than 2% of runs → run;
    /// 3. the change touches nothing (no paths known) → run;
    /// 4. a touched prefix seen with it fewer than 5 times → run (new ground);
    /// 5. a touched prefix with which it failed more than 2% of the time → run;
    /// 6. otherwise → defer.
    pub fn defer(&self, touched: &[String]) -> Result<String, String> {
        if self.runs < DEFER_MIN_RUNS {
            return Err(format!("only {} runs of history ({} needed to leave it to a later stage)", self.runs, DEFER_MIN_RUNS));
        }
        if per_mille(self.failures, self.runs) > DEFER_MAX_FAIL_PER_MILLE {
            return Err(format!("it fails {} of runs", percent(self.failures, self.runs)));
        }
        if touched.is_empty() {
            return Err("the paths the change touches aren't known".into());
        }
        let mut seen = Vec::new();
        for p in touched {
            let [runs, fails] = self.prefixes.get(p).copied().unwrap_or([0, 0]);
            if runs < DEFER_MIN_PREFIX_RUNS {
                return Err(format!("changes under {p} have been seen with it only {runs} times"));
            }
            if per_mille(fails, runs) > DEFER_MAX_FAIL_PER_MILLE {
                return Err(format!("it failed {fails} of {runs} times when {p} changed"));
            }
            seen.push(format!("{p} ({fails} of {runs})"));
        }
        let shown = seen.len().min(3);
        let more = if seen.len() > shown { format!(" and {} more", seen.len() - shown) } else { String::new() };
        Ok(format!(
            "it failed {} of its last {} runs, and changes under {}{more} didn't fail it",
            self.failures,
            self.runs,
            seen[..shown].join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seasoned(runs: u32, failures: u32, prefix: &str, prefix_runs: u32, prefix_fails: u32) -> Stats {
        let mut s = Stats { runs, failures, mean_ms: 30_000, ..Stats::default() };
        s.prefixes.insert(prefix.into(), [prefix_runs, prefix_fails]);
        s
    }

    #[test]
    fn the_deferral_tree_reads_top_to_bottom() {
        let p = vec!["crates/a".to_string()];
        assert!(seasoned(49, 0, "crates/a", 49, 0).defer(&p).unwrap_err().contains("only 49 runs"));
        assert!(seasoned(100, 3, "crates/a", 50, 0).defer(&p).unwrap_err().contains("fails 3%"));
        assert!(seasoned(100, 1, "crates/a", 50, 0).defer(&[]).unwrap_err().contains("aren't known"));
        assert!(seasoned(100, 1, "crates/a", 4, 0).defer(&p).unwrap_err().contains("only 4 times"));
        assert!(seasoned(100, 1, "crates/a", 20, 1).defer(&p).unwrap_err().contains("failed 1 of 20 times when crates/a changed"));
        let why = seasoned(100, 1, "crates/a", 60, 1).defer(&p).unwrap();
        assert_eq!(why, "it failed 1 of its last 100 runs, and changes under crates/a (1 of 60) didn't fail it");
    }

    #[test]
    fn a_pass_on_inputs_that_failed_is_a_flake_and_counts_fade() {
        let mut s = Stats::default();
        s.record(false, 1000, &[], Some("k1"), true);
        s.record(true, 1000, &[], Some("k1"), true);
        assert_eq!((s.runs, s.failures, s.landing.flakes), (2, 1, 1));
        assert_eq!(s.flaky(true), None, "one flake isn't a pattern");
        s.record(false, 1000, &[], Some("k2"), true);
        s.record(true, 1000, &[], Some("k2"), true);
        assert!(s.flaky(true).unwrap().contains("2 of its last 2 failures"));
        assert_eq!(s.flaky(false), None, "change heads' flakes are their own");
        for _ in 0..400 {
            s.record(true, 1000, &["docs".into()], None, false);
        }
        assert!(s.runs <= HALVE_AT && s.landing.flakes == 1 && s.prefixes["docs"][0] < 400, "{s:?}");
        for t in [100, 200] {
            s.record_hidden(true, t);
        }
        assert_eq!(s.hid_too_often(true, 300), None);
        s.record_hidden(true, 250);
        assert_eq!(s.hid_too_often(true, 300), Some(100), "three hidden in a day stop the retries");
        assert_eq!(s.hid_too_often(true, 100 + HIDE_WINDOW_S + 1), None, "until they age out");
        assert_eq!(s.hid_too_often(false, 300), None);
    }

    #[test]
    fn likely_and_quick_failures_rank_first() {
        let flaky_fast = Stats { runs: 100, failures: 10, mean_ms: 5_000, ..Stats::default() };
        let solid_slow = Stats { runs: 100, failures: 1, mean_ms: 600_000, ..Stats::default() };
        assert!(flaky_fast.rank() > solid_slow.rank());
        assert!(Stats::default().rank() > solid_slow.rank(), "a new check isn't left last");
        assert_eq!(prefixes_of(&["crates/a/src/x.rs".into(), "docs/a.md".into(), "Cargo.lock".into(), "crates/a/b".into()]), ["Cargo.lock", "crates/a", "docs"]);
    }
}
