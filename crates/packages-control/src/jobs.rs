//! The background jobs (docs/packages/README.md, "Deleting, retention and garbage collection" and
//! "Metering"): hourly on one node (`leader`), every item claimed in a write before it's acted on,
//! objects deleted only after the write that let go of them returned. Counters flush every 30 s on
//! every node.

use crate::store;
use crate::{BLOB_PREFIX, Packages, QUARANTINE_MS, TRASH_DAYS, UPLOAD_IDLE_MS, blob_key_ms, day_of, hour_of};
use code_sql::{OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

const DAY_MS: i64 = 86_400_000;
const BATCH: i64 = 1000;
/// Retention deletes at most this many manifests a run.
const RETENTION_PER_RUN: usize = 10_000;
/// The list price of a GB-hour stored (roll storage's $0.023 / GB-month ÷ 730), in nanos.
pub const STORED_NANOS_PER_GB_HOUR: f64 = 0.023e9 / 730.0;
/// The list price of a GB served (roll storage's internet egress), in nanos.
pub const EGRESS_NANOS_PER_GB: f64 = 0.09e9;
const GB: f64 = 1e9;

/// What one run did (tests read it).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub tokens: usize,
    pub uploads: usize,
    pub purged: usize,
    pub unpublished: usize,
    pub retained_out: usize,
    pub links: usize,
    pub blobs: usize,
    pub orphans: usize,
    pub sampled: usize,
    pub metered_days: usize,
}

/// Start the loops: counters every 30 s here, the jobs hourly while `leader()` says this node
/// holds `packages:jobs`.
pub fn spawn(pk: Arc<Packages>, leader: Arc<dyn Fn() -> bool + Send + Sync>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut flush = tokio::time::interval(Duration::from_secs(30));
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_run: Option<i64> = None;
        loop {
            flush.tick().await;
            let db = pk.db.clone();
            let p = pk.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(e) = p.counters.flush(&db) {
                    tracing::warn!(error = %e, "packages: flushing counters failed (kept for the next)");
                }
            })
            .await;
            let now = pk.now();
            if last_run.is_some_and(|t| now - t < 3_600_000) || !leader() {
                continue;
            }
            last_run = Some(now);
            match run(&pk).await {
                Ok(r) => tracing::info!(?r, "packages: jobs ran"),
                Err(e) => tracing::warn!(error = %e, "packages: jobs failed"),
            }
        }
    })
}

/// One run of every job, in order. Safe to run on two nodes at once (each item is claimed).
pub async fn run(pk: &Packages) -> anyhow::Result<Report> {
    let mut r = Report::default();
    let now = pk.now();
    pk.counters.flush(&pk.db)?;
    r.tokens = pk.db.write(|c| c.execute("DELETE FROM tokens WHERE expires_at <= ?", [now]))?;
    r.uploads = idle_uploads(pk, now).await?;
    r.purged = trash(pk, now).await?;
    r.unpublished = unpublished(pk, now).await?;
    r.retained_out = retention(pk, now)?;
    r.links = link_sweep(pk, now)?;
    r.blobs = blob_sweep(pk, now).await?;
    r.orphans = orphan_scan(pk, now).await?;
    r.sampled = sample_stored(pk, now)?;
    r.metered_days = meter_days(pk, now).await?;
    Ok(r)
}

async fn delete_objects(pk: &Packages, keys: &[String]) {
    for k in keys {
        if let Err(e) = pk.objects.delete(k).await {
            // The orphan scan finds it later (no row names it).
            tracing::warn!(error = %e, "packages: deleting an object failed");
        }
    }
}

