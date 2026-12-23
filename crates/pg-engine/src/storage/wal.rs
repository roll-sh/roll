//! Write-ahead log: one record per commit, `[len][crc][ts | entries]`, fsynced before the
//! commit becomes visible. A new file starts with every memtable; files are deleted once their
//! commits are in SSTs.

use super::sst::{get_varint, put_varint};
use crate::error::{Result, internal};
use bytes::Bytes;
use super::durable::DFile;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use tracing::warn;

pub fn wal_path(dir: &Path, seq: u64) -> PathBuf {
    dir.join(format!("{seq:016x}.wal"))
}

pub struct WalWriter {
    file: std::sync::Arc<DFile>,
    pub seq: u64,
    pub max_ts: u64,
    /// The records' end, those still in `buf` included.
    pub bytes: u64,
    /// Records appended and not written to the file yet (`flush`): group commits' wait for
    /// the fsync that covers them, which writes them all with one write.
    buf: Vec<u8>,
    /// Where `buf` goes in the file.
    written: u64,
    /// The file is zero-filled up to here, ahead of the records (0: not at all).
    zeroed: u64,
    /// Zero-fill this much at a time (0: never, records extend the file).
    prealloc: u64,
    /// Direct groups each occupy whole sectors. An unaligned immediate
    /// write switches the rest of this file back to buffered I/O.
    direct: bool,
    /// Offset in buf of the last record's length word.
    last: usize,
}

/// A WAL prefix selected under the commit lock. The leader keeps sync_lock
/// through the write and sync. Any failure fences the store.
pub(super) struct Group {
    file: std::sync::Arc<DFile>,
    write: Option<(u64, Vec<u8>)>,
}

impl Group {
    pub(super) fn sync(self) -> std::io::Result<()> {
        if let Some((offset, bytes)) = self.write {
            direct::write(&self.file, offset, &bytes)?;
        }
        self.file.sync_data()
    }
}

mod direct;

/// How far ahead a synced WAL is zero-filled: an fdatasync of records written into
/// allocated, already-sized space has no file metadata to flush (Postgres zero-fills its WAL
/// segments for the same reason), so most commits' fsyncs write just their data.
pub const PREALLOC: u64 = 1 << 20;

pub type Entry = (Vec<u8>, Option<Bytes>);

impl WalWriter {
    /// A new WAL file. `sync` (the store fsyncs its commits): zero-filled `PREALLOC` bytes at
    /// a time ahead of its records, and its directory entry made durable now, before any
    /// commit in it is: an fdatasync of the file doesn't cover its name, and a power cut
    /// would otherwise take the file, with every commit acknowledged in it, along.
    pub fn create(dir: &Path, seq: u64, sync: bool) -> Result<WalWriter> {
        Self::create_with(dir, seq, sync, || super::durable::sync_dir(dir).map_err(Into::into))
    }

    pub(super) fn create_with(
        dir: &Path,
        seq: u64,
        sync: bool,
        sync_dir: impl FnOnce() -> Result<()>,
    ) -> Result<WalWriter> {
        let file = DFile::open_write(&wal_path(dir, seq))?;
        if sync {
            sync_dir()?;
        }
        let prealloc = if sync { PREALLOC } else { 0 };
        let bytes = file.metadata()?.len();
        Ok(WalWriter {
            direct: sync && bytes == 0 && file.try_direct(),
            last: 0,
            file: std::sync::Arc::new(file),
            seq,
            max_ts: 0,
            bytes,
            buf: Vec::with_capacity(4096),
            written: bytes,
            zeroed: bytes,
            prealloc,
        })
    }

    /// Append commit `ts`'s record, in memory: `flush` writes it (`sync` too).
    pub fn append(&mut self, ts: u64, entries: &[Entry]) {
        let at = self.buf.len();
        self.last = at;
        self.buf.extend_from_slice(&[0u8; 8]);
        self.buf.extend_from_slice(&ts.to_le_bytes());
        put_varint(&mut self.buf, entries.len() as u64);
        for (k, v) in entries {
            put_varint(&mut self.buf, k.len() as u64);
            self.buf.extend_from_slice(k);
            match v {
                Some(v) => {
                    put_varint(&mut self.buf, v.len() as u64 + 1);
                    self.buf.extend_from_slice(v);
                }
                None => put_varint(&mut self.buf, 0),
            }
        }
        let len = (self.buf.len() - at - 8) as u32;
        let crc = crc32fast::hash(&self.buf[at + 8..]);
        self.buf[at..at + 4].copy_from_slice(&len.to_le_bytes());
        self.buf[at + 4..at + 8].copy_from_slice(&crc.to_le_bytes());
        self.bytes = self.written + self.buf.len() as u64;
        self.max_ts = self.max_ts.max(ts);
    }

