//! What's open on this node with a stream's key (Kafka connections, `tail` streams), so deleting
//! the key ends it. Everything about a stream runs on its owner, and so does the delete: nothing
//! has to be told to another node.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// Ends one connection or answer: noticed at its next wait, also when nobody waits right now.
#[derive(Clone, Default)]
pub struct Cut(Arc<Notify>);

impl Cut {
    pub fn now(&self) {
        self.0.notify_one();
    }

    /// `f`, or `None` once this is cut. `f` is dropped then: only for what may stop halfway.
    pub async fn or<T>(&self, f: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.0.notified() => {
                // Every later wait sees it too.
                self.0.notify_one();
                None
            }
            t = f => Some(t),
        }
    }
}

struct Entry {
    stream: String,
    /// `None`: spliced here by a node that didn't say which key signed in (an older version).
    key: Option<String>,
    cut: Cut,
}

#[derive(Default)]
struct Entries {
    next: u64,
    by_id: HashMap<u64, Entry>,
}

#[derive(Clone, Default)]
pub struct Open(Arc<Mutex<Entries>>);

/// One open connection or answer, until it's dropped.
pub struct Opened {
    open: Open,
    id: u64,
}

impl Drop for Opened {
    fn drop(&mut self) {
        self.open.0.lock().unwrap().by_id.remove(&self.id);
    }
}

impl Open {
    /// Record it first, then check that the key still exists: a delete in between is seen by one
    /// or the other.
    pub fn add(&self, stream: &str, key: Option<&str>, cut: &Cut) -> Opened {
        let mut e = self.0.lock().unwrap();
        e.next += 1;
        let id = e.next;
        e.by_id.insert(id, Entry { stream: stream.into(), key: key.map(Into::into), cut: cut.clone() });
        Opened { open: self.clone(), id }
    }

    pub fn len(&self) -> usize {
        self.0.lock().unwrap().by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The key is gone: end what it opened, and what may have been opened with it.
    pub fn key_deleted(&self, stream: &str, key: &str) {
        for e in self.0.lock().unwrap().by_id.values() {
            if e.stream == stream && e.key.as_deref().is_none_or(|k| k == key) {
                e.cut.now();
            }
        }
    }
}
