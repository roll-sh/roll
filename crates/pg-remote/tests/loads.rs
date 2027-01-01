//! Bulk loads of pg-engine into a directory kept in object storage, cut off in the middle and read back at any moment.
//! `ROLL_ENGINE_BIN` names a built `roll-engine`; without it there is nothing to run. Kills and takeovers in turns, and
//! the log read back at 16 moments; `LOAD_ROUNDS` for more rounds, `SEED` for others.

use pg_remote::{Options, Remote};
use pg_storage::{Objects, StorageConfig};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_postgres::{Client, NoTls};

const PREFIX: &str = "pg/ep_1";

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
    async fn start(bin: &PathBuf, objects: &Objects, prefix: &str) -> Compute {
        let dir = tempfile::tempdir().unwrap();
        let remote = Remote::open(objects.clone(), prefix, &dir.path().join("data"), Options { checkpoint_records: 200, ..Options::default() }).await.unwrap();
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

/// Tables loaded so far, or on the way: the number and its rows.
type Loads = Arc<Mutex<Vec<(usize, i64)>>>;

/// Every table there holds its whole load, and another load adds all of its own rows: a row id that came again would
/// replace a row. Returns the tables there.
async fn whole(on: &Compute, loads: &[(usize, i64)], at: &str) -> Vec<usize> {
    let c = on.connect("postgres").await;
    let named: Vec<String> = c.query("SELECT relname::text FROM pg_class WHERE relname ~ '^l[0-9]+$' AND relkind = 'r'", &[]).await.unwrap().iter().map(|r| r.get(0)).collect();
    let there: Vec<(usize, i64)> = loads.iter().filter(|(n, _)| named.contains(&format!("l{n}"))).copied().collect();
    assert_eq!(there.len(), named.len(), "{at}: a table nobody made");
    for (i, (n, rows)) in there.iter().enumerate() {
        let r = c.query_one(&format!("SELECT count(*), count(DISTINCT i), coalesce(max(i), 0)::int8 FROM l{n}"), &[]).await.unwrap();
        let (count, distinct, max): (i64, i64, i64) = (r.get(0), r.get(1), r.get(2));
        assert!(count == *rows && distinct == *rows && max == *rows, "{at}, table {n}: {count} rows, {distinct} different ones up to {max}, of {rows}");
        // (Only the newest loads can have been under way: the others' ids were checked when they were new.)
        if i + NEWEST < there.len() {
            continue;
        }
        for more in [1i64, 1500] {
            let had: i64 = c.query_one(&format!("SELECT count(*) FROM l{n}"), &[]).await.unwrap().get(0);
            c.batch_execute(&format!("INSERT INTO l{n} SELECT 10000000 + g, 'more' FROM generate_series(1, {more}) g")).await.unwrap();
            let now: i64 = c.query_one(&format!("SELECT count(*) FROM l{n}"), &[]).await.unwrap().get(0);
            assert_eq!(now, had + more, "{at}, table {n}: a load replaced rows");
        }
        c.batch_execute(&format!("DELETE FROM l{n} WHERE i > 10000000")).await.unwrap();
    }
    // (Numbers of a visible sequence that a commit there used don't come again.)
    let r = c.query_one("SELECT nextval('s') > coalesce((SELECT max(v) FROM drawn), 0)", &[]).await.unwrap();
    assert!(r.get::<_, bool>(0), "{at}: a sequence's number twice");
    there.iter().map(|t| t.0).collect()
}

/// More than the writers can have under way at once.
const NEWEST: usize = 8;

/// Loads in small and big files of their own, the server killed or its database taken over by another while they run: a load
/// is there whole or not at all, and no row id is handed out twice, wherever the log is read to: by the next server, by a
/// branch, or by a restore to a point in time.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_never_comes_without_its_row_ids() {
    let Some(bin) = engine_bin() else { return };
    let dir = tempfile::tempdir().unwrap();
    let objects = storage(&dir);
    let number = |name: &str, or: u64| std::env::var(name).ok().and_then(|n| n.parse().ok()).unwrap_or(or);
    let mut rng = StdRng::seed_from_u64(number("SEED", 11));
    let mut now = Compute::start(&bin, &objects, PREFIX).await;
    now.connect("postgres").await.batch_execute("CREATE SEQUENCE s; CREATE TABLE drawn (v bigint)").await.unwrap();
    let (loads, told): (Loads, Loads) = Default::default();
    // (Not `ROUNDS`: the release asks for 30 of those of `tests/engine.rs`, and a round here makes every look back longer.)
    let rounds = number("LOAD_ROUNDS", 4);
    let mut times = Vec::new();
    for round in 0..rounds {
        let mut work = tokio::task::JoinSet::new();
        for w in 0..3usize {
            let (c, loads, told, seed) = (now.connect("postgres").await, loads.clone(), told.clone(), rng.r#gen());
            work.spawn(async move {
                let mut rng = StdRng::seed_from_u64(seed);
                loop {
                    let rows = [1i64, 700, 3_000, 12_000, 60_000][rng.gen_range(0..5)];
                    let n = {
                        let mut l = loads.lock().unwrap();
                        let n = l.len();
                        l.push((n, rows));
                        n
                    };
                    let sql = match w {
                        2 => format!("INSERT INTO drawn SELECT nextval('s') FROM generate_series(1, 40); CREATE TABLE l{n} AS SELECT g i, 'name ' || g t FROM generate_series(1, {rows}) g"),
                        _ => format!("CREATE TABLE l{n} (i int, t text); INSERT INTO l{n} SELECT g, 'name ' || g FROM generate_series(1, {rows}) g"),
                    };
                    if c.batch_execute(&sql).await.is_err() {
                        break;
                    }
                    told.lock().unwrap().push((n, rows));
                }
            });
        }
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_millis(rng.gen_range(20..160))).await;
            times.push(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64);
        }
        // Killed; or alive and well while another server takes the database over.
        let (next, old) = if round % 2 == 0 {
            now.signal(libc::SIGKILL);
            while work.join_next().await.is_some() {}
            (Compute::start(&bin, &objects, PREFIX).await, now)
        } else {
            let next = Compute::start(&bin, &objects, PREFIX).await;
            tokio::time::timeout(Duration::from_secs(60), async { while work.join_next().await.is_some() {} }).await.expect("the old server's loads fail");
            (next, now)
        };
        now = next;
        // (What the old server confirmed to its very end.)
        let known = told.lock().unwrap().clone();
        let all = loads.lock().unwrap().clone();
        let there = whole(&now, &all, &format!("round {round}")).await;
        assert!(known.iter().all(|(n, _)| there.contains(n)), "round {round}: a load that was confirmed is missing");
        eprintln!("round {round}: {} loads there, {} confirmed before the end", there.len(), known.len());
        drop(old);
    }
    // The log read up to moments in the middle of loads: a branch or a restore as of then.
    let all = loads.lock().unwrap().clone();
    let mut seen = std::collections::BTreeSet::new();
    // (Sixteen of them, evenly: each is a server started on a log read back from its end.)
    for (i, at) in times.iter().enumerate().step_by(times.len().div_ceil(16).max(1)) {
        let to = format!("pg/as_of_{i}");
        pg_remote::fork(&objects, PREFIX, &to, Some(*at)).await.unwrap();
        let then = Compute::start(&bin, &objects, &to).await;
        seen.insert(whole(&then, &all, &format!("as of moment {i}")).await.len());
    }
    eprintln!("moments with {seen:?} loads");
    assert!(seen.len() > 3, "the moments are all alike");
}
