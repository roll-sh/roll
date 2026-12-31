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
    let node = Node::new(catalog, Some(Shipper::start(name, o.clone(), cfg).await.unwrap()), NodeConfig { idle_timeout: None, copies: Some(redis_server::copies::Copies::new(0)), ..Default::default() });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let dir: Arc<dyn Directory> = node.clone();
    tokio::spawn(serve_tcp(l, dir));
    (at, node)
}

async fn client(at: SocketAddr, id: &str) -> RespClient {
    let mut c = RespClient::connect(at).await.unwrap();
    loop {
        match c.cmd(["AUTH", &format!("{id}_p")]).await.unwrap() {
            // (Its last node still writes: once more, as clients do.)
            Reply::Error(e) if e.starts_with("LOADING") => tokio::time::sleep(Duration::from_millis(20)).await,
            r => {
                assert_eq!(r, Reply::Ok);
                return c;
            }
        }
    }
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
        let m = persist::read_manifest(&o, "a").await.unwrap().unwrap();
        assert_eq!((m.follows.is_some(), m.position.is_some()), (key.is_some(), key.is_some()));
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
        // More than its backlog keeps: going on isn't possible, and all of its data comes.
        for i in 0..600 {
            let args = ["SET".into(), format!("big{i}").into(), vec![b'x'; 20_000].into()];
            assert_eq!(out.engine(0).call(&mut Client::new(1), &args).unwrap_reply(), Reply::Ok);
        }
        assert_eq!(out.engine(0).call(&mut Client::new(1), &["FLUSHALL".into()]).unwrap_reply(), Reply::Ok);
        let copies = out.io.sync_full.load(SeqCst);
        if restarted {
            // (Another history, and a few keys.)
            *out.replid.lock() = redis_server::database::new_replid();
            *out.replid2.lock() = None;
            set(&out, "other");
        }
        client(at, "a").await;
        let db = n.get_loaded("a").unwrap();
        until(&format!("the same server, restarted: {restarted}"), || follows(&db) && db.total_keys() == usize::from(restarted)).await;
        assert_eq!(out.io.sync_full.load(SeqCst), copies + 1);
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
    // As one writes it that doesn't know the field. (Where the database was in the other's stream is no use then.)
    let m = persist::read_manifest(&o, "a").await.unwrap().unwrap();
    assert!(m.follows.is_some() && m.position.is_some());
    assert!(persist::replace_manifest(&o, "a", &persist::Manifest { follows: None, ..m }).await.unwrap());
    for _ in 0..2 {
        let mut c = client(at, "a").await;
        assert_eq!(c.cmd(["SET", "mine", "v"]).await.unwrap(), Reply::Ok);
        assert!(n.get_loaded("a").unwrap().upstream.lock().is_none());
        drop(c);
        n.evict("a").await.unwrap();
        assert!(persist::read_manifest(&o, "a").await.unwrap().unwrap().position.is_none());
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

/// After a load the database goes on where its log ends, in the logical database its primary's stream is in
/// there: no copy is made, however its stay ended. What it missed comes after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn it_goes_on_without_a_copy() {
    let (out, up) = outside().await;
    let copies = || out.io.sync_full.load(SeqCst);
    // The primary writes to one logical database, and names it once.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = tokio::spawn({
        let (out, stop) = (out.clone(), stop.clone());
        async move {
            let mut c = Client::new(9);
            for n in 0.. {
                if stop.load(SeqCst) {
                    return;
                }
                if n % 700 == 0 {
                    let db = (1 + n / 700 % 3).to_string();
                    let _ = out.engine(0).call(&mut c, &["SELECT".into(), db.into()]);
                }
                let set = ["SET".into(), format!("n{n}").into(), "v".into()];
                // (Its node may go in the middle of a transaction, too.)
                if n % 5 == 0 {
                    for cmd in [&["MULTI".into()][..], &set, &["INCR".into(), "count".into()], &["EXEC".into()]] {
                        let _ = out.engine(0).call(&mut c, cmd);
                    }
                } else {
                    let _ = out.engine(0).call(&mut c, &set);
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    });
    let o = persist::test_objects("goes-on");
    let (at, mut n) = node("n0", &o, Some(1)).await;
    assert_eq!(replicaof(&mut client(at, "a").await, up).await, Reply::Ok);
    until("the link", || follows(&n.get_loaded("a").unwrap())).await;
    let first = copies();
    let (mut before, mut last) = (Vec::new(), at);
    for round in 0..16u64 {
        tokio::time::sleep(Duration::from_millis(round * 17 % 90)).await;
        // Every other time its node is gone without a word, as far as the next one can tell.
        if round % 2 == 0 {
            n.evict("a").await.unwrap();
        }
        let (at, next) = node(&format!("n{}", round + 1), &o, Some(1)).await;
        client(at, "a").await;
        last = at;
        before.push(std::mem::replace(&mut n, next));
        let db = n.get_loaded("a").unwrap();
        until(&format!("round {round}"), || follows(&db)).await;
    }
    stop.store(true, SeqCst);
    writer.await.unwrap();
    let db = n.get_loaded("a").unwrap();
    until("all of it", || db.repl_offset() == out.repl_offset()).await;
    assert_eq!(state(&db), state(&out));
    assert_eq!(copies(), first, "a copy was made");
    // After NO ONE nothing says where it was: what's written then isn't the primary's.
    assert_eq!(client(last, "a").await.cmd(["REPLICAOF", "NO", "ONE"]).await.unwrap(), Reply::Ok);
    assert!(persist::read_manifest(&o, "a").await.unwrap().unwrap().position.is_none());
}

/// The keys of each logical database, and their values.
fn state(db: &Database) -> Vec<String> {
    let mut all = Vec::new();
    let mut c = Client::new(1);
    let mut call = |args: &[Bytes]| db.engine(0).call(&mut c, args).unwrap_reply();
    for i in 0..5 {
        assert_eq!(call(&["SELECT".into(), i.to_string().into()]), Reply::Ok);
        let Reply::Array(keys) = call(&["KEYS".into(), "*".into()]) else { panic!("KEYS") };
        for k in keys {
            let Reply::Bulk(k) = k else { panic!("{k:?}") };
            all.push(format!("{i} {k:?} {:?}", call(&["GET".into(), k.clone()])));
        }
    }
    all.sort();
    all
}

/// The logical database its primary's stream is in is known after any load, also one that couldn't tell whom
/// the database follows: a snapshot from then is where the next one goes on from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn it_goes_on_in_the_right_logical_database() {
    let (out, up) = outside().await;
    let o = persist::test_objects("selected");
    let (at, n1) = node("n1", &o, Some(1)).await;
    assert_eq!(replicaof(&mut client(at, "a").await, up).await, Reply::Ok);
    until("the link", || follows(&n1.get_loaded("a").unwrap())).await;
    // From here on it's in 3, and doesn't say so again.
    let mut writer = Client::new(7);
    let mut write = |args: &[&str]| {
        let args: Vec<Bytes> = args.iter().map(|a| Bytes::copy_from_slice(a.as_bytes())).collect();
        assert_eq!(out.engine(0).call(&mut writer, &args).unwrap_reply(), Reply::Ok);
    };
    write(&["SELECT", "3"]);
    write(&["SET", "one", "v"]);
    let db = n1.get_loaded("a").unwrap();
    until("the first", || db.repl_offset() == out.repl_offset()).await;
    n1.evict("a").await.unwrap();
    // Another key: it can't tell whom.
    let (at, n2) = node("n2", &o, Some(2)).await;
    let mut c = client(at, "a").await;
    let db = n2.get_loaded("a").unwrap();
    assert!(n2.shipper.as_ref().unwrap().snapshot(&db, i64::MAX).await.unwrap().is_some());
    // Somebody says whom, and nothing comes from there before the database moves on.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    assert_eq!(replicaof(&mut c, silent.local_addr().unwrap()).await, Reply::Ok);
    drop(c);
    n2.evict("a").await.unwrap();
    let (at, n3) = node("n3", &o, Some(2)).await;
    let mut c = client(at, "a").await;
    let copies = out.io.sync_full.load(SeqCst);
    assert_eq!(replicaof(&mut c, up).await, Reply::Ok);
    let db = n3.get_loaded("a").unwrap();
    until("the link", || follows(&db)).await;
    write(&["SET", "two", "v"]);
    until("the second", || db.repl_offset() == out.repl_offset()).await;
    assert_eq!(state(&db), state(&out));
    assert_eq!(out.io.sync_full.load(SeqCst), copies, "a copy was made");
}

/// A server that answers a PSYNC with that, and nothing comes after it. Tells when it was asked.
async fn answers_once(psync: &'static str) -> (SocketAddr, tokio::sync::oneshot::Receiver<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let (tell, asked) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let (mut got, mut buf) = (Vec::new(), [0; 4096]);
        loop {
            let n = s.read(&mut buf).await.unwrap();
            got.extend_from_slice(&buf[..n]);
            if got.windows(5).any(|w| w == b"PSYNC") {
                break;
            }
            s.write_all(b"+OK\r\n").await.unwrap();
        }
        s.write_all(format!("{psync}\r\n").as_bytes()).await.unwrap();
        tell.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    (at, asked)
}

/// Whose primary has only to send what comes next needs no turn, or no longer: there's no copy, and the link
/// is up for as long as it likes. Following another server of the same history, it doesn't wait for one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_takes_no_copy_has_no_turn() {
    let (out, up) = outside().await;
    for known in [false, true] {
        let o = persist::test_objects("no-turn");
        let (at, n) = node("n1", &o, Some(1)).await;
        let mut a = client(at, "a").await;
        let db = n.get_loaded("a").unwrap();
        let held = if known {
            assert_eq!(replicaof(&mut a, up).await, Reply::Ok);
            until("the link", || follows(&db)).await;
            // Somebody else's copy takes all the room, and doesn't end.
            let (silent, asked) = answers_once("+FULLRESYNC aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0").await;
            let mut b = client(at, "b").await;
            assert_eq!(b.cmd(["REPLICAOF", "127.0.0.1", &silent.port().to_string()]).await.unwrap(), Reply::Ok);
            asked.await.unwrap();
            // The same history, at another address.
            let sibling = Database::new("sibling", Config::default(), 1);
            sibling.engine(0).cfg.masterauth = "their-password".into();
            let there = redis_server::start_single(sibling.clone(), Some("their-password".into())).await.unwrap();
            let f = redis_server::repl::psync::follow(&sibling, up.ip().to_string(), up.port(), 0);
            until("the sibling", || f.connected.load(SeqCst)).await;
            assert_eq!(replicaof(&mut a, there).await, Reply::Ok);
            set(&out, "through the sibling");
            until("its write", || follows(&db) && db.total_keys() == out.total_keys()).await;
            Some(b)
        } else {
            let (goes_on, asked) = answers_once("+CONTINUE aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").await;
            assert_eq!(a.cmd(["REPLICAOF", "127.0.0.1", &goes_on.port().to_string()]).await.unwrap(), Reply::Ok);
            asked.await.unwrap();
            until("the link", || follows(&db)).await;
            assert_eq!(replicaof(&mut client(at, "b").await, up).await, Reply::Ok);
            let other = n.get_loaded("b").unwrap();
            until("the other's turn", || follows(&other)).await;
            None
        };
        drop(held);
    }
}

