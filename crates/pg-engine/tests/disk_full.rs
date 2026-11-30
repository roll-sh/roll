//! A disk that fills up mid-statement (ENOSPC), on a small tmpfs of the test's own: mounted in
//! a user and mount namespace (`unshare -Urm`), so nothing shared fills and no root is needed.
//! Where the namespace can't be made (user namespaces off), the test says so and passes.
//!
//! PostgreSQL 18.6 on a full disk: the statement fails with 53100 (errcode_for_file_access's
//! ENOSPC), its transaction aborts, the server keeps running and takes new connections, and
//! once there is space again it carries on; a commit it acknowledged is there after a crash,
//! and one it reported failed is not.
//!
//! The disk is filled on purpose, not raced: a filler file leaves exactly `k` bytes free
//! before a statement, and `k` goes up a page at a time through the range where the statement
//! starts to fit, so each of its writes (the WAL's zero-filled megabyte, each buffer of a table
//! file, the buffer's last bytes, the manifest) is the one that doesn't fit for some `k`.
//! (Batches written until the disk happened to fill found the buffer's last bytes, which
//! failed with XX000, in one run of some dozens.) The engine's own flushes and compactions are
//! waited for before `k` is set (one ending meanwhile frees its inputs, and the statement
//! fits); those a statement starts run on the full disk after it, and fail there too. The same
//! contract with each write failed in turn, at the store: crash_random's
//! `power_cut_after_a_full_disk_at_every_point` (`--features powerloss`).

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::server::{AuthMethod, ServerOptions};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::FileExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[path = "common/raw.rs"]
mod raw;

const TEST: &str = "a_full_disk_fails_statements_cleanly";
const PAGE: u64 = 4096;
/// Free while the disk isn't meant to be full.
const ROOM: u64 = 12 << 20;

fn open(dir: &Path) -> std::sync::Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 4 << 20,
        // (A commit of 32 kB goes in as a table file of its own; the memtable, and with it
        // the WAL file, is full after a few small ones.)
        memtable_bytes: 128 << 10,
        sync: true,
        idle_close: Duration::from_secs(600),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: Vec::new(),
    })
    .unwrap()
}

/// A simple query's rows ("a|b") and its error, code and message.
struct Reply {
    rows: Vec<String>,
    err: Option<(String, String)>,
}

fn ask(c: &mut raw::Raw, sql: &str) -> Reply {
    c.send(b'Q', format!("{sql}\0").as_bytes());
    let mut r = Reply { rows: Vec::new(), err: None };
    loop {
        let (t, b) = c.next_within(Duration::from_secs(300)).unwrap_or_else(|| panic!("no reply to {sql}"));
        match t {
            b'Z' => {
                c.status = b[0];
                return r;
            }
            b'D' => {
                let mut cols = Vec::new();
                let mut p = 2;
                for _ in 0..i16::from_be_bytes([b[0], b[1]]) {
                    let n = i32::from_be_bytes(b[p..p + 4].try_into().unwrap());
                    p += 4;
                    if n < 0 {
                        cols.push(String::new());
                    } else {
                        cols.push(String::from_utf8_lossy(&b[p..p + n as usize]).into_owned());
                        p += n as usize;
                    }
                }
                r.rows.push(cols.join("|"));
            }
            b'E' => {
                let field = |f: u8| b.split(|&x| x == 0).find(|s| s.first() == Some(&f)).map(|s| String::from_utf8_lossy(&s[1..]).into_owned());
                r.err = Some((field(b'C').unwrap_or_default(), field(b'M').unwrap_or_default()));
            }
            _ => {}
        }
    }
}

/// `sql`, which must succeed (there is space).
fn must(c: &mut raw::Raw, sql: &str) -> Vec<String> {
    let r = ask(c, sql);
    assert!(r.err.is_none(), "{sql}, with space on the disk: {:?}", r.err);
    r.rows
}

/// The test's filesystem: a filler file takes what must not be free.
struct Disk {
    dir: PathBuf,
    filler: std::fs::File,
    len: u64,
}

