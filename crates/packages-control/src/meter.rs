//! In-memory counters (pulls, bytes served) flushed every 30 s with additive upserts, so nodes
//! never contend; and the per-node rate limits.

use code_sql::params;
use parking_lot::Mutex;
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct Counters(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// (package, digest) → (pulls, last pulled)
    pulls: HashMap<(String, String), (i64, i64)>,
    /// (package, day) → (pulls, bytes)
    daily: HashMap<(String, String), (i64, i64)>,
    /// (owner, hour) → (bytes, internal bytes)
    egress: HashMap<(String, i64), (i64, i64)>,
}

impl Counters {
    pub fn pull(&self, package: &str, digest: &str, now: i64) {
        let mut g = self.0.lock();
        let e = g.pulls.entry((package.into(), digest.into())).or_default();
        e.0 += 1;
        e.1 = e.1.max(now);
        g.daily.entry((package.into(), crate::day_of(now))).or_default().0 += 1;
    }

    pub fn served(&self, package: &str, owner: &str, bytes: u64, internal: bool, now: i64) {
        let mut g = self.0.lock();
        let n = bytes as i64;
        g.daily.entry((package.into(), crate::day_of(now))).or_default().1 += n;
        let e = g.egress.entry((owner.into(), crate::hour_of(now))).or_default();
        if internal { e.1 += n } else { e.0 += n }
    }

    /// Write what's counted, additively. What a failed flush held is kept for the next.
    pub fn flush(&self, db: &code_sql::Db) -> code_sql::Result<()> {
        let taken = std::mem::take(&mut *self.0.lock());
        if taken.pulls.is_empty() && taken.daily.is_empty() && taken.egress.is_empty() {
            return Ok(());
        }
        let r = db.write(|c| {
            for ((p, d), (n, at)) in &taken.pulls {
                c.execute("UPDATE manifests SET pulls = pulls + ?, last_pulled_at = CASE WHEN last_pulled_at IS NULL OR last_pulled_at < ? THEN ? ELSE last_pulled_at END WHERE package_id = ? AND digest = ?", params![n, at, at, p, d])?;
            }
            for ((p, day), (n, b)) in &taken.daily {
                c.execute("INSERT INTO pulls_daily (package_id, day, pulls, bytes) VALUES (?, ?, ?, ?) ON CONFLICT (package_id, day) DO UPDATE SET pulls = pulls_daily.pulls + excluded.pulls, bytes = pulls_daily.bytes + excluded.bytes", params![p, day, n, b])?;
            }
            for ((o, h), (b, i)) in &taken.egress {
                c.execute("INSERT INTO egress_hourly (owner_id, hour, bytes, internal_bytes) VALUES (?, ?, ?, ?) ON CONFLICT (owner_id, hour) DO UPDATE SET bytes = egress_hourly.bytes + excluded.bytes, internal_bytes = egress_hourly.internal_bytes + excluded.internal_bytes", params![o, h, b, i])?;
            }
            Ok::<_, code_sql::Error>(())
        });
        if r.is_err() {
            let mut g = self.0.lock();
            for (k, v) in taken.pulls {
                let e = g.pulls.entry(k).or_default();
                e.0 += v.0;
                e.1 = e.1.max(v.1);
            }
            for (k, v) in taken.daily {
                let e = g.daily.entry(k).or_default();
                e.0 += v.0;
                e.1 += v.1;
            }
            for (k, v) in taken.egress {
                let e = g.egress.entry(k).or_default();
                e.0 += v.0;
                e.1 += v.1;
            }
        }
        r
    }
}

/// Fixed one-minute windows per key, per node.
#[derive(Default)]
pub(crate) struct Limits(Mutex<HashMap<String, (i64, u32, u32)>>);

/// Keys counted at once ([`budget::counts::room`]).
const KEYS: usize = 100_000;

impl Limits {
    /// Count one against `key`: `false` once `limit` were counted this minute.
    pub fn hit(&self, key: &str, limit: u32, now: i64) -> bool {
        let minute = now / 60_000;
        let mut m = self.0.lock();
        budget::counts::room(&mut m, key, KEYS, |(w, n, limit)| (*w == minute).then(|| u64::from(*n) * 1_000 / u64::from((*limit).max(1))));
        let e = m.entry(key.to_string()).or_insert((minute, 0, limit));
        if e.0 != minute {
            *e = (minute, 0, limit);
        }
        if e.1 >= limit {
            return false;
        }
        e.1 += 1;
        true
    }

    /// How many were counted against `key` this minute.
    pub fn count(&self, key: &str, now: i64) -> u32 {
        let minute = now / 60_000;
        self.0.lock().get(key).filter(|(w, ..)| *w == minute).map_or(0, |(_, n, _)| *n)
    }
}