/// Copies take turns on a node. Whoever waits asks nobody for a copy yet, says so, and has its turn when the
/// one before is done, or stops.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copies_take_turns() {
    let o = persist::test_objects("turns");
    let (at, n) = node("n1", &o, Some(1)).await;
    let (silent, asked) = answers_once("+FULLRESYNC aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0").await;
    let mut a = client(at, "a").await;
    assert_eq!(a.cmd(["REPLICAOF", "127.0.0.1", &silent.port().to_string()]).await.unwrap(), Reply::Ok);
    asked.await.unwrap();
    let (out, up) = outside().await;
    let mut b = client(at, "b").await;
    assert_eq!(replicaof(&mut b, up).await, Reply::Ok);
    let db = n.get_loaded("b").unwrap();
    until("it waits", || redis_server::repl::psync::waits(&db)).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let Reply::Bulk(info) = b.cmd(["INFO", "replication"]).await.unwrap() else { panic!("INFO") };
    let info = String::from_utf8_lossy(&info).into_owned();
    assert!(info.contains("master_sync_waits:") && info.contains("master_link_status:down"), "{info}");
    assert_eq!(out.io.sync_full.load(SeqCst), 0, "nobody was asked");
    assert_eq!(a.cmd(["REPLICAOF", "NO", "ONE"]).await.unwrap(), Reply::Ok);
    until("its turn", || follows(&db) && db.total_keys() == 1).await;
    assert!(!redis_server::repl::psync::waits(&db));
}

