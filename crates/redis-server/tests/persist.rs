//! Durability on object storage: log shipping, restore, crash recovery.

use bytes::Bytes;
use redis_engine::{Client, Config, Reply};
use redis_server::Database;
use redis_server::persist::{self, Objects, Shipper, ShipperConfig, Until};
use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

fn objects(name: &str) -> Objects {
    persist::test_objects(name)
}

fn cfg() -> ShipperConfig {
    // Long intervals: the tests flush explicitly.
    ShipperConfig { flush_interval: Duration::from_secs(3600), manifest_interval: Duration::from_secs(3600), ..Default::default() }
}

fn run(db: &Database, c: &mut Client, line: &str) -> Reply {
    let args: Vec<Bytes> = line.split(' ').map(|s| Bytes::copy_from_slice(s.as_bytes())).collect();
    db.engine(0).call(c, &args).unwrap_reply()
}

/// Polls `f` until it has waited more than `n` times, then drops it, as the request of a client
/// that hung up is. True: it ended before that.
async fn cut_off<F: Future>(f: F, n: usize) -> bool {
    let mut f = std::pin::pin!(f);
    let mut left = n;
    std::future::poll_fn(|cx| match f.as_mut().poll(cx) {
        Poll::Ready(_) => Poll::Ready(true),
        Poll::Pending if left == 0 => Poll::Ready(false),
        Poll::Pending => {
            left -= 1;
            Poll::Pending
        }
    })
    .await
}

/// Polls `f` until it has waited `n` times. True: it ended before that.
async fn waits<F: Future>(mut f: std::pin::Pin<&mut F>, n: usize) -> bool {
    let mut left = n;
    std::future::poll_fn(|cx| match f.as_mut().poll(cx) {
        Poll::Ready(_) => Poll::Ready(true),
        Poll::Pending if left == 0 => Poll::Ready(false),
        Poll::Pending => {
            left -= 1;
            Poll::Pending
        }
    })
    .await
}

/// What storage holds of `id`: the keys it lacks, or why it can't be loaded.
async fn lacks(o: &Objects, id: &str, keys: &[&str]) -> Option<String> {
    let back = Database::new(id, Config::default(), 1);
    if let Err(e) = persist::restore_at(o, id, &back, Until::LATEST, None).await {
        return Some(format!("{id} can't be loaded: {e}"));
    }
    let mut c = Client::new(1);
    let gone: Vec<_> = keys.iter().filter(|k| run(&back, &mut c, &format!("EXISTS {k}")) != Reply::Int(1)).collect();
    (!gone.is_empty()).then(|| format!("{id} lost {gone:?}"))
}

/// One flush carries the writes of every database on the node, and requests call it (a branch, an
/// unload). A client that hangs up during one takes nothing with it, wherever the flush was: here
/// it writes a segment, finds its log fenced, names a new log in every manifest and writes again.
#[tokio::test]
async fn a_flush_cut_off_anywhere_loses_nothing() {
    let ids = ["a", "b", "c", "d", "e"];
    let mut lost = Vec::new();
    for n in 0.. {
        let o = objects("cut-flush");
        let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
        let dbs = ids.map(|id| Database::new(id, Config::default(), 1));
        let mut c = Client::new(1);
        for db in &dbs {
            shipper.attach(db, Default::default()).await.unwrap();
        }
        persist::fence_log(&o, &shipper.log(), shipper.last_seq()).await.unwrap();
        // Enough to be compressed on a thread of its own.
        run(&dbs[0], &mut c, &format!("SET big {}", "x".repeat(100 << 10)));
        for db in &dbs {
            run(db, &mut c, "SET before 1");
        }
        let ended = cut_off(shipper.flush(), n).await;
        // What was on its way to storage arrives.
        tokio::time::sleep(Duration::from_millis(50)).await;
        for db in &dbs {
            run(db, &mut c, "SET after 1");
        }
        shipper.flush().await.unwrap();
        for db in &dbs {
            let told = shipper.durable(&db.id).map(|d| *d.borrow());
            if told != Some(db.stream_offset()) {
                lost.push(format!("cut at wait {n}: {} is no longer stored", db.id));
            }
            // Everything a client was told is stored.
            if let Some(what) = lacks(&o, &db.id, &["before", "after"]).await {
                lost.push(format!("cut at wait {n}: {what}"));
            }
        }
        if ended {
            break;
        }
    }
    assert!(lost.is_empty(), "\n{}", lost.join("\n"));
}

/// A manifest write whose caller went away is still this node's own: the next one doesn't take it
/// for another node's and drop the database.
#[tokio::test]
async fn a_manifest_write_cut_off_anywhere_keeps_the_database() {
    let mut lost = Vec::new();
    for n in 0.. {
        let o = objects("cut-manifest");
        let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
        let db = Database::new("a", Config::default(), 1);
        shipper.attach(&db, Default::default()).await.unwrap();
        let mut c = Client::new(1);
        run(&db, &mut c, "SET before 1");
        shipper.flush().await.unwrap();
        let ended = cut_off(shipper.write_manifests(true), n).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        run(&db, &mut c, "SET between 1");
        shipper.flush().await.unwrap();
        shipper.write_manifests(true).await.unwrap();
        run(&db, &mut c, "SET after 1");
        shipper.flush().await.unwrap();
        if shipper.durable("a").is_none() {
            lost.push(format!("cut at wait {n}: taken for another node's"));
        }
        if let Some(what) = lacks(&o, "a", &["before", "between", "after"]).await {
            lost.push(format!("cut at wait {n}: {what}"));
        }
        if ended {
            break;
        }
    }
    assert!(lost.is_empty(), "\n{}", lost.join("\n"));
}

/// A manifest written while a segment is on its way (a branch, a snapshot) doesn't say it covers
/// that segment: after a crash the next owner still looks for it.
#[tokio::test]
async fn a_manifest_written_during_a_flush_hides_no_segment() {
    let mut lost = Vec::new();
    for n in 0..8 {
        let o = objects("during-flush");
        let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
        let db = Database::new("a", Config::default(), 1);
        shipper.attach(&db, Default::default()).await.unwrap();
        let mut c = Client::new(1);
        run(&db, &mut c, "SET k 1");
        {
            let mut flush = std::pin::pin!(shipper.flush());
            if !cut_off(flush.as_mut(), n).await {
                shipper.write_manifests(true).await.unwrap();
                flush.await.unwrap();
            }
        }
        assert_eq!(*shipper.durable("a").unwrap().borrow(), db.stream_offset(), "clients are told it's stored");
        // The node dies here, before it writes another manifest.
        if let Some(what) = lacks(&o, "a", &["k"]).await {
            lost.push(format!("written at wait {n} of the flush: {what}"));
        }
    }
    assert!(lost.is_empty(), "\n{}", lost.join("\n"));
}

/// A flush that fails or panics halfway (here: in the hook for a database taken over) puts what it
/// took back, says nothing is stored that isn't, and leaves the next flush free to go.
#[tokio::test]
async fn a_flush_that_panics_puts_the_writes_back() {
    let o = objects("panic-flush");
    let old = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
    old.on_fenced(|id| panic!("{id} was taken over"));
    let (a, b) = (Database::new("a", Config::default(), 1), Database::new("b", Config::default(), 1));
    for d in [&a, &b] {
        old.attach(d, Default::default()).await.unwrap();
    }
    let new = Shipper::start("n2", o.clone(), cfg()).await.unwrap();
    let a2 = Database::new("a", Config::default(), 1);
    let m = persist::restore(&o, &a2, None).await.unwrap();
    new.attach(&a2, m).await.unwrap();

    let mut c = Client::new(1);
    run(&a, &mut c, "SET before 1");
    run(&b, &mut c, "SET before 1");
    let s = old.clone();
    let first = tokio::spawn(async move { s.flush().await }).await;
    assert!(!matches!(first, Ok(Ok(()))));
    assert_eq!(*old.durable("b").unwrap().borrow(), 0, "nothing is stored yet");
    run(&b, &mut c, "SET after 1");
    tokio::time::timeout(Duration::from_secs(5), old.flush()).await.expect("the next flush gets its turn").unwrap();
    assert_eq!(*old.durable("b").unwrap().borrow(), b.stream_offset());
    assert_eq!(lacks(&o, "b", &["before", "after"]).await, None);
}

