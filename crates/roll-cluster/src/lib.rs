//! roll on many nodes: which node owns which tenant resource, and getting requests there.
//!
//! Every node runs the same code; each resource (a repo, a database, a queue: any string key)
//! has one owner node at a time, held through a lease, and ownership moves when a node drains
//! or dies. Membership and leases live in a [`Backend`]: [`Memory`] (one process; a node alone
//! on its store owns whatever it asks for), [`Postgres`] (rows in a `code-sql` database, on the
//! database's clock) or [`DynamoDb`] (one table, no clocks compared: the lock client's
//! record-version scheme, renewed once per node). The state machine here is the same on all
//! three. Keys are strings; `singleton:<name>` is a cluster-wide single worker
//! ([`Cluster::singleton`]). The design is `docs/code/cluster.md` and `docs/cloud/README.md`.
//!
//! What a product uses: [`Cluster::route`] / [`Cluster::route_async`] ([`Route::Local`] with a
//! [`Guard`], or [`Route::Forward`] to the owner) and [`Cluster::dispatch`] to run or forward a
//! request; [`Cluster::lease`] / [`Cluster::acquire`] to take a key for background work;
//! [`Cluster::owns`], [`Cluster::while_owner`] and [`Cluster::subscribe_ownership`] to start and
//! stop that work as ownership moves; [`Cluster::singleton`]; [`Cluster::drain`] on SIGTERM;
//! [`Cluster::stats`] for the node's metrics (handoffs, failed handoffs, takeovers, fencing).
//!
//! # Pieces
//!
//! - **Membership.** [`Cluster::join`] registers the node with the backend; a dedicated OS
//!   thread (not a tokio task: a starved runtime must not make a live node look dead)
//!   heartbeats it every `heartbeat`. A node is live while it heartbeated within `node_ttl`.
//!   [`Cluster::leave`] (and drop) removes it; [`Cluster::drain`] hands everything off first.
//! - **Leases.** One record per key: holder, epoch, and the backend's notion of expiry.
//!   [`Cluster::acquire`] is a compare-and-swap that only takes a lease that's free, expired
//!   (or whose holder is gone), or already ours, and bumps `epoch` when the holder changes. The
//!   same thread renews all of this node's leases in one write every `renew_every`.
//! - **Placement.** Rendezvous hashing of `(key, node_id)` over live, non-draining nodes
//!   ([`Cluster::preferred`], [`placement`]). A key `<anchor>#<name>` (a read replica of
//!   `<anchor>`) is placed as a standby of `<anchor>`: on another node, in another zone when one
//!   is live.
//! - **Routing.** [`Cluster::route`]: [`Route::Local`] with a [`Guard`] if this node holds a
//!   valid lease; [`Route::Remote`] to the holder (or to the preferred node of a free key);
//!   [`Route::Unavailable`] while a key moves. A free key whose preferred node is this one is
//!   acquired on the spot.
//! - **Sweeper.** Every `sweep_every`, expired leases (a bounded page at a time) whose
//!   preferred node is this one are taken.
//! - **Handoff and rebalancing.** To hand a key off, the node stops granting guards for it
//!   (routes answer Unavailable, [`Guard::ending`] fires so event streams end), waits until its
//!   guards are dropped (or `handoff_timeout`), emits [`Ownership::Lost`], and then expires the
//!   lease so the preferred node takes it at its next sweep (or at once, on a request). Every
//!   `rebalance_every`, up to `handoffs_per_round` keys whose preferred node is another live
//!   node are handed off.
//! - **Giving keys up.** [`Cluster::retire`] (a deleted repo) and [`Cluster::release_if_idle`] (a
//!   key unused for a while, if the caller agrees nothing is left to do) hand the key off like a
//!   handoff but then delete the lease row, so no sweep takes it back; the next request does.
//!   [`Cluster::idle`] lists the keys with no guard granted or dropped for a given time.
//! - **Ownership events** ([`Cluster::subscribe`]) start and stop a repo's background work.
//! - **Signed internal requests** ([`sign`]) and **forwarding** ([`Cluster::dispatch`],
//!   [`Cluster::forward`], [`accept_forwarded`]). Each says whose request it is ([`Whose`]): under `/internal`, where nodes answer each
//!   other, a client's gets in only by a door made for it. A node's own call is marked [`Own`], a client's that goes by a door [`Door`].
//!
//! # Timing invariants (why a node stops before anyone else starts)
//!
//! Each node keeps, per lease, a local deadline on its own monotonic clock
//! (`CLOCK_BOOTTIME` on Linux, which keeps counting through a suspend):
//!
//! ```text
//! deadline = t_sent + lease_ttl - lease_margin
//! ```
//!
//! where `t_sent` is when the acquisition or renewal that succeeded was **sent**, not when it
//! returned (each backend reports it as [`backend::Confirmed::basis`]). On Postgres the database
//! sets `expires_at = db_now + lease_ttl` while it runs the statement, which is after `t_sent`;
//! on DynamoDB a contender may only take the lease after watching the renewal's token unchanged
//! for `lease_ttl` on its own clock, from a read that came after the write. So, as long as
//! clocks advance at rates within `lease_margin / lease_ttl` of each other (30% by default),
//! nobody can take the lease until at least `lease_margin` after the local deadline, however
//! long the call took or however long the answer was delayed:
//!
//! ```text
//! t_sent ──(statement runs: expires_at = db_now + ttl)──▶ local deadline ──margin──▶ expires_at
//! ```
//!
//! - **Self-fencing.** A lease past its local deadline is never used: [`Cluster::owns`] is
//!   false, `route` answers Unavailable and grants no guard. A watchdog thread of its own (so
//!   a renewal stuck in the backend for many seconds can't delay it) emits
//!   [`Ownership::Lost`] at the deadline. A node cut off from the backend therefore stops
//!   acting as owner of every key before any other node can take one.
//! - **No early takeover.** A lease is only taken in the same atomic write that checks it may
//!   be (expired on the database's clock; on DynamoDB, the holder's token still the one watched).
//!   Heartbeat age never lets a node take a lease early; it only steers placement.
//! - **Renewals never revive.** A renewal only extends leases nobody may be taking: on Postgres
//!   those that haven't expired; on DynamoDB a takeover changes the holder's record, so the
//!   holder's next renewal fails and it reads its leases again.
//! - `renew_every <= (lease_ttl - lease_margin) / 2`, so at least two renewals are tried
//!   before a lease is fenced; failed renewals are retried after `renew_every / 4`.
//! - `node_ttl <= lease_ttl`: a dead node drops out of placement before its leases expire, so
//!   the node that sweeps them is the right one.
//! - Late answers are safe: an acquisition that comes back after its deadline is not used, and
//!   the next renewal adopts or releases whatever the backend says this node holds.
//! - A node id pinned across restarts can't run twice: each process registers a new
//!   incarnation (`started_at`), and renewals and acquisitions only work for the current one.
//!   A new process with the same id waits until the old one looks dead and its leases expired.
//!
//! Correctness of repo data never rests on leases (ref updates are compare-and-swaps, writes
//! are serializable); leases are about locality. A request that got its guard just before a
//! deadline may still be running after it: long operations should check
//! [`Guard::is_valid`], and their writes must be compare-and-swaps.
//!
//! # Ownership events
//!
//! [`Cluster::subscribe`] returns an unbounded receiver of [`Ownership`]. It first replays
//! `Acquired` for every key held, then every change. Per key, events strictly alternate
//! `Acquired`, `Lost`, `Acquired`, …: `Lost` is always delivered before a later `Acquired` of
//! the same key on this node. `Lost` comes before the lease is released (handoff), at the
//! local deadline (fencing), or when a renewal finds the lease gone. `Acquired` comes when
//! `route`, `acquire`, the sweeper or `singleton` take a key, or when a renewal finds a lease
//! still ours that this node had stopped using (after a backend outage shorter than the
//! lease).
//!
//! # Forwarding
//!
//! [`Cluster::dispatch`] runs a request where it belongs. Remote requests go to the owner's
//! URL with the original path and query, method and headers (minus hop-by-hop ones; `Host` is
//! kept), streaming bodies both ways (git pushes, server-sent events), signed, with
//! `x-roll-code-hop`, `x-roll-code-client` and, when the request has a [`Decided`] extension (the
//! access decision a node made for a grant), `x-roll-code-decided`; an [`Acting`] one (the grant
//! roll's own work acts for), `x-roll-code-acting`; a [`Mark`] one (which of roll's own
//! in-process callers made it), `x-roll-code-mark`; and, when it came through roll's MCP server
//! (`roll_auth::mcp::hop_mark`: a person's session's call too), `x-roll-code-mcp`, which
//! [`accept_forwarded`] and [`require_signed`] turn back into its mark on the owner
//! (`roll_auth::mcp::from_hop`). A product that builds its own request to forward (roll search's
//! API, roll tasks) puts all of that on it with [`carry`] first. Bodies with a known length up to
//! `forward_buffer` (4 MiB) are buffered so the forward can be retried once, after routing
//! again, on a connection error or on an Unavailable answer (a 503 carrying
//! `x-roll-code-unavailable`, from [`unavailable`]); bigger or unsized bodies stream with one
//! attempt. Past [`MAX_HOPS`] forwards, and instead of a forward back to the node that sent it, the
//! answer is Unavailable. HTTP/1.1 upgrades (WebSockets) go over a
//! connection of their own: once the owner switches protocols, bytes are copied both ways. A safe
//! request (`GET`, `HEAD`, `OPTIONS`) with a buffered body whose connection breaks before an
//! answer is sent again, unless it has [`Once`] on it. A node that is gone counts as a broken connection, for a request that waits for its
//! answer, an answer that still comes and an upgrade: no member any more, and no answer from it for about a
//! lease. The receiving side runs
//! [`accept_forwarded`]: requests carrying `x-roll-code-*` headers must verify (else 401), and
//! get a [`Forwarded`] extension with the sender, hop count, client address, decision, grant acted
//! for and mark, in place of those headers (taken off, so nothing behind it can replay them). An
//! answer marked [`Indexing`] there is marked so again on the node that forwarded.
//!
//! # Blocking
//!
//! Backends are synchronous, so [`Cluster::join`], [`Cluster::acquire`], [`Cluster::route`]
//! (when it must read the lease) and [`Cluster::leave`] block on the backend. From async code
//! use [`Cluster::route_async`] / [`Cluster::dispatch`] / [`Cluster::lease`], which answer from
//! memory when they can and use the blocking pool otherwise. [`Cluster::owns`],
//! [`Cluster::guard`] and [`Cluster::preferred`] never call the backend.

