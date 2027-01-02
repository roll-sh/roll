//! roll storage on many nodes (docs/storage/architecture.md, "Many nodes").
//!
//! One node at a time owns the deployment's metadata: it holds the lease [`KEY`] (roll-cluster),
//! writes the metadata log and serves every request. Every node accepts S3, developer-API and
//! control-plane requests and hands them to the owner through roll-cluster, streaming bodies
//! both ways; while the metadata moves, the node a client reached keeps a request whose body it
//! could buffer and sends it again, and answers the others with a 503 SDKs retry. A body is kept
//! only for a caller the owner knows from the request's headers ([`Asked`]).
//!
//! - **Standbys.** The nodes most likely to own the metadata next (the next one by placement,
//!   and the one [`Cluster::standby`] places in another zone) follow the log
//!   ([`s3_store::Follower`]), so taking over reads only what's new.
//! - **A tenure** starts when this node's lease is granted: the store takes over the log from the
//!   standby's copy (or from a snapshot), the product's services are built on it ([`Open`]), and
//!   requests are served. It ends when the lease starts moving (a handoff: requests in flight
//!   finish, the store commits everything and writes its handoff entry, then the lease goes) or
//!   is lost (fenced, or another node took it). A write still running when the store closes isn't
//!   taken: the node that kept its request sends it to the next owner.
//! - **Fencing.** Correctness never depends on the lease: the log's entries are create-only, so a
//!   deposed owner's next commit fails and it stops serving (`s3_store::Store::take_over`).
//!
//! On a node alone (the memory backend) the node owns the metadata from the start and nothing is
//! forwarded or followed: rolld behaves as it always did.

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, OriginalUri, Request};
use axum::http::{HeaderValue, StatusCode, Uri, header, request::Parts};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use futures::future::BoxFuture;
use roll_auth::{Grant, Operator};
use roll_cluster::{Cluster, Filled, Forwarded, Guard, Route, placement};
use crate::uploads::Lost;
use s3_store::handed::{Answer, Handed};
use s3_store::{Backend, Follower, Store, StoreConfig, StoreError};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore, watch};
use tower::ServiceExt;
use tracing::{info, warn};

/// The lease of the deployment's metadata.
pub const KEY: &str = "storage:meta";

/// Where a forwarded request was going: its path and query, as the client sent them. The hop
/// itself goes to a fixed internal path, so nothing on the way normalizes what S3 signed.
const URI_HEADER: &str = "x-roll-storage-uri";

/// The client's `Content-Length` (S3 signs it; a forwarder may send a buffered body without
/// one, an empty body above all).
const LENGTH_HEADER: &str = "x-roll-storage-content-length";

/// Who reads a bucket, or whether a policy would let others, asked of the metadata's owner
/// (`?bucket=`; roll's flow guard).
const PUBLIC_PATH: &str = "/internal/storage/public";

/// Said, signed, of a control-plane request without credentials of its own that came in by [`StorageNode::front`]: behind the gate of the
/// node it came to (an admin's session, a sign-in, anybody's where nothing needs credentials), or roll's own in process. It says no more
/// than that. The metadata's owner asks for it ([`roll_cluster::Mark`]).
const LET_IN: &str = "storage: let in";

/// A commit that the metadata's last owner hands to this one (`?sha256=` of the body: a hop's signature covers the address, not
/// the body).
const COMMIT_PATH: &str = "/internal/storage/commit";
/// An object's headers, tags and grants fit in this.
const COMMIT_BODY: usize = 256 << 10;

/// Hands a commit to the metadata's next owner.
pub(crate) type Away = Arc<dyn Fn(Handed) -> BoxFuture<'static, Result<Answer, Lost>> + Send + Sync>;

/// Request bodies up to this size are kept so the request can be sent again while the metadata
/// moves.
const RETRY_BODY: u64 = 4 << 20;

/// How long a client, or the node that forwards for it, may go on sending what's left of a body
/// once its answer is there.
const REST: Duration = Duration::from_secs(10);

/// Control-plane requests of callers nobody vouched for yet (a sign-in, a console session): one is
/// kept up to `DOOR_BODY` bytes, all together up to `DOOR` bytes, apart from the others' room, and
/// is read within `DOOR_TIME`.
const DOOR_BODY: u64 = 64 << 10;
const DOOR: usize = 16 << 20;
const DOOR_TIME: Duration = Duration::from_secs(30);

/// On a request with no body: the question whether its headers show a caller whose body may be
/// kept. The product's router says so ([`Asked::answer`]) and runs nothing.
#[derive(Clone, Copy, Debug)]
pub struct Asked;

impl Asked {
    /// Marks an answer to the question. Whatever answers without it (a node from before the
    /// question, or its gate) didn't understand it.
    const MARK: &str = "x-roll-storage-asked";

    pub fn answer(known: bool) -> Response {
        let status = if known { StatusCode::NO_CONTENT } else { StatusCode::FORBIDDEN };
        ([(Self::MARK, "1")], status).into_response()
    }

    /// What an answer says; `None`: it isn't one.
    fn read(resp: &Response) -> Option<bool> {
        resp.headers().contains_key(Self::MARK).then(|| resp.status() == StatusCode::NO_CONTENT)
    }
}

/// What the metadata's owner serves, built on the store it took over.
pub struct Services {
    /// The S3 API.
    pub s3: Router,
    /// The developer API (`/storage/v1`).
    pub api: Option<Router>,
    /// The control plane (`/v1/storage`).
    pub control: Option<Router>,
}

/// Builds a tenure's [`Services`] once its store is open.
pub type Open = Arc<dyn Fn(Arc<Store>) -> BoxFuture<'static, anyhow::Result<Services>> + Send + Sync>;

/// Which of storage's APIs a request is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    S3,
    Api,
    Control,
}

impl Surface {
    fn internal_path(self) -> &'static str {
        match self {
            Surface::S3 => "/internal/storage/s3",
            Surface::Api => "/internal/storage/api",
            Surface::Control => "/internal/storage/control",
        }
    }

    /// Where a node asks the owner whether it knows a request's caller ([`Asked`]).
    fn asked_path(self) -> &'static str {
        match self {
            Surface::S3 => "/internal/storage/s3/known",
            Surface::Api => "/internal/storage/api/known",
            Surface::Control => "/internal/storage/control/known",
        }
    }
}

#[derive(Clone)]
pub struct NodeConfig {
    /// The store's settings; `dir` is where this node keeps its copies of the metadata.
    pub store: StoreConfig,
    /// How often a standby looks for the log's next entry while there are some.
    pub follow_every: Duration,
    /// And while there are none: twice as long after each look that found nothing, up to this. What it
    /// lacks then is read if it takes over.
    pub follow_most: Duration,
    /// How often it also checks the log's pruned mark, gaps and snapshots.
    pub check_every: Duration,
    /// How long a request that reached the owner waits for its store to open.
    pub open_wait: Duration,
    /// How many bytes of known callers' small bodies this node keeps at once, to send them again if
    /// the metadata moves. A request that finds no room is sent once, as one with a bigger body is.
    pub keep: usize,
    /// This node is alone (rolld without a cluster): it owns the metadata from the start, and
    /// failing to open it fails [`StorageNode::start`].
    pub single: bool,
}

