//! A node dies without a goodbye and others take its logs over: how long until each is open when
//! every request takes time, and what is left when the new owner dies too, at any point.
//!
//! Time is tokio's paused clock, so the numbers are requests waited for, not this machine.

use futures::StreamExt;
use futures::stream::BoxStream;
use mq_core::log::{Log, LogStore, crc32};
use mq_storage::{ExpressConfig, GroupConfig, S3ExpressStore};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::*;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Put,
    Get,
    Delete,
    List,
}

/// The node dies when it makes its `after + 1`th request of this kind on a key that contains
/// `key`: that request and every later one never arrive.
struct Death {
    op: Op,
    key: &'static str,
    after: usize,
}

/// One node's way to the bucket.
#[derive(Clone)]
struct Wire {
    bucket: Arc<InMemory>,
    delay: Duration,
    dead: Arc<watch::Sender<bool>>,
    death: Arc<Mutex<Option<Death>>>,
    /// Puts to keys that contain this wait until it's empty.
    held: Arc<watch::Sender<String>>,
    /// The next put of this key fails.
    refused: Arc<Mutex<String>>,
    /// The keys that were put.
    puts: Arc<Mutex<Vec<String>>>,
    /// The next put of this key lands, but its answer gets lost.
    unheard: Arc<Mutex<String>>,
    /// Reading a stream's object of this name fails.
    broken: Arc<Mutex<String>>,
    /// Puts, gets, deletes (a bulk delete is one) and lists.
    made: Arc<[AtomicUsize; 4]>,
    /// Gets under way, and the most there were.
    getting: Arc<[AtomicUsize; 2]>,
    /// Gets of keys that contain this never come back.
    hangs: Arc<Mutex<&'static str>>,
}

impl std::fmt::Debug for Wire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("wire")
    }
}

impl std::fmt::Display for Wire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("wire")
    }
}

impl Wire {
    fn new(bucket: &Arc<InMemory>, delay_ms: u64) -> Wire {
        Wire {
            bucket: bucket.clone(),
            delay: Duration::from_millis(delay_ms),
            dead: Arc::new(watch::channel(false).0),
            death: Arc::default(),
            held: Arc::new(watch::channel(String::new()).0),
            refused: Arc::default(),
            puts: Arc::default(),
            unheard: Arc::default(),
            broken: Arc::default(),
            made: Arc::default(),
            getting: Arc::default(),
            hangs: Arc::default(),
        }
    }

    fn dies(self, op: Op, key: &'static str, after: usize) -> Wire {
        *self.death.lock() = Some(Death { op, key, after });
        self
    }

    fn kill(&self) {
        self.dead.send_replace(true);
    }

    async fn died(&self) {
        let _ = self.dead.subscribe().wait_for(|d| *d).await;
    }

    fn made(&self, op: Op) -> usize {
        self.made[op as usize].load(Relaxed)
    }

    /// Nothing comes back to a dead node, and nothing it sends arrives.
    async fn alive(&self) {
        if *self.dead.borrow() {
            std::future::pending::<()>().await;
        }
    }

    fn meets(&self, op: Op, key: &str) {
        let mut death = self.death.lock();
        if let Some(d) = death.as_mut().filter(|d| d.op == op && key.contains(d.key)) {
            if d.after == 0 {
                self.kill();
            }
            d.after = d.after.saturating_sub(1);
        }
    }

    async fn request(&self, op: Op, key: &str) {
        self.alive().await;
        self.made[op as usize].fetch_add(1, Relaxed);
        self.travel().await;
        self.meets(op, key);
        self.alive().await;
    }

    async fn back(&self) {
        self.travel().await;
        self.alive().await;
    }

    async fn travel(&self) {
        tokio::time::sleep(self.delay / 2).await;
    }
}

#[async_trait::async_trait]
impl ObjectStore for Wire {
    async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult> {
        let _ = self.held.subscribe().wait_for(|h| h.is_empty() || !location.as_ref().contains(h.as_str())).await;
        self.request(Op::Put, location.as_ref()).await;
        if self.refused.lock().as_str() == location.as_ref() {
            self.refused.lock().clear();
            return Err(Error::Generic { store: "wire", source: "the network".into() });
        }
        let r = self.bucket.put_opts(location, payload, opts).await;
        if r.is_ok() {
            self.puts.lock().push(location.to_string());
        }
        self.back().await;
        if self.unheard.lock().as_str() == location.as_ref() {
            self.unheard.lock().clear();
            return Err(Error::Generic { store: "wire", source: "the network".into() });
        }
        r
    }
    async fn put_multipart_opts(&self, _: &Path, _: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        unimplemented!()
    }
    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        let now = self.getting[0].fetch_add(1, Relaxed) + 1;
        self.getting[1].fetch_max(now, Relaxed);
        self.request(Op::Get, location.as_ref()).await;
        let hangs = *self.hangs.lock();
        if !hangs.is_empty() && location.as_ref().contains(hangs) {
            std::future::pending::<()>().await;
        }
        self.getting[0].fetch_sub(1, Relaxed);
        let broken = self.broken.lock().clone();
        if !broken.is_empty() && location.as_ref().contains("_streams") && location.as_ref().ends_with(&broken) {
            return Err(Error::Generic { store: "wire", source: "a bad sector".into() });
        }
        let r = self.bucket.get_opts(location, options).await;
        self.back().await;
        r
    }
    /// Like S3's: up to 1,000 keys a request, deleted in no order one could rely on (here the
    /// last comes first), and a node can die when only some of them are.
    fn delete_stream(&self, locations: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        let me = self.clone();
        let chunks = locations.map(|l| l.unwrap()).chunks(1000).then(move |keys| {
            let me = me.clone();
            async move {
                me.request(Op::Delete, "").await;
                for k in keys.iter().rev() {
                    me.meets(Op::Delete, k.as_ref());
                    me.alive().await;
                    me.bucket.delete(k).await.unwrap();
                }
                me.back().await;
                futures::stream::iter(keys.into_iter().map(Ok))
            }
        });
        chunks.flatten().boxed()
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let (me, prefix) = (self.clone(), prefix.cloned());
        let listed = async move {
            me.request(Op::List, "").await;
            let all: Vec<_> = me.bucket.list(prefix.as_ref()).collect().await;
            // 1,000 keys a page.
            for _ in 0..all.len() / 1000 {
                me.request(Op::List, "").await;
                me.back().await;
            }
            me.back().await;
            futures::stream::iter(all)
        };
        futures::stream::once(listed).flatten().boxed()
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.bucket.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, _: &Path, _: &Path, _: CopyOptions) -> Result<()> {
        unimplemented!()
    }
}

