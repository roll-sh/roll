//! A person cut off (docs/permissions.md, "Cutting a person off"; rolld's `apps_sessions` hook):
//! what they hold open in roll apps ends. That's their shells, their commands (`…/exec`, what
//! `ssh` runs), their tunnels, their dashboard terminals and their SSH connections. Each is
//! registered under its person while it lasts ([`Apps::hold_person`]).
//!
//! - **On the node that cut them off**, [`Apps::cut_off`] ends them at once.
//! - **On every node**, the cut-off is roll-access's row (`person_cut_offs`, written in the
//!   cut-off's own write, on whichever node took it, one with roll apps or not).
//!   [`Apps::cut_offs_pass`] reads the rows every [`PASS_S`] seconds
//!   ([`crate::integrations::CutOffs`]) and ends what was opened before each one. Something opened
//!   after it is left alone: the gate let it in as the person they are now.
//!
//! Their tokens and sessions are roll-access's and roll accounts' to end, and their SSH keys go
//! through rolld's `ssh_keys` hook. This module only ends what's already open.

use crate::Apps;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;

/// How often every node reads the cut-offs (only while something of a person's is open on it).
pub const PASS_S: u64 = 30;

struct Open {
    person: String,
    /// Unix ms.
    opened: i64,
    end: CancellationToken,
}

/// What's open of people's on this node.
pub(crate) struct Held {
    next: AtomicU64,
    open: Mutex<HashMap<u64, Open>>,
    /// When this node started (unix ms): no cut-off before it has anything here to end.
    born: i64,
}

impl Default for Held {
    fn default() -> Held {
        Held { next: AtomicU64::new(0), open: Mutex::default(), born: code_sql::now_ms() }
    }
}

/// One open thing of `person`'s, registered while it's held: `end` is cancelled when they're cut
/// off.
pub struct PersonHold {
    id: u64,
    held: Arc<Held>,
    pub end: CancellationToken,
}

/// When a request that opens a stream came in, for [`Apps::person_end`]: now, less a margin for a
/// forward to the service's owner and for clocks between nodes. A cut-off ends everything of the
/// person's opened up to then; anything they open later was let in after it by the gate.
pub(crate) fn asked_at() -> i64 {
    code_sql::now_ms() - 30_000
}

impl Drop for PersonHold {
    fn drop(&mut self) {
        self.held.open.lock().remove(&self.id);
    }
}

impl Held {
    /// Ends `person`'s things opened at `at` or before: how many.
    fn end(&self, person: &str, at: i64) -> usize {
        let open = self.open.lock();
        let mut n = 0;
        for o in open.values().filter(|o| o.person == person && o.opened <= at && !o.end.is_cancelled()) {
            o.end.cancel();
            n += 1;
        }
        n
    }
}

impl Apps {
    /// Register something `person` opened at `opened` (unix ms); its `end` is `end`, cancelled
    /// when they're cut off.
    pub fn hold_person(&self, person: &str, opened: i64, end: CancellationToken) -> PersonHold {
        let id = self.held.next.fetch_add(1, Ordering::Relaxed);
        self.held.open.lock().insert(id, Open { person: person.to_string(), opened, end: end.clone() });
        PersonHold { id, held: self.held.clone(), end }
    }

    /// A stream's end for its person, if a person opened it: `gone` (the service's own end) or
    /// their cut-off, whichever comes first. The hold is kept while the stream runs.
    /// `asked` is when the request came in ([`asked_at`]), not when its target was found: a wake
    /// can take minutes, and a cut-off in between must still end it.
    pub(crate) fn person_end(&self, person: Option<&str>, gone: CancellationToken, asked: i64) -> (CancellationToken, Option<PersonHold>) {
        match person {
            Some(p) => {
                let end = gone.child_token();
                (end.clone(), Some(self.hold_person(p, asked, end)))
            }
            None => (gone, None),
        }
    }

    /// `person` was cut off now (roll-access recorded it for every node): what they hold open on
    /// this one ended at once. How many.
    pub async fn cut_off(self: &Arc<Self>, person: &str) -> crate::Result<usize> {
        Ok(self.held.end(person, code_sql::now_ms()))
    }

    /// Every node: the cut-offs any node recorded, and what they end here. Nothing to read while
    /// nothing of anyone's is open.
    pub async fn cut_offs_pass(self: &Arc<Self>) {
        // From the oldest thing open here or this node's start, whichever is later (roll-access
        // keeps a day of them; nothing open here is older than the node).
        let Some(since) = self.held.open.lock().values().map(|o| o.opened).min().map(|o| o.max(self.held.born)) else { return };
        let Some(cut_offs) = self.cut_offs.get().cloned() else { return };
        match cut_offs.since(since).await {
            Ok(rows) => {
                for (person, at) in rows {
                    let n = self.held.end(&person, at);
                    if n > 0 {
                        tracing::info!(person = %person, ended = n, "apps: a person cut off on another node: what they held open here ended");
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "apps: reading cut-offs"),
        }
    }

}
