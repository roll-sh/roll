//! Garbage collection of objects no manifest references, and expiry of manifest history.
//!
//! References come from every current manifest, every retained version, every named snapshot
//! (and so every branch, restore archive and base log they hold). A node's segments after a
//! manifest's `after_seq` stay alive too (frames a lazily written manifest doesn't list yet):
//! every manifest's, or only a current one's ([`LogKept`]).
//! Deletion is two-phase, as in the Redis product: an object must be found unreferenced by
//! passes at least `min_age` apart, so references appearing during a pass (an SSTable uploaded
//! before its manifest, a branch being created) keep it.

use crate::manifest::{self, Manifest};
use anyhow::{Context, Result};
use bytes::Bytes;
use futures::StreamExt;
use pg_storage::Objects;
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

const GC_STATE: &str = "nosql/gc/pending.json";

/// Whose `after_seq` keeps a node's later segments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogKept {
    /// Every manifest's, retained versions and snapshots too. What [`LogKept::Current`] would let go
    /// is counted and logged.
    #[default]
    All,
    /// A current manifest's only. Opens, branches and restores look after no other: of a version
    /// they read the segments the current manifest lists, and the version's own bases.
    Current,
}

/// Databases a pass names at most of those whose versions or snapshots alone keep segments.
const NAMED: usize = 10;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GcStats {
    pub manifests: usize,
    /// Unreferenced objects found (deleted once they've stayed so for `min_age`).
    pub unreferenced: usize,
    pub deleted: usize,
    pub deleted_bytes: u64,
    /// Segments (and their bytes) that only versions' and snapshots' `after_seq` keep.
    pub kept_by_old: usize,
    pub kept_by_old_bytes: u64,
}

fn is_manifest(key: &str) -> bool {
    key.ends_with("/manifest.json") || ((key.contains("/manifests/") || key.contains("/snapshots/")) && key.ends_with(".json"))
}

/// Delete segments and SSTables that nothing references. Run from one place per bucket. `now`: the
/// clock, in Unix ms.
pub async fn collect_garbage(objects: &Objects, min_age: Duration, now: impl Fn() -> i64, kept: LogKept) -> Result<GcStats> {
    let started = now();
    // Candidates first: anything a manifest written after this refers to is either listed
    // here and marked below, or newer and not a candidate.
    let mut candidates = objects.list("nosql/log/").await?;
    let db_objects = objects.list("nosql/db/").await?;
    candidates.extend(db_objects.iter().filter(|(k, _)| k.contains("/sst/")).cloned());
    let mut pending: HashMap<String, i64> = match objects.get(GC_STATE).await? {
        Some(raw) => serde_json::from_slice(&raw).unwrap_or_default(),
        None => HashMap::new(),
    };
    let mut st = GcStats::default();
    let mut keep = BTreeSet::new();
    let mut after: HashMap<String, u64> = HashMap::new();
    // Versions' and snapshots': by node, each database's lowest.
    let mut old: HashMap<String, HashMap<String, u64>> = HashMap::new();
    // Manifests listed after the candidates (and re-listed, in case of new ones).
    for (key, _) in objects.list("nosql/db/").await? {
        if !is_manifest(&key) {
            continue;
        }
        let Some(raw) = objects.get(&key).await? else { continue };
        let m: Manifest = serde_json::from_slice(&raw).with_context(|| format!("corrupt manifest {key}"))?;
        m.referenced(&mut keep);
        if let Some(node) = &m.node {
            let a = match key.strip_prefix("nosql/db/").and_then(|k| k.split_once('/')) {
                Some((db, rest)) if rest != "manifest.json" => old.entry(node.clone()).or_default().entry(db.to_string()).or_insert(u64::MAX),
                _ => after.entry(node.clone()).or_insert(u64::MAX),
            };
            *a = (*a).min(m.after_seq);
        }
        st.manifests += 1;
    }
    // What a manifest let go of while this pass read them counts from here, not from its start: the wait
    // is whole however long a pass takes.
    let read = now();
    let segment = |key: &str| {
        let (node, _) = key.strip_prefix("nosql/log/")?.split_once('/')?;
        Some((node.to_string(), manifest::segment_seq(key)?))
    };
    // Each node's lowest of them.
    let lowest: HashMap<&String, u64> = old.iter().filter_map(|(node, dbs)| Some((node, *dbs.values().min()?))).collect();
    // What only old manifests' positions keep, by node: the segments' numbers, and their bytes.
    let mut by_old: HashMap<String, (Vec<u64>, u64)> = HashMap::new();
    let mut live = |key: &str, size: u64| {
        if keep.contains(key) {
            return true;
        }
        let Some((node, seq)) = segment(key) else { return false };
        if after.get(&node).is_some_and(|a| seq > *a) {
            return true;
        }
        if !lowest.get(&node).is_some_and(|a| seq > *a) {
            return false;
        }
        let (seqs, bytes) = by_old.entry(node).or_default();
        seqs.push(seq);
        *bytes += size;
        kept == LogKept::All
    };
    let cutoff = if min_age.is_zero() { read } else { started - min_age.as_millis() as i64 };
    let mut next = HashMap::new();
    let mut doomed = Vec::new();
    for (key, size) in candidates {
        if live(&key, size) {
            continue;
        }
        st.unreferenced += 1;
        let since = pending.remove(&key).unwrap_or(read);
        if since <= cutoff {
            doomed.push((key, size));
        } else {
            next.insert(key, since);
        }
    }
    for (node, (seqs, bytes)) in &mut by_old {
        seqs.sort_unstable();
        st.kept_by_old += seqs.len();
        st.kept_by_old_bytes += *bytes;
        tracing::info!(node, segments = seqs.len(), bytes = *bytes, deletes = kept == LogKept::Current, "nosql storage gc: log that only old versions' and snapshots' positions keep");
        let mut dbs: Vec<(usize, &String, u64)> = old[node].iter().map(|(db, a)| (seqs.len() - seqs.partition_point(|s| s <= a), db, *a)).filter(|(n, ..)| *n > 0).collect();
        dbs.sort_unstable_by(|a, b| b.cmp(a));
        for (segments, db, after) in dbs.into_iter().take(NAMED) {
            tracing::info!(node, db, after, segments, "nosql storage gc: a database whose old versions or snapshots keep it");
        }
    }
    let results = futures::stream::iter(doomed.into_iter().map(|(key, size)| async move { objects.delete(&key).await.map(|()| size) })).buffer_unordered(16).collect::<Vec<_>>().await;
    for r in results {
        st.deleted_bytes += r?;
        st.deleted += 1;
    }
    objects.put(GC_STATE, Bytes::from(serde_json::to_vec(&next)?)).await?;
    Ok(st)
}

