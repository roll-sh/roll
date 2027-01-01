//! Reading a directory back, and taking it over.

use crate::gc::made;
use crate::image::{Image, Op, Src};
use crate::record::{self, FORMAT, Header, Record};
use crate::{Done, Live, LiveFile, Log, Options, PARALLEL, Remote, insist, inode, log_key, now_ms};
use anyhow::{Context, bail, ensure};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use pg_storage::Objects;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

/// Records fetched at a time, at first and at most, and the bytes of them to stay under.
const AT_FIRST: u64 = 16;
const RECORDS: u64 = 64;
const AT_ONCE: u64 = 32 << 20;
/// A checkpoint made later than this after a moment is taken not to count by then: the record that
/// makes it count is written soon after it, by the same server. (A clock put back further between
/// the two makes its name lie: the record itself says so, where it is met. After such a jump the same
/// moment comes twice, and a read gives one of the two.)
const CLOCK: i64 = 600_000;
/// Numbers claimed at a time.
const CLAIMS: usize = 16;
/// The most numbers one try claims from an owner that goes on writing.
const WIDEST: u64 = 1024;
/// Tries at that before giving up.
const CONTENDED: usize = 20;

/// A directory as the log has it.
pub struct Loaded {
    pub image: Image,
    /// The number the next record gets.
    pub next: u64,
    /// The checkpoint it started from (0: none).
    pub checkpoint: u64,
    /// The bytes the image names in the checkpoint (`None`) and the records.
    bodies: HashMap<Option<u64>, Arc<Vec<u8>>>,
    dirty: bool,
    bytes: u64,
    pub(crate) claims: Vec<(u64, i64)>,
}

/// Why a directory can't be given as of a moment, and a moment before it that it may be as of.
#[derive(Debug)]
struct Refused {
    why: anyhow::Error,
    sure: Option<i64>,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.why)
    }
}

impl std::error::Error for Refused {}

/// The numbers of the objects under `<prefix>/<dir>/`, with the rest of their names.
pub(crate) async fn numbered(objects: &Objects, prefix: &str, dir: &str) -> anyhow::Result<Vec<(u64, String)>> {
    numbers(objects.list(&format!("{prefix}/{dir}")).await?)
}

/// The numbers of the log's records after record `n`.
async fn log_after(objects: &Objects, prefix: &str, n: u64) -> anyhow::Result<Vec<u64>> {
    let after = objects.list_after(&format!("{prefix}/log"), &log_key(prefix, n)).await?;
    Ok(numbers(after)?.into_iter().map(|(n, _)| n).collect())
}

/// The numbers of the log's records up to record `n`.
pub(crate) async fn log_upto(objects: &Objects, prefix: &str, n: u64) -> anyhow::Result<Vec<u64>> {
    let upto = objects.list_upto(&format!("{prefix}/log"), &log_key(prefix, n)).await?;
    Ok(numbers(upto)?.into_iter().map(|(n, _)| n).collect())
}

fn numbers(keys: Vec<(String, u64)>) -> anyhow::Result<Vec<(u64, String)>> {
    let mut out = Vec::new();
    for (key, _) in keys {
        let name = key.rsplit('/').next().unwrap_or_default();
        let n = name.get(..16).and_then(|n| u64::from_str_radix(n, 16).ok()).with_context(|| format!("what is {key}?"))?;
        out.push((n, key));
    }
    out.sort();
    Ok(out)
}

pub(crate) async fn fetch(objects: &Objects, key: &str) -> anyhow::Result<Record> {
    find(objects, key).await?.with_context(|| format!("{key} is gone"))
}

async fn find(objects: &Objects, key: &str) -> anyhow::Result<Option<Record>> {
    let Some(data) = objects.get(key).await? else { return Ok(None) };
    tokio::task::spawn_blocking(move || record::decode(&data)).await?.with_context(|| format!("reading {key}")).map(Some)
}

/// A log read forward, several records at a time and each of them once, from wherever a
/// checkpoint is.
pub(crate) struct Ahead<'a> {
    objects: &'a Objects,
    prefix: &'a str,
    /// (Or why one couldn't be read: of no matter unless it is come to.)
    have: BTreeMap<u64, anyhow::Result<Record>>,
    /// How many were read, and their bytes.
    read: (u64, u64),
}

impl<'a> Ahead<'a> {
    pub(crate) fn new(objects: &'a Objects, prefix: &'a str) -> Self {
        Ahead { objects, prefix, have: BTreeMap::new(), read: (0, 0) }
    }

