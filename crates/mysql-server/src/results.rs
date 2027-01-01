//! Where a statement's results go: to the client as they come, waiting for one that reads slowly,
//! or into a cursor the client fetches from.

use crate::engine::SqlError;
use crate::io::{Broken, Input, Output};
use crate::peers::{Connections, Counted, no_memory};
use crate::scratch::{BLOCK, Block, Scratch};
use crate::told::tell;
use bytes::Bytes;
use mysql_proto::response::{self, Column, Ok as Done};
use mysql_proto::{Cursor, cap, status, value};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify};
use tokio::time::Instant;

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
/// So much is kept of rows that may not go yet ([`Results::keeps`]).
const KEEP_AT_MOST: usize = 1 << 20;

/// A file that a statement reads from its client.
#[derive(Clone, Copy, PartialEq, Eq)]
enum File {
    No,
    /// It is asked for, and the client may not have all of that yet: it will send the file whatever becomes of the
    /// statement.
    Asked,
    Comes,
}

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
    file: File,
    /// The number the answer's first packet has.
    seq: u8,
    /// Where the last row begins in what waits to be sent, and its first packet's number: the [`Output::end`] before it.
    last: (usize, u8),
    /// Up to here what waits to be sent is certain. The rows after it may come from a commit that is never stored: then
    /// the statement fails with 1053, and they don't go.
    certain: (usize, u8),
    /// Why no more rows are taken, when that isn't the client's doing.
    failed: Option<SqlError>,
}