pub mod backend;
mod clock;
mod cluster;
mod config;
mod forward;
mod hop;
mod keep;
pub mod placement;
pub mod sign;
mod whose;

pub use backend::{Backend, DynamoDb, DynamoDbConfig, LeaseState, Memory, MemoryStore, Postgres};
pub use cluster::{Cluster, Guard, Node, Ownership, Route, Stats, Stay};
pub use config::ClusterConfig;
pub use forward::{Acting, ClientAddr, Decided, FORWARD_FAILED, Forwarded, Indexing, MAX_HOPS, Mark, Pin, accept_forwarded, carry, client_addr, client_in, hops, is_upgrade, kept_for_nodes, ran, require_signed, unavailable};
pub use hop::{Attached, while_client_is_there};
pub use keep::{Counted, Filled, Keep, Kept, Once, Visitor, fill, read_off};
pub use sign::VerifyError;
pub use whose::{Door, FromOutside, Own, Whose};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Db(#[from] code_sql::Error),
    #[error("invalid cluster configuration: {0}")]
    Config(String),
    /// Another live process runs as this node id (or its leases haven't expired yet).
    #[error("node id {0} is in use by another live process")]
    NodeIdInUse(String),
    /// Another process joined with this node id; this one is no longer a member.
    #[error("this node id was taken over by another process")]
    Superseded,
    /// The backend failed (DynamoDB unreachable, throttled past its retries, …).
    #[error("{0}")]
    Backend(String),
    /// A test fault is active.
    #[error("{0}")]
    Fault(&'static str),
    #[error("{0}")]
    Internal(String),
}
