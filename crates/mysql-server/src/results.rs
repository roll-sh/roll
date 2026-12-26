//! Where a statement's results go: to the client as they come, waiting for one that reads slowly,
//! or into a cursor the client fetches from.

use crate::engine::SqlError;
use crate::io::{Broken, Input, Output};
use crate::peers::Connections;
use bytes::Bytes;
use mysql_proto::response::{self, Column, Ok as Done};
use mysql_proto::{Cursor, cap, status, value};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Mutex, Notify};

/// The client isn't there any more: nobody wants the rest of the results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gone;

impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the client is gone")
    }
}

impl std::error::Error for Gone {}

/// Sent once this much has collected.
const SEND_AT: usize = 32 << 10;

/// Takes a statement's results. For each: [`Results::columns`], [`Results::row`]s with
/// [`Results::room`] between them and [`Results::done`]; or [`Results::done`] alone for a statement
/// without rows. An error is returned, not written.
pub struct Results<'c> {
    out: &'c mut Output,
    input: &'c Mutex<Input>,
    /// Tells who listens for the client leaving to let go of `input`.
    listener: &'c Notify,
    capabilities: u32,
    binary: bool,
    max_packet: usize,
    /// Rows are being sent.
    rows: bool,
    /// A cursor was asked for, and what it holds.
    cursor: Option<Stash>,
    /// The client is sending a file.
    file: bool,
    /// The number the answer's first packet has.
    seq: u8,
}

impl<'c> Results<'c> {
    pub(crate) fn new(out: &'c mut Output, input: &'c Mutex<Input>, listener: &'c Notify, capabilities: u32, max_packet: usize) -> Results<'c> {
        let seq = out.packets.seq;
        Results { out, input, listener, capabilities, binary: false, max_packet, rows: false, cursor: None, file: false, seq }
    }

    pub(crate) fn binary_rows(mut self, cursor: Option<Stash>) -> Self {
        self.binary = true;
        self.cursor = cursor;
        self
    }

    /// Rows go in the binary form ([`mysql_proto::value::Row`]), not as text
    /// ([`mysql_proto::value::text`]).
    pub fn binary(&self) -> bool {
        self.binary
    }

    /// A result with rows begins. `status` is the session's.
    pub fn columns(&mut self, columns: &[Column], status: u16) {
        self.out.packets.packet(|o| value::column_count(o, columns.len()));
        for c in columns {
            self.out.packets.packet(|o| c.encode(o));
        }
        self.rows = true;
        if self.cursor.is_some() {
            let done = Done { status: status | status::CURSOR_EXISTS, ..Done::default() };
            self.out.packets.packet(|o| done.end_of_rows(o, self.capabilities));
        } else if self.capabilities & cap::DEPRECATE_EOF == 0 {
            self.out.packets.packet(|o| response::eof(o, 0, status));
        }
    }

    /// One row, which `fill` writes; nothing of it stays if that fails.
    pub fn row<E>(&mut self, fill: impl FnOnce(&mut Vec<u8>) -> Result<(), E>) -> Result<(), E> {
        if let Some(stash) = &mut self.cursor {
            return stash.push(fill);
        }
        let packets = &mut self.out.packets;
        let (at, seq) = (packets.out.len(), packets.seq);
        let mut r = Ok(());
        packets.packet(|o| r = fill(o));
        if r.is_err() {
            packets.out.truncate(at);
            packets.seq = seq;
        }
        r
    }

    /// Wait until there is room for more rows: at once, or when the client has taken those before.
    pub async fn room(&mut self) -> Result<(), Gone> {
        if let Some(stash) = &mut self.cursor {
            return stash.spill(false).await;
        }
        if self.out.packets.out.len() >= SEND_AT { self.out.flush().await } else { Ok(()) }
    }

    /// A result ends.
    pub fn done(&mut self, done: &Done<'_>) {
        let capabilities = self.capabilities;
        if !std::mem::take(&mut self.rows) {
            self.cursor = None;
            self.out.packets.packet(|o| done.encode(o, capabilities));
        } else if self.cursor.is_none() {
            self.out.packets.packet(|o| done.end_of_rows(o, capabilities));
        }
    }

    /// `LOAD DATA LOCAL`: ask the client for the file `name`, which [`Results::file_chunk`] reads.
    /// Only of a client that said it sends files ([`cap::LOCAL_FILES`]).
    pub async fn open_file(&mut self, name: &[u8]) -> Result<(), Gone> {
        self.out.packets.packet(|o| response::local_file(o, name));
        self.out.flush().await?;
        self.listener.notify_one();
        let mut input = self.input.lock().await;
        input.packets.seq = self.out.packets.seq;
        input.frames = self.out.frames;
        self.file = true;
        Ok(())
    }

    /// The file's next bytes; `None` at its end.
    pub async fn file_chunk(&mut self) -> Result<Option<Bytes>, Gone> {
        if !self.file {
            return Ok(None);
        }
        let mut input = self.input.lock().await;
        let chunk = tokio::select! {
            c = input.recv(self.max_packet, Duration::from_secs(30)) => c,
            _ = self.out.close.cancelled() => Err(Broken::Gone),
        };
        match chunk {
            Ok(c) if c.is_empty() => {
                self.file = false;
                self.out.answer(input.packets.seq, input.frames);
                Ok(None)
            }
            Ok(c) => Ok(Some(c)),
            Err(_) => {
                self.file = false;
                self.out.gone = true;
                Err(Gone)
            }
        }
    }

    /// The statement is over: write its error, if it has one. Returns the cursor it left open.
    pub(crate) async fn finish(mut self, r: Result<(), SqlError>) -> Option<Stash> {
        while self.file {
            // The client sends all of its file, whatever became of the statement.
            if self.file_chunk().await.is_err() {
                return None;
            }
        }
        let cursor = self.cursor.take();
        let (e, unsent) = match (r, cursor) {
            (Ok(()), None) => return None,
            (Ok(()), Some(mut stash)) => match stash.finish().await {
                Ok(()) => return Some(stash),
                Err(e) => (e, true),
            },
            (Err(e), None) => (e, false),
            (Err(e), Some(mut stash)) => (stash.failed.take().unwrap_or(e), true),
        };
        if unsent {
            // A cursor's columns, which nobody has seen.
            self.out.packets.out.clear();
            self.out.packets.seq = self.seq;
        }
        self.out.packets.packet(|o| response::error(o, e.code, Some(&e.state), &e.message));
        None
    }
}

/// The rows of a cursor: in memory, or in a file without a name once they are many. MySQL makes a
/// temporary table of them too.
pub(crate) struct Stash {
    /// Rows with their lengths in front, from `at` on.
    rows: Vec<u8>,
    at: usize,
    file: Option<tokio::fs::File>,
    directory: PathBuf,
    /// Counted in the database's cursor bytes, at most `max` of them.
    bytes: u64,
    max: u64,
    of: Arc<Connections>,
    failed: Option<SqlError>,
}

const IN_MEMORY: usize = 256 << 10;

impl Stash {
    pub fn new(directory: PathBuf, max: u64, of: Arc<Connections>) -> Stash {
        Stash { rows: Vec::new(), at: 0, file: None, directory, bytes: 0, max, of, failed: None }
    }