/// What the primary runs in one go (a transaction, a script) comes as `MULTI`, its commands and `EXEC`. The
/// link can end between any two of them. It's applied once all of it is there, so what comes after the load is
/// all of it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transaction_cut_in_the_middle_is_whole_after_a_load() {
    let (out, up) = outside().await;
    let o = persist::test_objects("cut");
    // (With something before it, in another logical database than it ends in.)
    let first = [&["SELECT", "0"][..], &["SET", "zero", "v"]];
    let all = [&["MULTI"][..], &["SET", "one", "v"], &["INCR", "count"], &["SELECT", "2"], &["SET", "two", "v"], &["EXEC"]];
    let send = |cmds: &[&[&str]]| {
        let mut raw = bytes::BytesMut::new();
        for c in cmds {
            redis_proto::encode_command(c.iter().map(|a| a.as_bytes()), &mut raw);
        }
        out.publish_bytes(raw.freeze(), 0);
    };
    let (mut at, mut n) = node("n0", &o, Some(1)).await;
    assert_eq!(replicaof(&mut client(at, "a").await, up).await, Reply::Ok);
    until("the link", || follows(&n.get_loaded("a").unwrap())).await;
    let copies = out.io.sync_full.load(SeqCst);
    let mut before = state(&n.get_loaded("a").unwrap());
    for cut in 1..all.len() {
        send(&[&first, &all[..cut]].concat());
        let db = n.get_loaded("a").unwrap();
        // Nobody sees a part of it, and the position is where it begins.
        until("what's before it", || state(&db).iter().any(|k| k.contains("zero"))).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        before.push("0 b\"zero\" Bulk(b\"v\")".into());
        before.sort();
        before.dedup();
        assert_eq!((&state(&db), db.repl_offset() < out.repl_offset()), (&before, true), "cut after {cut}");
        n.evict("a").await.unwrap();
        send(&all[cut..]);
        (at, n) = node(&format!("n{cut}"), &o, Some(1)).await;
        client(at, "a").await;
        let db = n.get_loaded("a").unwrap();
        until("the rest", || follows(&db) && db.repl_offset() == out.repl_offset()).await;
        let count = format!("0 b\"count\" Bulk(b\"{cut}\")");
        assert_eq!(state(&db), [&count, "0 b\"first\" Bulk(b\"v\")", "0 b\"one\" Bulk(b\"v\")", "0 b\"zero\" Bulk(b\"v\")", "2 b\"two\" Bulk(b\"v\")"], "cut after {cut}");
        before = state(&db);
    }
    assert_eq!(out.io.sync_full.load(SeqCst), copies, "a copy was made");
}
