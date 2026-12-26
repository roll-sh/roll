//! Deleting what no manifest names (the crate's documentation, "What is kept, and for whom").
//!
//! A busy node writes 1.7 million segments in a day of quarantine. So the book has them as ranges, a
//! pass reads an index when it's new, while something in it is needed, and once more before it goes;
//! and it holds a few at a time.

use crate::manifest::{self, Manifest, Place, Run, TENANTS, child_key, keys_in, made_ms, manifest_key, now_ms, parse_key};
use crate::ranges::Ranges;
use crate::segment::{self, Entry, Fence, Index, Note, index_key, segment_key};
use crate::tuning::tuning;
use crate::{Collected, Error, Result};
use anyhow::Context;
use futures::{StreamExt, TryStreamExt};
use pg_storage::{ObjectVersion, Objects};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

/// What the passes know. Swapped by each: of two at a time one gives up before it deletes anything.
const BOOK: &str = "dblog/gc/book.zst";
/// It may unpack to this much.
const MAX_BOOK: u64 = 1 << 30;
const AT_ONCE: usize = 64;

/// Sorted, so that a pass that changes nothing writes nothing.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Book {
    logs: BTreeMap<String, LogBook>,
    /// By tenant: the keys it let go of (without its part), and when.
    dropped: BTreeMap<String, BTreeMap<String, i64>>,
    /// Tenants to look at: when, and whether to list what is stored for them.
    look: BTreeMap<String, (i64, bool)>,
    /// What the last pass deleted. If it died on the way, the next one goes on.
    doomed: Doomed,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Doomed {
    keys: BTreeSet<String>,
    /// By log: segments, and blocks whose index goes.
    logs: BTreeMap<String, (Ranges, Ranges)>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct LogBook {
    segments: Side,
    /// By number of their block, from 1.
    indexes: Side,
}

/// Objects of a log that are there.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Side {
    /// Their notes are in the book.
    read: Ranges,
    /// Nobody needs them, by when that was first found.
    unneeded: BTreeMap<i64, Ranges>,
    /// Found so again half a quarantine later. A manifest that names a log is stored within a quarter
    /// after it was decided from which segment on, so nobody will need them any more, and
    /// nobody has to look again.
    settled: BTreeMap<i64, Ranges>,
}

impl Side {
    fn keep(&mut self, there: &Ranges) {
        self.read = self.read.both(there);
        for of in [&mut self.unneeded, &mut self.settled] {
            of.retain(|_, r| {
                *r = r.both(there);
                !r.is_empty()
            });
        }
    }

    /// Those of `there` that a pass has to look at: what isn't unneeded, and what has been for long
    /// enough to settle.
    fn open(&self, there: &Ranges, now: i64, quarantine: i64) -> Ranges {
        let waits = self.unneeded.range(now - quarantine / 2 + 1..).map(|(_, r)| r);
        self.settled.values().chain(waits).fold(there.clone(), |left, r| left.without(r))
    }

    /// Take note of what is `needed`. Returns what goes now.
    fn judge(&mut self, there: &Ranges, needed: &Ranges, now: i64, quarantine: i64) -> Ranges {
        let mut new = self.settled.values().fold(there.without(needed), |left, r| left.without(r));
        self.unneeded.retain(|_, r| {
            *r = r.without(needed);
            new = new.without(r);
            !r.is_empty()
        });
        if !new.is_empty() {
            self.unneeded.entry(now).or_default().extend(&new);
        }
        let later = self.unneeded.split_off(&(now - quarantine / 2 + 1));
        for (since, r) in std::mem::replace(&mut self.unneeded, later) {
            self.settled.entry(since).or_default().extend(&r);
        }
        let mut go = Ranges::default();
        for r in self.settled.range(..=now - quarantine).map(|(_, r)| r) {
            go.extend(&r.both(&self.read));
        }
        // (If this pass dies the next one deletes them: they are among the doomed.)
        self.keep(&there.without(&go));
        go
    }
}

impl Book {
    fn look(&mut self, tenant: &str, at: i64, list: bool) {
        let l = self.look.entry(tenant.into()).or_insert((at, list));
        *l = (l.0.min(at), l.1 | list);
    }