    fn push<E>(&mut self, fill: impl FnOnce(&mut Vec<u8>) -> Result<(), E>) -> Result<(), E> {
        let start = self.rows.len();
        self.rows.extend_from_slice(&[0; 4]);
        if let Err(e) = fill(&mut self.rows) {
            self.rows.truncate(start);
            return Err(e);
        }
        let len = self.rows.len() - start;
        self.rows[start..start + 4].copy_from_slice(&((len - 4) as u32).to_le_bytes());
        self.bytes += len as u64;
        self.of.cursor_bytes.fetch_add(len as u64, Ordering::Relaxed);
        Ok(())
    }

    async fn spill(&mut self, all: bool) -> Result<(), Gone> {
        if self.failed.is_some() {
            return Err(Gone);
        }
        if self.of.cursor_bytes.load(Ordering::Relaxed) > self.max {
            self.failed = Some(SqlError::new(1114, "HY000", format!("The open cursors of this database hold over {} MB of rows: fetch without a cursor, or fewer rows", self.max >> 20)));
            return Err(Gone);
        }
        if self.rows.len() < IN_MEMORY && !(all && self.file.is_some()) {
            return Ok(());
        }
        let r = async {
            if self.file.is_none() {
                self.file = Some(tokio::fs::File::from_std(tempfile::tempfile_in(&self.directory)?));
            }
            let file = self.file.as_mut().expect("just made");
            file.write_all(&self.rows).await?;
            file.flush().await
        }
        .await;
        if let Err(e) = r {
            tracing::warn!(error = %e, "a cursor's file couldn't be written");
            self.failed = Some(SqlError::new(3, "HY000", "Error writing a cursor's rows"));
            return Err(Gone);
        }
        self.rows.clear();
        Ok(())
    }

    async fn finish(&mut self) -> Result<(), SqlError> {
        let spilled = self.spill(true).await;
        if let Some(e) = self.failed.take() {
            return Err(e);
        }
        if spilled.is_ok()
            && let Some(f) = &mut self.file
        {
            f.rewind().await.map_err(read_error)?;
        }
        Ok(())
    }

    /// The next row; `None` after the last.
    pub async fn next(&mut self) -> Result<Option<&[u8]>, SqlError> {
        loop {
            let mut c = Cursor(&self.rows[self.at..]);
            if let Ok(row) = c.u32().and_then(|n| c.take(n as usize)) {
                let (from, len) = (self.at + 4, row.len());
                self.at = from + len;
                return Ok(Some(&self.rows[from..from + len]));
            }
            let Some(f) = &mut self.file else { return Ok(None) };
            self.rows.drain(..self.at);
            self.at = 0;
            self.rows.reserve(IN_MEMORY);
            if f.read_buf(&mut self.rows).await.map_err(read_error)? == 0 {
                return Ok(None);
            }
        }
    }
}

fn read_error(e: std::io::Error) -> SqlError {
    tracing::warn!(error = %e, "a cursor's file couldn't be read");
    SqlError::new(2, "HY000", "Error reading a cursor's rows")
}

impl Drop for Stash {
    fn drop(&mut self) {
        self.of.cursor_bytes.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}
