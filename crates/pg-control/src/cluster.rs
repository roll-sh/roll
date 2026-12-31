//! roll postgres on many nodes (docs/code/cluster.md for the lease semantics): a project runs on
//! one node at a time, the holder of the lease `pg:project:<id>`, and any node takes any request
//! or connection and gets it there.
//!
//! - **A project, not an endpoint**, is what's owned: a branch, a reset and a restore touch two
//!   computes and their data, which this process's own locks keep apart.
//! - **HTTP**: `/v1/projects/{id}/…` and `/v1/endpoints/{id}/…` run on the owner ([`route`]).
//! - **Connections** reaching another node are spliced to the owner's proxy over roll-edge's
//!   signed hop (product `pg`; [`crate::control::ProxyRouter`]). A node may remember for a moment an
//!   owner that isn't it any more: that one says so, and the first asks again ([`pg_proxy::passed`]).
//! - **SQL other products run in process** (roll secrets' links, search connectors) goes to the
//!   owner too ([`internal_router`]).
//! - **Computes** ([`crate::engine`]) hold a guard of their project's lease while they run
//!   ([`Control::reside`]): a handoff stops them first, whole, and a lease that's lost ends them
//!   at once. Storage fences what leases can't (`pg_remote`: opening a branch's data refuses
//!   whoever had it before).
//! - A project whose node died is taken by the node it belongs on now ([`Control::adopt_strays`]),
//!   so what ran there isn't shown, or metered, as running.
//!
//! Only on the engine: PostgreSQL in Docker keeps its data on its node's disk.

use crate::control::{Bound, Control, ControlError, QueryOutput, Result, SqlAs};
use crate::store::{Endpoint, EndpointState};
use anyhow::Context;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header::CONTENT_TYPE};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use futures::future::BoxFuture;
use pg_proxy::passed::{Said, said};
use pg_proxy::{By, Io, Located};
use roll_cluster::{Attached, Cluster, Forwarded, Guard, Ownership, Route};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tracing::warn;

/// Lease keys of projects: `pg:project:<id>`.
pub const KEY_PREFIX: &str = "pg:project:";
/// The splice hop's product name.
pub const PRODUCT: &str = "pg";

pub fn key(project_id: &str) -> String {
    format!("{KEY_PREFIX}{project_id}")
}

/// What a spliced connection tells the owner.
#[derive(Clone, Debug)]
pub struct HopTo {
    /// The owner's internal URL.
    pub node: String,
    /// The endpoint as the connection names it; empty for a cancel request.
    pub host: String,
    pub client: SocketAddr,
}

/// A hop to another node's proxy.
pub struct Reached {
    pub io: Box<dyn Io>,
    /// That node says whether it's the owner ([`pg_proxy::passed`]). One from before that doesn't.
    pub says: bool,
}

/// Opens a signed hop to another node's proxy (roll-edge's splice in rolld).
pub type Connector = Arc<dyn Fn(HopTo) -> BoxFuture<'static, std::io::Result<Reached>> + Send + Sync>;

/// How long a connection from a node that doesn't hear whether this is the owner waits for this to be it.
const DISAGREE: Duration = Duration::from_secs(3);

/// What became of a start that was passed on.
enum PassedOn {
    Taken(Attached<Box<dyn Io>>),
    /// The node isn't the owner.
    NotThere,
    /// The node can't be reached, or was gone before it said anything for the client.
    Lost(std::io::Error),
}

/// This node's part in a cluster ([`Control::join`]); nothing on a node alone.
#[derive(Default)]
pub(crate) struct Fleet {
    joined: OnceLock<(Arc<Cluster>, Connector)>,
    /// The computes running here, by project, each project with a task holding its guard.
    residents: Mutex<HashMap<String, HashSet<String>>>,
}

/// SQL for a project's owner ([`Control::query_on_owner`]).
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Sql {
    pub endpoint: String,
    pub first: Option<String>,
    pub sql: String,
    #[serde(rename = "as")]
    pub as_: SqlAs,
    pub app: String,
    pub db: String,
    pub bound: Option<Bound>,
}