impl NodeConfig {
    pub fn new(store: StoreConfig) -> Self {
        Self { store, follow_every: Duration::from_millis(500), follow_most: Duration::from_secs(5), check_every: Duration::from_secs(60), open_wait: Duration::from_secs(10), keep: 256 << 20, single: false }
    }
}

/// When a standby looks for the log's next entry.
struct Beat {
    every: Duration,
    most: Duration,
    wait: Duration,
    next: Instant,
}

impl Beat {
    fn new(cfg: &NodeConfig) -> Self {
        Beat { every: cfg.follow_every, most: cfg.follow_most.max(cfg.follow_every), wait: cfg.follow_every, next: Instant::now() }
    }

    fn is_due(&self) -> bool {
        Instant::now() >= self.next
    }

    fn looked(&mut self, found: bool) {
        self.wait = if found { self.every } else { (self.wait * 2).min(self.most) };
        self.next = Instant::now() + self.wait;
    }
}

/// What this node is doing for the metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct NodeStatus {
    /// This node owns the metadata and serves it.
    pub owner: bool,
    /// The lease epoch it serves under.
    pub epoch: Option<i64>,
    /// As a standby: the last log entry its copy holds.
    pub following: Option<u64>,
    /// Tenures this node started.
    pub tenures: u64,
}

/// This node's part in serving storage. See the module docs.
pub struct StorageNode {
    cluster: Arc<Cluster>,
    backend: Arc<dyn Backend>,
    cfg: NodeConfig,
    open: Open,
    live: watch::Sender<Option<Arc<Tenure>>>,
    status: Mutex<NodeStatus>,
    wake: Notify,
    stopped: AtomicBool,
    copies: AtomicU64,
    /// Room for the bodies kept ([`NodeConfig::keep`]), and for those of [`DOOR`].
    room: Semaphore,
    door: Semaphore,
    /// Requests with small bodies this node hasn't answered yet: its clients' while it can send them
    /// again ([`Self::ride`]), and those other nodes forwarded here.
    held: watch::Sender<usize>,
}

fn sum(body: &[u8]) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(body))
}

/// How long a body is, if it's one a node can keep to send again.
fn small(body: &Body) -> Option<u64> {
    http_body::Body::size_hint(body).exact().filter(|n| *n <= RETRY_BODY)
}

/// One of [`StorageNode::held`].
struct HeldHere<'a>(&'a watch::Sender<usize>);

impl Drop for HeldHere<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// One tenure as the metadata's owner.
pub(crate) struct Tenure {
    epoch: i64,
    pub(crate) store: Arc<Store>,
    services: Services,
    inflight: AtomicUsize,
    closing: AtomicBool,
    idle: Notify,
}

impl Tenure {
    /// Count a request in, unless the tenure is closing (the closer either sees it or it sees
    /// the closer: both sides use sequentially consistent operations).
    pub(crate) fn enter(self: &Arc<Self>) -> Option<Entered> {
        self.inflight.fetch_add(1, Ordering::SeqCst);
        let entered = Entered(self.clone());
        (!self.closing.load(Ordering::SeqCst) && self.store.is_open()).then_some(entered)
    }