impl Disk {
    fn free(&self) -> u64 {
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        let p = std::ffi::CString::new(self.dir.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::statvfs(p.as_ptr(), &mut s) }, 0);
        s.f_bavail * s.f_frsize
    }

    /// Leave `k` bytes free (whole pages). The engine's flushes and compactions write and
    /// remove files meanwhile: a few tries, then as near as it got.
    fn leave(&mut self, k: u64) {
        for _ in 0..8 {
            let free = self.free();
            if free == k {
                return;
            }
            if free > k {
                // SAFETY: fallocate(2) on the filler's descriptor.
                let r = unsafe { libc::fallocate(self.filler.as_raw_fd(), 0, self.len as i64, (free - k) as i64) };
                if r == 0 {
                    self.len += free - k;
                }
            } else {
                self.len = self.len.checked_sub(k - free).unwrap_or_else(|| {
                    panic!("{k} bytes can't be free: the engine's files leave {} of the filesystem with no filler at all", free + self.len)
                });
                self.filler.set_len(self.len).unwrap();
            }
        }
    }
}

/// What the statements acknowledged: per batch (id / 10000) its rows and their `v`, and the
/// tables made.
#[derive(Default, PartialEq, Debug)]
struct Model {
    rows: BTreeMap<u64, (u64, u64)>,
    tables: BTreeSet<String>,
}

/// The data as a session reads it.
fn read(c: &mut raw::Raw) -> Model {
    let mut m = Model::default();
    for r in must(c, "SELECT id / 10000, count(*), min(v), max(v) FROM t GROUP BY 1 ORDER BY 1") {
        let f: Vec<u64> = r.split('|').map(|x| x.parse().unwrap()).collect();
        assert_eq!(f[2], f[3], "batch {}: its rows' v differ (an update applied in part)", f[0]);
        m.rows.insert(f[0], (f[1], f[2]));
    }
    // (Tables made, and indexes: every index a statement made was dropped again.)
    m.tables = must(c, "SELECT relname FROM pg_class WHERE relname LIKE 'dfx%' ORDER BY 1").into_iter().collect();
    m
}

/// A nested run's failure, for the message of the process that ran it: what failed first
/// (the innermost process's panic message) on the first line, as a train's report takes it,
/// then all of its output, indented (a nested "test ... FAILED" at the start of a line would
/// count there as another failed test).
fn nested(out: &std::process::Output) -> String {
    let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let lines: Vec<&str> = all.lines().collect();
    let first = lines.iter().rposition(|l| l.contains("panicked at")).map_or(String::new(), |i| {
        let msg = lines[i + 1..].iter().map(|l| l.trim()).take_while(|l| !l.is_empty() && !l.starts_with("note:"));
        msg.collect::<Vec<_>>().join(" ")
    });
    format!("{first} ({})\n{}", out.status, lines.iter().map(|l| format!("    {l}\n")).collect::<String>())
}

fn rows(batch: u64, n: u64) -> String {
    format!("INSERT INTO t SELECT {batch} * 10000 + g, 0, repeat(md5(g::text), 12) FROM generate_series(1, {n}) g")
}

fn of(batch: u64) -> String {
    format!("id BETWEEN {batch} * 10000 AND {batch} * 10000 + 9999")
}

/// The workload (a process of its own, ended without a shutdown: a crash). Each statement
/// is run with a chosen number of bytes free and must succeed or fail with 53100, its
/// transaction gone, the session and the server going on; with space again, it succeeds.
/// Prints what was acknowledged ("batch <id> <rows> <v>", "table <name>") for the check
/// after the crash.
struct Work {
    engine: std::sync::Arc<Engine>,
    c: raw::Raw,
    addr: String,
    disk: Disk,
    m: Model,
    /// The next batch id and object number.
    next: u64,
    /// Statements that failed for the full disk, by kind, all those tried, and the time
    /// each kind took.
    failed: BTreeMap<&'static str, u32>,
    tried: u32,
    spent: BTreeMap<&'static str, Duration>,
    /// The kB free each big statement first fit with.
    fits: Vec<u64>,
}

