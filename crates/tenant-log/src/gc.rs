//! Deleting what no manifest names (the crate's documentation, "What is kept, and for whom").

use crate::manifest::{self, Manifest, Place, TENANTS, keys_in, manifest_key, now_ms, parse_key};
use crate::segment::{self, Index};
use crate::tuning::tuning;
use crate::{Error, Result};
use anyhow::Context;
use futures::{StreamExt, TryStreamExt};
use pg_storage::Objects;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// The keys found unneeded by an earlier pass, and when it first found them so.
const PENDING: &str = "dblog/gc/pending.zst";
const AT_ONCE: usize = 64;

/// `keys`, and every key the log's own objects among them name. Of keys that were `dropped` some may
/// be gone, by the clock of the node that collected them.
async fn follow(objects: &Objects, keys: impl IntoIterator<Item = String>, dropped: bool, seen: &mut HashSet<String>) -> anyhow::Result<()> {
    let mut next: Vec<String> = keys.into_iter().filter(|k| seen.insert(k.clone())).collect();
    while !next.is_empty() {
        let found: Vec<Vec<String>> = futures::stream::iter(next).map(|k| async move {
            match keys_in(objects, &k).await {
                Err(_) if dropped && !objects.exists(&k).await? => Ok(Vec::new()),
                r => r,
            }
        }).buffer_unordered(AT_ONCE).try_collect().await?;
        next = found.into_iter().flatten().filter(|k| seen.insert(k.clone())).collect();
    }
    Ok(())
}

pub async fn collect(objects: &Objects, quarantine: Duration) -> Result<u64> {
    let now = now_ms();
    let old = now - quarantine.as_millis() as i64;
    // What may go is listed before any manifest is read: what one written later names is either
    // listed here, and then a manifest before it named it too, or new and not listed.
    let logs: Vec<String> = objects.list("dblog/seg/").await?.into_iter().map(|(k, _)| k).collect();
    let indexes: Vec<String> = objects.list("dblog/idx/").await?.into_iter().map(|(k, _)| k).collect();
    let tenants: Vec<String> = objects.list(TENANTS).await?.into_iter().map(|(k, _)| k).collect();

    let (mut needed, mut segments, mut alive, mut doomed) = (HashSet::new(), HashSet::new(), HashSet::new(), Vec::new());
    // By log: the tenants whose frames there may not be in their manifest yet, with epoch and start.
    let mut runs: HashMap<String, Vec<(String, u64, u64)>> = HashMap::new();
    let ids: Vec<String> = tenants.iter().filter_map(|k| parse_key(k)).filter(|k| (k.1, k.2) == ("", "manifest.json")).map(|k| k.0.into()).collect();
    let mut manifests = futures::stream::iter(ids).map(|id| async move { manifest::read_any(objects, &id).await.map(|m| (id, m)) }).buffer_unordered(AT_ONCE);
    while let Some(r) = manifests.next().await {
        let (id, Some((mut m, version))) = r? else { continue };
        let dropped = m.dropped.iter().filter(|d| d.ms > old).flat_map(|d| d.keys.clone());
        follow(objects, dropped, true, &mut needed).await?;
        if let Some(at) = m.deleted_ms {
            if at <= old {
                doomed.push(manifest_key(&id));
            }
            continue;
        }
        follow(objects, m.keys(), false, &mut needed).await?;
        for p in &m.pieces {
            if let Place::Segment { log, seq, .. } = &p.place {
                segments.insert(segment::segment_key(log, *seq));
            }
        }
        for r in &m.runs {
            runs.entry(r.log.clone()).or_default().push((id.clone(), r.epoch, r.after));
        }
        // Nobody else lets a sleeping tenant's history go when its time is over. What this drops
        // stays for the quarantine. Whoever opens the tenant just now goes first.
        if m.runs.is_empty() && m.trim(now) {
            m.made = rand::random();
            if let Err(e) = objects.put_if(&manifest_key(&id), m.json()?, Some(&version)).await {
                tracing::warn!(tenant = id, error = %e, "dropping history past its retention failed");
            }
        }
        alive.insert(id);
    }
    drop(manifests);

    for (log, runs) in &runs {
        needed_segments(objects, log, runs, &logs, &indexes, &mut segments).await?;
    }
    let live = |key: &str| {
        if key.starts_with("dblog/seg/") {
            return segments.contains(key);
        }
        if let Some((log, end)) = key.strip_prefix("dblog/idx/").and_then(|k| k.split_once('/')) {
            let end = segment::seq_of(end).unwrap_or(u64::MAX);
            return runs.get(log).is_some_and(|r| r.iter().any(|(_, _, after)| *after < end));
        }
        match parse_key(key) {
            Some((_, "b", child)) => alive.contains(child),
            Some((_, "o" | "h", _)) => needed.contains(key),
            // A manifest goes only as what is left of a deleted tenant.
            _ => true,
        }
    };
    let pending: HashMap<String, i64> = match objects.get(PENDING).await? {
        Some(raw) => segment::unpack_json(&raw)?,
        None => HashMap::new(),
    };
    let mut still = HashMap::new();
    for key in logs.iter().chain(&indexes).chain(&tenants).filter(|k| !live(k)) {
        match pending.get(key).copied().unwrap_or(now) {
            since if since <= old => doomed.push(key.clone()),
            since => _ = still.insert(key.clone(), since),
        }
    }
    let gone = doomed.len() as u64;
    futures::stream::iter(doomed).map(|k| async move { objects.delete(&k).await }).buffer_unordered(AT_ONCE).try_collect::<Vec<()>>().await?;
    if still != pending {
        manifest::put_json(objects, PENDING, &still).await?;
    }
    Ok(gone)
}