const SQL: &str = "/internal/postgres/sql";
/// The most an owner's answer to it takes.
const MAX_ANSWER: usize = 64 << 20;

/// What other nodes of the cluster ask this one: only a request one of them signed.
pub fn internal_router(control: Arc<Control>) -> axum::Router {
    let Some(cluster) = control.cluster().cloned() else { return axum::Router::new() };
    async fn sql(State(c): State<Arc<Control>>, from: Option<Extension<Forwarded>>, Json(q): Json<Sql>) -> Response {
        match from {
            Some(_) => c.answer(q).await,
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }
    axum::Router::new()
        .route(SQL, axum::routing::post(sql))
        .layer(axum::middleware::from_fn_with_state(cluster, roll_cluster::accept_forwarded))
        .with_state(control)
}

/// How long a project's lease stays with its node after its last use.
const IDLE_RELEASE: Duration = Duration::from_secs(120);

fn somewhere(peer: Option<SocketAddr>) -> SocketAddr {
    peer.unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)))
}

impl Control {
    /// Take part in a cluster: projects run on their owners from now on. Call once, before
    /// serving.
    pub fn join(self: &Arc<Self>, cluster: Arc<Cluster>, connect: Connector) -> anyhow::Result<()> {
        anyhow::ensure!(self.driver.engine().is_some(), "roll postgres in a cluster needs roll's engine (PostgreSQL in Docker keeps its data on one node)");
        if self.fleet.joined.set((cluster.clone(), connect)).is_err() {
            return Ok(());
        }
        tokio::spawn(follow_ownership(Arc::downgrade(self), cluster.subscribe_ownership()));
        tokio::spawn(release_idle(Arc::downgrade(self)));
        tracing::info!(node = cluster.node_id(), backend = cluster.backend_name(), "roll postgres: projects run on their owners");
        Ok(())
    }

    /// The cluster this node runs projects with (none on a node alone).
    pub fn cluster(&self) -> Option<&Arc<Cluster>> {
        self.fleet.joined.get().map(|(c, _)| c)
    }

    /// Whether project `id` runs on this node now.
    pub(crate) fn runs(&self, project_id: &str) -> bool {
        self.cluster().is_none_or(|c| c.owns(&key(project_id)))
    }

    /// Hold project `id` for work on this node, taking it if nobody has it.
    pub(crate) async fn hold(&self, project_id: &str) -> Result<Option<Guard>> {
        let Some(c) = self.cluster() else { return Ok(None) };
        match c.lease(&key(project_id)).await {
            Ok(Some(g)) => Ok(Some(g)),
            Ok(None) => Err(ControlError::Elsewhere(format!("project {project_id} is on another node, or moving; try again"))),
            Err(e) => Err(ControlError::Internal(anyhow::anyhow!("taking project {project_id}: {e}"))),
        }
    }

    /// An id for a new project that belongs on this node, so it needn't move after its first start.
    pub(crate) fn new_project_id(&self) -> String {
        let new = || crate::ids::new_id("prj");
        let Some(c) = self.cluster() else { return new() };
        (0..256).map(|_| new()).find(|id| c.preferred(&key(id)).is_some_and(|n| n.id == c.node_id())).unwrap_or_else(new)
    }

    /// `endpoint` of `project` runs here from now on, while `guard`'s tenure lasts.
    pub(crate) fn reside(self: &Arc<Self>, project_id: &str, endpoint_id: &str, guard: Guard) {
        let mut all = self.fleet.residents.lock().unwrap();
        let known = all.contains_key(project_id);
        all.entry(project_id.to_string()).or_default().insert(endpoint_id.to_string());
        if !known {
            tokio::spawn(stay(self.clone(), project_id.to_string(), guard));
        }
    }

