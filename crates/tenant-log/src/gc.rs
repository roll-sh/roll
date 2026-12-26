//! Deleting what no manifest names (the crate's documentation, "What is kept, and for whom").

use crate::manifest::{self, Manifest, Place, Run, TENANTS, child_key, keys_in, made_ms, manifest_key, now_ms, parse_key};
use crate::segment::{self, Entry, Fence, Index, Note, index_key, segment_key};
use crate::{Error, Result};
use anyhow::Context;
use futures::{StreamExt, TryStreamExt};
use pg_storage::{ObjectVersion, Objects};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

/// What the passes know. Swapped by each: of two at a time one gives up before it deletes anything.
const BOOK: &str = "dblog/gc/book.zst";
const AT_ONCE: usize = 64;

/// Sorted, so that a pass that changes nothing writes nothing.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Book {
    /// The segments and indexes there are whose notes are in here.
    read: BTreeSet<String>,
    /// Keys a tenant let go of, and when.
    dropped: BTreeMap<String, i64>,
    /// Tenants to look at: when, and whether to list what is stored for them.
    look: BTreeMap<String, (i64, bool)>,
    /// Segments and indexes nobody needs, and since when they were found so.
    unneeded: BTreeMap<String, i64>,
    /// What the last pass deleted. If it died on the way, the next one goes on.
    doomed: BTreeSet<String>,
}

impl Book {
    fn look(&mut self, tenant: &str, at: i64, list: bool) {
        let l = self.look.entry(tenant.into()).or_insert((at, list));
        *l = (l.0.min(at), l.1 | list);
    }

    fn drop(&mut self, key: String, at: i64) {
        let d = self.dropped.entry(key).or_insert(at);
        *d = at.max(*d);
    }
}

/// `keys`, and every key the log's own objects among them name.
async fn follow(objects: &Objects, keys: impl IntoIterator<Item = String>, seen: &mut HashSet<String>) -> anyhow::Result<()> {
    let mut next: Vec<String> = keys.into_iter().filter(|k| seen.insert(k.clone())).collect();
    while !next.is_empty() {
        let found: Vec<Vec<String>> = futures::stream::iter(next).map(|k| async move { keys_in(objects, &k).await }).buffer_unordered(AT_ONCE).try_collect().await?;
        next = found.into_iter().flatten().filter(|k| seen.insert(k.clone())).collect();
    }
    Ok(())
}

/// Manifests as they were when the pass first asked for them.
struct Manifests<'a> {
    objects: &'a Objects,
    read: HashMap<String, Option<(Manifest, ObjectVersion)>>,
    /// What a tenant and all that was branched from it need.
    needs: HashMap<String, HashSet<String>>,
}

impl Manifests<'_> {
    async fn load(&mut self, ids: impl IntoIterator<Item = String>) -> Result<()> {
        let new: HashSet<String> = ids.into_iter().filter(|id| !self.read.contains_key(id)).collect();
        let objects = self.objects;
        let read = futures::stream::iter(new).map(|id| async move { Ok::<_, Error>((id.clone(), manifest::read_any(objects, &id).await?)) });
        self.read.extend(read.buffer_unordered(AT_ONCE).try_collect::<Vec<_>>().await?);
        Ok(())
    }

    fn get(&self, id: &str) -> Option<&(Manifest, ObjectVersion)> {
        self.read.get(id)?.as_ref()
    }

    /// What was branched from the tenant and is still there, if only for what was branched from that.
    async fn children(&mut self, id: &str) -> Result<Vec<String>> {
        let children: Vec<String> = self.objects.list(&child_key(id, "")).await?.iter().filter_map(|(k, _)| Some(parse_key(k)?.2.to_string())).collect();
        self.load(children.iter().cloned()).await?;
        Ok(children.into_iter().filter(|c| self.get(c).is_some()).collect())
    }

    async fn needs(&mut self, id: &str) -> Result<&HashSet<String>> {
        if !self.needs.contains_key(id) {
            let (mut keys, mut next) = (HashSet::new(), vec![id.to_string()]);
            while let Some(id) = next.pop() {
                self.load([id.clone()]).await?;
                let Some((m, _)) = self.get(&id) else { continue };
                let branched = m.branched;
                follow(self.objects, m.keys(), &mut keys).await?;
                if branched {
                    next.extend(self.children(&id).await?);
                }
            }
            self.needs.insert(id.into(), keys);
        }
        Ok(&self.needs[id])
    }
}