fn config(wire: &Wire) -> ExpressConfig {
    let group = GroupConfig { flush_after: Duration::from_secs(3600), ..GroupConfig::default() };
    ExpressConfig { group: Some(group), ..ExpressConfig::new(Arc::new(wire.clone()), "logs") }
}

async fn objects(bucket: &InMemory, key: &str) -> usize {
    bucket.list(None).filter(|m| futures::future::ready(m.as_ref().is_ok_and(|m| m.location.as_ref().contains(key) && m.size > 40))).count().await
}

/// Where each of a log's batches starts, and how many entries it says it has.
async fn batches(bucket: &InMemory, log: &str) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for m in bucket.list(Some(&log.into())).map(|m| m.unwrap()).collect::<Vec<_>>().await {
        let Some(first) = m.location.filename().and_then(|n| n.parse().ok()) else { continue };
        let head = bucket.get(&m.location).await.unwrap().bytes().await.unwrap();
        out.push((first, u32::from_be_bytes(head[20..24].try_into().unwrap()) as u64));
    }
    out.sort();
    out
}

/// `head`: magic, epoch and writer.
async fn put_batch(bucket: &InMemory, head: &[u8], first: u64, entries: &[String]) {
    let mut b = head.to_vec();
    b.extend((entries.len() as u32).to_be_bytes());
    for e in entries {
        b.extend((e.len() as u32).to_be_bytes());
        b.extend(crc32(e.as_bytes()).to_be_bytes());
        b.extend(e.as_bytes());
    }
    bucket.put(&format!("logs/log0/{first:020}").into(), b.into()).await.unwrap();
}

async fn is_marked(bucket: &InMemory) -> bool {
    bucket.list(None).any(|m| async move { m.unwrap().location.as_ref().ends_with("/drained") }).await
}

async fn read_all(log: &dyn Log) -> Vec<String> {
    let (mut at, next) = log.bounds();
    let mut out = Vec::new();
    while at < next {
        let b = log.read(at, 4096, 32 << 20).await.unwrap();
        let Some((last, _)) = b.last() else { break };
        at = last + 1;
        out.extend(b.into_iter().map(|(_, e)| String::from_utf8(e.to_vec()).unwrap()));
    }
    out
}

/// A dead node leaves `logs` logs with `n` entries each, an object of the stream for every entry.
async fn left_behind(bucket: &Arc<InMemory>, logs: usize, n: usize) {
    let wire = Wire::new(bucket, 0);
    let store = S3ExpressStore::new(config(&wire));
    let logs: Vec<_> = futures::future::join_all((0..logs).map(|l| store.open_owned(l, 1))).await;
    for i in 0..n {
        for (l, log) in logs.iter().enumerate() {
            log.append(vec![entry(l, i).into()]).await.unwrap();
        }
    }
    wire.kill();
    // Its tasks hang on a bucket that never answers, as good as gone.
    std::mem::forget((store, logs));
}

fn entry(l: usize, i: usize) -> String {
    format!("{i} of log{l}, of an ordinary length")
}

fn entries(l: usize, n: usize) -> Vec<String> {
    (0..n).map(|i| entry(l, i)).collect()
}

trait OpenOwned {
    async fn open_owned(&self, l: usize, lease: u64) -> Arc<dyn Log>;
}

impl OpenOwned for Arc<S3ExpressStore> {
    async fn open_owned(&self, l: usize, lease: u64) -> Arc<dyn Log> {
        self.open(&format!("log{l}"), lease).await.unwrap()
    }
}

