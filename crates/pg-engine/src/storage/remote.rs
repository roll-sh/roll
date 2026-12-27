//! The data directory's durable state kept elsewhere. With `ROLL_ENGINE_REMOTE=<socket>` set,
//! every change `durable` makes is told to the process listening on that unix socket (roll's
//! `pg-remote`, which keeps it in object storage), and an fsync returns once that process has
//! everything the fsync promises. The local files are a cache then: they aren't fsynced, and
//! the next start gets its directory from the other side, never from what a crash left here.
//!
//! One request a line, one answer a line, as JSON. A connection carries one call at a time and
//! calls that wait at the same moment each have one, so a commit never waits behind a big file's
//! upload. A change is made here first and told before the call returns: the other side reads the
//! bytes from the file itself, and hears of changes in the order one thread makes them.
//!
//! Once a call fails nothing more is told: every later one fails too, and the stores fence
//! themselves as after a failed fsync. A change left out in the middle would make what is kept
//! there a state this directory never had.

use super::durable::Change;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Dirty ranges of a file kept apart; more than this and they are told as one that covers them.
const MAX_RANGES: usize = 64;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Call<'a> {
    /// A file made (or emptied, `truncate`) or opened to write. Answered with its id.
    Open { path: &'a Path, truncate: bool },
    /// Keep these ranges (start, end) of file `id`, and every change told before.
    Sync { id: u64, ranges: Vec<(u64, u64)> },
    /// Keep a whole file, by its path, and every change told before.
    SyncPath { path: &'a Path },
    /// Keep every change told before.
    SyncDir { path: &'a Path },
    Rename { from: &'a Path, to: &'a Path },
    Remove { path: &'a Path },
    MakeDirs { path: &'a Path },
}

#[derive(Deserialize)]
struct Answer {
    /// `Open`'s: the file's id (none: the file isn't kept).
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

struct Link {
    socket: PathBuf,
    idle: Mutex<Vec<BufReader<UnixStream>>>,
    broken: AtomicBool,
}

static LINK: OnceLock<Option<Link>> = OnceLock::new();

fn link() -> Option<&'static Link> {
    LINK.get_or_init(|| {
        let socket = std::env::var_os("ROLL_ENGINE_REMOTE").filter(|v| !v.is_empty())?;
        Some(Link { socket: socket.into(), idle: Mutex::default(), broken: AtomicBool::new(false) })
    })
    .as_ref()
}

/// Whether the durable state is kept elsewhere.
pub(super) fn on() -> bool {
    link().is_some()
}

impl Link {
    fn call(&self, call: &Call<'_>) -> io::Result<Answer> {
        if self.broken.load(Ordering::Acquire) {
            return Err(io::Error::other("the data directory's storage is gone"));
        }
        self.exchange(call).inspect_err(|e| {
            if !self.broken.swap(true, Ordering::AcqRel) {
                tracing::error!(error = %e, "the data directory's storage failed: nothing more is kept");
            }
        })
    }

    fn exchange(&self, call: &Call<'_>) -> io::Result<Answer> {
        let idle = self.idle.lock().pop();
        let mut conn = match idle {
            Some(c) => c,
            None => BufReader::new(UnixStream::connect(&self.socket)?),
        };
        let mut line = serde_json::to_vec(call)?;
        line.push(b'\n');
        conn.get_mut().write_all(&line)?;
        let mut answer = String::new();
        if conn.read_line(&mut answer)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let answer: Answer = serde_json::from_str(&answer)?;
        if let Some(e) = answer.error {
            return Err(io::Error::other(e));
        }
        self.idle.lock().push(conn);
        Ok(answer)
    }
}

/// A file written through `durable`, and what of it was written since its last sync.
pub(super) struct Kept {
    id: u64,
    dirty: Mutex<Vec<(u64, u64)>>,
}

/// A file just opened to write.
pub(super) fn opened(path: &Path, truncate: bool) -> io::Result<Option<Kept>> {
    let Some(l) = link() else { return Ok(None) };
    let path = std::path::absolute(path)?;
    let id = l.call(&Call::Open { path: &path, truncate })?.id;
    Ok(id.map(|id| Kept { id, dirty: Mutex::default() }))
}

impl Kept {
    pub(super) fn wrote(&self, off: u64, len: usize) {
        if len > 0 {
            add(&mut self.dirty.lock(), off, off + len as u64);
        }
    }

    pub(super) fn sync(&self) -> io::Result<()> {
        let Some(l) = link() else { return Ok(()) };
        let ranges = std::mem::take(&mut *self.dirty.lock());
        l.call(&Call::Sync { id: self.id, ranges }).map(drop)
    }
}

fn add(ranges: &mut Vec<(u64, u64)>, start: u64, end: u64) {
    match ranges.last_mut() {
        Some(last) if start <= last.1 && end >= last.0 => *last = (last.0.min(start), last.1.max(end)),
        _ => ranges.push((start, end)),
    }
    if ranges.len() > MAX_RANGES {
        let all = ranges.iter().fold((u64::MAX, 0), |a, r| (a.0.min(r.0), a.1.max(r.1)));
        *ranges = vec![all];
    }
}

pub(super) fn sync_path(path: &Path) -> Option<io::Result<()>> {
    let l = link()?;
    Some(std::path::absolute(path).and_then(|path| l.call(&Call::SyncPath { path: &path }).map(drop)))
}

pub(super) fn sync_dir(path: &Path) -> Option<io::Result<()>> {
    let l = link()?;
    Some(std::path::absolute(path).and_then(|path| l.call(&Call::SyncDir { path: &path }).map(drop)))
}

/// A change to a directory's entries, just made.
pub(super) fn changed(what: &Change<'_>) -> io::Result<()> {
    let Some(l) = link() else { return Ok(()) };
    let abs = |p: &Path| std::path::absolute(p);
    match what {
        Change::Rename(from, to) => l.call(&Call::Rename { from: &abs(from)?, to: &abs(to)? }),
        Change::Remove(path) => l.call(&Call::Remove { path: &abs(path)? }),
        Change::MakeDirs(path) => l.call(&Call::MakeDirs { path: &abs(path)? }),
    }
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_join_and_stay_few() {
        let mut r = Vec::new();
        add(&mut r, 0, 10);
        add(&mut r, 10, 20);
        add(&mut r, 5, 8);
        assert_eq!(r, [(0, 20)]);
        for i in 1..=MAX_RANGES as u64 {
            add(&mut r, i * 100, i * 100 + 1);
        }
        assert_eq!(r, [(0, MAX_RANGES as u64 * 100 + 1)]);
    }
}