    fn drop(&mut self, key: String, at: i64) {
        let Some((id, ..)) = parse_key(&key) else { return };
        let d = self.dropped.entry(id.into()).or_default().entry(key[TENANTS.len() + id.len() + 1..].into()).or_insert(at);
        *d = at.max(*d);
    }

    /// When a pass has something to do that it hasn't now.
    fn next(&self, now: i64, quarantine: i64) -> Option<i64> {
        let look = self.look.values().map(|l| l.0);
        let dropped = self.dropped.values().flat_map(|k| k.values()).map(|at| at + quarantine);
        let sides = self.logs.values().flat_map(|l| [&l.segments, &l.indexes]);
        let sides = sides.flat_map(|s| s.unneeded.keys().map(|at| at + quarantine / 2).chain(s.settled.keys().map(|at| (at + quarantine).max(now + 1))));
        look.chain(dropped).chain(sides).min()
    }

    /// What the keys it remembers take, about.
    fn bytes(&self) -> usize {
        self.dropped.iter().map(|(id, keys)| id.len() + keys.keys().map(|k| k.len() + 24).sum::<usize>()).sum()
    }

    /// Returns about how much bigger that made it.
    fn take(&mut self, notes: Vec<Note>, quarantine: i64) -> usize {
        let bytes = notes.iter().flat_map(|n| &n.keys).map(|k| k.len() + 24).sum();
        for note in notes {
            // The change it tells of is stored within a quarter of the quarantine, or never.
            self.look(&note.tenant, note.ms + quarantine / 2, note.search);
            for k in note.keys {
                self.drop(k, note.ms);
            }
        }
        bytes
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

    /// Not more of them in memory than belongs there.
    fn forget(&mut self) {
        if self.read.len() > 1000 {
            (self.read, self.needs) = Default::default();
        }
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

    /// Whoever a tenant shares objects with knows of it.
    async fn agree(&mut self, id: &str, m: &Manifest) -> Result<()> {
        let Some(parent) = &m.parent else { return Ok(()) };
        self.load([parent.clone()]).await?;
        if !self.get(parent).is_some_and(|(p, _)| p.branched) || !self.objects.exists(&child_key(parent, id)).await? {
            return Err(stop(format!("{id} was branched from {parent}, which doesn't know that")));
        }
        Ok(())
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

/// What a log needs to know of a tenant's manifest.
struct Named {
    run: Option<Run>,
    /// The segments its pieces are in.
    segments: HashSet<(String, u64)>,
}

/// What a log has to keep, as far as it's read.
#[derive(Default)]
struct Needs {
    segments: Ranges,
    /// The first segment some manifest names the log from.
    after: Option<u64>,
}

/// Two lists that have to agree don't (the crate's documentation, "What has to agree"). What is left
/// of them can't say who needs what, so nothing goes until someone has looked.
fn stop(why: String) -> Error {
    tracing::error!(why, "garbage collection stopped before it deleted anything");
    Error::Stopped(why)
}

struct Reader<'a> {
    objects: &'a Objects,
    named: HashMap<String, Option<Named>>,
    /// The size of the book. Over [`crate::Tuning::book`] it takes no more notes, and the segments they
    /// are in stay until it does: the keys it has go after the quarantine.
    bytes: usize,
}

impl Reader<'_> {
    /// What tenants need of the segments these entries and fences are of.
    async fn judge(&mut self, log: &str, entries: &[(u64, Entry)], fences: &[(u64, Fence)], needs: &mut Needs) -> Result<()> {
        let of = entries.iter().map(|e| &e.1.tenant).chain(fences.iter().map(|f| &f.1.tenant));
        let new: HashSet<String> = of.filter(|t| !self.named.contains_key(*t)).cloned().collect();
        let objects = self.objects;
        let read = futures::stream::iter(new).map(|id| async move {
            let named = manifest::read_any(objects, &id).await?.map(|(m, _)| Named {
                segments: m.pieces.iter().filter_map(|p| if let Place::Segment { log, seq, .. } = &p.place { Some((log.clone(), *seq)) } else { None }).collect(),
                run: m.run,
            });
            Ok::<_, Error>((id, named))
        });
        self.named.extend(read.buffer_unordered(AT_ONCE).try_collect::<Vec<_>>().await?);
        let run = |id: &String| self.named[id].as_ref().and_then(|n| n.run.as_ref()).filter(|r| r.log == log);
        for r in entries.iter().map(|e| &e.1.tenant).chain(fences.iter().map(|f| &f.1.tenant)).filter_map(run) {
            needs.after = Some(needs.after.map_or(r.after, |a| a.min(r.after)));
        }
        for (seq, e) in entries {
            if self.named[&e.tenant].as_ref().is_some_and(|n| n.segments.contains(&(log.to_string(), *seq))) {
                needs.segments.add(*seq, *seq);
            }
            if run(&e.tenant).is_some_and(|r| r.epoch == e.epoch && *seq > r.after) {
                needs.segments.add(*seq, *seq);
            }
        }
        for (seq, f) in fences {
            if run(&f.tenant).is_some_and(|r| f.epoch > r.epoch && *seq > r.after) {
                needs.segments.add(*seq, *seq);
            }
        }
        Ok(())
    }

    fn room(&self) -> bool {
        self.bytes < tuning().book
    }

    /// Read what isn't settled of a log, and find what goes: segments, and blocks whose index does.
    async fn log(&mut self, log: &str, segments: &Ranges, indexes: &Ranges, book: &mut Book, now: i64, quarantine: i64) -> Result<(Ranges, Ranges)> {
        let (objects, block) = (self.objects, tuning().block);
        let of_block = |b: u64| ((b - 1) * block + 1, b * block);
        let mut mine = book.logs.remove(log).unwrap_or_default();
        mine.segments.keep(segments);
        mine.indexes.keep(indexes);
        // Also those that settled while there was no room for their notes.
        let mut open = mine.segments.open(segments, now, quarantine);
        open.extend(&segments.without(&mine.segments.read));
        let indexed = indexes.last().unwrap_or(0) * block;
        if let Some(s) = open.iter().take_while(|s| *s <= indexed).find(|s| !indexes.contains((s - 1) / block + 1)) {
            return Err(stop(format!("the index of segment {s} of {log} is gone, and it alone says who needs that")));
        }
        let mut needs = Needs::default();
        let touches = |r: &Ranges, b: u64| r.next(of_block(b).0).is_some_and(|s| s <= of_block(b).1);
        let read: Vec<u64> = indexes.iter().filter(|b| !mine.indexes.read.contains(*b) || touches(&open, *b)).collect();
        let mut read = futures::stream::iter(read).map(|b| async move { anyhow::Ok((b, manifest::get_json::<Index>(objects, &index_key(log, b * block)).await?)) }).buffered(4);
        while let Some(r) = read.next().await {
            let (b, index) = r?;
            self.judge(log, &index.entries, &index.fences, &mut needs).await?;
            if !mine.indexes.read.contains(b) && self.room() {
                self.bytes += book.take(index.notes, quarantine);
                mine.indexes.read.add(b, b);
                mine.segments.read.add(of_block(b).0, of_block(b).1);
            }
        }
        drop(read);
        // Those that no index describes yet.
        let read: Vec<u64> = open.after(indexed).iter().collect();
        let mut read = futures::stream::iter(read).map(|seq| async move { anyhow::Ok((seq, segment::read_header(objects, &segment_key(log, seq)).await?.0)) }).buffer_unordered(AT_ONCE);
        while let Some(r) = read.next().await {
            let (seq, header) = r?;
            let entries: Vec<_> = header.entries.into_iter().map(|e| (seq, e)).collect();
            let fences: Vec<_> = header.fences.into_iter().map(|f| (seq, f)).collect();
            self.judge(log, &entries, &fences, &mut needs).await?;
            if !mine.segments.read.contains(seq) && (header.notes.is_empty() || self.room()) {
                self.bytes += book.take(header.notes, quarantine);
                mine.segments.read.add(seq, seq);
            }
        }
        drop(read);
        if let Some(after) = needs.after {
            let mut read = Ranges::default();
            if after < indexed {
                read.add(after / block + 1, indexed / block);
            }
            if let Some(b) = read.without(indexes).next(0) {
                return Err(stop(format!("a tenant writes to {log} from segment {after} on, and index {b} is gone")));
            }
            // Whoever looks for the end of the log takes the first number that is free.
            needs.segments.extend(&segments.after(after.max(indexed)));
        }
        let mut blocks = Ranges::default();
        for b in indexes.iter().filter(|b| needs.after.is_some_and(|a| b * block > a) || touches(&needs.segments, *b)) {
            blocks.add(b, b);
        }
        let go = (mine.segments.judge(segments, &needs.segments, now, quarantine), mine.indexes.judge(indexes, &blocks, now, quarantine));
        book.logs.insert(log.into(), mine);
        Ok(go)
    }
}

impl Reader<'_> {
    /// What the manifests read in this pass name is there, and stays.
    async fn agree(&self, logs: &BTreeMap<String, (Ranges, Ranges)>, doomed: &Doomed) -> Result<()> {
        let block = tuning().block;
        for (id, named) in self.named.iter().filter_map(|(id, n)| Some((id, n.as_ref()?))) {
            if named.run.is_none() && !named.segments.is_empty() {
                return Err(stop(format!("{id} has frames in segments, but names no log")));
            }
            for (log, seq) in &named.segments {
                if doomed.logs.get(log).is_some_and(|(s, i)| s.contains(*seq) || i.contains((seq - 1) / block + 1)) {
                    return Err(stop(format!("{id} needs segment {seq} of {log}, which nothing else says")));
                }
                // One that isn't listed came later, if all is well.
                if logs.get(log).is_none_or(|l| !l.0.contains(*seq)) && !self.objects.exists(&segment_key(log, *seq)).await? {
                    return Err(stop(format!("{id} needs segment {seq} of {log}, which is gone")));
                }
            }
        }
        Ok(())
    }
}

pub async fn collect(objects: &Objects, quarantine: Duration) -> Result<Collected> {
    let now = now_ms();
    let quarantine = quarantine.as_millis() as i64;
    let old = now - quarantine;
    let (before, version) = match objects.get_versioned(BOOK).await? {
        Some((raw, v)) => (serde_json::from_slice::<Book>(&segment::unpack(&raw, MAX_BOOK)?).context("the book of garbage collection")?, Some(v)),
        None => Default::default(),
    };
    let mut book = before.clone();
    std::mem::take(&mut book.doomed).delete(objects).await?;

    // The logs are listed before any manifest is read: a manifest that names one later does so from
    // after the last segment listed here.
    let mut logs: BTreeMap<String, (Ranges, Ranges)> = BTreeMap::new();
    let block = tuning().block;
    for (prefix, index) in [("dblog/seg/", false), ("dblog/idx/", true)] {
        let of = |key: &str, _| {
            let Some((log, seq)) = key[prefix.len()..].split_once('/').and_then(|(l, s)| Some((l, segment::seq_of(s)?))) else { return };
            if !logs.contains_key(log) {
                logs.insert(log.into(), Default::default());
            }
            let there = logs.get_mut(log).expect("just added");
            if index { there.1.add(seq / block, seq / block) } else { there.0.add(seq, seq) }
        };
        objects.list_each(prefix, of).await?;
    }
    book.logs.retain(|l, _| logs.contains_key(l));
    let mut reader = Reader { objects, named: HashMap::new(), bytes: book.bytes() };
    for (log, (segments, indexes)) in &logs {
        let go = reader.log(log, segments, indexes, &mut book, now, quarantine).await?;
        if !go.0.is_empty() || !go.1.is_empty() {
            book.doomed.logs.insert(log.clone(), go);
        }
    }
    reader.agree(&logs, &book.doomed).await?;
    drop(reader);

    // Keys whose time is over, by whose they are: only it and its branches can need them.
    let mut manifests = Manifests { objects, read: HashMap::new(), needs: HashMap::new() };
    let mut due: Vec<(String, Vec<String>)> = Vec::new();
    book.dropped.retain(|id, keys| {
        let over: Vec<String> = keys.iter().filter(|(_, at)| **at <= old).map(|(k, _)| k.clone()).collect();
        for k in &over {
            keys.remove(k);
        }
        if !over.is_empty() {
            due.push((id.clone(), over.into_iter().map(|k| format!("{TENANTS}{id}/{k}")).collect()));
        }
        !keys.is_empty()
    });
    for (owner, keys) in due {
        manifests.forget();
        for key in keys {
            if manifests.needs(&owner).await?.contains(&key) {
                continue;
            }
            let mut all = HashSet::from([key.clone()]);
            // It may name others, which were needed only for it. It's gone if an earlier pass got so far.
            if objects_name(&key) && objects.exists(&key).await? {
                follow(objects, keys_in(objects, &key).await?, &mut all).await?;
            }
            for k in all {
                let Some((owner, ..)) = parse_key(&k) else { continue };
                if !manifests.needs(owner).await?.contains(&k) {
                    book.doomed.keys.insert(k);
                }
            }
        }
    }

    // Tenants that changed, or whose history ends.
    let due: Vec<(String, bool)> = book.look.iter().filter(|(_, (at, _))| *at <= now).map(|(id, (_, list))| (id.clone(), *list)).collect();
    // `again`: what is to be looked at in the next pass, a tenant that goes now in case this one dies
    // before, and what it was branched from, which may be waiting for just that.
    let (mut shorter, mut removed, mut again) = (Vec::new(), Vec::new(), Vec::new());
    for (n, (id, list)) in due.iter().cloned().enumerate() {
        if n % AT_ONCE == 0 {
            manifests.forget();
            manifests.load(due[n..].iter().take(AT_ONCE).map(|d| d.0.clone())).await?;
        }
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
                book.doomed.keys.extend(go.into_iter().cloned());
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
        manifests.agree(&id, &m).await?;
        if list {
            // What was under way when its owner died is named by now, or never will be.
            let listed = objects.list(&format!("{TENANTS}{id}/")).await?;
            let needs = manifests.needs(&id).await?;
            let there: HashSet<&String> = listed.iter().map(|(k, _)| k).collect();
            if let Some(k) = m.keys().iter().find(|k| parse_key(k).is_some_and(|k| k.0 == id) && !there.contains(k)) {
                return Err(stop(format!("{id} needs {k}, which is gone")));
            }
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

    for (id, m) in manifests.read.iter().filter_map(|(id, m)| Some((id, &m.as_ref()?.0))) {
        if let Some(k) = m.keys().into_iter().find(|k| book.doomed.keys.contains(k)) {
            return Err(stop(format!("{id} needs {k}, which its owner doesn't know")));
        }
    }

    // First what is known, then what follows from it.
    let gone = book.doomed.count() + removed.len() as u64;
    let next_ms = book.next(now, quarantine);
    if book != before && objects.put_if(BOOK, segment::pack_json(&book)?, version.as_ref()).await?.is_none() {
        return Err(Error::Storage(anyhow::anyhow!("garbage is being collected elsewhere")));
    }
    for (id, m, version) in shorter {
        // Whoever opens the tenant just now goes first; its history ends another time.
        if let Err(e) = objects.put_if(&manifest_key(&id), m.json()?, Some(&version)).await {
            tracing::warn!(tenant = id, error = %e, "dropping history past its retention failed");
        }
    }
    book.doomed.delete(objects).await?;
    for (rest, manifest) in removed {
        // Another pass may have been faster, and the name be in use again.
        let still = objects.get(&manifest).await?.is_some_and(|raw| serde_json::from_slice::<Manifest>(&raw).is_ok_and(|m| m.deleted_ms.is_some()));
        if !still {
            continue;
        }
        objects.delete_all(rest.into_iter()).await?;
        objects.delete(&manifest).await?;
    }
    Ok(Collected { gone, next_ms })
}

impl Doomed {
    fn count(&self) -> u64 {
        self.keys.len() as u64 + self.logs.values().map(|(s, i)| s.len() + i.len()).sum::<u64>()
    }

    async fn delete(self, objects: &Objects) -> anyhow::Result<()> {
        if self.count() == 0 {
            return Ok(());
        }
        let block = tuning().block;
        let logs = self.logs.into_iter().flat_map(move |(log, (segments, blocks))| {
            let of = log.clone();
            segments.into_numbers().map(move |s| segment_key(&log, s)).chain(blocks.into_numbers().map(move |b| index_key(&of, b * block)))
        });
        objects.delete_all(self.keys.into_iter().chain(logs)).await
    }
}

/// Whether an object can name others.
fn objects_name(key: &str) -> bool {
    parse_key(key).is_some_and(|k| k.1 == "h" && !k.2.ends_with(".frames"))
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
