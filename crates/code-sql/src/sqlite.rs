//! The SQLite backend: one writer connection, a pool of readers (WAL), and group-committed
//! fsyncs of the WAL after each write (`durable.rs`).

use crate::durable::WalSync;
use crate::{Error, Result, Row, RowRef, SqliteOptions, ValueRef};
use parking_lot::{Mutex, ReentrantMutex, ReentrantMutexGuard};
use rusqlite::Connection;
use rusqlite::types::{ToSqlOutput, ValueRef as SqRef};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use std::sync::atomic::{AtomicUsize, Ordering};

/// WAL pages (4 KiB) the writer lets build up before it checkpoints inside a commit. The
/// checkpointer thread normally copies them long before; this is the backstop.
pub const WRITER_CHECKPOINT_PAGES: u32 = 8192;

pub(crate) struct Sqlite {
    // Reentrant: a closure that comes back here (a read inside a read, or with no readers one
    // inside a write) gets the connection its thread holds instead of waiting for itself.
    writer: ReentrantMutex<Connection>,
    readers: Vec<ReentrantMutex<Connection>>,
    pub(crate) wal: WalSync,
    /// Tells the checkpointer of a commit; it ends when this is dropped.
    written: std::sync::mpsc::SyncSender<()>,
    pub(crate) reads: std::sync::atomic::AtomicU64,
    /// In-process wake-ups ([`crate::Db::listen`], [`crate::Db::notify_after_commit`]).
    listeners: Arc<Channels>,
}

type Channels = Mutex<HashMap<String, tokio::sync::watch::Sender<u64>>>;

// Independently opened pools on the same file also share committed work.
fn listeners(path: &Path) -> Arc<Channels> {
    static FILES: OnceLock<Mutex<HashMap<PathBuf, Weak<Channels>>>> = OnceLock::new();
    let Ok(path) = path.canonicalize() else { return Arc::default() };
    let mut files = FILES.get_or_init(Default::default).lock();
    files.retain(|_, v| v.strong_count() > 0);
    let entry = files.entry(path).or_default();
    if let Some(channels) = entry.upgrade() {
        return channels;
    }
    let channels = Arc::default();
    *entry = Arc::downgrade(&channels);
    channels
}

/// SQLite counts every allocation under one process-wide mutex (`SQLITE_CONFIG_MEMSTATUS`, on in
/// the bundled build), so every connection of every database in the process queues on it: with a
/// few databases busy at once most of the time went to that lock's futex. Nothing reads the
/// counts. It only takes before SQLite initializes (the first connection anywhere in the
/// process); rolld calls it first thing.
pub fn uncounted_allocations() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: before initialization `sqlite3_config` only sets a flag; after, it returns
    // SQLITE_MISUSE and changes nothing.
    ONCE.call_once(|| unsafe {
        rusqlite::ffi::sqlite3_config(rusqlite::ffi::SQLITE_CONFIG_MEMSTATUS, 0 as std::ffi::c_int);
    });
}

