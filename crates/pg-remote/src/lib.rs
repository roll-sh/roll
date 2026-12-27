//! A pg-engine data directory kept in object storage.
//!
//! The engine tells every durable change of its files over a unix socket
//! (`pg-engine/src/storage/remote.rs`) and an fsync there returns once the change is in object
//! storage here. The directory on this machine is a cache: whoever opens the database next gets
//! it from object storage, on any machine.
//!
//! ```text
//! <prefix>/log/<record>          the changes in order, one object for all that wait at once
//! <prefix>/data/<ms>-<uuid>      bytes too many for a record: never rewritten
//! <prefix>/ckpt/<record>-<ms>    the whole directory as of a record
//! ```
//!
//! What it rests on:
//!
//! - **A record is only ever created** (`If-None-Match: *`), under the number after the last.
//!   Whoever opens the directory first writes a claim there. The owner before it finds its next
//!   number taken, and nothing it does counts from then on, however late it notices: an
//!   acknowledged commit is in the log before the claim, so the new owner has it.
//! - **Every state of the log is one a crash could leave.** Changes go in the order the engine
//!   made them, and a file's bytes only once it syncs them.
//! - **A checkpoint counts once a later record says so.** Its files are read while the engine
//!   goes on writing, so they may hold bytes no record has yet. That is a state a crash could
//!   leave too, as long as nobody carried on from a state without them: the record that makes it
//!   count is refused once another owner claimed the log.
//! - **Claims outlive the records around them** ([`gc`]): a number an owner lost must stay taken.

mod fork;
pub mod gc;
pub mod image;
pub mod record;
mod restore;
mod server;

pub use fork::{fork, history, rewind};
pub use restore::Loaded;

use anyhow::{Context, bail};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use image::{At, Image, Names, Op, Src};
use pg_storage::Objects;
use record::{FORMAT, Header};
use std::collections::HashMap;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

/// The most bytes one sync puts in a record; more go into objects of their own.
pub const INLINE: u64 = 1 << 20;
/// The size of those objects.
const CHUNK: u64 = 8 << 20;
/// A file up to this size is in the checkpoint itself.
const SMALL: u64 = 64 << 10;
/// A run of zeroes at a chunk's end worth leaving out.
const ZEROES: usize = 4096;
/// Uploads or downloads of one directory at a time.
const PARALLEL: usize = 4;

#[derive(Clone, Debug)]
pub struct Options {
    /// A checkpoint after this many records, or this many bytes of them.
    pub checkpoint_records: u64,
    pub checkpoint_bytes: u64,
    /// How long a write is tried while object storage doesn't answer. The engine's commits wait
    /// that long, and fail after it.
    pub give_up: Duration,
    /// How far back the directory can be restored to: what is older goes.
    pub history: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options { checkpoint_records: 512, checkpoint_bytes: 16 << 20, give_up: Duration::from_secs(60), history: Duration::from_secs(86_400) }
    }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub(crate) fn log_key(prefix: &str, seq: u64) -> String {
    format!("{prefix}/log/{seq:016x}")
}

/// A directory this process owns.
pub struct Remote {
    objects: Objects,
    prefix: String,
    root: PathBuf,
    owner: String,
    opts: Options,
    live: Mutex<Live>,
    /// Held while a record is written: one at a time, and all that waited go in the next.
    log: tokio::sync::Mutex<Log>,
    done: watch::Sender<Done>,
    checkpointing: tokio::sync::Mutex<()>,
}

/// The directory as the engine has it now, and what the log doesn't have of it yet.
struct Live {
    names: Names,
    files: HashMap<u64, LiveFile>,
    next_id: u64,
    ops: Vec<Op>,
    body: Vec<u8>,
    /// Changes told so far.
    told: u64,
}

#[derive(Clone)]
struct LiveFile {
    /// Which file on disk it is: a path alone may name another one by now.
    inode: (u64, u64),
    /// Held while its bytes are read and queued, so an older read never covers a newer one.
    syncing: Arc<tokio::sync::Mutex<()>>,
}

struct Log {
    image: Image,
    next: u64,
    /// The record of the last checkpoint, whether changes came after it, and their bytes.
    checkpoint: u64,
    dirty: bool,
    bytes: u64,
    claims: Vec<(u64, i64)>,
    collected: Option<Instant>,
}

#[derive(Clone, Default)]
struct Done {
    /// The changes the log has.
    upto: u64,
    /// Why it takes no more.
    failed: Option<Arc<str>>,
}

fn inode(m: &std::fs::Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}

impl Live {
    fn tell(&mut self, op: Op) {
        for gone in self.names.apply(&op) {
            self.files.remove(&gone);
        }
        self.ops.push(op);
        self.told += 1;
    }