/// A log whose appends were never merged has an object for each. Whoever takes it over reads them side by
/// side, however many there are, and many logs at once don't ask for more than a node has room for.
#[tokio::test(start_paused = true)]
async fn many_small_objects_are_read_in_few_steps() {
    for (logs, n) in [(1, 2000), (40, 200)] {
        let bucket = Arc::new(InMemory::new());
        left_behind(&bucket, logs, n).await;
        let wire = Wire::new(&bucket, 10);
        let store = S3ExpressStore::new(config(&wire));
        let open = futures::future::join_all((0..logs).map(|l| store.open_owned(l, 2))).await;
        let (began, made) = (Instant::now(), wire.made(Op::Get));
        wire.getting[1].store(0, Relaxed);
        let read = futures::future::join_all(open.iter().map(|log| read_all(log.as_ref()))).await;
        let (steps, most) = (began.elapsed().as_millis() / 10, wire.getting[1].load(Relaxed));
        println!("{logs} logs of {n}: read in {steps} steps, {} gets, at most {most} at once", wire.made(Op::Get) - made);
        for (l, read) in read.iter().enumerate() {
            assert_eq!(*read, entries(l, n));
        }
        // 32 at a time for one log, and one for each besides 256 for all of them.
        assert!(most <= if logs > 1 { 256 + logs } else { 32 }, "{most} at once");
        assert!(steps <= (logs * n) as u128 / if logs > 1 { 128 } else { 32 } + 10, "{steps} steps");
    }
}

/// An object in the middle of a log is gone, or isn't what it was. What's before it is read, and nothing
/// that's behind it is taken for the next.
#[tokio::test(start_paused = true)]
async fn nothing_is_read_past_an_object_that_is_missing() {
    for damaged in [false, true] {
        let bucket = Arc::new(InMemory::new());
        left_behind(&bucket, 1, 100).await;
        let store = S3ExpressStore::new(config(&Wire::new(&bucket, 10)));
        let at: Vec<u64> = store.open_owned(0, 2).await.read(0, 100, 32 << 20).await.unwrap().iter().map(|(i, _)| *i).collect();
        // (That one has them in its cache now.)
        let log = S3ExpressStore::new(config(&Wire::new(&bucket, 10))).open_owned(0, 3).await;
        let path = Path::from(format!("logs/log0/{:020}", at[40]));
        bucket.head(&path).await.unwrap();
        if damaged {
            bucket.put(&path, "not a batch".into()).await.unwrap();
        } else {
            bucket.delete(&path).await.unwrap();
        }
        let read = async |from: u64, max: usize| log.read(from, max, 32 << 20).await.map(|all| all.iter().map(|(i, _)| *i).collect::<Vec<_>>());
        assert_eq!(read(0, 40).await.unwrap(), at[..40]);
        for (from, max) in [(0, 41), (0, 100), (at[40], 10)] {
            let e = read(from, max).await.unwrap_err();
            println!("{e:#}");
        }
        assert_eq!(read(at[41], 5).await.unwrap(), at[41..46]);
    }
}

/// The bucket doesn't answer for some logs, and they've taken all the room there is. Another one is read
/// all the same, an object at a time.
#[tokio::test(start_paused = true)]
async fn reads_that_hang_hold_up_no_other_log() {
    let bucket = Arc::new(InMemory::new());
    left_behind(&bucket, 20, 100).await;
    let wire = Wire::new(&bucket, 10);
    let store = S3ExpressStore::new(config(&wire));
    let logs = futures::future::join_all((0..20).map(|l| store.open_owned(l, 2))).await;
    // log10 to log19.
    *wire.hangs.lock() = "log1";
    let hang: Vec<_> = logs[10..].iter().cloned().map(|log| tokio::spawn(async move { read_all(log.as_ref()).await })).collect();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(wire.getting[0].load(Relaxed) >= 256);
    let began = Instant::now();
    assert_eq!(read_all(logs[0].as_ref()).await, entries(0, 100));
    println!("read beside them in {} steps", began.elapsed().as_millis() / 10);
    assert!(began.elapsed() <= Duration::from_millis(1100));
    assert!(hang.iter().all(|h| !h.is_finished()));
}

/// Large objects are read a few at a time.
#[tokio::test(start_paused = true)]
async fn large_objects_are_not_read_all_at_once() {
    let bucket = Arc::new(InMemory::new());
    let first = S3ExpressStore::new(config(&Wire::new(&bucket, 0)));
    let log = first.open_owned(0, 1).await;
    for i in 0..8u8 {
        log.append(vec![vec![i; 3 << 20].into()]).await.unwrap();
    }
    drop(log);
    first.released("log0").await;
    let wire = Wire::new(&bucket, 10);
    let store = S3ExpressStore::new(config(&wire));
    let log = store.open_owned(0, 2).await;
    wire.getting[1].store(0, Relaxed);
    let (mut at, next) = log.bounds();
    let mut got = Vec::new();
    while at < next {
        let b = log.read(at, 4096, 32 << 20).await.unwrap();
        let Some((last, _)) = b.last() else { break };
        at = last + 1;
        got.extend(b.iter().map(|(_, e)| (e[0], e.len())));
    }
    assert_eq!(got, (0..8).map(|i| (i, 3 << 20)).collect::<Vec<_>>());
    println!("{} at once", wire.getting[1].load(Relaxed));
    assert!(wire.getting[1].load(Relaxed) <= 2);
}