impl Sqlite {
    pub(crate) fn open(path: &Path, opts: &SqliteOptions) -> Result<Arc<Sqlite>> {
        uncounted_allocations();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| Error::Other(format!("{}: {e}", dir.display())))?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "wal_autocheckpoint", WRITER_CHECKPOINT_PAGES)?;
        conn.execute_batch(&format!(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000; PRAGMA cache_size=-{};",
            opts.cache_kib
        ))?;
        let readers = (0..opts.readers)
            .map(|_| {
                let r = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
                r.execute_batch("PRAGMA busy_timeout=5000; PRAGMA cache_size=-16384;")?;
                Ok(ReentrantMutex::new(r))
            })
            .collect::<Result<_>>()?;
        let written = crate::durable::spawn_checkpointer(path)?;
        Ok(Arc::new(Sqlite { writer: ReentrantMutex::new(conn), readers, wal: WalSync::new(path), written, reads: Default::default(), listeners: listeners(path) }))
    }

    /// A wake-up for `notify(channel)` on this database file in this process.
    pub(crate) fn listen(&self, channel: &str) -> tokio::sync::watch::Receiver<u64> {
        self.listeners.lock().entry(channel.to_string()).or_insert_with(|| tokio::sync::watch::channel(0).0).subscribe()
    }

    pub(crate) fn with_wakes<T, E>(&self, write: impl FnOnce(&crate::Wakes) -> Result<T, E>) -> Result<T, E> {
        let wakes = crate::Wakes::default();
        let value = write(&wakes)?;
        for channel in wakes.into_inner() {
            self.notify(channel);
        }
        Ok(value)
    }

    pub(crate) fn notify(&self, channel: &str) {
        let mut l = self.listeners.lock();
        if let Some(tx) = l.get(channel) {
            if tx.is_closed() {
                l.remove(channel);
            } else {
                tx.send_modify(|n| *n += 1);
            }
        }
    }

    fn reader(&self) -> ReentrantMutexGuard<'_, Connection> {
        for r in &self.readers {
            if let Some(g) = r.try_lock() {
                return g;
            }
        }
        if self.readers.is_empty() {
            return self.writer.lock();
        }
        // All busy, and none of them this thread's: wait on the one it's assigned, so threads
        // spread over them.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        thread_local! { static SLOT: usize = NEXT.fetch_add(1, Ordering::Relaxed); }
        self.readers[SLOT.with(|s| *s) % self.readers.len()].lock()
    }

    pub(crate) fn read<T, E: From<Error>>(&self, f: impl FnOnce(&Connection) -> Result<T, E>) -> Result<T, E> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        f(&self.reader())
    }

    /// The writer, for one transaction. A write inside a write can't have one of its own.
    fn writer(&self) -> Result<ReentrantMutexGuard<'_, Connection>> {
        let conn = self.writer.lock();
        if !conn.is_autocommit() {
            return Err(Error::Other("a write inside a write".into()));
        }
        Ok(conn)
    }

    /// `f` in one transaction on the writer with `secure_delete` on (what it frees is zeroed), then
    /// the WAL checkpointed into the file and truncated: nothing it overwrote stays readable in
    /// the database's free pages or its `-wal`.
    pub(crate) fn write_erasing<T, E: From<Error>>(&self, f: impl FnOnce(&Connection) -> Result<T, E>) -> Result<T, E> {
        let conn = self.writer()?;
        conn.execute_batch("PRAGMA secure_delete = ON").map_err(Error::from)?;
        let out = (|| {
            conn.execute_batch("BEGIN IMMEDIATE").map_err(Error::from)?;
            let _guard = Rollback(&conn);
            let v = f(&conn)?;
            conn.execute_batch("COMMIT").map_err(Error::from)?;
            Ok::<T, E>(v)
        })();
        let _ = conn.execute_batch("PRAGMA secure_delete = OFF");
        let v = out?;
        // (If the WAL can't be emptied now, it's the checkpointer's.)
        let _ = self.written.try_send(());
        empty_wal(&conn, std::time::Duration::from_secs(30)).map_err(E::from)?;
        Ok(v)
    }

    /// One transaction on the writer; then, if `sync`, wait for the WAL to be durable past it.
    pub(crate) fn write<T, E: From<Error>>(&self, sync: bool, f: impl FnOnce(&Connection) -> Result<T, E>) -> Result<T, E> {
        let out = {
            let conn = self.writer()?;
            conn.execute_batch("BEGIN IMMEDIATE").map_err(Error::from)?;
            // Rolls back if `f` fails, panics or the commit fails, so the next writer doesn't
            // find a transaction open.
            let _guard = Rollback(&conn);
            let v = f(&conn)?;
            conn.execute_batch("COMMIT").map_err(Error::from)?;
            v
        };
        // (Full: it is told already.)
        let _ = self.written.try_send(());
        if sync {
            self.sync()?;
        }
        Ok(out)
    }

    pub(crate) fn sync(&self) -> Result<()> {
        self.wal.sync().map_err(|e| Error::Other(format!("syncing the WAL: {e}")))
    }

    pub(crate) fn checkpoint_conn(path: &Path) -> Result<Connection> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.execute_batch("PRAGMA busy_timeout=5000;")?;
        Ok(conn)
    }
}

struct Rollback<'a>(&'a Connection);

impl Drop for Rollback<'_> {
    fn drop(&mut self) {
        if !self.0.is_autocommit() {
            let _ = self.0.execute_batch("ROLLBACK");
        }
    }
}

struct P<'a>(ValueRef<'a>);

impl rusqlite::ToSql for P<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self.0 {
            ValueRef::Null => SqRef::Null,
            ValueRef::Int(i) => SqRef::Integer(i),
            ValueRef::Real(r) => SqRef::Real(r),
            ValueRef::Text(s) => SqRef::Text(s.as_bytes()),
            ValueRef::Blob(b) => SqRef::Blob(b),
        }))
    }
}

