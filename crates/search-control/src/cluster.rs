//! roll search on a roll-cluster fleet (docs/search/architecture.md, "On the fleet"): every
//! cluster has one owner node at a time, the holder of the lease `search:cluster:<name>`, taken
//! from rolld's roll-cluster handle.
//!
//! - **Loading** ([`ClusterLeases`], search-server's [`Leases`]): a cluster is loaded only under a
//!   guard of its lease, kept for as long as it stays loaded, and unloaded when the guard's tenure
//!   ends (a handoff, a drain, the lease lost). Acknowledgements check the guard
//!   ([`Leases::validity`]). Unloading drops the guard and gives the idle lease up
//!   ([`Cluster::release_if_idle`]), so a sleeping cluster belongs to nobody.
//! - **Epochs** are search's own, from the ownership markers in object storage (search-store's
//!   `claim_cluster`): roll-cluster's go by the time once a lease row is deleted, which two nodes may see a
//!   second apart, so they're only sure to order the holders while the row is there.
//! - **Requests** for a cluster run on its owner ([`dispatch`]): here, or forwarded to the owner's
//!   `/internal/search/rest/…` ([`REST_FORWARDED`]) and served there as if they had come in on its
//!   own REST port. They hold the lease only through the cluster they have open ([`uses`]). The control plane's own requests to a cluster (a link's credential, which
//!   rolld's apps glue asks any node for) go the same way ([`to_owner`]).
//! - **Client addresses** (a cluster's IP allowlist, docs/search/architecture.md, "Client
//!   addresses and IP allowlists"): the node a client reached decides its address (the edge's,
//!   or [`serve_front`]'s) and a forward carries it signed (`x-roll-code-client`); the owner
//!   believes only that ([`origin_of`]). The internal route takes signed requests only, so a
//!   client can't come in there with an address of its choosing. The control plane's own
//!   forwards carry [`INTERNAL_CLIENT`] instead, which no address parses as.

use async_trait::async_trait;
use axum::extract::ConnectInfo;
use search_server::Origin;
use search_server::limits::FairScheduler;
use std::net::{IpAddr, SocketAddr};
use parking_lot::Mutex;
use roll_cluster::{Cluster, Guard, Route};
use search_server::lease::{Leases, Owner};
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Lease keys of clusters: `search:cluster:<name>` (a cluster's name is unique and immutable).
pub const KEY_PREFIX: &str = "search:cluster:";

/// The internal route REST requests other nodes forward come in on.
pub const REST_FORWARDED: &str = "/internal/search/rest";

/// The client a forward of the control plane's own request names (signed, like a client's
/// address): roll itself, which no IP allowlist filters. It isn't an address, so nothing a
/// listener decides can be it.
pub const INTERNAL_CLIENT: &str = "roll-search-control";

/// Where a leader's owner tells a follower cluster's owner that it shipped operations a
/// follower index of that cluster reads (cross-cluster replication; `?cluster=&leader_index=`):
/// internal, signed like every forward.
pub const FOLLOW_NOTIFY: &str = "/internal/search/ccr-notify";

pub fn key(name: &str) -> String {
    format!("{KEY_PREFIX}{name}")
}

/// How long a request or a wake waits for a cluster that's moving: a lease, two sweeps and a
/// margin.
pub fn ride_out(cluster: &Cluster) -> Duration {
    let c = cluster.config();
    c.lease_ttl + c.sweep_every * 2 + Duration::from_secs(1)
}

/// What to do with a cluster whose guard ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// Unload it in order, unless a request runs on it.
    InOrder,
    /// Tell what runs on it to end.
    End,
    /// Unload it at once, whatever runs; nothing more is acknowledged then.
    Now,
}

/// Does that with the cluster of this name; true once it is unloaded.
pub type Unload = Arc<dyn Fn(String, Move) -> futures::future::BoxFuture<'static, bool> + Send + Sync>;

/// How long a cluster that moves waits for the requests that run on it: they're left alone at first, then told to end, and at last it
/// goes without them. Nobody else gets at it meanwhile, on this node or another.
const LEFT_ALONE: Duration = Duration::from_secs(2);
const RUNS_ON: Duration = Duration::from_secs(5);

/// search-server's leases over roll-cluster: the guard of every loaded cluster.
pub struct ClusterLeases {
    cluster: Arc<Cluster>,
    held: Arc<Mutex<HashMap<String, Guard>>>,
    unload: std::sync::OnceLock<Unload>,
    me: Weak<ClusterLeases>,
}

