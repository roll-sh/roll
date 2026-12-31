//! What the links of this node have in memory: messages that they got from a source and haven't settled there. A link takes no
//! more while it has its share, and all together have one. It goes on as the destination confirms, and one that has nothing may
//! always have a message: so it gets slower, and never stands for good.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A link's share, and that of all links.
const LINK: usize = 64 << 20;
const NODE: usize = 256 << 20;
static ALL: AtomicUsize = AtomicUsize::new(0);

/// About what a delivery takes beside its message, and more than its three short names have.
pub const DELIVERY: usize = 1 << 10;

/// A message that counts for as long as this is there.
pub struct Share(usize);

impl Share {
    /// Of a message with so many bytes.
    pub fn new(bytes: usize) -> Share {
        let bytes = DELIVERY + bytes;
        ALL.fetch_add(bytes, Ordering::Relaxed);
        Share(bytes)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        ALL.fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// What one link has. A key is a delivery's own.
#[derive(Default)]
pub struct Held {
    of: HashMap<u64, Share>,
    bytes: usize,
}

impl Held {
    pub fn add(&mut self, key: u64, share: Share) {
        self.bytes += share.0;
        if let Some(again) = self.of.insert(key, share) {
            self.bytes -= again.0;
        }
    }

    pub fn remove(&mut self, key: u64) -> Option<Share> {
        let share = self.of.remove(&key)?;
        self.bytes -= share.0;
        Some(share)
    }

    pub fn is_full(&self) -> bool {
        self.bytes >= LINK || !self.of.is_empty() && ALL.load(Ordering::Relaxed) >= NODE
    }
}