    /// Wait until its store has closed, which it's about to. `false`: not within `limit`.
    pub(crate) async fn closed(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while self.store.is_open() {
            if Instant::now() >= until {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        true
    }

    /// Stop taking requests and wait (up to `limit`) for the ones in flight.
    async fn quiesce(&self, limit: Duration) {
        self.closing.store(true, Ordering::SeqCst);
        let until = tokio::time::Instant::now() + limit;
        loop {
            let idle = self.idle.notified();
            if self.inflight.load(Ordering::SeqCst) == 0 {
                return;
            }
            if tokio::time::timeout_at(until, idle).await.is_err() {
                warn!(inflight = self.inflight.load(Ordering::SeqCst), "storage: requests still running as the metadata moves");
                return;
            }
        }
    }
}

/// A body read straight from who sends it. Nobody has to read all of it: what's left once the
/// request is over and nobody reads on is read and dropped ([`Pass`]'s end).
struct Passing(Arc<Mutex<Pass>>);

struct Pass {
    body: Option<Body>,
    /// It tells its length. A forward reads one it knows to be small as a whole first.
    told: bool,
    /// Its sender sends it only once told to, which asking for it does.
    waits: bool,
}

impl Passing {
    /// The body to pass on, and what the one who answers holds until the answer is there.
    fn of(body: Body, told: bool, waits: bool) -> (Arc<Mutex<Pass>>, Body) {
        let pass = Arc::new(Mutex::new(Pass { body: Some(body), told, waits }));
        (pass.clone(), Body::new(Self(pass)))
    }
}

/// Whoever sends it may still be sending: were the connection closed on them now, they might never
/// see the answer. So the rest is read, for [`REST`] and up to [`RETRY_BODY`] bytes.
impl Drop for Pass {
    fn drop(&mut self) {
        let Some(rest) = self.body.take().filter(|b| !self.waits && !http_body::Body::is_end_stream(b)) else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        runtime.spawn(tokio::time::timeout(REST, async move {
            let (mut rest, mut read) = (rest.into_data_stream(), 0);
            while read <= RETRY_BODY
                && let Some(Ok(b)) = futures::StreamExt::next(&mut rest).await
            {
                read += b.len() as u64;
            }
        }));
    }
}

impl http_body::Body for Passing {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<bytes::Bytes>, axum::Error>>> {
        let mut pass = self.0.lock().unwrap();
        pass.waits = false;
        match pass.body.as_mut() {
            Some(b) => Pin::new(b).poll_frame(cx),
            None => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        let pass = self.0.lock().unwrap();
        pass.told && pass.body.as_ref().is_some_and(http_body::Body::is_end_stream)
    }

    fn size_hint(&self) -> http_body::SizeHint {
        let pass = self.0.lock().unwrap();
        pass.body.as_ref().filter(|_| pass.told).map(http_body::Body::size_hint).unwrap_or_default()
    }
}

pub(crate) struct Entered(Arc<Tenure>);

impl Drop for Entered {
    fn drop(&mut self) {
        if self.0.inflight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

impl StorageNode {
    /// Take part in serving storage on `cluster`. A node alone ([`NodeConfig::single`]) opens
    /// the store before this returns, and fails if it can't, as a single node always did; in a
    /// cluster the store opens whenever this node gets the lease.
    pub async fn start(cluster: Arc<Cluster>, backend: Arc<dyn Backend>, cfg: NodeConfig, open: Open) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(&cfg.store.dir)?;
        // Copies a previous process left (the local database is only a cache).
        for name in ["meta.db", "meta.db-wal", "meta.db-shm", "meta.db-journal"] {
            let _ = std::fs::remove_file(cfg.store.dir.join(name));
        }
        let _ = std::fs::remove_dir_all(cfg.store.dir.join("snapshots"));
        let room = Semaphore::new(cfg.keep.min(Semaphore::MAX_PERMITS));
        let node = Arc::new(Self {
            cluster,
            backend,
            cfg,
            open,
            live: watch::channel(None).0,
            status: Mutex::new(NodeStatus::default()),
            wake: Notify::new(),
            stopped: AtomicBool::new(false),
            copies: AtomicU64::new(0),
            room,
            door: Semaphore::new(DOOR),
            held: watch::channel(0).0,
        });
        if node.cfg.single {
            let guard = node.cluster.lease(KEY).await?.ok_or_else(|| anyhow::anyhow!("storage: this node can't take the metadata's lease"))?;
            node.open_tenure(guard, None).await?;
        }
        tokio::spawn(node.clone().run());
        Ok(node)
    }

    pub fn status(&self) -> NodeStatus {
        self.status.lock().unwrap().clone()
    }

    /// The store, while this node owns the metadata.
    pub fn store(&self) -> Option<Arc<Store>> {
        self.live.borrow().as_ref().map(|t| t.store.clone())
    }

    /// A router answering `surface`'s requests on any node: they run on the metadata's owner.
    pub fn router(self: &Arc<Self>, surface: Surface) -> Router {
        let node = self.clone();
        Router::new().fallback(move |req: Request| {
            let node = node.clone();
            async move { node.front(surface, req).await }
        })
    }

    /// The control plane's routes (`/v1/storage` and under it), to merge into the API router.
    pub fn control_routes(self: &Arc<Self>) -> Router {
        let h = |node: Arc<Self>| {
            any(move |req: Request| {
                let node = node.clone();
                async move { node.front(Surface::Control, req).await }
            })
        };
        // Nested, not a `{*rest}` route: a param the outer route matched stays in the request, and
        // the control router's own `Path` extractors then see one too many (every
        // `/v1/storage/buckets/{name}/…` answered 500). Axum leaves a nest's tail out.
        Router::new().nest_service("/v1/storage", h(self.clone()))
    }

    /// `/internal/storage/{s3,api,control}`: requests other nodes forwarded to this one
    /// (signed), to merge into the API router other nodes reach.
    pub fn internal_routes(self: &Arc<Self>) -> Router {
        let h = |node: Arc<Self>, surface: Surface| {
            any(move |req: Request| {
                let node = node.clone();
                async move { node.forwarded(surface, req).await }
            })
        };
        let asked = |node: Arc<Self>, surface: Surface| {
            any(move |mut req: Request| {
                let node = node.clone();
                async move {
                    req.extensions_mut().insert(Asked);
                    node.forwarded(surface, req).await
                }
            })
        };
        let node = self.clone();
        let public = any(move |req: Request| {
            let node = node.clone();
            async move {
                if node.bounced(from(&req)).await {
                    return roll_cluster::unavailable(Duration::from_millis(50));
                }
                node.ask_public(req).await
            }
        });
        let node = self.clone();
        let commit = axum::routing::post(move |req: Request| {
            let node = node.clone();
            async move {
                if node.bounced(from(&req)).await {
                    return roll_cluster::unavailable(Duration::from_millis(50));
                }
                node.pass_commit(req).await
            }
        });
        Router::new()
            .route(Surface::S3.internal_path(), h(self.clone(), Surface::S3))
            .route(Surface::Api.internal_path(), h(self.clone(), Surface::Api))
            .route(Surface::Control.internal_path(), h(self.clone(), Surface::Control))
            .route(Surface::S3.asked_path(), asked(self.clone(), Surface::S3))
            .route(Surface::Api.asked_path(), asked(self.clone(), Surface::Api))
            .route(PUBLIC_PATH, public)
            .route(COMMIT_PATH, commit)
            .route_layer(axum::middleware::from_fn_with_state(self.cluster.clone(), roll_cluster::require_signed))
    }

    fn count_in(&self) -> HeldHere<'_> {
        self.held.send_modify(|n| *n += 1);
        HeldHere(&self.held)
    }

    /// Wait, for up to `limit`, until the small requests here are answered: once this node handed
    /// the metadata over, they may wait for the next owner to open its store, or still run.
    pub async fn finish(&self, limit: Duration) {
        let mut held = self.held.subscribe();
        let n = *held.borrow_and_update();
        if n == 0 {
            return;
        }
        info!(requests = n, limit_s = limit.as_secs(), "storage: waiting for the requests still running here");
        let answered = tokio::time::timeout(limit, held.wait_for(|n| *n == 0)).await.is_ok();
        if answered {
            // The last answers are on their way out.
            tokio::time::sleep(Duration::from_millis(100)).await;
        } else {
            warn!(requests = *self.held.borrow(), "storage: requests still running as the node stops");
        }
    }

    /// Stop: commit and close the store if this node still owns the metadata (a cluster node
    /// has handed it off by now, in its drain).
    pub async fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.wake.notify_one();
        let tenure = self.live.send_replace(None);
        if let Some(t) = tenure {
            t.quiesce(Duration::from_secs(10)).await;
            if self.cfg.single {
                t.store.close().await;
            } else {
                t.store.hand_off().await;
            }
        }
    }

    /// Test hook: stop as a killed process would, mid-tenure (the store isn't closed; it keeps
    /// committing what's in flight until a new owner's takeover fences it).
    #[doc(hidden)]
    pub fn fault_kill(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.wake.notify_one();
        self.live.send_replace(None);
        *self.status.lock().unwrap() = NodeStatus::default();
    }

    // ── ownership ──

    async fn run(self: Arc<Self>) {
        let mut events = self.cluster.subscribe_ownership();
        let mut follower: Option<(Follower, PathBuf)> = None;
        let mut last_check = Instant::now();
        let mut beat = Beat::new(&self.cfg);
        let mut retry_at = Instant::now();
        while !self.stopped.load(Ordering::SeqCst) {
            let owner = self.live.borrow().is_some();
            if !owner && Instant::now() >= retry_at {
                if self.cluster.owns(KEY) {
                    if let Some(g) = self.cluster.guard(KEY) {
                        if let Err(e) = self.open_tenure(g, follower.take()).await {
                            warn!(error = %e, "storage: opening the metadata failed; trying again");
                            retry_at = Instant::now() + Duration::from_secs(1);
                        }
                        continue;
                    }
                } else if self.cluster.preferred(KEY).is_some_and(|n| n.id == self.cluster.node_id()) {
                    // Nobody may hold it yet (a new deployment, or every node restarted): take it.
                    if let Ok(Route::Local(_)) = self.cluster.route_async(KEY).await {
                        continue;
                    }
                }
            }
            if self.live.borrow().is_none() {
                if self.should_follow() {
                    self.follow(&mut follower, &mut last_check, &mut beat).await;
                } else if follower.take().is_some() {
                    info!("storage: no longer a standby of the metadata");
                    self.status.lock().unwrap().following = None;
                }
            }
            tokio::select! {
                Some(_) = events.recv() => {}
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(self.cfg.follow_every) => {}
            }
        }
    }

    /// Whether this node keeps a copy of the metadata current: it's among the two nodes placement
    /// prefers for the lease, or the standby in another zone.
    fn should_follow(&self) -> bool {
        let me = self.cluster.node_id();
        let mut nodes = self.cluster.nodes();
        if nodes.len() < 2 {
            return false;
        }
        nodes.sort_by_key(|n| std::cmp::Reverse((placement::weight(KEY, &n.id), n.id.clone())));
        nodes.iter().take(2).any(|n| n.id == me) || self.cluster.standby(KEY).is_some_and(|n| n.id == me)
    }

    /// A fresh directory for a copy of the metadata; the others go.
    fn new_dir(&self) -> PathBuf {
        let n = self.copies.fetch_add(1, Ordering::SeqCst);
        let base = &self.cfg.store.dir;
        let name = format!("meta-{n}");
        for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
            let old = e.file_name().to_string_lossy().into_owned();
            if old.starts_with("meta-") && old != name {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        base.join(name)
    }

    fn store_config(&self, dir: PathBuf) -> StoreConfig {
        StoreConfig { dir, ..self.cfg.store.clone() }
    }

    async fn follow(&self, follower: &mut Option<(Follower, PathBuf)>, last_check: &mut Instant, beat: &mut Beat) {
        match follower {
            None => {
                let dir = self.new_dir();
                match Follower::start(&self.store_config(dir.clone()), self.backend.clone()).await {
                    Ok(f) => {
                        info!(seq = f.seq(), "storage: standby of the metadata");
                        self.status.lock().unwrap().following = Some(f.seq());
                        *last_check = Instant::now();
                        *beat = Beat::new(&self.cfg);
                        *follower = Some((f, dir));
                    }
                    Err(e) => warn!(error = %e, "storage: copying the metadata for a standby failed"),
                }
            }
            Some(_) if !beat.is_due() => {}
            Some((f, _)) => {
                let check = last_check.elapsed() >= self.cfg.check_every;
                if check {
                    *last_check = Instant::now();
                }
                match f.poll(check).await {
                    Ok(new) => {
                        beat.looked(new > 0);
                        self.status.lock().unwrap().following = Some(f.seq());
                    }
                    Err(e) => {
                        warn!(error = %e, "storage: the standby's copy of the metadata can't follow the log; copying it again");
                        *follower = None;
                    }
                }
            }
        }
    }

    async fn open_tenure(self: &Arc<Self>, guard: Guard, follower: Option<(Follower, PathBuf)>) -> anyhow::Result<()> {
        let started = Instant::now();
        let hot = follower.is_some();
        let (follower, dir) = match follower {
            Some((f, d)) => (Some(f), d),
            None => (None, self.new_dir()),
        };
        self.status.lock().unwrap().following = None;
        let store = Store::take_over(self.store_config(dir), self.backend.clone(), follower).await?;
        let services = match (self.open)(store.clone()).await {
            Ok(s) => s,
            Err(e) => {
                store.hand_off().await;
                return Err(e);
            }
        };
        if !guard.is_valid() {
            store.hand_off().await;
            anyhow::bail!("the metadata's lease moved while its store opened");
        }
        let tenure = Arc::new(Tenure { epoch: guard.epoch(), store, services, inflight: AtomicUsize::new(0), closing: AtomicBool::new(false), idle: Notify::new() });
        self.live.send_replace(Some(tenure.clone()));
        {
            let mut s = self.status.lock().unwrap();
            s.owner = true;
            s.epoch = Some(tenure.epoch);
            s.tenures += 1;
        }
        info!(epoch = tenure.epoch, standby = hot, took_ms = started.elapsed().as_millis() as u64, "storage: this node owns the metadata");
        crate::stored::say(&tenure.store);
        tokio::spawn(self.clone().hold(tenure, guard));
        Ok(())
    }

    /// Hold the lease's guard for the tenure, so a handoff waits for the store to close. Ends
    /// when the lease starts moving or is lost, or the store stops serving (fenced).
    async fn hold(self: Arc<Self>, t: Arc<Tenure>, guard: Guard) {
        let ending = guard.ending();
        tokio::pin!(ending);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let fenced = loop {
            tokio::select! {
                _ = &mut ending => break false,
                _ = tick.tick() => if !t.store.is_open() { break true },
            }
        };
        // Within the handoff's patience, so the store has closed before the lease moves.
        t.quiesce(self.cluster.config().handoff_timeout.mul_f32(0.6)).await;
        let clean = !fenced && t.store.hand_off().await;
        self.live.send_if_modified(|l| {
            let mine = l.as_ref().is_some_and(|x| Arc::ptr_eq(x, &t));
            if mine {
                *l = None;
            }
            mine
        });
        {
            let mut s = self.status.lock().unwrap();
            s.owner = false;
            s.epoch = None;
        }
        info!(epoch = t.epoch, clean, fenced, "storage: this node gave the metadata up");
        drop(guard);
        self.wake.notify_one();
        if !self.cfg.single {
            tokio::spawn(self.count_late(t));
        }
    }

    /// Answers that began under a tenure may go on after it: what they send is counted by the metadata's next owner.
    async fn count_late(self: Arc<Self>, t: Arc<Tenure>) {
        let until = Instant::now() + self.cluster.config().handoff_timeout * 2;
        while Instant::now() < until {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if let Some(late) = t.store.left_over()
                && let Err(Lost::Unasked(e) | Lost::Unheard(e)) = self.clone().hand_over(late).await
            {
                // (It may be counted all the same: rather lost than counted twice.)
                warn!(error = %e, "storage: traffic after the metadata moved isn't counted");
            }
        }
    }

    /// The tenure serving under `guard`'s lease, waiting a little for it to open. Not once the
    /// lease moves on: the tenure never serves then, and `guard` would keep the lease here.
    async fn tenure_for(&self, guard: &Guard) -> Option<Arc<Tenure>> {
        let mut rx = self.live.subscribe();
        let until = tokio::time::Instant::now() + self.cfg.open_wait;
        let ending = guard.ending();
        tokio::pin!(ending);
        loop {
            let current = rx.borrow_and_update().clone();
            if let Some(t) = current.filter(|t| t.epoch == guard.epoch()) {
                return Some(t);
            }
            tokio::select! {
                _ = &mut ending => return None,
                changed = tokio::time::timeout_at(until, rx.changed()) => match changed {
                    Ok(Ok(())) => {}
                    _ => return None,
                },
            }
        }
    }

    // ── requests ──

    /// A request from a client: run it on the owner, riding out a move.
    async fn front(self: Arc<Self>, surface: Surface, req: Request) -> Response {
        let req = match internal(surface, req) {
            Ok(r) => r,
            Err(r) => return *r,
        };
        let mut req = req;
        if surface == Surface::Control && !req.headers().contains_key(header::AUTHORIZATION) {
            req.extensions_mut().insert(roll_cluster::Mark(LET_IN.into()));
        }
        let resp = self.ride(surface, req).await;
        if unavailable_for(&resp).is_some() {
            return retry_later(surface, &resp);
        }
        if resp.headers().contains_key(roll_cluster::FORWARD_FAILED) {
            return outcome_unknown(surface);
        }
        resp
    }

    /// How long a request is kept from the first time no node could serve it: a whole handoff
    /// (the owner may use all its patience for what it still runs), or a dead owner's lease
    /// running out, and the next owner opening its store. A node alone hands nothing over.
    fn patience(&self) -> Duration {
        let cfg = self.cluster.config();
        let away = if self.cfg.single { cfg.lease_ttl } else { cfg.lease_ttl.max(cfg.handoff_timeout) };
        away + cfg.sweep_every * 2 + Duration::from_secs(1)
    }

    /// The node a client reached keeps a request whose body it could buffer and routes it
    /// again while the metadata has no owner that can serve it (a handoff, or an owner that
    /// died and whose lease hasn't run out), or when the owner's store closed before it took the
    /// request's write ([`Self::local`]), for as long as [`Self::patience`]. A request with a
    /// bigger body is sent once, after an owner said it takes requests; so is one whose caller
    /// isn't known from its headers, that finds no room ([`NodeConfig::keep`]), or whose body takes
    /// long to arrive: it gives its place to others and goes on as it comes.
    async fn ride(self: &Arc<Self>, surface: Surface, req: Request) -> Response {
        let Some(len) = small(req.body()) else {
            self.wait_ready().await;
            return self.dispatch(surface, req).await;
        };
        let held = self.count_in();
        let (parts, body) = req.into_parts();
        // Counted from the first refusal: the owner may have run it for a while before that.
        let mut deadline = None;
        let known = match surface {
            _ if len == 0 => true,
            // As rolld's gate found them.
            Surface::Control => Operator::on(&parts.extensions) || Grant::on(&parts.extensions).is_some(),
            _ => match self.knows(surface, &parts, &mut deadline).await {
                Ok(known) => known,
                Err(r) => return *r,
            },
        };
        let (room, within) = match surface {
            _ if known => (Some(&self.room), None),
            Surface::Control if len <= DOOR_BODY => (Some(&self.door), Some(DOOR_TIME)),
            _ => (None, None),
        };
        // A client that waits to be told to send is told as the body is asked for: a forward asks at
        // once.
        let waits = parts.headers.contains_key(header::EXPECT);
        let Some(kept) = room.and_then(|r| r.try_acquire_many(len as u32).ok()) else {
            if surface == Surface::Control {
                self.wait_ready().await;
            }
            drop(held);
            return self.once(surface, parts, body, waits).await;
        };
        let reading = Instant::now();
        let read = match within {
            None => match roll_cluster::fill(body, len as usize).await {
                Ok(Filled::Whole(b)) => Ok(b),
                Ok(Filled::Partly(body)) => {
                    drop(held);
                    // What has come is in memory until somebody reads on.
                    self.wait_ready().await;
                    drop(kept);
                    return self.once(surface, parts, body, false).await;
                }
                Err(e) => Err(e),
            },
            Some(t) => match tokio::time::timeout(t, axum::body::to_bytes(body, RETRY_BODY as usize)).await {
                Ok(r) => r,
                Err(_) => return (StatusCode::REQUEST_TIMEOUT, axum::Json(serde_json::json!({ "error": "the request body took too long" }))).into_response(),
            },
        };
        let body = match read {
            Ok(b) => b,
            Err(e) => return (StatusCode::BAD_REQUEST, format!("reading the request body failed: {e}\n")).into_response(),
        };
        // The client's own time isn't the metadata's.
        deadline = deadline.map(|d| d + reading.elapsed());
        // It has its place in `room`: a forward needs no other for the same bytes.
        let mut parts = parts;
        parts.extensions.insert(roll_cluster::Counted);
        loop {
            let resp = self.dispatch(surface, Request::from_parts(parts.clone(), Body::from(body.clone()))).await;
            let Some(wait) = self.again(&resp, &mut deadline) else { return resp };
            tokio::time::sleep(wait).await;
        }
    }

    fn pause(&self, wait: Duration) -> Duration {
        wait.min(self.cluster.config().max_retry_wait).max(Duration::from_millis(20))
    }

    /// How long to wait before routing a request again, if `resp` says that no node could serve it
    /// now. `None` for any other answer, or once [`Self::patience`] ran out.
    fn again(&self, resp: &Response, deadline: &mut Option<Instant>) -> Option<Duration> {
        let wait = unavailable_for(resp)?;
        if Instant::now() + wait >= *deadline.get_or_insert_with(|| Instant::now() + self.patience()) {
            return None;
        }
        Some(self.pause(wait))
    }

    /// Whether the owner knows a request's caller from its headers ([`Asked`]), asked before any
    /// of its body is read. An answer that isn't one ([`Asked::read`]) is a node's from before the
    /// question: there's no telling, so the body is kept, as if known. `Err`: no owner could say.
    async fn knows(self: &Arc<Self>, surface: Surface, parts: &Parts, deadline: &mut Option<Instant>) -> Result<bool, Box<Response>> {
        loop {
            let mut ask = Request::from_parts(parts.clone(), Body::empty());
            *ask.uri_mut() = Uri::from_static(surface.asked_path());
            ask.extensions_mut().insert(Asked);
            ask.extensions_mut().insert(roll_cluster::Door(surface.asked_path()));
            let mut resp = self.dispatch(surface, ask).await;
            // A question can be asked again however it got lost.
            if resp.headers().contains_key(roll_cluster::FORWARD_FAILED) {
                resp = roll_cluster::unavailable(self.cluster.config().sweep_every);
            }
            if let Some(wait) = self.again(&resp, deadline) {
                tokio::time::sleep(wait).await;
                continue;
            }
            return match Asked::read(&resp) {
                Some(known) => Ok(known),
                None if unavailable_for(&resp).is_some() => Err(Box::new(resp)),
                None => Ok(true),
            };
        }
    }

    /// Send a request with a small body as the body is read, keeping none of it: refused from its
    /// headers, it's answered without the body. `waits`: its sender still waits to be told to send it.
    async fn once(self: &Arc<Self>, surface: Surface, parts: Parts, body: Body, waits: bool) -> Response {
        let (pass, body) = Passing::of(body, false, waits);
        let resp = self.dispatch(surface, Request::from_parts(parts, body)).await;
        // It may still be on its way to the owner, which reads what's left ([`Self::forwarded`]),
        // but not for ever.
        let left = Arc::downgrade(&pass);
        drop(pass);
        if left.strong_count() > 0 {
            tokio::spawn(async move {
                tokio::time::sleep(REST).await;
                if let Some(pass) = left.upgrade() {
                    pass.lock().unwrap().body.take();
                }
            });
        }
        resp
    }

    /// Wait until an owner takes requests, for as long as [`Self::patience`].
    async fn wait_ready(self: &Arc<Self>) {
        let every = self.cluster.config().sweep_every;
        let deadline = Instant::now() + self.patience();
        while !self.owner_is_ready().await && Instant::now() + every < deadline {
            tokio::time::sleep(self.pause(every)).await;
        }
    }

    /// Whether the owner takes requests now, asked before one that can only be sent once: the
    /// [`PUBLIC_PATH`] question without a bucket, which a node from before this answers too (a
    /// 404: from before that route, so there's no telling).
    async fn owner_is_ready(self: &Arc<Self>) -> bool {
        let mut ask = Request::new(Body::empty());
        *ask.uri_mut() = Uri::from_static(PUBLIC_PATH);
        ask.extensions_mut().insert(roll_cluster::Own);
        matches!(self.ask_public(ask).await.status(), StatusCode::OK | StatusCode::NOT_FOUND)
    }

    async fn dispatch(self: &Arc<Self>, surface: Surface, req: Request) -> Response {
        let node = self.clone();
        self.cluster.dispatch(KEY, req, move |req, guard| node.local(surface, req, guard)).await
    }

    /// A request another node forwarded: run it here, or pass it on if the metadata moved. That
    /// node may still be sending the body when the answer is there, so what's left of it is read.
    async fn forwarded(self: Arc<Self>, surface: Surface, req: Request) -> Response {
        if surface == Surface::Control && !is_let_in(&req) {
            return (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({ "error": "storage's API needs credentials" }))).into_response();
        }
        let from = from(&req);
        let _held = small(req.body()).map(|_| self.count_in());
        let (parts, body) = req.into_parts();
        // Held until the answer is there.
        let (_pass, body) = Passing::of(body, true, false);
        let req = Request::from_parts(parts, body);
        if self.bounced(from).await {
            return roll_cluster::unavailable(Duration::from_millis(50));
        }
        self.dispatch(surface, req).await
    }

    /// Whether a forwarded request would go straight back where it came from: the two nodes
    /// disagree right now about the owner, and the first one tries again shortly.
    async fn bounced(&self, from: Option<String>) -> bool {
        if let Some(from) = from
            && let Ok(Route::Forward(n)) = self.cluster.route_async(KEY).await
            && n.id == from
        {
            self.cluster.forget_now(KEY);
            return true;
        }
        false
    }

    /// Who may read bucket `name` now ([`crate::readers`]), on any node: from the store here, or
    /// asked of the metadata's owner through roll-cluster (one signed hop, its answer a few
    /// bytes). `Ok(None)`: no such bucket. `Err` when the owner couldn't answer (moving,
    /// unreachable, or a node from before `readers`); the caller bounds the wait and fails closed.
    pub async fn readers(self: &Arc<Self>, name: &str) -> Result<Option<crate::Readers>, String> {
        if let Some(store) = self.store() {
            return Ok(crate::readers(&store, name));
        }
        let v = self.ask_owner(name, None).await?;
        serde_json::from_value(v.get("readers").cloned().ok_or("storage's owner answered no `readers`")?).map_err(|e| e.to_string())
    }

    /// Whether bucket policy `doc` would let another account read bucket `name`
    /// ([`crate::policy_lets_others_read`]), on any node, as [`StorageNode::readers`] is asked.
    pub async fn policy_lets_others_read(self: &Arc<Self>, name: &str, doc: &str) -> Result<Option<bool>, String> {
        if let Some(store) = self.store() {
            return Ok(crate::policy_lets_others_read(&store, name, doc));
        }
        let v = self.ask_owner(name, Some(doc)).await?;
        serde_json::from_value(v.get("others").cloned().ok_or("storage's owner answered no `others`")?).map_err(|e| e.to_string())
    }

    /// The default account's id, on any node: from the store here, or read off the owner's
    /// `GET /v1/storage` as a client would, waiting out a move of the metadata as it does (an owner
    /// of any version answers it). It never changes.
    pub async fn default_account(self: &Arc<Self>) -> Result<String, String> {
        if let Some(store) = self.store() {
            return Ok(store.default_account_id());
        }
        let req = Request::get("/v1/storage").body(Body::empty()).map_err(|e| e.to_string())?;
        let resp = self.clone().front(Surface::Control, req).await;
        if resp.status() != StatusCode::OK {
            return Err(format!("storage's owner answered {}", resp.status()));
        }
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.map_err(|e| e.to_string())?;
        let info: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        info["default_account_id"].as_str().map(str::to_string).ok_or_else(|| "storage's owner answered no `default_account_id`".into())
    }

    /// Ask the metadata's owner a [`PUBLIC_PATH`] question about bucket `name`: who reads it, or
    /// with a policy (the body), whether that policy would let others read it.
    async fn ask_owner(self: &Arc<Self>, name: &str, policy: Option<&str>) -> Result<serde_json::Value, String> {
        let q: String = url::form_urlencoded::Serializer::new(String::new()).append_pair("bucket", name).finish();
        let req = match policy {
            None => Request::get(format!("{PUBLIC_PATH}?{q}")).extension(roll_cluster::Own).body(Body::empty()),
            Some(doc) => Request::post(format!("{PUBLIC_PATH}?{q}")).extension(roll_cluster::Own).body(Body::from(doc.to_string())),
        };
        let resp = self.ask_public(req.map_err(|e| e.to_string())?).await;
        // A 404 is a node without this route (a rolling deploy): it couldn't check.
        if resp.status() != StatusCode::OK {
            return Err(format!("storage's owner answered {}", resp.status()));
        }
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.map_err(|e| e.to_string())?;
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    }

    /// Run a [`PUBLIC_PATH`] question where the metadata is.
    async fn ask_public(self: &Arc<Self>, req: Request) -> Response {
        let node = self.clone();
        self.cluster.dispatch(KEY, req, move |req, guard| node.answer_public(req, guard)).await
    }

    /// Answer a [`PUBLIC_PATH`] question as the owner, null for no bucket: a `GET`, who reads the
    /// bucket (`{"readers": …, "public": bool}`, `public` for nodes from before `readers`); a
    /// `POST` of a policy, whether it would let others read it (`{"others": bool}`; a node from
    /// before answers no `others`, which the asker counts as couldn't check).
    async fn answer_public(self: Arc<Self>, req: Request, guard: Guard) -> Response {
        let Some(t) = self.tenure_for(&guard).await else { return roll_cluster::unavailable(Duration::from_secs(1)) };
        let Some(_entered) = t.enter() else { return roll_cluster::unavailable(self.cluster.config().sweep_every) };
        let name = url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes()).find(|(k, _)| k == "bucket").map(|(_, v)| v.into_owned()).unwrap_or_default();
        if req.method() == axum::http::Method::POST {
            // A policy is at most 20 KiB; anything longer is refused by the product, and counts.
            let others = match axum::body::to_bytes(req.into_body(), crate::policy::MAX_POLICY_BYTES).await.ok().and_then(|b| String::from_utf8(b.to_vec()).ok()) {
                Some(doc) => crate::policy_lets_others_read(&t.store, &name, &doc),
                None => Some(true),
            };
            return axum::Json(serde_json::json!({ "others": others })).into_response();
        }
        let readers = crate::readers(&t.store, &name);
        axum::Json(serde_json::json!({ "readers": readers, "public": readers.map(|r| r != crate::Readers::Account) })).into_response()
    }

    /// Run a commit from the metadata's last owner where the metadata is.
    async fn pass_commit(self: &Arc<Self>, req: Request) -> Response {
        let node = self.clone();
        self.cluster.dispatch(KEY, req, move |req, guard| node.take_commit(req, guard)).await
    }

    async fn take_commit(self: Arc<Self>, req: Request, guard: Guard) -> Response {
        let retry = self.cluster.config().sweep_every;
        let bad = |why: &str| (StatusCode::BAD_REQUEST, why.to_string()).into_response();
        let said = url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes()).find(|(k, _)| k == "sha256").map(|(_, v)| v.into_owned());
        let Ok(body) = axum::body::to_bytes(req.into_body(), COMMIT_BODY).await else { return bad("a commit that is too large") };
        if said != Some(sum(&body)) {
            return bad("not the commit that was signed");
        }
        let Ok(handed) = serde_json::from_slice::<Handed>(&body) else { return bad("a commit this version can't read") };
        let Some(t) = self.tenure_for(&guard).await else { return roll_cluster::unavailable(Duration::from_secs(1)) };
        let Some(_entered) = t.enter() else { return roll_cluster::unavailable(retry) };
        if !guard.is_valid() {
            return roll_cluster::unavailable(retry);
        }
        let _stay = guard.let_go();
        match t.store.commit_handed(&handed).await {
            Ok(answer) => axum::Json(answer).into_response(),
            Err(e) => {
                warn!(error = %e, "storage: a commit from the metadata's last owner wasn't taken");
                // It may be written. Not `unavailable`, on which `dispatch` asks another owner by itself: whoever handed it over
                // has to hear that one had it.
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }

    /// Asks the metadata's next owner for a commit until it answers, or until it wouldn't take it any more.
    fn away(self: &Arc<Self>) -> Away {
        let node = self.clone();
        Arc::new(move |h: Handed| {
            let node = node.clone();
            Box::pin(async move { node.hand_over(h).await })
        })
    }

    async fn hand_over(self: Arc<Self>, h: Handed) -> Result<Answer, Lost> {
        let lost = |why: &str| StoreError::Unavailable(format!("the metadata moved during an upload: {why}"));
        let body = bytes::Bytes::from(serde_json::to_vec(&h).map_err(|e| Lost::Unasked(StoreError::Internal(e.into())))?);
        if body.len() > COMMIT_BODY {
            return Err(Lost::Unasked(lost("its commit is too large to hand over")));
        }
        let uri: Uri = format!("{COMMIT_PATH}?sha256={}", sum(&body)).parse().expect("an address");
        // A second longer than it's taken for, so that what the client hears is so.
        let until = Instant::now() + crate::uploads::ASKS + Duration::from_secs(1);
        // Whether an owner may have taken it already.
        let mut asked = false;
        loop {
            let mut req = Request::post(uri.clone()).extension(roll_cluster::Own).header(header::CONTENT_TYPE, "application/json").body(Body::from(body.clone())).expect("a request");
            req.extensions_mut().insert(roll_cluster::Counted);
            let resp = self.pass_commit(req).await;
            let wait = match resp.status() {
                StatusCode::OK => match axum::body::to_bytes(resp.into_body(), COMMIT_BODY).await.map(|b| serde_json::from_slice::<Answer>(&b)) {
                    Ok(Ok(answer)) => {
                        info!(id = h.id, "storage: a commit went to the metadata's next owner");
                        return Ok(answer);
                    }
                    // (Lost on its way: it says the same when asked again.)
                    _ => {
                        asked = true;
                        Duration::from_millis(100)
                    }
                },
                s if s.is_client_error() => {
                    let e = lost("its next owner is of a version from before this");
                    return Err(if asked { Lost::Unheard(e) } else { Lost::Unasked(e) });
                }
                _ => {
                    // (An owner that is unavailable hasn't taken it, or not for sure.)
                    asked = true;
                    self.pause(unavailable_for(&resp).unwrap_or(Duration::from_millis(100)))
                }
            };
            if Instant::now() + wait >= until {
                return Err(Lost::Unheard(lost("nobody took its commit in time")));
            }
            tokio::time::sleep(wait).await;
        }
    }

    /// Serve a request here, as the owner (`guard`: that this node still is).
    async fn local(self: Arc<Self>, surface: Surface, req: Request, guard: Guard) -> Response {
        let retry = self.cluster.config().sweep_every;
        let Some(t) = self.tenure_for(&guard).await else { return roll_cluster::unavailable(Duration::from_secs(1)) };
        let Some(entered) = t.enter() else { return roll_cluster::unavailable(retry) };
        if !guard.is_valid() {
            return roll_cluster::unavailable(retry);
        }
        // The tenure holds a guard of its own until its store has closed. This one would keep the
        // lease, with nobody serving, for a request that runs on after that. A node that stops stays
        // in the cluster for the answer, though, until it's sent: another one may be passing it on.
        let stay = guard.let_go();
        let router = match surface {
            Surface::S3 => Some(t.services.s3.clone()),
            Surface::Api => t.services.api.clone(),
            Surface::Control => t.services.control.clone(),
        };
        let Some(router) = router else { return StatusCode::NOT_FOUND.into_response() };
        let req = match external(req) {
            Ok(r) => r,
            Err(r) => return *r,
        };
        let place = crate::uploads::Place { tenure: t, entered: Mutex::new(Some(entered)), away: (!self.cfg.single).then(|| self.away()) };
        let (resp, refused) = s3_store::log::refused_unwritten(crate::uploads::within(place, router.oneshot(req))).await;
        let resp = match resp {
            Ok(r) => r,
            Err(never) => match never {},
        };
        // The response's head is ready, and its place given back: whatever its body still streams (an
        // object's bytes, from an immutable blob) doesn't need the log.
        // The store closed under it (a handoff that couldn't wait any longer) and took nothing of
        // it: the next owner runs it from the start, its conditions judged there.
        if refused && resp.status().is_server_error() {
            info!("storage: a request the closing metadata turned away goes to its next owner");
            return roll_cluster::unavailable(retry);
        }
        // (None of storage's answers goes on for ever.)
        stay.until_sent(resp)
    }
}

/// Whether a control-plane request from another node has credentials, which are looked at here, or was let in there ([`LET_IN`]). (A node
/// of the release before doesn't say it.)
fn is_let_in(req: &Request) -> bool {
    let said = |f: &Forwarded| f.mark.as_deref() == Some(LET_IN) || f.whose == roll_cluster::Whose::Before;
    req.headers().contains_key(header::AUTHORIZATION) || req.extensions().get::<Forwarded>().is_some_and(said)
}

/// The node that forwarded `req`, if one did.
fn from(req: &Request) -> Option<String> {
    req.extensions().get::<Forwarded>().map(|f| f.node.clone())
}

fn bad_request(msg: &str) -> Box<Response> {
    Box::new((StatusCode::BAD_REQUEST, format!("{msg}\n")).into_response())
}

/// Address a client's request to the internal route of its surface; its own path and query
/// travel in a header.
fn internal(surface: Surface, mut req: Request) -> Result<Request, Box<Response>> {
    let original = req.extensions().get::<OriginalUri>().map_or(req.uri(), |o| &o.0).clone();
    let pq = original.path_and_query().map_or("/", |p| p.as_str());
    let value = HeaderValue::from_str(pq).map_err(|_| bad_request("bad request path"))?;
    // HTTP/2 names the host in the URI only.
    if !req.headers().contains_key(header::HOST)
        && let Some(a) = original.authority().and_then(|a| HeaderValue::from_str(a.as_str()).ok())
    {
        req.headers_mut().insert(header::HOST, a);
    }
    req.headers_mut().insert(URI_HEADER, value);
    match req.headers().get(header::CONTENT_LENGTH).cloned() {
        Some(n) => req.headers_mut().insert(LENGTH_HEADER, n),
        None => req.headers_mut().remove(LENGTH_HEADER),
    };
    req.extensions_mut().remove::<OriginalUri>();
    *req.uri_mut() = Uri::from_static(surface.internal_path());
    req.extensions_mut().insert(roll_cluster::Door(surface.internal_path()));
    Ok(req)
}

/// Undo [`internal`] on the owner, with the client's address as the first node saw it.
fn external(mut req: Request) -> Result<Request, Box<Response>> {
    let pq = req.headers_mut().remove(URI_HEADER).ok_or_else(|| bad_request("a storage request without its path"))?;
    let uri: Uri = pq.to_str().ok().and_then(|s| s.parse().ok()).ok_or_else(|| bad_request("bad request path"))?;
    *req.uri_mut() = uri;
    if let Some(n) = req.headers_mut().remove(LENGTH_HEADER) {
        req.headers_mut().insert(header::CONTENT_LENGTH, n);
    }
    req.extensions_mut().remove::<OriginalUri>();
    let client = req.extensions().get::<Forwarded>().map(|f| f.client.clone());
    if let Some(client) = client {
        match client.and_then(|c| c.parse::<IpAddr>().ok()) {
            Some(ip) => {
                req.extensions_mut().insert(ConnectInfo(SocketAddr::new(ip, 0)));
            }
            None => {
                req.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
            }
        }
    }
    Ok(req)
}

/// How long to wait before routing again, if `resp` says nothing ran because the metadata
/// can't be served right now.
fn unavailable_for(resp: &Response) -> Option<Duration> {
    if resp.status() != StatusCode::SERVICE_UNAVAILABLE {
        return None;
    }
    let ms = resp.headers().get("x-roll-code-unavailable")?.to_str().ok()?.parse::<u64>().ok()?;
    Some(Duration::from_millis(ms))
}

/// The answer a client gets when the metadata stayed unavailable: a 503 its SDK retries, in the
/// surface's own error format.
fn retry_later(surface: Surface, resp: &Response) -> Response {
    let after = resp.headers().get(header::RETRY_AFTER).cloned().unwrap_or(HeaderValue::from_static("1"));
    let message = "storage is moving between nodes; retry shortly";
    let (content_type, body) = match surface {
        Surface::S3 => {
            let mut id = [0u8; 8];
            let _ = getrandom::fill(&mut id);
            ("application/xml", s3_proto::error::S3Error::new(s3_proto::error::Code::ServiceUnavailable).to_xml(&hex::encode_upper(id)))
        }
        Surface::Api => ("application/json", serde_json::json!({ "statusCode": "503", "code": "ServiceUnavailable", "error": "Service Unavailable", "message": message }).to_string()),
        Surface::Control => ("application/json", serde_json::json!({ "error": message }).to_string()),
    };
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, body).into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    r.headers_mut().insert(header::RETRY_AFTER, after);
    r
}

/// The answer a client gets when its request reached the owner and the owner went away before
/// answering (it may have run): S3's `InternalError`, which every SDK retries (storage's writes are
/// safe to retry: a retried PUT writes the object again), in the surface's own error format.
fn outcome_unknown(surface: Surface) -> Response {
    let message = "storage's node went away while serving the request; retry it";
    let (status, content_type, body) = match surface {
        Surface::S3 => {
            let mut id = [0u8; 8];
            let _ = getrandom::fill(&mut id);
            (StatusCode::INTERNAL_SERVER_ERROR, "application/xml", s3_proto::error::S3Error::new(s3_proto::error::Code::InternalError).to_xml(&hex::encode_upper(id)))
        }
        Surface::Api => (StatusCode::INTERNAL_SERVER_ERROR, "application/json", serde_json::json!({ "statusCode": "500", "code": "InternalError", "error": "Internal Server Error", "message": message }).to_string()),
        Surface::Control => (StatusCode::BAD_GATEWAY, "application/json", serde_json::json!({ "error": message }).to_string()),
    };
    let mut r = (status, body).into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_whose_owner_went_away_gets_the_s3_error_sdks_retry() {
        let r = outcome_unknown(Surface::S3);
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "application/xml");
    }

    #[test]
    fn requests_travel_with_their_own_path_and_host() {
        let req = Request::builder().method("PUT").uri("http://b.s3.example/a/../b%20c?uploads&x=1").header("content-length", "0").body(Body::empty()).unwrap();
        let mut hop = internal(Surface::S3, req).unwrap();
        assert_eq!(hop.uri(), "/internal/storage/s3");
        assert_eq!(hop.headers()[header::HOST], "b.s3.example");
        // What a forwarder may do to an empty body.
        hop.headers_mut().remove(header::CONTENT_LENGTH);
        let back = external(hop).unwrap();
        assert_eq!(back.uri(), "/a/../b%20c?uploads&x=1");
        assert_eq!(back.headers()[header::CONTENT_LENGTH], "0");
        assert!(!back.headers().contains_key(URI_HEADER) && !back.headers().contains_key(LENGTH_HEADER));
        assert!(external(Request::new(Body::empty())).is_err());
    }
}
