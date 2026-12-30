//! What databases did, by day: counted in memory while they're used, written once a minute, and
//! only for those that were.

use crate::batch::PART;
use crate::{Catalog, DAY_MS, PRICES, Prices, Result};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const FLUSH_EVERY: Duration = Duration::from_secs(60);

/// What a database did since it was last counted. What its clients did stays its own when a restore gives it other data: how
/// large data is goes with the data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Used {
    pub queries: i64,
    pub rows_read: i64,
    pub rows_written: i64,
    pub commits: i64,
    /// Times it was opened from object storage.
    pub wakes: i64,
    /// Processor time that its clients' statements had, in microseconds: from the command as it was read to its answer's rows, also
    /// for one that failed, was stopped, or whose client left. No waiting is in it (for a lock, storage, the client, a turn), and
    /// nothing that roll does by itself: opening and closing, merges, uploads.
    pub work_us: i64,
    /// Data that was closed: each tenant's as it was last.
    pub closed: Vec<Closed>,
}

/// How large a tenant's data is. It counts for the database that has that data when it's written, whichever that is then: after
/// a restore it's the one in the trash, which is on a bill until it's purged. Where none has it any more it counts for nobody.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Closed {
    /// [`Database::tenant`](crate::Database::tenant).
    pub tenant: String,
    pub size_bytes: Option<i64>,
    /// What it stores that no other database shares (its history too), when it's known.
    pub stored_bytes: Option<i64>,
}

/// The most of anything that is counted at a time: far more than a node does in a minute, and a day
/// of such minutes fits the catalog's 64 bits.
const MOST: i64 = 1 << 50;

/// A count of somebody else's as it is kept: SQLite's processes aren't believed.
pub fn count(n: u64) -> i64 {
    n.min(MOST as u64) as i64
}

impl Used {
    fn add(&mut self, o: Used) {
        for (mine, more) in [
            (&mut self.queries, o.queries),
            (&mut self.rows_read, o.rows_read),
            (&mut self.rows_written, o.rows_written),
            (&mut self.commits, o.commits),
            (&mut self.wakes, o.wakes),
            (&mut self.work_us, o.work_us),
        ] {
            *mine = mine.saturating_add(more).clamp(0, MOST);
        }
        for c in o.closed {
            match self.closed.iter_mut().find(|m| m.tenant == c.tenant) {
                Some(mine) => (mine.size_bytes, mine.stored_bytes) = (c.size_bytes.or(mine.size_bytes), c.stored_bytes.or(mine.stored_bytes)),
                None => self.closed.push(c),
            }
        }
    }
}

#[derive(Default)]
struct Pending {
    used: HashMap<String, Used>,
    /// Nobody knows whether this was written: it's done again as it is, before anything else.
    unsure: Option<Part>,
    timer: bool,
}

/// What is written in one transaction, and which one it is of this process's.
struct Part {
    nth: i64,
    used: Vec<(String, Used)>,
}

/// Told which databases did something since the last time.
type OnWritten = Box<dyn Fn(&[String]) + Send + Sync>;

/// The node's counters. Empty, and without a timer, while no database is used.
pub struct Usage {
    catalog: Catalog,
    pending: Mutex<Pending>,
    written: std::sync::OnceLock<OnWritten>,
    every: Duration,
    /// This process, in the catalog.
    me: String,
    /// Whoever writes holds it: one at a time, so that each part's number is larger than the last one's, which is in it.
    writing: Arc<tokio::sync::Mutex<i64>>,
}

impl Usage {
    pub fn new(catalog: Catalog) -> Arc<Self> {
        Self::writing(catalog, FLUSH_EVERY)
    }

    fn writing(catalog: Catalog, every: Duration) -> Arc<Self> {
        Arc::new(Self { catalog, pending: Mutex::default(), written: Default::default(), every, me: crate::random_name(16), writing: Default::default() })
    }