impl ClusterLeases {
    pub fn new(cluster: Arc<Cluster>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self { cluster, held: Arc::default(), unload: std::sync::OnceLock::new(), me: me.clone() })
    }

    /// What unloads a cluster when its guard ends (the control plane sets it once).
    pub fn on_ending(&self, unload: Unload) {
        let _ = self.unload.set(unload);
    }

    pub fn cluster(&self) -> &Arc<Cluster> {
        &self.cluster
    }

    /// Unload `name` as soon as no request runs on it, once its guard starts ending. Until then the
    /// lease is still held and renewed ([`Guard::is_held`]), so what runs can finish and be
    /// acknowledged. After [`LEFT_ALONE`] it's told to end, after [`RUNS_ON`] the cluster is
    /// unloaded anyway.
    fn watch(&self, name: String, ending: impl std::future::Future<Output = ()> + Send + 'static) {
        let me = self.me.clone();
        tokio::spawn(async move {
            ending.await;
            let Some(me) = Weak::upgrade(&me) else { return };
            let Some(unload) = me.unload.get().cloned() else { return };
            let began = tokio::time::Instant::now();
            let deadline = began + RUNS_ON.min(me.cluster.config().handoff_timeout);
            while me.held.lock().contains_key(&name) {
                if unload(name.clone(), Move::InOrder).await {
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    tracing::warn!(cluster = name, "requests still run on a cluster that moves; it goes without them");
                    unload(name.clone(), Move::Now).await;
                    break;
                }
                if began.elapsed() >= LEFT_ALONE {
                    unload(name.clone(), Move::End).await;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
    }
}

#[async_trait]
impl Leases for ClusterLeases {
    async fn acquire(&self, name: &str, _node: &str, _ttl: Duration) -> anyhow::Result<Result<u64, Owner>> {
        let key = key(name);
        let deadline = tokio::time::Instant::now() + ride_out(&self.cluster);
        loop {
            let wait = match self.cluster.route_async(&key).await {
                Ok(Route::Local(g)) => {
                    let epoch = g.epoch().max(1) as u64;
                    let ending = g.ending();
                    self.held.lock().insert(name.to_string(), g);
                    self.watch(name.to_string(), ending);
                    return Ok(Ok(epoch));
                }
                Ok(Route::Forward(n)) => return Ok(Err(Owner { node: n.id, epoch: 0, remaining_ms: 0 })),
                Ok(Route::Unavailable { retry_after }) => retry_after,
                Err(e) => {
                    tracing::warn!(cluster = name, error = %e, "search: routing a cluster failed");
                    Duration::from_millis(500)
                }
            };
            if tokio::time::Instant::now() + wait >= deadline {
                anyhow::bail!("cluster [{name}] is moving between nodes; try again");
            }
            tokio::time::sleep(wait.clamp(Duration::from_millis(20), self.cluster.config().max_retry_wait)).await;
        }
    }

    async fn renew(&self, name: &str, _node: &str, _epoch: u64, _ttl: Duration) -> anyhow::Result<bool> {
        // (Also while it's being handed over: it's this node's until it's given back.)
        Ok(self.held.lock().get(name).is_some_and(Guard::is_held))
    }

    async fn release(&self, name: &str, _node: &str, _epoch: u64) -> anyhow::Result<()> {
        let guard = self.held.lock().remove(name);
        drop(guard);
        // An unloaded cluster belongs to nobody: the next request takes it where it's placed.
        // The request that unloaded it may still hold a guard; try again as it finishes (the
        // idle sweep gets it otherwise), unless the cluster was loaded again meanwhile.
        let (c, key, held, name) = (self.cluster.clone(), key(name), Arc::downgrade(&self.held), name.to_string());
        tokio::spawn(async move {
            for _ in 0..40 {
                let (c2, key2, held, name) = (c.clone(), key.clone(), held.clone(), name.clone());
                let gone = move || held.upgrade().is_none_or(|h| !h.lock().contains_key(&name));
                let released = tokio::task::spawn_blocking(move || c2.release_if_idle(&key2, Duration::ZERO, gone)).await.unwrap_or(false);
                if released || !c.owns(&key) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        Ok(())
    }

    async fn owner(&self, name: &str) -> anyhow::Result<Option<Owner>> {
        let (c, key) = (self.cluster.clone(), key(name));
        let rec = tokio::task::spawn_blocking(move || c.lease_record(&key)).await??;
        Ok(rec.map(|(node, epoch)| Owner { node, epoch: epoch.max(0) as u64, remaining_ms: 0 }))
    }

    fn store_epochs(&self) -> bool {
        true
    }

    fn validity(&self, name: &str) -> Option<search_server::lease::Validity> {
        let held = Arc::downgrade(&self.held);
        let name = name.to_string();
        Some(Arc::new(move || held.upgrade().is_some_and(|h| h.lock().get(&name).is_some_and(Guard::is_held))))
    }
}

/// A disk that fails a log this soon after its node started fails the next one too: ending wouldn't help.
const SETTLED: Duration = Duration::from_secs(30 * 60);
/// How far back the most nodes in service are looked for. Longer than a node is missing while it's
/// replaced; a release has one more than usual for a while, and that mustn't count for ever.
const LATELY: Duration = Duration::from_secs(15 * 60);

/// What [`ends`] needs of the nodes it's one of.
pub trait Fleet {
    /// How many are in service, this one included, as last seen.
    fn nodes(&self) -> usize;
    /// How long it takes until a node that leaves is seen to.
    fn seen_within(&self) -> Duration;
    /// Takes the turn to end, which one node has at a time.
    fn take_turn(&self) -> impl Future<Output = bool> + Send;
    fn give_turn_back(&self);
}

/// Resolves when a node whose search log failed should end, for another process to take its place: it
/// refuses every write meanwhile, and only another process opens the log anew. Never if its disk failed
/// it soon after the start; not while fewer nodes are in service than lately, nor for the only one; one
/// node at a time. Until then it says every minute what's wrong.
pub async fn ends(failed: impl Future<Output = search_store::wal::Failed>, fleet: impl Fleet) {
    let started = tokio::time::Instant::now();
    let mut failed = std::pin::pin!(failed);
    let mut seen = std::collections::VecDeque::new();
    let mut most = || {
        let now = tokio::time::Instant::now();
        seen.push_back((now, fleet.nodes()));
        while seen.front().is_some_and(|(at, _)| now.duration_since(*at) > LATELY) {
            seen.pop_front();
        }
        seen.iter().map(|(_, n)| *n).max().unwrap_or(0)
    };
    let failed = loop {
        most();
        // (A turn that came by itself, as leases do when their holder leaves, is somebody else's.)
        fleet.give_turn_back();
        tokio::select! {
            f = &mut failed => break f,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
    };
    let helps = failed.taken || started.elapsed() >= SETTLED;
    let mut told: Option<tokio::time::Instant> = None;
    loop {
        let all = |most: usize| most > 1 && fleet.nodes() == most;
        if helps && all(most()) && fleet.take_turn().await {
            // Whoever had it before may be leaving just now: that's seen by then. (Where the lease
            // belongs on another node it may be moved there meanwhile. Then it's tried again.)
            tokio::time::sleep(fleet.seen_within()).await;
            if all(most()) && fleet.take_turn().await {
                tracing::error!(error = %failed.why, "search can't write its log any more; this node hands over and ends");
                return;
            }
        }
        fleet.give_turn_back();
        if told.is_none_or(|at| at.elapsed() >= Duration::from_secs(60)) {
            told = Some(tokio::time::Instant::now());
            tracing::error!(error = %failed.why, helps, nodes = fleet.nodes(), of = most(), "search can't write its log any more; this node stays and refuses search's writes");
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

/// The nodes of a cluster, and the lease that is the turn.
pub struct Nodes(pub Arc<Cluster>);

impl Nodes {
    const TURN: &str = "search:ends";
}

impl Fleet for Nodes {
    fn nodes(&self) -> usize {
        self.0.nodes().len()
    }

    fn seen_within(&self) -> Duration {
        self.0.config().node_ttl + self.0.config().heartbeat * 2
    }

    async fn take_turn(&self) -> bool {
        let c = self.0.clone();
        tokio::task::spawn_blocking(move || c.acquire(Self::TURN)).await.is_ok_and(|r| matches!(r, Ok(Some(_))))
    }

    fn give_turn_back(&self) {
        self.0.retire(Self::TURN);
    }
}

/// Gives up the leases of clusters that aren't loaded and had no request for a while: API
/// calls about a sleeping cluster take its lease (they run on its owner) without loading it.
pub(crate) async fn release_idle(control: Weak<crate::Control>) {
    const IDLE: Duration = Duration::from_secs(30);
    loop {
        tokio::time::sleep(IDLE / 3).await;
        let Some(c) = control.upgrade() else { return };
        let Some(cluster) = c.cluster_leases().map(|l| l.cluster().clone()) else { return };
        for key in cluster.idle(IDLE) {
            let Some(name) = key.strip_prefix(KEY_PREFIX).map(str::to_string) else { continue };
            let (cl, node) = (cluster.clone(), c.node.clone());
            let _ = tokio::task::spawn_blocking(move || cl.release_if_idle(&key, IDLE, || !node.loaded().contains(&name))).await;
        }
    }
}

/// Runs a `/v1/search/clusters/{id}/…` call about cluster `name` on its owner (a cluster's
/// settings, credentials, indices and console reach it where it's loaded); here off a fleet. The
/// API resolves the cluster and checks the caller first (`crate::api`).
/// While the cluster moves the call waits for its next owner, as one on the REST port does.
pub(crate) async fn on_owner<F, Fut>(c: &crate::Control, name: &str, mut req: axum::extract::Request, run: F) -> axum::response::Response
where
    F: FnOnce(axum::extract::Request) -> Fut + Clone,
    Fut: std::future::Future<Output = axum::response::Response>,
{
    let Some(cluster) = c.cluster_leases().map(|l| l.cluster().clone()) else { return run(req).await };
    // The owner hears the address rolld's gate decided here (a trusted proxy's header, when the
    // operator names one), signed with the forward: its audit entries and the cluster's IP
    // allowlist go by it.
    // rolld's own call in process goes as roll's (`crate::audit::InProcess`).
    if req.extensions().get::<roll_cluster::Forwarded>().is_none() && req.extensions().get::<roll_cluster::ClientAddr>().is_none() {
        let client = match req.extensions().get::<roll_auth::ClientIp>() {
            Some(ip) => Some(ip.0.to_string()),
            None => req.extensions().get::<crate::audit::InProcess>().map(|_| INTERNAL_CLIENT.to_string()),
        };
        if let Some(client) = client {
            req.extensions_mut().insert(roll_cluster::ClientAddr(client));
        }
    }
    cluster
        .dispatch_waiting_with(&key(name), req, |req, guard| async move {
            let r = roll_cluster::ran(run(req).await);
            // (A node that stops stays in the cluster until the answer is sent: another may be passing it on.)
            guard.let_go().until_sent(r)
        })
        .await
}

/// The Elasticsearch REST API over axum, for a fleet node's REST port and the edge's
/// `<cluster>.search.<region>.<domain>`: each request runs on its cluster's owner. A request
/// that names no cluster (no credentials, a host outside the domain) is answered here, as the
/// node answers it (401, `GET /` without a cluster).
pub fn rest_router(control: Arc<crate::Control>) -> axum::Router {
    axum::Router::new().fallback(move |req: axum::extract::Request| {
        let c = control.clone();
        async move { rest(c, req).await }
    })
}

/// The internal API's part: REST requests other nodes forwarded here ([`REST_FORWARDED`]),
/// signed by a node of the cluster or refused (401): the client address a forward carries is
/// believed only because a node signed it.
/// rolld adds it after the API's gate, on purpose: what it nests has no route names, and those are the operator's alone at the gate.
pub fn internal_router(control: Arc<crate::Control>, cluster: Arc<Cluster>) -> axum::Router {
    let notified = control.clone();
    axum::Router::new()
        .route(
            FOLLOW_NOTIFY,
            axum::routing::post(move |q: axum::extract::Query<HashMap<String, String>>| async move {
                if let (Some(c), Some(i)) = (q.get("cluster"), q.get("leader_index")) {
                    notified.node.follow_notified(c, i);
                }
                axum::http::StatusCode::NO_CONTENT
            }),
        )
        .nest_service(REST_FORWARDED, rest_router(control))
        .layer(axum::middleware::from_fn_with_state(cluster, roll_cluster::require_signed))
}

/// Who a REST request comes from, for the cluster's IP allowlist: a forward's client, signed by
/// the node that took it (an address, or [`INTERNAL_CLIENT`]); else the address the listener
/// that took it decided (`ConnectInfo`: the edge's, or [`serve_front`]'s); else nobody anyone
/// vouches for.
pub fn origin_of(ext: &axum::http::Extensions) -> Origin {
    if let Some(f) = ext.get::<roll_cluster::Forwarded>() {
        return match f.client.as_deref() {
            Some(INTERNAL_CLIENT) => Origin::Internal,
            Some(c) => c.parse::<IpAddr>().map_or(Origin::Unknown, Origin::Client),
            None => Origin::Unknown,
        };
    }
    ext.get::<ConnectInfo<SocketAddr>>().map_or(Origin::Unknown, |c| Origin::Client(c.0.ip()))
}

/// The address [`FrontListener`] took a connection's requests from: the socket's peer, or the
/// PROXY header's source.
#[derive(Clone, Copy, Debug)]
struct Peer(SocketAddr);

/// A fleet node's REST port as an axum listener: each connection's PROXY header (when the
/// listener expects one) is read on a task of its own, so a slow one holds up nobody else.
struct FrontListener {
    local: SocketAddr,
    ready: tokio::sync::mpsc::Receiver<(tokio::net::TcpStream, Peer)>,
}

impl FrontListener {
    fn new(listener: tokio::net::TcpListener, proxy_protocol: bool) -> std::io::Result<FrontListener> {
        let local = listener.local_addr()?;
        let (tx, ready) = tokio::sync::mpsc::channel(256);
        tokio::spawn(async move {
            loop {
                let (mut sock, addr) = tokio::select! {
                    a = listener.accept() => match a {
                        Ok(a) => a,
                        Err(e) => {
                            tracing::warn!(error = %e, "accept failed");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        }
                    },
                    _ = tx.closed() => return,
                };
                let _ = sock.set_nodelay(true);
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Some(ip) = search_server::http::connection_peer(&mut sock, addr.ip(), proxy_protocol).await {
                        let _ = tx.send((sock, Peer(SocketAddr::new(ip, addr.port())))).await;
                    }
                });
            }
        });
        Ok(FrontListener { local, ready })
    }
}

impl axum::serve::Listener for FrontListener {
    type Io = tokio::net::TcpStream;
    type Addr = Peer;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(c) => c,
            // The accept task only ends once this listener is gone.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(Peer(self.local))
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, FrontListener>> for Peer {
    fn connect_info(stream: axum::serve::IncomingStream<'_, FrontListener>) -> Peer {
        *stream.remote_addr()
    }
}

/// Serves a fleet node's Elasticsearch REST port until `stop` resolves: [`rest_router`] with
/// each request's client address decided as the node's own listener decides it (the PROXY
/// header's source with `opts.proxy_protocol`, a trusted proxy's header per `opts.client`), so
/// a forward carries it to the cluster's owner.
pub async fn serve_front(listener: tokio::net::TcpListener, control: Arc<crate::Control>, opts: &search_server::ListenOptions, stop: impl std::future::Future<Output = ()> + Send + 'static) -> std::io::Result<()> {
    let client = opts.client.clone();
    let front = rest_router(control).layer(axum::middleware::from_fn(move |mut req: axum::extract::Request, next: axum::middleware::Next| {
        let client = client.clone();
        async move {
            match req.extensions().get::<ConnectInfo<Peer>>().map(|c| c.0.0) {
                Some(peer) => {
                    let ip = client.client(peer.ip(), req.headers());
                    req.extensions_mut().insert(ConnectInfo(SocketAddr::new(ip, peer.port())));
                }
                // Not from this listener: vouch for nobody.
                None => {
                    req.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
                }
            }
            req.extensions_mut().insert(roll_cluster::FromOutside);
            next.run(req).await
        }
    }));
    let listener = FrontListener::new(listener, opts.proxy_protocol)?;
    axum::serve(listener, front.into_make_service_with_connect_info::<Peer>()).with_graceful_shutdown(stop).await
}

/// A REST port's request: an OTLP gRPC call (HTTP/2, [`search_server::grpc`]) as the OTLP/HTTP
/// request it stands for, so it is forwarded to its cluster's owner and answered as that
/// request is; anything else as it came.
async fn rest(c: Arc<crate::Control>, req: axum::extract::Request) -> axum::response::Response {
    if search_server::grpc::is_call(&req) {
        let call = search_server::grpc::call(req, search_server::http::BODY_IDLE_TIMEOUT, |req| async move { Some(rest_http(c, req.map(axum::body::Body::new)).await) });
        return call.await.map(axum::body::Body::new);
    }
    rest_http(c, req).await
}

async fn rest_http(c: Arc<crate::Control>, req: axum::extract::Request) -> axum::response::Response {
    let node = c.node.clone();
    let fleet = c.cluster_leases().map(|l| l.cluster().clone());
    let name = fleet.as_ref().and_then(|_| search_server::auth::cluster_named(req.headers(), req.uri().path(), node.domain()));
    let (Some(cluster), Some(name)) = (fleet, name) else { return local(node, req).await };
    // Only a cluster has an owner. (The node that sent this one on has looked already.)
    if req.extensions().get::<roll_cluster::Forwarded>().is_none() && !cluster.owns(&key(&name)) {
        let store = c.store.clone();
        match c.names.find(&name, origin_of(req.extensions()), move |name| store.is_live(name)).await {
            Named::Cluster => {}
            Named::Nobody => return NOBODY.scope(name, local(node, req)).await,
            Named::Unsaid => return roll_cluster::unavailable(Duration::from_secs(1)),
        }
    }
    let original = req.uri().clone();
    let pq = original.path_and_query().map_or("/", |p| p.as_str());
    // A forward goes to the owner's internal route (roll-cluster forwards the `OriginalUri`).
    let Ok(forwarded) = format!("{REST_FORWARDED}{pq}").parse::<axum::http::Uri>() else { return local(node, req).await };
    let key = key(&name);
    // While a cluster moves (a drain, a takeover) nodes can briefly disagree on its owner: a
    // request whose body is small enough to keep is sent again for up to a lease, as a client
    // would; a larger one goes once.
    let (parts, body) = req.into_parts();
    let small = match parts.headers.get(axum::http::header::CONTENT_LENGTH) {
        Some(v) => v.to_str().ok().and_then(|v| v.parse::<usize>().ok()).is_some_and(|n| n <= REPLAY_BYTES),
        // No length and not chunked: no body.
        None => !parts.headers.contains_key(axum::http::header::TRANSFER_ENCODING),
    };
    let body = match small {
        true => match axum::body::to_bytes(body, REPLAY_BYTES).await {
            Ok(b) => Some(b),
            Err(_) => return axum::http::StatusCode::BAD_REQUEST.into_response(),
        },
        false => {
            let req = axum::http::Request::from_parts(parts, body);
            return send(&cluster, &key, req, forwarded, original, node).await;
        }
    };
    let deadline = tokio::time::Instant::now() + ride_out(&cluster);
    let mut wait = Duration::from_millis(20);
    loop {
        let req = axum::http::Request::from_parts(parts.clone(), axum::body::Body::from(body.clone().unwrap_or_default()));
        let r = send(&cluster, &key, req, forwarded.clone(), original.clone(), node.clone()).await;
        let moving = r.status() == axum::http::StatusCode::LOOP_DETECTED || r.headers().contains_key("x-roll-code-unavailable");
        if !moving || tokio::time::Instant::now() + wait >= deadline {
            return r;
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(cluster.config().max_retry_wait);
    }
}

/// Whose a name is that a request came with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Named {
    Cluster,
    Nobody,
    /// The catalog can't be asked just now.
    Unsaid,
}

/// The names of clusters that this node has asked the catalog about. A name nobody has isn't kept: it may be a cluster's by the next
/// request, made on another node. So each of those is asked about, a few at a time, by turns between the addresses they come from.
pub(crate) struct Names {
    /// Clusters', and until when one isn't asked about again. (One deleted meanwhile is refused by its owner.)
    known: Mutex<HashMap<String, Instant>>,
    asking: Arc<FairScheduler>,
}

impl Default for Names {
    fn default() -> Self {
        Names { known: Mutex::default(), asking: FairScheduler::new(Self::AT_ONCE) }
    }
}

impl Names {
    const KNOWN: Duration = Duration::from_secs(60);
    /// While one is asked about, or couldn't be, nobody else asks for so long.
    const AGAIN: Duration = Duration::from_secs(10);
    const MOST: usize = 10_000;
    const AT_ONCE: usize = 4;
    /// How many of one address may wait for their turn, and how long.
    const WAITING: usize = 256;
    const WAIT: Duration = Duration::from_secs(5);

    /// Whose `name` is, which a request from `from` came with. `is` asks the catalog.
    async fn find(self: &Arc<Self>, name: &str, from: Origin, is: impl FnOnce(&str) -> anyhow::Result<bool> + Send + 'static) -> Named {
        if !crate::control::valid_name(name) {
            return Named::Nobody;
        }
        let now = Instant::now();
        let last = self.known.lock().get_mut(name).map(|until| std::mem::replace(until, (*until).max(now + Self::AGAIN)));
        if let Some(until) = last {
            // Nobody waits for that, not even while the catalog can't be asked: it goes on as a cluster until the catalog says no.
            if until <= now {
                let (me, name) = (self.clone(), name.to_string());
                tokio::task::spawn_blocking(move || match is(&name) {
                    Ok(true) => me.is_known(&name),
                    Ok(false) => drop(me.known.lock().remove(&name)),
                    Err(e) => tracing::warn!(error = %e, "asking the catalog for a search cluster again failed"),
                });
            }
            return Named::Cluster;
        }
        // (An IPv6 host has the whole of its /64.)
        let from: Arc<str> = match from {
            Origin::Client(ip) => match search_server::allow::canonical(ip) {
                IpAddr::V6(v6) => IpAddr::from((u128::from(v6) >> 64 << 64).to_be_bytes()).to_string().into(),
                v4 => v4.to_string().into(),
            },
            Origin::Internal => "roll".into(),
            Origin::Unknown => "".into(),
        };
        if self.asking.waiting_of(&from) >= Self::WAITING {
            return Named::Unsaid;
        }
        let asked = tokio::time::timeout(Self::WAIT, async {
            let turn = self.asking.acquire(&from).await;
            // (Whoever was before it in the line may have asked for the same.)
            if self.known.lock().contains_key(name) {
                return Ok(true);
            }
            let (me, name) = (self.clone(), name.to_string());
            // (The question keeps its turn until it's answered, also when nobody waits for that any more.)
            let asked = tokio::task::spawn_blocking(move || {
                let _turn = turn;
                let is = is(&name)?;
                if is {
                    me.is_known(&name);
                }
                anyhow::Ok(is)
            });
            asked.await?
        });
        match asked.await {
            Ok(Ok(true)) => Named::Cluster,
            Ok(Ok(false)) => Named::Nobody,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "asking the catalog for a search cluster failed");
                Named::Unsaid
            }
            Err(_) => Named::Unsaid,
        }
    }

    fn is_known(&self, name: &str) {
        let (now, mut known) = (Instant::now(), self.known.lock());
        if known.len() >= Self::MOST && !known.contains_key(name) {
            known.retain(|_, until| *until > now);
            if known.len() >= Self::MOST {
                known.clear();
            }
        }
        known.insert(name.to_string(), now + Self::KNOWN);
    }
}

tokio::task_local! {
    /// The name that a request being answered here came with, which nobody has: the catalog needn't be asked again.
    static NOBODY: String;
}

/// Whether the catalog has just said, for the request being answered, that nobody has this name.
pub(crate) fn is_nobodys(name: &str) -> bool {
    NOBODY.try_with(|n| n == name).unwrap_or(false)
}

/// Bodies up to this size are kept so a request can be sent again while its cluster moves.
const REPLAY_BYTES: usize = 4 << 20;

/// The most of an owner's answer [`to_owner`] reads (Elasticsearch's `http.max_content_length`).
const ANSWER_BYTES: usize = 100 << 20;

/// Sends [`FOLLOW_NOTIFY`] for cluster `name` and leader index `index_uuid` to `name`'s owner
/// (nothing when this node is its owner, or nobody is: the caller tells a loaded cluster
/// itself, and a cluster asleep follows nothing).
pub(crate) async fn notify_owner(c: &crate::Control, name: &str, index_uuid: &str) {
    let Some(cluster) = c.cluster_leases().map(|l| l.cluster().clone()) else { return };
    let Ok(Route::Forward(owner)) = cluster.route_async(&key(name)).await else { return };
    let Ok(mut uri) = url::Url::parse(&format!("http://notify{FOLLOW_NOTIFY}")) else { return };
    uri.query_pairs_mut().append_pair("cluster", name).append_pair("leader_index", index_uuid);
    let uri = format!("{}?{}", uri.path(), uri.query().unwrap_or_default());
    let Ok(mut r) = axum::http::Request::builder().method("POST").uri(uri).extension(roll_cluster::Own).body(axum::body::Body::empty()) else { return };
    r.extensions_mut().insert(roll_cluster::ClientAddr(INTERNAL_CLIENT.into()));
    let _ = cluster.forward(&owner, r, 0).await;
}

/// Sends one of the control plane's own REST requests about cluster `name` to the cluster's owner
/// when that's another node of the fleet, as that node's REST front would take it (`None`: serve
/// it here, where it's owned or nobody's).
pub(crate) async fn to_owner(c: &crate::Control, name: &str, req: &search_es::EsRequest) -> Option<search_es::EsResponse> {
    let cluster = c.cluster_leases()?.cluster().clone();
    let Ok(Route::Forward(owner)) = cluster.route_async(&key(name)).await else { return None };
    let mut r = axum::http::Request::builder().method(req.method.as_str()).uri(format!("{REST_FORWARDED}{}", req.uri)).extension(roll_cluster::Door(REST_FORWARDED));
    for (k, v) in &req.headers {
        r = r.header(k, v);
    }
    let mut r = r.body(axum::body::Body::from(req.body.clone())).ok()?;
    // roll's own request: the owner admits it whatever the cluster's IP allowlist says.
    r.extensions_mut().insert(roll_cluster::ClientAddr(INTERNAL_CLIENT.into()));
    let resp = cluster.forward(&owner, r, 0).await;
    let status = resp.status().as_u16();
    let headers: Vec<(String, String)> = resp.headers().iter().filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string()))).collect();
    // A streamed answer stays one (server-sent events, as the owner sends them). If the link to
    // the owner breaks, the stream ends as a broken upstream does: with an error event.
    if headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.starts_with("text/event-stream")) {
        use futures::StreamExt;
        use search_es::xpack::inference::{TaskType, stream::error_event};
        let task = if req.uri.contains("/chat_completion/") { TaskType::ChatCompletion } else { TaskType::Completion };
        let pieces = futures::stream::unfold(Some(resp.into_body().into_data_stream()), move |body| async move {
            let mut body = body?;
            match body.next().await? {
                Ok(piece) => Some((piece, Some(body))),
                Err(e) => {
                    let e = search_es::EsError::java(500, "connection_closed_exception", format!("the stream from the cluster's owner node broke: {e}"));
                    Some((bytes::Bytes::from(error_event(task, &e)), None))
                }
            }
        });
        let stream = search_es::rest::Streamed::new(Box::pin(pieces));
        return Some(search_es::EsResponse { status, headers, body: bytes::Bytes::new(), head: false, stream: Some(stream) });
    }
    let body = axum::body::to_bytes(resp.into_body(), ANSWER_BYTES).await.unwrap_or_default();
    Some(search_es::EsResponse { status, headers, body, head: false, stream: None })
}

async fn send(cluster: &Cluster, key: &str, mut req: axum::extract::Request, forwarded: axum::http::Uri, original: axum::http::Uri, node: Arc<search_server::Node>) -> axum::response::Response {
    req.extensions_mut().insert(axum::extract::OriginalUri(forwarded.clone()));
    req.extensions_mut().insert(roll_cluster::Door(REST_FORWARDED));
    *req.uri_mut() = forwarded;
    cluster
        .dispatch(key, req, |mut req, guard| async move {
            *req.uri_mut() = original.clone();
            req.extensions_mut().insert(axum::extract::OriginalUri(original));
            // (Boxed: what runs here is a deep future already, and a debug build's stack is small.)
            uses(guard, Box::pin(local(node, req))).await
        })
        .await
}

/// A REST request lets go of the lease before it opens its cluster. What is loaded keeps the lease ([`ClusterLeases`]) until nothing runs on it
/// any more, and a write is confirmed only while that one holds. But whoever had yet to open the cluster when it was to move would keep the
/// lease from its next owner, and wait for that.
///
/// One that finds the cluster on another node did nothing, and is asked of that one. The node stays in the cluster until the answer is sent:
/// another may be passing it on.
async fn uses(guard: Guard, answer: impl std::future::Future<Output = axum::response::Response>) -> axum::response::Response {
    let stay = guard.let_go();
    let r = answer.await;
    if r.status() == axum::http::StatusCode::SERVICE_UNAVAILABLE && r.headers().contains_key(search_server::node::OWNER_HEADER) {
        return roll_cluster::unavailable(Duration::from_millis(50));
    }
    stay.until_sent(r)
}

/// Serves a request on this node, as its own REST port does.
async fn local(node: Arc<search_server::Node>, req: axum::extract::Request) -> axum::response::Response {
    let origin = origin_of(req.extensions());
    match search_server::http::serve_request(node, req, origin).await {
        Ok(r) => r.map(axum::body::Body::new),
        // The client went away or sent a body that can't be read: nobody to answer.
        Err(_) => axum::http::StatusCode::BAD_REQUEST.into_response(),
    }
}

use axum::response::IntoResponse;

#[cfg(test)]
mod tests {
    use super::*;

    /// Nodes in service, and who of them has the turn.
    #[derive(Default)]
    struct Few {
        nodes: std::sync::atomic::AtomicUsize,
        turn: Mutex<Option<usize>>,
    }

    struct One(Arc<Few>, usize);

    impl super::Fleet for One {
        fn nodes(&self) -> usize {
            self.0.nodes.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn seen_within(&self) -> Duration {
            Duration::from_secs(15)
        }
        async fn take_turn(&self) -> bool {
            *self.0.turn.lock().get_or_insert(self.1) == self.1
        }
        fn give_turn_back(&self) {
            self.0.turn.lock().take_if(|by| *by == self.1);
        }
    }

    const MIN: Duration = Duration::from_secs(60);

    /// Node `n` of `few`, whose log fails after `t`.
    fn node(few: &Arc<Few>, n: usize, t: Duration, taken: bool) -> tokio::task::JoinHandle<()> {
        let one = One(few.clone(), n);
        tokio::spawn(super::ends(
            async move {
                tokio::time::sleep(t).await;
                search_store::wal::Failed { why: "it's broken".into(), taken }
            },
            one,
        ))
    }

    /// A node with a failed log ends if that can help: not when its disk failed right after its start, when
    /// another node is missing, or when it's the only one.
    #[tokio::test(start_paused = true)]
    async fn a_node_with_a_failed_log_ends_when_it_may() {
        use std::sync::atomic::Ordering::SeqCst;
        let few = Arc::new(Few::default());
        few.nodes.store(3, SeqCst);
        // Right after its start: the disk, never; a number that was taken, at once.
        let (disk, taken) = (node(&few, 0, MIN * 5, false), node(&few, 1, MIN * 5, true));
        tokio::time::sleep(MIN * 7).await;
        assert!(taken.is_finished());
        few.turn.lock().take();
        tokio::time::sleep(MIN * 600).await;
        assert!(!disk.is_finished());
        disk.abort();
        // A release: one more for a while, hours before the log fails.
        let after = node(&few, 2, MIN * 300, false);
        tokio::time::sleep(MIN * 100).await;
        few.nodes.store(4, SeqCst);
        tokio::time::sleep(MIN * 5).await;
        few.nodes.store(3, SeqCst);
        tokio::time::sleep(MIN * 197).await;
        assert!(after.is_finished(), "the release is long over");
        few.turn.lock().take();
        // While another one is missing it waits, and ends when that's back.
        let waits = node(&few, 3, MIN * 60, false);
        tokio::time::sleep(MIN * 58).await;
        few.nodes.store(2, SeqCst);
        tokio::time::sleep(MIN * 10).await;
        assert!(!waits.is_finished());
        few.nodes.store(3, SeqCst);
        tokio::time::sleep(MIN * 2).await;
        assert!(waits.is_finished());
        few.turn.lock().take();
        few.nodes.store(1, SeqCst);
        let only = node(&few, 4, MIN * 60, false);
        tokio::time::sleep(MIN * 600).await;
        assert!(!only.is_finished(), "nobody would be left");
    }

    /// Logs that fail at the same moment: one node ends, the next one once that is replaced, and so on.
    /// The turn goes to whoever is left when a node leaves, as leases do, and blocks nobody.
    #[tokio::test(start_paused = true)]
    async fn nodes_with_failed_logs_end_one_after_the_other() {
        use std::sync::atomic::Ordering::SeqCst;
        let few = Arc::new(Few::default());
        few.nodes.store(3, SeqCst);
        // (The last one's log is fine.)
        let mut left = vec![node(&few, 0, MIN * 60, false), node(&few, 1, MIN * 60, false), node(&few, 2, MIN * 60, false)];
        let fine = node(&few, 9, MIN * 10_000, false);
        tokio::time::sleep(MIN * 60).await;
        while !left.is_empty() {
            // The one that ends lets go of its leases at once, and is seen to leave up to ten seconds later.
            let gone = loop {
                if let Some(i) = left.iter().position(|n| n.is_finished()) {
                    break i;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            };
            left.remove(gone);
            few.turn.lock().take();
            let before = left.len();
            tokio::time::sleep(Duration::from_secs(10)).await;
            few.nodes.store(2, SeqCst);
            few.turn.lock().get_or_insert(9);
            tokio::time::sleep(MIN * 3).await;
            assert_eq!(left.iter().filter(|n| !n.is_finished()).count(), before, "nobody ends while one is away");
            few.nodes.store(3, SeqCst);
        }
        assert!(!fine.is_finished());
    }

    /// A cluster that a node knows is never waited for, also while the catalog doesn't answer, and it's forgotten once that says so.
    /// Whoever else asks waits only for so long, and few questions are asked at a time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_known_cluster_waits_for_no_catalog() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let (names, from) = (Arc::new(Names::default()), Origin::Client("203.0.113.7".parse().unwrap()));
        let (asked, hangs) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(true)));
        let nobody = || {
            let (asked, hangs) = (asked.clone(), hangs.clone());
            move |_: &str| {
                asked.fetch_add(1, Ordering::SeqCst);
                while hangs.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(false)
            }
        };
        names.known.lock().insert("shop".into(), Instant::now());
        let all = futures::future::join_all((0..100).map(|_| names.find("shop", from, nobody())));
        assert!(tokio::time::timeout(Duration::from_secs(4), all).await.expect("nobody waits").iter().all(|n| *n == Named::Cluster));
        // Eight ask for a name nobody has: four places, and they give up in time.
        let others = futures::future::join_all((0..8).map(|_| names.find("made-up", from, nobody()))).await;
        assert!(others.iter().all(|n| *n == Named::Unsaid), "{others:?}");
        assert_eq!(asked.load(Ordering::SeqCst), 1 + Names::AT_ONCE);
        hangs.store(false, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(10);
        while names.known.lock().contains_key("shop") {
            assert!(Instant::now() < until, "it's still known");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(names.find("shop", from, nobody()).await, Named::Nobody);
        assert_eq!(names.find("no\0name", from, |_| panic!("its shape says it")).await, Named::Nobody);
        // The first answer serves all who wait for the same.
        let before = asked.load(Ordering::SeqCst);
        let is = || {
            let asked = asked.clone();
            move |_: &str| {
                asked.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(50));
                Ok(true)
            }
        };
        let all = futures::future::join_all((0..100).map(|_| names.find("shop", from, is()))).await;
        assert!(all.iter().all(|n| *n == Named::Cluster));
        assert!(asked.load(Ordering::SeqCst) - before <= Names::AT_ONCE);
    }
}
