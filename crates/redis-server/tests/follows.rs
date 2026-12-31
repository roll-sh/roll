//! Whom a database follows (REPLICAOF) is kept with it: it goes on following after its stay on a server.

use bytes::Bytes;
use redis_engine::{Client, Config, Reply};
use redis_server::client::RespClient;
use redis_server::follows::Seal;
use redis_server::node::{DbSpec, Node, NodeConfig, StaticCatalog};
use redis_server::persist::{self, Objects, Shipper, ShipperConfig, Until};
use redis_server::{Database, Directory, serve_tcp};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

/// Not a cipher, but nothing is in the clear, and it's bound to its database and to a key.
struct Key(u8);
impl Seal for Key {
    fn seal(&self, db: &str, plain: &[u8]) -> String {
        [&[self.0], db.as_bytes(), b":", plain].concat().iter().map(|b| format!("{:02x}", b ^ 0x5a)).collect()
    }
    fn open(&self, db: &str, sealed: &str) -> Option<Vec<u8>> {
        let raw: Vec<u8> = (0..sealed.len() / 2).map(|i| u8::from_str_radix(&sealed[2 * i..2 * i + 2], 16).unwrap() ^ 0x5a).collect();
        raw.strip_prefix(&[self.0])?.strip_prefix(db.as_bytes())?.strip_prefix(b":").map(<[u8]>::to_vec)
    }
}

async fn node(name: &str, o: &Objects, key: Option<u8>) -> (SocketAddr, Arc<Node>) {
    let seal = key.map(|k| Arc::new(Key(k)) as Arc<dyn Seal>);
    let cfg = ShipperConfig { flush_interval: Duration::from_millis(100), codec: Some(Arc::new(redis_server::RdbCodec)), seal, ..Default::default() };
    let catalog = Arc::new(StaticCatalog::default());
    for id in ["a", "b"] {
        catalog.insert(DbSpec::new(id, "p"));
    }
    catalog.insert(DbSpec { replica_of: Some("a".into()), ..DbSpec::new("ro", "p") });
    let node = Node::new(catalog, Some(Shipper::start(name, o.clone(), cfg).await.unwrap()), NodeConfig { idle_timeout: None, ..Default::default() });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let dir: Arc<dyn Directory> = node.clone();
    tokio::spawn(serve_tcp(l, dir));
    (at, node)
}

async fn client(at: SocketAddr, id: &str) -> RespClient {
    let mut c = RespClient::connect(at).await.unwrap();
    assert_eq!(c.cmd(["AUTH", &format!("{id}_p")]).await.unwrap(), Reply::Ok);
    c
}

/// A server outside, which asks for a password.
async fn outside() -> (Arc<Database>, SocketAddr) {
    let db = Database::new("outside", Config::default(), 1);
    let at = redis_server::start_single(db.clone(), Some("their-password".into())).await.unwrap();
    set(&db, "first");
    (db, at)
}

fn set(db: &Database, key: &str) {
    let args = ["SET", key, "v"].map(|s| Bytes::copy_from_slice(s.as_bytes()));
    assert_eq!(db.engine(0).call(&mut Client::new(1), &args).unwrap_reply(), Reply::Ok);
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

fn follows(db: &Database) -> bool {
    db.upstream.lock().as_ref().and_then(|u| u.follower.upgrade()).is_some_and(|f| f.connected.load(SeqCst))
}

async fn replicaof(c: &mut RespClient, at: SocketAddr) -> Reply {
    assert_eq!(c.cmd(["CONFIG", "SET", "masterauth", "their-password"]).await.unwrap(), Reply::Ok);
    c.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap()
}

/// After it was unloaded, on the same node or another one, or after its node was gone: it's read-only from
/// the first client on, and gets what its primary has by then. What others make of it follows nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_database_goes_on_following_after_its_stay() {
    let o = persist::test_objects("follows");
    let (out, up) = outside().await;
    let (at, n1) = node("n1", &o, Some(1)).await;
    let mut c = client(at, "a").await;
    assert_eq!(replicaof(&mut c, up).await, Reply::Ok);
    until("the link", || follows(&n1.get_loaded("a").unwrap())).await;
    drop(c);
    let (at2, n2) = node("n2", &o, Some(1)).await;
    for (at, node, before, how) in [(at, &n1, None, "again"), (at2, &n2, Some(&n1), "elsewhere"), (at, &n1, None, "after a crash")] {
        if how == "after a crash" {
            // (Taken over while its owner has it.)
        } else {
            before.unwrap_or(node).evict("a").await.unwrap();
        }
        set(&out, how);
        let mut c = client(at, "a").await;
        assert!(matches!(c.cmd(["SET", "mine", "v"]).await.unwrap(), Reply::Error(e) if e.starts_with("READONLY")), "{how}");
        let db = node.get_loaded("a").unwrap();
        until(how, || follows(&db) && db.total_keys() == out.total_keys()).await;
    }
    // A branch, and what a restore leaves, are nobody's replicas.
    n1.branch("a", "b", Until::LATEST).await.unwrap();
    assert_eq!(client(at, "b").await.cmd(["SET", "mine", "v"]).await.unwrap(), Reply::Ok);
    let archive = n1.restore_in_place("a", Until::LATEST, None, 86_400_000).await.unwrap();
    assert!(persist::read_manifest(&o, &archive).await.unwrap().unwrap().follows.is_none());
    assert_eq!(client(at, "a").await.cmd(["SET", "mine", "v"]).await.unwrap(), Reply::Ok);
}