    /// Tell `f` which databases did something, after each time that is written, and of none when none did. Set once.
    pub(crate) fn on_written(&self, f: OnWritten) {
        let _ = self.written.set(f);
    }

    /// Count what database `id` just did.
    pub fn add(self: &Arc<Self>, id: &str, used: Used) {
        let mut p = self.pending.lock();
        match p.used.get_mut(id) {
            Some(u) => u.add(used),
            None => {
                let mut u = Used::default();
                u.add(used);
                p.used.insert(id.to_string(), u);
            }
        }
        // (Without a runtime this process ends, and whoever ends it flushes. A database dropped then is counted too.)
        if let Ok(runtime) = tokio::runtime::Handle::try_current()
            && !std::mem::replace(&mut p.timer, true)
        {
            let me = self.clone();
            runtime.spawn(async move {
                loop {
                    tokio::time::sleep(me.every).await;
                    // (Once more after the last use, with nothing to write: whoever keeps something for those in use hears it.)
                    let none = me.pending() == 0;
                    me.flush().await;
                    let mut p = me.pending.lock();
                    if none && p.used.is_empty() && p.unsure.is_none() {
                        *p = Pending::default();
                        return;
                    }
                }
            });
        }
    }

    /// Write what was counted. What can't be written is kept for the next time.
    pub async fn flush(self: &Arc<Self>) {
        let mut last = self.writing.clone().lock_owned().await;
        // (Taken, not drained: that would keep room for as many as there ever were.)
        let (unsure, used) = {
            let mut p = self.pending.lock();
            (p.unsure.take(), std::mem::take(&mut p.used))
        };
        if unsure.is_none() && used.is_empty() {
            if let Some(f) = self.written.get() {
                f(&[]);
            }
            return;
        }
        let me = self.clone();
        // (It has the lock with it: should nobody wait for it any more, it's written all the same.)
        let written = tokio::task::spawn_blocking(move || {
            let mut used: Vec<_> = used.into_iter().collect();
            used.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            let mut ids: Vec<_> = unsure.iter().flat_map(|p| &p.used).chain(&used).map(|u| u.0.clone()).collect();
            ids.sort_unstable();
            ids.dedup();
            me.write(&mut last, unsure, &used);
            if let Some(f) = me.written.get() {
                f(&ids);
            }
        });
        if let Err(e) = written.await {
            tracing::error!(error = %e, "counting what databases did failed");
        }
    }

    /// Each part is written whole or not at all. One that fails is no reason to lose count of the others.
    fn write(&self, last: &mut i64, unsure: Option<Part>, used: &[(String, Used)]) {
        let failed = |n: usize, e: &code_sql::Error| tracing::warn!(error = %e, databases = n, "counting what databases did failed; trying again in a minute");
        // Another error than before doesn't tell what became of it either. And once a later one is written it can't be done again.
        let done = self.catalog.wrote().and_then(|()| unsure.as_ref().map_or(Ok(()), |p| self.catalog.record(&self.me, p.nth, &p.used)));
        if let Err(e) = done {
            failed(used.len() + unsure.as_ref().map_or(0, |p| p.used.len()), &e);
            self.pending.lock().unsure = unsure;
            return self.keep(used);
        }
        let mut parts = used.chunks(PART);
        while let Some(part) = parts.next() {
            *last = code_sql::now_ms().max(*last + 1);
            let Err(e) = self.catalog.record(&self.me, *last, part) else { continue };
            failed(part.len(), &e);
            if matches!(e, code_sql::Error::CommitUnknown(_)) {
                self.pending.lock().unsure = Some(Part { nth: *last, used: part.to_vec() });
                return parts.for_each(|p| self.keep(p));
            }
            self.keep(part);
        }
    }

    /// It wasn't written: it counts with what comes.
    fn keep(&self, used: &[(String, Used)]) {
        let mut p = self.pending.lock();
        for (id, u) in used {
            // Counted since: the sizes there are newer.
            let mut u = u.clone();
            if let Some(newer) = p.used.remove(id) {
                u.add(newer);
            }
            p.used.insert(id.clone(), u);
        }
    }