    async fn fetch(&mut self, which: Vec<u64>) {
        let (objects, prefix) = (self.objects, self.prefix);
        let mut found = std::pin::pin!(
            futures::stream::iter(which).map(|n| async move { (n, find(objects, &log_key(prefix, n)).await.transpose()) }).buffer_unordered(RECORDS as usize)
        );
        while let Some((n, r)) = found.next().await {
            if let Some(r) = r {
                self.read = (self.read.0 + 1, self.read.1 + r.as_ref().map_or(0, |r| r.body.len() as u64));
                self.have.insert(n, r);
            }
        }
    }

    /// Record `n`, if it is at hand.
    fn look(&mut self, n: u64) -> anyhow::Result<Option<&Record>> {
        if self.have.get(&n).is_some_and(|r| r.is_err()) {
            return self.have.remove(&n).transpose().map(|_| None);
        }
        Ok(self.have.get(&n).and_then(|r| r.as_ref().ok()))
    }

    /// Record `n`, those after it up to `last` read along with it. `None`: it isn't there.
    pub(crate) async fn at(&mut self, n: u64, last: u64) -> anyhow::Result<Option<&Record>> {
        if !self.have.contains_key(&n) {
            // As many as were as big as those so far.
            let many = if self.read.0 < AT_FIRST { AT_FIRST } else { (AT_ONCE / (self.read.1 / self.read.0).max(1)).clamp(1, RECORDS) };
            let end = last.min(n + many - 1);
            self.fetch((n..=end).filter(|n| !self.have.contains_key(n)).collect()).await;
        }
        self.look(n)
    }

    /// Record `n` wasn't there. That ends the log when only claims follow it: a server that was cut
    /// off while it took the directory over ([`Loaded::claim`]) left them. Changes only ever follow
    /// a whole log. False: it is there by now. (`may`: nothing says that older records were there.)
    async fn ends(&mut self, n: u64, last: u64, may: bool) -> anyhow::Result<bool> {
        let mut after = log_after(self.objects, self.prefix, n - 1).await?;
        after.retain(|n| *n <= last);
        if after.is_empty() {
            return Ok(true);
        }
        // (One record at a time is written, so with a later one there this one is, if it ever was.)
        self.fetch(vec![n]).await;
        if self.look(n)?.is_some() {
            return Ok(false);
        }
        self.fetch(after.iter().filter(|n| !self.have.contains_key(n)).copied().collect()).await;
        let mut claims = true;
        for n in after {
            claims &= self.look(n)?.is_none_or(|r| r.header.claim && r.header.ops.is_empty());
        }
        ensure!(claims && may, "{}: record {n} of the log is missing", self.prefix);
        Ok(true)
    }

    /// Refuse a log whose start was cleared ([`crate::gc`]), up to checkpoint `oldest`: of that only
    /// claims are left, and they look like those of a directory nobody wrote to yet.
    async fn whole(&mut self, oldest: u64) -> anyhow::Result<()> {
        let there = log_upto(self.objects, self.prefix, oldest).await?;
        let n = (1..).zip(&there).find(|(n, there)| n != *there).map_or(there.len() as u64 + 1, |(n, _)| n);
        if n > oldest {
            return Ok(());
        }
        self.fetch(vec![n]).await;
        // (None after it either: the log's end.)
        let gap = !self.have.contains_key(&n) && (there.last() > Some(&n) || !log_after(self.objects, self.prefix, n).await?.is_empty());
        ensure!(!gap, "{}: record {n} of the log is missing", self.prefix);
        Ok(())
    }
}

impl Loaded {
    fn apply(&mut self, seq: u64, r: Record) {
        self.bytes += r.body.len() as u64;
        self.dirty |= !r.header.ops.is_empty();
        for op in &r.header.ops {
            self.image.apply(op, Some(seq));
        }
        if r.header.claim {
            self.claims.push((seq, r.header.at));
        }
        self.bodies.insert(Some(seq), Arc::new(r.body));
        self.next = seq + 1;
    }

    /// The directory under `prefix`, as of `until` (unix ms) or now. One that can't be given is
    /// refused with the last moment before it that can.
    pub async fn read(objects: &Objects, prefix: &str, until: Option<i64>) -> anyhow::Result<Loaded> {
        let e = match Loaded::given(objects, prefix, until).await {
            Ok(l) => return Ok(l),
            Err(e) => e,
        };
        // (Read before it is named: clocks that were put back may have put another record in between.)
        match e.downcast_ref::<Refused>().and_then(|r| r.sure) {
            Some(at) if Loaded::given(objects, prefix, Some(at)).await.is_ok() => {
                let when = humantime::format_rfc3339_millis(std::time::UNIX_EPOCH + Duration::from_millis(at.max(0) as u64));
                bail!("{e}. The last moment that is sure to be right is {when} ({at}): restore to it or to an earlier one")
            }
            _ => Err(e),
        }
    }