/// One log, as far as it's still stored.
#[derive(Default)]
struct Stored {
    segments: Vec<u64>,
    /// The ends of the blocks that have an index.
    indexes: Vec<u64>,
    entries: Vec<(u64, Entry)>,
    fences: Vec<(u64, Fence)>,
}

pub async fn collect(objects: &Objects, quarantine: Duration) -> Result<u64> {
    let now = now_ms();
    let quarantine = quarantine.as_millis() as i64;
    let old = now - quarantine;
    let (before, version) = match objects.get_versioned(BOOK).await? {
        Some((raw, v)) => (segment::unpack_json::<Book>(&raw)?, Some(v)),
        None => Default::default(),
    };
    let mut book = before.clone();
    delete(objects, std::mem::take(&mut book.doomed)).await?;

    // The logs are listed before any manifest is read: a manifest that names one later does so from
    // after the last segment listed here.
    let mut logs: BTreeMap<String, Stored> = BTreeMap::new();
    let mut there = BTreeSet::new();
    for (prefix, index) in [("dblog/seg/", false), ("dblog/idx/", true)] {
        for (key, _) in objects.list(prefix).await? {
            let Some((log, seq)) = key[prefix.len()..].split_once('/').and_then(|(l, s)| Some((l, segment::seq_of(s)?))) else { continue };
            let log = logs.entry(log.into()).or_default();
            let of = if index { &mut log.indexes } else { &mut log.segments };
            of.push(seq);
            there.insert(key);
        }
    }
    book.read.retain(|k| there.contains(k));
    book.unneeded.retain(|k, _| there.contains(k));
    for (log, stored) in &mut logs {
        for note in stored.read(objects, log, &mut book).await? {
            // The change it tells of is stored within a quarter of the quarantine, or never.
            book.look(&note.tenant, note.ms + quarantine / 2, note.search);
            for k in note.keys {
                book.drop(k, note.ms);
            }
        }
    }

    let mut manifests = Manifests { objects, read: HashMap::new(), needs: HashMap::new() };
    let named: HashSet<String> = logs.values().flat_map(|l| l.entries.iter().map(|(_, e)| e.tenant.clone())).collect();
    manifests.load(named.iter().cloned()).await?;
    for (log, stored) in &logs {
        let needed = stored.needed(log, &manifests);
        for key in stored.keys(log) {
            if needed.contains(&key) {
                book.unneeded.remove(&key);
            } else if *book.unneeded.entry(key.clone()).or_insert(now) <= old && book.read.contains(&key) {
                book.doomed.insert(key);
            }
        }
    }

    // Keys whose time is over, by whose they are: only it and its branches can need them.
    let due: Vec<String> = book.dropped.iter().filter(|(_, at)| **at <= old).map(|(k, _)| k.clone()).collect();
    for key in due {
        book.dropped.remove(&key);
        let Some((owner, ..)) = parse_key(&key) else { continue };
        let mut keys = HashSet::from([key.clone()]);
        if !manifests.needs(owner).await?.contains(&key) {
            // It may name others, which were needed only for it. It's gone if an earlier pass got so far.
            if objects_name(&key) && objects.exists(&key).await? {
                follow(objects, keys_in(objects, &key).await?, &mut keys).await?;
            }
            for k in keys {
                let Some((owner, ..)) = parse_key(&k) else { continue };
                if !manifests.needs(owner).await?.contains(&k) {
                    book.doomed.insert(k);
                }
            }
        }
    }

    // Tenants that changed, or whose history ends.
    let due: Vec<(String, bool)> = book.look.iter().filter(|(_, (at, _))| *at <= now).map(|(id, (_, list))| (id.clone(), *list)).collect();
    // `again`: what is to be looked at in the next pass, a tenant that goes now in case this one dies
    // before, and what it was branched from, which may be waiting for just that.
    let (mut shorter, mut removed, mut again) = (Vec::new(), Vec::new(), Vec::new());
    manifests.load(due.iter().map(|d| d.0.clone())).await?;
    for (id, list) in due {
        book.look.remove(&id);
        let Some((m, version)) = manifests.get(&id) else { continue };
        let (mut m, version) = (m.clone(), version.clone());
        if let Some(at) = m.deleted_ms {
            if at > old {
                book.look(&id, at + quarantine, false);
                continue;
            }
            let children = if m.branched { manifests.children(&id).await? } else { Vec::new() };
            let needs = manifests.needs(&id).await?;
            let listed = objects.list(&format!("{TENANTS}{id}/")).await?;
            let own = listed.iter().map(|(k, _)| k).filter(|k| parse_key(k).is_some_and(|k| k.1 == "o" || k.1 == "h"));
            let (stay, go): (Vec<&String>, Vec<&String>) = own.partition(|k| needs.contains(*k));
            if !go.is_empty() {
                book.look(&id, now, false);
                book.doomed.extend(go.into_iter().cloned());
            } else if stay.is_empty() && children.is_empty() {
                // Notes of branches that are gone as well.
                let mut rest: Vec<String> = listed.into_iter().map(|(k, _)| k).filter(|k| *k != manifest_key(&id)).collect();
                rest.extend(m.parent.as_ref().map(|p| child_key(p, &id)));
                again.push(id.clone());
                again.extend(m.parent);
                removed.push((rest, manifest_key(&id)));
            }
            continue;
        }
        if list {
            // What was under way when its owner died is named by now, or never will be.
            let listed = objects.list(&format!("{TENANTS}{id}/")).await?;
            let needs = manifests.needs(&id).await?;
            let young = listed.iter().any(|(k, _)| made_ms(k).is_some_and(|at| at > old) && !needs.contains(k));
            for (k, _) in listed.into_iter().filter(|(k, _)| made_ms(k).is_some_and(|at| at <= old) && !needs.contains(k)) {
                book.drop(k, now);
            }
            if young {
                book.look(&id, now + quarantine.max(1), true);
            }
        }
        // An owner that writes to a log sees to its history itself when it next stores a state.
        if m.run.is_none() && m.expires_ms().is_some_and(|at| at <= now) && m.trim(now) {
            for k in std::mem::take(&mut m.dropped) {
                book.drop(k, now);
            }
            m.made = rand::random();
            shorter.push((id.clone(), m.clone(), version));
            // It may not come to that: see again.
            book.look(&id, now + quarantine.max(1), false);
        }
        if let Some(at) = m.expires_ms() {
            book.look(&id, if m.run.is_some() { at.max(now + quarantine) } else { at }.max(now + 1), false);
        }
    }

    for id in again {
        book.look(&id, now, false);
    }

    // First what is known, then what follows from it.
    let gone = (book.doomed.len() + removed.len()) as u64;
    if book != before && objects.put_if(BOOK, segment::pack_json(&book)?, version.as_ref()).await?.is_none() {
        return Err(Error::Storage(anyhow::anyhow!("garbage is being collected elsewhere")));
    }
    for (id, m, version) in shorter {
        // Whoever opens the tenant just now goes first; its history ends another time.
        if let Err(e) = objects.put_if(&manifest_key(&id), m.json()?, Some(&version)).await {
            tracing::warn!(tenant = id, error = %e, "dropping history past its retention failed");
        }
    }
    delete(objects, book.doomed).await?;
    for (rest, manifest) in removed {
        delete(objects, rest).await?;
        objects.delete(&manifest).await?;
    }
    Ok(gone)
}

