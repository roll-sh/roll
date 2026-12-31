//! How much a publish may take while it's read and until it's stored.

mod wire;

use mq_core::log::{Log, LogStore, MemStore};
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use wire::*;

const MIB: usize = 1 << 20;

fn zeros(n: usize) -> Vec<u8> {
    zstd::encode_all(std::io::repeat(0).take(n as u64), 3).unwrap()
}


#[tokio::test]
async fn a_batch_is_measured_by_what_is_stored_of_it() {
    let (mut w, _) = Wire::start(MemStore::new()).await;
    // Each message has the filter with it.
    let filter = "f".repeat(30_000);
    let of = |n: u16| batch(4, n, n as usize * 4, &zeros(n as usize * 4));
    w.send(PUBLISH, 2, &publish(Some(&filter), &[of(100), of(3000), of(100)])).await;
    assert_eq!(w.outcome(3).await, [(1, true), (2, false), (3, true)]);
    // And small numbers in an array become large ones.
    w.send(PUBLISH, 1, &publish(None, &[growing(1), growing(12), growing(1)])).await;
    assert_eq!(w.outcome(3).await, [(1, true), (2, false), (3, true)]);
}

/// `n` messages of 1 MiB that take about 10 each in the form in which they're stored.
fn growing(n: usize) -> Vec<u8> {
    let count = MIB as u32;
    let array = [&[0xf0][..], &(count + 5).to_be_bytes(), &count.to_be_bytes(), &[0x55], &vec![1; MIB]].concat();
    let map = [&2u32.to_be_bytes()[..], &[0xa1, 1, b'a'], &array].concat();
    let msg = [&[0, 0x53, 0x74, 0xd1][..], &(map.len() as u32).to_be_bytes(), &map].concat();
    let plain = [&(msg.len() as u32).to_be_bytes()[..], &msg].concat().repeat(n);
    batch(4, n as u16, plain.len(), &zstd::encode_all(&plain[..], 3).unwrap())
}

#[tokio::test]
async fn a_batch_that_becomes_more_than_was_thought_waits_for_room() {
    let logs = Arc::new(Stuck(MemStore::new(), watch::channel(false).0));
    let (mut w, _) = Wire::start(logs.clone()).await;
    logs.1.send_replace(true);
    // Each fits by itself, and the two together don't.
    w.send(PUBLISH, 1, &publish(None, &[growing(4), growing(3)])).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    logs.1.send_replace(false);
    assert_eq!(w.outcome(2).await, [(1, true), (2, true)]);
}

/// `n` messages of `mib` MiB each.
fn large(n: usize, mib: usize) -> Vec<u8> {
    let plain = [&((mib * MIB) as u32).to_be_bytes()[..], &vec![0; mib * MIB]].concat().repeat(n);
    batch(4, n as u16, plain.len(), &zstd::encode_all(&plain[..], 3).unwrap())
}

#[tokio::test]
async fn a_message_in_a_batch_is_no_larger_than_any_other_may_be() {
    let (mut w, _) = Wire::start(MemStore::new()).await;
    w.send(PUBLISH, 1, &publish(None, &[large(1, 15), large(1, 17), large(1, 1)])).await;
    assert_eq!(w.outcome(3).await, [(1, true), (2, false), (3, true)]);
}

#[tokio::test]
async fn a_batch_asks_for_no_large_window() {
    let (mut w, _) = Wire::start(MemStore::new()).await;
    let of = |window: u32| {
        let plain = [0, 0, 0, 2, b'h', b'i'];
        let mut e = zstd::stream::Encoder::new(Vec::new(), 3).unwrap();
        e.window_log(window).unwrap();
        std::io::Write::write_all(&mut e, &plain).unwrap();
        batch(4, 1, plain.len(), &e.finish().unwrap())
    };
    w.send(PUBLISH, 1, &publish(None, &[of(23), of(25), of(26)])).await;
    assert_eq!(w.outcome(3).await, [(1, true), (2, true), (3, false)]);
}

#[tokio::test]
async fn a_frame_unpacks_to_so_much_in_all() {
    let (mut w, _) = Wire::start(MemStore::new()).await;
    let one = batch(4, 0, 30 * MIB, &zeros(30 * MIB));
    w.send(PUBLISH, 1, &publish(None, &vec![one; 3])).await;
    assert_eq!(w.outcome(3).await, [(1, true), (2, true), (3, false)]);
}

