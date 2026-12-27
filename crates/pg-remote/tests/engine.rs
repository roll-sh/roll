//! pg-engine itself on a directory kept in object storage, killed and taken over in the middle of
//! its work. `ROLL_ENGINE_BIN` names a built `roll-engine`; without it there is nothing to run.

use pg_remote::{Options, Remote};
use pg_storage::{Objects, StorageConfig};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};
use tokio_postgres::{Client, NoTls};

const PREFIX: &str = "pg/ep_1";
const WRITERS: usize = 6;
const ACCOUNTS: i32 = 50;

fn engine_bin() -> Option<PathBuf> {
    let bin = std::env::var_os("ROLL_ENGINE_BIN").map(PathBuf::from);
    if bin.is_none() {
        eprintln!("skipped: ROLL_ENGINE_BIN names no engine");
    }
    bin
}

struct Compute {
    _dir: tempfile::TempDir,
    remote: Arc<Remote>,
    child: Child,
    addr: SocketAddr,
}

impl Compute {
    async fn start(bin: &PathBuf, objects: &Objects) -> Compute {
        let started = Instant::now();
        let dir = tempfile::tempdir().unwrap();
        let remote = Remote::open(objects.clone(), PREFIX, &dir.path().join("data"), Options { checkpoint_records: 200, ..Options::default() }).await.unwrap();
        let restored = started.elapsed();
        let socket = dir.path().join("s");
        tokio::spawn(remote.clone().serve(tokio::net::UnixListener::bind(&socket).unwrap()));
        // (Free for the moment between: nothing else here takes ports.)
        let addr = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let child = Command::new(bin)
            .args(["--listen", &addr.to_string(), "--password", "pw", "--data"])
            .arg(remote.root())
            .env("ROLL_ENGINE_REMOTE", &socket)
            .spawn()
            .unwrap();
        let c = Compute { _dir: dir, remote, child, addr };
        c.connect("postgres").await;
        eprintln!("open: {restored:?} to restore, {:?} to the first connection", started.elapsed());
        c
    }

    async fn try_connect(&self, db: &str) -> Result<Client, tokio_postgres::Error> {
        let (client, conn) = tokio_postgres::connect(&format!("postgres://postgres:pw@{}/{db}", self.addr), NoTls).await?;
        tokio::spawn(conn);
        Ok(client)
    }