/// The segments of `log` that hold frames of `runs`, or a fence that ends one.
async fn needed_segments(objects: &Objects, log: &str, runs: &[(String, u64, u64)], logs: &[String], indexes: &[String], needed: &mut HashSet<String>) -> anyhow::Result<()> {
    let (prefix, index_prefix) = (segment::segment_prefix(log), segment::index_prefix(log));
    let after = runs.iter().map(|r| r.2).min().unwrap_or(u64::MAX);
    let ends: Vec<u64> = indexes.iter().filter(|k| k.starts_with(&index_prefix)).filter_map(|k| segment::seq_of(k)).filter(|e| *e > after).collect();
    let indexed = ends.iter().max().copied().unwrap_or(0);
    let mut stored = HashSet::new();
    for key in logs.iter().filter(|k| k.starts_with(&prefix)) {
        let Some(seq) = segment::seq_of(key) else { continue };
        if seq > indexed.max(after) {
            // No index says what it holds. Its number must stay taken, too.
            needed.insert(key.clone());
        } else if seq > after {
            stored.insert(seq);
        }
    }
    // A block whose segments are all gone tells nothing.
    let ends = ends.into_iter().filter(|e| (e - tuning().block + 1..=*e).any(|s| stored.contains(&s))).collect::<Vec<_>>();
    let mut read = futures::stream::iter(ends).map(|e| async move { manifest::get_json::<Index>(objects, &segment::index_key(log, e)).await }).buffer_unordered(8);
    let mut by_tenant: HashMap<&str, Vec<(u64, u64)>> = HashMap::new();
    for (id, epoch, after) in runs {
        by_tenant.entry(id).or_default().push((*epoch, *after));
    }
    while let Some(index) = read.next().await {
        let index = index?;
        let of = |id: &str| by_tenant.get(id).into_iter().flatten();
        let frames = index.entries.iter().filter(|(seq, e)| of(&e.tenant).any(|(epoch, after)| e.epoch == *epoch && seq > after)).map(|(seq, _)| *seq);
        let fences = index.fences.iter().filter(|(seq, f)| of(&f.tenant).any(|(epoch, after)| f.epoch > *epoch && seq > after)).map(|(seq, _)| *seq);
        needed.extend(frames.chain(fences).map(|seq| segment::segment_key(log, seq)));
    }
    Ok(())
}

pub async fn stored_bytes(objects: &Objects, id: &str) -> Result<(u64, u64)> {
    async fn needs(objects: &Objects, m: &Manifest) -> anyhow::Result<HashSet<String>> {
        let mut keys = HashSet::new();
        follow(objects, m.keys(), false, &mut keys).await?;
        Ok(keys)
    }
    let (m, _) = manifest::read(objects, id).await?;
    let mine = needs(objects, &m).await?;
    // Whoever may share them: those they come from, and all that was branched from those.
    let mut family: Vec<String> = mine.iter().filter_map(|k| Some(parse_key(k)?.0.to_string())).chain([id.to_string()]).collect::<HashSet<_>>().into_iter().collect();
    let (mut seen, mut sizes, mut others): (HashSet<String>, HashMap<String, u64>, HashSet<String>) = (family.iter().cloned().collect(), HashMap::new(), HashSet::new());
    while let Some(t) = family.pop() {
        let listed = objects.list(&format!("{TENANTS}{t}/")).await?;
        for (key, size) in listed {
            if let Some((_, "b", child)) = parse_key(&key)
                && seen.insert(child.into())
            {
                family.push(child.into());
            }
            sizes.insert(key, size);
        }
        if t != id
            && let Some((m, _)) = manifest::read_any(objects, &t).await?.filter(|(m, _)| m.deleted_ms.is_none())
        {
            others.extend(needs(objects, &m).await?);
        }
    }
    let segments: u64 = m.pieces.iter().map(|p| if let Place::Segment { at, .. } = &p.place { at.packed * at.len / at.raw.max(1) } else { 0 }).sum();
    let itself = segments + sizes.get(&manifest_key(id)).copied().unwrap_or(0);
    let (mut own, mut all) = (itself, itself);
    for key in &mine {
        let size = sizes.get(key).copied().with_context(|| format!("{id} needs {key}, which isn't there")).map_err(Error::Storage)?;
        all += size;
        if !others.contains(key) {
            own += size;
        }
    }
    Ok((own, all))
}
