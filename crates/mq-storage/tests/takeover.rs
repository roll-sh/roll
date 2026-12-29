//! A node dies without a goodbye and others take its logs over: how long until each is open when
//! every request takes time, and what is left when the new owner dies too, at any point.
//!
//! Time is tokio's paused clock, so the numbers are requests waited for, not this machine.

use futures::StreamExt;
use futures::stream::BoxStream;
use mq_core::log::{Log, LogStore};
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
    /// Reading a stream's object of this name fails.
    broken: Arc<Mutex<String>>,
    /// Puts, gets, deletes (a bulk delete is one) and lists.
    made: Arc<[AtomicUsize; 4]>,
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
            broken: Arc::default(),
            made: Arc::default(),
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
        self.request(Op::Put, location.as_ref()).await;
        let r = self.bucket.put_opts(location, payload, opts).await;
        self.back().await;
        r
    }
    async fn put_multipart_opts(&self, _: &Path, _: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        unimplemented!()
    }
    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.request(Op::Get, location.as_ref()).await;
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
/// one reads that. Whenever that happens, that one has every entry.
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
async fn a_new_owner_that_dies_too() {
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
