//! Deleting what no manifest names (the crate's documentation, "What is kept, and for whom").
//!
//! A busy node writes 1.7 million segments in a day of quarantine. So the book has them as ranges, a
//! pass reads an index when it's new, while something in it is needed, and once more before it goes;
//! and it holds a few at a time.

use crate::manifest::{self, Manifest, Place, Run, TENANTS, Versioned, child_key, keys_in, made_ms, manifest_key, now_ms, parse_key};
use crate::ranges::Ranges;
use crate::segment::{self, Entry, Fence, Index, Note, index_key, segment_key};
use crate::tuning::{HashMap, HashSet, tuning};
use crate::{Collected, Error, Kept, Result, for_the_log, is_newer};
use anyhow::Context;
use futures::{StreamExt, TryStreamExt};
use pg_storage::{ObjectVersion, Objects};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// What the passes know. Swapped by each: of two at a time one gives up before it deletes anything.
pub(crate) const BOOK: &str = "dblog/gc/book.zst";
/// It may unpack to this much.
const MAX_BOOK: u64 = 1 << 30;
const AT_ONCE: usize = 64;
/// A fence that no index covers stays for so many quarantines: the log's writer may be suspended, and is to
/// meet it when it goes on, whatever its clocks say then. One that an index covers it has met.
const FENCES: i64 = 30;

/// When the quarantine begins of what a pass finds now. Not when the pass began: what somebody let go of before it read their
/// manifest would go that much earlier. (`now`: when it began. Without a quarantine it goes in the same pass.)
fn found(now: i64, quarantine: i64) -> i64 {
    if quarantine == 0 { now } else { now.max(now_ms()) }
}

/// Sorted, so that a pass that changes nothing writes nothing.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Book {
    /// [`manifest::KNOWS`]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u32>,
    pub logs: BTreeMap<String, LogBook>,
    /// By tenant: the keys it let go of (without its part), and when.
    pub dropped: BTreeMap<String, BTreeMap<String, i64>>,
    /// Tenants to look at: when, and whether to list what is stored for them.
    pub look: BTreeMap<String, (i64, bool)>,
    /// What the last pass was about to delete, segments and indexes aside. If it died on the way, the next
    /// one judges these again.
    pub doomed: BTreeSet<String>,
    /// Of whom the last pass said who pays, or couldn't. The next one says it again.
    #[serde(default)]
    pub told: BTreeSet<String>,
    /// Whose history the pass that last looked at them made shorter. The next one that does says what they store.
    #[serde(default)]
    pub shorter: BTreeSet<String>,
}

/// What a pass deletes.
#[derive(Default)]
struct Doomed {
    keys: BTreeSet<String>,
    /// By log: segments, and blocks whose index goes.
    logs: BTreeMap<String, (Ranges, Ranges)>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct LogBook {
    pub segments: Side,
    /// By number of their block, from 1.
    pub indexes: Side,
    /// Blocks whose index was deleted, and with it or before all segments in them.
    pub gone: Ranges,
    /// Segments with a fence that no index covers, and when a pass first saw them.
    #[serde(default)]
    pub fences: BTreeMap<u64, i64>,
}

/// Objects of a log that are there.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Side {
    /// Their notes are in the book.
    pub read: Ranges,
    /// Nobody needs them, by when that was first found.
    pub unneeded: BTreeMap<i64, Ranges>,
    /// Found so again half a quarantine later. A manifest that names a log is stored within a quarter
    /// after it was decided from which segment on, so nobody will need them any more. They are looked at
    /// once more before they go.
    pub settled: BTreeMap<i64, Ranges>,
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
    /// enough to settle, or to go.
    fn open(&self, there: &Ranges, now: i64, quarantine: i64) -> Ranges {
        let unneeded = self.unneeded.range(now - quarantine / 2 + 1..);
        let settled = self.settled.range(now - quarantine + 1..);
        unneeded.chain(settled).fold(there.clone(), |left, (_, r)| left.without(r))
    }

    /// Take note of what is `needed`, as far as this pass has looked ([`Side::open`]). Returns what goes now.
    fn judge(&mut self, there: &Ranges, needed: &Ranges, now: i64, quarantine: i64) -> Ranges {
        let mut new = self.settled.values().fold(there.without(needed), |left, r| left.without(r));
        self.unneeded.retain(|_, r| {
            *r = r.without(needed);
            new = new.without(r);
            !r.is_empty()
        });
        self.settled.retain(|_, r| {
            *r = r.without(needed);
            !r.is_empty()
        });
        if !new.is_empty() {
            self.unneeded.entry(found(now, quarantine)).or_default().extend(&new);
        }
        let later = self.unneeded.split_off(&(now - quarantine / 2 + 1));
        for (since, r) in std::mem::replace(&mut self.unneeded, later) {
            self.settled.entry(since).or_default().extend(&r);
        }
        let mut go = Ranges::default();
        for r in self.settled.range(..=now - quarantine).map(|(_, r)| r) {
            go.extend(&r.both(&self.read));
        }
        // If this pass dies they are as any that nobody has looked at.
        self.keep(&there.without(&go));
        go
    }
}

