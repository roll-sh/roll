//! The commit log: every write of every database on a node, shipped to object storage.
//!
//! Writes append a *frame* to the node's buffer; the [`Shipper`] uploads the buffer as one
//! zstd-compressed segment every `flush_interval` (~100 ms), or sooner when it fills. PUTs
//! scale with nodes, not with databases. A frame carries the database id, its log position
//! (`lsn`, per database), the wall-clock time (point-in-time restore granularity) and the
//! serialised partition updates of one write or batch:
//!
//! ```text
//! frame   := db:u16+bytes lsn:u64 at_ms:i64 len:u32 payload crc32c:u32
//! payload := n:uv (table:16 bytes  update:uv+bytes)*
//! ```
//!
//! With `durability = async` a write is acknowledged once it is in the memtable; with `sync`
//! once its segment is stored ([`Shipper::wait_stored`]). Follows the Redis product's
//! `redis_server::persist::Shipper`.
//!
//! Segments are created, never replaced (`If-None-Match: *`): if another process with the same
//! node id took a sequence number (a pinned id restarted while the old process still ran), the
//! shipper skips past what's there instead of overwriting a log another owner may replay.

use crate::codec::{Reader, put_bytes, put_uvarint};
use crate::manifest::{SegRef, TableId, log_prefix, segment_key, segment_seq};
use anyhow::{Result, bail};
use bytes::{BufMut, Bytes};
use parking_lot::Mutex;
use pg_storage::Objects;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{Notify, OwnedMutexGuard, watch};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Durability {
    /// Acknowledge once applied to the memtable (loss bounded by the ship interval).
    #[default]
    Async,
    /// Acknowledge once the segment holding the write is stored.
    Sync,
}

#[derive(Clone, Debug)]
pub struct LogConfig {
    pub flush_interval: Duration,
    pub flush_bytes: usize,
    pub zstd_level: i32,
    /// Frames buffered while shipping lags (slow object storage) before writes wait.
    pub max_pending_bytes: usize,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self { flush_interval: Duration::from_millis(100), flush_bytes: 4 << 20, zstd_level: 1, max_pending_bytes: 64 << 20 }
    }
}

/// One decoded frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub db: String,
    pub lsn: u64,
    pub at_ms: i64,
    pub payload: Bytes,
}

pub fn put_frame(out: &mut Vec<u8>, db: &str, lsn: u64, at_ms: i64, payload: &[u8]) {
    put_frame_parts(out, db, lsn, at_ms, &[payload]);
}

/// A frame whose payload is the concatenation of `parts` (no intermediate copy).
pub fn put_frame_parts(out: &mut Vec<u8>, db: &str, lsn: u64, at_ms: i64, parts: &[&[u8]]) {
    let start = out.len();
    out.put_u16(db.len() as u16);
    out.put_slice(db.as_bytes());
    out.put_u64(lsn);
    out.put_i64(at_ms);
    out.put_u32(parts.iter().map(|p| p.len()).sum::<usize>() as u32);
    for p in parts {
        out.put_slice(p);
    }
    let crc = crc32c::crc32c(&out[start..]);
    out.put_u32(crc);
}

/// Decode every frame of a decompressed segment. A corrupt frame is an error.
pub fn frames(seg: &Bytes) -> Result<Vec<Frame>> {
    let mut out = Vec::new();
    let mut r = Reader::new(seg);
    while !r.is_empty() {
        let start = r.pos();
        let n = u16::from_be_bytes(r.take(2)?.try_into().expect("2"));
        let db = std::str::from_utf8(r.take(n as usize)?).map_err(|_| anyhow::anyhow!("corrupt log: bad database id"))?.to_string();
        let lsn = u64::from_be_bytes(r.take(8)?.try_into().expect("8"));
        let at_ms = i64::from_be_bytes(r.take(8)?.try_into().expect("8"));
        let len = u32::from_be_bytes(r.take(4)?.try_into().expect("4")) as usize;
        let body = r.take(len)?;
        let end = r.pos();
        let crc = u32::from_be_bytes(r.take(4)?.try_into().expect("4"));
        if crc32c::crc32c(&seg[start..end]) != crc {
            bail!("corrupt log: frame checksum mismatch");
        }
        out.push(Frame { db, lsn, at_ms, payload: seg.slice_ref(body) });
    }
    Ok(out)
}