    fn create(&mut self, path: String, meta: &std::fs::Metadata) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.tell(Op::Create { id, path });
        self.files.insert(id, LiveFile { inode: inode(meta), syncing: Arc::default() });
        id
    }
}

/// Bytes of a file, and where they are.
struct Piece {
    off: u64,
    len: u64,
    at: At,
}

impl Remote {
    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `path` within the directory.
    fn rel(&self, path: &Path) -> Option<String> {
        let p = path.strip_prefix(&self.root).ok()?.to_str()?;
        (!p.is_empty() && !p.split('/').any(|c| c == "..")).then(|| p.to_string())
    }

    /// Resolves once the directory takes no more changes, with why: another server has it,
    /// object storage was away for too long, or it was closed.
    pub async fn failed(&self) -> String {
        let mut done = self.done.subscribe();
        match done.wait_for(|d| d.failed.is_some()).await {
            Ok(d) => d.failed.as_deref().unwrap_or_default().to_string(),
            Err(_) => "closed".into(),
        }
    }

    /// Take no more changes (its lease went to another node).
    pub fn fail(&self, why: &str) {
        self.done.send_modify(|d| {
            d.failed.get_or_insert_with(|| why.into());
        });
    }

    fn check(&self) -> anyhow::Result<()> {
        match &self.done.borrow().failed {
            Some(why) => bail!("{why}"),
            None => Ok(()),
        }
    }

    /// [`insist`], unless the directory has failed meanwhile.
    async fn insist<T, F: Future<Output = anyhow::Result<T>>>(&self, what: &str, f: impl Fn() -> F) -> anyhow::Result<T> {
        tokio::select! {
            r = insist(what, self.opts.give_up, f) => r,
            why = self.failed() => bail!("{why}"),
        }
    }

    /// Write the next record: every change told and not in the log yet.
    async fn write(self: &Arc<Self>, log: &mut Log, checkpoint: Option<u64>) -> anyhow::Result<()> {
        self.check()?;
        let (ops, body, told) = {
            let mut l = self.live();
            (std::mem::take(&mut l.ops), std::mem::take(&mut l.body), l.told)
        };
        let header = Header { format: FORMAT, owner: self.owner.clone(), at: now_ms(), checkpoint, ops, ..Default::default() };
        let written = async {
            let data = Bytes::from(record::encode(&header, &body)?);
            let key = log_key(&self.prefix, log.next);
            match self.insist("writing a log record", || self.objects.put_new(&key, data.clone())).await? {
                Some(_) => Ok(data.len() as u64),
                None => bail!("another server has the database"),
            }
        }
        .await;
        let bytes = match written {
            Ok(n) => n,
            Err(e) => {
                self.fail(&format!("{e:#}"));
                return Err(e);
            }
        };
        for op in &header.ops {
            log.image.apply(op, Some(log.next));
        }
        log.next += 1;
        log.dirty |= !header.ops.is_empty();
        log.bytes += bytes;
        self.done.send_modify(|d| d.upto = told);
        Ok(())
    }

    /// Every change told so far is in the log once this returns.
    async fn flush(self: &Arc<Self>) -> anyhow::Result<()> {
        let want = self.live().told;
        if self.done.borrow().upto >= want {
            return self.check();
        }
        // A task of its own: a record half written because its caller went away would leave its
        // number in doubt.
        let this = self.clone();
        tokio::spawn(async move {
            let mut log = this.log.lock().await;
            if this.done.borrow().upto < want {
                this.write(&mut log, None).await?;
            }
            let due = log.next - 1 - log.checkpoint >= this.opts.checkpoint_records || log.bytes >= this.opts.checkpoint_bytes;
            drop(log);
            if due && this.checkpointing.try_lock().is_ok() {
                this.checkpoint_soon();
            }
            anyhow::Ok(())
        })
        .await?
    }