/// An object with one entry of eight bytes is as long as a link. Within a larger object it isn't taken
/// for one: whatever is read goes on behind it.
#[tokio::test(start_paused = true)]
async fn an_entry_of_eight_bytes_is_no_link() {
    let short = |n: usize| (0..n).map(|i| format!("{i:08}")).collect::<Vec<_>>();
    let mut within = 0;
    for after in (100..500).step_by(20) {
        let bucket = Arc::new(InMemory::new());
        let running = S3ExpressStore::new(config(&Wire::new(&bucket, 20)));
        let log = running.open_owned(0, 1).await;
        for e in short(40) {
            log.append(vec![e.into()]).await.unwrap();
        }
        // Copied one by one by a node that doesn't get far, and written down in one piece by the owner.
        let next = S3ExpressStore::new(config(&Wire::new(&bucket, 20).dies(Op::Put, "logs/log0", 9)));
        let opens = tokio::spawn(async move { next.open("log0", 2).await });
        tokio::time::sleep(Duration::from_millis(after)).await;
        let n = 40 + log.append(vec![format!("{:08}", 40).into()]).await.is_ok() as usize;
        tokio::time::sleep(Duration::from_secs(2)).await;
        opens.abort();
        std::mem::forget((running, log));
        within += batches(&bucket, "logs/log0").await.windows(2).filter(|w| w[0].0 + w[0].1 > w[1].0 + 1).count();
        let store = S3ExpressStore::new(config(&Wire::new(&bucket, 20)));
        let log = store.open_owned(0, 3).await;
        assert_eq!(read_all(log.as_ref()).await, short(n), "{after} ms");
    }
    assert!(within > 0, "no object lay within another");
}

/// A node that stops hands over all its logs at once, each closed. Opening one takes a handful of steps,
/// however many come together and however many objects each has.
#[tokio::test(start_paused = true)]
async fn logs_that_were_handed_over_open_in_a_few_steps() {
    let bucket = Arc::new(InMemory::new());
    let first = S3ExpressStore::new(config(&Wire::new(&bucket, 0)));
    let mut logs = futures::future::join_all((0..200).map(|l| first.open_owned(l, 1))).await;
    // Handed on a few times, and written to by each owner: links, batches and markers.
    let mut owner = first;
    for lease in 2..5 {
        for (l, log) in logs.iter().enumerate() {
            log.append(vec![entry(l, lease as usize - 2).into()]).await.unwrap();
        }
        drop(logs);
        for l in 0..200 {
            owner.released(&format!("log{l}")).await;
        }
        owner = S3ExpressStore::new(config(&Wire::new(&bucket, 0)));
        logs = futures::future::join_all((0..200).map(|l| owner.open_owned(l, lease))).await;
    }
    drop(logs);
    for l in 0..200 {
        owner.released(&format!("log{l}")).await;
    }
    let wire = Wire::new(&bucket, 5);
    let store = S3ExpressStore::new(config(&wire));
    let began = Instant::now();
    let logs = futures::future::join_all((0..200).map(|l| store.open_owned(l, 9))).await;
    let steps = began.elapsed().as_millis() / 10;
    println!("200 logs open after {steps} steps, {} gets, {} puts, {} lists", wire.made(Op::Get), wire.made(Op::Put), wire.made(Op::List));
    // (A step is there and back. One after the other, and in line with copies, it would be 16.)
    assert!(steps <= 5, "{steps} steps");
    for (l, log) in logs.iter().enumerate() {
        assert_eq!(read_all(log.as_ref()).await, entries(l, 3));
    }
    // One nobody has opened yet, too.
    let began = Instant::now();
    store.open_owned(200, 9).await;
    println!("a new one after {} steps", began.elapsed().as_millis() / 10);
}

/// A dead node's logs move together. Its stream is read once for all of them, and each is open as
/// soon as it has what's its own, before the stream is marked and deleted.
#[tokio::test(start_paused = true)]
async fn a_dead_nodes_logs_open_together() {
    let bucket = Arc::new(InMemory::new());
    left_behind(&bucket, 420, 10).await;
    let wire = Wire::new(&bucket, 20);
    let store = S3ExpressStore::new(config(&wire));
    let began = Instant::now();
    let logs = futures::future::join_all((0..419).map(|l| store.open_owned(l, 2))).await;
    println!("419 of a dead node's 420 logs open after {:?}, {} gets, {} puts", began.elapsed(), wire.made(Op::Get), wire.made(Op::Put));
    assert!(began.elapsed() < Duration::from_secs(6), "{:?}", began.elapsed());
    assert!(wire.made(Op::Get) < 4200 + 419 * 14, "{} gets for 4,200 objects", wire.made(Op::Get));
    assert!(!is_marked(&bucket).await);
    for (l, log) in logs.iter().enumerate() {
        assert_eq!(read_all(log.as_ref()).await, entries(l, 10));
    }
    // What nobody opened is copied later, and only then the stream goes.
    tokio::time::sleep(Duration::from_secs(300)).await;
    assert!(is_marked(&bucket).await);
    assert_eq!(objects(&bucket, "_streams").await, 0);
    let last = Wire::new(&bucket, 20);
    let log = S3ExpressStore::new(config(&last)).open_owned(419, 2).await;
    assert_eq!(read_all(log.as_ref()).await, entries(419, 10));
}