impl Versioned for Book {
    fn version(&self) -> Option<u32> {
        self.v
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

    /// When somebody let go of it, if it waits for its turn.
    fn dropped_at(&self, key: &str) -> Option<i64> {
        let (id, ..) = parse_key(key)?;
        self.dropped.get(id)?.get(&key[TENANTS.len() + id.len() + 1..]).copied()
    }

    /// When a pass has something to do that it hasn't now.
    /// (Not for what is `doomed`: what storage refuses to delete waits for a pass that has another reason, and isn't one every time.)
    fn next(&self, now: i64, quarantine: i64) -> Option<i64> {
        let look = self.look.values().map(|l| l.0);
        let dropped = self.dropped.values().flat_map(|k| k.values()).map(|at| at + quarantine);
        let sides = self.logs.values().flat_map(|l| [&l.segments, &l.indexes]);
        let sides = sides.flat_map(|s| s.unneeded.keys().map(|at| at + quarantine / 2).chain(s.settled.keys().map(|at| (at + quarantine).max(now + 1))));
        let fences = self.logs.values().flat_map(|l| l.fences.values()).map(|at| at + FENCES * quarantine).filter(|at| *at > now);
        look.chain(dropped).chain(sides).chain(fences).min()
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

/// What can't be told, and why: two lists that have to agree don't (the crate's documentation, "What
/// has to agree"). Nothing it may concern goes until someone has looked.
#[derive(Default)]
struct Held {
    /// Their objects, and those of whatever they were branched from.
    tenants: BTreeMap<String, Why>,
    logs: BTreeMap<String, Why>,
}

#[derive(Clone)]
struct Why {
    text: String,
    /// Nothing is wrong: a newer release wrote it, and one that knows it collects its garbage.
    newer: bool,
}

impl From<String> for Why {
    fn from(text: String) -> Why {
        Why { text, newer: false }
    }
}

impl From<anyhow::Error> for Why {
    fn from(e: anyhow::Error) -> Why {
        if is_newer(&e) { Why { text: for_the_log(&e), newer: true } } else { format!("it is unreadable: {}", for_the_log(&e)).into() }
    }
}

impl Held {
    fn tenant(&mut self, id: &str, why: impl Into<Why>) {
        Self::hold(&mut self.tenants, "tenant", id, why.into());
    }

    fn log(&mut self, log: &str, why: impl Into<Why>) {
        Self::hold(&mut self.logs, "log", log, why.into());
    }

    /// What is wrong counts more than what is only newer.
    fn hold(all: &mut BTreeMap<String, Why>, what: &str, of: &str, why: Why) {
        if all.get(of).is_some_and(|w| !w.newer || why.newer) {
            return;
        }
        match why.newer {
            true => tracing::info!(what, of, why = why.text, "garbage collection leaves something alone that a newer release wrote"),
            false => tracing::error!(what, of, why = why.text, "garbage collection leaves something alone until someone has looked"),
        }
        all.insert(of.into(), why);
    }

    /// What somebody has to look at, and what is only newer.
    fn say(&self) -> (Vec<String>, Vec<String>) {
        let say = |newer: bool| self.tenants.iter().chain(&self.logs).filter(|(_, w)| w.newer == newer).map(|(of, w)| format!("{of}: {}", w.text)).take(100).collect();
        (say(false), say(true))
    }
}

/// Who pays for what a tenant doesn't need itself.
enum Bill {
    Said(Kept),
    /// Nothing was ever branched from it.
    Nobody,
    /// It can't be told as long as something is held back.
    Unknown,
}

/// Manifests as they were when the pass first asked for them.
struct Manifests<'a> {
    objects: &'a Objects,
    read: HashMap<String, Option<(Manifest, ObjectVersion)>>,
    /// What a tenant and all that was branched from it need. None: it can't be told.
    needs: HashMap<String, Option<HashSet<String>>>,
    /// What the log's own objects that hold keys name.
    lists: HashMap<String, Vec<String>>,
    held: Held,
}

impl Manifests<'_> {
    async fn load(&mut self, ids: impl IntoIterator<Item = String>) -> Result<()> {
        let new: HashSet<String> = ids.into_iter().filter(|id| !self.read.contains_key(id) && !self.held.tenants.contains_key(id)).collect();
        let objects = self.objects;
        let read = futures::stream::iter(new).map(|id| async move { Ok::<_, Error>((objects.get_versioned(&manifest_key(&id)).await?, id)) });
        for (found, id) in read.buffer_unordered(AT_ONCE).try_collect::<Vec<_>>().await? {
            match found.map(|(raw, v)| (manifest::parse(&id, &raw), v)) {
                None => _ = self.read.insert(id, None),
                Some((Ok(m), v)) => _ = self.read.insert(id, Some((m, v))),
                Some((Err(e), _)) => self.held.tenant(&id, e.context("its manifest")),
            }
        }
        Ok(())
    }

    /// Not more of them in memory than belongs there.
    fn forget(&mut self) {
        if self.read.len() > 1000 {
            (self.read, self.needs, self.lists) = Default::default();
        }
    }

    fn get(&self, id: &str) -> Option<&(Manifest, ObjectVersion)> {
        self.read.get(id)?.as_ref()
    }

    /// What was branched from the tenant and is still there, if only for what was branched from that. The note of
    /// one that never came to be may have a manifest too, by [`crate::Log::delete`]: that names no parent, and
    /// nobody has to wait for it.
    async fn children(&mut self, id: &str) -> Result<Vec<String>> {
        let children: Vec<String> = self.objects.list(&child_key(id, "")).await?.iter().filter_map(|(k, _)| Some(parse_key(k)?.2.to_string())).collect();
        self.load(children.iter().cloned()).await?;
        Ok(children.into_iter().filter(|c| self.get(c).is_some_and(|(m, _)| m.parent.as_deref() == Some(id)) || self.held.tenants.contains_key(c)).collect())
    }

    /// Whoever a tenant shares objects with knows of it.
    async fn agree(&mut self, id: &str, m: &Manifest) -> Result<()> {
        let Some(parent) = &m.parent else { return Ok(()) };
        self.load([parent.clone()]).await?;
        let known = self.held.tenants.contains_key(parent) || self.get(parent).is_some_and(|(p, _)| p.branched);
        if !known || !self.objects.exists(&child_key(parent, id)).await? {
            self.held.tenant(id, format!("it was branched from {parent}, which doesn't know that"));
        }
        Ok(())
    }

    /// `id`'s keys, and those that the log's own objects among them name. False: one is gone. If the keys are
    /// `garbage` themselves that is no wonder: another owner of it let go of it earlier, and what it named was
    /// judged when it went.
    async fn follow(&mut self, id: &str, keys: Vec<String>, seen: &mut HashSet<String>, garbage: bool) -> Result<bool> {
        let objects = self.objects;
        let mut next: Vec<String> = keys.into_iter().filter(|k| seen.insert(k.clone())).collect();
        while !next.is_empty() {
            let (known, new): (Vec<String>, Vec<String>) = next.into_iter().filter(|k| manifest::lists(k)).partition(|k| self.lists.contains_key(k));
            let mut found: Vec<String> = known.iter().flat_map(|k| &self.lists[k]).cloned().collect();
            let read = futures::stream::iter(new).map(|k| async move { Ok::<_, Error>((objects.get(&k).await?, k)) });
            for (raw, k) in read.buffer_unordered(AT_ONCE).try_collect::<Vec<_>>().await? {
                match raw.map(|raw| keys_in(&k, &raw)) {
                    Some(Ok(keys)) => {
                        found.extend(keys.iter().cloned());
                        self.lists.insert(k, keys);
                    }
                    Some(Err(e)) => {
                        self.held.tenant(id, format!("it needs {k}, which is unreadable: {e}"));
                        return Ok(false);
                    }
                    None if garbage => {}
                    None => {
                        self.held.tenant(id, format!("it needs {k}, which is gone"));
                        return Ok(false);
                    }
                }
            }
            next = found.into_iter().filter(|k| seen.insert(k.clone())).collect();
        }
        Ok(true)
    }

    async fn needs(&mut self, id: &str) -> Result<Option<&HashSet<String>>> {
        if !self.needs.contains_key(id) {
            let (mut keys, mut next, mut all) = (HashSet::default(), vec![id.to_string()], true);
            while let Some(id) = next.pop() {
                self.load([id.clone()]).await?;
                all &= !self.held.tenants.contains_key(&id);
                let Some((m, _)) = self.get(&id) else { continue };
                let (branched, named) = (m.branched, m.keys());
                all &= self.follow(&id, named, &mut keys, false).await?;
                if branched {
                    next.extend(self.children(&id).await?);
                }
            }
            self.needs.insert(id.into(), all.then_some(keys));
        }
        Ok(self.needs[id].as_ref())
    }

    /// The keys that `id` itself needs. None: it can't be told.
    async fn own(&mut self, id: &str) -> Result<Option<HashSet<String>>> {
        self.load([id.to_string()]).await?;
        let named = self.get(id).map_or(Vec::new(), |(m, _)| m.keys());
        let mut keys = HashSet::default();
        let told = !self.held.tenants.contains_key(id) && self.follow(id, named, &mut keys, false).await?;
        Ok(told.then_some(keys))
    }

    /// Who pays for the objects of `id` that it doesn't need itself.
    async fn pay(&mut self, id: &str) -> Result<Bill> {
        self.load([id.to_string()]).await?;
        let mut kept = Kept { of: id.into(), by: Vec::new() };
        let Some((m, _)) = self.get(id) else { return Ok(if self.held.tenants.contains_key(id) { Bill::Unknown } else { Bill::Said(kept) }) };
        if m.deleted_ms.is_none() && !m.branched {
            return Ok(Bill::Nobody);
        }
        let Some(own) = self.own(id).await? else { return Ok(Bill::Unknown) };
        let (mut heirs, mut next) = (Vec::new(), vec![id.to_string()]);
        while let Some(of) = next.pop() {
            for child in self.children(&of).await? {
                let Some((m, _)) = self.get(&child) else { return Ok(Bill::Unknown) };
                if m.deleted_ms.is_none() {
                    heirs.push((m.created_ms, child.clone()));
                }
                if m.branched {
                    next.push(child);
                }
            }
        }
        if !heirs.is_empty() {
            let listed = self.objects.list(&format!("{TENANTS}{id}/")).await?;
            let mut left: Vec<(String, u64)> = listed.into_iter().filter(|(k, _)| parse_key(k).is_some_and(|k| k.1 == "o" || k.1 == "h") && !own.contains(k)).collect();
            heirs.sort();
            for (_, heir) in heirs {
                if left.is_empty() {
                    break;
                }
                let Some(needs) = self.own(&heir).await? else { return Ok(Bill::Unknown) };
                let (its, others): (Vec<_>, Vec<_>) = left.into_iter().partition(|(k, _)| needs.contains(k));
                left = others;
                if !its.is_empty() {
                    kept.by.push((heir, its.iter().map(|(_, bytes)| bytes).sum()));
                }
            }
        }
        Ok(Bill::Said(kept))
    }

    /// Whose objects may be needed by someone who can't tell, or isn't known to need them.
    async fn kept(&mut self) -> Result<HashSet<String>> {
        let (mut kept, mut next): (HashSet<String>, Vec<String>) = (HashSet::default(), self.held.tenants.keys().cloned().collect());
        while let Some(id) = next.pop() {
            if kept.insert(id.clone()) {
                self.load([id.clone()]).await?;
                next.extend(self.get(&id).and_then(|(m, _)| m.parent.clone()));
            }
        }
        Ok(kept)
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

struct Reader<'a> {
    objects: &'a Objects,
    /// None: it is gone, or unreadable (then it's held).
    named: HashMap<String, Option<Named>>,
    held: Held,
    /// The size of the book. Over [`crate::Tuning::book`] it takes no more notes, and the segments they
    /// are in stay until it does: the keys it has go after the quarantine.
    bytes: usize,
}

async fn index(objects: &Objects, log: &str, last: u64) -> anyhow::Result<Index> {
    let key = index_key(log, last);
    segment::unpack_index(&objects.get(&key).await?.with_context(|| format!("{key} is missing"))?).with_context(|| format!("{key} can't be read"))
}

impl Reader<'_> {
    /// What tenants need of the segments these entries and fences are of.
    async fn judge(&mut self, log: &str, entries: &[(u64, Entry)], fences: &[(u64, Fence)], needs: &mut Needs) -> Result<()> {
        let of = entries.iter().map(|e| &e.1.tenant).chain(fences.iter().map(|f| &f.1.tenant));
        let new: HashSet<String> = of.filter(|t| !self.named.contains_key(*t)).cloned().collect();
        let objects = self.objects;
        let read = futures::stream::iter(new).map(|id| async move { Ok::<_, Error>((objects.get(&manifest_key(&id)).await?, id)) });
        let mut read = read.buffer_unordered(AT_ONCE);
        while let Some(r) = read.next().await {
            let (raw, id) = r?;
            let named = match raw.map(|raw| manifest::parse(&id, &raw)) {
                Some(Ok(m)) => Some(Named {
                    segments: m.pieces.iter().filter_map(|p| if let Place::Segment { log, seq, .. } = &p.place { Some((log.clone(), *seq)) } else { None }).collect(),
                    run: m.run,
                }),
                Some(Err(e)) => {
                    self.held.tenant(&id, e.context("its manifest"));
                    None
                }
                None => None,
            };
            self.named.insert(id, named);
        }
        drop(read);
        if !self.held.tenants.is_empty() {
            let of = entries.iter().map(|e| &e.1.tenant).chain(fences.iter().map(|f| &f.1.tenant));
            if let Some((id, why)) = of.filter_map(|t| self.held.tenants.get_key_value(t)).min_by_key(|(_, why)| why.newer) {
                let why = Why { text: format!("{id} is in it, and can't say what it needs"), newer: why.newer };
                self.held.log(log, why);
            }
        }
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
        // Not for the fence's own object: this keeps its block's index read, which may be all that leads a pass to
        // the tenant while no segment says yet that its manifest names the log (tests/last.rs).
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
        // What no index describes: the end of the log, and what is there of blocks whose index went (a pass
        // died just then, or an upload that was given up arrived days late).
        let (mut bare, mut lost) = (open.after(indexed), None);
        mine.fences.retain(|s, _| *s > indexed && segments.contains(*s));
        for s in open.iter().take_while(|s| *s <= indexed).filter(|s| !indexes.contains((s - 1) / block + 1)) {
            if mine.gone.contains((s - 1) / block + 1) { bare.add(s, s) } else { lost = lost.or(Some(s)) }
        }
        if let Some(s) = lost {
            self.held.log(log, format!("the index of its segment {s} is gone, and that alone says who needs it"));
            book.logs.insert(log.into(), mine);
            return Ok(Default::default());
        }
        let mut needs = Needs::default();
        let touches = |r: &Ranges, b: u64| r.next(of_block(b).0).is_some_and(|s| s <= of_block(b).1);
        let read: Vec<u64> = indexes.iter().filter(|b| !mine.indexes.read.contains(*b) || touches(&open, *b)).collect();
        let mut read = futures::stream::iter(read).map(|b| async move { anyhow::Ok((b, index(objects, log, b * block).await)) }).buffered(4);
        while let Some(r) = read.next().await {
            let (b, index) = r?;
            let index = match index {
                Ok(index) => index,
                // What it says of this log can't be told here. The others' garbage goes all the same. (Its notes may say that a key was
                // let go of later than is known here. Whoever let go of it has a newer manifest too, and that keeps the key:
                // `manifest::KNOWS`.)
                Err(e) if is_newer(&e) => {
                    self.held.log(log, e);
                    book.logs.insert(log.into(), mine);
                    return Ok(Default::default());
                }
                Err(e) => return Err(e.into()),
            };
            self.judge(log, &index.entries, &index.fences, &mut needs).await?;
            if !mine.indexes.read.contains(b) && self.room() {
                self.bytes += book.take(index.notes, quarantine);
                mine.indexes.read.add(b, b);
            }
            // Its notes are the segments' too, also of one that was to go in a pass that died, or that wasn't
            // listed yet when the index was read.
            if mine.indexes.read.contains(b) {
                mine.segments.read.add(of_block(b).0, of_block(b).1);
            }
        }
        drop(read);
        let read: Vec<u64> = bare.iter().collect();
        let mut read = futures::stream::iter(read).map(|seq| async move { anyhow::Ok((seq, segment::read_header(objects, &segment_key(log, seq)).await)) }).buffer_unordered(AT_ONCE);
        while let Some(r) = read.next().await {
            let (seq, header) = r?;
            let header = match header {
                Ok(header) => header.0,
                Err(e) if is_newer(&e) => {
                    self.held.log(log, e);
                    book.logs.insert(log.into(), mine);
                    return Ok(Default::default());
                }
                Err(e) => return Err(e.into()),
            };
            let entries: Vec<_> = header.entries.into_iter().map(|e| (seq, e)).collect();
            let fences: Vec<_> = header.fences.into_iter().map(|f| (seq, f)).collect();
            self.judge(log, &entries, &fences, &mut needs).await?;
            if !fences.is_empty() && seq > indexed && *mine.fences.entry(seq).or_insert(now) > now - FENCES * quarantine {
                needs.segments.add(seq, seq);
            }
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
                self.held.log(log, format!("a tenant writes there from segment {after} on, and index {b} is gone"));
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
    async fn agree(&mut self, logs: &BTreeMap<String, (Ranges, Ranges)>, doomed: &Doomed) -> Result<()> {
        let block = tuning().block;
        for (id, named) in self.named.iter().filter_map(|(id, n)| Some((id, n.as_ref()?))) {
            let mut bad = None;
            if named.run.is_none() && !named.segments.is_empty() {
                bad = Some("it has frames in segments, but names no log".to_string());
            }
            for (log, seq) in &named.segments {
                if doomed.logs.get(log).is_some_and(|(s, i)| s.contains(*seq) || i.contains((seq - 1) / block + 1)) {
                    bad = Some(format!("it needs segment {seq} of {log}, which nothing else says"));
                }
                // One that isn't listed came later, if all is well.
                if logs.get(log).is_none_or(|l| !l.0.contains(*seq)) && !self.objects.exists(&segment_key(log, *seq)).await? {
                    bad = Some(format!("it needs segment {seq} of {log}, which is gone"));
                }
            }
            if let Some(why) = bad {
                self.held.tenant(id, why);
                for log in named.segments.iter().map(|s| &s.0).chain(named.run.iter().map(|r| &r.log)) {
                    self.held.log(log, format!("{id} needs some of it, and there is something wrong with that"));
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
        Some((raw, v)) => match manifest::known::<Book>(|| "the book of garbage collection".into(), &segment::unpack(&raw, MAX_BOOK)?) {
            Ok(book) => (book, Some(v)),
            // It says what may go and since when. Without it nothing goes, until a node that knows it has the turn.
            Err(e) if is_newer(&e) => {
                tracing::info!(why = format!("{e:#}"), "no garbage is collected here");
                return Ok(Collected { newer: vec![format!("{e:#}")], next_ms: Some(now), blind: true, ..Default::default() });
            }
            Err(e) => return Err(e.context("the book of garbage collection").into()),
        },
        None => Default::default(),
    };
    let mut book = before.clone();
    let mut doomed = Doomed::default();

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
    let mut reader = Reader { objects, named: HashMap::default(), held: Held::default(), bytes: book.bytes() };
    for (log, (segments, indexes)) in &logs {
        let go = reader.log(log, segments, indexes, &mut book, now, quarantine).await?;
        if !go.0.is_empty() || !go.1.is_empty() {
            doomed.logs.insert(log.clone(), go);
        }
    }
    reader.agree(&logs, &doomed).await?;
    let held = reader.held;
    doomed.logs.retain(|log, _| !held.logs.contains_key(log));
    for (log, (_, indexes)) in &doomed.logs {
        book.logs.entry(log.clone()).or_default().gone.extend(indexes);
    }

    // Keys whose time is over, by whose they are: only it and its branches can need them.
    let mut manifests = Manifests { objects, read: HashMap::default(), needs: HashMap::default(), lists: HashMap::default(), held };
    // Whose objects this pass judges.
    let mut judged: BTreeSet<String> = BTreeSet::new();
    // Those of the last pass once more: it may not have got to them.
    let repeated = std::mem::take(&mut book.doomed);
    let mut due: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for k in &repeated {
        if let Some((id, ..)) = parse_key(k) {
            due.entry(id.into()).or_default().push(k.clone());
        }
    }
    book.dropped.retain(|id, keys| {
        let over: Vec<String> = keys.iter().filter(|(_, at)| **at <= old).map(|(k, _)| k.clone()).collect();
        for k in &over {
            keys.remove(k);
        }
        if !over.is_empty() {
            due.entry(id.clone()).or_default().extend(over.into_iter().map(|k| format!("{TENANTS}{id}/{k}")));
        }
        !keys.is_empty()
    });
    for (owner, keys) in due {
        manifests.forget();
        judged.insert(owner.clone());
        for key in keys {
            let Some(needs) = manifests.needs(&owner).await? else {
                book.drop(key, now);
                continue;
            };
            if needs.contains(&key) {
                continue;
            }
            let mut all = HashSet::from_iter([key.clone()]);
            // It may name others, which were needed only for it. It's gone if an earlier pass got so far.
            if manifest::lists(&key)
                && let Some(raw) = objects.get(&key).await?
            {
                // (What it names may be another's, whom nothing else leads there any more.)
                let named = match keys_in(&key, &raw) {
                    Ok(named) => named,
                    Err(e) => {
                        manifests.held.tenant(&owner, format!("its garbage {key} is unreadable: {e}"));
                        // Due in every pass until somebody has looked: each says so.
                        book.drop(key, old);
                        continue;
                    }
                };
                if !manifests.follow(&owner, named, &mut all, true).await? {
                    book.drop(key, now);
                    continue;
                }
            }
            for k in all {
                let Some((owner, ..)) = parse_key(&k) else { continue };
                judged.insert(owner.into());
                match manifests.needs(owner).await? {
                    Some(needs) if needs.contains(&k) => {}
                    Some(_) => _ = doomed.keys.insert(k),
                    None => book.drop(k, now),
                }
            }
        }
    }

    // Tenants that changed, or whose history ends.
    let due: Vec<(String, bool)> = book.look.iter().filter(|(_, (at, _))| *at <= now).map(|(id, (_, list))| (id.clone(), *list)).collect();
    // `again`: what is to be looked at in the next pass, a tenant that goes now in case this one dies
    // before, and what it was branched from, which may be waiting for just that.
    let (mut shorter, mut removed, mut again) = (Vec::new(), Vec::new(), Vec::new());
    let mut stores: Vec<(String, u64)> = Vec::new();
    for (n, (id, list)) in due.iter().cloned().enumerate() {
        if n % AT_ONCE == 0 {
            manifests.forget();
            manifests.load(due[n..].iter().take(AT_ONCE).map(|d| d.0.clone())).await?;
        }
        book.look.remove(&id);
        let was_shorter = book.shorter.remove(&id);
        let Some((m, version)) = manifests.get(&id) else { continue };
        let (mut m, version) = (m.clone(), version.clone());
        if let Some(at) = m.deleted_ms {
            if at > old {
                book.look(&id, at + quarantine, false);
                continue;
            }
            judged.insert(id.clone());
            let children = if m.branched { manifests.children(&id).await? } else { Vec::new() };
            let Some(needs) = manifests.needs(&id).await?.cloned() else {
                book.look(&id, now, false);
                continue;
            };
            let listed = objects.list(&format!("{TENANTS}{id}/")).await?;
            let own = listed.iter().map(|(k, _)| k).filter(|k| parse_key(k).is_some_and(|k| k.1 == "o" || k.1 == "h"));
            let (stay, go): (Vec<&String>, Vec<&String>) = own.partition(|k| needs.contains(*k));
            if !go.is_empty() {
                // Each has its own turn, as above: a branch may have let go of it a moment ago, and it may name others. What nobody
                // noted gets one now.
                let (since, mut last) = (found(now, quarantine), now);
                for k in go.into_iter().filter(|k| !doomed.keys.contains(*k)) {
                    if book.dropped_at(k).is_none() {
                        book.drop(k.clone(), since);
                    }
                    last = last.max(book.dropped_at(k).unwrap_or(since) + quarantine);
                }
                book.look(&id, last, false);
            } else if stay.is_empty() && children.is_empty() {
                // Notes of branches that are gone as well.
                let mut rest: Vec<String> = listed.into_iter().map(|(k, _)| k).filter(|k| *k != manifest_key(&id)).collect();
                rest.extend(m.parent.as_ref().map(|p| child_key(p, &id)));
                again.push(id.clone());
                again.extend(m.parent);
                removed.push((id.clone(), rest, manifest_key(&id)));
            }
            continue;
        }
        manifests.agree(&id, &m).await?;
        // For all of this tenant, and it's looked at again a quarantine after it: what it let go of is due by then, or it would be found
        // once more and wait anew.
        let since = found(now, quarantine);
        if list {
            // What was under way when its owner died is named by now, or never will be.
            let listed = objects.list(&format!("{TENANTS}{id}/")).await?;
            let Some(needs) = manifests.needs(&id).await?.cloned() else {
                book.shorter.extend(was_shorter.then_some(id));
                continue;
            };
            let there: HashSet<&String> = listed.iter().map(|(k, _)| k).collect();
            if let Some(k) = m.keys().iter().find(|k| parse_key(k).is_some_and(|k| k.0 == id) && !there.contains(k)) {
                manifests.held.tenant(&id, format!("it needs {k}, which is gone"));
                book.shorter.extend(was_shorter.then_some(id));
                continue;
            }
            let young = listed.iter().any(|(k, _)| made_ms(k).is_some_and(|at| at > old) && !needs.contains(k));
            for (k, _) in listed.into_iter().filter(|(k, _)| made_ms(k).is_some_and(|at| at <= old) && !needs.contains(k)) {
                book.drop(k, since);
            }
            if young {
                book.look(&id, since + quarantine.max(1), true);
            }
        }
        // An owner that writes to a log sees to its history itself when it next stores a state.
        if m.run.is_none() && m.expires_ms().is_some_and(|at| at <= now) && m.trim(now) {
            for k in std::mem::take(&mut m.dropped) {
                book.drop(k, since);
            }
            m.made = (tuning().random)();
            shorter.push((id.clone(), m.clone(), version));
            // It may not come to that, or nobody hear of it: see again.
            book.look(&id, since + quarantine.max(1), false);
            book.shorter.insert(id.clone());
        } else if was_shorter && m.run.is_none() {
            stores.push((id.clone(), m.weight(&id)?.0));
        }
        if let Some(at) = m.expires_ms() {
            book.look(&id, if m.run.is_some() { at.max(since + quarantine) } else { at }.max(now + 1), false);
        }
    }

    for id in again {
        book.look(&id, now, false);
    }


    let read = manifests.read.iter().filter_map(|(id, m)| Some((id, m.as_ref()?.0.keys())));
    let wrong: Vec<(String, String)> = read.flat_map(|(id, keys)| keys.into_iter().filter(|k| doomed.keys.contains(k)).map(|k| (id.clone(), k))).collect();
    for (id, k) in wrong {
        // The object stays only if its owner's do.
        if let Some((owner, ..)) = parse_key(&k).filter(|k| k.0 != id) {
            manifests.held.tenant(owner, format!("{id} needs {k}, which this doesn't know"));
        }
        manifests.held.tenant(&id, format!("it needs {k}, which its owner doesn't know"));
    }
    // After that: this may forget manifests.
    let mut paid = Vec::new();
    for id in std::mem::take(&mut book.told).union(&judged) {
        manifests.forget();
        match manifests.pay(id).await? {
            Bill::Said(kept) => paid.push(kept),
            Bill::Nobody => {}
            Bill::Unknown => _ = book.told.insert(id.clone()),
        }
    }
    book.told.extend(judged);
    // Whoever can't be told about is looked at in every pass, and nothing that it may need goes.
    let kept = manifests.kept().await?;
    let of = |key: &str| parse_key(key).is_some_and(|k| kept.contains(k.0));
    let (stay, go): (BTreeSet<String>, BTreeSet<String>) = std::mem::take(&mut doomed.keys).into_iter().partition(|k| of(k));
    doomed.keys = go;
    for k in stay {
        book.drop(k, now);
    }
    let (unsure, paid): (Vec<Kept>, Vec<Kept>) = paid.into_iter().partition(|k| kept.contains(&k.of));
    book.told.extend(unsure.into_iter().map(|k| k.of));
    removed.retain(|(_, _, manifest)| !of(manifest));
    shorter.retain(|(id, ..)| !kept.contains(id));
    for id in manifests.held.tenants.keys() {
        book.look(id, now, true);
    }
    let held = manifests.held;
    let (held, newer) = held.say();

    // What the last pass didn't get to goes before there is a book that doesn't name it any more: a list may be gone that led there. What
    // storage doesn't let go this book names again, and nobody else waits for that.
    let (again, new): (BTreeSet<String>, BTreeSet<String>) = doomed.keys.into_iter().partition(|k| repeated.contains(k));
    doomed.keys = new;
    let refused = delete_each(objects, again).await;
    // First what is known, then what follows from it.
    book.doomed = doomed.keys.union(&refused).cloned().collect();
    let gone = doomed.keys.len() as u64 + doomed.logs.values().map(|(s, i)| s.len() + i.len()).sum::<u64>() + removed.len() as u64;
    let next_ms = book.next(now, quarantine);
    if book != before && objects.put_if(BOOK, segment::pack_json(&book)?, version.as_ref()).await?.is_none() {
        return Err(Error::Storage(anyhow::anyhow!("garbage is being collected elsewhere")));
    }
    for (id, m, version) in shorter {
        let own = m.weight(&id)?.0;
        match objects.put_if(&manifest_key(&id), m.json()?, Some(&version)).await {
            Ok(Some(_)) => stores.push((id, own)),
            // Whoever opens the tenant just now goes first; its history ends another time.
            Ok(None) => {}
            Err(e) => tracing::warn!(tenant = id, error = %e, "dropping history past its retention failed"),
        }
    }
    doomed.delete(objects).await?;
    for (id, rest, manifest) in removed {
        // Another pass may have been faster, and the name be in use again.
        let still = objects.get(&manifest).await?.is_some_and(|raw| manifest::parse(&id, &raw).is_ok_and(|m| m.deleted_ms.is_some()));
        if !still {
            continue;
        }
        objects.delete_all(rest.into_iter()).await?;
        objects.delete(&manifest).await?;
    }
    Ok(Collected { gone, next_ms, held, newer, blind: false, kept: paid, shorter: stores })
}

/// So many that storage refuses, and it isn't about them: it lets nothing go.
const REFUSED: usize = 40;

/// Delete `keys`, all but those that storage refuses: which are still there, or may be.
async fn delete_each(objects: &Objects, mut keys: BTreeSet<String>) -> BTreeSet<String> {
    let Err(e) = objects.delete_all(keys.clone().into_iter()).await else { return BTreeSet::new() };
    tracing::warn!(error = format!("{e:#}"), "garbage of the last collection couldn't be deleted together: each by itself");
    let mut refused = 0;
    let mut each = futures::stream::iter(keys.clone()).map(|k| async move { (objects.delete(&k).await, k) }).buffer_unordered(AT_ONCE);
    while let Some((done, key)) = each.next().await {
        match done {
            Ok(()) => _ = keys.remove(&key),
            Err(e) if refused < REFUSED => {
                refused += 1;
                tracing::warn!(key, error = format!("{e:#}"), "garbage that storage doesn't let go; trying again in the next collection");
            }
            Err(_) => break,
        }
    }
    keys
}

impl Doomed {
    async fn delete(self, objects: &Objects) -> anyhow::Result<()> {
        let block = tuning().block;
        let logs = self.logs.into_iter().flat_map(move |(log, (segments, blocks))| {
            let of = log.clone();
            segments.into_numbers().map(move |s| segment_key(&log, s)).chain(blocks.into_numbers().map(move |b| index_key(&of, b * block)))
        });
        objects.delete_all(self.keys.into_iter().chain(logs)).await
    }
}