/// Uploads idle for a day: rows first (still idle in the write), then their parts' objects.
async fn idle_uploads(pk: &Packages, now: i64) -> anyhow::Result<usize> {
    let cutoff = now - UPLOAD_IDLE_MS;
    let ids: Vec<String> = pk.db.read(|c| c.query("SELECT id FROM uploads WHERE updated_at < ? LIMIT ?", params![cutoff, BATCH], |r| r.get(0)))?;
    let mut n = 0;
    for id in ids {
        let keys = pk.db.write(|c| {
            if c.execute("DELETE FROM uploads WHERE id = ? AND updated_at < ?", params![id, cutoff])? == 0 {
                return Ok::<_, code_sql::Error>(None);
            }
            let keys: Vec<String> = c.query("SELECT object_key FROM upload_parts WHERE upload_id = ?", [&id], |r| r.get(0))?;
            c.execute("DELETE FROM upload_parts WHERE upload_id = ?", [&id])?;
            Ok(Some(keys))
        })?;
        if let Some(keys) = keys {
            n += 1;
            delete_objects(pk, &keys).await;
        }
    }
    Ok(n)
}

/// Packages in the trash for [`TRASH_DAYS`]: purged.
async fn trash(pk: &Packages, now: i64) -> anyhow::Result<usize> {
    let cutoff = now - TRASH_DAYS * DAY_MS;
    let ids: Vec<String> = pk.db.read(|c| c.query("SELECT id FROM packages WHERE deleted_at IS NOT NULL AND deleted_at < ? LIMIT ?", params![cutoff, BATCH], |r| r.get(0)))?;
    purge_where(pk, ids, now, |c, id| Ok(c.query_row("SELECT 1 FROM packages WHERE id = ? AND deleted_at IS NOT NULL AND deleted_at < ?", params![id, cutoff], |_| Ok(())).optional()?.is_some())).await
}