/// Two nodes share a dead one's logs. While one still reads the stream the other is through with its
/// own, copies the rest, marks the stream and deletes it.
#[tokio::test(start_paused = true)]
async fn a_stream_goes_while_another_node_reads_it() {
    for after in (0..1200).step_by(40) {
        let bucket = Arc::new(InMemory::new());
        left_behind(&bucket, 6, 40).await;
        let (one, two) = (Wire::new(&bucket, 20), Wire::new(&bucket, 20));
        let (one, two) = (S3ExpressStore::new(config(&one)), S3ExpressStore::new(config(&two)));
        let mine = futures::future::join_all((0..3).map(|l| one.open_owned(l, 2))).await;
        // From two minutes on it's about to finish the stream.
        tokio::time::sleep(Duration::from_millis(119_000 + after)).await;
        let theirs = futures::future::join_all((3..6).map(|l| two.open_owned(l, 2))).await;
        for (l, log) in mine.iter().chain(&theirs).enumerate() {
            assert_eq!(read_all(log.as_ref()).await, entries(l, 40), "log{l}, {after} ms");
        }
    }
}

/// What's read for all logs at once has a limit in bytes. Those with the most are read again later.
#[tokio::test(start_paused = true)]
async fn a_stream_that_is_too_large_to_keep_is_read_in_parts() {
    let bucket = Arc::new(InMemory::new());
    let dead = Wire::new(&bucket, 0);
    let store = S3ExpressStore::new(config(&dead));
    let mut logs = Vec::new();
    for l in 0..20 {
        let log = store.open_owned(l, 1).await;
        for i in 0..if l % 4 == 0 { 100 } else { 3 } {
            log.append(vec![entry(l, i).into()]).await.unwrap();
        }
        logs.push(log);
    }
    dead.kill();
    std::mem::forget((store, logs));
    let wire = Wire::new(&bucket, 20);
    let mut c = config(&wire);
    // Half of that is kept: not even one of the large ones fits in.
    c.group.as_mut().unwrap().max_staged_bytes = 12_000;
    let store = S3ExpressStore::new(c);
    let logs = futures::future::join_all((0..20).map(|l| store.open_owned(l, 2))).await;
    println!("{} gets for 545 objects", wire.made(Op::Get));
    assert!(wire.made(Op::Get) > 545 + 500, "nothing was read again");
    for (l, log) in logs.iter().enumerate() {
        assert_eq!(read_all(log.as_ref()).await, entries(l, if l % 4 == 0 { 100 } else { 3 }));
    }
}

/// The log's owner still runs, and writes down and deletes what it had in the stream while the next
/// one reads that. Whenever that happens, no entry is lost.
#[tokio::test(start_paused = true)]
async fn an_owner_that_still_runs_flushes_beside_a_takeover() {
    for most in [usize::MAX, 0] {
        for after in (0..600).step_by(15) {
            let bucket = Arc::new(InMemory::new());
            let first = Wire::new(&bucket, 20);
            let running = S3ExpressStore::new(config(&first));
            let log = running.open_owned(0, 1).await;
            for i in 0..100 {
                log.append(vec![entry(0, i).into()]).await.unwrap();
            }
            let wire = Wire::new(&bucket, 20);
            let mut c = config(&wire);
            c.group.as_mut().unwrap().max_staged_bytes = most;
            let next = S3ExpressStore::new(c);
            let opens = tokio::spawn(async move { next.open_owned(0, 2).await });
            tokio::time::sleep(Duration::from_millis(after)).await;
            drop(log);
            running.released("log0").await;
            let log = opens.await.unwrap();
            let at = format!("at most {most} kept, flushed after {after} ms");
            assert_eq!(read_all(log.as_ref()).await, entries(0, 100), "{at}");
            // A read goes by the last object that starts before it: that one has to reach the next.
            let all = batches(&bucket, "logs/log0").await;
            for w in all.windows(2) {
                assert!(w[0].0 + w[0].1.max(1) >= w[1].0, "{at}: nothing says what's between {:?} and {:?}", w[0], w[1]);
            }
        }
    }
}