    /// What [`Loaded::read`] gives.
    async fn given(objects: &Objects, prefix: &str, until: Option<i64>) -> anyhow::Result<Loaded> {
        let mut log = Ahead::new(objects, prefix);
        let mut checkpoints = numbered(objects, prefix, "ckpt").await?;
        // Up to the last record listed. For a moment well past, whatever is written from now on is
        // too late, so the log needn't be listed: a day of it is a page of names for every
        // thousand records, one after another.
        let mut last = u64::MAX;
        if until.is_none_or(|u| u > now_ms() - CLOCK) {
            let newest = checkpoints.last().map_or(0, |(n, _)| *n);
            last = log_after(objects, prefix, newest).await?.last().copied().unwrap_or(newest);
            // (Again: a checkpoint that one of those records makes count is in this list.)
            checkpoints = numbered(objects, prefix, "ckpt").await?;
        }
        let oldest = checkpoints.first().map(|(n, _)| *n);
        let mut all: BTreeMap<u64, String> = checkpoints.iter().cloned().collect();
        if let Some(until) = until {
            // Those made later are passed over by their names. Around the moment itself a clock
            // put back could have made one count: not when the record after it is too late.
            checkpoints.retain(|(_, k)| made(k).is_none_or(|at| at <= until.saturating_add(CLOCK)));
            let near: Vec<u64> = checkpoints.iter().filter(|(_, k)| made(k).is_none_or(|at| at > until)).map(|(n, _)| *n).collect();
            let late: BTreeSet<u64> = futures::stream::iter(near)
                .map(|n| async move { find(objects, &log_key(prefix, n + 1)).await.is_ok_and(|r| r.is_some_and(|r| r.header.at > until)).then_some(n) })
                .buffer_unordered(AT_FIRST as usize)
                .filter_map(futures::future::ready)
                .collect()
                .await;
            checkpoints.retain(|(n, _)| !late.contains(n));
        }
        // From the newest checkpoint that counts; else from the log's start.
        let mut starts: Vec<u64> = [0].into_iter().chain(checkpoints.iter().map(|(n, _)| *n)).collect();
        'start: while let Some(base) = starts.pop() {
            let key = all.get(&base).cloned();
            let (mut end, mut counts, mut claims) = (base + 1, key.is_none(), true);
            // Who wrote the record before, and when; a newer checkpoint that is gone, and whose it was.
            let (mut before, mut gone) = ((String::new(), 0), None::<(u64, String)>);
            // A moment the log up to here can be read as of: one that a record here is too late for.
            let mut sure = None::<i64>;
            while end <= last {
                let Some(r) = log.at(end, last).await? else {
                    match log.ends(end, last, key.is_some() || oldest.is_none()).await {
                        Ok(true) => break,
                        Ok(false) => continue,
                        Err(why) => return Err(Refused { why, sure }.into()),
                    }
                };
                let h = &r.header;
                if until.is_some_and(|u| h.at > u) {
                    break;
                }
                // A newer checkpoint counts by then, whatever its name or the listing said: what
                // comes after it may rest on bytes, or on a moment gone back to, that only it has.
                let newer = h.checkpoint.filter(|c| *c > base);
                if let Some(c) = newer {
                    if !all.contains_key(&c) {
                        all.extend(numbered(objects, prefix, "ckpt").await?);
                    }
                    if all.contains_key(&c) {
                        starts.push(c);
                        continue 'start;
                    }
                }
                // One that was cleared, and the records since an older one weren't: they say all
                // that its owner had synced, so they do for as long as nobody else went on from it.
                // ([`crate::rewind`] makes one as an owner of its own.)
                let of_owner = h.owner == before.0;
                if let Some(c) = newer
                    && (gone.is_none() || !of_owner)
                {
                    gone = Some((c, if of_owner { h.owner.clone() } else { String::new() }));
                }
                if let Some((c, owner)) = &gone
                    && h.owner != *owner
                    && (owner.is_empty() || !h.ops.is_empty())
                {
                    if !counts {
                        break;
                    }
                    let why = anyhow::anyhow!(
                        "{prefix}: checkpoint {c} is gone, and a server went on from it after record {}: what is left may or may not give this moment as it was",
                        end - 1
                    );
                    return Err(Refused { why, sure: Some(before.1.min(h.at - 1)) }.into());
                }
                if counts && end > base + 1 {
                    sure = Some(before.1.min(h.at - 1));
                }
                counts |= key.is_some() && h.checkpoint == Some(base);
                claims &= h.claim;
                if !of_owner {
                    before.0.clone_from(&h.owner);
                }
                before.1 = h.at;
                end += 1;
            }
            if !counts {
                continue;
            }
            if let (None, Some(oldest), true) = (&key, oldest, claims) {
                log.whole(oldest).await?;
            }
            let mut l = Loaded { image: Image::default(), next: base + 1, checkpoint: base, bodies: HashMap::new(), dirty: false, bytes: 0, claims: Vec::new() };
            if let Some(key) = &key {
                let r = fetch(objects, key).await?;
                for op in &r.header.ops {
                    l.image.apply(op, None);
                }
                l.claims = r.header.claims;
                l.bodies.insert(None, Arc::new(r.body));
            }
            for n in base + 1..end {
                let r = log.have.remove(&n).with_context(|| format!("{prefix}: record {n} isn't at hand"))??;
                l.apply(n, r);
            }
            return Ok(l);
        }
        bail!("{prefix}: no start")
    }

    /// Take the directory under `prefix` over as `owner`: whoever had it before is refused from
    /// here on.
    pub(crate) async fn claim(objects: &Objects, prefix: &str, owner: &str, give_up: Duration) -> anyhow::Result<Loaded> {
        let mut l = Loaded::read(objects, prefix, None).await?;
        let mut width = 1;
        for _ in 0..CONTENDED {
            // An owner that never pauses is always one record ahead of a claim of the next number
            // alone. It writes one at a time, so of several numbers claimed at once it can't get
            // past the first that isn't its own. A try that finds them all written by then (a
            // fast owner, a slow reader) is followed by one twice as wide.
            let (at, end) = (now_ms(), l.next + width);
            let header = Header { format: FORMAT, owner: owner.to_string(), at, claim: true, ..Default::default() };
            let data = Bytes::from(record::encode(&header, &[])?);
            let mine: Vec<bool> = futures::stream::iter(l.next..end)
                .map(|n| {
                    let (key, data) = (log_key(prefix, n), data.clone());
                    async move { anyhow::Ok(insist("claiming the log", give_up, || objects.put_new(&key, data.clone())).await?.is_some()) }
                })
                .buffered(CLAIMS)
                .try_collect()
                .await?;
            while l.next < end {
                let from = l.next;
                let mut there = std::pin::pin!(futures::stream::iter(from..end).map(|n| async move { anyhow::Ok((n, fetch(objects, &log_key(prefix, n)).await?)) }).buffered(AT_FIRST as usize));
                while let Some((n, r)) = there.try_next().await? {
                    if r.header.checkpoint.is_some() {
                        // Every later restore starts from that checkpoint, so this one must: it may
                        // hold bytes the log alone doesn't have.
                        l = Loaded::read(objects, prefix, None).await?;
                        break;
                    }
                    l.apply(n, r);
                }
            }
            if mine.last() == Some(&true) {
                return Ok(l);
            }
            width = (width * 2).clamp(CLAIMS as u64, WIDEST);
        }
        bail!("{prefix}: others keep writing its log")
    }

    /// The `len` bytes at `src`, a place in a record.
    pub(crate) fn body(&self, src: &Src, len: u64) -> Option<&[u8]> {
        let Src::Record { seq, pos } = src else { return None };
        self.bodies.get(seq)?.get(*pos as usize..(pos + len) as usize)
    }

    /// Write the directory's files into `root`, an empty directory.
    pub async fn write_to(&self, objects: &Objects, root: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(root)?;
        ensure!(std::fs::read_dir(root)?.next().is_none(), "{} isn't empty", root.display());
        for d in &self.image.names.dirs {
            std::fs::create_dir_all(root.join(d))?;
        }
        let files: Vec<(String, u64)> = self.image.names.paths.iter().map(|(p, id)| (p.clone(), *id)).collect();
        futures::stream::iter(files.into_iter().map(anyhow::Ok))
            .try_for_each_concurrent(PARALLEL, |(path, id)| async move {
                let to = root.join(&path);
                if let Some(dir) = to.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let file = Arc::new(std::fs::File::create_new(&to).with_context(|| format!("making {path}"))?);
                let Some(f) = self.image.files.get(&id) else { return Ok(()) };
                file.set_len(f.len)?;
                for (off, (len, src)) in &f.pieces {
                    let data = match src {
                        Src::Zero => continue,
                        Src::Record { .. } => Bytes::copy_from_slice(self.body(src, *len).with_context(|| format!("{path}: a record isn't at hand"))?),
                        Src::Object { key, pos } => {
                            let data = objects.get_range(key, *pos..pos + len).await?.with_context(|| format!("{path}: {key} is gone"))?;
                            ensure!(data.len() as u64 == *len, "{path}: {key} is too short");
                            data
                        }
                    };
                    let (file, off) = (file.clone(), *off);
                    tokio::task::spawn_blocking(move || file.write_all_at(&data, off)).await??;
                }
                anyhow::Ok(())
            })
            .await
    }
}