impl Work {
    fn batch(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// `sql` with `k` bytes free: whether it succeeded. A failure is 53100; then the session
    /// is idle again (`block`: in a failed block, ended by ROLLBACK), it and (now and then)
    /// a new connection read at the full disk. (The disk stays as it is after it: the next
    /// statement's `k`, or `must`, changes it.)
    fn at(&mut self, kind: &'static str, k: u64, sql: &[String], block: bool) -> bool {
        // (The files as they are from here: no flush or compaction still to end.)
        let waited = std::time::Instant::now();
        while self.engine.background_running_for_test() {
            assert!(waited.elapsed() < Duration::from_secs(120), "{kind}: the engine's background work doesn't end");
            std::thread::sleep(Duration::from_micros(200));
        }
        self.disk.leave(k);
        self.tried += 1;
        let started = std::time::Instant::now();
        let mut failed = None;
        for s in sql {
            let r = ask(&mut self.c, s);
            if let Some(e) = r.err {
                failed = Some((s, e));
                break;
            }
        }
        *self.spent.entry(kind).or_default() += started.elapsed();
        let Some((s, (code, message))) = failed else {
            assert_eq!(self.c.status, b'I', "{kind}");
            return true;
        };
        let what = format!("{kind} with {k} bytes free ({} now), statement {s:?}", self.disk.free());
        assert_eq!(code, "53100", "{what}: {code} {message}");
        // (A block's statement failing leaves the block aborted; its COMMIT failing ends it.)
        if block && self.c.status == b'E' {
            let r = ask(&mut self.c, "SELECT 1");
            assert_eq!(r.err.map(|e| e.0).as_deref(), Some("25P02"), "{what}: in the failed block");
            let r = ask(&mut self.c, "ROLLBACK");
            assert!(r.err.is_none(), "{what}: ROLLBACK: {:?}", r.err);
        }
        assert_eq!(self.c.status, b'I', "{what}: the session after it");
        let r = ask(&mut self.c, "SELECT 1");
        assert_eq!((r.rows.as_slice(), &r.err), (&["1".to_string()][..], &None), "{what}: the session's next statement");
        let n = self.failed.entry(kind).or_default();
        *n += 1;
        if *n % 16 == 1 {
            let mut other = raw::Raw::connect(&self.addr, "postgres");
            let r = ask(&mut other, "SELECT count(*) >= 0 FROM t");
            assert_eq!((r.rows.as_slice(), &r.err), (&["t".to_string()][..], &None), "{what}: a new connection");
            other.send(b'X', b"");
        }
        false
    }

    /// `sql` with space again: it succeeds.
    fn must(&mut self, sql: &str) {
        self.disk.leave(ROOM);
        must(&mut self.c, sql);
    }

    /// The data is what was acknowledged.
    fn check(&mut self, what: &str) {
        let have = read(&mut self.c);
        assert_eq!(have, self.m, "{what}: the data (left) against what was acknowledged");
    }

    /// A statement whose writes are WAL records: with `k` bytes free below, at and above the
    /// megabyte a new WAL file takes for its first record (zero-filled ahead). A commit big
    /// enough to go in as a table file of its own, made first with space, leaves the WAL
    /// file new: the statement's record is its first.
    fn small(&mut self, kind: &'static str, mut one: impl FnMut(&mut Work, u64) -> bool) {
        for k in [0, PAGE, 512 << 10, (1 << 20) - PAGE, 1 << 20, (1 << 20) + PAGE, 2 << 20] {
            // (Below the megabyte it fails, unless a commit of the engine's own, autovacuum's
            // say, came first and took the megabyte while there was space: then once more.)
            for _ in 0..3 {
                let b = self.batch();
                self.must(&rows(b, 100));
                self.m.rows.insert(b, (100, 0));
                if !one(self, k) || k >= 1 << 20 {
                    break;
                }
            }
        }
        self.check(kind);
        assert!(self.failed.get(kind).is_some_and(|&n| n >= 3), "{kind}: the full disk failed it {:?} times, of 4 with under a megabyte free", self.failed.get(kind));
    }

    /// A statement that writes a table file of its own (700 rows: 300 kB): `k` up in big
    /// steps until it fits, then a page at a time through the 288 kB below that (a file's
    /// buffer is 256 kB: the buffer's last bytes, the manifest and the renames are in there).
    fn big(&mut self, kind: &'static str, mut one: impl FnMut(&mut Work, u64) -> bool) {
        let mut fits = None;
        for k in (0..=ROOM / 2).step_by(128 << 10) {
            if one(self, k) {
                fits = Some(k);
                break;
            }
        }
        let fits = fits.unwrap_or_else(|| panic!("{kind} fails with {} bytes free", ROOM / 2));
        for k in (fits.saturating_sub(288 << 10)..=fits + 2 * PAGE).step_by(PAGE as usize) {
            one(self, k);
        }
        self.check(kind);
        self.fits.push(fits >> 10);
        // (All of the 50 to 70 below `fits`, run after run.)
        assert!(self.failed.get(kind).is_some_and(|&n| n >= 30), "{kind}: the full disk failed it {:?} times (it fits with {fits} bytes free)", self.failed.get(kind));
    }
}

/// Bulk DELETEs whose scans keep the rows they leave for the table's file
/// (`storage::rewrite`): three quarters of a table of 20,000 rows each (so the compaction its
/// deletions force would write the table again whatever L0 held of it), the rows it leaves
/// updated before. In an engine of its own beside the first, on the same disk: here a
/// megabyte of a transaction's writes goes in as files of its own, as a big table's
/// statements' do, the table is too big to model (its DELETE's scan reads the rows as
/// stored) and a few thousand deletions count as the many that make a compaction due,
/// while the statements above keep the first engine's sizes. The disk fills under the
/// statement's own writes (53100, the rows as before), under the rows' file as the
/// background writes it and under the manifest as the file goes in (the statement
/// succeeded: the rows are gone either way, and the rewrite, given up, leaves no file).
/// Returns the table's rows and their v's sum, as acknowledged.
fn rewriting_deletes(disk: &mut Disk, dir: &Path) -> (u64, u64) {
    use pg_engine::storage::rewrite::{DROPPED, INSTALLED, with_limits};
    use std::sync::atomic::Ordering;
    disk.leave(ROOM);
    let engine = pg_engine::storage::with_txn_spill_bytes(1 << 20, || open(dir));
    let go = |disk: &mut Disk| -> (u64, u64) {
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        let idle = || {
            let waited = std::time::Instant::now();
            while engine.background_running_for_test() {
                assert!(waited.elapsed() < Duration::from_secs(120), "the engine's background work doesn't end");
                std::thread::sleep(Duration::from_micros(200));
            }
        };
        // (d: 1 for the rows the DELETEs take, three of four.)
        const ROWS: &str = "g, 0, md5(g::text) || md5((g + 1)::text) || md5((g + 2)::text) || md5((g + 3)::text), CASE WHEN g % 4 = 0 THEN 0 ELSE 1 END";
        let must = |s: &mut pg_engine::session::Session, sql: &str| {
            s.query(sql).unwrap_or_else(|e| panic!("{sql}, with space on the disk: {e:?}"));
        };
        let mut rw = (0u64, 0u64);
        let (installed, dropped) = (INSTALLED.load(Ordering::Relaxed), DROPPED.load(Ordering::Relaxed));
        let mut failed = 0;
        for k in (0..=3 << 20).step_by(256 << 10).chain([ROOM]) {
            // (The table anew each time: the rows a DELETE takes lie among those it leaves,
            // as they were loaded, so the rewrite's first look meets them.)
            disk.leave(ROOM);
            must(&mut s, "DROP TABLE IF EXISTS rw");
            idle();
            disk.leave(ROOM);
            must(&mut s, "CREATE TABLE rw (id int NOT NULL, v int, pad text, d int) WITH (autovacuum_enabled = off)");
            must(&mut s, &format!("INSERT INTO rw SELECT {ROWS} FROM generate_series(1, 20000) g"));
            must(&mut s, "CREATE UNIQUE INDEX rw_id ON rw (id)");
            must(&mut s, "UPDATE rw SET v = v + 1 WHERE d = 0");
            rw = (20_000, 5_000);
            // (The files as they are from here: a rewrite starts with no compaction running.)
            idle();
            disk.leave(k);
            match s.query("DELETE FROM rw WHERE d = 1") {
                Ok(_) => rw.0 = 5_000,
                Err(e) => {
                    assert_eq!(e.code, "53100", "the DELETE with {k} bytes free: {e:?}");
                    failed += 1;
                }
            }
            // (Its file going in, or the compaction, on the full disk still.)
            idle();
            let have = s.query("SELECT count(*), sum(v) FROM rw").unwrap_or_else(|e| panic!("the table after its DELETE with {k} bytes free: {e:?}"));
            assert_eq!(format!("{:?}", have.last().unwrap().rows), format!("[[Int8({}), Int8({})]]", rw.0, rw.1), "the table after its DELETE with {k} bytes free");
        }
        let (installed, dropped) = (INSTALLED.load(Ordering::Relaxed) - installed, DROPPED.load(Ordering::Relaxed) - dropped);
        assert!(installed > 0, "no DELETE's rewrite went in, with space or without: {}", pg_engine::storage::rewrite::last_why());
        assert!(dropped > 0, "the full disk dropped no DELETE's rewrite");
        eprintln!("{TEST}: of 14 rewriting DELETEs the full disk failed {failed} and dropped the rewrites of {dropped}; {installed} went in");
        disk.leave(ROOM);
        rw
    };
    pg_engine::exec::sizing::with_max_versions(500, || with_limits(2048, 2048, || go(disk)))
}

fn work(dir: &Path, filler: &Path) {
    let engine = open(dir);
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust }).unwrap().to_string();
    let mut c = raw::Raw::connect(&addr, "postgres");
    must(&mut c, "CREATE TABLE t(id bigint PRIMARY KEY, v int, pad text)");
    let filler = std::fs::OpenOptions::new().create(true).truncate(true).write(true).open(filler).unwrap();
    filler.write_all_at(&[1], 0).unwrap();
    let disk = Disk { dir: dir.to_path_buf(), filler, len: 1 };
    let mut w = Work { engine, c, addr, disk, m: Model::default(), next: 0, failed: BTreeMap::new(), tried: 0, spent: BTreeMap::new(), fits: Vec::new() };
    let started = std::time::Instant::now();
    // Rows the small statements update and delete.
    let (upd, del) = (w.batch(), w.batch());
    w.must(&rows(upd, 50));
    w.must(&rows(del, 700));
    w.m.rows.insert(upd, (50, 0));
    w.m.rows.insert(del, (700, 0));

    w.small("INSERT", |w, k| {
        let b = w.batch();
        let ok = w.at("INSERT", k, &[rows(b, 50)], false);
        if ok {
            w.m.rows.insert(b, (50, 0));
        }
        ok
    });
    w.small("UPDATE", |w, k| {
        let ok = w.at("UPDATE", k, &[format!("UPDATE t SET v = v + 1 WHERE {}", of(upd))], false);
        w.m.rows.get_mut(&upd).unwrap().1 += ok as u64;
        ok
    });
    w.small("DELETE", |w, k| {
        let left = w.m.rows[&del].0;
        let ok = w.at("DELETE", k, &[format!("DELETE FROM t WHERE id BETWEEN {del} * 10000 + {} AND {del} * 10000 + {left}", left - 4)], false);
        w.m.rows.get_mut(&del).unwrap().0 -= 5 * ok as u64;
        ok
    });
    w.small("a transaction block", |w, k| {
        let b = w.batch();
        let sql = ["BEGIN".to_string(), rows(b, 5), format!("UPDATE t SET v = v + 1 WHERE {}", of(upd)), "COMMIT".to_string()];
        let ok = w.at("a transaction block", k, &sql, true);
        if ok {
            w.m.rows.insert(b, (5, 0));
            w.m.rows.get_mut(&upd).unwrap().1 += 1;
        }
        ok
    });
    w.small("CREATE TABLE", |w, k| {
        let name = format!("dfx_t{}", w.batch());
        let ok = w.at("CREATE TABLE", k, &[format!("CREATE TABLE {name}(id int PRIMARY KEY, x text)")], false);
        if ok {
            w.m.tables.insert(name.clone());
            w.m.tables.insert(format!("{name}_pkey"));
        }
        ok
    });
    w.big("a big INSERT", |w, k| {
        let b = w.batch();
        let ok = w.at("a big INSERT", k, &[rows(b, 700)], false);
        if ok {
            w.m.rows.insert(b, (700, 0));
        }
        ok
    });
    // (The rows of one big batch, written again whole.)
    let big = w.batch();
    w.must(&rows(big, 700));
    w.m.rows.insert(big, (700, 0));
    w.big("a big UPDATE", |w, k| {
        let ok = w.at("a big UPDATE", k, &[format!("UPDATE t SET v = v + 1 WHERE {}", of(big))], false);
        w.m.rows.get_mut(&big).unwrap().1 += ok as u64;
        ok
    });
    // (An index of a table of its own: `t` has grown.)
    w.must("CREATE TABLE ix AS SELECT g AS id, repeat(md5(g::text), 12) AS pad FROM generate_series(1, 700) g");
    w.big("CREATE INDEX", |w, k| {
        let name = format!("dfx_i{}", w.batch());
        let ok = w.at("CREATE INDEX", k, &[format!("CREATE INDEX {name} ON ix (pad, id)")], false);
        if ok {
            w.must(&format!("DROP INDEX {name}"));
        }
        ok
    });
    // A bulk DELETE whose scan keeps the rows it leaves for the table's file
    // (`storage::rewrite`), in an engine of its own on the same disk.
    let rw = rewriting_deletes(&mut w.disk, &dir.with_file_name("data-rw"));
    w.disk.leave(ROOM);
    w.check("at the end");
    println!("rw {} {}", rw.0, rw.1);
    for (b, (n, v)) in &w.m.rows {
        println!("batch {b} {n} {v}");
    }
    for t in &w.m.tables {
        println!("table {t}");
    }
    let spent: Vec<String> = w.spent.iter().map(|(k, d)| format!("{k} {} ms", d.as_millis())).collect();
    eprintln!(
        "{TEST}: of {} statements the full disk failed {:?}; the big ones fit with {:?} kB free; the engine's files take {} kB at the end; {} ms in all, the statements {}",
        w.tried,
        w.failed,
        w.fits,
        ((64 << 20) - w.disk.free() - w.disk.len) >> 10,
        started.elapsed().as_millis(),
        spent.join(", ")
    );
    // A crash: no shutdown.
    use std::io::Write as _;
    std::io::stdout().flush().unwrap();
    unsafe { libc::_exit(0) };
}