/// NO ONE, answered, holds: whatever happens to the node then, and whatever was written after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_database_that_stopped_following_never_does_again() {
    let (out, up) = outside().await;
    for round in 0..4 {
        let o = persist::test_objects("no-one");
        let (at, n1) = node("n1", &o, Some(1)).await;
        let mut c = client(at, "a").await;
        assert_eq!(replicaof(&mut c, up).await, Reply::Ok);
        tokio::time::sleep(Duration::from_millis(round * 9)).await;
        // In one go: what comes after it finds a primary.
        for cmd in [&["REPLICAOF", "NO", "ONE"][..], &["SET", "mine", "v"], &["WAITAOF", "1", "0", "0"]] {
            c.send(cmd.iter().copied()).await.unwrap();
        }
        assert_eq!((c.read().await.unwrap(), c.read().await.unwrap()), (Reply::Ok, Reply::Ok), "round {round}");
        assert_eq!(c.read().await.unwrap(), Reply::Array(vec![Reply::Int(1), Reply::Int(0)]));
        set(&out, &format!("later{round}"));
        // Its node is gone, as far as anybody can tell.
        let (at2, n2) = node("n2", &o, Some(1)).await;
        let mut c = client(at2, "a").await;
        assert_eq!(c.cmd(["GET", "mine"]).await.unwrap(), Reply::bulk(b"v"), "round {round}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let db = n2.get_loaded("a").unwrap();
        assert!(db.upstream.lock().is_none());
        assert_eq!(c.cmd(["GET", "mine"]).await.unwrap(), Reply::bulk(b"v"), "round {round}");
        drop(n1);
    }
}

/// Storing whom a database follows holds up everybody's writes on the server for a moment. Who changes it
/// without a break waits in between, and nobody else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whom_it_follows_changes_once_a_second() {
    let o = persist::test_objects("pace");
    let (at, _n) = node("n1", &o, Some(1)).await;
    let mut c = client(at, "a").await;
    let began = std::time::Instant::now();
    for port in ["1", "2", "3"] {
        assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", port]).await.unwrap(), Reply::Ok);
    }
    assert!(began.elapsed() >= Duration::from_secs(2), "{:?}", began.elapsed());
    let began = std::time::Instant::now();
    assert_eq!(client(at, "b").await.cmd(["REPLICAOF", "127.0.0.1", "1"]).await.unwrap(), Reply::Ok);
    assert!(began.elapsed() < Duration::from_millis(900), "{:?}", began.elapsed());
}

/// Another server's password is nowhere in storage, and whoever can't open it doesn't make the database a
/// primary by that. Without a key nothing is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whom_it_follows_is_sealed() {
    let (_out, up) = outside().await;
    for key in [Some(1), None] {
        let o = persist::test_objects("sealed");
        let (at, n) = node("n1", &o, key).await;
        let mut c = client(at, "a").await;
        assert_eq!(replicaof(&mut c, up).await, Reply::Ok);
        until("the link", || follows(&n.get_loaded("a").unwrap())).await;
        n.evict("a").await.unwrap();
        for (k, _) in o.list("redis/").await.unwrap() {
            let raw = o.get(&k).await.unwrap().unwrap();
            let raw = zstd::decode_all(&raw[..]).unwrap_or(raw.to_vec());
            assert!(!raw.windows(14).any(|w| w == b"their-password"), "{k}");
        }
        assert_eq!(persist::read_manifest(&o, "a").await.unwrap().unwrap().follows.is_some(), key.is_some());
        let (at, _n) = node("n2", &o, Some(2)).await;
        let mut c = client(at, "a").await;
        let Reply::Bulk(info) = c.cmd(["INFO", "replication"]).await.unwrap() else { panic!("INFO") };
        let info = String::from_utf8_lossy(&info).into_owned();
        assert_eq!(info.contains("role:slave") && info.contains("can't be read here"), key.is_some(), "{info}");
        assert_eq!(c.cmd(["REPLICAOF", "NO", "ONE"]).await.unwrap(), Reply::Ok);
        assert_eq!(c.cmd(["SET", "mine", "v"]).await.unwrap(), Reply::Ok);
    }
}