/// Debug builds check that every statement SQLite runs also translates for Postgres
/// ([`crate::translate::pg_sql`]), so SQL that only works on SQLite fails the SQLite test runs
/// too (CI runs no Postgres). Each distinct statement is checked once per thread.
#[cfg(debug_assertions)]
fn portable(sql: &str) {
    use std::cell::RefCell;
    use std::collections::HashSet;
    thread_local!(static SEEN: RefCell<HashSet<String>> = RefCell::new(HashSet::new()));
    SEEN.with_borrow_mut(|seen| {
        if seen.contains(sql) {
            return;
        }
        if let Err(e) = crate::translate::pg_sql(sql) {
            panic!("this statement won't run on Postgres: {e}");
        }
        if seen.len() >= 4096 {
            seen.clear();
        }
        seen.insert(sql.to_owned());
    });
}

#[cfg(not(debug_assertions))]
fn portable(_: &str) {}

fn bind<'a>(values: &'a [ValueRef<'a>]) -> impl rusqlite::Params + 'a {
    rusqlite::params_from_iter(values.iter().map(|v| P(*v)))
}

pub(crate) fn execute(c: &Connection, sql: &str, values: &[ValueRef<'_>]) -> Result<usize> {
    portable(sql);
    let mut st = c.prepare_cached(sql)?;
    Ok(st.execute(bind(values))?)
}

pub(crate) fn query_row<T>(c: &Connection, sql: &str, values: &[ValueRef<'_>], f: &mut dyn FnMut(&Row<'_>) -> Result<T>) -> Result<T> {
    portable(sql);
    let mut st = c.prepare_cached(sql)?;
    let mut rows = st.query(bind(values))?;
    match rows.next()? {
        Some(r) => f(&Row(RowRef::Sqlite(r))),
        None => Err(Error::NoRows),
    }
}

pub(crate) fn query<T>(c: &Connection, sql: &str, values: &[ValueRef<'_>], f: &mut dyn FnMut(&Row<'_>) -> Result<T>) -> Result<Vec<T>> {
    portable(sql);
    let mut st = c.prepare_cached(sql)?;
    let mut rows = st.query(bind(values))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(f(&Row(RowRef::Sqlite(r)))?);
    }
    Ok(out)
}

pub(crate) fn column<T>(r: &rusqlite::Row<'_>, i: usize, f: impl FnOnce(ValueRef<'_>) -> Result<T>) -> Result<T> {
    let v = match r.get_ref(i)? {
        SqRef::Null => ValueRef::Null,
        SqRef::Integer(i) => ValueRef::Int(i),
        SqRef::Real(r) => ValueRef::Real(r),
        SqRef::Text(t) => ValueRef::Text(std::str::from_utf8(t).map_err(|e| Error::Conversion(format!("text isn't UTF-8: {e}")))?),
        SqRef::Blob(b) => ValueRef::Blob(b),
    };
    f(v)
}

