//! roll code's codebase index: derived data per repo, following its default branch. For every
//! indexed file it keeps the symbols the file defines, the identifiers it references (with a
//! few line numbers each) and its trigrams, so roll can answer:
//!
//! - code search ([`search`]): literal or regex, narrowed by trigrams, confirmed on the content;
//! - `definitions` / `references` / `callers_of` a symbol;
//! - `related_tests` of a set of paths;
//! - `similar` code to a snippet (trigram Jaccard).
//!
//! The index lives in `<dir>/<repo>.db` (SQLite, WAL) and is updated incrementally: the caller
//! hands [`RepoIndex::apply`] the files a landing changed (new content, or `None` when
//! deleted) and the head they're at. Only the first build reads the whole tree, one file at a
//! time. The files' texts are kept too, packed, up to [`TEXT_ROOM`]: a search reads them here. What
//! has no text here (over that, or a file of another revision) it reads through a [`Source`].
//!
//! Symbols are extracted with per-language patterns (Rust, TypeScript/JavaScript, Python, Go,
//! Java/Kotlin, C/C++, Ruby, PHP), not parsers: cheap, approximate, good enough for review
//! context and code navigation.

pub mod extract;

pub use extract::{FileFacts, SymbolDef, is_test_path, language};

use anyhow::Result;
use async_trait::async_trait;
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Files bigger than this aren't indexed (they're usually generated or data).
pub const MAX_FILE_BYTES: usize = 1 << 20;
/// Distinct trigrams kept per file.
pub const MAX_TRIGRAMS_PER_FILE: usize = 40_000;
/// Files a search without a usable literal looks through at most, before it answers where to go on.
pub const MAX_SCAN: usize = 20_000;
/// Packed texts a repo's index keeps at most, in bytes.
pub const TEXT_ROOM: u64 = 256 << 20;
/// How hard they're packed: zstd's own default.
const PACK: i32 = 3;
/// What an expression may take compiled, and the longest line it's matched with then, in bytes ([`SearchResult::long_lines`]). How
/// long it takes on a line grows with both, so a large one gets shorter lines.
const REGEX: [(usize, usize); 2] = [(256 << 10, 4 << 10), (1 << 20, 1 << 10)];
/// What a search takes for its first file at least, however little time there is: going on gets further.
const FIRST: Duration = Duration::from_millis(500);
/// Files a search reads through a [`Source`] at once.
const AHEAD: usize = 16;
/// Connections kept for the next searches.
const KEEP: usize = 4;
/// What the write-ahead log beside an index keeps on disk after a big update, in bytes.
const WAL_KEPT: i64 = 32 << 20;
/// What an index's file holds. One written with another number is built again.
const FORMAT: i64 = 2;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS files (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    lang TEXT,
    size INTEGER NOT NULL,
    test INTEGER NOT NULL,
    tri_count INTEGER NOT NULL,
    -- The file's trigrams (u32 little-endian), to delete its postings.
    tris BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS symbols (name TEXT NOT NULL, file INTEGER NOT NULL, line INTEGER NOT NULL, kind TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS symbols_file ON symbols (file);
CREATE TABLE IF NOT EXISTS refs (name TEXT NOT NULL, file INTEGER NOT NULL, count INTEGER NOT NULL, lines TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS refs_file ON refs (file);
CREATE TABLE IF NOT EXISTS tri (t INTEGER NOT NULL, file INTEGER NOT NULL, PRIMARY KEY (t, file)) WITHOUT ROWID;
-- A file's text, packed (zstd), and how long it is unpacked.
CREATE TABLE IF NOT EXISTS texts (file INTEGER PRIMARY KEY, size INTEGER NOT NULL, body BLOB NOT NULL);
-- A file's text goes with it, whichever version of roll writes here: SQLite gives a file's id out again.
CREATE TRIGGER IF NOT EXISTS texts_go AFTER DELETE ON files BEGIN DELETE FROM texts WHERE file = OLD.id; END;
"#;

/// The indexes by name. A first build makes them at its end, from everything at once: kept up on
/// the way, each batch would write pages all over them.
const BY_NAME: [&str; 3] = [
    "CREATE INDEX IF NOT EXISTS symbols_name ON symbols (name)",
    "CREATE INDEX IF NOT EXISTS refs_name ON refs (name)",
    // A name's most-used files first, read from the index alone: a common name's lookup stops at its limit.
    "CREATE INDEX IF NOT EXISTS refs_name_count ON refs (name, count DESC, file)",
];

/// Reads the files whose text isn't in the index, for a search.
#[async_trait]
pub trait Source: Send + Sync {
    /// Some files together ([`AHEAD`] at most), in their order.
    async fn read(&self, paths: &[&str]) -> Result<Vec<Vec<u8>>>;
}

/// What a search looks through, and how far.
pub struct Look<'a> {
    /// Narrows the files (a glob, typically).
    pub path_ok: &'a (dyn Fn(&str) -> bool + Send + Sync),
    /// Files that aren't as the index has them: the ones there are to look through, by path
    /// (`true`), and the ones that are gone (`false`).
    pub changed: &'a BTreeMap<String, bool>,
    pub source: &'a dyn Source,
    /// Where to go on: an earlier answer's `next`.
    pub after: Option<&'a str>,
    /// When to answer with what's found so far.
    pub until: Option<Instant>,
}

/// A changed file: its new content, or `None` when it was deleted.
#[derive(Clone, Debug)]
pub struct Update {
    pub path: String,
    pub content: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub path: String,
    pub line: u64,
    pub kind: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RefHit {
    pub path: String,
    pub count: u64,
    /// The first few lines it appears on.
    pub lines: Vec<u64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Match {
    pub path: String,
    pub line: u64,
    pub text: String,
    /// With `Query::context`: the lines just before and after it (each clipped as `text` is).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct SearchResult {
    pub matches: Vec<Match>,
    pub files_scanned: u64,
    /// Lines in them that are too long for the expression ([`REGEX`]), and weren't matched with it.
    pub long_lines: u64,
    /// It stopped before it had looked at everything (at its limit, or its time): there may be more.
    pub truncated: bool,
    /// Then: where the same search goes on ([`Look::after`]).
    pub next: Option<String>,
    /// The index's head the search ran at.
    pub head: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Query {
    pub text: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub limit: usize,
    /// Lines of context kept around each match (at most 3).
    pub context: usize,
}

#[derive(Clone, Copy, Debug, Serialize, Default)]
pub struct Stats {
    pub files: u64,
    pub symbols: u64,
    pub refs: u64,
    pub trigrams: u64,
    /// Files whose text is kept, and what the texts take, packed.
    pub texts: u64,
    pub text_bytes: u64,
}

/// Every repo's index under one directory.
pub struct Index {
    dir: PathBuf,
    text_room: u64,
    repos: Mutex<HashMap<String, Arc<RepoIndex>>>,
}

impl Index {
    pub fn open(dir: &Path) -> Result<Index> {
        std::fs::create_dir_all(dir)?;
        Ok(Index { dir: dir.to_path_buf(), text_room: TEXT_ROOM, repos: Mutex::new(HashMap::new()) })
    }

    /// Other room for each repo's packed texts than [`TEXT_ROOM`].
    pub fn text_room(self, bytes: u64) -> Index {
        Index { text_room: bytes, ..self }
    }

    pub fn repo(&self, repo: &str) -> Result<Arc<RepoIndex>> {
        anyhow::ensure!(!repo.is_empty() && repo.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'), "bad repo id");
        let mut m = self.repos.lock();
        if let Some(r) = m.get(repo) {
            return Ok(r.clone());
        }
        let r = Arc::new(RepoIndex::open(&self.dir.join(format!("{repo}.db")), self.text_room)?);
        m.insert(repo.to_string(), r.clone());
        Ok(r)
    }

    /// Forget a repo's index (it was deleted).
    pub fn remove(&self, repo: &str) {
        self.repos.lock().remove(repo);
        remove_file_of(&self.dir.join(format!("{repo}.db")));
    }

    /// The repos with an index on disk.
    pub fn on_disk(&self) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut v: Vec<String> = rd
            .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".db").map(str::to_string))
            .filter(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .collect();
        v.sort();
        v
    }
}

/// An index's file, with what SQLite keeps beside it.
fn remove_file_of(db: &Path) {
    for ext in ["db", "db-wal", "db-shm"] {
        let _ = std::fs::remove_file(db.with_extension(ext));
    }
}

/// Its calls read a file and can take a while: from async code, make them on a blocking thread.
pub struct RepoIndex {
    path: PathBuf,
    text_room: u64,
    /// Writes ([`RepoIndex::apply`], [`RepoIndex::clear`]).
    conn: Mutex<Connection>,
    /// Reads: the last committed state, without waiting for a write under way (WAL).
    read: Mutex<Connection>,
    /// Searches' own, free for the next: one that takes a while holds up nothing else.
    free: Mutex<Vec<Connection>>,
}

/// A text as it's kept: how long it is unpacked, and it packed.
type Packed = (usize, Vec<u8>);

/// An update of more files than one step writes ([`RepoIndex::catch_up`]). Nobody sees any of it until
/// [`CatchUp::finish`], and then all of it, with its head. One that fails or is dropped before changes nothing.
pub struct CatchUp {
    conn: Connection,
    text_room: u64,
}

impl CatchUp {
    /// Some of its files.
    pub fn write(self, updates: &[Update]) -> Result<CatchUp> {
        write_files(&self.conn, self.text_room, updates)?;
        Ok(self)
    }

    /// Its last files, and the head the index is at with them.
    pub fn finish(self, head: &str, updates: &[Update]) -> Result<()> {
        write_files(&self.conn, self.text_room, updates)?;
        set_head(&self.conn, head)?;
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }
}

/// An index as it was at one moment, for a search: updates go on beside it.
pub struct Snapshot {
    idx: Arc<RepoIndex>,
    conn: Option<Connection>,
    head: Option<String>,
}

impl Snapshot {
    /// The head the index was at.
    pub fn head(&self) -> Option<&str> {
        self.head.as_deref()
    }

    fn conn(&self) -> Result<&Connection> {
        self.conn.as_ref().ok_or_else(|| anyhow::anyhow!("the index's snapshot is over"))
    }

    /// Some files' texts, those that are kept.
    fn packed(&self, files: &[(String, Option<i64>)]) -> Result<Vec<Option<Packed>>> {
        let mut st = self.conn()?.prepare_cached("SELECT size, body FROM texts WHERE file = ?")?;
        let mut one = |id: Option<i64>| match id {
            Some(id) => st.query_row([id], |r| Ok((r.get::<_, i64>(0)? as usize, r.get(1)?))).optional(),
            None => Ok(None),
        };
        Ok(files.iter().map(|(_, id)| one(*id)).collect::<Result<_, _>>()?)
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take()
            && c.execute_batch("ROLLBACK").is_ok()
        {
            let mut free = self.idx.free.lock();
            if free.len() < KEEP {
                free.push(c);
            }
        }
    }
}

fn trigram(a: u8, b: u8, c: u8) -> u32 {
    (a as u32) << 16 | (b as u32) << 8 | c as u32
}

/// The distinct trigrams of `text`, lowercased (ASCII), at most `max`.
pub fn trigrams(text: &[u8], max: usize) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    for w in text.windows(3) {
        if w.contains(&b'\n') {
            continue;
        }
        out.insert(trigram(w[0].to_ascii_lowercase(), w[1].to_ascii_lowercase(), w[2].to_ascii_lowercase()));
        if out.len() >= max {
            break;
        }
    }
    out
}

/// Should a file be indexed: text, not too big, not minified, not vendored.
pub fn indexable(path: &str, data: &[u8]) -> bool {
    if data.len() > MAX_FILE_BYTES || data[..data.len().min(8000)].contains(&0) {
        return false;
    }
    let p = path.to_ascii_lowercase();
    const SKIP: [&str; 8] = ["node_modules/", "vendor/", "/dist/", "target/", ".min.js", ".min.css", ".lock", "-lock.json"];
    if SKIP.iter().any(|s| p.contains(s) || p.starts_with(s.trim_start_matches('/'))) {
        return false;
    }
    let lines = data.iter().filter(|b| **b == b'\n').count().max(1);
    data.len() / lines < 1000
}

impl RepoIndex {
    fn open(path: &Path, text_room: u64) -> Result<RepoIndex> {
        let mut conn = Connection::open(path)?;
        let format = |c: &Connection| c.query_row("SELECT user_version, (SELECT COUNT(*) FROM sqlite_schema) FROM pragma_user_version", [], |r| Ok((r.get(0)?, r.get(1)?)));
        let (written, tables): (i64, i64) = format(&conn)?;
        if tables > 0 && written != FORMAT {
            drop(conn);
            remove_file_of(path);
            conn = Connection::open(path)?;
        }
        if written != FORMAT {
            conn.pragma_update(None, "user_version", FORMAT)?;
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::for_writes(&conn)?;
        conn.execute_batch(SCHEMA)?;
        for index in BY_NAME {
            conn.execute_batch(index)?;
        }
        let read = Self::reader(path)?;
        Ok(RepoIndex { path: path.to_path_buf(), text_room, conn: Mutex::new(conn), read: Mutex::new(read), free: Mutex::new(Vec::new()) })
    }

    fn for_writes(conn: &Connection) -> Result<()> {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // A big update's log is cut again by later, smaller ones: SQLite would keep it as long as it was.
        conn.pragma_update(None, "journal_size_limit", WAL_KEPT)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(())
    }

    fn reader(path: &Path) -> Result<Connection> {
        let read = Connection::open(path)?;
        read.busy_timeout(std::time::Duration::from_secs(5))?;
        read.pragma_update(None, "query_only", true)?;
        Ok(read)
    }

    /// The index as it is now, for one [`search`].
    pub fn snapshot(self: &Arc<Self>) -> Result<Snapshot> {
        let free = self.free.lock().pop();
        let conn = match free {
            Some(c) => c,
            None => Self::reader(&self.path)?,
        };
        conn.execute_batch("BEGIN")?;
        // The first read is what the rest sees.
        let head = Self::head_in(&conn)?;
        Ok(Snapshot { idx: self.clone(), conn: Some(conn), head })
    }

    /// The head the index is at (`None`: never built).
    pub fn head(&self) -> Result<Option<String>> {
        Self::head_in(&self.read.lock())
    }

    fn head_in(c: &Connection) -> Result<Option<String>> {
        Ok(c.query_row("SELECT value FROM meta WHERE key = 'head'", [], |r| r.get(0)).optional()?)
    }

    /// Drop everything, for a first build: its files ([`RepoIndex::add`]), their trigrams
    /// ([`RepoIndex::post`]), the indexes by name ([`RepoIndex::by_name`]), then its head
    /// ([`RepoIndex::apply`]).
    pub fn clear(&self) -> Result<()> {
        self.conn.lock().execute_batch(
            "DROP INDEX IF EXISTS symbols_name; DROP INDEX IF EXISTS refs_name; DROP INDEX IF EXISTS refs_name_count;
             DELETE FROM texts; DELETE FROM files; DELETE FROM symbols; DELETE FROM refs; DELETE FROM tri; DELETE FROM meta;",
        )?;
        Ok(())
    }

    /// Makes one of the indexes by name (`false`: there's no `nth`).
    pub fn by_name(&self, nth: usize) -> Result<bool> {
        let Some(index) = BY_NAME.get(nth) else { return Ok(false) };
        self.conn.lock().execute_batch(index)?;
        Ok(true)
    }

    /// Begins an update of more files than one step writes. Other writes wait for its end.
    pub fn catch_up(&self) -> Result<CatchUp> {
        // Never a new file: this one may just have been removed with its repo.
        let conn = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        Self::for_writes(&conn)?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        Ok(CatchUp { conn, text_room: self.text_room })
    }

    /// Apply changed files and move the index to `head`, all at once.
    pub fn apply(&self, head: &str, updates: &[Update]) -> Result<()> {
        let mut conn = self.conn.lock();
        // Begun as a write: one that begins with a read can't wait for another writer.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        write_files(&tx, self.text_room, updates)?;
        set_head(&tx, head)?;
        tx.commit()?;
        Ok(())
    }

    /// Some of a first build's files (none of them indexed yet), without their trigrams: those are
    /// added to `postings`, for [`RepoIndex::post`]. A trigram's files are together in the index, so writing
    /// every file's as it comes would write most of the index again with each batch.
    pub fn add(&self, files: &[Update], postings: &mut Vec<Posting>) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut texts = Texts::of(&tx, self.text_room)?;
        for u in files {
            insert_file(&tx, u, postings, &mut texts)?;
        }
        texts.done(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Some of [`RepoIndex::add`]'s postings, sorted.
    pub fn post(&self, postings: &[Posting]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        insert_postings(&tx, postings)?;
        tx.commit()?;
        Ok(())
    }

    pub fn stats(&self) -> Result<Stats> {
        let c = self.read.lock();
        let n = |t: &str| c.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).map(|x| x as u64);
        Ok(Stats { files: n("files")?, symbols: n("symbols")?, refs: n("refs")?, trigrams: n("tri")?, texts: n("texts")?, text_bytes: Texts::of(&c, 0)?.bytes })
    }

    pub fn paths(&self) -> Result<Vec<String>> {
        let c = self.read.lock();
        let mut st = c.prepare("SELECT path FROM files ORDER BY path")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The head, a name's definitions and the files using it, read in one transaction (an
    /// update can't land between them).
    pub fn lookup(&self, name: &str, defs: usize, refs: usize) -> Result<(Option<String>, Vec<Symbol>, Vec<RefHit>)> {
        let mut read = self.read.lock();
        let c = read.transaction()?;
        let head = Self::head_in(&c)?;
        let mut st = c.prepare("SELECT s.name, f.path, s.line, s.kind FROM symbols s JOIN files f ON f.id = s.file WHERE s.name = ? ORDER BY f.path, s.line LIMIT ?")?;
        let found = st.query_map(params![name, defs as i64], |r| Ok(Symbol { name: r.get(0)?, path: r.get(1)?, line: r.get::<_, i64>(2)? as u64, kind: r.get(3)? }))?.collect::<Result<Vec<_>, _>>()?;
        let mut st = c.prepare("SELECT f.path, r.count, r.lines FROM refs r JOIN files f ON f.id = r.file WHERE r.name = ? ORDER BY r.count DESC, r.file LIMIT ?")?;
        let mut hits = st
            .query_map(params![name, refs as i64], |r| {
                let lines: String = r.get(2)?;
                Ok(RefHit { path: r.get(0)?, count: r.get::<_, i64>(1)? as u64, lines: lines.split(',').filter_map(|x| x.parse().ok()).collect() })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        hits.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.path.cmp(&b.path)));
        Ok((head, found, hits))
    }

    pub fn definitions(&self, name: &str, limit: usize) -> Result<Vec<Symbol>> {
        let c = self.read.lock();
        let mut st = c.prepare("SELECT s.name, f.path, s.line, s.kind FROM symbols s JOIN files f ON f.id = s.file WHERE s.name = ? ORDER BY f.path, s.line LIMIT ?")?;
        let rows = st.query_map(params![name, limit as i64], |r| Ok(Symbol { name: r.get(0)?, path: r.get(1)?, line: r.get::<_, i64>(2)? as u64, kind: r.get(3)? }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Files that use `name`, most uses first.
    pub fn references(&self, name: &str, limit: usize) -> Result<Vec<RefHit>> {
        let c = self.read.lock();
        // Ordered as `refs_name_count` is, so the limit stops the read; ties then by path.
        let mut st = c.prepare("SELECT f.path, r.count, r.lines FROM refs r JOIN files f ON f.id = r.file WHERE r.name = ? ORDER BY r.count DESC, r.file LIMIT ?")?;
        let rows = st.query_map(params![name, limit as i64], |r| {
            let lines: String = r.get(2)?;
            Ok(RefHit { path: r.get(0)?, count: r.get::<_, i64>(1)? as u64, lines: lines.split(',').filter_map(|x| x.parse().ok()).collect() })
        })?;
        let mut hits = rows.collect::<Result<Vec<_>, _>>()?;
        hits.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.path.cmp(&b.path)));
        Ok(hits)
    }

    /// How many files use `name` (fan-out, for `auto`).
    pub fn reference_count(&self, name: &str) -> Result<u64> {
        Ok(self.read.lock().query_row("SELECT COUNT(*) FROM refs WHERE name = ?", [name], |r| r.get::<_, i64>(0))? as u64)
    }

    /// For each name, the files using it outside `exclude` (the changed files themselves).
    pub fn callers_of(&self, names: &[String], exclude: &[String], per_name: usize) -> Result<Vec<(String, Vec<RefHit>)>> {
        let mut out = Vec::new();
        for n in names {
            let hits: Vec<RefHit> = self.references(n, per_name + exclude.len())?.into_iter().filter(|h| !exclude.contains(&h.path)).take(per_name).collect();
            if !hits.is_empty() {
                out.push((n.clone(), hits));
            }
        }
        Ok(out)
    }

    /// Test files that use any of `symbols` or are named after one of `paths`
    /// (`foo.rs` → `foo_test.rs`, `test_foo.py`, `foo.test.ts`, `tests/foo.rs`, …).
    pub fn related_tests(&self, paths: &[String], symbols: &[String], limit: usize) -> Result<Vec<String>> {
        let stems: BTreeSet<String> = paths.iter().filter_map(|p| stem(p)).filter(|s| s.len() >= 3).collect();
        let c = self.read.lock();
        let mut found: BTreeMap<String, u64> = BTreeMap::new();
        {
            let mut st = c.prepare("SELECT f.path, r.count FROM refs r JOIN files f ON f.id = r.file WHERE r.name = ? AND f.test = 1 LIMIT 50")?;
            for s in symbols {
                let rows = st.query_map([s], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)))?;
                for row in rows {
                    let (p, n) = row?;
                    *found.entry(p).or_default() += n;
                }
            }
        }
        let mut st = c.prepare("SELECT path FROM files WHERE test = 1")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        for p in rows {
            let p = p?;
            if let Some(s) = test_stem(&p)
                && stems.contains(&s)
            {
                *found.entry(p).or_default() += 100;
            }
        }
        let mut v: Vec<(String, u64)> = found.into_iter().filter(|(p, _)| !paths.contains(p)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        Ok(v.into_iter().take(limit).map(|(p, _)| p).collect())
    }

    /// Files most like `snippet` (Jaccard similarity of trigram sets), outside `exclude`.
    pub fn similar(&self, snippet: &str, exclude: &[String], limit: usize) -> Result<Vec<(String, f64)>> {
        let tris = trigrams(snippet.as_bytes(), 400);
        if tris.len() < 8 {
            return Ok(Vec::new());
        }
        let list: Vec<String> = tris.iter().map(|t| t.to_string()).collect();
        let c = self.read.lock();
        let sql = format!(
            "SELECT f.path, f.tri_count, COUNT(*) AS hits FROM tri JOIN files f ON f.id = tri.file WHERE tri.t IN ({}) GROUP BY tri.file ORDER BY hits DESC LIMIT 100",
            list.join(",")
        );
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as f64, r.get::<_, i64>(2)? as f64)))?;
        let n = tris.len() as f64;
        let mut out: Vec<(String, f64)> = Vec::new();
        for row in rows {
            let (p, total, hits) = row?;
            if exclude.contains(&p) {
                continue;
            }
            out.push((p, hits / (n + total - hits).max(1.0)));
        }
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
        out.truncate(limit);
        Ok(out)
    }
}

/// Files that may contain the query: those with all of its literal's trigrams, or every file when
/// it has no usable literal. By path, from `from` on, [`MAX_SCAN`] of them; and the one after those.
type Found = (Vec<(String, Option<i64>)>, Option<String>);

fn candidates(c: &Connection, q: &Query, from: &str) -> Result<Found> {
    let literals = if q.regex { regex_literals(&q.text) } else { vec![q.text.clone()] };
    let mut tris: BTreeSet<u32> = BTreeSet::new();
    for l in literals.iter().filter(|l| l.len() >= 3) {
        tris.extend(trigrams(l.as_bytes(), 10_000));
    }
    // At most 16 trigrams, spread over the literal.
    let all: Vec<u32> = tris.into_iter().collect();
    let step = all.len().div_ceil(16).max(1);
    let with = all.iter().step_by(step).map(|t| format!("SELECT file FROM tri WHERE t = {t}")).collect::<Vec<_>>().join(" INTERSECT ");
    let with = if with.is_empty() { String::new() } else { format!(" AND id IN ({with})") };
    let mut st = c.prepare(&format!("SELECT path, id FROM files WHERE path >= ?{with} ORDER BY path LIMIT ?"))?;
    let mut files: Vec<(String, Option<i64>)> = st.query_map(params![from, MAX_SCAN as i64 + 1], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let more = if files.len() > MAX_SCAN { files.pop().map(|(path, _)| path) } else { None };
    Ok((files, more))
}

/// Where a search goes on: at a file, past its first so many lines.
fn place(path: &str, lines: usize) -> Option<String> {
    Some(format!("{lines}:{path}"))
}

/// Search an index (`None`: only the changed files), files in the order of their paths.
pub async fn search(index: Option<Snapshot>, q: &Query, look: Look<'_>) -> Result<SearchResult> {
    anyhow::ensure!(!q.text.is_empty(), "empty query");
    let matcher = Matcher::new(q)?;
    let (mut past, from) = match look.after {
        Some(a) => a.split_once(':').and_then(|(n, path)| Some((n.parse::<usize>().ok()?, path))).ok_or_else(|| anyhow::anyhow!("bad after: it's an answer's next"))?,
        None => (0, ""),
    };
    let (found, more) = match &index {
        Some(i) => candidates(i.conn()?, q, from)?,
        None => (Vec::new(), None),
    };
    let mut files: Vec<(String, Option<i64>)> = found.into_iter().filter(|(p, _)| (look.path_ok)(p) && !look.changed.contains_key(p)).collect();
    let changed = look.changed.range(from.to_string()..).filter(|(p, there)| **there && more.as_ref().is_none_or(|m| *p < m) && (look.path_ok)(p));
    files.extend(changed.map(|(p, _)| (p.clone(), None)));
    files.sort_unstable();

    let mut out = SearchResult { head: index.as_ref().and_then(|i| i.head.clone()), ..Default::default() };
    let mut unpack = zstd::bulk::Decompressor::new()?;
    let limit = q.limit.clamp(1, 1000);
    let over = |looked: u64| looked > 0 && look.until.is_some_and(|t| Instant::now() >= t);
    'files: for some in files.chunks(AHEAD) {
        let kept = match &index {
            Some(i) => i.packed(some)?,
            None => some.iter().map(|_| None).collect(),
        };
        let away: Vec<&str> = some.iter().zip(&kept).filter(|(_, k)| k.is_none()).map(|((p, _), _)| p.as_str()).collect();
        let mut read = Vec::new();
        if !away.is_empty() {
            let reading = look.source.read(&away);
            read = match look.until.filter(|_| out.files_scanned > 0) {
                Some(t) => match tokio::time::timeout_at(t.into(), reading).await {
                    Ok(read) => read?,
                    Err(_) => {
                        out.next = place(&some[0].0, 0);
                        break;
                    }
                },
                None => reading.await?,
            };
        }
        let mut read = read.into_iter();
        for ((path, _), kept) in some.iter().zip(kept) {
            // A search nobody waits for any more ends here.
            tokio::task::yield_now().await;
            if over(out.files_scanned) {
                out.next = place(path, 0);
                break 'files;
            }
            let data = match kept {
                Some((size, body)) => unpack.decompress(&body, size.min(MAX_FILE_BYTES))?,
                None => read.next().ok_or_else(|| anyhow::anyhow!("a file wasn't read"))?,
            };
            out.files_scanned += 1;
            let skip = if path == from { std::mem::take(&mut past) } else { 0 };
            let until = look.until.map(|t| if out.files_scanned == 1 { t.max(Instant::now() + FIRST) } else { t });
            if let Some(line) = matcher.lines(path, &String::from_utf8_lossy(&data), skip, limit, until, &mut out) {
                out.next = place(path, line);
                break 'files;
            }
        }
    }
    out.next = out.next.or_else(|| more.and_then(|path| place(&path, 0)));
    out.truncated = out.next.is_some();
    Ok(out)
}

/// Matches lines for a [`Query`].
pub struct Matcher {
    re: Option<regex::Regex>,
    /// The longest line that's matched with `re`.
    longest: usize,
    /// Finds a literal anywhere in a text: most texts don't have it, and their lines needn't be read.
    anywhere: Option<regex::Regex>,
    needle: String,
    case_sensitive: bool,
    context: usize,
}

impl Matcher {
    pub fn new(q: &Query) -> Result<Matcher> {
        let (mut re, mut longest) = (None, 0);
        for (size, line) in REGEX.into_iter().filter(|_| q.regex) {
            match regex::RegexBuilder::new(&q.text).case_insensitive(!q.case_sensitive).size_limit(size).build() {
                Ok(r) => {
                    (re, longest) = (Some(r), line);
                    break;
                }
                Err(regex::Error::CompiledTooBig(_)) => {}
                Err(e) => anyhow::bail!("bad regex: {e}"),
            }
        }
        if q.regex && re.is_none() {
            anyhow::bail!("bad regex: it's too large to search with. Repeat less, or a smaller class: [A-Za-z0-9_] for \\w, [0-9] for \\d");
        }
        let needle = if q.case_sensitive { q.text.clone() } else { q.text.to_lowercase() };
        let anywhere = if !q.regex && q.text.is_ascii() { Some(regex::RegexBuilder::new(&regex::escape(&q.text)).case_insensitive(!q.case_sensitive).build()?) } else { None };
        Ok(Matcher { re, longest, anywhere, needle, case_sensitive: q.case_sensitive, context: q.context.min(3) })
    }

    pub fn is_match(&self, line: &str) -> bool {
        match &self.re {
            Some(re) => re.is_match(line),
            None if self.case_sensitive => line.contains(&self.needle),
            None => line.to_lowercase().contains(&self.needle),
        }
    }

    /// A text's matching lines after its first `skip`, into `out`, up to `limit` there in all, as far as it gets `until` then.
    /// Answers the lines before the first one there was no more room or time for, if there is one.
    fn lines(&self, path: &str, text: &str, skip: usize, limit: usize, until: Option<Instant>, out: &mut SearchResult) -> Option<usize> {
        if self.anywhere.as_ref().is_some_and(|re| !re.is_match(text)) {
            return None;
        }
        let lines: Vec<&str> = text.lines().collect();
        let around = |from: usize, to: usize| lines[from..to].iter().map(|l| clip(l, 300)).collect::<Vec<_>>();
        for (i, line) in lines.iter().enumerate().skip(skip) {
            if self.re.is_some() {
                if i > skip && until.is_some_and(|t| Instant::now() >= t) {
                    return Some(i);
                }
                if line.len() > self.longest {
                    out.long_lines += 1;
                    continue;
                }
            }
            if self.is_match(line) {
                if out.matches.len() >= limit {
                    return Some(i);
                }
                let (before, after) = if self.context == 0 { (Vec::new(), Vec::new()) } else { (around(i.saturating_sub(self.context), i), around(i + 1, (i + 1 + self.context).min(lines.len()))) };
                out.matches.push(Match { path: path.to_string(), line: i as u64 + 1, text: clip(line, 300), before, after });
            }
        }
        None
    }
}

/// A trigram and a file that holds it, in the order the index keeps them.
pub type Posting = (u32, i64);

/// What a repo's packed texts take, kept beside them.
struct Texts {
    bytes: u64,
    room: u64,
}

impl Texts {
    fn of(c: &Connection, room: u64) -> Result<Texts> {
        let bytes: Option<String> = c.query_row("SELECT value FROM meta WHERE key = 'text_bytes'", [], |r| r.get(0)).optional()?;
        Ok(Texts { bytes: bytes.and_then(|b| b.parse().ok()).unwrap_or(0), room })
    }

    fn done(self, tx: &Connection) -> Result<()> {
        tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('text_bytes', ?)", [self.bytes.to_string()])?;
        Ok(())
    }

    fn add(&mut self, tx: &Connection, file: i64, data: &[u8]) -> Result<()> {
        let body = zstd::bulk::compress(data, PACK)?;
        if self.bytes + body.len() as u64 <= self.room {
            self.bytes += body.len() as u64;
            tx.prepare_cached("INSERT INTO texts (file, size, body) VALUES (?, ?, ?)")?.execute(params![file, data.len() as i64, body])?;
        }
        Ok(())
    }

    fn remove(&mut self, tx: &Connection, file: i64) -> Result<()> {
        let had: Option<i64> = tx.prepare_cached("DELETE FROM texts WHERE file = ? RETURNING length(body)")?.query_row([file], |r| r.get(0)).optional()?;
        self.bytes = self.bytes.saturating_sub(had.unwrap_or(0) as u64);
        Ok(())
    }
}

/// Changed files, in place of what the index has of them.
fn write_files(tx: &Connection, text_room: u64, updates: &[Update]) -> Result<()> {
    let mut postings = Vec::new();
    let mut texts = Texts::of(tx, text_room)?;
    for u in updates {
        remove_file(tx, &u.path, &mut texts)?;
        insert_file(tx, u, &mut postings, &mut texts)?;
    }
    texts.done(tx)?;
    postings.sort_unstable();
    insert_postings(tx, &postings)
}

fn set_head(tx: &Connection, head: &str) -> Result<()> {
    tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('head', ?)", [head])?;
    Ok(())
}

/// A file's row, symbols, references and text; its trigrams go to `postings`.
fn insert_file(tx: &Connection, u: &Update, postings: &mut Vec<Posting>, texts: &mut Texts) -> Result<()> {
    let Some(data) = &u.content else { return Ok(()) };
    if !indexable(&u.path, data) {
        return Ok(());
    }
    let text = String::from_utf8_lossy(data);
    let facts = extract::extract(&u.path, &text);
    let tris = trigrams(data, MAX_TRIGRAMS_PER_FILE);
    let blob: Vec<u8> = tris.iter().flat_map(|t| t.to_le_bytes()).collect();
    tx.execute(
        "INSERT INTO files (path, lang, size, test, tri_count, tris) VALUES (?, ?, ?, ?, ?, ?)",
        params![u.path, facts.lang, data.len() as i64, is_test_path(&u.path) as i64, tris.len() as i64, blob],
    )?;
    let id = tx.last_insert_rowid();
    texts.add(tx, id, data)?;
    postings.extend(tris.iter().map(|t| (*t, id)));
    let mut st = tx.prepare_cached("INSERT INTO symbols (name, file, line, kind) VALUES (?, ?, ?, ?)")?;
    for s in &facts.symbols {
        st.execute(params![s.name, id, s.line as i64, s.kind])?;
    }
    let mut st = tx.prepare_cached("INSERT INTO refs (name, file, count, lines) VALUES (?, ?, ?, ?)")?;
    for (name, (count, lines)) in &facts.refs {
        let l: Vec<String> = lines.iter().map(|x| x.to_string()).collect();
        st.execute(params![name, id, *count as i64, l.join(",")])?;
    }
    Ok(())
}

fn insert_postings(tx: &Connection, postings: &[Posting]) -> Result<()> {
    let mut st = tx.prepare_cached("INSERT OR IGNORE INTO tri (t, file) VALUES (?, ?)")?;
    for (t, id) in postings {
        st.execute(params![*t as i64, id])?;
    }
    Ok(())
}

fn remove_file(tx: &Connection, path: &str, texts: &mut Texts) -> Result<()> {
    let row: Option<(i64, Vec<u8>)> = tx.query_row("SELECT id, tris FROM files WHERE path = ?", [path], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((id, blob)) = row else { return Ok(()) };
    {
        let mut st = tx.prepare_cached("DELETE FROM tri WHERE t = ? AND file = ?")?;
        for c in blob.as_chunks::<4>().0 {
            let t = u32::from_le_bytes(*c);
            st.execute(params![t as i64, id])?;
        }
    }
    texts.remove(tx, id)?;
    tx.execute("DELETE FROM symbols WHERE file = ?", [id])?;
    tx.execute("DELETE FROM refs WHERE file = ?", [id])?;
    tx.execute("DELETE FROM files WHERE id = ?", [id])?;
    Ok(())
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut i = max;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    format!("{}…", &s[..i])
}

/// `src/foo.rs` → `foo`.
fn stem(p: &str) -> Option<String> {
    let name = p.rsplit('/').next()?;
    Some(name.split('.').next()?.to_ascii_lowercase())
}

/// The name a test file is about: `foo_test.go`, `test_foo.py`, `foo.test.ts`, `foo.spec.js`,
/// `FooTest.java`, `foo_spec.rb`, `tests/foo.rs` → `foo`.
fn test_stem(p: &str) -> Option<String> {
    let name = p.rsplit('/').next()?;
    let base = name.split('.').next()?.to_string();
    let lower = base.to_ascii_lowercase();
    for (pre, suf) in [("", "_test"), ("test_", ""), ("", "_spec"), ("", "test"), ("", "tests")] {
        if !suf.is_empty()
            && let Some(s) = lower.strip_suffix(suf)
        {
            return Some(s.trim_end_matches('_').to_string());
        }
        if !pre.is_empty()
            && let Some(s) = lower.strip_prefix(pre)
        {
            return Some(s.to_string());
        }
    }
    // foo.test.ts / foo.spec.ts / tests/foo.rs
    Some(lower)
}

/// Literal runs a regex certainly contains (outside groups, classes and alternations).
pub fn regex_literals(pattern: &str) -> Vec<String> {
    if pattern.contains('|') {
        return Vec::new();
    }
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut depth, mut in_class) = (0usize, false);
    let mut i = 0;
    let flush = |cur: &mut String, out: &mut Vec<String>, next: Option<char>| {
        // A quantifier that allows zero makes the last char optional.
        if matches!(next, Some('?') | Some('*') | Some('{')) {
            cur.pop();
        }
        if cur.len() >= 3 {
            out.push(std::mem::take(cur));
        } else {
            cur.clear();
        }
    };
    while i < chars.len() {
        let ch = chars[i];
        if in_class {
            if ch == '\\' {
                i += 1;
            } else if ch == ']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '[' => {
                flush(&mut cur, &mut out, None);
                in_class = true;
            }
            '(' => {
                flush(&mut cur, &mut out, None);
                depth += 1;
            }
            ')' => {
                cur.clear();
                depth = depth.saturating_sub(1);
            }
            '\\' => {
                let next = chars.get(i + 1).copied();
                match next {
                    Some(c) if c.is_ascii_punctuation() && depth == 0 => {
                        let after = chars.get(i + 2).copied();
                        cur.push(c);
                        if matches!(after, Some('?') | Some('*') | Some('{') | Some('+')) {
                            flush(&mut cur, &mut out, after);
                        }
                    }
                    _ => flush(&mut cur, &mut out, None),
                }
                i += 2;
                continue;
            }
            '.' | '^' | '$' | '*' | '+' | '?' | '{' | '}' => flush(&mut cur, &mut out, None),
            c if depth == 0 => {
                let next = chars.get(i + 1).copied();
                cur.push(c);
                if matches!(next, Some('?') | Some('*') | Some('{') | Some('+')) {
                    flush(&mut cur, &mut out, next);
                }
            }
            _ => {}
        }
        i += 1;
    }
    flush(&mut cur, &mut out, None);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However little time there is, an expression gets a line further each time, and finds the same. It isn't matched with long lines,
    /// which are counted; a plain text is found there too.
    #[test]
    fn an_expression_goes_on_within_a_file_and_leaves_long_lines_out() {
        let text = format!("fn one()\nlet x = 1;\n{}fn long()\nfn two()\n", "x".repeat(REGEX[0].1));
        let query = |text: &str, regex| Query { text: text.into(), regex, case_sensitive: false, limit: 10, context: 0 };
        let found = |q: Query, until: Option<Instant>| {
            let (m, mut out, mut at, mut turns) = (Matcher::new(&q).unwrap(), SearchResult::default(), 0, 1);
            while let Some(line) = m.lines("a.rs", &text, at, q.limit, until, &mut out) {
                assert!(line > at);
                (at, turns) = (line, turns + 1);
            }
            (out.matches.iter().map(|m| m.line).collect::<Vec<_>>(), out.long_lines, turns)
        };
        assert_eq!(found(query(r"fn \w+", true), None), (vec![1, 4], 1, 1));
        assert_eq!(found(query(r"fn \w+", true), Some(Instant::now())), (vec![1, 4], 1, 4));
        assert_eq!(found(query("fn ", false), None), (vec![1, 3, 4], 0, 1));
        let longest = |re: &str| Matcher::new(&query(re, true)).unwrap().longest;
        assert_eq!((longest(r"\w+\s*=\s*\w+"), longest(r"\w{1,20}")), (4 << 10, 1 << 10));
        let e = Matcher::new(&query(r"\w{100}", true)).err().unwrap().to_string();
        assert!(e.starts_with("bad regex: it's too large"), "{e}");
    }

    #[test]
    fn literals_of_regexes() {
        assert_eq!(regex_literals(r"fn\s+parse_\w+"), vec!["parse_"]);
        assert_eq!(regex_literals(r"foo|bar"), Vec::<String>::new());
        assert_eq!(regex_literals(r"abcd?ef"), vec!["abc"]);
        assert_eq!(regex_literals(r"(optional)?required"), vec!["required"]);
        assert_eq!(regex_literals(r"[abc]def"), vec!["def"]);
        assert_eq!(regex_literals(r"a\.b\.c"), vec!["a.b.c"]);
        assert_eq!(regex_literals(r"x+yz"), Vec::<String>::new());
        assert_eq!(test_stem("src/foo_test.go").as_deref(), Some("foo"));
        assert_eq!(test_stem("tests/test_foo.py").as_deref(), Some("foo"));
        assert_eq!(test_stem("web/foo.test.ts").as_deref(), Some("foo"));
        assert_eq!(test_stem("FooTest.java").as_deref(), Some("foo"));
        assert_eq!(stem("a/b/Foo.rs").as_deref(), Some("foo"));
        assert!(indexable("src/a.rs", b"fn main() {}\n"));
        assert!(!indexable("src/a.bin", b"\0\0\0"));
        assert!(!indexable("node_modules/x/a.js", b"x"));
        assert!(!indexable("Cargo.lock", b"x"));
        assert!(!indexable("a.min.js", b"x"));
        assert!(!indexable("a.js", &vec![b'x'; 5000]));
    }
}