/// Logs that take nothing while it's `true`.
struct Stuck(Arc<MemStore>, watch::Sender<bool>);
struct StuckLog(Arc<dyn Log>, watch::Receiver<bool>);

#[async_trait::async_trait]
impl LogStore for Stuck {
    async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
        Ok(Arc::new(StuckLog(self.0.open(key, epoch).await?, self.1.subscribe())))
    }
    fn describe(&self) -> String {
        "stuck".into()
    }
}

#[async_trait::async_trait]
impl Log for StuckLog {
    async fn append(&self, entries: Vec<bytes::Bytes>) -> anyhow::Result<u64> {
        let _ = self.1.clone().wait_for(|stuck| !*stuck).await;
        self.0.append(entries).await
    }
    async fn read(&self, from: u64, max: usize, max_bytes: usize) -> anyhow::Result<Vec<(u64, bytes::Bytes)>> {
        self.0.read(from, max, max_bytes).await
    }
    fn bounds(&self) -> (u64, u64) {
        self.0.bounds()
    }
    async fn truncate_prefix(&self, before: u64) -> anyhow::Result<u64> {
        self.0.truncate_prefix(before).await
    }
    fn bytes(&self) -> u64 {
        self.0.bytes()
    }
    async fn destroy(&self) -> anyhow::Result<()> {
        self.0.destroy().await
    }
}

/// A publish of two messages, `mib` MiB together, and a question after it.
async fn publish_and_ask(w: &mut Wire, mib: usize) {
    w.send(PUBLISH, 1, &publish(None, &[large(2, mib / 2)])).await;
    w.send(QUERY_OFFSET, 1, &[&1u32.to_be_bytes()[..], &string("r"), &string("s")].concat()).await;
}

/// The same, and whether the question is answered within so many seconds. (Unpacking takes a slow machine a while.)
async fn goes_on(w: &mut Wire, mib: usize, seconds: u64) -> bool {
    publish_and_ask(w, mib).await;
    tokio::time::timeout(Duration::from_secs(seconds), w.next()).await.is_ok()
}

async fn confirmed(w: &mut Wire, n: usize) {
    let mut got = 0;
    while got < n {
        got += (tokio::time::timeout(Duration::from_secs(20), w.next()).await.expect("nothing is confirmed").0 == CONFIRM) as usize;
    }
}

#[tokio::test]
async fn no_more_is_read_until_what_was_is_stored() {
    let logs = Arc::new(Stuck(MemStore::new(), watch::channel(false).0));
    let (mut a, port) = Wire::start(logs.clone()).await;
    let (mut b, mut c, mut d) = (Wire::to(port).await, Wire::to(port).await, Wire::to(port).await);
    logs.1.send_replace(true);
    // A connection's share: the second one waits.
    assert!(goes_on(&mut a, 30, 20).await);
    assert!(!goes_on(&mut a, 30, 3).await);
    // The vhost's: so does the fourth connection.
    assert!(goes_on(&mut b, 30, 20).await && goes_on(&mut c, 26, 20).await);
    assert!(!goes_on(&mut d, 30, 3).await);
    logs.1.send_replace(false);
    confirmed(&mut a, 2).await;
    confirmed(&mut b, 1).await;
    confirmed(&mut c, 1).await;
    confirmed(&mut d, 1).await;
}

/// A client whose publish waits longer than three heartbeats is still there afterwards.
#[tokio::test]
async fn who_waits_for_room_is_not_silent() {
    let logs = Arc::new(Stuck(MemStore::new(), watch::channel(false).0));
    let (first, port) = Wire::start_with(logs.clone(), 1).await;
    let mut all = vec![first];
    while all.len() < 4 {
        all.push(Wire::to(port).await);
    }
    logs.1.send_replace(true);
    for w in &mut all {
        publish_and_ask(w, 30).await;
        publish_and_ask(w, 30).await;
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    logs.1.send_replace(false);
    for w in &mut all {
        let (mut stored, mut answered) = (0, 0);
        while stored < 2 || answered < 2 {
            match tokio::time::timeout(Duration::from_secs(20), w.next()).await.expect("no answer").0 {
                CONFIRM => stored += 1,
                k if k == QUERY_OFFSET | 0x8000 => answered += 1,
                _ => {}
            }
        }
    }
}
