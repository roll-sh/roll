//! Reading a directory back, and taking it over.

use crate::image::{Image, Op, Src};
use crate::record::{self, FORMAT, Header, Record};
use crate::{Done, Live, LiveFile, Log, Options, PARALLEL, Remote, insist, inode, log_key, now_ms};
use anyhow::{Context, bail, ensure};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use pg_storage::Objects;
use std::collections::HashMap;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

/// Records fetched at a time.
const RECORDS: usize = 16;
/// Claims lost to another server's records before giving up.
const CONTENDED: usize = 1000;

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

/// The numbers of the objects under `<prefix>/<dir>/`, with the rest of their names.
pub(crate) async fn numbered(objects: &Objects, prefix: &str, dir: &str) -> anyhow::Result<Vec<(u64, String)>> {
    let mut out = Vec::new();
    for (key, _) in objects.list(&format!("{prefix}/{dir}")).await? {
        let name = key.rsplit('/').next().unwrap_or_default();
        let n = name.get(..16).and_then(|n| u64::from_str_radix(n, 16).ok()).with_context(|| format!("what is {key}?"))?;
        out.push((n, key));
    }
    out.sort();
    Ok(out)
}

pub(crate) async fn fetch(objects: &Objects, key: &str) -> anyhow::Result<Record> {
    let data = objects.get(key).await?.with_context(|| format!("{key} is gone"))?;
    tokio::task::spawn_blocking(move || record::decode(&data)).await?.with_context(|| format!("reading {key}"))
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

    /// The directory under `prefix`, as of `until` (unix ms) or now.
    pub async fn read(objects: &Objects, prefix: &str, until: Option<i64>) -> anyhow::Result<Loaded> {
        // (The log first: a checkpoint that one of its records makes count is in the second list.)
        let log = numbered(objects, prefix, "log").await?;
        let checkpoints = numbered(objects, prefix, "ckpt").await?;
        // From the newest checkpoint that counts; else from the log's start.
        for (base, key) in checkpoints.iter().rev().map(|(n, k)| (*n, Some(k))).chain([(0, None)]) {
            let after: Vec<(u64, String)> = log.iter().filter(|(n, _)| *n > base).cloned().collect();
            for (i, (n, _)) in after.iter().enumerate() {
                ensure!(*n == base + 1 + i as u64, "{prefix}: record {} of the log is missing", base + 1 + i as u64);
            }
            let mut records: Vec<(u64, Record)> = futures::stream::iter(after)
                .map(|(n, key)| async move { anyhow::Ok((n, fetch(objects, &key).await?)) })
                .buffered(RECORDS)
                .try_collect()
                .await?;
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
                for op in &r.header.ops {
                    l.image.apply(op, None);
                }
                l.claims = r.header.claims;
                l.bodies.insert(None, Arc::new(r.body));
            }
            for (n, r) in records {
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
        for _ in 0..CONTENDED {
            let header = Header { format: FORMAT, owner: owner.to_string(), at: now_ms(), claim: true, ..Default::default() };
            let (at, data) = (header.at, Bytes::from(record::encode(&header, &[])?));
            let key = log_key(prefix, l.next);
            if insist("claiming the log", give_up, || objects.put_new(&key, data.clone())).await?.is_some() {
                l.claims.push((l.next, at));
                l.next += 1;
                return Ok(l);
            }
            // The owner before got one more in, or another server claims it too.
            let r = fetch(objects, &key).await?;
            if r.header.checkpoint.is_some() {
                // Every later restore starts from that checkpoint, so this one must: it may hold
                // bytes the log alone doesn't have.
                l = Loaded::read(objects, prefix, None).await?;
            } else {
                l.apply(l.next, r);
            }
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