/// A database asked to unload by a request whose client hangs up (a delete, a restore) is asleep in
/// the end or serves again, wherever the unload was: nobody waits on it for ever, and nothing
/// written to it afterwards stays in memory alone.
#[tokio::test]
async fn an_unload_cut_off_anywhere_loses_nothing() {
    use redis_server::node::{DbSpec, Node, NodeConfig, SnapshotPolicy, StaticCatalog};
    let mut wrong = Vec::new();
    // With and without the idle check coming round to the database before its next client.
    for idle_check in [false, true] {
        for n in 0.. {
            let o = objects("cut-unload");
            let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(StringCodec);
            let node = async |name: &str| {
                let shipper = Shipper::start(name, o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
                let snapshots = SnapshotPolicy { unload_segments: 0, ..Default::default() };
                Node::new(Arc::new(StaticCatalog::default()), Some(shipper), NodeConfig { idle_timeout: None, snapshots, ..Default::default() })
            };
            let first = node("n1").await;
            let spec = DbSpec::new("a", "pw");
            let mut c = Client::new(1);
            let db = first.open(&spec).await.unwrap();
            run(&db, &mut c, "SET stored 1");
            first.shipper.as_ref().unwrap().flush().await.unwrap();
            run(&db, &mut c, "SET buffered 1");
            drop(db);
            let ended = cut_off(first.unload("a"), n).await;
            // What was on its way to storage arrives.
            tokio::time::sleep(Duration::from_millis(50)).await;
            if idle_check {
                let _ = first.unload("a").await;
            }
            match tokio::time::timeout(Duration::from_secs(2), first.open(&spec)).await {
                Ok(db) => {
                    run(&db.unwrap(), &mut c, "SET after 1");
                    if let Err(e) = first.unload("a").await {
                        wrong.push(format!("cut at wait {n}: it can't unload any more: {e}"));
                    }
                    let db = node("n2").await.open(&spec).await.unwrap();
                    for k in ["stored", "buffered", "after"] {
                        if run(&db, &mut c, &format!("EXISTS {k}")) != Reply::Int(1) {
                            wrong.push(format!("cut at wait {n}: `{k}` is lost"));
                        }
                    }
                }
                Err(_) => wrong.push(format!("cut at wait {n}: the next client waits for ever")),
            }
            if ended {
                break;
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A restore or a branch whose client hangs up, wherever it was: the database is what it was or what
/// it was put back to, a branch that's there is whole, and the server's other database keeps all.
#[tokio::test]
async fn a_restore_or_branch_cut_off_anywhere_loses_nothing() {
    use redis_server::node::{DbSpec, Node, NodeConfig, StaticCatalog};
    let mut wrong = Vec::new();
    for restore in [true, false] {
        let what = if restore { "restore" } else { "branch" };
        for n in 0.. {
            let o = objects("cut-restore");
            let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
            let node = Node::new(Arc::new(StaticCatalog::default()), Some(shipper.clone()), NodeConfig { idle_timeout: None, ..Default::default() });
            let spec = DbSpec::new("a", "pw");
            let mut c = Client::new(1);
            let (a, b) = (node.open(&spec).await.unwrap(), node.open(&DbSpec::new("b", "pw")).await.unwrap());
            run(&a, &mut c, "SET k old");
            let before = moment().await;
            run(&a, &mut c, "SET k new");
            run(&b, &mut c, "SET buffered 1");
            drop(a);
            let ended = if restore {
                cut_off(node.restore_in_place("a", Until::time(before), None, WEEK_MS), n).await
            } else {
                cut_off(node.branch("a", "child", Until::LATEST), n).await
            };
            // What was on its way to storage arrives.
            tokio::time::sleep(Duration::from_millis(50)).await;
            run(&b, &mut c, "SET after 1");
            shipper.flush().await.unwrap();
            wrong.extend(lacks(&o, "b", &["buffered", "after"]).await.map(|w| format!("{what} cut at wait {n}: {w}")));
            if !restore && (ended || persist::read_manifest(&o, "child").await.unwrap().is_some()) {
                wrong.extend(lacks(&o, "child", &["k"]).await.map(|w| format!("{what} cut at wait {n}: {w}")));
            }
            match tokio::time::timeout(Duration::from_secs(2), node.open(&spec)).await {
                Ok(db) => {
                    let db = db.unwrap();
                    let k = run(&db, &mut c, "GET k");
                    let (old, new) = (k == Reply::bulk(b"old"), k == Reply::bulk(b"new"));
                    if !(if ended { old == restore && new != restore } else { new || (restore && old) }) {
                        wrong.push(format!("{what} cut at wait {n}: k is {k:?}"));
                    }
                    run(&db, &mut c, "SET more 1");
                    drop(db);
                    if let Err(e) = node.unload("a").await {
                        wrong.push(format!("{what} cut at wait {n}: it can't unload any more: {e}"));
                    }
                    wrong.extend(lacks(&o, "a", &["k", "more"]).await.map(|w| format!("{what} cut at wait {n}: {w}")));
                }
                Err(_) => wrong.push(format!("{what} cut at wait {n}: the next client waits for ever")),
            }
            if ended {
                break;
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A client that comes while the database is on its way out waits for that to end, without
/// spinning; one that finds it closed with nothing at work on it is told so.
#[tokio::test]
async fn a_client_waiting_on_a_closed_database_uses_no_cpu() {
    use redis_server::directory::{AuthRequest, Directory};
    use redis_server::node::{DbSpec, Node, NodeConfig, StaticCatalog};
    let shipper = Shipper::start("n1", objects("closed"), cfg()).await.unwrap();
    let catalog = Arc::new(StaticCatalog::default());
    let spec = DbSpec::new("a", "pw");
    catalog.insert(spec.clone());
    let node = Node::new(catalog, Some(shipper), NodeConfig { idle_timeout: None, ..Default::default() });
    // A request is still running, so the unload is halfway when its caller goes.
    let running = node.authenticate(AuthRequest { user: None, password: b"a_pw", sni: None, client: None, command: b"auth", place: None }).await.unwrap();
    assert!(!cut_off(node.evict("a"), 0).await);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut polls = 0;
    {
        let mut open = std::pin::pin!(node.open(&spec));
        let counted = std::future::poll_fn(|cx| {
            polls += 1;
            open.as_mut().poll(cx).map(drop)
        });
        assert!(tokio::time::timeout(Duration::from_millis(300), counted).await.is_err(), "it's still on its way out");
    }
    assert!(polls < 50, "looked {polls} times in 300 ms");
    drop(running);
    let db = tokio::time::timeout(Duration::from_secs(5), node.open(&spec)).await.expect("in once the unload ended").unwrap();
    db.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(tokio::time::timeout(Duration::from_secs(5), node.open(&spec)).await.expect("an answer").is_err());
}

/// Storage kept a manifest of this node's but its answer was lost (a timeout, a broken connection),
/// so the node doesn't know the version. That's no other node's: the database stays, with what
/// isn't stored yet.
#[tokio::test]
async fn a_manifest_whose_answer_was_lost_is_still_this_nodes() {
    for new_log_since in [false, true] {
        let o = objects("lost-answer");
        let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
        let db = Database::new("a", Config::default(), 1);
        shipper.attach(&db, Default::default()).await.unwrap();
        let mut c = Client::new(1);
        run(&db, &mut c, "SET before 1");
        shipper.flush().await.unwrap();
        // What the node would write now.
        let stored = persist::read_manifest(&o, "a").await.unwrap().unwrap();
        let next = persist::Manifest { node: stored.node.clone(), after_seq: shipper.last_seq(), version: stored.version, ..shipper.manifest("a").unwrap() };
        assert!(persist::replace_manifest(&o, "a", &next).await.unwrap());
        if new_log_since {
            persist::fence_log(&o, &shipper.log(), shipper.last_seq()).await.unwrap();
        }
        run(&db, &mut c, "SET buffered 1");
        shipper.flush().await.unwrap();
        shipper.write_manifests(true).await.unwrap();
        run(&db, &mut c, "SET after 1");
        shipper.flush().await.unwrap();
        assert!(shipper.durable("a").is_some(), "taken for another node's (new log since: {new_log_since})");
        assert_eq!(lacks(&o, "a", &["before", "buffered", "after"]).await, None);
    }
}

/// A database another node had meanwhile comes back: what this node still held of its first stay
/// (and what that stay's last connection writes) doesn't mix with the new one.
#[tokio::test]
async fn a_database_that_comes_back_brings_nothing_of_its_first_stay() {
    let o = objects("comes-back");
    let (n1, n2) = (Shipper::start("n1", o.clone(), cfg()).await.unwrap(), Shipper::start("n2", o.clone(), cfg()).await.unwrap());
    let mut c = Client::new(1);
    let load = async |s: &Arc<Shipper>| {
        let db = Database::new("a", Config::default(), 1);
        let m = persist::restore(&o, &db, None).await.unwrap();
        s.attach(&db, m).await.unwrap();
        db
    };
    let first = load(&n1).await;
    run(&first, &mut c, "SET unstored 1");
    let elsewhere = load(&n2).await;
    run(&elsewhere, &mut c, "SET meanwhile 1");
    n2.detach(&elsewhere).await.unwrap();
    n1.write_manifests(true).await.unwrap();
    assert!(n1.durable("a").is_none(), "another node had it");
    let back = load(&n1).await;
    run(&first, &mut c, "SET late 1");
    run(&back, &mut c, "SET after 1");
    n1.flush().await.unwrap();
    assert_eq!(lacks(&o, "a", &["meanwhile", "after"]).await, None);
    n1.detach(&back).await.unwrap();
    let db = Database::new("a", Config::default(), 1);
    persist::restore(&o, &db, None).await.unwrap();
    assert_eq!(run(&db, &mut c, "EXISTS unstored late"), Reply::Int(0));
}

/// Two nodes that load a database at the same moment read the same manifest. One gets it, whichever
/// comes first; if the answer to its claim is lost neither does. The other never takes the
/// stored manifest for its own.
#[tokio::test]
async fn of_two_nodes_that_load_at_once_only_one_gets_the_database() {
    for (first, answer_lost) in [(0, false), (1, false), (0, true), (1, true)] {
        let o = objects("load-at-once");
        let nodes = [Shipper::start("n1", o.clone(), cfg()).await.unwrap(), Shipper::start("n2", o.clone(), cfg()).await.unwrap()];
        let mut c = Client::new(1);
        let db = Database::new("a", Config::default(), 1);
        nodes[0].attach(&db, Default::default()).await.unwrap();
        run(&db, &mut c, "SET before 1");
        nodes[0].detach(&db).await.unwrap();

        let load = async || {
            let db = Database::new("a", Config::default(), 1);
            let m = persist::restore(&o, &db, None).await.unwrap();
            (db, m)
        };
        let (winner, loser) = (&nodes[first], &nodes[1 - first]);
        let ((won, m), (lost, same)) = (load().await, load().await);
        assert_eq!(m.version, same.version);
        if answer_lost {
            // What its attach stores.
            let claim = persist::Manifest { node: Some(winner.log()), after_seq: winner.last_seq(), ..m };
            assert!(persist::replace_manifest(&o, "a", &claim).await.unwrap());
        } else {
            winner.attach(&won, m).await.unwrap();
        }
        assert!(loser.attach(&lost, same).await.is_err());
        run(&lost, &mut c, "SET losers 1");
        loser.flush().await.unwrap();
        loser.write_manifests(true).await.unwrap();
        assert!(loser.durable("a").is_none());
        let mut keys = vec!["before"];
        if !answer_lost {
            run(&won, &mut c, "SET after 1");
            winner.flush().await.unwrap();
            winner.write_manifests(true).await.unwrap();
            assert!(winner.durable("a").is_some());
            keys.push("after");
        }
        // The other one asks again: now it's the owner, and the first sees that.
        let (db, m) = load().await;
        loser.attach(&db, m).await.unwrap();
        winner.write_manifests(true).await.unwrap();
        assert!(winner.durable("a").is_none());
        assert_eq!(lacks(&o, "a", &keys).await, None, "first {first}, answer lost: {answer_lost}");
        assert_eq!(run(&db, &mut c, "EXISTS losers"), Reply::Int(0));
    }
}

/// The expiry pass writes while the database goes to sleep, after its last writes were stored. The
/// next client wakes it before the next flush: what that pass left doesn't get between the
/// client's writes.
#[tokio::test]
async fn a_wake_right_after_an_unload_keeps_its_writes() {
    let mut wrong = Vec::new();
    for n in 0.. {
        let o = objects("wake-after-unload");
        let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
        let mut c = Client::new(1);
        let first = Database::new("a", Config::default(), 1);
        shipper.attach(&first, Default::default()).await.unwrap();
        run(&first, &mut c, "SET before 1");
        let ended = {
            let mut unload = std::pin::pin!(shipper.detach(&first));
            let ended = waits(unload.as_mut(), n).await;
            if !ended {
                run(&first, &mut c, "SET late 1");
                unload.await.unwrap();
            }
            ended
        };
        let back = Database::new("a", Config::default(), 1);
        let m = persist::restore(&o, &back, None).await.unwrap();
        shipper.attach(&back, m).await.unwrap();
        run(&back, &mut c, "SET a-longer-key-than-the-late-one 1");
        shipper.flush().await.unwrap();
        shipper.detach(&back).await.unwrap();
        if let Some(e) = lacks(&o, "a", &["before", "a-longer-key-than-the-late-one"]).await {
            wrong.push(format!("written at wait {n} of the unload: {e}"));
        }
        if ended {
            break;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A snapshot that's slow to store is one of the database it was taken of: not of the one an
/// earlier time was restored into meanwhile.
#[tokio::test]
async fn a_slow_snapshot_isnt_recorded_in_a_restored_database() {
    use redis_server::node::{DbSpec, Node, NodeConfig, SnapshotPolicy, StaticCatalog};
    let mut wrong = Vec::new();
    for n in 0.. {
        let o = objects("slow-snapshot");
        let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(StringCodec);
        let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
        let snapshots = SnapshotPolicy { unload_segments: usize::MAX, ..Default::default() };
        let node = Node::new(Arc::new(StaticCatalog::default()), Some(shipper.clone()), NodeConfig { idle_timeout: None, snapshots, ..Default::default() });
        let spec = DbSpec::new("a", "pw");
        let mut c = Client::new(1);
        let db = node.open(&spec).await.unwrap();
        run(&db, &mut c, "SET kept 1");
        // The first one is where the history begins.
        shipper.snapshot(&db, i64::MAX / 2).await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let at = redis_engine::util::now_ms();
        tokio::time::sleep(Duration::from_millis(5)).await;
        run(&db, &mut c, "SET undone 1");
        shipper.flush().await.unwrap();
        let mut snapshot = Box::pin(shipper.snapshot(&db, i64::MAX / 2));
        let ended = waits(snapshot.as_mut(), n).await;
        node.restore_in_place("a", Until::time(at), None, WEEK_MS).await.unwrap();
        let back = node.open(&spec).await.unwrap();
        if ended {
            drop(snapshot);
        } else {
            let _ = snapshot.await;
        }
        run(&back, &mut c, "SET after 1");
        drop((db, back));
        node.unload("a").await.unwrap();
        let back = Database::new("a", Config::default(), 1);
        match persist::restore(&o, &back, Some(&*codec)).await {
            Err(e) => wrong.push(format!("restored at wait {n} of the snapshot: it can't be loaded: {e}")),
            Ok(_) => {
                let has = run(&back, &mut c, "MGET kept undone after");
                if has != Reply::Array(vec![Reply::bulk(b"1"), Reply::Nil, Reply::bulk(b"1")]) {
                    wrong.push(format!("restored at wait {n} of the snapshot: kept, undone, after are {has:?}"));
                }
            }
        }
        if ended {
            break;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A database that serves again after an unload that failed still drops keys whose time is up,
/// without anybody asking for them.
#[tokio::test]
async fn a_database_that_serves_again_still_expires_keys() {
    use std::sync::atomic::Ordering;
    let db = Database::new("a", Config::default(), 1);
    db.start_cron();
    db.closed.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(350)).await;
    db.closed.store(false, Ordering::SeqCst);
    let mut c = Client::new(1);
    run(&db, &mut c, "SET k 1 PX 50");
    for _ in 0..50 {
        if db.total_keys() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("still there after 5 s");
}

#[tokio::test]
async fn ships_and_restores() {
    let o = objects("restore");
    let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
    let db = Database::new("db1", Config::default(), 1);
    let m = persist::restore(&o, &db, None).await.unwrap();
    shipper.attach(&db, m).await.unwrap();

    let mut c = Client::new(1);
    run(&db, &mut c, "SET a 1");
    run(&db, &mut c, "INCRBY a 41");
    run(&db, &mut c, "SET tmp x EX 1000");
    run(&db, &mut c, "SELECT 3");
    run(&db, &mut c, "SET b in3");
    run(&db, &mut c, "GET b"); // reads don't reach the log
    let offset = db.stream_offset();
    shipper.flush().await.unwrap();
    assert_eq!(*shipper.durable("db1").unwrap().borrow(), offset);
    run(&db, &mut c, "SELECT 0");
    run(&db, &mut c, "DEL tmp");
    let m = shipper.detach(&db).await.unwrap();
    assert_eq!(m.end, db.stream_offset());

    let db2 = Database::new("db1", Config::default(), 1);
    let m2 = persist::restore(&o, &db2, None).await.unwrap();
    assert_eq!(m2.end, db.stream_offset());
    assert_eq!(db2.stream_offset(), db.stream_offset());
    let mut c = Client::new(1);
    assert_eq!(run(&db2, &mut c, "GET a"), Reply::bulk(b"42"));
    assert_eq!(run(&db2, &mut c, "EXISTS tmp"), Reply::Int(0));
    run(&db2, &mut c, "SELECT 3");
    assert_eq!(run(&db2, &mut c, "GET b"), Reply::bulk(b"in3"));

    // Continue writing after the restore: the stream picks up where it left off.
    shipper.attach(&db2, m2).await.unwrap();
    run(&db2, &mut c, "SET c 3");
    shipper.detach(&db2).await.unwrap();
    let db3 = Database::new("db1", Config::default(), 1);
    persist::restore(&o, &db3, None).await.unwrap();
    let mut c = Client::new(1);
    run(&db3, &mut c, "SELECT 3");
    assert_eq!(run(&db3, &mut c, "GET c"), Reply::bulk(b"3"));
    assert_eq!(run(&db3, &mut c, "GET b"), Reply::bulk(b"in3"));
}

#[tokio::test]
async fn crash_recovery_uses_segments_after_the_manifest() {
    let o = objects("crash");
    let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
    let a = Database::new("a", Config::default(), 1);
    let b = Database::new("b", Config::default(), 1);
    shipper.attach(&a, Default::default()).await.unwrap();
    shipper.attach(&b, Default::default()).await.unwrap();
    let mut c = Client::new(1);
    for i in 0..100 {
        run(&a, &mut c, &format!("SET k{i} {i}"));
        run(&b, &mut c, &format!("RPUSHX nothing {i}")); // errors/no-ops aren't logged
        run(&b, &mut c, &format!("SET b{i} x"));
        if i % 30 == 0 {
            shipper.flush().await.unwrap();
        }
    }
    shipper.flush().await.unwrap();
    // One segment per flush holds both databases.
    assert_eq!(shipper.objects_put.load(std::sync::atomic::Ordering::Relaxed), 5);
    // The node dies here: manifests were written only at attach time.
    drop(shipper);

    let a2 = Database::new("a", Config::default(), 1);
    persist::restore(&o, &a2, None).await.unwrap();
    assert_eq!(a2.total_keys(), 100);
    assert_eq!(a2.stream_offset(), a.stream_offset());
    let b2 = Database::new("b", Config::default(), 1);
    persist::restore(&o, &b2, None).await.unwrap();
    assert_eq!(b2.total_keys(), 100);

}

/// A node that takes a database over while its previous owner still runs (a lease that moved
/// under a stalled node) fences the old owner's log: the old owner can't make another write of
/// that database durable, drops it, and keeps shipping its other databases on a new log.
#[tokio::test]
async fn a_takeover_fences_the_previous_owner() {
    let o = objects("fence");
    let old = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
    let fenced = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let f = fenced.clone();
    old.on_fenced(move |id| f.lock().push(id.to_string()));
    let (a, b) = (Database::new("a", Config::default(), 1), Database::new("b", Config::default(), 1));
    for d in [&a, &b] {
        let m = persist::restore(&o, d, None).await.unwrap();
        old.attach(d, m).await.unwrap();
    }
    let mut c = Client::new(1);
    run(&a, &mut c, "SET k 1");
    run(&b, &mut c, "SET k 1");
    old.flush().await.unwrap();

    let new = Shipper::start("n2", o.clone(), cfg()).await.unwrap();
    let a2 = Database::new("a", Config::default(), 1);
    let m = persist::restore(&o, &a2, None).await.unwrap();
    new.attach(&a2, m).await.unwrap();
    assert_eq!(run(&a2, &mut c, "GET k"), Reply::bulk(b"1"));

    // The old owner goes on writing both.
    run(&a, &mut c, "SET k 2");
    run(&b, &mut c, "SET k 2");
    old.flush().await.unwrap();
    assert_eq!(*fenced.lock(), ["a"]);
    assert!(old.durable("a").is_none());
    assert_eq!(*old.durable("b").unwrap().borrow(), b.stream_offset());
    run(&a2, &mut c, "SET j 1");
    new.flush().await.unwrap();

    let b3 = Database::new("b", Config::default(), 1);
    persist::restore(&o, &b3, None).await.unwrap();
    assert_eq!(run(&b3, &mut c, "GET k"), Reply::bulk(b"2"));
    let a3 = Database::new("a", Config::default(), 1);
    persist::restore(&o, &a3, None).await.unwrap();
    assert_eq!(run(&a3, &mut c, "MGET k j"), Reply::Array(vec![Reply::bulk(b"1"), Reply::bulk(b"1")]));
}

#[tokio::test]
async fn idle_databases_cost_nothing() {
    let o = objects("idle");
    let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
    let dbs: Vec<_> = (0..50).map(|i| Database::new(format!("d{i}"), Config::default(), 1)).collect();
    for d in &dbs {
        shipper.attach(d, Default::default()).await.unwrap();
    }
    shipper.flush().await.unwrap();
    assert_eq!(shipper.objects_put.load(std::sync::atomic::Ordering::Relaxed), 0);
    let mut c = Client::new(1);
    run(&dbs[7], &mut c, "SET only me");
    shipper.flush().await.unwrap();
    assert_eq!(shipper.objects_put.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[tokio::test]
async fn sync_writes_reply_after_durable() {
    let o = objects("sync");
    let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
    let db = Database::new("s", Config::default(), 1);
    shipper.attach(&db, Default::default()).await.unwrap();
    db.sync_writes.store(true, std::sync::atomic::Ordering::Relaxed);
    let addr = redis_server::start_single(db.clone(), None).await.unwrap();
    let mut c = redis_server::client::RespClient::connect(addr).await.unwrap();
    // The flush interval is an hour: the write's reply forces an early flush.
    let r = tokio::time::timeout(Duration::from_secs(5), c.cmd(["SET", "k", "v"])).await.unwrap().unwrap();
    assert_eq!(r, Reply::Ok);
    assert_eq!(*shipper.durable("s").unwrap().borrow(), db.stream_offset());
    // Reads don't wait.
    assert_eq!(c.cmd(["GET", "k"]).await.unwrap(), Reply::bulk(b"v"));
    // WAITAOF reports the object-storage log as local durability.
    assert_eq!(c.cmd(["WAITAOF", "1", "0", "1000"]).await.unwrap(), Reply::Array(vec![Reply::Int(1), Reply::Int(0)]));
    assert_eq!(shipper.objects_put.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[tokio::test]
async fn point_in_time_and_branches() {
    use redis_server::node::{Node, NodeConfig, StaticCatalog};
    let o = objects("pitr");
    let shipper = Shipper::start("n1", o.clone(), cfg()).await.unwrap();
    let node = Node::new(Arc::new(StaticCatalog::default()), Some(shipper.clone()), NodeConfig { idle_timeout: None, domain: None, ..Default::default() });
    let db = Database::new("main", Config::default(), 1);
    shipper.attach(&db, Default::default()).await.unwrap();
    let mut c = Client::new(1);
    let mut marks = Vec::new();
    for v in 1..=3 {
        run(&db, &mut c, &format!("SET a {v}"));
        run(&db, &mut c, &format!("RPUSHX nolist {v}"));
        run(&db, &mut c, &format!("SET v{v} x"));
        shipper.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        marks.push(redis_engine::util::now_ms());
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Branch as of the first mark: only the first round of writes.
    node.branch("main", "dev", Until::time(marks[0])).await.unwrap();
    let dev = Database::new("dev", Config::default(), 1);
    let m = persist::restore(&o, &dev, None).await.unwrap();
    let mut c2 = Client::new(2);
    assert_eq!(run(&dev, &mut c2, "GET a"), Reply::bulk(b"1"));
    assert_eq!(dev.total_keys(), 2);

    // The branch is independent: its writes don't touch the parent, and survive a restore.
    shipper.attach(&dev, m).await.unwrap();
    run(&dev, &mut c2, "SET a dev");
    run(&dev, &mut c2, "SET only-dev 1");
    shipper.detach(&dev).await.unwrap();
    assert_eq!(run(&db, &mut c, "GET a"), Reply::bulk(b"3"));
    let dev2 = Database::new("dev", Config::default(), 1);
    persist::restore(&o, &dev2, None).await.unwrap();
    assert_eq!(run(&dev2, &mut c2, "GET a"), Reply::bulk(b"dev"));
    assert_eq!(dev2.total_keys(), 3);

    // A branch of a branch.
    node.branch("dev", "dev-feature", Until::LATEST).await.unwrap();
    let f = Database::new("dev-feature", Config::default(), 1);
    persist::restore(&o, &f, None).await.unwrap();
    assert_eq!(run(&f, &mut c2, "GET only-dev"), Reply::bulk(b"1"));
    assert_eq!(run(&f, &mut c2, "GET v1"), Reply::bulk(b"x"));
    assert_eq!(run(&f, &mut c2, "GET v2"), Reply::Nil);

    // Point-in-time view of the parent itself.
    let past = Database::new("scratch", Config::default(), 1);
    persist::restore_at(&o, "main", &past, Until::time(marks[1]), None).await.unwrap();
    assert_eq!(run(&past, &mut c2, "GET a"), Reply::bulk(b"2"));
    assert_eq!(node.branch("main", "dev", Until::LATEST).await.unwrap_err().to_string(), "database dev already exists");
}

/// Strings only: enough to test the snapshot pipeline without the RDB codec.
struct StringCodec;

impl persist::SnapshotCodec for StringCodec {
    fn save(&self, engine: &redis_engine::Engine, out: &mut Vec<u8>) -> anyhow::Result<()> {
        for (i, db) in engine.dbs.iter().enumerate() {
            for (k, e) in db.keys.iter() {
                let redis_engine::value::ValueRef::Str(v) = e.value() else { anyhow::bail!("strings only") };
                for part in [&(i as u32).to_be_bytes()[..], &(k.len() as u32).to_be_bytes(), k, &(v.len() as u32).to_be_bytes(), v, &e.expire().to_be_bytes()] {
                    out.extend_from_slice(part);
                }
            }
        }
        Ok(())
    }

    fn load(&self, db: &Arc<Database>, mut data: &[u8]) -> anyhow::Result<()> {
        use bytes::Buf;
        let mut eng = db.engine(0);
        while data.has_remaining() {
            let i = data.get_u32() as usize;
            let n = data.get_u32() as usize;
            let k = data.copy_to_bytes(n);
            let n = data.get_u32() as usize;
            let v = data.copy_to_bytes(n);
            let mut entry = redis_engine::value::Entry::new(redis_engine::value::Value::str(&v), 0);
            entry.expire = data.get_i64();
            eng.dbs[i].insert_new(&k, entry);
        }
        Ok(())
    }
}

#[tokio::test]
async fn snapshots_retention_and_garbage_collection() {
    use redis_server::node::{Node, NodeConfig, StaticCatalog};
    let o = objects("gc");
    let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(StringCodec);
    let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
    let node = Node::new(Arc::new(StaticCatalog::default()), Some(shipper.clone()), NodeConfig { idle_timeout: None, ..Default::default() });
    let db = Database::new("main", Config::default(), 1);
    shipper.attach(&db, Default::default()).await.unwrap();
    let mut c = Client::new(1);
    for i in 0..5 {
        run(&db, &mut c, &format!("SET k{i} {i}"));
        shipper.flush().await.unwrap();
    }
    assert_eq!(shipper.log_stats("main").unwrap(), persist::LogStats { bytes: db.stream_offset(), segments: 5, based: false });

    // A branch made now must survive whatever the parent's retention drops later.
    node.branch("main", "dev", Until::LATEST).await.unwrap();
    run(&db, &mut c, "SET k0 changed");
    run(&db, &mut c, "SET 2 1");
    let s1 = shipper.snapshot(&db, 0).await.unwrap().unwrap();
    assert_eq!(s1.offset, db.stream_offset());
    assert_eq!(shipper.snapshot(&db, 0).await.unwrap(), None, "nothing changed since");
    assert_eq!(shipper.log_stats("main").unwrap().segments, 0);
    run(&db, &mut c, "SET after snap");
    shipper.flush().await.unwrap();
    // A newer snapshot with zero retention drops the first one from the manifest.
    run(&db, &mut c, "SET k1 changed");
    let s2 = shipper.snapshot(&db, 0).await.unwrap().unwrap();
    let m = shipper.manifest("main").unwrap();
    assert_eq!(m.snapshots, vec![s2.clone()]);
    assert!(m.segments.is_empty() && m.base.is_none());

    // Two-phase: the first pass only notes what's unreferenced.
    let window = Duration::from_millis(100);
    let first = persist::collect_garbage(&o, window, |_| None).await.unwrap();
    assert_eq!(first.deleted, 0);
    assert!(first.unreferenced > 0);
    tokio::time::sleep(window).await;
    let second = persist::collect_garbage(&o, window, |_| None).await.unwrap();
    assert_eq!(second.deleted, first.unreferenced);
    assert!(!o.exists(&s1.key).await.unwrap(), "the dropped snapshot is gone");
    assert!(o.exists(&s2.key).await.unwrap());

    // The parent loads from its snapshot plus nothing else…
    let main2 = Database::new("main", Config::default(), 1);
    persist::restore(&o, &main2, Some(&*codec)).await.unwrap();
    let mut c2 = Client::new(2);
    assert_eq!(run(&main2, &mut c2, "MGET k0 k1 after k4"), run(&db, &mut c, "MGET k0 k1 after k4"));
    assert_eq!(main2.stream_offset(), db.stream_offset());
    // …and the branch still has the history it was made from.
    let dev = Database::new("dev", Config::default(), 1);
    persist::restore(&o, &dev, Some(&*codec)).await.unwrap();
    assert_eq!(run(&dev, &mut c2, "MGET k0 k1 after"), Reply::Array(vec![Reply::bulk(b"0"), Reply::bulk(b"1"), Reply::Nil]));
    assert_eq!(dev.total_keys(), 5);

    // Writes after a snapshot replay on top of it.
    run(&db, &mut c, "SET k2 later");
    shipper.detach(&db).await.unwrap();
    let main3 = Database::new("main", Config::default(), 1);
    persist::restore(&o, &main3, Some(&*codec)).await.unwrap();
    assert_eq!(run(&main3, &mut c2, "GET k2"), Reply::bulk(b"later"));
}

#[tokio::test]
async fn databases_snapshot_on_unload() {
    use redis_server::node::{DbSpec, Node, NodeConfig, SnapshotPolicy, StaticCatalog};
    let o = objects("unload-snap");
    let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(StringCodec);
    let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(codec), ..cfg() }).await.unwrap();
    let catalog = Arc::new(StaticCatalog::default());
    catalog.insert(DbSpec::new("a", "pw"));
    let snapshots = SnapshotPolicy { unload_segments: 2, ..Default::default() };
    let node = Node::new(catalog, Some(shipper.clone()), NodeConfig { idle_timeout: None, snapshots, ..Default::default() });
    let spec = DbSpec::new("a", "pw");
    let db = node.open(&spec).await.unwrap();
    let mut c = Client::new(1);
    for i in 0..2 {
        run(&db, &mut c, &format!("SET k{i} {i}"));
        shipper.flush().await.unwrap();
    }
    assert!(node.unload("a").await.unwrap());
    assert!(persist::read_manifest(&o, "a").await.unwrap().unwrap().snapshots.is_empty(), "2 segments: under the threshold");
    let db = node.open(&spec).await.unwrap();
    run(&db, &mut c, "SET k2 2");
    shipper.flush().await.unwrap();
    drop(db);
    assert!(node.unload("a").await.unwrap());
    let m = persist::read_manifest(&o, "a").await.unwrap().unwrap();
    assert_eq!(m.snapshots.len(), 1);
    assert!(m.whole, "the log before it stays for the restore window");
    let db = node.open(&spec).await.unwrap();
    assert_eq!(run(&db, &mut c, "MGET k0 k1 k2"), Reply::Array(vec![Reply::bulk(b"0"), Reply::bulk(b"1"), Reply::bulk(b"2")]));
}

const WEEK_MS: i64 = 7 * 86_400_000;

/// A moment between two writes.
async fn moment() -> i64 {
    tokio::time::sleep(Duration::from_millis(15)).await;
    let t = redis_engine::util::now_ms();
    tokio::time::sleep(Duration::from_millis(15)).await;
    t
}

/// What `k` was in database `id` at `t`, or why that can't be read.
async fn k_at(o: &Objects, id: &str, t: i64) -> Result<Reply, String> {
    let past = Database::new("scratch", Config::default(), 1);
    persist::restore_at(o, id, &past, Until::time(t), Some(&StringCodec)).await.map_err(|e| e.to_string())?;
    Ok(run(&past, &mut Client::new(9), "GET k"))
}

fn is(v: &'static str) -> Result<Reply, String> {
    Ok(Reply::bulk(v.as_bytes()))
}

#[tokio::test]
async fn the_time_before_the_first_snapshot_can_be_gone_back_to() {
    use redis_server::node::{Node, NodeConfig, StaticCatalog};
    let o = objects("before-snap");
    let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(Arc::new(StringCodec)), ..cfg() }).await.unwrap();
    let node = Node::new(Arc::new(StaticCatalog::default()), Some(shipper.clone()), NodeConfig { idle_timeout: None, ..Default::default() });
    let db = Database::new("main", Config::default(), 1);
    shipper.attach(&db, Default::default()).await.unwrap();
    let mut c = Client::new(1);
    run(&db, &mut c, "SET k one");
    let one = moment().await;
    run(&db, &mut c, "SET k two");
    let two = moment().await;
    shipper.snapshot(&db, WEEK_MS).await.unwrap().unwrap();
    run(&db, &mut c, "SET k three");
    let three = moment().await;
    shipper.snapshot(&db, WEEK_MS).await.unwrap().unwrap();
    assert_eq!(k_at(&o, "main", one).await, is("one"));
    assert_eq!(k_at(&o, "main", two).await, is("two"));
    assert_eq!(k_at(&o, "main", three).await, is("three"));

    // A branch, from before the snapshot, with a first snapshot of its own.
    node.branch("main", "dev", Until::time(one)).await.unwrap();
    let made = moment().await;
    let dev = Database::new("dev", Config::default(), 1);
    let m = persist::restore(&o, &dev, Some(&StringCodec)).await.unwrap();
    shipper.attach(&dev, m).await.unwrap();
    run(&dev, &mut c, "SET k dev");
    let own = moment().await;
    shipper.snapshot(&dev, WEEK_MS).await.unwrap().unwrap();
    shipper.detach(&dev).await.unwrap();
    assert_eq!(k_at(&o, "dev", made).await, is("one"));
    assert_eq!(k_at(&o, "dev", own).await, is("dev"));

    // Past the window it's dropped, by the garbage pass when nobody serves the database.
    shipper.detach(&db).await.unwrap();
    persist::collect_garbage(&o, Duration::ZERO, |_| Some(WEEK_MS)).await.unwrap();
    assert_eq!(k_at(&o, "main", one).await, is("one"));
    persist::collect_garbage(&o, Duration::ZERO, |id| (id == "main").then_some(0)).await.unwrap();
    let m = persist::read_manifest(&o, "main").await.unwrap().unwrap();
    assert_eq!((m.snapshots.len(), m.segments.len(), m.whole), (1, 0, false));
    assert_eq!(m.oldest_ms(), Some(m.snapshots[0].at_ms));
    assert!(k_at(&o, "main", one).await.unwrap_err().contains("older than the retained history"));
    for _ in 0..2 {
        persist::collect_garbage(&o, Duration::ZERO, |_| Some(WEEK_MS)).await.unwrap();
    }
    assert_eq!(k_at(&o, "main", redis_engine::util::now_ms()).await, is("three"));
    assert_eq!(k_at(&o, "dev", made).await, is("one"), "what the branch starts from is its own");
}

#[tokio::test]
async fn a_restore_in_place_keeps_every_moment_of_the_window() {
    use redis_server::node::{DbSpec, Node, NodeConfig, StaticCatalog};
    let o = objects("restore-again");
    let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(Arc::new(StringCodec)), ..cfg() }).await.unwrap();
    let catalog = Arc::new(StaticCatalog::default());
    let spec = DbSpec::new("a", "pw");
    catalog.insert(spec.clone());
    let node = Node::new(catalog, Some(shipper.clone()), NodeConfig { idle_timeout: None, ..Default::default() });
    let mut c = Client::new(1);
    let mut seen = Vec::new();
    for v in ["one", "two", "three"] {
        let db = node.open(&spec).await.unwrap();
        run(&db, &mut c, &format!("SET k {v}"));
        seen.push((moment().await, v));
        shipper.snapshot(&db, WEEK_MS).await.unwrap().unwrap();
        node.unload("a").await.unwrap();
    }
    // Back and forth, writing after each: whatever was seen at a moment is what it goes back to.
    // "ten" ends at the offset where "two", undone by then, ended.
    for (to, then) in [(0, "ten"), (2, "five"), (1, "six"), (3, "seven")] {
        let (t, was) = seen[to];
        node.restore_in_place("a", Until::time(t), None, WEEK_MS).await.unwrap();
        let db = node.open(&spec).await.unwrap();
        assert_eq!(run(&db, &mut c, "GET k"), Reply::bulk(was.as_bytes()));
        seen.push((moment().await, was));
        run(&db, &mut c, &format!("SET k {then}"));
        seen.push((moment().await, then));
        shipper.snapshot(&db, WEEK_MS).await.unwrap().unwrap();
        shipper.write_manifests(true).await.unwrap();
        for (t, was) in &seen {
            assert_eq!(k_at(&o, "a", *t).await, is(was), "after going back to {to}");
        }
    }
    // However often, its manifest stays readable: only the oldest go.
    let mut last = Vec::new();
    for _ in 0..40 {
        let now = moment().await;
        node.restore_in_place("a", Until::time(now), None, WEEK_MS).await.unwrap();
        let db = node.open(&spec).await.unwrap();
        run(&db, &mut c, "SET k last");
        last.push(moment().await);
    }
    node.unload("a").await.unwrap();
    for t in &last[30..] {
        assert_eq!(k_at(&o, "a", *t).await, is("last"));
    }
    let oldest = persist::read_manifest(&o, "a").await.unwrap().unwrap().oldest_ms().unwrap();
    assert!(oldest > seen[0].0 && oldest < last[30]);
    // Nor by restores (and branches of branches) nobody writes in between.
    for _ in 0..40 {
        node.restore_in_place("a", Until::time(moment().await), None, WEEK_MS).await.unwrap();
    }
    let size = o.get(&persist::manifest_key("a")).await.unwrap().unwrap().len();
    assert!(size < 32 << 10, "{size} bytes");
    let now = moment().await;
    assert_eq!(k_at(&o, "a", now).await, is("last"));
    let db = node.open(&spec).await.unwrap();
    run(&db, &mut c, "SET k more");
    shipper.flush().await.unwrap();
    assert_eq!(k_at(&o, "a", now).await, is("last"));
    let mut parent = "a".to_string();
    for i in 0..40 {
        node.branch(&parent, &format!("b{i}"), Until::LATEST).await.unwrap();
        parent = format!("b{i}");
    }
    assert_eq!(k_at(&o, &parent, moment().await).await, is("more"));
}

/// Restored so often that a branch writes a snapshot to begin at: beside its parent's, never over one.
#[tokio::test]
async fn a_branch_of_an_undone_moment_leaves_its_parent_alone() {
    use redis_server::node::{DbSpec, Node, NodeConfig, StaticCatalog};
    let o = objects("undone-branch");
    let catalog = Arc::new(StaticCatalog::default());
    let spec = DbSpec::new("a", "pw");
    catalog.insert(spec.clone());
    let start = async |name: &str| {
        let shipper = Shipper::start(name, o.clone(), ShipperConfig { codec: Some(Arc::new(StringCodec)), ..cfg() }).await.unwrap();
        (Node::new(catalog.clone(), Some(shipper.clone()), NodeConfig { idle_timeout: None, ..Default::default() }), shipper)
    };
    let mut c = Client::new(1);
    let (node, shipper) = start("n1").await;
    run(&node.open(&spec).await.unwrap(), &mut c, "SET k start");
    for _ in 0..16 {
        node.restore_in_place("a", Until::time(moment().await), None, WEEK_MS).await.unwrap();
    }
    let before = moment().await;
    // Its server dies, so no unload takes a snapshot of this.
    run(&node.open(&spec).await.unwrap(), &mut c, "SET k old");
    shipper.flush().await.unwrap();
    let undone = moment().await;
    let (node, shipper) = start("n2").await;
    node.restore_in_place("a", Until::time(before), None, WEEK_MS).await.unwrap();
    let db = node.open(&spec).await.unwrap();
    run(&db, &mut c, "SET k new");
    let snap = shipper.snapshot(&db, WEEK_MS).await.unwrap().unwrap();
    node.branch("a", "b", Until::time(undone)).await.unwrap();
    let from = persist::read_manifest(&o, "b").await.unwrap().unwrap().base.unwrap().history.unwrap();
    assert_eq!(from.snapshots.iter().map(|s| s.offset).collect::<Vec<_>>(), [snap.offset], "the branch wrote no snapshot where its parent has one");
    assert_eq!(k_at(&o, "b", moment().await).await, is("old"));
    assert_eq!(k_at(&o, "a", moment().await).await, is("new"));
}

#[tokio::test]
async fn a_named_restore_asked_again_is_done_once() {
    use redis_server::node::{ArchiveTaken, DbSpec, Node, NodeConfig, StaticCatalog};
    let o = objects("named-restore");
    let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(Arc::new(StringCodec)), ..cfg() }).await.unwrap();
    let catalog = Arc::new(StaticCatalog::default());
    let spec = DbSpec::new("a", "pw");
    catalog.insert(spec.clone());
    let node = Node::new(catalog, Some(shipper.clone()), NodeConfig { idle_timeout: None, ..Default::default() });
    let mut c = Client::new(1);
    let mut write = async |v: &str| {
        let db = node.open(&spec).await.unwrap();
        run(&db, &mut c, &format!("SET k {v}"));
        moment().await
    };
    let one = write("one").await;
    let two = write("two").await;
    let restore = async |t: i64, name: &'static str| node.restore_in_place("a", Until::time(t), Some(name), WEEK_MS).await;
    let current = async || {
        node.unload("a").await.unwrap();
        k_at(&o, "a", moment().await).await
    };
    // Its server died once the archive was there: asked again, it's finished.
    node.unload("a").await.unwrap();
    let m = persist::read_manifest(&o, "a").await.unwrap().unwrap();
    assert!(persist::create_manifest(&o, "a.x", &persist::Manifest { stream: Some("a".into()), ..m }).await.unwrap());
    assert_eq!(restore(one, "x").await.unwrap(), "a.x");
    assert_eq!(current().await, is("one"));
    // The answer got lost: asked again, what was written since stays.
    let three = write("three").await;
    assert_eq!(restore(one, "x").await.unwrap(), "a.x");
    assert_eq!(current().await, is("three"));
    // Another restore can't have the name: that archive doesn't know "three".
    assert!(restore(two, "x").await.unwrap_err().is::<ArchiveTaken>());
    assert_eq!(current().await, is("three"));
    assert_eq!(restore(two, "y").await.unwrap(), "a.y");
    assert_eq!(current().await, is("two"));
    assert!(restore(one, "x").await.unwrap_err().is::<ArchiveTaken>());
    for (t, was) in [(one, "one"), (two, "two"), (three, "three")] {
        assert_eq!(k_at(&o, "a", t).await, is(was));
    }
}

/// Order-insensitive form of a reply (hashtable sets and hashes iterate in hash order).
fn sorted(r: Reply) -> Vec<String> {
    let mut v: Vec<String> = match r {
        Reply::Array(v) | Reply::Set(v) => v.iter().map(|r| format!("{r:?}")).collect(),
        Reply::Map(v) => v.iter().map(|p| format!("{p:?}")).collect(),
        r => vec![format!("{r:?}")],
    };
    v.sort();
    v
}

#[tokio::test]
async fn rdb_snapshots_round_trip_every_type() {
    use redis_server::RdbCodec;
    let o = objects("rdb-snap");
    let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(RdbCodec);
    let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
    let db = Database::new("rdb", Config::default(), 1);
    shipper.attach(&db, Default::default()).await.unwrap();
    let mut c = Client::new(1);
    let many = |prefix: &str, n: usize| (0..n).map(|i| format!("{prefix}{i}")).collect::<Vec<_>>().join(" ");
    let pairs = |n: usize| (0..n).map(|i| format!("f{i} v{i}")).collect::<Vec<_>>().join(" ");
    let scored = |n: usize| (0..n).map(|i| format!("{} m{i}", i as f64 / 4.0)).collect::<Vec<_>>().join(" ");
    let far = "4102444800000";
    let lines = [
        "SET str hello".to_string(),
        "SET int -12345".into(),
        format!("SET lzf {}", "abc".repeat(40)),
        format!("SET ttl x PXAT {far}"),
        "RPUSH list a b 1 -2".into(),
        format!("RPUSH quick {}", many("item-", 1200)),
        "SADD intset 1 2 3 100000".into(),
        "SADD setlp x y z".into(),
        format!("SADD setht {}", many("m", 300)),
        "ZADD zlp 1 a 2.5 b -inf c".into(),
        format!("ZADD zskip {}", scored(300)),
        "HSET hlp f v n 42".into(),
        format!("HSET hht {}", pairs(600)),
        "HSET hlpex a 1 b 2".into(),
        format!("HPEXPIREAT hlpex {far} FIELDS 1 a"),
        format!("HSET hhtex {}", pairs(600)),
        format!("HPEXPIREAT hhtex {far} FIELDS 2 f1 f2"),
        "XADD stream 1-0 n 1".into(),
        "XADD stream 2-0 n 2".into(),
        "XADD stream 3-0 n 3 extra field".into(),
        "XGROUP CREATE stream g 0".into(),
        "XREADGROUP GROUP g c1 COUNT 2 STREAMS stream >".into(),
        format!("PEXPIREAT list {far}"),
        "SELECT 1".into(),
        "SET db1key one".into(),
        "SADD db1set q".into(),
        format!("PEXPIREAT db1set {far}"),
        "SELECT 5".into(),
        "SET db5key 5".into(),
        "SET gone x PX 1".into(),
    ];
    for l in &lines {
        assert!(!matches!(run(&db, &mut c, l), Reply::Error(_)), "{l}");
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
    let snap = shipper.snapshot(&db, 0).await.unwrap().unwrap();
    assert_eq!(snap.offset, db.stream_offset());
    shipper.detach(&db).await.unwrap();

    // Loaded from the snapshot alone (no segments after it).
    let back = Database::new("rdb", Config::default(), 1);
    persist::restore(&o, &back, Some(&*codec)).await.unwrap();
    let keys = |d: &Database| -> Vec<(usize, Vec<u8>)> {
        let eng = d.engine(0);
        let mut v: Vec<_> = eng.dbs.iter().enumerate().flat_map(|(i, db)| db.keys.iter().map(move |(k, _)| (i, k.to_vec()))).collect();
        v.sort();
        v
    };
    let mut want = keys(&db);
    want.retain(|(_, k)| k != b"gone");
    assert_eq!(want.len(), 19);
    assert_eq!(keys(&back), want, "the expired key is not written");
    let mut c2 = Client::new(2);
    let mut reordered = 0;
    for (i, k) in &want {
        let k = String::from_utf8_lossy(k);
        run(&db, &mut c, &format!("SELECT {i}"));
        run(&back, &mut c2, &format!("SELECT {i}"));
        for cmd in ["PEXPIRETIME", "OBJECT ENCODING", "TYPE"] {
            assert_eq!(run(&back, &mut c2, &format!("{cmd} {k}")), run(&db, &mut c, &format!("{cmd} {k}")), "{cmd} {k}");
        }
        let (a, b) = (run(&db, &mut c, &format!("DUMP {k}")), run(&back, &mut c2, &format!("DUMP {k}")));
        assert!(matches!(a, Reply::Bulk(_)), "DUMP {k}");
        if a == b {
            continue;
        }
        // Only hashtables may serialize in another order: same contents.
        assert_eq!(run(&db, &mut c, &format!("OBJECT ENCODING {k}")), Reply::bulk(b"hashtable"), "DUMP {k}");
        reordered += 1;
        let cmd = if run(&db, &mut c, &format!("TYPE {k}")) == Reply::status("set") { "SMEMBERS" } else { "HGETALL" };
        assert_eq!(sorted(run(&back, &mut c2, &format!("{cmd} {k}"))), sorted(run(&db, &mut c, &format!("{cmd} {k}"))), "{k}");
    }
    assert!(reordered <= 3);
    run(&back, &mut c2, "SELECT 0");
    run(&db, &mut c, "SELECT 0");
    let fields = run(&back, &mut c2, "HPEXPIRETIME hhtex FIELDS 3 f1 f2 f3");
    assert_eq!(fields, Reply::Array(vec![Reply::Int(far.parse().unwrap()), Reply::Int(far.parse().unwrap()), Reply::Int(-1)]));
    assert_eq!(run(&back, &mut c2, "XPENDING stream g"), run(&db, &mut c, "XPENDING stream g"));
}

#[tokio::test]
async fn function_libraries_survive_rdb_snapshots() {
    use redis_server::RdbCodec;
    let o = objects("rdb-functions");
    let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(RdbCodec);
    let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
    let db = Database::new("rdbf", Config::default(), 1);
    shipper.attach(&db, Default::default()).await.unwrap();
    let mut c = Client::new(1);
    let call = |db: &Database, c: &mut Client, line: &str| {
        let args: Vec<Bytes> = redis_server::client::args(line).into_iter().map(Bytes::from).collect();
        db.engine(0).call(c, &args).unwrap_reply()
    };
    let lib = "FUNCTION LOAD \"#!lua name=keep\nredis.register_function{function_name='hello', callback=function(keys) return 'hi ' .. keys[1] end, flags={'no-writes'}, description='greets'}\"";
    assert_eq!(call(&db, &mut c, lib), Reply::bulk(b"keep"));
    call(&db, &mut c, "FUNCTION LOAD \"#!lua name=second\nredis.register_function('two', function() return 2 end)\"");
    call(&db, &mut c, "SET k v");
    let snap = shipper.snapshot(&db, 0).await.unwrap().unwrap();
    assert_eq!(snap.offset, db.stream_offset());
    shipper.detach(&db).await.unwrap();

    let back = Database::new("rdbf", Config::default(), 1);
    persist::restore(&o, &back, Some(&*codec)).await.unwrap();
    let mut c2 = Client::new(2);
    assert_eq!(call(&back, &mut c2, "FCALL_RO hello 1 there"), Reply::bulk(b"hi there"));
    assert_eq!(call(&back, &mut c2, "FCALL two 0"), Reply::Int(2));
    assert_eq!(sorted(call(&back, &mut c2, "FUNCTION LIST WITHCODE")), sorted(call(&db, &mut c, "FUNCTION LIST WITHCODE")));
    assert_eq!(call(&back, &mut c2, "GET k"), Reply::bulk(b"v"));
}

/// A log whose positions jump. The database loads: up to a gap, with what comes after it kept in an archive,
/// and with everything where a later snapshot has it. It goes on from there, and what's written is there
/// after each load.
#[tokio::test]
async fn a_log_whose_positions_jumped_loads() {
    use redis_server::RdbCodec;
    let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(RdbCodec);
    let set = |db: &Database, keys: &[&str]| {
        let mut c = Client::new(1);
        keys.iter().for_each(|k| assert_eq!(run(db, &mut c, &format!("SET {k} v")), Reply::Ok));
    };
    // (where the primary's offset was, a segment ends before the copy, snapshots: before, more keys after it, after the copy)
    for (offset, flushed, before, after) in [(1_000_000, false, false, false), (1_000_000, true, false, false), (1_000_000, true, true, false), (1_000_000, true, false, true), (40, true, false, false), (40, true, true, false), (40, true, false, true)] {
        let case = format!("offset {offset}, flushed: {flushed}, a snapshot before: {before}, after: {after}");
        let o = objects("jumped");
        let shipper = Shipper::start("old", o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
        let db = Database::new("a", Config::default(), 1);
        let m = persist::restore(&o, &db, Some(&*codec)).await.unwrap();
        shipper.attach(&db, m).await.unwrap();
        set(&db, &["own1", "own2", "own3", "own4"]);
        if before {
            shipper.snapshot(&db, i64::MAX).await.unwrap().unwrap();
        }
        set(&db, &["own5", "own6"]);
        if flushed {
            shipper.flush().await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        {
            let mut e = db.engine(0);
            let mut c = Client::new(1);
            e.flush_all();
            e.call(&mut c, &[Bytes::from_static(b"SET"), Bytes::from_static(b"copied"), Bytes::from_static(b"v")]);
            e.take_effects();
        }
        db.set_offset(offset);
        set(&db, &["streamed"]);
        if after {
            shipper.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            shipper.snapshot(&db, i64::MAX).await.unwrap().unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        set(&db, &["mine"]);
        shipper.detach(&db).await.unwrap();
        let mut want = if after { vec!["copied", "streamed", "mine"] } else { vec!["own1", "own2", "own3", "own4", "own5", "own6"] };
        // Each time on another node, with a write.
        for new in ["new1", "new2", "new3"] {
            let shipper = Shipper::start(new, o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
            let db = Database::new("a", Config::default(), 1);
            let m = persist::restore(&o, &db, Some(&*codec)).await.unwrap_or_else(|e| panic!("{case}: {new}: {e}"));
            let mut c = Client::new(1);
            let missing: Vec<_> = want.iter().filter(|k| run(&db, &mut c, &format!("EXISTS {k}")) != Reply::Int(1)).collect();
            assert!(missing.is_empty() && db.total_keys() == want.len(), "{case}: {new}: lacks {missing:?}, has {} keys, not {}", db.total_keys(), want.len());
            shipper.attach(&db, m).await.unwrap();
            set(&db, &[new]);
            want.push(new);
            shipper.detach(&db).await.unwrap();
            // Somebody who only reads it finds the same.
            assert_eq!(lacks_with(&o, "a", &want, &*codec).await, None, "{case}: {new}");
        }
        let archives = o.list("redis/db/").await.unwrap().iter().filter(|(k, _)| k.starts_with("redis/db/a.")).count();
        // (Up with a snapshot after it, and down without one: the log only skips what's below its end.)
        assert_eq!(archives, usize::from((offset > 1000) != after), "{case}: what isn't loaded is kept, once");
    }
}

/// [`lacks`], with snapshots.
async fn lacks_with(o: &Objects, id: &str, keys: &[&str], codec: &dyn persist::SnapshotCodec) -> Option<String> {
    let back = Database::new(id, Config::default(), 1);
    if let Err(e) = persist::restore_at(o, id, &back, Until::LATEST, Some(codec)).await {
        return Some(format!("{id} can't be loaded: {e}"));
    }
    let mut c = Client::new(1);
    let gone: Vec<_> = keys.iter().filter(|k| run(&back, &mut c, &format!("EXISTS {k}")) != Reply::Int(1)).collect();
    (!gone.is_empty()).then(|| format!("{id} lost {gone:?}"))
}

/// A periodic snapshot that's still being stored when a copy of a primary's takes the place of the state
/// it was taken of is left out: a load starts from the last one, and that's the copy's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_of_the_state_before_a_copy_isnt_the_last() {
    use redis_server::RdbCodec;
    let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(RdbCodec);
    for turns in 0..40 {
        let o = objects("overlap");
        let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
        let db = Database::new("a", Config::default(), 1);
        let m = persist::restore(&o, &db, Some(&*codec)).await.unwrap();
        shipper.attach(&db, m).await.unwrap();
        let mut c = Client::new(1);
        for k in ["own1", "own2"] {
            assert_eq!(run(&db, &mut c, &format!("SET {k} v")), Reply::Ok);
        }
        let fresh = Database::new("a", Config::default(), 1);
        assert_eq!(run(&fresh, &mut Client::new(1), "SET copied v"), Reply::Ok);
        // The snapshot stops wherever it waits for the `turns`th time, and goes on after the copy.
        let mut snapshot = Box::pin(shipper.snapshot(&db, i64::MAX));
        let ended = waits(snapshot.as_mut(), turns).await;
        let own = db.clone();
        assert!(shipper.replace(&db, fresh, |_| true, move || own.copied(77)).await.unwrap(), "stopped at {turns}");
        if !ended {
            snapshot.await.unwrap();
        }
        assert_eq!(run(&db, &mut c, "SET later v"), Reply::Ok);
        shipper.detach(&db).await.unwrap();
        assert_eq!(lacks_with(&o, "a", &["copied", "later"], &*codec).await, None, "stopped at {turns}");
        let m = persist::read_manifest(&o, "a").await.unwrap().unwrap();
        assert!(m.snapshots.is_sorted_by_key(|s| s.offset), "stopped at {turns}: {:?}", m.snapshots);
        if ended {
            break;
        }
    }
}

/// A copy that waits for the engine (a long script) while the stay it's for ends, or while nobody wants
/// it any more, changes nothing: not the database that's loaded again meanwhile, nor what's stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_comes_late_is_nobodys() {
    use redis_server::RdbCodec;
    use std::sync::atomic::{AtomicBool, Ordering};
    let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(RdbCodec);
    for unloaded in [true, false] {
        let o = objects("late");
        let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
        let load = async || {
            let db = Database::new("a", Config::default(), 1);
            let m = persist::restore(&o, &db, Some(&*codec)).await.unwrap();
            shipper.attach(&db, m).await.unwrap();
            db
        };
        let db = load().await;
        assert_eq!(run(&db, &mut Client::new(1), "SET own v"), Reply::Ok);
        let fresh = Database::new("a", Config::default(), 1);
        assert_eq!(run(&fresh, &mut Client::new(1), "SET copied v"), Reply::Ok);
        let (tell, told) = std::sync::mpsc::channel::<()>();
        let (old, (held, holds)) = (db.clone(), std::sync::mpsc::channel::<()>());
        let script = std::thread::spawn(move || {
            let _engine = old.engine(0);
            held.send(()).unwrap();
            let _ = told.recv();
        });
        holds.recv().unwrap();
        let wanted = Arc::new(AtomicBool::new(true));
        let copy = tokio::spawn({
            let (s, db, own, wanted) = (shipper.clone(), db.clone(), db.clone(), wanted.clone());
            async move { s.replace(&db, fresh, move |_| wanted.load(Ordering::SeqCst), move || own.copied(77)).await }
        });
        // Its snapshot is there: from here on it waits for the engine.
        while !o.list("redis/db/").await.unwrap().iter().any(|(k, _)| k.contains("/snap/")) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let now = if unloaded {
            shipper.detach(&db).await.unwrap();
            load().await
        } else {
            wanted.store(false, Ordering::SeqCst);
            db.clone()
        };
        drop(tell);
        script.join().unwrap();
        assert!(!copy.await.unwrap().unwrap(), "unloaded: {unloaded}: taken for done");
        let mut c = Client::new(1);
        assert_eq!((now.total_keys(), run(&now, &mut c, "GET own")), (1, Reply::bulk(b"v")), "unloaded: {unloaded}");
        assert_eq!(run(&now, &mut c, "SET later v"), Reply::Ok);
        shipper.detach(&now).await.unwrap();
        assert_eq!(lacks_with(&o, "a", &["own", "later"], &*codec).await, None, "unloaded: {unloaded}");
        assert!(persist::read_manifest(&o, "a").await.unwrap().unwrap().snapshots.is_empty(), "unloaded: {unloaded}");
    }
}

/// The keys of `db`, sorted.
fn names(db: &Database) -> Vec<String> {
    let Reply::Array(keys) = run(db, &mut Client::new(1), "KEYS *") else { panic!("KEYS") };
    let mut keys: Vec<_> = keys.into_iter().map(|k| match k { Reply::Bulk(k) => String::from_utf8(k.to_vec()).unwrap(), k => panic!("{k:?}") }).collect();
    keys.sort();
    keys
}

/// `db` ("a", which `shipper` stores) becomes a copy of another server, and is written to after that.
async fn becomes_a_copy(shipper: &Arc<Shipper>, db: &Arc<Database>) {
    let fresh = Database::new("a", Config::default(), 1);
    assert_eq!(run(&fresh, &mut Client::new(1), "SET copied v"), Reply::Ok);
    let own = db.clone();
    assert!(shipper.replace(db, fresh, |_| true, move || own.copied(77)).await.unwrap());
    assert_eq!(run(db, &mut Client::new(1), "SET later v"), Reply::Ok);
    shipper.flush().await.unwrap();
}

/// Whoever reads a database (a branch of it, a load) while it becomes a copy of another server, or while
/// it's deleted, gets what it was or what it is, or an error once it's gone: never some of both, and never
/// an empty one. The reader is stopped wherever it waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_database_read_while_it_changes_is_one_or_the_other() {
    let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(redis_server::RdbCodec);
    for deleted in [false, true] {
        for turns in 0.. {
            let o = objects("read-while");
            let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
            let db = Database::new("a", Config::default(), 1);
            shipper.attach(&db, Default::default()).await.unwrap();
            assert_eq!(run(&db, &mut Client::new(1), "SET own v"), Reply::Ok);
            shipper.flush().await.unwrap();
            let back = Database::new("b", Config::default(), 1);
            let mut read = Box::pin(persist::restore_at(&o, "a", &back, Until::LATEST, Some(&*codec)));
            let ended = waits(read.as_mut(), turns).await;
            if !ended {
                if deleted {
                    o.delete(&persist::manifest_key("a")).await.unwrap();
                } else {
                    becomes_a_copy(&shipper, &db).await;
                }
                match read.await {
                    // (Gone before it was looked at: there's no such database.)
                    Ok(_) if deleted && turns == 0 => assert!(names(&back).len() <= 1),
                    Ok(_) if deleted => assert_eq!(names(&back), ["own"], "deleted at {turns}"),
                    Ok(_) => assert!([&["own"][..], &["copied", "later"]].contains(&&names(&back).iter().map(String::as_str).collect::<Vec<_>>()[..]), "at {turns}: {:?}", names(&back)),
                    Err(e) => assert!(deleted, "at {turns}: {e:#}"),
                }
            }
            if ended {
                assert!(turns > 3, "the reader hardly waited");
                break;
            }
        }
    }
}

/// The same for a replica that follows it through object storage, at each moment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_of_a_database_that_becomes_a_copy_is_one_or_the_other() {
    let codec: Arc<dyn persist::SnapshotCodec> = Arc::new(redis_server::RdbCodec);
    for turns in 0..16 {
        let o = objects("tail-while");
        let shipper = Shipper::start("n1", o.clone(), ShipperConfig { codec: Some(codec.clone()), ..cfg() }).await.unwrap();
        let db = Database::new("a", Config::default(), 1);
        shipper.attach(&db, Default::default()).await.unwrap();
        assert_eq!(run(&db, &mut Client::new(1), "SET own v"), Reply::Ok);
        shipper.flush().await.unwrap();
        let ro = Database::new("ro", Config::default(), 1);
        let m = persist::restore_at(&o, "a", &ro, Until::LATEST, Some(&*codec)).await.unwrap();
        let f = redis_server::repl::Follower::with_codec(ro.clone(), Some(codec.clone()));
        f.started_from(&m);
        let mut tail = Box::pin(f.clone().tail_storage(o.clone(), "a".into(), Duration::from_millis(1)));
        assert!(!waits(tail.as_mut(), turns).await);
        becomes_a_copy(&shipper, &db).await;
        let mut seen = Vec::new();
        let all = std::future::poll_fn(|cx| {
            assert!(tail.as_mut().poll(cx).is_pending());
            let now = names(&ro);
            if seen.last() != Some(&now) {
                seen.push(now);
            }
            if seen.last().unwrap() == &["copied", "later"] { Poll::Ready(()) } else { Poll::Pending }
        });
        let done = tokio::time::timeout(Duration::from_secs(20), all).await;
        done.unwrap_or_else(|_| panic!("stopped at {turns}: never the copy"));
        assert!(seen.iter().all(|s| s == &["own"] || s == &["copied", "later"]), "stopped at {turns}: {seen:?}");
    }
}

/// The wait before something goes is whole, however long the pass took that found it: it counts from
/// when the manifests were read.
#[tokio::test]
async fn a_long_pass_doesnt_shorten_the_wait() {
    const WAIT: Duration = Duration::from_millis(1500);
    let o = pg_storage::pages::slow("/manifest.json", WAIT);
    assert!(persist::create_manifest(&o, "main", &persist::Manifest::default()).await.unwrap());
    o.put("redis/seg/gone/0000000000000001.zst", bytes::Bytes::from_static(b"x")).await.unwrap();
    // (Every pass reads the manifest again, so each takes as long as the wait.)
    for deleted in [0, 0, 1] {
        assert_eq!(persist::collect_garbage(&o, WAIT, |_| None).await.unwrap().deleted, deleted);
    }
}