    /// The endpoints whose computes are this node's to look after.
    pub(crate) fn local_endpoints(&self) -> anyhow::Result<Vec<Endpoint>> {
        let Some(c) = self.cluster() else { return self.store.all_endpoints() };
        let mut out = Vec::new();
        for (k, _) in c.owned() {
            if let Some(id) = k.strip_prefix(KEY_PREFIX) {
                out.extend(self.store.endpoints(id)?);
            }
        }
        Ok(out)
    }

    /// Take the projects that show a running compute while no node has them (theirs died) and
    /// that belong here now: taking one settles it ([`follow_ownership`]).
    pub async fn adopt_strays(&self) -> anyhow::Result<()> {
        let Some(c) = self.cluster() else { return Ok(()) };
        let busy: HashSet<String> = self.store.busy_endpoints()?.into_iter().map(|e| e.project_id).collect();
        for id in busy {
            let k = key(&id);
            if !c.owns(&k) && c.preferred(&k).is_some_and(|n| n.id == c.node_id()) {
                c.lease(&k).await?;
            }
        }
        Ok(())
    }

    /// SQL another product of this node runs in process ([`Control::query_tagged`] and the like),
    /// on a project that isn't here: on its owner, over the internal API.
    pub(crate) async fn query_on_owner(self: &Arc<Self>, project_id: &str, q: Sql) -> Result<QueryOutput> {
        let cluster = self.cluster().cloned().context("no cluster")?;
        let body = serde_json::to_vec(&q).map_err(anyhow::Error::from)?;
        let req = Request::post(SQL).header(CONTENT_TYPE, "application/json").body(Body::from(body)).map_err(anyhow::Error::from)?;
        let here = self.clone();
        let resp = cluster.dispatch_waiting(&key(project_id), req, move |_| here.answer(q)).await;
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), MAX_ANSWER).await.context("reading the owner's answer")?;
        if status.is_success() {
            return Ok(serde_json::from_slice(&body).context("the owner's answer")?);
        }
        let said = serde_json::from_slice::<serde_json::Value>(&body).ok().and_then(|v| Some(v.get("error")?.as_str()?.to_string()));
        let said = said.unwrap_or_else(|| String::from_utf8_lossy(&body).into_owned());
        Err(match status {
            StatusCode::NOT_FOUND => ControlError::NotFound(said.trim_end_matches(" not found").into()),
            StatusCode::BAD_REQUEST => ControlError::Invalid(said),
            StatusCode::CONFLICT => ControlError::Conflict(said),
            StatusCode::FORBIDDEN => ControlError::Forbidden(said),
            StatusCode::SERVICE_UNAVAILABLE => ControlError::Elsewhere(said),
            _ => ControlError::Internal(anyhow::anyhow!("{status}: {said}")),
        })
    }

    /// (Boxed: SQL as a branch's own role makes the role first, with SQL.)
    fn answer(self: Arc<Self>, q: Sql) -> BoxFuture<'static, Response> {
        Box::pin(async move {
            match self.query_here(&q.endpoint, q.first.as_deref(), &q.sql, q.as_, &q.app, &q.db, q.bound).await {
                Ok(out) => Json(out).into_response(),
                Err(e) => e.into_response(),
            }
        })
    }

    /// Whether this node does the cluster's one-off work `name` (always, on its own).
    pub(crate) async fn singleton(&self, name: &str) -> bool {
        let Some(c) = self.cluster().cloned() else { return true };
        let name = name.to_string();
        tokio::task::spawn_blocking(move || c.singleton(&name)).await.unwrap_or(false)
    }

    /// The project was deleted: its lease goes once this request is done.
    pub(crate) fn retire(&self, project_id: &str) {
        if let Some(c) = self.cluster() {
            c.retire(&key(project_id));
        }
    }

    /// Endpoints of `project` shown as running that don't run here, now that it's here: they
    /// ended with the node that had it.
    async fn settle(&self, project_id: &str) -> Result<()> {
        for ep in self.store.endpoints(project_id)?.into_iter().filter(|e| e.state != EndpointState::Suspended) {
            self.settle_one(&ep.id).await?;
        }
        Ok(())
    }

    /// For the proxy: the node `endpoint` is served by. For a client all of it takes no longer than a move may
    /// ([`Cluster::ride_out`]), but for the time that the owner's compute takes to start.
    pub(crate) async fn locate(&self, endpoint: &str, host: &str, peer: Option<SocketAddr>, by: By, start: &[u8]) -> Located {
        let Some((cluster, connect)) = self.fleet.joined.get() else { return Located::Here };
        let project = match self.store.endpoint(endpoint) {
            Ok(Some(e)) => e.project_id,
            // (Waking it says that it doesn't exist.)
            Ok(None) => return Located::Here,
            Err(e) => {
                warn!(endpoint, error = %e, "looking up an endpoint failed");
                return Located::Unavailable("roll can't look the endpoint up right now; try again".into());
            }
        };
        let key = key(&project);
        if by != By::Client {
            // (Another node takes this one for the owner: what it remembers may be older than that.)
            cluster.forget_now(&key);
        }
        let deadline = tokio::time::Instant::now() + if by == By::Node { DISAGREE } else { cluster.ride_out() };
        let mut refused = 0;
        loop {
            let wait = match cluster.route_async(&key).await {
                Ok(Route::Local(_)) => return Located::Here,
                _ if by == By::Asking => return Located::NotHere,
                // Sent here, and it moved on meanwhile (or the two nodes disagree for a moment).
                Ok(Route::Forward(_)) if by == By::Node => {
                    cluster.forget_now(&key);
                    Duration::from_millis(50)
                }
                Ok(Route::Forward(n)) => {
                    let to = HopTo { node: n.url.clone(), host: host.to_string(), client: somewhere(peer) };
                    match pass_on(cluster, connect(to).await, &n.url, start, deadline).await {
                        PassedOn::Taken(io) => return Located::Elsewhere(Box::new(io)),
                        PassedOn::NotThere => {
                            tracing::debug!(endpoint, node = n.url, "an endpoint's node isn't its owner any more");
                            cluster.forget_now(&key);
                            refused += 1;
                            Duration::from_millis(50 * refused.min(4))
                        }
                        PassedOn::Lost(e) => {
                            tracing::debug!(endpoint, node = n.url, error = %e, "reaching an endpoint's node failed");
                            cluster.forget(&key);
                            Duration::from_millis(200)
                        }
                    }
                }
                Ok(Route::Unavailable { retry_after }) => retry_after,
                Err(e) => {
                    warn!(endpoint, error = %e, "routing an endpoint failed");
                    Duration::from_secs(1)
                }
            };
            if tokio::time::Instant::now() + wait >= deadline {
                return Located::Unavailable(format!("endpoint {endpoint} is moving between nodes; try again"));
            }
            tokio::time::sleep(wait.min(cluster.config().max_retry_wait).max(Duration::from_millis(20))).await;
        }
    }

    /// For the proxy: a stream to each other node's.
    pub(crate) async fn others(&self) -> Vec<Box<dyn Io>> {
        let Some((cluster, connect)) = self.fleet.joined.get() else { return Vec::new() };
        let others = cluster.nodes().into_iter().filter(|n| n.id != cluster.node_id());
        let opened = others.map(|n| connect(HopTo { node: n.url, host: String::new(), client: somewhere(None) }));
        futures::future::join_all(opened).await.into_iter().flatten().map(|r| r.io).collect()
    }
}