impl<'c> Results<'c> {
    pub(crate) fn new(out: &'c mut Output, input: &'c Mutex<Input>, listener: &'c Notify, capabilities: u32, max_packet: usize) -> Results<'c> {
        let (seq, certain) = (out.packets.seq, out.end());
        Results { out, input, listener, capabilities, binary: false, max_packet, rows: false, cursor: None, file: File::No, seq, last: (0, seq), certain, failed: None }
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
        self.last = self.out.end();
        self.certain = self.last;
    }

    /// One row, which `fill` writes; nothing of it stays if that fails.
    pub fn row<E>(&mut self, fill: impl FnOnce(&mut Vec<u8>) -> Result<(), E>) -> Result<(), E> {
        if let Some(stash) = &mut self.cursor {
            return stash.push(fill);
        }
        self.last = self.out.end();
        let mut r = Ok(());
        self.out.packets.packet(|o| r = fill(o));
        if r.is_err() {
            self.out.cut(self.last);
        }
        r
    }

    /// The rows that are about to be given take so many bytes themselves.
    pub fn given(&mut self, bytes: usize) {
        self.out.beside = bytes;
    }

    /// Whether [`Results::room`] lets rows go now, which the client has before the statement is over.
    pub fn goes(&self) -> bool {
        self.cursor.is_none() && self.out.packets.out.len() >= SEND_AT
    }

    /// Whether rows that aren't certain yet are kept here for now: a commit they come from takes a while to be stored, and
    /// on a busy database there is always another. So whoever reads much waits once for many rows, not for each few. What waits
    /// is counted, however much it is: a row that there is no room for is refused here, and not when it could go.
    pub fn keeps(&mut self) -> Result<bool, Gone> {
        // (Nor do those before it go, which aren't certain either.)
        Ok(self.counted(self.certain)? && self.out.packets.out.len() < KEEP_AT_MOST)
    }

    /// Count what waits to be sent. `false`: there's no room for more, but what is here may stay until it goes. When the last row is
    /// too much it ends the statement, and what is here is cut back to `to`.
    fn counted(&mut self, to: (usize, u8)) -> Result<bool, Gone> {
        // (What was kept for a while finds no room any more: it goes, and the last row with it, if that is a usual one.)
        let kept = self.last.0 >= SEND_AT && self.out.packets.out.len() - self.last.0 <= SEND_AT;
        match self.out.count() {
            Ok(()) => Ok(true),
            Err(_) if kept => Ok(false),
            Err(full) => {
                self.out.cut(to);
                self.out.packets.out.shrink_to(SEND_AT);
                self.failed = Some(no_memory(full));
                Err(Gone)
            }
        }
    }

    /// Wait until there is room for more rows: at once, or when the client has taken those before.
    pub async fn room(&mut self) -> Result<(), Gone> {
        if let Some(stash) = &mut self.cursor {
            return stash.spill(false).await;
        }
        if self.out.packets.out.len() < SEND_AT {
            return Ok(());
        }
        // (The row that is too much isn't sent; those before it may have been.)
        self.counted(self.last)?;
        // Whoever calls this knows that they may go. If the flush is broken off, what it has begun to send isn't taken back.
        self.certain = self.out.end();
        self.out.flush().await?;
        self.certain = self.out.end();
        Ok(())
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
        self.last = self.out.end();
        self.certain = self.last;
    }

    /// `LOAD DATA LOCAL`: ask the client for the file `name`, which [`Results::file_chunk`] reads.
    /// Only of a client that said it sends files ([`cap::LOCAL_FILES`]).
    pub async fn open_file(&mut self, name: &[u8]) -> Result<(), Gone> {
        self.out.packets.packet(|o| response::local_file(o, name));
        self.file = File::Asked;
        self.asked().await
    }

    /// The client has what asks it for the file.
    async fn asked(&mut self) -> Result<(), Gone> {
        if self.file == File::Asked {
            if self.out.flush().await.is_err() {
                self.file = File::No;
                return Err(Gone);
            }
            self.listener.notify_one();
            let mut input = self.input.lock().await;
            input.packets.seq = self.out.packets.seq;
            input.frames = self.out.frames;
            self.file = File::Comes;
        }
        Ok(())
    }

    /// The file's next bytes; `None` at its end.
    pub async fn file_chunk(&mut self) -> Result<Option<Bytes>, Gone> {
        self.asked().await?;
        if self.file == File::No {
            return Ok(None);
        }
        let mut input = self.input.lock().await;
        let chunk = tokio::select! {
            c = input.recv(self.max_packet, Instant::now() + Duration::from_secs(120), None) => c,
            _ = self.out.close.cancelled() => Err(Broken::Gone),
        };
        match chunk {
            Ok(c) if c.is_empty() => {
                self.file = File::No;
                self.out.answer(input.packets.seq, input.frames);
                Ok(None)
            }
            Ok(c) => Ok(Some(c)),
            Err(_) => {
                self.file = File::No;
                self.out.gone = true;
                Err(Gone)
            }
        }
    }

    /// The connection was killed: nothing more is sent.
    pub(crate) fn give_up(self) {
        self.out.beside = 0;
        self.out.packets.out.clear();
        self.out.gone = true;
    }

    /// The statement is over: write its error, if it has one. Returns the cursor it left open.
    pub(crate) async fn finish(mut self, r: Result<(), SqlError>) -> Option<Stash> {
        // The rows are gone, whatever became of them.
        self.out.beside = 0;
        let _ = self.out.count();
        while self.file != File::No {
            // The client sends all of its file, whatever became of the statement.
            if self.file_chunk().await.is_err() {
                return None;
            }
        }
        let cursor = self.cursor.take();
        let r = self.failed.take().map_or(r, Err);
        let (e, unsent) = match (r, cursor) {
            (Ok(()), None) => return None,
            (Ok(()), Some(mut stash)) => match stash.finish().await {
                Ok(()) => return Some(stash),
                Err(e) => (e, true),
            },
            (Err(e), None) => {
                if e.code == 1053 {
                    self.out.cut(self.certain);
                }
                (e, false)
            }
            (Err(e), Some(mut stash)) => (stash.failed.take().unwrap_or(e), true),
        };
        if unsent {
            // A cursor's columns, which nobody has seen.
            self.out.cut((0, self.seq));
        }
        tell(&mut self.out.packets, &e, true);
        None
    }
}

/// The rows of a cursor: a few in memory, the others in blocks of the node's disk. MySQL makes a
/// temporary table of them too.
pub(crate) struct Stash {
    /// Rows with their lengths in front, from `at` on. The last of them may go on in the next block.
    rows: Vec<u8>,
    at: usize,
    blocks: VecDeque<(Block, usize)>,
    disk: Arc<Scratch>,
    of: Arc<Connections>,
    share: Counted,
    failed: Option<SqlError>,
}

/// As much stays in memory.
const SMALL: usize = 16 << 10;

impl Stash {
    pub fn new(disk: Arc<Scratch>, of: &Arc<Connections>) -> Stash {
        Stash { rows: Vec::new(), at: 0, blocks: VecDeque::new(), disk, of: of.clone(), share: of.memory(), failed: None }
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
        Ok(())
    }