/// The same, and the next one dies while it copies: some of the copies lie within what the owner
/// wrote down, or across the end of a piece of it. The one after that has every entry, wherever it
/// starts to read, and so has the next, after a merge or a cut.
#[tokio::test(start_paused = true)]
async fn copies_that_were_cut_off_hide_nothing() {
    let (mut within, mut across) = (0, 0);
    // The owner writes it down in one piece, or in pieces of five entries: each record has two.
    for (piece, after, copies) in [1 << 20, 230].into_iter().flat_map(|p| (100..500).step_by(20).flat_map(move |after| [2, 9].map(|n| (p, after, n)))) {
        let bucket = Arc::new(InMemory::new());
        let running = S3ExpressStore::new(ExpressConfig { segment_bytes: piece, ..config(&Wire::new(&bucket, 20)) });
        let log = running.open_owned(0, 1).await;
        for i in 0..40 {
            log.append(vec![entry(0, 2 * i).into(), entry(0, 2 * i + 1).into()]).await.unwrap();
        }
        let second = Wire::new(&bucket, 20).dies(Op::Put, "logs/log0", copies);
        let next = S3ExpressStore::new(config(&second));
        let opens = tokio::spawn(async move { next.open("log0", 2).await });
        tokio::time::sleep(Duration::from_millis(after)).await;
        // Its stream is fenced by now: it writes the log down, and goes on with another stream.
        let n = 80 + log.append(vec![entry(0, 80).into()]).await.is_ok() as usize;
        tokio::time::sleep(Duration::from_secs(2)).await;
        opens.abort();
        std::mem::forget((running, log));
        let all = batches(&bucket, "logs/log0").await;
        for w in all.windows(2) {
            let (end, next) = (w[0].0 + w[0].1.max(1), w[1].0 + w[1].1.max(1));
            within += (end > next) as usize;
            across += (w[1].0 < end && end < next) as usize;
        }
        let at = format!("pieces of {piece}, {after} ms, {copies} copies: {all:?}");
        let store = S3ExpressStore::new(ExpressConfig { compact_after: Duration::ZERO, ..config(&Wire::new(&bucket, 20)) });
        for (lease, step) in (3..).zip(["open", "merge", "cut", "last"]) {
            let log = store.open_log("log0", lease).await.unwrap();
            let (first, end) = log.bounds();
            let all = read_all(log.as_ref()).await;
            assert!(all == entries(0, n)[n - all.len()..] && all.len() + 8 >= n, "{step}, {at}: {all:?}");
            assert!(step == "last" || all.len() == n, "{step}, {at}: {all:?}");
            // From everywhere what's there from there on.
            let mut rest = Vec::new();
            for i in (first..end).rev() {
                let here = log.read(i, 1, 1 << 20).await.unwrap();
                rest.extend(here.iter().filter(|(k, _)| *k == i).map(|(_, e)| String::from_utf8(e.to_vec()).unwrap()));
            }
            rest.reverse();
            assert_eq!(rest, all, "{step}, {at}");
            match step {
                "merge" => while log.compact().await.unwrap() {},
                "cut" => assert!(log.truncate_prefix(first + 9).await.unwrap() <= first + 9),
                _ => {}
            }
            drop(log);
            store.released("log0").await;
        }
    }
    println!("{within} copies within another object, {across} across its end");
    assert!(within > 0 && across > 0, "it never came to that");
}

/// A log's link to a stream lands without its owner hearing of it. When that one tries again, on
/// another stream by now, the next owner has to find that one.
#[tokio::test(start_paused = true)]
async fn a_link_that_landed_unheard_does_not_stand_for_the_next() {
    let bucket = Arc::new(InMemory::new());
    let wire = Wire::new(&bucket, 20);
    let running = S3ExpressStore::new(config(&wire));
    let logs = [running.open_owned(0, 1).await, running.open_owned(1, 1).await, running.open_owned(2, 1).await];
    logs[1].append(vec![entry(1, 0).into()]).await.unwrap();
    *wire.unheard.lock() = format!("logs/log0/{:020}", 1);
    logs[0].append(vec![entry(0, 0).into()]).await.unwrap_err();
    // Another node takes log1, and with that fences the stream. Its writer learns that with log2.
    let next = S3ExpressStore::new(config(&Wire::new(&bucket, 20)));
    assert_eq!(read_all(next.open_owned(1, 2).await.as_ref()).await, entries(1, 1));
    logs[2].append(vec![entry(2, 0).into()]).await.unwrap();
    logs[0].append(vec![entry(0, 0).into()]).await.unwrap();
    wire.kill();
    std::mem::forget((running, logs));
    assert_eq!(read_all(next.open_owned(0, 2).await.as_ref()).await, entries(0, 1));
}

/// A flush breaks off, and what it had written is merged before it goes on. It goes on from there: an
/// index is never written twice. Whoever takes over has every entry.
#[tokio::test(start_paused = true)]
async fn a_flush_that_broke_off_goes_on_where_it_was() {
    let bucket = Arc::new(InMemory::new());
    let wire = Wire::new(&bucket, 20);
    // Pieces of five entries, records of three.
    let mut c = ExpressConfig { segment_bytes: 230, compact_after: Duration::ZERO, compact_min_batches: 2, ..config(&wire) };
    c.group.as_mut().unwrap().flush_bytes = 700;
    let running = S3ExpressStore::new(c);
    let log = running.open_owned(0, 1).await;
    *wire.refused.lock() = format!("logs/log0/{:020}", 17);
    for i in 0..10 {
        log.append((0..3).map(|k| entry(0, 3 * i + k).into()).collect()).await.unwrap();
    }
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(wire.refused.lock().is_empty() && wire.made(Op::Delete) > 0, "it never came to that");
    let mut puts: Vec<String> = wire.puts.lock().iter().filter(|p| p.contains("log0/0")).cloned().collect();
    puts.sort();
    let n = puts.len();
    puts.dedup();
    assert_eq!(puts.len(), n, "{:?}", wire.puts.lock());
    wire.kill();
    std::mem::forget((running, log));
    let log = S3ExpressStore::new(config(&Wire::new(&bucket, 20))).open_owned(0, 2).await;
    assert_eq!(read_all(log.as_ref()).await, entries(0, 30));
}

