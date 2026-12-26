//! The node's disk cache of what was read from object storage: one bounded file for all databases,
//! still good after a restart. It has no index in memory: ten million blocks on disk cost no memory,
//! and neither do ten thousand databases that sleep.
//!
//! The file is a row of sets of 2 MiB; a key's hash says which one holds it. A set is a page that
//! lists its entries, and 511 pages of data written round and round, skipping once over what was
//! read since. Every entry has a checksum over its key and bytes: a torn write, a stale header or a
//! damaged disk is a miss, never a wrong page. Nothing here is ever the only copy, so nothing is
//! synced.

use parking_lot::Mutex;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

const UNIT: usize = 4096;
const SET: u64 = 2 << 20;
const UNITS: usize = SET as usize / UNIT;
const ENTRY: usize = 32;
const ENTRIES: usize = UNIT / ENTRY - 1;
/// Longer values are kept in pieces.
const PIECE: usize = 256 << 10;

pub(crate) struct Disk {
    file: File,
    sets: u64,
    /// One for each set, modulo.
    locks: Vec<Mutex<()>>,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    key: u128,
    len: u32,
    crc: u32,
    /// Its first unit in the set; the header is unit 0.
    at: u16,
    used: bool,
}

impl Entry {
    fn units(&self) -> usize {
        (self.len as usize).div_ceil(UNIT)
    }

    fn end(&self) -> usize {
        self.at as usize + self.units()
    }
}

/// What a set holds, and where its next entry goes.
struct Header {
    next: usize,
    entries: Vec<Entry>,
}

impl Header {
    fn read(b: &[u8; UNIT]) -> Self {
        let next = u16::from_le_bytes([b[0], b[1]]) as usize;
        let entries = b[ENTRY..].as_chunks::<ENTRY>().0.iter().filter_map(|e| {
            let u32_at = |i: usize| u32::from_le_bytes(e[i..i + 4].try_into().expect("4 bytes"));
            let e = Entry {
                key: u128::from_le_bytes(e[..16].try_into().expect("16 bytes")),
                len: u32_at(16),
                crc: u32_at(20),
                at: u16::from_le_bytes([e[24], e[25]]),
                used: e[26] != 0,
            };
            (e.at > 0 && e.len > 0 && e.len as usize <= PIECE && e.end() <= UNITS).then_some(e)
        });
        Self { next: if (1..UNITS).contains(&next) { next } else { 1 }, entries: entries.collect() }
    }

    fn write(&self) -> [u8; UNIT] {
        let mut b = [0; UNIT];
        b[..2].copy_from_slice(&(self.next as u16).to_le_bytes());
        for (e, b) in self.entries.iter().zip(b[ENTRY..].as_chunks_mut::<ENTRY>().0) {
            b[..16].copy_from_slice(&e.key.to_le_bytes());
            b[16..20].copy_from_slice(&e.len.to_le_bytes());
            b[20..24].copy_from_slice(&e.crc.to_le_bytes());
            b[24..26].copy_from_slice(&e.at.to_le_bytes());
            b[26] = e.used.into();
        }
        b
    }

    /// Room for `units`, taken from the entries that are next, though not those read since the last
    /// time round.
    fn place(&mut self, units: usize) -> usize {
        loop {
            if self.next + units > UNITS {
                self.next = 1;
            }
            let (start, end) = (self.next, self.next + units);
            let hit = self.entries.iter_mut().find(|e| e.used && (e.at as usize) < end && e.end() > start);
            if let Some(e) = hit {
                e.used = false;
                self.next = e.end();
                continue;
            }
            self.entries.retain(|e| e.at as usize >= end || e.end() <= start);
            if self.entries.len() == ENTRIES {
                // Many small ones: the next one gives up its line.
                let oldest = (0..ENTRIES).min_by_key(|i| (self.entries[*i].at as usize + UNITS - end) % UNITS);
                self.entries.swap_remove(oldest.expect("the header is full"));
            }
            self.next = end;
            return start;
        }
    }
}