/// A read replica of a roll database stays that one's: nobody makes it follow somebody else, or nobody,
/// and it says whom to follow instead of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_replica_stays_its_databases() {
    let o = persist::test_objects("managed");
    let (at, n) = node("n1", &o, Some(1)).await;
    assert_eq!(client(at, "a").await.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
    let mut c = client(at, "ro").await;
    for cmd in [&["REPLICAOF", "NO", "ONE"][..], &["REPLICAOF", "203.0.113.1", "6379"]] {
        assert!(matches!(c.cmd(cmd.iter().copied()).await.unwrap(), Reply::Error(e) if e.contains("managed")), "{cmd:?}");
    }
    assert!(matches!(c.cmd(["SET", "k", "2"]).await.unwrap(), Reply::Error(e) if e.starts_with("READONLY")));
    let id = n.get_loaded("ro").unwrap().replid.lock().clone();
    for cmd in [&["PSYNC", "?", "-1"][..], &["PSYNC", &id, "1", "FAILOVER"]] {
        assert!(matches!(client(at, "ro").await.cmd(cmd.iter().copied()).await.unwrap(), Reply::Error(e) if e.contains("read replica of the database a")), "{cmd:?}");
    }
    assert!(matches!(c.cmd(["SET", "k", "2"]).await.unwrap(), Reply::Error(e) if e.starts_with("READONLY")));
}

/// A primary that comes back without its data, or another server at its address, doesn't take the place of
/// what the database has: not in the same stay, not after another load. Whoever asks for it once more gets it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_primary_that_lost_its_data_takes_nothing_away() {
    for (theirs, why) in [(None, "the primary is empty"), (Some("other"), "none of the keys")] {
        // (That many keys that stay say something.)
        for loaded_again in [false, true] {
            let case = format!("{why}, loaded again: {loaded_again}");
            let o = persist::test_objects("empty");
            let (out, up) = outside().await;
            (0..120).for_each(|i| set(&out, &format!("key{i}")));
            let (at, n) = node("n1", &o, Some(1)).await;
            assert_eq!(replicaof(&mut client(at, "a").await, up).await, Reply::Ok);
            let mut db = n.get_loaded("a").unwrap();
            until("the link", || follows(&db)).await;
            if loaded_again {
                n.evict("a").await.unwrap();
            }
            // Started again, without its data.
            {
                let mut e = out.engine(0);
                e.flush_all();
                if let Some(k) = theirs {
                    let _ = e.call(&mut Client::new(1), &["SET".into(), k.into(), "v".into()]);
                }
                // (Nobody is told.)
                e.take_effects();
            }
            *out.replid.lock() = redis_server::database::new_replid();
            *out.replid2.lock() = None;
            out.replicas_reset.notify_waiters();
            let mut c = client(at, "a").await;
            db = n.get_loaded("a").unwrap();
            let refused = |db: &Database| db.upstream.lock().as_ref().and_then(|u| u.follower.upgrade()).and_then(|f| f.refused.lock().clone());
            until(&case, || refused(&db).is_some()).await;
            assert!(refused(&db).unwrap().contains(why), "{case}: {:?}", refused(&db));
            assert_eq!(c.cmd(["GET", "first"]).await.unwrap(), Reply::bulk(b"v"), "{case}");
            assert_eq!(replicaof(&mut c, up).await, Reply::Ok);
            until(&case, || follows(&db) && db.total_keys() == theirs.iter().len()).await;
        }
    }
}

/// What a cache holds is all other keys after a while, and a server that was emptied is empty: neither is
/// another server by that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_primary_whose_keys_come_and_go_stays_the_same() {
    for restarted in [false, true] {
        let o = persist::test_objects("cache");
        let (out, up) = outside().await;
        let (at, n) = node("n1", &o, Some(1)).await;
        assert_eq!(replicaof(&mut client(at, "a").await, up).await, Reply::Ok);
        until("the link", || follows(&n.get_loaded("a").unwrap())).await;
        n.evict("a").await.unwrap();
        out.engine(0).flush_all();
        if restarted {
            // (Another history, and a few keys.)
            *out.replid.lock() = redis_server::database::new_replid();
            *out.replid2.lock() = None;
            set(&out, "other");
        }
        client(at, "a").await;
        let db = n.get_loaded("a").unwrap();
        until(&format!("the same server, restarted: {restarted}"), || follows(&db) && db.total_keys() == usize::from(restarted)).await;
    }
}