impl Remote {
    /// Take the directory under `prefix` over and write it into `root`, an empty or missing
    /// directory. Whoever had it before is refused from here on. A prefix with nothing in it is a
    /// new, empty directory.
    pub async fn open(objects: Objects, prefix: &str, root: &Path, opts: Options) -> anyhow::Result<Arc<Remote>> {
        std::fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        let owner = uuid::Uuid::new_v4().simple().to_string();
        let l = Loaded::claim(&objects, prefix, &owner, opts.give_up).await?;
        l.write_to(&objects, &root).await?;

        let mut files = HashMap::new();
        for (path, id) in &l.image.names.paths {
            files.insert(*id, LiveFile { inode: inode(&std::fs::metadata(root.join(path))?), syncing: Arc::default() });
        }
        let next_id = l.image.names.ids.keys().max().map_or(1, |n| n + 1);
        Ok(Arc::new(Remote {
            objects,
            prefix: prefix.to_string(),
            root,
            owner,
            opts,
            live: Mutex::new(Live { names: l.image.names.clone(), files, next_id, ops: Vec::<Op>::new(), body: Vec::new(), told: 0 }),
            log: tokio::sync::Mutex::new(Log {
                image: l.image,
                next: l.next,
                checkpoint: l.checkpoint,
                dirty: l.dirty,
                bytes: l.bytes,
                claims: l.claims,
                collected: None,
            }),
            done: watch::Sender::new(Done::default()),
            checkpointing: tokio::sync::Mutex::default(),
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::image::At;
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    /// How a directory was read before: for each checkpoint from the newest on, the whole log
    /// after it. Slow, and what [`Loaded::read`] must give. (`upto`: as if the log ended there.)
    async fn plainly(objects: &Objects, prefix: &str, until: Option<i64>, upto: u64) -> anyhow::Result<Loaded> {
        let mut log = numbered(objects, prefix, "log").await?;
        log.retain(|(n, _)| *n < upto);
        let checkpoints = numbered(objects, prefix, "ckpt").await?;
        for (base, key) in checkpoints.iter().rev().map(|(n, k)| (*n, Some(k))).chain([(0, None)]) {
            let last = log.last().map_or(base, |(n, _)| *n);
            let mut found = Vec::new();
            for n in base + 1..=last {
                found.push((n, find(objects, &log_key(prefix, n)).await?));
            }
            if let Some(hole) = found.iter().position(|(_, r)| r.is_none()) {
                let claims = found[hole..].iter().filter_map(|(_, r)| r.as_ref()).all(|r| r.header.claim && r.header.ops.is_empty());
                ensure!(claims && (key.is_some() || checkpoints.is_empty()), "{prefix}: record {} of the log is missing", found[hole].0);
                found.truncate(hole);
            }
            let mut records: Vec<(u64, Record)> = found.into_iter().filter_map(|(n, r)| Some((n, r?))).collect();
            if let Some(until) = until {
                let n = records.iter().position(|(_, r)| r.header.at > until).unwrap_or(records.len());
                records.truncate(n);
            }
            if key.is_some() && !records.iter().any(|(_, r)| r.header.checkpoint == Some(base)) {
                continue;
            }
            let mut l = Loaded { image: Image::default(), next: base + 1, checkpoint: base, bodies: HashMap::new(), dirty: false, bytes: 0, claims: Vec::new() };
            if let Some(key) = key {
                let r = fetch(objects, key).await?;
                r.header.ops.iter().for_each(|op| l.image.apply(op, None));
                l.claims = r.header.claims;
                l.bodies.insert(None, Arc::new(r.body));
            }
            records.into_iter().for_each(|(n, r)| l.apply(n, r));
            return Ok(l);
        }
        bail!("{prefix}: no start")
    }

    /// How [`crate::history`] was found before.
    async fn plain_history(objects: &Objects, prefix: &str) -> Option<i64> {
        let (log, checkpoints) = (numbered(objects, prefix, "log").await.unwrap(), numbered(objects, prefix, "ckpt").await.unwrap());
        let oldest = checkpoints.first().map_or(log.last()?.0, |(n, _)| *n);
        if log.iter().filter(|(n, _)| *n <= oldest).count() as u64 == oldest {
            return Some(fetch(objects, &log[0].1).await.unwrap().header.at);
        }
        for (base, _) in checkpoints {
            for (_, key) in log.iter().filter(|(n, _)| *n > base) {
                let r = fetch(objects, key).await.unwrap().header;
                match r.checkpoint {
                    Some(c) if c == base => return Some(r.at),
                    Some(_) => break,
                    None => {}
                }
            }
        }
        None
    }

    /// Everything a [`Loaded`] says.
    pub(crate) fn all(l: &Loaded) -> String {
        let files: BTreeMap<_, _> = l.image.files.iter().map(|(id, f)| (id, (&f.pieces, f.len, f.changed))).collect();
        let bodies: BTreeMap<_, _> = l.bodies.iter().map(|(n, b)| (n, b.as_slice())).collect();
        let names = (&l.image.names.paths, l.image.names.ids.iter().collect::<BTreeMap<_, _>>(), &l.image.names.dirs);
        format!("{names:?} {files:?} {bodies:?} {:?}", (l.next, l.checkpoint, l.dirty, l.bytes, &l.claims))
    }

    /// A made-up history: servers that take over from each other with clocks that differ, pauses of
    /// a moment or an hour, checkpoints that count soon, late or never, a takeover cut off, a start
    /// cleared. Its records' times.
    pub(crate) async fn made_up(objects: &Objects, prefix: &str, rng: &mut StdRng, from: i64) -> Vec<i64> {
        let put = async |key: String, h: &Header, body: &[u8]| objects.put(&key, Bytes::from(record::encode(h, body).unwrap())).await.map(drop).unwrap();
        let (mut now, mut skew, mut owner, mut times) = (from, 0, 0, Vec::new());
        let (mut image, mut claims, mut counted) = (Image::default(), Vec::new(), Vec::new());
        // A checkpoint written and not counted yet: it, and how many records from now one says so.
        let mut pending: Option<(u64, u32)> = None;
        let records = rng.gen_range(1..90u64);
        let (often, busy) = (rng.gen_range(3..25), rng.gen_bool(0.7));
        for seq in 1..=records {
            now += if rng.gen_bool(0.1) { rng.gen_range(0..3_600_000) } else { rng.gen_range(0..if busy { 50 } else { 90_000 }) };
            let claim = seq == 1 || rng.gen_bool(0.04);
            if claim {
                (owner, pending) = (owner + 1, None);
                skew = if rng.gen_bool(0.5) { rng.gen_range(-400_000..400_000) } else { 0 };
                claims.push((seq, now + skew));
            }
            let mut h = Header { format: FORMAT, owner: format!("o{owner}"), at: now + skew, claim, ..Default::default() };
            let mut body = Vec::new();
            if let Some((c, left)) = pending {
                pending = (left > 0).then(|| (c, left - 1));
                if left == 0 {
                    h.checkpoint = Some(c);
                    counted.push((c, h.at));
                }
            }
            if !claim {
                for _ in 0..rng.gen_range(0..4) {
                    let id = rng.gen_range(1..6u64);
                    match rng.gen_range(0..9) {
                        _ if !image.names.ids.contains_key(&id) => h.ops.push(Op::Create { id, path: format!("f{id}") }),
                        0 => h.ops.push(Op::Remove { path: image.names.ids[&id].clone() }),
                        1 => h.ops.push(Op::Data { id, off: rng.gen_range(0..40), len: 9, at: At::Object { key: format!("{prefix}/data/{seq}"), pos: 3 } }),
                        _ => {
                            let (pos, len) = (body.len() as u64, rng.gen_range(1..30));
                            body.extend((0..len).map(|_| rng.gen_range(0..=255u8)));
                            h.ops.push(Op::Data { id, off: rng.gen_range(0..40), len, at: At::Here { pos } });
                        }
                    }
                    image.apply(h.ops.last().unwrap(), Some(seq));
                }
            }
            put(log_key(prefix, seq), &h, &body).await;
            times.push(h.at);
            if seq > 1 && pending.is_none() && rng.gen_ratio(1, often) {
                // (What it holds differs from the log's: which of the two a read starts from shows.)
                let ops = image.names.paths.iter().flat_map(|(path, id)| {
                    [Op::Create { id: *id, path: path.clone() }, Op::Data { id: *id, off: 0, len: 2, at: At::Object { key: format!("c{seq}"), pos: *id } }]
                });
                let at = now + skew + rng.gen_range(0..2_000);
                let c = Header { format: FORMAT, owner: h.owner.clone(), at, claims: claims.clone(), ops: ops.collect(), ..Default::default() };
                put(format!("{prefix}/ckpt/{seq:016x}-{at:013}"), &c, b"").await;
                // (Counted by the next record, some later, or not at all; sometimes its clock is put back first.)
                pending = (!rng.gen_bool(0.15)).then(|| (seq, if rng.gen_bool(0.6) { 0 } else { rng.gen_range(1..6) }));
                now += rng.gen_range(0..3_000);
                if rng.gen_bool(0.1) {
                    skew -= rng.gen_range(0..500_000);
                }
            }
        }
        if rng.gen_bool(0.2) {
            for n in records + 2..records + 2 + rng.gen_range(1..4) {
                put(log_key(prefix, n), &Header { format: FORMAT, owner: "cut off".into(), at: now, claim: true, ..Default::default() }, b"").await;
            }
        }
        if rng.gen_bool(0.3)
            && let Some((base, _)) = counted.get(rng.gen_range(0..counted.len().max(1)))
        {
            for (n, key) in numbered(objects, prefix, "ckpt").await.unwrap() {
                if n < *base {
                    objects.delete(&key).await.unwrap();
                }
            }
            for n in (1..=*base).filter(|n| !claims.iter().any(|(c, _)| c == n)) {
                objects.delete(&log_key(prefix, n)).await.unwrap();
            }
        }
        times
    }

    #[tokio::test]
    async fn a_read_gives_what_reading_the_whole_log_gave() {
        let objects = Objects::over(Arc::new(object_store::memory::InMemory::new()), "test");
        let (mut reads, mut refused, mut spared) = (0, 0, 0);
        // (SEEDS=<from>-<to>: others, or more.)
        let seeds = std::env::var("SEEDS").ok().and_then(|s| s.split_once('-').map(|(a, b)| a.parse().unwrap()..b.parse().unwrap())).unwrap_or(0..16u64);
        // (3322: the last record lost, and a moment before the first.)
        for seed in seeds.clone().chain([3322]) {
            let (rng, prefix) = (&mut StdRng::seed_from_u64(seed), format!("pg/{seed}"));
            // (Days ago, or up to now.)
            let from = now_ms() - if seed % 4 == 0 { rng.gen_range(0..7_200_000) } else { 5 * 86_400_000 };
            let times = made_up(&objects, &prefix, rng, from).await;
            assert_eq!(crate::history(&objects, &prefix).await.unwrap(), plain_history(&objects, &prefix).await, "seed {seed}");
            let mut moments = vec![None, Some(from - 1), Some(now_ms() + 86_400_000)];
            moments.extend((0..12).map(|_| Some(times[rng.gen_range(0..times.len())] + rng.gen_range(-2..3))));
            // (Then with a record lost.)
            for lost in [None, Some(rng.gen_range(1..=times.len() as u64))] {
                if let Some(n) = lost {
                    objects.delete(&log_key(&prefix, n)).await.unwrap();
                }
                for &until in &moments {
                    let what = format!("seed {seed}, {until:?}, without {lost:?}");
                    let (was, is) = (plainly(&objects, &prefix, until, u64::MAX).await, Loaded::read(&objects, &prefix, until).await);
                    reads += 1;
                    match (was, is) {
                        (Ok(a), Ok(b)) => assert_eq!(all(&a), all(&b), "{what}"),
                        (Err(a), Err(b)) => {
                            // (With one lost, the two needn't come to the same gap first.)
                            assert!(lost.is_some() || b.to_string().starts_with(&a.to_string()), "{what}: {a}, {b}");
                            refused += 1;
                        }
                        (Ok(_), Err(e)) => panic!("{what}: {e}"),
                        // A record missing from the log after the moment asked for is no reason not to
                        // give that moment: what the log up to there gives.
                        (Err(e), Ok(b)) => {
                            let missing = e.to_string().split(' ').nth(2).and_then(|n| n.parse().ok()).unwrap();
                            assert!(until.is_some() && b.next <= missing, "{what}: {e}");
                            assert_eq!(all(&plainly(&objects, &prefix, until, missing).await.unwrap()), all(&b), "{what}: {e}");
                            spared += 1;
                        }
                    }
                }
            }
        }
        assert!(refused > 0 && spared > 0, "{reads} reads, {refused} refused, {spared} spared");
        println!("{reads} reads, {refused} refused, {spared} spared: {seeds:?}");
    }

    /// A record says that a checkpoint counts which its name, an hour ahead, or the listing had
    /// passed over: the read starts there. Where it is gone (a clearing cut short once took
    /// checkpoints before the records up to them) it goes on from an older one while the records say enough,
    /// and else says what can be read.
    #[tokio::test]
    async fn a_checkpoint_counts_when_a_record_says_so() {
        let objects = Objects::over(Arc::new(object_store::memory::InMemory::new()), "test");
        let (prefix, from) = ("pg/a", now_ms() - 86_400_000);
        let put = async |key: String, h: Header, body: &'static [u8]| objects.put(&key, Bytes::from(record::encode(&h, body).unwrap())).await.map(drop).unwrap();
        let head = |owner: &str, n: i64| Header { format: FORMAT, owner: owner.into(), at: from + n * 1000, ..Default::default() };
        let data = |off| Op::Data { id: 1, off, len: 1, at: At::Here { pos: 0 } };
        let (create, log) = (Op::Create { id: 1, path: "f".into() }, |n: u64| log_key(prefix, n));
        put(log(1), Header { claim: true, ..head("a", 1) }, b"").await;
        put(log(2), Header { ops: vec![create.clone(), data(0)], ..head("a", 2) }, b"a").await;
        // (It has a byte that no record has.)
        let ckpt = format!("{prefix}/ckpt/{:016x}-{:013}", 2, from + 3_600_000);
        put(ckpt.clone(), Header { ops: vec![create, data(0), data(1)], ..head("a", 3600) }, b"u").await;
        put(log(3), Header { checkpoint: Some(2), ..head("a", 3) }, b"").await;
        put(log(4), Header { ops: vec![data(5)], ..head("a", 4) }, b"b").await;
        put(log(5), Header { claim: true, ..head("b", 5) }, b"").await;
        put(log(6), Header { ops: vec![data(6)], ..head("b", 6) }, b"c").await;
        let as_of = async |n: i64| Loaded::read(&objects, prefix, Some(from + n * 1000)).await;
        let plain = async |n: i64| plainly(&objects, prefix, Some(from + n * 1000), u64::MAX).await.unwrap();
        for n in [2, 3, 4, 6] {
            let is = as_of(n).await.unwrap();
            assert_eq!((is.checkpoint, all(&is)), (if n == 2 { 0 } else { 2 }, all(&plain(n).await)), "{n}");
        }
        // A damaged record after the moment is of no matter; up to it, it is.
        objects.put(&log(7), Bytes::from_static(b"?")).await.unwrap();
        put(log(8), head("b", 8), b"").await;
        assert_eq!(as_of(3).await.unwrap().next, 4);
        assert!(as_of(8).await.is_err());

        objects.delete(&ckpt).await.unwrap();
        for n in [2, 3, 4, 5] {
            assert_eq!(all(&as_of(n).await.unwrap()), all(&plainly(&objects, prefix, Some(from + n * 1000), 7).await.unwrap()), "{n}");
        }
        // (The next owner had the byte that only the checkpoint had.)
        let named = |e: &str| e.rsplit_once('(').and_then(|(_, m)| m.split(')').next()?.parse::<i64>().ok());
        let e = as_of(6).await.err().unwrap().to_string();
        assert!(e.contains("checkpoint 2 is gone") && named(&e) == Some(from + 5000), "{e}");

        // Then someone went back to an earlier moment ([`crate::rewind`]), and that checkpoint is gone
        // as well: after the record that makes it count, the records before say nothing any more.
        objects.delete(&log(6)).await.unwrap();
        objects.delete(&log(8)).await.unwrap();
        put(log(6), Header { checkpoint: Some(5), ..head("back", 6) }, b"").await;
        put(log(7), Header { claim: true, ..head("c", 7) }, b"").await;
        assert_eq!(as_of(5).await.unwrap().next, 6);
        for n in [6, 7] {
            let e = as_of(n).await.err().unwrap().to_string();
            assert!(e.contains("checkpoint 5 is gone") && named(&e) == Some(from + 5000), "{n}: {e}");
        }

        // A record is missing: the moment that is named can be read.
        objects.delete(&log(4)).await.unwrap();
        let e = as_of(7).await.err().unwrap().to_string();
        let at = named(&e).unwrap_or_else(|| panic!("{e}"));
        assert!(e.contains("record 4 of the log is missing") && at == from + 2000, "{e}");
        assert_eq!(Loaded::read(&objects, prefix, Some(at)).await.unwrap().next, 3);
    }
}
