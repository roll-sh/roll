//! Disk for the rows of cursors: one file of the node's, without a name, given out in blocks. A cursor
//! costs no file of its own, and all of them together no more than the node allows.

use parking_lot::Mutex;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

pub(crate) const BLOCK: usize = 64 << 10;

pub(crate) struct Scratch {
    directory: PathBuf,
    /// Blocks there may be.
    most: u32,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    file: Option<Arc<File>>,
    /// Blocks before `end` that nobody has.
    free: Vec<u32>,
    end: u32,
}

/// A block of the file, until it is dropped.
pub(crate) struct Block {
    of: Arc<Scratch>,
    file: Arc<File>,
    at: u32,
    /// Blocks its database has.
    whose: Arc<AtomicU32>,
}

impl Scratch {
    pub fn new(directory: PathBuf, bytes: u64) -> Scratch {
        Scratch { directory, most: u32::try_from(bytes / BLOCK as u64).unwrap_or(u32::MAX), state: Mutex::default() }
    }

    /// Write a block for whoever has `whose` already; `None` if there is no room for them. Nobody gets
    /// more than they leave free: those who want all of it end with equal shares, and there is as much
    /// again for the next.
    pub async fn write(self: &Arc<Self>, data: Vec<u8>, whose: &Arc<AtomicU32>) -> io::Result<Option<Block>> {
        let (me, whose) = (self.clone(), whose.clone());
        on_disk(move || {
            let Some(block) = me.take(whose)? else { return Ok(None) };
            block.file.write_all_at(&data, block.offset())?;
            Ok(Some(block))
        })
        .await
    }

    fn take(self: Arc<Self>, whose: Arc<AtomicU32>) -> io::Result<Option<Block>> {
        let mut s = self.state.lock();
        if whose.load(Ordering::Relaxed) >= self.most - (s.end - s.free.len() as u32) {
            return Ok(None);
        }
        let file = match &s.file {
            Some(f) => f.clone(),
            None => {
                let f = Arc::new(tempfile::tempfile_in(&self.directory)?);
                s.file = Some(f.clone());
                f
            }
        };
        let at = match s.free.pop() {
            Some(at) => at,
            None if s.end < self.most => {
                s.end += 1;
                s.end - 1
            }
            None => return Ok(None),
        };
        whose.fetch_add(1, Ordering::Relaxed);
        drop(s);
        Ok(Some(Block { of: self, file, at, whose }))
    }

    #[cfg(test)]
    fn used(&self) -> usize {
        let s = self.state.lock();
        s.end as usize - s.free.len()
    }
}

impl Block {
    fn offset(&self) -> u64 {
        self.at as u64 * BLOCK as u64
    }

    /// The first `len` bytes of it, which gives the block back.
    pub async fn read(self, len: usize) -> io::Result<Vec<u8>> {
        on_disk(move || {
            let mut data = vec![0; len];
            self.file.read_exact_at(&mut data, self.offset())?;
            Ok(data)
        })
        .await
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        let mut s = self.of.state.lock();
        self.whose.fetch_sub(1, Ordering::Relaxed);
        s.free.push(self.at);
        if s.free.len() == s.end as usize {
            // Nobody has any: the disk gets its room back with the file.
            *s = State::default();
        }
    }
}

async fn on_disk<T: Send + 'static>(f: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn blocks_are_used_again_and_have_an_end() {
        let s = Arc::new(Scratch::new(std::env::temp_dir(), 3 * BLOCK as u64));
        // Each by somebody else.
        let write = async |n: u8| s.write(vec![n; 1000 * n as usize], &Arc::default()).await.unwrap();
        let (a, b, c) = (write(1).await.unwrap(), write(2).await.unwrap(), write(3).await.unwrap());
        assert!(write(4).await.is_none());
        assert_eq!(b.read(2000).await.unwrap(), vec![2; 2000]);
        let d = write(4).await.unwrap();
        assert_eq!((d.at, s.used()), (1, 3));
        assert_eq!((a.read(1000).await.unwrap(), c.read(3000).await.unwrap(), d.read(4000).await.unwrap()), (vec![1; 1000], vec![3; 3000], vec![4; 4000]));
        assert!(s.used() == 0 && s.state.lock().file.is_none());
    }

    #[tokio::test]
    async fn whoever_wants_all_of_it_leaves_some_for_the_others() {
        let s = Arc::new(Scratch::new(std::env::temp_dir(), 90 * BLOCK as u64));
        let all: Vec<Arc<AtomicU32>> = (0..8).map(|_| Arc::default()).collect();
        let mut blocks = Vec::new();
        for _ in 0..100 {
            for whose in &all {
                blocks.extend(s.write(vec![1; 10], whose).await.unwrap());
            }
        }
        assert_eq!((all.iter().map(|w| w.load(Ordering::Relaxed)).collect::<Vec<_>>(), s.used()), (vec![10; 8], 80));
        assert!(s.write(vec![1; 10], &Arc::default()).await.unwrap().is_some());
        blocks.clear();
        assert_eq!(all[0].load(Ordering::Relaxed), 0);
    }
}