    /// `append`, with the file's space for the record taken first (zero-filled ahead, as
    /// `flush` would): on a full disk the commit fails here, taken back before it is applied
    /// anywhere, and later commits go on once there is space. (A group commit's record is
    /// written by the fsync it waits for, after its writes are in the memtable: a write
    /// failing then can't be taken back, and the store closed, every later statement failing
    /// with "database is closed".) Writes into zero-filled space need none.
    pub fn append_reserved(&mut self, ts: u64, entries: &[Entry]) -> Result<()> {
        let (len, bytes, max_ts) = (self.buf.len(), self.bytes, self.max_ts);
        let last = self.last;
        self.append(ts, entries);
        if self.prealloc > 0
            && self.bytes > self.zeroed
            && let Err(e) = self.zero_fill(self.bytes)
        {
            self.buf.truncate(len);
            self.last = last;
            (self.bytes, self.max_ts) = (bytes, max_ts);
            return Err(e);
        }
        Ok(())
    }

    /// Zero-fill the file from `zeroed` to `end` at least, `prealloc` ahead.
    fn zero_fill(&mut self, end: u64) -> Result<()> {
        // (A zero record length ends replay: the zeroes past the last record are no records.)
        let to = end.max(self.zeroed + self.prealloc);
        let to = if self.direct {
            let to = to.next_multiple_of(4096);
            direct::zero(&self.file, self.zeroed, (to - self.zeroed) as usize)?;
            to
        } else {
            let zeros = vec![0u8; (to - self.zeroed) as usize];
            self.file.write_all_at(&zeros, self.zeroed)?;
            to
        };
        self.zeroed = to;
        Ok(())
    }

    pub(super) fn direct(&self) -> bool {
        self.direct
    }

    /// Direct pwrite can block on I/O. Detach the reserved prefix so the
    /// next group can append meanwhile. No two groups write the same sector.
    /// Pad inside the final checksummed record, after its counted entries.
    pub(super) fn group(&mut self) -> Result<Group> {
        let write = if self.direct && !self.buf.is_empty()
            && self.bytes <= self.zeroed && self.buf.len() <= u32::MAX as usize - 511
        {
            let end = self.buf.len().next_multiple_of(512);
            if end != self.buf.len() {
                self.buf.resize(end, 0);
                let record = &mut self.buf[self.last..];
                let len = (record.len() - 8) as u32;
                let crc = crc32fast::hash(&record[8..]);
                record[..4].copy_from_slice(&len.to_le_bytes());
                record[4..8].copy_from_slice(&crc.to_le_bytes());
            }
            let offset = self.written;
            self.written += end as u64;
            self.bytes = self.written;
            Some((offset, std::mem::replace(&mut self.buf, Vec::with_capacity(512))))
        } else {
            self.flush()?;
            None
        };
        Ok(Group { file: self.handle(), write })
    }

    /// `append`, written now (with the records appended before it). On an error it is taken
    /// back: the commit fails.
    pub fn append_now(&mut self, ts: u64, entries: &[Entry]) -> Result<()> {
        let (len, bytes, max_ts) = (self.buf.len(), self.bytes, self.max_ts);
        let last = self.last;
        self.append(ts, entries);
        if let Err(e) = self.flush() {
            self.buf.truncate(len);
            self.last = last;
            (self.bytes, self.max_ts) = (bytes, max_ts);
            return Err(e);
        }
        Ok(())
    }

    /// Write the records appended since the last write, in one write. On an error they stay
    /// to be written again.
    pub fn flush(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        // Immediate (including async) writes keep their buffered behavior.
        // The store excludes outstanding direct writes before calling flush.
        if self.direct {
            self.file.set_direct(false)?;
            self.direct = false;
        }
        let end = self.written + self.buf.len() as u64;
        if self.prealloc > 0 && end > self.zeroed {
            self.zero_fill(end)?;
        }
        self.file.write_all_at(&self.buf, self.written)?;
        self.written = end;
        self.buf.clear();
        // (A burst's buffer isn't kept for good.)
        if self.buf.capacity() > 1 << 20 {
            self.buf.shrink_to(4096);
        }
        Ok(())
    }

    /// Write and fsync every record appended.
    pub fn sync(&mut self) -> Result<()> {
        self.flush()?;
        self.file.sync_data()?;
        Ok(())
    }

    /// The file, to fsync without holding the writer (group commit): `flush` first.
    pub fn handle(&self) -> std::sync::Arc<DFile> {
        self.file.clone()
    }
}