    /// Put whole blocks on the disk; the last one too when `all`.
    async fn spill(&mut self, all: bool) -> Result<(), Gone> {
        if let Err(full) = self.share.set(self.rows.capacity()) {
            self.failed.get_or_insert_with(|| no_memory(full));
        }
        if self.failed.is_some() {
            return Err(Gone);
        }
        let end = if all { self.rows.len() } else { self.rows.len() / BLOCK * BLOCK };
        if end == 0 {
            return Ok(());
        }
        // (A row may have 64 MB: what is left isn't moved for each block.)
        let rows = std::mem::take(&mut self.rows);
        for block in rows[..end].chunks(BLOCK) {
            let counted = match self.of.cursor_block() {
                Ok(c) => c,
                Err(full) => {
                    self.failed = Some(SqlError::new(1114, "HY000", format!("There is no room for more of a cursor's rows ({full}): fetch without a cursor, or fewer rows")));
                    return Err(Gone);
                }
            };
            self.failed = match self.disk.write(block.to_vec(), counted).await {
                Ok(b) => {
                    self.blocks.push_back((b, block.len()));
                    continue;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "a cursor's rows couldn't be written");
                    Some(SqlError::new(3, "HY000", "Error writing a cursor's rows"))
                }
            };
            return Err(Gone);
        }
        self.rows = rows[end..].to_vec();
        Ok(())
    }

    async fn finish(&mut self) -> Result<(), SqlError> {
        let all = !self.blocks.is_empty() || self.rows.len() > SMALL;
        let _ = self.spill(all).await;
        self.rest();
        self.failed.take().map_or(Ok(()), Err)
    }

