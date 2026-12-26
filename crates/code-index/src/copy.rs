//! An index as one file of its own ([`Index::copy`]), so that whoever follows a repo next takes it
//! over ([`Index::check`], [`Index::put`]) instead of reading every file again.

use super::{BY_NAME, FORMAT, Index, RepoIndex, SCHEMA, remove_file_of};
use anyhow::{Context, Result, ensure};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Pages one step of a copy writes (1 MB), and after how many steps they're on the disk. Left to pile
/// up they'd go there all at once, and whoever writes beside it would wait for them.
const STEP: i32 = 256;
const SYNC: u32 = 8;
/// How long the write-ahead log may get while a copy is made (it can't be folded back meanwhile).
const LOG_MOST: u64 = 256 << 20;

/// A file beside the indexes, gone when this is dropped.
pub struct Beside {
    path: PathBuf,
}

impl Beside {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        remove_file_of(&self.path);
    }
}

/// An index as it was at `head`, in one file.
pub struct Copied {
    pub file: Beside,
    pub head: String,
}

/// An index that isn't one any more, whatever SQLite says of its file.
#[derive(Debug)]
pub(super) struct Damaged;

impl std::fmt::Display for Damaged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the index is damaged")
    }
}

impl std::error::Error for Damaged {}

/// Whether the index itself is what's wrong (and not its disk, or a read from elsewhere): only a new
/// one helps.
pub fn damaged(e: &anyhow::Error) -> bool {
    use rusqlite::Error as Sql;
    e.downcast_ref::<Damaged>().is_some()
        || e.chain().filter_map(|c| c.downcast_ref::<Sql>()).any(|e| {
            matches!(e, Sql::InvalidColumnType(..) | Sql::FromSqlConversionFailure(..) | Sql::IntegralValueOutOfRange(..))
                || matches!(e.sqlite_error_code(), Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase | ErrorCode::ConstraintViolation))
        })
}

impl Index {
    /// A new file's place in the indexes' folder, for something of a repo's.
    pub fn beside(&self, repo: &str) -> Result<Beside> {
        Ok(Beside { path: self.new_path(repo)? })
    }

    /// A repo's index copied to a file, as it is now: updates go on beside it. `None` while it has
    /// none. `rest` is told how long each step took, and ends the copy with an error.
    pub fn copy(&self, repo: &str, mut rest: impl FnMut(Duration) -> Result<()>) -> Result<Option<Copied>> {
        let from = self.snapshot(repo)?;
        let Some(head) = from.head().map(str::to_string) else { return Ok(None) };
        let log = from.idx.path.with_extension("db-wal");
        let file = self.beside(repo)?;
        let mut to = Connection::open(file.path())?;
        // Nobody needs what a copy that's cut off leaves.
        to.pragma_update(None, "journal_mode", "OFF")?;
        to.pragma_update(None, "synchronous", "OFF")?;
        // The snapshot's own transaction is what it reads, so an update beside it doesn't start it again.
        let copy = Backup::new(from.conn()?, &mut to)?;
        let written = std::fs::OpenOptions::new().write(true).open(file.path())?;
        for n in 1u32.. {
            let started = Instant::now();
            match copy.step(STEP)? {
                StepResult::Done => break,
                StepResult::More => {}
                _ => anyhow::bail!("the index is busy"),
            }
            if n.is_multiple_of(SYNC) {
                written.sync_data()?;
            }
            ensure!(std::fs::metadata(&log).map_or(0, |m| m.len()) <= LOG_MOST, "too much was written meanwhile");
            rest(started.elapsed())?;
        }
        drop(copy);
        to.close().map_err(|(_, e)| e)?;
        Ok(Some(Copied { file, head }))
    }

    /// Whether a file from elsewhere is an index at `head`, as this version writes them. Nothing in it
    /// is run, and nothing is written.
    pub fn check(&self, file: &Beside, head: &str) -> Result<()> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let c = Connection::open_with_flags(uri(file.path()), flags)?;
        c.pragma_update(None, "trusted_schema", false)?;
        let format: i64 = c.query_row("SELECT user_version FROM pragma_user_version", [], |r| r.get(0))?;
        ensure!(format == FORMAT, "it has format {format}, not {FORMAT}");
        let ours = Connection::open_in_memory()?;
        ours.execute_batch(SCHEMA)?;
        for index in BY_NAME {
            ours.execute_batch(index)?;
        }
        ensure!(schema(&c)? == schema(&ours)?, "it holds other tables than an index");
        ensure!(RepoIndex::head_in(&c)?.as_deref() == Some(head), "it isn't at the head it should be at");
        Ok(())
    }

    /// Opens a checked file as an index beside the repo's own, which it can become ([`Index::put`]).
    pub fn open_beside(&self, file: Beside) -> Result<Arc<RepoIndex>> {
        let mut idx = RepoIndex::open(file.path(), self.text_room)?;
        idx.beside = Some(file);
        Ok(Arc::new(idx))
    }

    /// `idx` (of [`Index::open_beside`]) is the repo's index from now on. Reads under way end on the
    /// one before; a write must not be under way.
    pub fn put(&self, repo: &str, idx: Arc<RepoIndex>) -> Result<Arc<RepoIndex>> {
        let mut idx = Arc::try_unwrap(idx).map_err(|_| anyhow::anyhow!("the index is still being written"))?;
        if let Some(file) = idx.beside.take() {
            std::mem::forget(file);
        }
        let idx = Arc::new(idx);
        let before = self.repos.lock().insert(repo.to_string(), idx.clone());
        // Open files stay readable without their name.
        match before {
            Some(before) => remove_file_of(&before.path),
            None => remove_file_of(&self.dir.join(format!("{repo}.db"))),
        }
        Ok(idx)
    }

    /// The bytes free where the indexes are (0: not known).
    #[cfg(unix)]
    pub fn room(&self) -> u64 {
        rustix::fs::statvfs(&self.dir).map_or(0, |s| s.f_bavail.saturating_mul(s.f_frsize))
    }

    #[cfg(not(unix))]
    pub fn room(&self) -> u64 {
        0
    }
}

/// What a database holds: its tables, indexes and triggers, and how each is defined.
fn schema(c: &Connection) -> Result<Vec<(String, String, Option<String>)>> {
    let mut st = c.prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY type, name")?;
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>().context("reading its tables")
}

/// The file alone, as it is: without a write-ahead log, and without making one.
fn uri(path: &Path) -> String {
    let path = path.to_string_lossy();
    let mut out = String::from("file:");
    for b in path.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out + "?immutable=1"
}
