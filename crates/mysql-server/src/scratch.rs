//! Disk for the rows of cursors: one file of the node's, without a name, given out in blocks. A cursor
//! costs no file of its own.

use budget::Hold;
use parking_lot::Mutex;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) const BLOCK: usize = 64 << 10;

pub(crate) struct Scratch {
    directory: PathBuf,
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
    _counted: Hold,
}

impl Scratch {
    pub fn new(directory: PathBuf) -> Scratch {
        Scratch { directory, state: Mutex::default() }
    }

    /// Write a block, for which there is room: `counted` is one of the node's.
    pub async fn write(self: &Arc<Self>, data: Vec<u8>, counted: Hold) -> io::Result<Block> {
        let me = self.clone();
        on_disk(move || {
            let block = me.take(counted)?;
            block.file.write_all_at(&data, block.offset())?;
            Ok(block)
        })
        .await
    }

    fn take(self: Arc<Self>, counted: Hold) -> io::Result<Block> {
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
            None => {
                s.end += 1;
                s.end - 1
            }
        };
        drop(s);
        Ok(Block { of: self, file, at, _counted: counted })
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
    use budget::{Budget, Share, Who};

    #[tokio::test]
    async fn blocks_are_used_again_and_counted_while_they_are() {
        let s = Arc::new(Scratch::new(std::env::temp_dir()));
        let all = Budget::new(Share { node: 3, owner: 3, database: 3 });
        let write = async |n: u8| s.write(vec![n; 1000 * n as usize], all.take(&Who::new("a", "b"), 1).unwrap()).await.unwrap();
        let (a, b, c) = (write(1).await, write(2).await, write(3).await);
        assert_eq!(all.held(), 3);
        assert_eq!(b.read(2000).await.unwrap(), vec![2; 2000]);
        let d = write(4).await;
        assert_eq!((d.at, s.used()), (1, 3));
        assert_eq!((a.read(1000).await.unwrap(), c.read(3000).await.unwrap(), d.read(4000).await.unwrap()), (vec![1; 1000], vec![3; 3000], vec![4; 4000]));
        assert!(s.used() == 0 && s.state.lock().file.is_none() && all.held() == 0);
    }
}