    /// Until the next fetch it holds no more than it has to.
    pub fn rest(&mut self) {
        self.rows.drain(..self.at);
        self.at = 0;
        self.rows.shrink_to_fit();
        let _ = self.share.set(self.rows.capacity());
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
            let Some((block, len)) = self.blocks.pop_front() else { return Ok(None) };
            self.rows.drain(..self.at);
            self.at = 0;
            let more = block.read(len).await.map_err(|e| {
                tracing::warn!(error = %e, "a cursor's rows couldn't be read");
                SqlError::new(2, "HY000", "Error reading a cursor's rows")
            })?;
            self.share.set(self.rows.len() + more.len()).map_err(no_memory)?;
            self.rows.extend_from_slice(&more);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::Wire;
    use crate::peers::{Budgets, ByDatabase};
    use budget::{Budget, Share};
    use bytes::BytesMut;
    use mysql_proto::compress::{self, Algorithm};
    use std::io;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use tokio_util::sync::CancellationToken;

    /// A client's end of the connection, which takes what is sent or, for a while, nothing at all.
    #[derive(Clone, Default)]
    struct Client {
        stopped: Arc<AtomicBool>,
        got: Arc<parking_lot::Mutex<Vec<u8>>>,
    }

    impl AsyncRead for Client {
        fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, _: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }

    impl AsyncWrite for Client {
        fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
            if self.stopped.load(Relaxed) {
                return Poll::Pending;
            }
            self.got.lock().extend_from_slice(b);
            Poll::Ready(Ok(b.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl Client {
        /// The packets it got, whose numbers have to follow each other: a client ends the connection otherwise.
        fn packets(&self, compression: Option<Algorithm>) -> Vec<Vec<u8>> {
            let (mut raw, mut plain, mut frame) = (BytesMut::from(&self.got.lock()[..]), BytesMut::new(), 0);
            match compression {
                Some(a) => while compress::decode(a, &mut frame, &mut raw, &mut plain).expect("a frame in its order") {},
                None => plain = raw.split(),
            }
            assert!(raw.is_empty(), "half a frame");
            let mut out: Vec<Vec<u8>> = Vec::new();
            while !plain.is_empty() {
                let (len, number) = (u32::from_le_bytes([plain[0], plain[1], plain[2], 0]) as usize, plain[3]);
                assert_eq!(number, out.len() as u8, "the number of packet {}", out.len());
                out.push(plain[4..4 + len].to_vec());
                let _ = plain.split_to(4 + len);
            }
            out
        }
    }

    fn row(n: usize) -> Vec<u8> {
        format!("row {n:05} ").repeat(100).into_bytes()
    }

    fn give(results: &mut Results<'_>, n: usize) {
        results.row(|o| { o.extend_from_slice(&row(n)); Ok::<_, ()>(()) }).unwrap();
    }

    /// A long answer is packed without keeping the thread from others, in one piece and in many, also if its client takes all at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn who_packs_much_holds_nobody_up() {
        for (rows, of) in [(1, 4 << 20), (128, 32 << 10)] {
            // (Letters without any order, or there is hardly anything to pack.)
            let mut x = 7u64;
            let mut letter = || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; b'a' + (x % 23) as u8 };
            let text: Vec<u8> = (0..of).map(|_| letter()).collect();
            let packs = async move {
                let (client, listener) = (Client::default(), Notify::new());
                let mut wire = Wire::new(Box::new(client.clone()), CancellationToken::new());
                wire.compress(Some(Algorithm::Zlib));
                let mut results = Results::new(&mut wire.output, &wire.input, &listener, 0, 1 << 24);
                results.columns(&[], 0);
                let began = Instant::now();
                for _ in 0..rows {
                    results.row(|o| { o.extend_from_slice(&text); Ok::<_, ()>(()) }).unwrap();
                    results.room().await.unwrap();
                }
                (began.elapsed(), client.got.lock().len())
            };
            let ((took, went), held) = tokio::spawn(steps::longest(packs)).await.unwrap();
            assert!(went > 2 << 20 && held < took / 4, "{rows} rows of {of} bytes, {went} packed: {took:?}, and a step of {held:?}");
        }
    }

    /// Rows that may go are on their way when the statement is stopped, and the client takes nothing just then. What has
    /// begun to go isn't taken back by the error that follows, nor is its number.
    #[tokio::test]
    async fn an_error_follows_rows_whose_sending_was_broken_off() {
        for compression in [None, Some(Algorithm::Zlib), Some(Algorithm::Zstd { level: 3 })] {
            let client = Client::default();
            let mut wire = Wire::new(Box::new(client.clone()), CancellationToken::new());
            wire.compress(compression);
            let listener = Notify::new();
            let mut results = Results::new(&mut wire.output, &wire.input, &listener, 0, 1 << 24);
            results.columns(&[], 0);
            // Those before have gone, and so what is certain ends where nothing waits any more.
            (0..40).for_each(|n| give(&mut results, n));
            results.room().await.unwrap();
            (40..80).for_each(|n| give(&mut results, n));
            client.stopped.store(true, Relaxed);
            assert!(tokio::time::timeout(Duration::from_millis(20), results.room()).await.is_err(), "the client takes nothing");
            client.stopped.store(false, Relaxed);
            assert!(results.finish(Err(SqlError::new(1053, "08S01", "gone"))).await.is_none());
            wire.output.flush().await.unwrap();
            let packets = client.packets(compression);
            let (error, rows) = packets[2..].split_last().unwrap();
            assert!(rows.iter().cloned().eq((0..80).map(row)), "{compression:?}: {} rows", rows.len());
            assert_eq!(error[..3], [&[0xff][..], &1053u16.to_le_bytes()].concat(), "{compression:?}");
        }
    }

    /// Rows that aren't certain yet are kept until there is no room for more. Then they go, once they are certain: that there
    /// is no room to keep them is no reason to fail the statement.
    #[tokio::test]
    async fn rows_that_were_kept_go_when_there_is_no_room_for_more() {
        const ROOM: usize = 200 << 10;
        let share = || Share { node: ROOM, owner: ROOM, database: ROOM };
        let budgets = Budgets { memory: Budget::new(share()), asleep: Budget::new(share()), cursors: Budget::new(share()), connections: Budget::new(share()) };
        let peers = Arc::new(ByDatabase::new(budgets));
        let of = peers.of("db", None);
        for compression in [None, Some(Algorithm::Zlib)] {
            let client = Client::default();
            let mut wire = Wire::new(Box::new(client.clone()), CancellationToken::new());
            wire.compress(compression);
            wire.output.share = Some(of.memory());
            let listener = Notify::new();
            let mut results = Results::new(&mut wire.output, &wire.input, &listener, 0, 1 << 24);
            results.columns(&[], 0);
            let (mut sure, mut kept) = (false, 0);
            for n in 0..600 {
                give(&mut results, n);
                if results.goes() && !sure {
                    if results.keeps().unwrap() {
                        kept += 1;
                        assert_eq!(client.got.lock().len(), 0, "rows went before they were certain");
                        continue;
                    }
                    sure = true;
                }
                assert!(results.room().await.is_ok(), "{compression:?}: row {n} fails the statement");
            }
            assert!(sure && kept > 10, "{compression:?}: {kept} rows were kept, and there was always room");
            results.done(&Done::default());
            assert!(results.finish(Ok(())).await.is_none());
            wire.output.flush().await.unwrap();
            let packets = client.packets(compression);
            let (end, rows) = packets[2..].split_last().unwrap();
            assert!(rows.iter().cloned().eq((0..600).map(row)), "{compression:?}: {} rows", rows.len());
            assert_eq!(end[0], 0xfe, "{compression:?}");
        }
    }

    /// A large row that may not go yet is counted while it waits. One that there is no room for is refused before that, and what was
    /// kept before it isn't sent with the error: none of it is certain.
    #[tokio::test]
    async fn a_large_row_is_counted_before_it_waits() {
        const ROOM: usize = 8 << 20;
        let share = || Share { node: ROOM, owner: ROOM, database: ROOM };
        let budgets = Budgets { memory: Budget::new(share()), asleep: Budget::new(share()), cursors: Budget::new(share()), connections: Budget::new(share()) };
        let memory = budgets.memory.clone();
        let peers = Arc::new(ByDatabase::new(budgets));
        let of = peers.of("db", None);
        for (size, fits) in [(2 << 20, true), (12 << 20, false)] {
            let client = Client::default();
            let mut wire = Wire::new(Box::new(client.clone()), CancellationToken::new());
            wire.output.share = Some(of.memory());
            let listener = Notify::new();
            let mut results = Results::new(&mut wire.output, &wire.input, &listener, 0, 1 << 24);
            results.columns(&[], 0);
            for n in 0..50 {
                give(&mut results, n);
                assert!(!results.goes() || results.keeps() == Ok(true));
            }
            results.row(|o| { o.resize(o.len() + size, b'x'); Ok::<_, ()>(()) }).unwrap();
            assert!(results.goes());
            if fits {
                assert_eq!(results.keeps(), Ok(false));
                assert!(memory.held() >= size, "{} counted for {size}", memory.held());
                continue;
            }
            assert_eq!(results.keeps(), Err(Gone));
            assert!(memory.held() < 1 << 20, "{} counted", memory.held());
            // (What was read is never stored: the 1053 for that doesn't get as far as the client.)
            assert!(results.finish(Err(SqlError::new(1053, "08S01", "the database is moving"))).await.is_none());
            wire.output.flush().await.unwrap();
            let packets = client.packets(None);
            assert_eq!(packets[2][..3], [&[0xff][..], &1041u16.to_le_bytes()].concat(), "{} packets", packets.len());
            assert_eq!(packets.len(), 3, "rows went that aren't certain");
        }
    }
}