impl Disk {
    /// The cache in `dir`, for this process alone, of at most `bytes`.
    pub fn open(dir: &Path, bytes: u64) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(dir.join("pages.cache"))?;
        file.try_lock().map_err(|e| io::Error::other(format!("the cache in {} is in use: {e}", dir.display())))?;
        let sets = (bytes / SET).max(1);
        if file.metadata()?.len() != sets * SET {
            // Another size puts keys in other sets.
            file.set_len(0)?;
            file.set_len(sets * SET)?;
        }
        Ok(Self { file, sets, locks: (0..256).map(|_| Mutex::new(())).collect() })
    }

    /// The value and nothing else, or `None`. Blocks for the disk's time.
    pub fn get(&self, key: u128, len: usize) -> Option<Vec<u8>> {
        let mut out = vec![0; len];
        for (i, piece) in out.chunks_mut(PIECE).enumerate() {
            self.get_piece(key.wrapping_add(i as u128), piece)?;
        }
        Some(out)
    }

    pub fn put(&self, key: u128, value: &[u8]) {
        for (i, piece) in value.chunks(PIECE).enumerate() {
            if let Err(e) = self.put_piece(key.wrapping_add(i as u128), piece) {
                tracing::warn!("the page cache on disk: {e}");
                return;
            }
        }
    }

    fn set(&self, key: u128) -> (u64, &Mutex<()>) {
        // The key is a hash with an offset added: mix it, or neighbours would share a set.
        let set = xxhash_rust::xxh3::xxh3_64(&key.to_le_bytes()) % self.sets;
        (set * SET, &self.locks[(set % self.locks.len() as u64) as usize])
    }

    fn header(&self, set: u64) -> io::Result<Header> {
        let mut b = [0; UNIT];
        self.file.read_exact_at(&mut b, set)?;
        Ok(Header::read(&b))
    }

    fn get_piece(&self, key: u128, out: &mut [u8]) -> Option<()> {
        let (set, lock) = self.set(key);
        let _one = lock.lock();
        let mut h = self.header(set).ok()?;
        let e = h.entries.iter_mut().find(|e| e.key == key && e.len as usize == out.len())?;
        self.file.read_exact_at(out, set + (e.at as usize * UNIT) as u64).ok()?;
        if crc(key, out) != e.crc {
            return None;
        }
        if !std::mem::replace(&mut e.used, true) {
            let _ = self.file.write_all_at(&h.write(), set);
        }
        Some(())
    }

    fn put_piece(&self, key: u128, value: &[u8]) -> io::Result<()> {
        if value.is_empty() {
            return Ok(());
        }
        let (set, lock) = self.set(key);
        let _one = lock.lock();
        let mut h = self.header(set)?;
        let crc = crc(key, value);
        if h.entries.iter().any(|e| e.key == key && e.crc == crc) {
            return Ok(());
        }
        h.entries.retain(|e| e.key != key);
        let at = h.place(value.len().div_ceil(UNIT));
        self.file.write_all_at(value, set + (at * UNIT) as u64)?;
        h.entries.push(Entry { key, len: value.len() as u32, crc, at: at as u16, used: false });
        self.file.write_all_at(&h.write(), set)
    }
}

fn crc(key: u128, value: &[u8]) -> u32 {
    crc32c::crc32c_append(crc32c::crc32c(&key.to_le_bytes()), value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(key: u128) -> Vec<u8> {
        let mut v = (key * 0x9e37_79b9_7f4a_7c15).to_le_bytes().repeat(20_000);
        v.truncate([100, 4096, 20_000, 60_000, 300_000][key as usize % 5]);
        v
    }

    #[test]
    fn answers_right_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let disk = Disk::open(dir.path(), 8 << 20).unwrap();
        assert!(Disk::open(dir.path(), 8 << 20).is_err(), "one process");
        let get = |d: &Disk, k: u128| d.get(k << 32, value(k).len());
        let mut found = 0;
        for k in 0..600u128 {
            disk.put(k << 32, &value(k));
            for hot in 0..=k.min(3) {
                assert!(get(&disk, hot) == Some(value(hot)), "{hot} is read all the time, so kept ({k})");
            }
        }
        for k in 0..600 {
            if let Some(v) = get(&disk, k) {
                assert_eq!(v, value(k));
                found += 1;
            }
        }
        assert!((50..600).contains(&found), "{found} of 600 in an eighth of the room they need");
        assert_eq!(disk.file.metadata().unwrap().len(), 8 << 20);

        // The same after a restart, and what the disk damaged is a miss.
        drop(disk);
        let disk = Disk::open(dir.path(), 8 << 20).unwrap();
        assert_eq!(get(&disk, 3), Some(value(3)));
        let mut noise = vec![0; 8 << 20];
        disk.file.read_exact_at(&mut noise, 0).unwrap();
        for i in (0..noise.len()).step_by(1000) {
            noise[i] ^= 0x55;
        }
        disk.file.write_all_at(&noise, 0).unwrap();
        for k in 0..600 {
            assert!(get(&disk, k).is_none_or(|v| v == value(k)));
        }
    }
}