    /// Databases counted and not written yet (tests: none while idle).
    pub fn pending(&self) -> usize {
        let p = self.pending.lock();
        p.used.len() + p.unsure.as_ref().map_or(0, |u| u.used.len())
    }
}

/// A day on which a database was used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Day {
    /// Days since 1970, UTC.
    pub day: i64,
    pub queries: i64,
    pub rows_read: i64,
    pub rows_written: i64,
    pub commits: i64,
    pub wakes: i64,
    pub work_us: i64,
    /// At its end, and until the next day it was used. What it pays for others' branches is in it
    /// ([`Catalog::keep`](crate::Catalog::keep)).
    pub stored_bytes: i64,
}

#[derive(Debug, Serialize)]
pub struct Totals {
    pub id: String,
    pub days: i64,
    pub queries: i64,
    pub rows_read: i64,
    pub rows_written: i64,
    pub commits: i64,
    pub wakes: i64,
    /// [`Used::work_us`] in milliseconds. (Of all days together, rounded once.)
    pub work_ms: i64,
    pub storage_bytes: i64,
    pub by_day: Vec<DayView>,
    /// `None` while there are no prices.
    pub cost: Option<Cost>,
}

#[derive(Debug, Serialize)]
pub struct DayView {
    pub day: String,
    pub queries: i64,
    pub rows_read: i64,
    pub rows_written: i64,
    pub commits: i64,
    pub wakes: i64,
    pub work_ms: i64,
}

/// Microseconds as whole milliseconds.
fn ms(us: i64) -> i64 {
    us.saturating_add(500).div_euclid(1000)
}

#[derive(Debug, Serialize)]
pub struct Cost {
    pub storage_usd: f64,
    pub rows_read_usd: f64,
    pub rows_written_usd: f64,
    pub total_usd: f64,
}

impl Usage {
    /// The last `days` days of database `id`, today included, and what they cost.
    pub fn totals(&self, id: &str, days: i64) -> Result<Totals> {
        let now = code_sql::now_ms();
        let from = now.div_euclid(DAY_MS) - days + 1;
        Ok(totals(id, days, &self.catalog.days(id, from)?, now, PRICES))
    }
}

fn totals(id: &str, days: i64, used: &[Day], now_ms: i64, prices: Option<Prices>) -> Totals {
    let from = now_ms.div_euclid(DAY_MS) - days + 1;
    let within: Vec<&Day> = used.iter().filter(|d| d.day >= from).collect();
    let sum = |f: fn(&Day) -> i64| within.iter().map(|d| f(d)).fold(0, i64::saturating_add);
    let (rows_read, rows_written) = (sum(|d| d.rows_read), sum(|d| d.rows_written));
    // What it stored after a day of use stays stored until the next one.
    let mut byte_ms = 0f64;
    for (i, d) in used.iter().enumerate() {
        let start = d.day.max(from) * DAY_MS;
        let end = used.get(i + 1).map_or(now_ms, |n| n.day * DAY_MS);
        byte_ms += d.stored_bytes as f64 * (end - start).max(0) as f64;
    }
    let cost = prices.map(|p| {
        let storage_usd = byte_ms / 1e9 / (30 * DAY_MS) as f64 * p.usd_per_gb_month;
        let rows_read_usd = rows_read as f64 / 1e6 * p.usd_per_million_rows_read;
        let rows_written_usd = rows_written as f64 / 1e6 * p.usd_per_million_rows_written;
        Cost { storage_usd, rows_read_usd, rows_written_usd, total_usd: storage_usd + rows_read_usd + rows_written_usd }
    });
    Totals {
        id: id.to_string(),
        days,
        queries: sum(|d| d.queries),
        rows_read,
        rows_written,
        commits: sum(|d| d.commits),
        wakes: sum(|d| d.wakes),
        work_ms: ms(sum(|d| d.work_us)),
        storage_bytes: used.last().map_or(0, |d| d.stored_bytes),
        by_day: within.iter().map(|d| DayView { day: date(d.day), queries: d.queries, rows_read: d.rows_read, rows_written: d.rows_written, commits: d.commits, wakes: d.wakes, work_ms: ms(d.work_us) }).collect(),
        cost,
    }
}