/// Hand `start` to the node that was `reached`, and hear whether it takes it. Whatever this returns but `Taken`, nothing of the client's
/// went to a compute.
async fn pass_on(cluster: &Cluster, reached: std::io::Result<Reached>, node: &str, start: &[u8], deadline: tokio::time::Instant) -> PassedOn {
    let r = match reached {
        Ok(r) => r,
        Err(e) => return PassedOn::Lost(e),
    };
    let mut io = cluster.attach(node, r.io);
    let taken = async {
        pg_proxy::protocol::write_all(&mut io, start).await?;
        if r.says { said(&mut io).await } else { Ok(Said::Goes) }
    };
    let mut says = tokio::time::timeout_at(deadline, taken).await.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()));
    if let Ok(Said::Here) = says {
        // (Its compute starts, for as long as that takes.)
        says = said(&mut io).await;
    }
    match says {
        Ok(Said::Goes) => PassedOn::Taken(io),
        Ok(Said::NotHere | Said::Here) => PassedOn::NotThere,
        Err(e) => PassedOn::Lost(e),
    }
}

/// Hold a project's guard while its computes run here; when its tenure ends, end them first.
async fn stay(control: Arc<Control>, project: String, guard: Guard) {
    loop {
        let ending = tokio::select! {
            _ = guard.ending() => true,
            _ = tokio::time::sleep(Duration::from_secs(5)) => false,
        };
        let Some(engine) = control.driver.engine() else { return };
        if ending {
            let ids: Vec<String> = control.fleet.residents.lock().unwrap().get(&project).into_iter().flatten().cloned().collect();
            for id in ids {
                // Handed off, it stops whole and says so. Lost, it's another node's already: what
                // the catalog says of it isn't this node's to change.
                if !control.runs(&project) {
                    engine.abandon(&id, "its project moved to another node");
                } else if let Err(e) = control.suspend(&id).await {
                    warn!(endpoint = %id, error = %e, "stopping a compute for its project's move failed");
                }
                let _ = engine.stop(&id).await;
            }
        }
        let mut all = control.fleet.residents.lock().unwrap();
        let running = all.get_mut(&project).map_or(0, |ids| {
            ids.retain(|id| engine.ports(id).is_some());
            ids.len()
        });
        if running == 0 {
            all.remove(&project);
            return;
        }
    }
}

