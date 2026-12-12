//! A node-local cache of self-contained runs of pack entries, without header or
//! checksum. Authorization and planning always run first. A newer head can reuse a
//! run only if *all* its objects are still in the plan, including every delta base.

use crate::ObjectId;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Semaphore, SemaphorePermit};

const MAX_BYTES: usize = 512 << 20;
const PACKS: usize = 4;
const MAX_IDS: usize = 256 << 10; // 5 MiB of ids per pack.

struct Pack {
    repo: String,
    ids: Vec<ObjectId>,
    path: tempfile::TempPath,
}

pub struct Cache {
    packs: Mutex<VecDeque<Arc<Pack>>>,
    writer: Semaphore,
}

impl Cache {
    pub fn new() -> Self {
        Self { packs: Mutex::default(), writer: Semaphore::new(1) }
    }

    /// Remove the objects the file supplies. Keep the plan's order for the rest.
    pub async fn lookup(&self, repo: &str, ids: &mut Vec<ObjectId>) -> (Option<File>, Option<Fill<'_>>) {
        if !(128..=MAX_IDS).contains(&ids.len()) {
            return (None, None);
        }
        let candidates = self.packs.lock().unwrap().clone();
        let wanted = ids.iter().copied().collect::<HashSet<_>>();
        let hit = candidates
            .iter()
            .filter(|p| p.repo == repo && p.ids.len() >= ids.len() / 2 && p.ids.len() <= ids.len() && p.ids.iter().all(|id| wanted.contains(id)))
            .max_by_key(|p| p.ids.len());
        drop(wanted);
        if let Some(pack) = hit
            && let Ok(file) = File::open(&pack.path).await
        {
            ids.retain(|id| pack.ids.binary_search(id).is_err());
            return (Some(file), None);
        }
        // Never queue a fetch behind another clone, or depend on writable local disk.
        if let Ok(permit) = self.writer.try_acquire()
            && let Ok(temp) = tempfile::NamedTempFile::new()
        {
            let (file, path) = temp.into_parts();
            let mut ids = ids.clone();
            ids.sort_unstable();
            let pack = Pack { repo: repo.into(), ids, path };
            return (None, Some(Fill { cache: self, _permit: permit, pack, file: File::from_std(file), len: 0 }));
        }
        (None, None)
    }
}

pub struct Fill<'a> {
    cache: &'a Cache,
    _permit: SemaphorePermit<'a>,
    pack: Pack,
    file: File,
    len: usize,
}

impl Fill<'_> {
    pub async fn append(&mut self, data: &[u8]) -> bool {
        self.len += data.len();
        self.len <= MAX_BYTES && self.file.write_all(data).await.is_ok()
    }

    pub async fn finish(mut self, data: &[u8]) {
        if self.append(data).await && self.file.flush().await.is_ok() {
            let mut packs = self.cache.packs.lock().unwrap();
            packs.push_front(Arc::new(self.pack));
            packs.truncate(PACKS);
        }
    }
}