/// REPLICAOF that couldn't be stored, as far as the node can tell, while it was: it isn't done, and what's
/// acknowledged after that isn't replaced by anybody's data, whatever happens to the node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whom_it_follows_isnt_stored_by_a_failure() {
    let (_out, up) = outside().await;
    let dir = std::env::temp_dir().join(format!("roll-redis-follow-fails-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let o = Objects::new(&pg_storage::StorageConfig::Local(dir.clone())).unwrap();
    let (at, n1) = node("n1", &o, Some(1)).await;
    let mut c = client(at, "a").await;
    assert_eq!(c.cmd(["SET", "own", "v"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["WAITAOF", "1", "0", "0"]).await.unwrap(), Reply::Array(vec![Reply::Int(1), Reply::Int(0)]));
    // Storage takes no manifest.
    let manifests = dir.join("redis/db/a");
    let aside = dir.join("aside");
    std::fs::rename(&manifests, &aside).unwrap();
    std::fs::write(&manifests, b"").unwrap();
    assert!(matches!(replicaof(&mut c, up).await, Reply::Error(e) if e.contains("isn't done")));
    std::fs::remove_file(&manifests).unwrap();
    std::fs::rename(&aside, &manifests).unwrap();
    // The write had gone through, and only its answer was lost.
    let stored = persist::read_manifest(&o, "a").await.unwrap().unwrap();
    let whom = Key(1).seal("a", format!(r#"{{"host":"127.0.0.1","port":{},"pass":"their-password"}}"#, up.port()).as_bytes());
    assert!(persist::replace_manifest(&o, "a", &persist::Manifest { follows: Some(whom), ..stored }).await.unwrap());
    // It's a primary, and says that what it's given is stored.
    assert_eq!(c.cmd(["SET", "mine", "v"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["WAITAOF", "1", "0", "0"]).await.unwrap(), Reply::Array(vec![Reply::Int(1), Reply::Int(0)]));
    // The node is gone.
    let (at, n2) = node("n2", &o, Some(1)).await;
    let mut c = client(at, "a").await;
    assert!(n2.get_loaded("a").unwrap().upstream.lock().is_none(), "it follows whom it wasn't to follow");
    for k in ["own", "mine"] {
        assert_eq!(c.cmd(["GET", k]).await.unwrap(), Reply::bulk(b"v"), "{k}");
    }
    drop(n1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A server from before this one leaves out of the manifest whom the database follows. Following ends there,
/// and nobody begins again with it later, over what was written since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn following_ends_on_an_older_server() {
    let o = persist::test_objects("older");
    let (_out, up) = outside().await;
    let (at, n) = node("n1", &o, Some(1)).await;
    assert_eq!(replicaof(&mut client(at, "a").await, up).await, Reply::Ok);
    until("the link", || follows(&n.get_loaded("a").unwrap())).await;
    n.evict("a").await.unwrap();
    // As one writes it that doesn't know the field.
    let m = persist::read_manifest(&o, "a").await.unwrap().unwrap();
    assert!(m.follows.is_some());
    assert!(persist::replace_manifest(&o, "a", &persist::Manifest { follows: None, ..m }).await.unwrap());
    for _ in 0..2 {
        let mut c = client(at, "a").await;
        assert_eq!(c.cmd(["SET", "mine", "v"]).await.unwrap(), Reply::Ok);
        assert!(n.get_loaded("a").unwrap().upstream.lock().is_none());
        drop(c);
        n.evict("a").await.unwrap();
    }
}

/// FAILOVER hands a database over to a replica outside: it follows that one, also after its stay, and says
/// so in its manifest only once the other has taken over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_a_failover_it_goes_on_following_the_target() {
    let o = persist::test_objects("failover");
    let (at, n) = node("n1", &o, Some(1)).await;
    let mut c = client(at, "a").await;
    assert_eq!(c.cmd(["SET", "own", "v"]).await.unwrap(), Reply::Ok);
    let out = Database::new("outside", Config::default(), 1);
    out.start_cron();
    let up = redis_server::start_single(out.clone(), None).await.unwrap();
    let mut x = RespClient::connect(up).await.unwrap();
    assert_eq!(x.cmd(["CONFIG", "SET", "masterauth", "a_p"]).await.unwrap(), Reply::Ok);
    assert_eq!(x.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap(), Reply::Ok);
    until("the target follows", || follows(&out) && out.total_keys() == 1).await;
    let db = n.get_loaded("a").unwrap();
    assert!(persist::read_manifest(&o, "a").await.unwrap().unwrap().follows.is_none());
    let r = c.cmd(["FAILOVER", "TO", "127.0.0.1", &up.port().to_string(), "TIMEOUT", "10000"]).await.unwrap();
    assert_eq!(r, Reply::Ok);
    until("handed over", || out.upstream.lock().is_none() && follows(&db)).await;
    n.evict("a").await.unwrap();
    assert!(persist::read_manifest(&o, "a").await.unwrap().unwrap().follows.is_some());
    set(&out, "after");
    client(at, "a").await;
    let db = n.get_loaded("a").unwrap();
    until("goes on", || follows(&db) && db.total_keys() == 2).await;
}