/// Whether an object can name others.
fn objects_name(key: &str) -> bool {
    parse_key(key).is_some_and(|k| k.1 == "h" && !k.2.ends_with(".frames"))
}

async fn delete(objects: &Objects, keys: impl IntoIterator<Item = String>) -> anyhow::Result<()> {
    futures::stream::iter(keys).map(|k| async move { objects.delete(&k).await }).buffer_unordered(AT_ONCE).try_collect::<Vec<()>>().await?;
    Ok(())
}

impl Stored {
    fn keys<'a>(&'a self, log: &'a str) -> impl Iterator<Item = String> + 'a {
        self.segments.iter().map(move |s| segment_key(log, *s)).chain(self.indexes.iter().map(move |e| index_key(log, *e)))
    }

    /// The last segment an index describes.
    fn indexed(&self) -> u64 {
        self.indexes.iter().max().copied().unwrap_or(0)
    }

    /// Read what the log says, and return the notes that aren't in the book yet.
    async fn read(&mut self, objects: &Objects, log: &str, book: &mut Book) -> Result<Vec<Note>> {
        let mut notes = Vec::new();
        let indexes = futures::stream::iter(self.indexes.clone()).map(|end| async move {
            let key = index_key(log, end);
            Ok::<_, anyhow::Error>((manifest::get_json::<Index>(objects, &key).await?, key))
        });
        let mut indexes = indexes.buffer_unordered(8);
        while let Some(r) = indexes.next().await {
            let (index, key) = r?;
            self.entries.extend(index.entries);
            self.fences.extend(index.fences);
            if book.read.insert(key) {
                notes.extend(index.notes);
            }
        }
        let indexed = self.indexed();
        let tail: Vec<u64> = self.segments.iter().copied().filter(|s| *s > indexed).collect();
        let headers = futures::stream::iter(tail).map(|seq| async move {
            let key = segment_key(log, seq);
            Ok::<_, anyhow::Error>((seq, segment::read_header(objects, &key).await?.0, key))
        });
        let mut headers = headers.buffer_unordered(AT_ONCE);
        while let Some(r) = headers.next().await {
            let (seq, header, key) = r?;
            self.entries.extend(header.entries.into_iter().map(|e| (seq, e)));
            self.fences.extend(header.fences.into_iter().map(|f| (seq, f)));
            if book.read.insert(key) {
                notes.extend(header.notes);
            }
        }
        // The others' notes are in their index.
        book.read.extend(self.segments.iter().filter(|s| **s <= indexed).map(|s| segment_key(log, *s)));
        Ok(notes)
    }