async fn follow_ownership(control: Weak<Control>, mut rx: tokio::sync::mpsc::UnboundedReceiver<Ownership>) {
    while let Some(ev) = rx.recv().await {
        let Some(c) = control.upgrade() else { return };
        if let Ownership::Acquired { key, .. } = ev
            && let Some(id) = key.strip_prefix(KEY_PREFIX).map(str::to_string)
        {
            tokio::spawn(async move {
                if let Err(e) = c.settle(&id).await {
                    warn!(project = id, error = %e, "settling a project that moved here failed");
                }
            });
        }
    }
}

/// Give up the leases of projects with nothing running here, so the lease table stays the size of
/// what's in use. The next connection takes the lease again.
async fn release_idle(control: Weak<Control>) {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let Some(c) = control.upgrade() else { return };
        let Some(cluster) = c.cluster().cloned() else { return };
        for key in cluster.idle(IDLE_RELEASE).into_iter().filter(|k| k.starts_with(KEY_PREFIX)) {
            let (cl, me) = (cluster.clone(), c.clone());
            let _ = tokio::task::spawn_blocking(move || {
                let id = key[KEY_PREFIX.len()..].to_string();
                cl.release_if_idle(&key, IDLE_RELEASE, || !me.fleet.residents.lock().unwrap().contains_key(&id))
            })
            .await;
        }
    }
}

/// Middleware on roll postgres' API (in a cluster): what's about one project runs on its owner.
/// The list, creating and prices run where they arrive, as does one that doesn't exist (its 404).
pub async fn route(State(control): State<Arc<Control>>, req: Request, next: Next) -> Response {
    let Some(cluster) = control.cluster().cloned() else { return next.run(req).await };
    let path = req.uri().path();
    let named = |prefix: &str| path.strip_prefix(prefix).and_then(|r| r.split('/').next()).filter(|id| !id.is_empty());
    let project = match (named("/v1/projects/"), named("/v1/endpoints/")) {
        (Some(id), _) => control.store.project(id).map(|p| p.map(|p| p.id)),
        (_, Some(id)) => control.store.endpoint(id).map(|e| e.map(|e| e.project_id)),
        _ => return next.run(req).await,
    };
    match project {
        Ok(Some(id)) => cluster.dispatch_waiting(&key(&id), req, move |req| next.run(req)).await,
        // (It says so itself, here.)
        _ => next.run(req).await,
    }
}