/// Encode the updates of one write: `(table, serialised update)`.
pub fn encode_payload(updates: &[(TableId, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(updates.iter().map(|(_, u)| u.len() + 20).sum::<usize>() + 2);
    put_uvarint(&mut out, updates.len() as u64);
    for (t, u) in updates {
        out.extend_from_slice(&t.0.to_be_bytes());
        put_bytes(&mut out, u);
    }
    out
}

/// The `(table, update bytes)` pairs of a payload (zero-copy).
pub fn decode_payload(payload: &Bytes) -> Result<Vec<(TableId, Bytes)>> {
    let mut r = Reader::new(payload);
    let n = r.count(17)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let t = TableId(u128::from_be_bytes(r.take(16)?.try_into().expect("16")));
        let b = r.bytes()?;
        out.push((t, payload.slice_ref(b)));
    }
    if !r.is_empty() {
        bail!("corrupt log: trailing bytes in a frame");
    }
    Ok(out)
}

/// Receives the segments a database's frames were shipped in.
pub trait SegmentSink: Send + Sync {
    fn shipped(&self, seg: SegRef);
}

#[derive(Default)]
struct Pending {
    data: Vec<u8>,
    /// Per database: (first lsn, last lsn, last ms) in `data`.
    dbs: HashMap<String, (u64, u64, i64)>,
    /// The generation the buffer will ship as.
    generation: u64,
}

/// Frames a flush took out of the buffer. Unless they're stored and their databases told, they go
/// back in front of what was buffered since, however the flush ends (an error, a panic): they're
/// every database's. Stored twice, they replay to the same rows.
struct Taken<'a> {
    shipper: &'a Shipper,
    data: Bytes,
    dbs: HashMap<String, (u64, u64, i64)>,
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        if self.data.is_empty() {
            return;
        }
        let mut cur = self.shipper.pending.lock();
        let mut data = self.data.to_vec();
        data.extend_from_slice(&cur.data);
        cur.data = data;
        for (db, (first, last, ms)) in self.dbs.drain() {
            let e = cur.dbs.entry(db).or_insert((first, last, ms));
            *e = (e.0.min(first), e.1.max(last), e.2.max(ms));
        }
    }
}

