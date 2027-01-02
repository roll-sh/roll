//! Where membership and leases are kept: the [`Backend`] trait and its three implementations.
//!
//! The lease state machine ([`crate::Cluster`]) is the same on every backend; a backend only
//! answers "who is alive", "which leases does this node hold" and "take, release or delete
//! these", each as one atomic step. What a backend promises:
//!
//! - **One holder.** [`Backend::acquire`] takes a key only if it's free, or its holder is gone
//!   by the backend's rule, or it's already this node's; two nodes can't both win.
//! - **Deadlines.** Every [`Confirmed`] carries a `basis` (on [`crate::clock`]): no other node
//!   can take any of the confirmed leases before `basis + lease_ttl` (allowing for clock rates
//!   within `lease_margin / lease_ttl` of each other). The state machine acts on them only until
//!   `basis + lease_ttl - lease_margin` (self-fencing).
//! - **No revival.** A renewal never extends a lease that another node may already be taking.
//! - **Incarnations.** [`Backend::join`] waits until a previous process with the same node id
//!   looks dead and its leases can be taken, then registers a new incarnation; the old one's
//!   heartbeats and acquisitions fail from then on ([`crate::Error::Superseded`]).
//!
//! - **Numbers only go up.** With every new holder a lease gets a number (its epoch) that's higher than all before, also when
//!   its record, or the whole table, is gone or an older copy: one more than the record says, or the time in ms if that's
//!   higher (`next_epoch`). Products store the numbers and refuse a lower one. Where there is no record only the time counts,
//!   which two nodes may see up to about a second apart on DynamoDB.
//!
//! How each backend decides that a holder is gone:
//!
//! | backend | liveness | renewals |
//! | --- | --- | --- |
//! | [`Memory`] | an `expires_at` on the process's monotonic clock | one pass over the node's leases |
//! | [`Postgres`] | an `expires_at` on the database's clock | one `UPDATE … WHERE node_id = me` |
//! | [`DynamoDb`] | the holder's node item stops changing for `lease_ttl`, as seen on the contender's own clock | one conditional write of the node item |
//!
//! Calls block (the state machine runs them on its own threads, or on Tokio's blocking pool).

mod dynamodb;
mod memory;
mod postgres;

pub use dynamodb::{DynamoDb, DynamoDbConfig};
pub use memory::{Memory, MemoryStore};
pub use postgres::Postgres;

use crate::{Node, Result};
use std::time::Duration;

/// No clock takes a number past this (the year 4199): some products shift it, and refuse 2^47.
const LATEST: i64 = 1 << 46;

/// The number of a lease that has a new holder, or whose holder takes it again after letting go of it: `had` is what its record
/// says, if there is one. To be asked for once each time: what's written, remembered and answered is one number.
fn next_epoch(had: Option<i64>, now_ms: i64) -> i64 {
    had.map_or(1, |e| e + 1).max(now_ms.min(LATEST))
}

/// This machine's time of day, in ms since 1970.
fn wall_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// What a node registers as.
#[derive(Clone, Debug)]
pub struct Registration {
    pub node_id: String,
    pub url: String,
    /// Where it runs (an availability zone), recorded for placement hints.
    pub zone: Option<String>,
    /// It joins marked draining: no node places a key on it until it's marked otherwise
    /// ([`Backend::set_draining`]).
    pub draining: bool,
}

/// The timings a backend needs (from [`crate::ClusterConfig`]).
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// A node is live while it heartbeated within this.
    pub node_ttl: Duration,
    /// How long a lease outlives its holder's last renewal.
    pub lease_ttl: Duration,
    /// How often the node renews (the DynamoDB backend's node writes).
    pub renew_every: Duration,
}

impl Timing {
    /// How long a backend goes on with the keys of one [`Backend::acquire`]: renewals are due in between.
    pub fn piece(&self) -> Duration {
        self.renew_every / 8
    }
}

/// A live member, as last seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub node: Node,
    pub zone: Option<String>,
    pub draining: bool,
}

/// What came of giving leases back ([`Backend::release`], [`Backend::delete`]).
#[derive(Debug, Default)]
pub struct Given {
    /// How many it got to, in the order they were given in.
    pub asked: usize,
    /// Those of them that may still be this node's: writing them failed.
    pub failed: Vec<String>,
    /// Why, for the last of those.
    pub error: Option<crate::Error>,
}

/// Leases the backend confirmed this node holds, and when the confirmation was sent (on
/// [`crate::clock`]): see the module docs, "Deadlines".
#[derive(Debug)]
pub struct Confirmed {
    pub leases: Vec<(String, i64)>,
    pub basis: Duration,
    /// How many of `leases` this answer took from another holder that never released them (it
    /// died, was cut off, or left with requests in flight): takeovers, not planned handoffs.
    /// Always 0 for a renewal.
    pub taken_over: usize,
    /// Those of `leases` that had no record when this answer took them ([`crate::Guard::unheld`]). None
    /// for a renewal: what was there before isn't known then.
    pub unheld: Vec<String>,
    /// How many of the keys an acquisition got to, in their order: at least one, and no more after [`Timing::piece`].
    pub asked: usize,
}