/// Packages an upload made but no manifest ever published, after a day with no upload moving.
async fn unpublished(pk: &Packages, now: i64) -> anyhow::Result<usize> {
    let cutoff = now - UPLOAD_IDLE_MS;
    let still = |c: &code_sql::Conn<'_>, id: &str| -> code_sql::Result<bool> {
        Ok(c.query_row(
            "SELECT 1 FROM packages p WHERE p.id = ? AND p.published_at IS NULL AND p.deleted_at IS NULL AND p.created_at < ? AND NOT EXISTS (SELECT 1 FROM uploads u WHERE u.package_id = p.id AND u.updated_at >= ?)",
            params![id, cutoff, cutoff],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
    };
    let ids: Vec<String> = pk.db.read(|c| c.query("SELECT id FROM packages WHERE published_at IS NULL AND deleted_at IS NULL AND created_at < ? LIMIT ?", params![cutoff, BATCH], |r| r.get(0)))?;
    purge_where(pk, ids, now, still).await
}

async fn purge_where(pk: &Packages, ids: Vec<String>, now: i64, still: impl Fn(&code_sql::Conn<'_>, &str) -> code_sql::Result<bool>) -> anyhow::Result<usize> {
    let mut n = 0;
    for id in ids {
        let keys = pk.db.write(|c| if still(c, &id)? { store::purge_package(c, &id, now).map(Some) } else { Ok(None) })?;
        if let Some(keys) = keys {
            n += 1;
            delete_objects(pk, &keys).await;
        }
    }
    Ok(n)
}

/// Retention: per package with `untagged_days`, its untagged manifests older than that which no
/// kept manifest lists and whose subject isn't kept, oldest first.
fn retention(pk: &Packages, now: i64) -> anyhow::Result<usize> {
    let pkgs: Vec<(String, i64)> = pk.db.read(|c| c.query("SELECT id, untagged_days FROM packages WHERE untagged_days IS NOT NULL AND deleted_at IS NULL", params![], |r| Ok((r.get(0)?, r.get(1)?))))?;
    let mut total = 0;
    for (id, days) in pkgs {
        if total >= RETENTION_PER_RUN {
            break;
        }
        let cutoff = now - days * DAY_MS;
        let doomed = pk.db.read(|c| expired(c, &id, cutoff))?;
        for d in doomed.into_iter().take(RETENTION_PER_RUN - total) {
            // Still untagged, still old (a push of it again moves `pushed_at`), and still no kept
            // index listing it: in the write.
            let gone = pk.db.write(|c| {
                if !expired(c, &id, cutoff)?.contains(&d) {
                    return Ok::<_, code_sql::Error>(0);
                }
                c.execute("DELETE FROM manifests WHERE package_id = ? AND digest = ? AND pushed_at < ? AND NOT EXISTS (SELECT 1 FROM tags WHERE package_id = ? AND digest = ?)", params![id, d, cutoff, id, d])?;
                let n = c.query_row("SELECT COUNT(*) FROM manifests WHERE package_id = ? AND digest = ?", params![id, d], |r| r.get::<_, i64>(0))?;
                if n != 0 {
                    return Ok(0);
                }
                c.execute("DELETE FROM manifest_refs WHERE package_id = ? AND manifest = ?", params![id, d])?;
                Ok(1)
            })?;
            total += gone;
        }
    }
    Ok(total)
}

/// The manifests of a package retention would delete now, oldest first.
fn expired(c: &code_sql::Conn<'_>, package_id: &str, cutoff: i64) -> code_sql::Result<Vec<String>> {
    let rows: Vec<(String, i64, Option<String>)> = c.query("SELECT digest, pushed_at, subject FROM manifests WHERE package_id = ? ORDER BY pushed_at, digest", [package_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let tagged: HashSet<String> = c.query("SELECT digest FROM tags WHERE package_id = ?", [package_id], |r| r.get(0))?.into_iter().collect();
    let refs: Vec<(String, String)> = c.query("SELECT manifest, child FROM manifest_refs WHERE package_id = ? AND role = 'manifest'", [package_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for (m, ch) in &refs {
        children.entry(m.as_str()).or_default().push(ch.as_str());
    }
    let mut kept: HashSet<&str> = rows.iter().filter(|(d, at, _)| tagged.contains(d) || *at >= cutoff).map(|(d, _, _)| d.as_str()).collect();
    // Children of kept indexes are kept, and so are referrers of kept manifests, to a fixpoint.
    loop {
        let before = kept.len();
        let parents: Vec<&str> = kept.iter().copied().collect();
        for p in parents {
            if let Some(ch) = children.get(p) {
                kept.extend(ch.iter().copied());
            }
        }
        for (d, _, s) in &rows {
            if s.as_deref().is_some_and(|s| kept.contains(s)) {
                kept.insert(d.as_str());
            }
        }
        if kept.len() == before {
            break;
        }
    }
    Ok(rows.iter().filter(|(d, _, _)| !kept.contains(d.as_str())).map(|(d, _, _)| d.clone()).collect())
}

/// The link sweep (invariant 2): links older than the quarantine that nothing of their package
/// references; their blobs are marked unreferenced when nothing else links them.
fn link_sweep(pk: &Packages, now: i64) -> anyhow::Result<usize> {
    let cutoff = now - QUARANTINE_MS;
    const UNUSED: &str = "l.linked_at < ? AND NOT EXISTS (SELECT 1 FROM manifest_refs r WHERE r.package_id = l.package_id AND r.child = l.digest) AND NOT EXISTS (SELECT 1 FROM manifests m WHERE m.package_id = l.package_id AND m.digest = l.digest)";
    let rows: Vec<(String, String)> = pk.db.read(|c| c.query(&format!("SELECT l.package_id, l.digest FROM package_blobs l WHERE {UNUSED} LIMIT 10000"), [cutoff], |r| Ok((r.get(0)?, r.get(1)?))))?;
    let mut n = 0;
    for (p, d) in rows {
        n += pk.db.write(|c| {
            let gone = c.execute(&format!("DELETE FROM package_blobs AS l WHERE l.package_id = ? AND l.digest = ? AND {UNUSED}"), params![p, d, cutoff])?;
            if gone > 0 {
                store::mark_unreferenced(c, std::slice::from_ref(&d), now)?;
            }
            Ok::<_, code_sql::Error>(gone)
        })?;
    }
    Ok(n)
}

/// The blob sweep (invariant 1): rows unreferenced past the quarantine, then their objects.
async fn blob_sweep(pk: &Packages, now: i64) -> anyhow::Result<usize> {
    let cutoff = now - QUARANTINE_MS;
    let rows: Vec<String> = pk.db.read(|c| c.query("SELECT digest FROM blobs WHERE unreferenced_at IS NOT NULL AND unreferenced_at < ? LIMIT 10000", [cutoff], |r| r.get(0)))?;
    let mut n = 0;
    for d in rows {
        let key = pk.db.write(|c| {
            let key: Option<String> = c.query_row("SELECT object_key FROM blobs WHERE digest = ? AND unreferenced_at IS NOT NULL AND unreferenced_at < ?", params![d, cutoff], |r| r.get(0)).optional()?;
            let Some(key) = key else { return Ok::<_, code_sql::Error>(None) };
            if c.query_row("SELECT 1 FROM package_blobs WHERE digest = ?", [&d], |_| Ok(())).optional()?.is_some() {
                return Ok(None);
            }
            let gone = c.execute("DELETE FROM blobs WHERE digest = ? AND unreferenced_at IS NOT NULL AND unreferenced_at < ?", params![d, cutoff])?;
            Ok((gone == 1).then_some(key))
        })?;
        if let Some(k) = key {
            n += 1;
            delete_objects(pk, &[k]).await;
        }
    }
    Ok(n)
}

/// The orphan scan (invariant 4): an object under `packages/b/` that no row names and whose key
/// says it's older than the quarantine. Never by prefix.
async fn orphan_scan(pk: &Packages, now: i64) -> anyhow::Result<usize> {
    let cutoff = now - QUARANTINE_MS;
    let mut n = 0;
    for (key, _) in pk.objects.list(BLOB_PREFIX).await? {
        let Some(made) = blob_key_ms(&key) else { continue };
        if made >= cutoff {
            continue;
        }
        let named = pk.db.read(|c| {
            Ok::<_, code_sql::Error>(
                c.query_row("SELECT 1 FROM blobs WHERE object_key = ?", [&key], |_| Ok(())).optional()?.is_some()
                    || c.query_row("SELECT 1 FROM upload_parts WHERE object_key = ?", [&key], |_| Ok(())).optional()?.is_some(),
            )
        })?;
        if !named {
            pk.objects.delete(&key).await?;
            n += 1;
        }
    }
    Ok(n)
}

/// This hour's stored bytes per owner: the distinct blobs its packages link (the trash
/// included), each once. Sampled once an hour (a second sample of the same hour is a no-op).
fn sample_stored(pk: &Packages, now: i64) -> anyhow::Result<usize> {
    let hour = hour_of(now);
    let rows: Vec<(String, i64)> = pk.db.read(|c| {
        c.query(
            "SELECT o.owner_id, COALESCE(SUM(b.size), 0) FROM (SELECT DISTINCT p.owner_id, l.digest FROM package_blobs l JOIN packages p ON p.id = l.package_id) o JOIN blobs b ON b.digest = o.digest GROUP BY o.owner_id",
            params![],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    })?;
    let n = rows.len();
    pk.db.write(|c| {
        for (o, b) in &rows {
            c.execute("INSERT INTO stored_hourly (owner_id, hour, bytes) VALUES (?, ?, ?) ON CONFLICT (owner_id, hour) DO NOTHING", params![o, hour, b])?;
        }
        Ok::<_, code_sql::Error>(())
    })?;
    Ok(n)
}

/// An owner's stored bytes now (managers see it).
pub(crate) fn stored_now(c: &code_sql::Conn<'_>, owner_id: &str) -> code_sql::Result<i64> {
    c.query_row(
        "SELECT COALESCE(SUM(b.size), 0) FROM (SELECT DISTINCT l.digest FROM package_blobs l JOIN packages p ON p.id = l.package_id WHERE p.owner_id = ?) o JOIN blobs b ON b.digest = o.digest",
        [owner_id],
        |r| r.get(0),
    )
}

/// Record every ended day not recorded yet (the last 30), once: `metered_days` and the usage key
/// both make a retry a no-op. Nothing when billing is off.
async fn meter_days(pk: &Packages, now: i64) -> anyhow::Result<usize> {
    let Some(meter) = pk.meter() else { return Ok(0) };
    let today_start = now - now.rem_euclid(DAY_MS);
    let since = today_start - 30 * DAY_MS;
    // (owner, day) → (GB-hours, egress bytes)
    let mut days: BTreeMap<(String, String), (f64, i64)> = BTreeMap::new();
    let stored: Vec<(String, i64, i64)> = pk.db.read(|c| c.query("SELECT owner_id, hour, bytes FROM stored_hourly WHERE hour >= ? AND hour < ?", params![since, today_start], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
    for (o, h, b) in stored {
        days.entry((o, day_of(h))).or_default().0 += b as f64 / GB;
    }
    let egress: Vec<(String, i64, i64)> = pk.db.read(|c| c.query("SELECT owner_id, hour, bytes FROM egress_hourly WHERE hour >= ? AND hour < ?", params![since, today_start], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
    for (o, h, b) in egress {
        days.entry((o, day_of(h))).or_default().1 += b;
    }
    let done: BTreeSet<(String, String)> = pk.db.read(|c| c.query("SELECT owner_id, day FROM metered_days WHERE day >= ?", [day_of(since)], |r| Ok((r.get(0)?, r.get(1)?))))?.into_iter().collect();
    let mut n = 0;
    for ((owner, day), (gb_hours, egress_bytes)) in days {
        if done.contains(&(owner.clone(), day.clone())) {
            continue;
        }
        let account = pk.owners.account(&owner).map_err(anyhow::Error::msg)?;
        if let Some(account) = account {
            let at_ms = chrono::NaiveDate::parse_from_str(&day, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(23, 59, 59)).map_or(now, |t| t.and_utc().timestamp_millis());
            let mut items = Vec::new();
            if gb_hours > 0.0 {
                items.push(roll_billing::Usage {
                    key: format!("packages:stored:{owner}:{day}"),
                    account: account.clone(),
                    product: "packages".into(),
                    resource: owner.clone(),
                    description: format!("Packages stored on {day}"),
                    quantity: gb_hours,
                    unit: "GB-hour".into(),
                    amount_nanos: (gb_hours * STORED_NANOS_PER_GB_HOUR).round() as i64,
                    asleep_gb_ms: 0,
                    at_ms,
                    floor: None,
                });
            }
            if egress_bytes > 0 {
                let gb = egress_bytes as f64 / GB;
                items.push(roll_billing::Usage {
                    key: format!("packages:egress:{owner}:{day}"),
                    account,
                    product: "packages".into(),
                    resource: owner.clone(),
                    description: format!("Packages served on {day}"),
                    quantity: gb,
                    unit: "GB".into(),
                    amount_nanos: (gb * EGRESS_NANOS_PER_GB).round() as i64,
                    asleep_gb_ms: 0,
                    at_ms,
                    floor: None,
                });
            }
            if !items.is_empty() {
                meter.record(&items).await.map_err(anyhow::Error::msg)?;
            }
        }
        pk.db.write(|c| c.execute("INSERT INTO metered_days (owner_id, day) VALUES (?, ?) ON CONFLICT DO NOTHING", params![owner, day]))?;
        n += 1;
    }
    Ok(n)
}

/// For tests: the counters written now.
pub fn flush(pk: &Packages) -> anyhow::Result<()> {
    Ok(pk.counters.flush(&pk.db)?)
}