/// Copy the whole WAL into the database file and truncate it, so what an erasing write removed
/// is in neither. A TRUNCATE checkpoint answers busy, rather than failing, when it can't finish:
/// the background checkpointer holds the checkpoint lock, or a reader is on an older snapshot
/// past the busy timeout. Tried again until it's done, for at most `within`.
fn empty_wal(conn: &Connection, within: std::time::Duration) -> Result<()> {
    let until = std::time::Instant::now() + within;
    loop {
        let (busy, log, copied): (i64, i64, i64) = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        if busy == 0 && log == copied {
            return Ok(());
        }
        if std::time::Instant::now() >= until {
            return Err(Error::Other(format!("the WAL couldn't be emptied after an erasing write ({copied} of {log} frames copied): a reader held an older snapshot")));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(test)]
mod nested_tests {
    use crate::{Db, Error, SqliteOptions};
    use std::time::Duration;

    /// `f` on its own thread: a deadlock fails the test instead of hanging it.
    fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f()));
        rx.recv_timeout(Duration::from_secs(30)).expect("still waiting for a connection")
    }

    fn open(readers: usize) -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_sqlite(&dir.path().join("n.db"), SqliteOptions { readers, ..Default::default() }).unwrap();
        db.ensure_schema("CREATE TABLE t (n INTEGER NOT NULL)").unwrap();
        db.execute("INSERT INTO t (n) VALUES (?)", [1]).unwrap();
        (dir, db)
    }

    fn sum(db: &Db) -> i64 {
        db.query_row("SELECT SUM(n) FROM t", (), |r| r.get(0)).unwrap()
    }

    /// More threads than readers, each reading inside a read: whoever holds a reader goes on.
    #[test]
    fn a_read_inside_a_read_never_waits_for_itself() {
        for readers in [0, 1, 4] {
            let (_dir, db) = open(readers);
            within(move || {
                let start = std::sync::Arc::new(std::sync::Barrier::new(8));
                let threads: Vec<_> = (0..8).map(|_| (db.clone(), start.clone())).map(|(db, start)| {
                    std::thread::spawn(move || {
                        start.wait();
                        for _ in 0..200 {
                            let got = db.read(|c| {
                                let outer: i64 = c.query_row("SELECT SUM(n) FROM t", (), |r| r.get(0))?;
                                std::thread::yield_now();
                                Ok::<_, Error>((outer, sum(&db)))
                            });
                            assert_eq!(got.unwrap(), (1, 1));
                        }
                    })
                }).collect();
                threads.into_iter().for_each(|t| t.join().unwrap());
            });
        }
    }

    /// Without readers a read inside a write is the writer's, and sees what it wrote. A write
    /// inside a write is an error, and the outer one is untouched by it.
    #[test]
    fn a_write_answers_what_is_asked_inside_it() {
        let (_dir, db) = open(0);
        within(move || {
            let seen = db.write(|c| {
                c.execute("INSERT INTO t (n) VALUES (?)", [10])?;
                assert!(db.execute("INSERT INTO t (n) VALUES (?)", [100]).is_err());
                assert!(db.write_erasing(|c| c.execute("DELETE FROM t", ())).is_err());
                Ok::<_, Error>(sum(&db))
            });
            assert_eq!((seen.unwrap(), sum(&db)), (11, 11));
        });
    }
}

#[cfg(test)]
mod checkpoint_tests {
    /// Every commit reaches the database's file, also one that a reader kept out of it, with no other
    /// write to set it off.
    #[test]
    fn what_was_committed_is_copied_once_no_reader_is_in_the_way() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.db");
        let db = super::Sqlite::open(&path, &crate::SqliteOptions::default()).unwrap();
        let put = |v: &str| db.write::<_, crate::Error>(true, |c| Ok(c.execute_batch(&format!("CREATE TABLE IF NOT EXISTS t (v TEXT); INSERT INTO t VALUES ('{v}')"))?)).unwrap();
        let in_file = |v: &str| std::fs::read(&path).unwrap().windows(v.len()).any(|w| w == v.as_bytes());
        let wait = |v: &str| (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            in_file(v)
        });
        put("the-first");
        assert!(wait("the-first"));
        let r = rusqlite::Connection::open(&path).unwrap();
        r.execute_batch("BEGIN").unwrap();
        let _: i64 = r.query_row("SELECT COUNT(*) FROM t", [], |x| x.get(0)).unwrap();
        put("the-second");
        put("the-third");
        std::thread::sleep(std::time::Duration::from_millis(300));
        r.execute_batch("COMMIT").unwrap();
        assert!(wait("the-second") && wait("the-third"));
    }
}

#[cfg(test)]
mod erasing_tests {
    /// A checkpoint that can't finish at once (a reader on an older snapshot) is tried again:
    /// the WAL ends empty, not with the erased rows still in it.
    #[test]
    fn the_wal_is_emptied_even_when_a_checkpoint_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("e.db");
        let w = rusqlite::Connection::open(&path).unwrap();
        w.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=0; CREATE TABLE t (v TEXT); INSERT INTO t VALUES ('old');").unwrap();
        let r = rusqlite::Connection::open(&path).unwrap();
        r.execute_batch("BEGIN").unwrap();
        let _: String = r.query_row("SELECT v FROM t", [], |x| x.get(0)).unwrap();
        w.execute_batch("UPDATE t SET v = 'secret'").unwrap();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            r.execute_batch("COMMIT").unwrap();
        });
        super::empty_wal(&w, std::time::Duration::from_secs(10)).unwrap();
        reader.join().unwrap();
        assert_eq!(std::fs::metadata(dir.path().join("e.db-wal")).map(|m| m.len()).unwrap_or(0), 0, "the WAL is empty");
    }
}