/// The keys of a database's manifest versions written before `horizon_ms`, except the newest of
/// them, and the oldest kept version's smallest flushed position (frames above it may still be
/// replayed by a restore).
pub async fn expired_versions(objects: &Objects, db: &str, horizon_ms: i64) -> Result<(Vec<String>, Option<u64>)> {
    let versions = manifest::list_versions(objects, db).await?;
    if versions.is_empty() {
        return Ok((Vec::new(), None));
    }
    // First version written at or after the horizon (versions are written in order).
    let (mut lo, mut hi) = (0usize, versions.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        match manifest::read_json(objects, &versions[mid].1).await? {
            Some(m) if m.written_ms >= horizon_ms => hi = mid,
            _ => lo = mid + 1,
        }
    }
    let keep_from = lo.saturating_sub(1);
    let floor = manifest::read_json(objects, &versions[keep_from].1).await?.map(|m| m.min_flushed());
    let expired = versions.into_iter().take(keep_from).map(|(_, key)| key).collect();
    Ok((expired, floor))
}

/// Delete a database's manifests but the current one and its `version`: nobody goes back to them.
pub async fn forget_before(objects: &Objects, db: &str, version: u64) -> Result<()> {
    let kept = [manifest::manifest_key(db), manifest::version_key(db, version)];
    for (key, _) in objects.list(&format!("nosql/db/{db}/")).await? {
        if is_manifest(&key) && !kept.contains(&key) {
            objects.delete(&key).await?;
        }
    }
    Ok(())
}

/// Delete a database's manifests (current, versions, snapshots). Its objects become
/// collectable once no branch references them.
pub async fn delete_database(objects: &Objects, db: &str) -> Result<usize> {
    let mut n = 0;
    for (key, _) in objects.list(&format!("nosql/db/{db}/")).await? {
        if is_manifest(&key) {
            objects.delete(&key).await?;
            n += 1;
        }
    }
    Ok(n)
}
