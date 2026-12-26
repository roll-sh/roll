//! Disk for the rows of cursors: one file of the node's, without a name, given out in blocks. A cursor
//! costs no file of its own, and all of them together no more than the node allows.

use parking_lot::Mutex;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;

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
}

impl Scratch {
    pub fn new(directory: PathBuf, bytes: u64) -> Scratch {
        Scratch { directory, most: u32::try_from(bytes / BLOCK as u64).unwrap_or(u32::MAX), state: Mutex::default() }
    }

    /// Write a block; `None` if there is no room.
    pub async fn write(self: &Arc<Self>, data: Vec<u8>) -> io::Result<Option<Block>> {
        let me = self.clone();
        on_disk(move || {
            let Some(block) = me.take()? else { return Ok(None) };
            block.file.write_all_at(&data, block.offset())?;
            Ok(Some(block))
        })
        .await
    }

    fn take(self: Arc<Self>) -> io::Result<Option<Block>> {
        let mut s = self.state.lock();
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
        drop(s);
        Ok(Some(Block { of: self, file, at }))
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
        let write = async |n: u8| s.write(vec![n; 1000 * n as usize]).await.unwrap();
        let (a, b, c) = (write(1).await.unwrap(), write(2).await.unwrap(), write(3).await.unwrap());
        assert!(write(4).await.is_none());
        assert_eq!(b.read(2000).await.unwrap(), vec![2; 2000]);
        let d = write(4).await.unwrap();
        assert_eq!((d.at, s.used()), (1, 3));
        assert_eq!((a.read(1000).await.unwrap(), c.read(3000).await.unwrap(), d.read(4000).await.unwrap()), (vec![1; 1000], vec![3; 3000], vec![4; 4000]));
        assert!(s.used() == 0 && s.state.lock().file.is_none());
    }
}