/// The last object isn't always the one that goes furthest. The next owner's entries come after both.
#[tokio::test(start_paused = true)]
async fn a_log_ends_where_its_furthest_object_does() {
    let bucket = Arc::new(InMemory::new());
    left_behind(&bucket, 1, 12).await;
    let objects: Vec<_> = bucket.list(None).map(|m| m.unwrap().location).collect().await;
    let link = bucket.get(objects.iter().find(|p| p.as_ref() == format!("logs/log0/{:020}", 1)).unwrap()).await.unwrap().bytes().await.unwrap();
    // The owner wrote down all twelve, and emptied the stream. A copy of two of them was there.
    for p in objects.iter().filter(|p| p.as_ref().contains("_streams")) {
        bucket.delete(p).await.unwrap();
    }
    put_batch(&bucket, &link[..20], 2, &entries(0, 12)).await;
    put_batch(&bucket, &link[..20], 6, &entries(0, 12)[4..6]).await;
    let store = S3ExpressStore::new(config(&Wire::new(&bucket, 20)));
    let log = store.open_owned(0, 2).await;
    assert_eq!(log.append(vec![entry(0, 12).into()]).await.unwrap(), 16, "after its claim and its link");
    assert_eq!(read_all(log.as_ref()).await, entries(0, 13));
}

/// An older build could claim a log in the middle of an object whose last entries were never
/// confirmed. They aren't read, and what the claim's owner has there is.
#[tokio::test(start_paused = true)]
async fn a_claim_within_an_object_ends_it() {
    let bucket = Arc::new(InMemory::new());
    left_behind(&bucket, 1, 0).await;
    let one = bucket.get(&format!("logs/log0/{:020}", 0).into()).await.unwrap().bytes().await.unwrap()[..20].to_vec();
    // Magic, epoch and writer.
    let mut other = one.clone();
    other[4..12].copy_from_slice(&(2u64 << 16).to_be_bytes());
    other[12] ^= 1;
    put_batch(&bucket, &one, 1, &entries(0, 12)).await;
    put_batch(&bucket, &other, 9, &[]).await;
    put_batch(&bucket, &other, 10, &entries(1, 5)).await;
    let there = [&entries(0, 12)[..8], &entries(1, 5)].concat();
    let store = S3ExpressStore::new(ExpressConfig { compact_after: Duration::ZERO, ..config(&Wire::new(&bucket, 20)) });
    for lease in [3, 4] {
        let log = store.open_log("log0", lease).await.unwrap();
        assert_eq!(read_all(log.as_ref()).await, there);
        let few = log.read(5, 6, 1 << 20).await.unwrap();
        assert_eq!(few.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [5, 6, 7, 8, 10, 11]);
        while log.compact().await.unwrap() {}
        drop(log);
        store.released("log0").await;
    }
}