    fn checkpoint_soon(self: &Arc<Self>) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(e) = this.checkpoint().await {
                tracing::warn!(prefix = this.prefix, error = format!("{e:#}"), "a checkpoint failed");
            }
        });
    }

    /// The file `id` is, opened to read. `None`: it was removed.
    async fn open_file(&self, id: u64) -> anyhow::Result<Option<std::fs::File>> {
        // A rename made and not told yet leaves the path naming nothing or another file for a
        // moment.
        for _ in 0..200 {
            let (path, inode_of) = {
                let l = self.live();
                match (l.names.ids.get(&id), l.files.get(&id)) {
                    (Some(p), Some(f)) => (p.clone(), f.inode),
                    _ => return Ok(None),
                }
            };
            match std::fs::File::open(self.root.join(&path)) {
                Ok(f) if inode(&f.metadata()?) == inode_of && self.live().names.paths.get(&path) == Some(&id) => return Ok(Some(f)),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("reading {path}")),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        bail!("file {id} isn't where it was told to be")
    }

    /// Put `ranges` of a file into objects.
    async fn upload(&self, file: Arc<std::fs::File>, ranges: Vec<(u64, u64)>) -> anyhow::Result<Vec<Piece>> {
        let chunks = ranges.into_iter().flat_map(|(start, end)| (start..end).step_by(CHUNK as usize).map(move |at| (at, end.min(at + CHUNK))));
        let pieces: Vec<Vec<Piece>> = futures::stream::iter(chunks)
            .map(|(start, end)| {
                let file = file.clone();
                async move {
                    let mut data = tokio::task::spawn_blocking(move || read(&file, start, end)).await??;
                    let (kept, all) = (used(&data), data.len());
                    data.truncate(kept);
                    let mut out = Vec::new();
                    if kept > 0 {
                        let key = format!("{}/data/{:013}-{}", self.prefix, now_ms(), uuid::Uuid::new_v4().simple());
                        let data = Bytes::from(data);
                        self.insist("writing a file", || self.objects.put(&key, data.clone())).await?;
                        out.push(Piece { off: start, len: kept as u64, at: At::Object { key, pos: 0 } });
                    }
                    if kept < all {
                        out.push(Piece { off: start + kept as u64, len: (all - kept) as u64, at: At::Zero });
                    }
                    anyhow::Ok(out)
                }
            })
            .buffered(PARALLEL)
            .try_collect()
            .await?;
        Ok(pieces.into_iter().flatten().collect())
    }

    /// Keep `ranges` of file `id` (`None`: all of it) and everything told before.
    async fn sync(self: &Arc<Self>, id: u64, ranges: Option<Vec<(u64, u64)>>) -> anyhow::Result<()> {
        self.check()?;
        let syncing = self.live().files.get(&id).map(|f| f.syncing.clone());
        if let Some(syncing) = syncing
            && ranges.as_ref().is_none_or(|r| !r.is_empty())
        {
            let _one = syncing.lock().await;
            if let Some(file) = self.open_file(id).await? {
                let ranges = match ranges {
                    Some(r) => r,
                    None => vec![(0, file.metadata()?.len())],
                };
                let file = Arc::new(file);
                if ranges.iter().map(|(s, e)| e.saturating_sub(*s)).fold(0u64, u64::saturating_add) > INLINE {
                    let pieces = self.upload(file, ranges).await?;
                    let mut l = self.live();
                    for p in pieces {
                        l.tell(Op::Data { id, off: p.off, len: p.len, at: p.at });
                    }
                } else {
                    let read = tokio::task::spawn_blocking(move || {
                        ranges.into_iter().map(|(s, e)| Ok((s, read(&file, s, e)?))).collect::<std::io::Result<Vec<_>>>()
                    })
                    .await??;
                    let mut l = self.live();
                    for (off, data) in read {
                        let kept = used(&data);
                        if kept > 0 {
                            let pos = l.body.len() as u64;
                            l.body.extend_from_slice(&data[..kept]);
                            l.tell(Op::Data { id, off, len: kept as u64, at: At::Here { pos } });
                        }
                        if kept < data.len() {
                            l.tell(Op::Data { id, off: off + kept as u64, len: (data.len() - kept) as u64, at: At::Zero });
                        }
                    }
                }
            }
        }
        self.flush().await
    }

    /// Write the whole directory down, so a restore needn't read the log from the start.
    pub async fn checkpoint(self: &Arc<Self>) -> anyhow::Result<()> {
        let _one = self.checkpointing.lock().await;
        for _ in 0..10 {
            if self.try_checkpoint().await? {
                return Ok(());
            }
        }
        bail!("its files kept changing places")
    }

    /// False: a file was gone or replaced between the log's last record and now.
    async fn try_checkpoint(self: &Arc<Self>) -> anyhow::Result<bool> {
        self.flush().await?;
        let (image, seq, claims) = {
            let mut log = self.log.lock().await;
            if !log.dirty {
                return Ok(true);
            }
            let old = now_ms() - gc::CLAIMS.as_millis() as i64;
            log.claims.retain(|(_, at)| *at > old);
            (log.image.clone(), log.next - 1, log.claims.clone())
        };
        let mut ops: Vec<Op> = image.names.dirs.iter().map(|d| Op::Dir { path: d.clone() }).collect();
        let (mut body, mut moved) = (Vec::new(), Vec::new());
        for (path, id) in &image.names.paths {
            let Some(f) = image.files.get(id) else { continue };
            ops.push(Op::Create { id: *id, path: path.clone() });
            let mut pieces: Vec<Piece> = Vec::new();
            if f.in_log() {
                let Some(file) = self.open_file(*id).await? else { return Ok(false) };
                let len = file.metadata()?.len();
                if len <= SMALL {
                    let data = read(&file, 0, len)?;
                    pieces.push(Piece { off: 0, len: data.len() as u64, at: At::Here { pos: body.len() as u64 } });
                    body.extend_from_slice(&data);
                } else {
                    pieces = self.upload(Arc::new(file), vec![(0, len)]).await?;
                    moved.push(*id);
                }
            } else {
                for (off, (len, src)) in &f.pieces {
                    let at = match src {
                        Src::Zero => At::Zero,
                        Src::Object { key, pos } => At::Object { key: key.clone(), pos: *pos },
                        Src::Record { .. } => bail!("a piece in the log"),
                    };
                    pieces.push(Piece { off: *off, len: *len, at });
                }
            }
            ops.extend(pieces.into_iter().map(|p| Op::Data { id: *id, off: p.off, len: p.len, at: p.at }));
        }
        let at = now_ms();
        let header = Header { format: FORMAT, owner: self.owner.clone(), at, claims, ops, ..Default::default() };
        let data = Bytes::from(record::encode(&header, &body)?);
        let key = format!("{}/ckpt/{seq:016x}-{at:013}", self.prefix);
        self.insist("writing a checkpoint", || self.objects.put(&key, data.clone())).await?;

        // (A task of its own, as `flush`'s.)
        let this = self.clone();
        tokio::spawn(async move {
            let mut log = this.log.lock().await;
            log.dirty = false;
            let (records, bytes) = (log.next, log.bytes);
            this.write(&mut log, Some(seq)).await?;
            // What came after the snapshot is for the next one.
            log.dirty |= records - 1 > seq;
            log.checkpoint = seq;
            log.bytes = log.bytes.saturating_sub(bytes);
            // Files that didn't change since are in objects now.
            let mut moved_to = Image::default();
            for op in header.ops.iter().filter(|o| matches!(o, Op::Create { id, .. } | Op::Data { id, .. } if moved.contains(id))) {
                moved_to.apply(op, None);
            }
            for (id, f) in moved_to.files {
                if let Some(old) = log.image.files.get_mut(&id)
                    && old.changed <= seq
                {
                    *old = image::File { changed: old.changed, ..f };
                }
            }
            let collect = log.collected.is_none_or(|t| t.elapsed() > Duration::from_secs(3600));
            if collect {
                log.collected = Some(Instant::now());
            }
            drop(log);
            if collect {
                let this = this.clone();
                tokio::spawn(async move {
                    if let Err(e) = gc::collect(&this.objects, &this.prefix, this.opts.history, now_ms()).await {
                        tracing::warn!(prefix = this.prefix, error = format!("{e:#}"), "clearing old records failed");
                    }
                });
            }
            anyhow::Ok(())
        })
        .await??;
        Ok(true)
    }

    /// The engine has stopped: write the directory down and take no more changes.
    pub async fn close(self: &Arc<Self>) -> anyhow::Result<()> {
        let r = self.checkpoint().await;
        self.fail("closed");
        r
    }

    /// The bytes the directory's files have, as of its last record.
    pub async fn bytes(&self) -> u64 {
        self.log.lock().await.image.bytes()
    }
}