/// In the namespace: the tmpfs, the workload in a process of its own, then the data opened
/// again and checked against what it was told.
fn in_namespace() {
    let base = tempfile::tempdir().unwrap();
    let mnt = base.path().join("disk");
    std::fs::create_dir(&mnt).unwrap();
    let (src, fs, opts) = (c"tmpfs", c"tmpfs", c"size=64m");
    let target = std::ffi::CString::new(mnt.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: plain C strings, a mount in this process's own mount namespace.
    let r = unsafe { libc::mount(src.as_ptr(), target.as_ptr(), fs.as_ptr(), 0, opts.as_ptr().cast()) };
    assert_eq!(r, 0, "mount: {}", std::io::Error::last_os_error());
    let dir = mnt.join("data");
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
        .env("DISK_FULL_STEP", "work")
        .env("DISK_FULL_DIR", &dir)
        .env("DISK_FULL_FILLER", mnt.join("filler"))
        .output()
        .unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{}", nested(&out));
    eprint!("{}", stderr.lines().filter(|l| l.starts_with(TEST)).map(|l| format!("{l}\n")).collect::<String>());
    let mut want = Model::default();
    let mut rw = None;
    for l in stdout.lines() {
        // (The first line follows libtest's "test ... " on its line.)
        let f: Vec<&str> = l.split(' ').collect();
        match f.as_slice() {
            [.., "batch", b, n, v] => {
                want.rows.insert(b.parse().unwrap(), (n.parse().unwrap(), v.parse().unwrap()));
            }
            [.., "table", t] => {
                want.tables.insert(t.to_string());
            }
            [.., "rw", n, v] => rw = Some(format!("[[Int8({n}), Int8({v})]]")),
            _ => {}
        }
    }
    assert!(want.rows.len() > 4, "the workload reported no batches:\n{stdout}");
    let engine = open(&dir);
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust }).unwrap().to_string();
    let mut c = raw::Raw::connect(&addr, "postgres");
    assert_eq!(read(&mut c), want, "after the crash: the data (left) against what was acknowledged");
    engine.shutdown();
    let engine = open(&dir.with_file_name("data-rw"));
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let have = s.query("SELECT count(*), sum(v) FROM rw").unwrap();
    assert_eq!(Some(format!("{:?}", have.last().unwrap().rows)), rw, "after the crash: the rewritten table");
    drop(s);
    engine.shutdown();
}

#[test]
fn a_full_disk_fails_statements_cleanly() {
    match std::env::var("DISK_FULL_STEP").as_deref() {
        Ok("work") => {
            let dir = std::env::var_os("DISK_FULL_DIR").unwrap();
            let filler = std::env::var_os("DISK_FULL_FILLER").unwrap();
            return work(Path::new(&dir), Path::new(&filler));
        }
        Ok("namespace") => return in_namespace(),
        _ => {}
    }
    // A user namespace of our own, root in it, with a mount namespace to mount the tmpfs in.
    let probe = Command::new("unshare").args(["-Urm", "true"]).output();
    if !probe.as_ref().is_ok_and(|o| o.status.success()) {
        let why = match probe {
            Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
            Err(e) => e.to_string(),
        };
        eprintln!("{TEST}: SKIPPED, no user namespace here (unshare -Urm: {why})");
        return;
    }
    let out = Command::new("unshare")
        .arg("-Urm")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
        .env("DISK_FULL_STEP", "namespace")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}", nested(&out));
    eprint!("{}", stderr.lines().filter(|l| l.starts_with(TEST)).map(|l| format!("{l}\n")).collect::<String>());
}