/// An object of the stream that can't be read may hold anybody's entries. Only logs that came to
/// the stream after it are known to be whole: they open, and the others wait until it can be read.
#[tokio::test(start_paused = true)]
async fn a_log_that_may_miss_entries_does_not_open() {
    let bucket = Arc::new(InMemory::new());
    let dead = Wire::new(&bucket, 0);
    let store = S3ExpressStore::new(config(&dead));
    let early = store.open_owned(0, 1).await;
    for i in 0..5 {
        early.append(vec![entry(0, i).into()]).await.unwrap();
    }
    let late = store.open_owned(1, 1).await;
    late.append(vec![entry(1, 0).into()]).await.unwrap();
    dead.kill();
    std::mem::forget((store, early, late));
    let wire = Wire::new(&bucket, 20);
    *wire.broken.lock() = "/00000000000000000003".into();
    let store = S3ExpressStore::new(config(&wire));
    assert_eq!(read_all(store.open_owned(1, 2).await.as_ref()).await, entries(1, 1));
    for _ in 0..5 {
        let e = store.open("log0", 2).await.err().expect("it isn't whole");
        assert!(format!("{e:#}").contains("can't be read"), "{e:#}");
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
    tokio::time::sleep(Duration::from_secs(300)).await;
    assert!(!is_marked(&bucket).await, "somebody still needs it");
    wire.broken.lock().clear();
    assert_eq!(read_all(store.open_owned(0, 2).await.as_ref()).await, entries(0, 5));
}

/// The new owner of a dead node's logs dies too, at every kind of request it makes. The next one
/// has every entry, and what was left of the stream goes in the end, whoever opens what.
#[tokio::test(start_paused = true)]
async fn a_new_owner_that_dies_too_loses_nothing() {
    let deaths = [
        // Fencing and reading the stream.
        (Op::Put, "_streams", 0),
        (Op::Get, "_streams", 0),
        (Op::Get, "_streams", 90),
        // Copying each log's own, and claiming it.
        (Op::Put, "logs/log", 3),
        (Op::Put, "logs/log", 9),
        (Op::Put, "logs/log", 15),
        (Op::Put, "epoch", 0),
        (Op::Put, "epoch", 5),
        // In the background: the rest, the mark, the deletes.
        (Op::Put, "log9", 0),
        (Op::Put, "drained", 0),
        (Op::Delete, "_streams", 0),
        (Op::Delete, "_streams", 50),
    ];
    for (op, key, after) in deaths {
        let at = format!("death at {op:?} {key} {after}");
        let bucket = Arc::new(InMemory::new());
        left_behind(&bucket, 10, 12).await;
        let second = Wire::new(&bucket, 20).dies(op, key, after);
        let work = async {
            let store = S3ExpressStore::new(config(&second));
            let logs = futures::future::join_all((0..9).map(|l| store.open_owned(l, 2))).await;
            tokio::time::sleep(Duration::from_secs(300)).await;
            drop(logs);
        };
        tokio::select! {
            _ = second.died() => {}
            _ = work => panic!("{at}: it never came to that"),
        }
        let third = Wire::new(&bucket, 20);
        let store = S3ExpressStore::new(config(&third));
        // Not the last one: nobody needs that.
        for l in 0..9 {
            assert_eq!(read_all(store.open_owned(l, 3).await.as_ref()).await, entries(l, 12), "{at}");
        }
        if key == "drained" {
            // Nobody needs the stream any more. It could still be somebody's work the first time it's
            // seen.
            tokio::time::sleep(Duration::from_secs(5400)).await;
            assert!(!is_marked(&bucket).await);
        }
        tokio::time::sleep(Duration::from_secs(3 * 3600)).await;
        assert!(is_marked(&bucket).await, "{at}");
        assert_eq!(objects(&bucket, "_streams").await, 0, "{at}");
        assert_eq!(read_all(store.open_owned(9, 3).await.as_ref()).await, entries(9, 12), "{at}");
    }
}

/// A node of which one kind of request takes long: reads of a log's `epoch`, or lists once it has written
/// something.
#[derive(Clone, Debug)]
struct Late(Wire, Op, Arc<watch::Sender<bool>>);

impl Late {
    async fn waits(&self) {
        let _ = self.2.subscribe().wait_for(|go| *go).await;
    }
}

impl std::fmt::Display for Late {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("late")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Late {
    async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult> {
        self.0.put_opts(location, payload, opts).await
    }
    async fn put_multipart_opts(&self, _: &Path, _: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        unimplemented!()
    }
    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        if self.1 == Op::Get && location.as_ref().ends_with("/epoch") {
            self.waits().await;
        }
        self.0.get_opts(location, options).await
    }
    fn delete_stream(&self, locations: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        self.0.delete_stream(locations)
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let (me, prefix) = (self.clone(), prefix.cloned());
        let listed = async move {
            if me.1 == Op::List && me.0.made(Op::Put) > 0 {
                me.waits().await;
            }
            me.0.list(prefix.as_ref())
        };
        futures::stream::once(listed).flatten().boxed()
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.0.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, _: &Path, _: &Path, _: CopyOptions) -> Result<()> {
        unimplemented!()
    }
}

/// The last owner writes to its log and cuts it just when the next one opens it, and the next one hears of
/// the start long after the list: it looks again.
#[tokio::test(start_paused = true)]
async fn a_start_that_is_read_late_has_the_log_looked_at_again() {
    let bucket = Arc::new(InMemory::new());
    let mut c = config(&Wire::new(&bucket, 20));
    c.group.as_mut().unwrap().flush_bytes = 300;
    let running = S3ExpressStore::new(c);
    let log = running.open_owned(0, 1).await;

    let go = Arc::new(watch::channel(false).0);
    let mut c = config(&Wire::new(&bucket, 20));
    c.store = Arc::new(Late(Wire::new(&bucket, 20), Op::Get, go.clone()));
    let next = S3ExpressStore::new(c);
    let opens = tokio::spawn(async move { next.open("log0", 2).await });
    tokio::time::sleep(Duration::from_secs(1)).await;

    let all: Vec<String> = (0..20).map(|i| entry(0, i)).collect();
    let first = log.append(all[..5].iter().map(|e| e.clone().into()).collect()).await.expect("confirmed");
    log.truncate_prefix(first + 4).await.unwrap();
    log.append(all[5..].iter().map(|e| e.clone().into()).collect()).await.expect("confirmed");
    tokio::time::sleep(Duration::from_secs(2)).await;
    go.send_replace(true);
    let log2 = opens.await.unwrap().expect("opens");
    let has = read_all(log2.as_ref()).await;
    assert_eq!(has, all[4..]);
}

/// A node has claimed a log and is slow to look at it again. Meanwhile the next owner has it, writes and
/// merges: the slow one tidies up nothing of that.
#[tokio::test(start_paused = true)]
async fn an_owner_that_was_replaced_while_it_opened_leaves_the_log_alone() {
    let bucket = Arc::new(InMemory::new());
    let first = S3ExpressStore::new(config(&Wire::new(&bucket, 20)));
    let log = first.open_owned(0, 1).await;
    let all = entries(0, 9);
    for e in &all[..6] {
        log.append(vec![e.clone().into()]).await.expect("confirmed");
    }
    drop(log);
    first.released("log0").await;

    let go = Arc::new(watch::channel(false).0);
    let mut c = config(&Wire::new(&bucket, 20));
    c.store = Arc::new(Late(Wire::new(&bucket, 20), Op::List, go.clone()));
    let slow = S3ExpressStore::new(c);
    let opens = tokio::spawn(async move { slow.open("log0", 2).await.map(|_| ()) });
    tokio::time::sleep(Duration::from_secs(1)).await;

    let wire = Wire::new(&bucket, 20);
    let next = S3ExpressStore::new(ExpressConfig { compact_min_batches: 2, ..config(&wire) });
    let log = next.open_log("log0", 3).await.unwrap();
    // These are in the node's stream only: the log has a link to it.
    for e in &all[6..] {
        log.append(vec![e.clone().into()]).await.expect("confirmed");
    }
    while log.compact().await.unwrap() {}
    go.send_replace(true);
    let _ = opens.await.unwrap();
    wire.kill();
    let last = S3ExpressStore::new(config(&Wire::new(&bucket, 20)));
    assert_eq!(read_all(last.open_owned(0, 4).await.as_ref()).await, all);
}