    async fn connect(&self, db: &str) -> Client {
        for _ in 0..600 {
            if let Ok(c) = self.try_connect(db).await {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the engine doesn't answer");
    }

    fn signal(&self, signal: i32) {
        // SAFETY: a plain kill(2) of our own child.
        assert_eq!(unsafe { libc::kill(self.child.id() as i32, signal) }, 0);
    }

    async fn stop(mut self) {
        self.signal(libc::SIGINT);
        let status = tokio::task::spawn_blocking(move || {
            let s = self.child.wait().unwrap();
            (s, self)
        });
        let (status, this) = status.await.unwrap();
        assert!(status.success(), "{status}");
        this.remote.close().await.unwrap();
    }
}

impl Drop for Compute {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.remote.fail("killed");
    }
}

fn storage(dir: &tempfile::TempDir) -> Objects {
    Objects::new(&StorageConfig::Local(dir.path().join("bucket"))).unwrap()
}

/// Every commit a client was told of is there after a kill or a takeover, whole, and the indexes
/// say what the tables do.
#[tokio::test(flavor = "multi_thread")]
async fn no_acknowledged_commit_is_lost() {
    let Some(bin) = engine_bin() else { return };
    let dir = tempfile::tempdir().unwrap();
    let objects = storage(&dir);
    let mut rng = StdRng::seed_from_u64(7);
    let acked: Arc<Vec<AtomicI64>> = Arc::new((0..WRITERS).map(|_| AtomicI64::new(0)).collect());

    let mut now = Compute::start(&bin, &objects).await;
    let c = now.connect("postgres").await;
    c.batch_execute(&format!(
        "CREATE TABLE log (w int, n bigint, pad text, PRIMARY KEY (w, n));
         CREATE INDEX log_n ON log (n);
         CREATE TABLE account (id int PRIMARY KEY, balance bigint NOT NULL);
         INSERT INTO account SELECT i, 1000 FROM generate_series(0, {ACCOUNTS} - 1) i;
         CREATE TABLE bulk (a int, b text)"
    ))
    .await
    .unwrap();
    c.batch_execute("CREATE DATABASE other").await.unwrap();
    now.connect("other").await.batch_execute("CREATE TABLE here (x int); INSERT INTO here VALUES (42)").await.unwrap();

    let rounds = std::env::var("ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(10);
    for round in 0..rounds {
        let stop = Arc::new(AtomicBool::new(false));
        let mut work = tokio::task::JoinSet::new();
        for w in 0..WRITERS {
            let (c, acked, stop, seed) = (now.connect("postgres").await, acked.clone(), stop.clone(), rng.r#gen());
            work.spawn(async move {
                let mut rng = StdRng::seed_from_u64(seed);
                while !stop.load(Ordering::Relaxed) {
                    let n = acked[w].load(Ordering::Relaxed) + 1;
                    // (A commit whose answer was lost may be there already.)
                    let sql = format!(
                        "BEGIN; INSERT INTO log VALUES ({w}, {n}, repeat('x', {})) ON CONFLICT DO NOTHING;
                         UPDATE account SET balance = balance - 7 WHERE id = {}; COMMIT",
                        rng.gen_range(0..2000),
                        w
                    );
                    if c.batch_execute(&sql).await.is_err() {
                        break;
                    }
                    acked[w].store(n, Ordering::Relaxed);
                }
            });
        }
        let c = now.connect("postgres").await;
        work.spawn(async move {
            for i in 0.. {
                let sql = [
                    "INSERT INTO bulk SELECT i, md5(i::text) FROM generate_series(1, 20000) i",
                    "CREATE INDEX bulk_a ON bulk (a)",
                    "UPDATE bulk SET b = b || 'y' WHERE a % 7 = 0",
                    "DELETE FROM bulk WHERE a % 3 = 0",
                    "VACUUM bulk",
                    "DROP INDEX IF EXISTS bulk_a",
                    "TRUNCATE bulk",
                ][i % 7];
                if let Err(e) = c.batch_execute(sql).await
                    && e.as_db_error().is_none_or(|d| d.code().code() != "42P07")
                {
                    break;
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(rng.gen_range(200..4000))).await;
        let before: Vec<i64> = acked.iter().map(|a| a.load(Ordering::Relaxed)).collect();
        // Killed; or alive and well while another server takes the database over.
        let (next, old) = if round % 2 == 0 {
            now.signal(libc::SIGKILL);
            while work.join_next().await.is_some() {}
            (Compute::start(&bin, &objects).await, now)
        } else {
            let next = Compute::start(&bin, &objects).await;
            tokio::time::timeout(Duration::from_secs(60), async { while work.join_next().await.is_some() {} }).await.expect("the old server's commits fail");
            (next, now)
        };
        stop.store(true, Ordering::Relaxed);
        now = next;
        let c = now.connect("postgres").await;
        for w in 0..WRITERS {
            let told = acked[w].load(Ordering::Relaxed);
            let r = c.query_one("SELECT count(*), coalesce(max(n), 0) FROM log WHERE w = $1", &[&(w as i32)]).await.unwrap();
            let (count, max): (i64, i64) = (r.get(0), r.get(1));
            assert_eq!(count, max, "round {round}, writer {w}: a commit in the middle is missing");
            assert!(max == told || max == told + 1, "round {round}, writer {w}: told of {told}, found {max}");
            acked[w].store(max, Ordering::Relaxed);
        }
        let found: i64 = acked.iter().map(|a| a.load(Ordering::Relaxed)).sum();
        c.batch_execute("SET enable_seqscan = off").await.unwrap();
        let by_index: i64 = c.query_one("SELECT count(*) FROM log WHERE n > 0", &[]).await.unwrap().get(0);
        assert_eq!(by_index, found, "round {round}: the index and the table differ");
        let spent: i64 = c.query_one("SELECT (sum(1000 - balance) / 7)::bigint FROM account", &[]).await.unwrap().get(0);
        assert_eq!(spent, found, "round {round}: half a transaction");
        let other: i32 = now.connect("other").await.query_one("SELECT x FROM here", &[]).await.unwrap().get(0);
        assert_eq!(other, 42);
        eprintln!("round {round}: {found} commits, {} of them told before the end; bulk has {}", before.iter().sum::<i64>(), c.query_one("SELECT count(*) FROM bulk", &[]).await.unwrap().get::<_, i64>(0));
        drop(old);
    }
    now.stop().await;
    let last = Compute::start(&bin, &objects).await;
    let c = last.connect("postgres").await;
    let n: i64 = c.query_one("SELECT count(*) FROM log", &[]).await.unwrap().get(0);
    assert_eq!(n, acked.iter().map(|a| a.load(Ordering::Relaxed)).sum::<i64>());
    last.stop().await;
}