/// Every WAL file in `dir`, by sequence number.
pub fn list(dir: &Path) -> Result<Vec<u64>> {
    let mut seqs = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let name = e?.file_name();
        let name = name.to_string_lossy();
        if let Some(hex) = name.strip_suffix(".wal")
            && let Ok(seq) = u64::from_str_radix(hex, 16)
        {
            seqs.push(seq);
        }
    }
    seqs.sort_unstable();
    Ok(seqs)
}

/// Replay a WAL file. A torn record at the end (crash mid-write) ends the file cleanly.
pub fn replay(path: &Path, mut f: impl FnMut(u64, Vec<Entry>)) -> Result<u64> {
    let mut data = Vec::new();
    File::open(path)?.read_to_end(&mut data)?;
    let mut pos = 0usize;
    let mut max_ts = 0;
    while pos + 8 <= data.len() {
        let len = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        let crc = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap());
        // The zero-filled space after the last record (`PREALLOC`).
        if len == 0 {
            break;
        }
        if pos + 8 + len > data.len() {
            warn!(path = %path.display(), "torn WAL record at end of file; ignoring it");
            break;
        }
        let rec = &data[pos + 8..pos + 8 + len];
        if crc32fast::hash(rec) != crc {
            warn!(path = %path.display(), offset = pos, "WAL checksum mismatch; stopping replay here");
            break;
        }
        let ts = u64::from_le_bytes(rec[0..8].try_into().unwrap());
        let mut p = 8;
        let n = get_varint(rec, &mut p)? as usize;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            let kl = get_varint(rec, &mut p)? as usize;
            let k = rec
                .get(p..p + kl)
                .ok_or_else(|| internal("bad WAL record"))?
                .to_vec();
            p += kl;
            let vl = get_varint(rec, &mut p)? as usize;
            let v = if vl == 0 {
                None
            } else {
                let v = Bytes::copy_from_slice(
                    rec.get(p..p + vl - 1)
                        .ok_or_else(|| internal("bad WAL record"))?,
                );
                p += vl - 1;
                Some(v)
            };
            entries.push((k, v));
        }
        max_ts = max_ts.max(ts);
        f(ts, entries);
        pos += 8 + len;
    }
    Ok(max_ts)
}

#[test]
fn replay_sector_groups_then_buffered_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = wal_path(dir.path(), 1);
    let mut wal = WalWriter::create(dir.path(), 1, true).unwrap();
    // Exercise the same framing on filesystems without direct I/O.
    wal.direct = true;
    let record = |i: u8, size| (vec![i], Some(Bytes::from(vec![i; size])));
    let mut expected = Vec::new();
    let mut add = |wal: &mut WalWriter, i, size| {
        let entries = vec![record(i, size)];
        wal.append_reserved(u64::from(i), &entries).unwrap();
        expected.push((u64::from(i), entries));
    };
    add(&mut wal, 1, 25);
    add(&mut wal, 2, 200);
    let first = wal.group().unwrap();
    assert_eq!(wal.bytes, 512);
    // Appends can reserve more space while the leader writes its own
    // detached prefix. The new record cannot land in that prefix.
    add(&mut wal, 3, PREALLOC as usize);
    first.sync().unwrap();
    let mut one = Vec::new();
    replay(&path, |ts, entries| one.push((ts, entries))).unwrap();
    assert_eq!(one, [(1, vec![record(1, 25)]), (2, vec![record(2, 200)])]);
    wal.group().unwrap().sync().unwrap();
    let prefix = wal.bytes;
    assert_eq!(prefix, 512 + PREALLOC + 512);
    add(&mut wal, 4, 491); // 21 header, key and length bytes, exactly one sector.
    wal.group().unwrap().sync().unwrap();
    assert_eq!(wal.bytes, prefix + 512);
    add(&mut wal, 5, 3180); // One record across two file blocks.
    wal.group().unwrap().sync().unwrap();
    add(&mut wal, 6, 37);
    let entries = vec![record(7, 50)];
    wal.append_now(7, &entries).unwrap();
    assert!(!wal.direct());
    expected.push((7, entries));
    wal.append_reserved(8, &[]).unwrap();
    wal.group().unwrap().sync().unwrap();
    expected.push((8, vec![]));
    drop(wal);
    let mut actual = Vec::new();
    replay(&path, |ts, entries| actual.push((ts, entries))).unwrap();
    assert!(actual == expected);
    // Torn final sector of group 2. Only group 1 was acknowledged.
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(prefix - 512).unwrap();
    actual.clear();
    replay(&path, |ts, entries| actual.push((ts, entries))).unwrap();
    assert_eq!(actual, one);
}
