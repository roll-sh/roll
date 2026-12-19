//! roll in several regions (docs/secrets/multi-region.md): one home writes, read regions serve
//! from a replica of the system database and forward the rest to the home.
//!
//! This crate knows no product. It holds:
//! - [`Freshness`]: whether a read-region node may serve from its replica now (4.2);
//! - [`Keys`]: the signature on a hop between regions (a forward, a beacon ask), with a key
//!   derived from the deployment key;
//! - [`Region`] and [`layer`]: a router served locally where a product's table says
//!   [`Served::Local`] and the node is fresh, forwarded to the home ([`Home`]) everywhere else.
//!
//! Phase 2 serves values too ([`Served::Values`]): audited through the region's [`spool`], which the
//! home merges into the one audit chain, and only while the replica is within
//! [`VALUES_MAX_STALE`] of the home. Whether a key rotation still waits on a region's spool is
//! [`drain`]'s.
//!
//! Phase 1 (5, "Phase 1") asks the home for its beacon directly
//! ([`BEACON_PATH`]): a node is fresh while it confirmed the home's `seq` within [`FRESH_FOR`], so
//! reads stop that long into a home outage. The ledger (phase 3) replaces the ask.

pub mod drain;
mod freshness;
mod seq;
mod serve;
pub mod sign;
pub mod spool;

pub use freshness::{Freshness, Position, Refusal};
pub use seq::{BadMinSeq, BeaconSeq, Stamp, Stamps, min_seq, stamp};
pub use serve::{Beacon, Classify, ClientOf, Clock, Home, Region, Replica, Served, layer};
pub use sign::{Keys, SignedBody, Verified, VerifyError, carries};

use std::time::Duration;

/// How long a confirmation of the home's beacon keeps a node fresh, from when it was asked.
pub const FRESH_FOR: Duration = Duration::from_secs(10);
/// How far behind a live home a replica may serve: once it hasn't reached a `seq` the home showed
/// this long ago, local reads refuse (`ROLL_REGION_MAX_STALE`'s default in the design).
pub const MAX_STALE: Duration = Duration::from_secs(60);
/// How far behind the home a replica may serve values (reveals, exports, resolves): once it hasn't
/// reached a `seq` the home showed this long ago, or the home's `seq` hasn't moved for this long,
/// value reads refuse while metadata goes on ([`Freshness::check_values`]). Phase 2's bound on a
/// revocation reaching a region's values, until the ledger (phase 3) replaces it.
pub const VALUES_MAX_STALE: Duration = Duration::from_secs(5);
/// How often a read-region node asks the home's beacon and reads its replica's.
pub const POLL_EVERY: Duration = Duration::from_secs(1);
/// The longest request body a read region holds to forward (a restore's backup is the largest).
pub const BODY_MAX: usize = 32 << 20;
/// The longest request body a read region holds for a request it may answer itself
/// ([`Served::Local`], [`Served::Values`]): reads, whose bodies are a few names at most.
pub const LOCAL_BODY_MAX: usize = 1 << 20;
/// The longest answer from the home a read region passes back.
pub const ANSWER_MAX: usize = 64 << 20;
/// Where the home answers its beacon's `seq`, to signed asks only.
pub const BEACON_PATH: &str = "/internal/region/beacon";

/// On a local answer: the beacon `seq` the replica had reached. On the home's answer to a write
/// (roll secrets', or another product's a read region's reads rest on: [`Stamp`]): the `seq` of
/// the first beat after the write committed, so any replica that has it has the write; to a read,
/// the `seq` the beacon was at (4.8's `X-Roll-Seq`).
pub const SEQ_HEADER: &str = "x-roll-seq";
/// On a request: the beacon `seq` its answer must reflect at least (4.8's `X-Roll-Min-Seq`), a
/// `X-Roll-Seq` the client saw. A read region answers from its replica only once the replica has
/// it, waiting up to [`MIN_SEQ_WAIT`]; otherwise the home answers.
pub const MIN_SEQ_HEADER: &str = "x-roll-min-seq";
/// How long a read waits for the replica to reach its `X-Roll-Min-Seq` before it goes home: a
/// write's `seq` is the beat after it, up to a [`POLL_EVERY`] later, plus the replica's lag.
pub const MIN_SEQ_WAIT: Duration = Duration::from_millis(1500);
/// While reads wait on it, how often the replica's position is read: by one of them at a time,
/// whatever their number.
pub const CATCH_UP_EVERY: Duration = Duration::from_millis(50);
/// Reads that wait on the replica at once on a node; past it, a read the replica can't answer yet
/// goes home at once.
pub const MIN_SEQ_WAITERS: usize = 256;
/// Of those, the most one client (an address, or an IPv6 address's /56) has waiting at once: a
/// `X-Roll-Min-Seq` waits before anyone has said who the caller is, so past it that client's read
/// goes home at once.
pub const MIN_SEQ_WAITERS_PER_CLIENT: usize = 8;
/// How far past the newest home `seq` this node has seen a `X-Roll-Min-Seq` is still waited for:
/// the home's beats and writes between two asks, generously. Past it, the `seq` isn't one the home
/// has given yet (a client's mistake, or another deployment's), and the read goes home at once.
pub const MIN_SEQ_AHEAD: u64 = 1 << 20;
/// On a local answer: the region that answered from its replica.
pub const REGION_HEADER: &str = "x-roll-region";
/// On a local answer: how stale the replica is, in milliseconds: since this node first saw the
/// oldest home `seq` its replica hasn't reached (0 when it has them all).
pub const STALE_HEADER: &str = "x-roll-stale-ms";
/// Set by a product on an answer a read-only replica couldn't give (it would have written): the
/// layer asks the home instead.
pub const READ_ONLY_HEADER: &str = "x-roll-region-read-only";