/// `2026-12-26` for a day since 1970 (Howard Hinnant's civil-from-days).
pub(crate) fn date(day: i64) -> String {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The timer runs until nothing was used for a whole round, and says so once.
    #[tokio::test]
    async fn who_keeps_something_for_databases_in_use_hears_when_none_is() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open(&code_sql::Target::Sqlite(dir.path().join("c.db"))).unwrap();
        let usage = Usage::writing(Catalog::open(db, crate::Product { name: "sqlite", id_prefix: "sq-" }).unwrap(), Duration::from_millis(50));
        let told = Arc::new(Mutex::new(Vec::new()));
        let t = told.clone();
        usage.on_written(Box::new(move |ids| t.lock().push(ids.len())));
        for _ in 0..2 {
            usage.add("sq-a", Used { queries: 1, ..Default::default() });
            // (A write is on the disk before it's told of, and a machine's disk may take a second for that.)
            let ends = async {
                while usage.pending.lock().timer {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(30), ends).await.expect("its timer runs on an idle node");
            assert_eq!(std::mem::take(&mut *told.lock()), [1, 0]);
        }
    }

    fn many(db: code_sql::Db, n: usize) -> (Arc<Usage>, Vec<String>) {
        let c = Catalog::open(db, crate::Product { name: "sqlite", id_prefix: "sq-" }).unwrap();
        let ids: Vec<String> = (0..n).map(|i| format!("sq-{i}")).collect();
        let sql = "INSERT INTO databases (id, name, region, tenant, history_days, protected, size_bytes, created_ms) VALUES (?1, ?1, '', ?1, 7, 0, 0, 1) ON CONFLICT (id) DO NOTHING";
        c.sql().write(|c| c.execute_many(sql, ids.iter().map(|id| [id]))).unwrap();
        (Usage::new(c), ids)
    }

    fn sum(u: &Usage, of: &str) -> i64 {
        u.catalog.sql().query_row(&format!("SELECT CAST({of} AS BIGINT)"), (), |r| r.get(0)).unwrap()
    }

    /// One part fails in its last statement: nothing of it was done, all of the others was, and it counts the next time. One of
    /// which nobody knows whether it was written counts once whether it was or not, also when it fails once more in between.
    #[tokio::test]
    async fn what_fails_halfway_counts_once() {
        const COMMITS: &str = "(SELECT SUM(commits) FROM usage_days)";
        let dir = tempfile::tempdir().unwrap();
        let (usage, ids) = many(code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("c.db")), "usage_parts").unwrap(), 2 * PART + 9);
        let ddl = |sql: &str| usage.catalog.sql().write(|c| c.execute_batch(sql)).unwrap();
        let (fails, works) = ("CREATE UNIQUE INDEX one_has_77 ON usage_days (queries) WHERE queries = 77", "DROP INDEX one_has_77");
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        ddl(fails);
        for (i, id) in sorted.iter().enumerate() {
            usage.add(id, Used { queries: if [PART, PART + 1].contains(&i) { 77 } else { 1 }, commits: 2, ..Default::default() });
        }
        usage.flush().await;
        assert_eq!((usage.pending(), sum(&usage, COMMITS), sum(&usage, "(SELECT COUNT(*) FROM databases WHERE last_used_ms IS NULL)")), (PART, 2 * (PART as i64 + 9), PART as i64));
        ddl(works);
        usage.flush().await;
        let all = 2 * ids.len() as i64;
        assert_eq!((usage.pending(), sum(&usage, COMMITS)), (0, all));

        ddl("DELETE FROM usage_days");
        let part = |nth| Part { nth, used: sorted[..2].iter().map(|id| (id.clone(), Used { queries: 77, commits: 5, ..Default::default() })).collect() };
        let nth = code_sql::now_ms();
        usage.catalog.record(&usage.me, nth, &part(nth).used).unwrap();
        usage.pending.lock().unsure = Some(part(nth));
        usage.flush().await;
        assert_eq!((usage.pending(), sum(&usage, COMMITS)), (0, 10), "it was written");
        ddl("DELETE FROM usage_days");
        ddl(fails);
        usage.pending.lock().unsure = Some(part(nth + 1));
        usage.add(&ids[5], Used { commits: 1, ..Default::default() });
        usage.flush().await;
        assert!(usage.pending.lock().unsure.is_some() && usage.pending() == 3);
        ddl(works);
        usage.flush().await;
        assert_eq!((usage.pending(), sum(&usage, COMMITS)), (0, 11), "it wasn't");
    }

    /// Databases that move while they're used: both nodes count them, each in its own order.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_nodes_count_the_same_databases_at_once() {
        const ROUNDS: usize = 12;
        let dir = tempfile::tempdir().unwrap();
        let node = || many(code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("c.db")), "usage_nodes").unwrap(), PART + 88);
        let ((a, ids), (b, _)) = (node(), node());
        let counts = async |u: &Arc<Usage>| {
            for _ in 0..ROUNDS {
                ids.iter().for_each(|id| u.add(id, Used { commits: 1, rows_read: 3, ..Default::default() }));
                u.flush().await;
            }
            assert_eq!(u.pending(), 0);
        };
        tokio::join!(counts(&a), counts(&b));
        let each = 2 * ROUNDS as i64;
        assert_eq!(sum(&a, &format!("(SELECT COUNT(*) FROM usage_days WHERE commits = {each} AND rows_read = 3 * {each})")), ids.len() as i64);
    }

    #[test]
    fn storage_is_paid_between_days_of_use_and_only_within_the_window() {
        assert_eq!((date(0), date(11_016), date(20_813)), ("1970-01-01".into(), "2000-02-29".into(), "2026-12-26".into()));
        let p = Prices { usd_per_gb_month: 0.25, usd_per_million_rows_read: 0.001, usd_per_million_rows_written: 1.0 };
        let day = |day, stored_bytes| Day { day, queries: 1, rows_read: 2_000_000, rows_written: 1_000_000, commits: 3, wakes: 1, work_us: 1_400, stored_bytes };
        // Now is the end of day 99, the window its last 10 days. Used before it with 3 GB, on day 95 with 1 GB.
        let t = totals("sq-a", 10, &[day(50, 3_000_000_000), day(95, 1_000_000_000)], 100 * DAY_MS - 1, Some(p));
        assert_eq!((t.queries, t.rows_written, t.by_day.len(), t.storage_bytes), (1, 1_000_000, 1, 1_000_000_000));
        // Days of many small statements add up as they were: 1.4 ms each of three days are 4 ms, not 3.
        let t3 = totals("sq-a", 10, &[day(95, 1), day(96, 1), day(97, 1)], 100 * DAY_MS - 1, Some(p));
        assert_eq!((t3.work_ms, t3.by_day.iter().map(|d| d.work_ms).collect::<Vec<_>>()), (4, vec![1, 1, 1]));
        // 5 days of 3 GB and 5 of 1 GB: 20 GB-days, two thirds of a GB-month.
        let cost = t.cost.unwrap();
        assert!((cost.storage_usd - 20.0 / 30.0 * 0.25).abs() < 1e-6, "{cost:?}");
        assert!((cost.rows_written_usd - 1.0).abs() < 1e-9 && (cost.rows_read_usd - 0.002).abs() < 1e-9);
        assert_eq!(totals("sq-a", 10, &[], DAY_MS * 100, Some(p)).cost.unwrap().total_usd, 0.0);
        assert!(totals("sq-a", 10, &[], DAY_MS * 100, None).cost.is_none());
    }
}