/// Who holds a key, for routing.
#[derive(Clone, Debug)]
pub enum Holder {
    /// Nobody that counts: no lease, a released or expired one, or one whose holder is gone.
    /// Its preferred node may take it.
    Free,
    /// This node, as far as the backend knows (it may not be usable here: being released,
    /// fenced, or about to be confirmed by the next renewal). `left`: until it can be taken.
    Me { left: Duration },
    /// Another node. `url` is `None` when its membership record is gone; `live` when it
    /// heartbeated recently. `left`: until it can be taken if the holder stays silent.
    Other { id: String, url: Option<String>, live: bool, left: Duration },
}

/// A lease's record, and whether it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseState {
    /// The node it names (empty once released, on backends that forget the releaser).
    pub node: String,
    pub epoch: i64,
    /// False once it's released, expired, or its holder is gone: a node may take it.
    pub runs: bool,
}

/// Membership and leases for one node: each node has a backend value of its own, bound to its
/// registration by [`Backend::join`].
pub trait Backend: Send + Sync + 'static {
    /// `memory`, `postgres` or `dynamodb`.
    fn name(&self) -> &'static str;
    /// Register `me`, waiting (up to about two lease lengths) for a previous incarnation with the
    /// same id to look dead and its leases to become takeable. Called once, before anything else.
    fn join(&self, me: &Registration, t: Timing) -> Result<()>;
    /// Prove this node is alive (a backend whose renewals are the heartbeat may do nothing).
    /// [`crate::Error::Superseded`] once another process took the id.
    fn heartbeat(&self, draining: bool) -> Result<()>;
    /// The live members, this node included while its heartbeats go through.
    fn members(&self) -> Result<Vec<Member>>;
    /// Mark this node draining (other nodes stop placing keys on it), or no longer (a node that
    /// joined held, now serving).
    fn set_draining(&self, draining: bool) -> Result<()>;
    /// Renew every lease this node holds: every lease the backend says is this node's, so the
    /// caller adopts one whose acquisition answer was lost (or that it fenced while the backend
    /// was slow), and releases again one it meant to give up.
    fn renew(&self) -> Result<Confirmed>;
    /// Take each key that's free (by the backend's rule) or already ours; the ones held now. It may stop before the last
    /// ([`Confirmed::asked`]).
    fn acquire(&self, keys: &[String]) -> Result<Confirmed>;
    /// Make leases of ours free at once (same holder and epoch only), so another node may take
    /// them; nothing is deleted. In their order, at least one, and no more after [`Timing::piece`].
    fn release(&self, leases: &[(String, i64)]) -> Result<Given>;
    /// Delete leases of ours (same holder and epoch only): nobody takes them until asked to. As many as
    /// [`Backend::release`] would.
    fn delete(&self, leases: &[(String, i64)]) -> Result<Given>;
    /// The next page (at most `page`) of keys that may be takeable, and whether more pages
    /// follow. The backend keeps the cursor; a round ends when no more pages follow.
    fn sweep(&self, page: usize) -> Result<(Vec<String>, bool)>;
    /// Who holds `key` now.
    fn lookup(&self, key: &str) -> Result<Holder>;
    /// Remove this node's membership. `released_all`: every lease it held was released (else
    /// the rest lapse as a dead node's would).
    fn leave(&self, released_all: bool) -> Result<()>;
    /// Remove long-dead members' records.
    fn cleanup(&self) -> Result<()>;
    /// `key`'s lease record, if there is one: the node it names (empty once released, on
    /// backends that forget the releaser) and its epoch. For diagnostics and tests; a record
    /// doesn't mean the lease is held.
    fn holder(&self, key: &str) -> Result<Option<(String, i64)>>;
    /// [`Backend::holder`] and whether [`Backend::lookup`] finds somebody, of one record.
    fn state(&self, key: &str) -> Result<Option<LeaseState>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_higher_than_the_last_and_not_behind_the_time() {
        assert_eq!(next_epoch(None, 1_000), 1_000);
        assert_eq!(next_epoch(Some(5), 1_000), 1_000);
        assert_eq!(next_epoch(Some(1_000), 1_000), 1_001, "twice within a ms");
        assert_eq!(next_epoch(Some(9_000), 1_000), 9_001, "the clock was ahead");
        assert_eq!((next_epoch(None, i64::MAX), next_epoch(Some(LATEST), i64::MAX)), (LATEST, LATEST + 1));
        const { assert!(LATEST + (1 << 40) < 1 << 47) };
        assert_eq!(next_epoch(None, 0), 1, "never 0: that means no number");
    }
}