    /// Those that hold frames of a tenant whose manifest doesn't have them, or a fence that ends such
    /// frames; and all whose number says how far the log goes.
    fn needed(&self, log: &str, manifests: &Manifests<'_>) -> HashSet<String> {
        let run = |id: &str| manifests.get(id).and_then(|(m, _)| m.run.as_ref()).filter(|r| r.log == log);
        let mut needed = HashSet::new();
        let mut runs: Vec<&Run> = Vec::new();
        for (seq, e) in &self.entries {
            if let Some((m, _)) = manifests.get(&e.tenant) {
                needed.extend(m.pieces.iter().filter_map(|p| match &p.place {
                    Place::Segment { log: l, seq: s, .. } if l == log && s == seq => Some(segment_key(log, *seq)),
                    _ => None,
                }));
            }
            if let Some(r) = run(&e.tenant).filter(|r| r.epoch == e.epoch) {
                runs.push(r);
                if *seq > r.after {
                    needed.insert(segment_key(log, *seq));
                }
            }
        }
        for (seq, f) in &self.fences {
            if run(&f.tenant).is_some_and(|r| f.epoch > r.epoch && *seq > r.after) {
                needed.insert(segment_key(log, *seq));
            }
        }
        if let Some(after) = runs.iter().map(|r| r.after).min() {
            needed.extend(self.segments.iter().filter(|s| **s > after.max(self.indexed())).map(|s| segment_key(log, *s)));
            needed.extend(self.indexes.iter().filter(|e| **e > after).map(|e| index_key(log, *e)));
        }
        needed
    }
}

pub async fn stored_bytes(objects: &Objects, id: &str) -> Result<(u64, u64)> {
    async fn needs(objects: &Objects, m: &Manifest) -> anyhow::Result<HashSet<String>> {
        let mut keys = HashSet::new();
        follow(objects, m.keys(), &mut keys).await?;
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