/// Try `f` until it answers, for `give_up`.
pub(crate) async fn insist<T, F: Future<Output = anyhow::Result<T>>>(what: &str, give_up: Duration, f: impl Fn() -> F) -> anyhow::Result<T> {
    let (started, mut pause) = (Instant::now(), Duration::from_millis(50));
    loop {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) if started.elapsed() >= give_up => return Err(e.context(format!("{what} failed for {give_up:?}"))),
            Err(error) => tracing::warn!(%error, "{what} failed, trying again"),
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(Duration::from_secs(2));
    }
}

/// Bytes `start..end` of a file, fewer when it ends before.
fn read(file: &std::fs::File, start: u64, end: u64) -> std::io::Result<Vec<u8>> {
    let end = end.min(file.metadata()?.len());
    let mut data = vec![0u8; end.saturating_sub(start) as usize];
    let mut at = 0;
    while at < data.len() {
        match file.read_at(&mut data[at..], start + at as u64)? {
            0 => break,
            n => at += n,
        }
    }
    data.truncate(at);
    Ok(data)
}

/// How much of it to keep: a long run of zeroes at the end (a log's space taken ahead) isn't.
fn used(data: &[u8]) -> usize {
    let n = data.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
    if data.len() - n >= ZEROES { n } else { data.len() }
}