/// Runs `work` on a task of its own and waits for it, so a caller that goes away (a request whose
/// client hung up) doesn't stop it halfway. An error nobody waits for any more is logged.
pub async fn to_its_end<T, E>(what: impl std::fmt::Display, work: impl Future<Output = Result<T, E>> + Send + 'static) -> Result<T, E>
where
    T: Send + 'static,
    E: From<anyhow::Error> + std::fmt::Display + Send + 'static,
{
    let (tell, told) = tokio::sync::oneshot::channel();
    let what = what.to_string();
    let name = what.clone();
    tokio::spawn(async move {
        if let Err(Err(e)) = tell.send(work.await) {
            tracing::warn!(error = %e, "{name} failed after its caller went away");
        }
    });
    told.await.map_err(|_| anyhow::anyhow!("{what} stopped halfway"))?
}

/// The node's log shipper.
pub struct Shipper {
    pub node: String,
    pub objects: Objects,
    cfg: LogConfig,
    pending: Mutex<Pending>,
    kick: Arc<Notify>,
    next_seq: AtomicU64,
    flush_lock: Arc<tokio::sync::Mutex<()>>,
    /// The newest generation stored.
    stored: watch::Sender<u64>,
    /// The newest segment whose databases have been told about it.
    completed_seq: AtomicU64,
    sinks: Mutex<HashMap<String, Weak<dyn SegmentSink>>>,
    pub bytes_put: AtomicU64,
    pub segments_put: AtomicU64,
    /// Fail uploads (tests of crash behaviour).
    #[cfg(test)]
    pub fail: std::sync::atomic::AtomicBool,
}

impl Shipper {
    /// Start a node's shipper and its background flush loop.
    pub async fn start(node: impl Into<String>, objects: Objects, cfg: LogConfig) -> Result<Arc<Self>> {
        let node = node.into();
        let asked = std::time::Instant::now();
        let last = last_segment(&objects, &node).await?;
        let (segment, ms) = (last.number.unwrap_or(0), asked.elapsed().as_millis() as u64);
        tracing::info!(node, segment, pages = last.pages, ms, "nosql log: found its end");
        let next = segment + 1;
        let (stored, _) = watch::channel(0);
        let me = Arc::new(Self {
            node,
            objects,
            cfg,
            pending: Mutex::new(Pending { generation: 1, ..Default::default() }),
            kick: Arc::new(Notify::new()),
            next_seq: AtomicU64::new(next),
            flush_lock: Default::default(),
            stored,
            completed_seq: AtomicU64::new(next - 1),
            sinks: Mutex::new(HashMap::new()),
            bytes_put: AtomicU64::new(0),
            segments_put: AtomicU64::new(0),
            #[cfg(test)]
            fail: std::sync::atomic::AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&me);
        let interval = me.cfg.flush_interval;
        let kick = me.kick.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {}
                    _ = kick.notified() => {}
                }
                let Some(s) = weak.upgrade() else { return };
                if let Err(e) = s.flush().await {
                    tracing::warn!(error = %e, "nosql log flush failed, retrying");
                }
            }
        });
        Ok(me)
    }

    /// The last segment number used.
    pub fn last_seq(&self) -> u64 {
        self.next_seq.load(Ordering::SeqCst) - 1
    }

    /// The newest generation whose frames are stored.
    pub fn stored_generation(&self) -> u64 {
        *self.stored.borrow()
    }

    /// Every segment up to this one is stored and reported to its databases' manifests: a
    /// manifest's `after_seq`.
    pub fn completed_seq(&self) -> u64 {
        self.completed_seq.load(Ordering::SeqCst)
    }

    pub fn register(&self, db: &str, sink: Weak<dyn SegmentSink>) {
        self.sinks.lock().insert(db.to_string(), sink);
    }

    pub fn unregister(&self, db: &str) {
        self.sinks.lock().remove(db);
    }

    /// Append a frame. Returns the generation to wait for with [`Shipper::wait_stored`].
    pub fn append(&self, db: &str, lsn: u64, at_ms: i64, payload: &[u8]) -> u64 {
        self.append_parts(db, lsn, at_ms, &[payload])
    }

    /// [`Shipper::append`] with the payload in pieces.
    pub fn append_parts(&self, db: &str, lsn: u64, at_ms: i64, parts: &[&[u8]]) -> u64 {
        self.append_now(db, lsn, || at_ms, parts)
    }

    /// [`Shipper::append_parts`] at the moment it gets its place: no frame is from before one that's in
    /// front of it or in an earlier segment, whoever's.
    pub(crate) fn append_now(&self, db: &str, lsn: u64, now: impl FnOnce() -> i64, parts: &[&[u8]]) -> u64 {
        let (generation, big) = {
            let mut p = self.pending.lock();
            let at_ms = now();
            put_frame_parts(&mut p.data, db, lsn, at_ms, parts);
            let e = p.dbs.entry(db.to_string()).or_insert((lsn, lsn, at_ms));
            e.0 = e.0.min(lsn);
            e.1 = e.1.max(lsn);
            e.2 = e.2.max(at_ms);
            (p.generation, p.data.len() >= self.cfg.flush_bytes)
        };
        if big {
            self.kick.notify_one();
        }
        generation
    }

    /// Bytes of frames waiting to ship.
    pub fn pending_bytes(&self) -> usize {
        self.pending.lock().data.len()
    }

    pub fn max_pending_bytes(&self) -> usize {
        self.cfg.max_pending_bytes
    }

    /// Wait while more than `max_pending_bytes` wait to ship, at most `timeout`
    /// ([`crate::memory::Overloaded`]).
    pub async fn admit(&self, timeout: Duration) -> Result<()> {
        if self.pending_bytes() < self.cfg.max_pending_bytes {
            return Ok(());
        }
        let started = tokio::time::Instant::now();
        let mut rx = self.stored.subscribe();
        self.kick();
        while self.pending_bytes() >= self.cfg.max_pending_bytes {
            let left = timeout.saturating_sub(started.elapsed());
            if left.is_zero() || tokio::time::timeout(left.min(Duration::from_millis(50)), rx.changed()).await.is_ok_and(|r| r.is_err()) {
                return Err(crate::memory::Overloaded { waited_ms: started.elapsed().as_millis() as u64 }.into());
            }
        }
        Ok(())
    }

    /// Whether frames of `db` wait to ship.
    pub(crate) fn holds(&self, db: &str) -> bool {
        self.pending.lock().dbs.contains_key(db)
    }

    /// Ask for an early flush.
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    /// Wait until the frames of `generation` are stored.
    pub async fn wait_stored(&self, generation: u64) -> Result<()> {
        let mut rx = self.stored.subscribe();
        if *rx.borrow() >= generation {
            return Ok(());
        }
        self.kick();
        rx.wait_for(|g| *g >= generation).await.map_err(|_| anyhow::anyhow!("log shipper stopped"))?;
        Ok(())
    }

    /// Wait until every frame appended so far is stored.
    pub async fn wait_appended(&self) -> Result<()> {
        let generation = {
            let p = self.pending.lock();
            // (With nothing buffered, the one before may still be on its way.)
            if p.data.is_empty() { p.generation - 1 } else { p.generation }
        };
        self.wait_stored(generation).await
    }

    /// Ship everything buffered now as one segment (retrying until stored). It's every database's,
    /// so it's written to its end whatever becomes of the caller.
    pub async fn flush(self: &Arc<Self>) -> Result<()> {
        let turn = self.flush_lock.clone().lock_owned().await;
        to_its_end("a nosql log flush", self.clone().flush_now(turn)).await
    }

    async fn flush_now(self: Arc<Self>, _turn: OwnedMutexGuard<()>) -> Result<()> {
        let p = {
            let mut p = self.pending.lock();
            let next = Pending { generation: p.generation + 1, ..Default::default() };
            std::mem::replace(&mut *p, next)
        };
        if p.data.is_empty() {
            self.stored.send_replace(p.generation);
            return Ok(());
        }
        let mut seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let level = self.cfg.zstd_level;
        let mut taken = Taken { shipper: &self, data: p.data.into(), dbs: p.dbs };
        let raw = taken.data.clone();
        let data = if raw.len() > 64 << 10 {
            tokio::task::spawn_blocking(move || zstd::bulk::compress(&raw, level)).await??
        } else {
            zstd::bulk::compress(&raw, level)?
        };
        let mut key = segment_key(&self.node, seq);
        let data = Bytes::from(data);
        let mut backoff = Duration::from_millis(20);
        loop {
            #[cfg(test)]
            let r = if self.fail.load(Ordering::SeqCst) { Err(anyhow::anyhow!("injected failure")) } else { self.objects.put_new(&key, data.clone()).await };
            #[cfg(not(test))]
            let r = self.objects.put_new(&key, data.clone()).await;
            match r {
                Ok(Some(_)) => break,
                Ok(None) => {
                    // Taken by another process running as this node: continue after its segments.
                    let next = last_segment(&self.objects, &self.node).await.ok().and_then(|l| l.number).unwrap_or(seq).max(seq) + 1;
                    self.next_seq.fetch_max(next + 1, Ordering::SeqCst);
                    tracing::warn!(key, next, "nosql log segment number already taken by another process with this node id; skipping past it");
                    seq = next;
                    key = segment_key(&self.node, seq);
                }
                Err(e) => {
                    tracing::warn!(error = %e, key, "nosql log segment upload failed, retrying");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                }
            }
        }
        self.bytes_put.fetch_add(data.len() as u64, Ordering::Relaxed);
        self.segments_put.fetch_add(1, Ordering::Relaxed);
        let sinks: Vec<(SegRef, Option<Arc<dyn SegmentSink>>)> = {
            let s = self.sinks.lock();
            taken
                .dbs
                .iter()
                .map(|(db, &(first, last, ms))| {
                    let sink = s.get(db).and_then(|w| w.upgrade());
                    (SegRef { node: self.node.clone(), seq, first_lsn: first, last_lsn: last, last_ms: ms }, sink)
                })
                .collect()
        };
        for (seg, sink) in sinks {
            if let Some(sink) = sink {
                sink.shipped(seg);
            }
        }
        taken.data.clear();
        self.completed_seq.store(seq, Ordering::SeqCst);
        self.stored.send_replace(p.generation);
        Ok(())
    }
}

/// The number of the newest segment in `node`'s log.
async fn last_segment(objects: &Objects, node: &str) -> Result<pg_storage::Highest> {
    objects.highest(&log_prefix(node), |n| segment_key(node, n), segment_seq).await
}

/// Fetch and decode one segment.
pub async fn read_segment(objects: &Objects, node: &str, seq: u64) -> Result<Option<Vec<Frame>>> {
    let key = segment_key(node, seq);
    let Some(data) = objects.get(&key).await? else { return Ok(None) };
    decode_segment(&key, data).await?.map(Some)
}

/// The frames of the segment stored as `key`. The inner error: it's damaged.
pub(crate) async fn decode_segment(key: &str, data: Bytes) -> Result<Result<Vec<Frame>>> {
    let raw = tokio::task::spawn_blocking(move || zstd::stream::decode_all(&data[..])).await?;
    Ok(raw.map_err(|e| anyhow::anyhow!("corrupt segment {key}: {e}")).and_then(|raw| frames(&Bytes::from(raw)).map_err(|e| anyhow::anyhow!("segment {key}: {e}"))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::cut_off;

    /// A database's end of the log: the segments it was told of, which its manifest lists.
    #[derive(Default)]
    struct Told {
        segs: Mutex<Vec<SegRef>>,
        panics: std::sync::atomic::AtomicBool,
    }

    impl SegmentSink for Told {
        fn shipped(&self, seg: SegRef) {
            assert!(!self.panics.swap(false, Ordering::SeqCst), "a sink that panics once");
            self.segs.lock().push(seg);
        }
    }

    const DBS: [&str; 5] = ["a", "b", "c", "d", "e"];

    async fn shipper(name: &str) -> (Arc<Shipper>, Vec<Arc<Told>>) {
        let s = Shipper::start("n1", crate::test_objects(name), LogConfig { flush_interval: Duration::from_secs(3600), ..Default::default() }).await.unwrap();
        let sinks: Vec<Arc<Told>> = DBS.iter().map(|_| Arc::new(Told::default())).collect();
        for (db, sink) in DBS.iter().zip(&sinks) {
            let weak: Weak<dyn SegmentSink> = Arc::downgrade(&(sink.clone() as Arc<dyn SegmentSink>));
            s.register(db, weak);
        }
        (s, sinks)
    }

    /// A write to every database (the first enough to be compressed on a thread of its own), and
    /// the generation a `sync` client waits for.
    fn write_all(s: &Shipper, lsn: u64) -> u64 {
        DBS.iter().map(|db| s.append(db, lsn, 1000, &vec![b'x'; if *db == "a" { 100 << 10 } else { 10 }])).max().unwrap()
    }

    /// The databases that don't find write `lsn` in the segments they were told of.
    async fn missing(s: &Shipper, sinks: &[Arc<Told>], lsn: u64) -> Vec<&'static str> {
        let mut out = Vec::new();
        for (db, sink) in DBS.iter().zip(sinks) {
            let segs = sink.segs.lock().clone();
            let mut found = false;
            for seg in segs {
                found |= read_segment(&s.objects, &seg.node, seg.seq).await.unwrap().unwrap().iter().any(|f| f.db == *db && f.lsn == lsn);
            }
            if !found {
                out.push(*db);
            }
        }
        out
    }

    /// One flush carries the writes of every database on the node, and requests call it (a
    /// branch, a snapshot). A client that hangs up during one takes nothing with it, and no
    /// `sync` client is told that a write is stored that isn't.
    #[tokio::test]
    async fn a_flush_cut_off_anywhere_loses_nothing() {
        let mut lost = Vec::new();
        for n in 0.. {
            let (s, sinks) = shipper("cut-flush").await;
            let first = write_all(&s, 1);
            let ended = cut_off(s.flush(), n).await;
            // What was on its way to storage arrives.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let second = write_all(&s, 2);
            s.flush().await.unwrap();
            for (lsn, generation) in [(1, first), (2, second)] {
                assert!(s.stored_generation() >= generation, "a `sync` client is told it's stored");
                let gone = missing(&s, &sinks, lsn).await;
                if !gone.is_empty() {
                    lost.push(format!("cut at wait {n}: write {lsn} of {gone:?} is lost, and a `sync` client was told it's stored"));
                }
            }
            if ended {
                break;
            }
        }
        assert!(lost.is_empty(), "\n{}", lost.join("\n"));
    }

    /// A flush that panics halfway puts what it took back, doesn't say it's stored, and leaves the
    /// next one free to go.
    #[tokio::test]
    async fn a_flush_that_panics_puts_the_writes_back() {
        let (s, sinks) = shipper("panic-flush").await;
        let generation = write_all(&s, 1);
        for sink in &sinks {
            sink.panics.store(true, Ordering::SeqCst);
        }
        let me = s.clone();
        let first = tokio::spawn(async move { me.flush().await }).await;
        assert!(!matches!(first, Ok(Ok(()))));
        assert!(s.stored_generation() < generation, "not stored yet");
        for sink in &sinks {
            sink.panics.store(false, Ordering::SeqCst);
        }
        write_all(&s, 2);
        tokio::time::timeout(Duration::from_secs(5), s.flush()).await.expect("the next flush gets its turn").unwrap();
        assert!(s.stored_generation() >= generation);
        assert_eq!(missing(&s, &sinks, 1).await, Vec::<&str>::new());
        assert_eq!(missing(&s, &sinks, 2).await, Vec::<&str>::new());
    }

    #[test]
    fn frames_round_trip_and_detect_corruption() {
        let payload = encode_payload(&[(TableId(7), b"abc".to_vec()), (TableId(9), Vec::new())]);
        let mut seg = Vec::new();
        put_frame(&mut seg, "db1", 5, 1000, &payload);
        put_frame(&mut seg, "db2", 1, 1001, b"");
        let b = Bytes::from(seg.clone());
        let f = frames(&b).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].db.as_str(), f[0].lsn, f[0].at_ms), ("db1", 5, 1000));
        let p = decode_payload(&f[0].payload).unwrap();
        assert_eq!(p, vec![(TableId(7), Bytes::from_static(b"abc")), (TableId(9), Bytes::new())]);
        for i in 0..seg.len() {
            let mut c = seg.clone();
            c[i] ^= 0x40;
            assert!(frames(&Bytes::from(c)).is_err(), "flip at {i} undetected");
        }
        assert!(frames(&Bytes::copy_from_slice(&seg[..seg.len() - 1])).is_err());
        assert!(decode_payload(&Bytes::from_static(&[5])).is_err());
    }
}
