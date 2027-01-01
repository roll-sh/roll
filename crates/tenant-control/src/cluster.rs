//! Where a database is served in a cluster (docs/code/cluster.md): by the holder of its lease,
//! `<product>:db:<id>`. Any node takes a request and [`run_on_owner`] gets it there. Storage, not
//! the lease, keeps two nodes from both committing (docs/databases/README.md, 6).

use crate::{Control, Product};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use roll_cluster::{Cluster, Keep, Ownership, Route};
use std::future::Future;
use std::sync::Weak;
use std::time::{Duration, Instant};

/// A request with a body up to this is kept, to be sent again, if the node has room for it ([`Cluster::keep`]).
pub const KEPT: usize = 4 << 20;

/// The key of a database's lease.
pub fn lease_key(product: Product, id: &str) -> String {
    format!("{}:db:{id}", product.name)
}

/// Run `req` on the owner of database `id`: here with `local`, or on the node that has its lease.
/// While the database moves, and while two nodes don't agree yet on whose it is (one just came or
/// went), nothing of the request ran, and it's tried again for as long as a dead node's lease lasts.
pub async fn run_on_owner<F, Fut>(control: &Control, id: &str, req: Request, local: F) -> Response
where
    F: FnOnce(Request) -> Fut + Clone,
    Fut: Future<Output = Response>,
{
    let Some(cluster) = control.cluster().cloned() else { return local(req).await };
    let key = lease_key(control.product(), id);
    // From another node: that one tries again.
    if roll_cluster::hops(&req) > 0 {
        return send(&cluster, &key, req, local).await;
    }
    let deadline = Instant::now() + cluster.config().lease_ttl + cluster.config().lease_margin;
    let (parts, body) = req.into_parts();
    let body = match crate::api::in_time(cluster.keep(body, KEPT)).await {
        Ok(Ok(b)) => b,
        Err(late) => return late.into_response(),
        Ok(Err(e)) => return crate::Error::Invalid(format!("reading the request's body: {e}")).into_response(),
    };
    let resp = match body {
        Keep::Whole(kept) => loop {
            let resp = send(&cluster, &key, kept.request(&parts), local.clone()).await;
            if !nothing_ran(&resp) || Instant::now() >= deadline {
                break resp;
            }
            cluster.forget(&key);
            tokio::time::sleep(Duration::from_millis(50)).await;
        },
        // Sent once: wait first until there is an owner.
        Keep::Once(body) => {
            while let Ok(Route::Unavailable { retry_after }) = cluster.route_async(&key).await
                && Instant::now() < deadline
            {
                tokio::time::sleep(retry_after.min(Duration::from_millis(200))).await;
            }
            send(&cluster, &key, Request::from_parts(parts, body), local).await
        }
    };
    // The cluster's answers are for nodes; a client gets the contract's.
    if resp.headers().contains_key(roll_cluster::FORWARD_FAILED) {
        return crate::Error::Uncertain("the node that has the database didn't answer to the end: what was asked for may have been done or not, so look before you send it again".into()).into_response();
    }
    if nothing_ran(&resp) {
        return crate::Error::Busy("the database is moving to another node; try again in a second".into()).into_response();
    }
    resp
}

async fn send<F, Fut>(cluster: &Cluster, key: &str, req: Request, local: F) -> Response
where
    F: FnOnce(Request) -> Fut,
    Fut: Future<Output = Response>,
{
    let run = |req: Request, guard: roll_cluster::Guard| async move {
        // (A WebSocket is asked for with GET too, and its connection is with whoever answered it.)
        let only_reads = req.method() == axum::http::Method::GET && !roll_cluster::is_upgrade(req.headers());
        let r = local(req).await;
        // (Said as the cluster's layer says it of itself, which the node that the client came by hears too.)
        if r.extensions().get::<crate::error::NothingDone>().is_some() {
            return roll_cluster::unavailable(Duration::from_millis(50));
        }
        // Another owner may have opened the database before what ran here was stored, and not know
        // of it. What was told a client must be there for the next one (tenant-log, `Tenant`). By
        // tenure: the lease may be this node's again after someone else had it, even with the same epoch.
        let ours = cluster.tenure(key) == Some(guard.tenure());
        drop(guard);
        if !ours && (only_reads || r.extensions().get::<crate::error::ChangedNothing>().is_some()) {
            return roll_cluster::unavailable(Duration::from_millis(50));
        }
        if ours { r } else { crate::Error::Uncertain("the database moved to another node while this ran, so what it did may be stored or not: look before you send it again".into()).into_response() }
    };
    cluster.dispatch(key, req, run).await
}

/// Whether `r` says that no owner took the request, or that the one who did did nothing of it.
fn nothing_ran(r: &Response) -> bool {
    r.status() == StatusCode::LOOP_DETECTED || r.headers().contains_key("x-roll-code-unavailable")
}

/// What leases say about databases. One whose lease went to another node is closed here: that node
/// fences this one's writes whether this happened in time or not. One whose lease came from a node
/// that died is opened and let go, unless a request does it first: until then the dead node's log
/// keeps every segment that has something of it. A few at a time, and only those it held.
pub(crate) async fn follow_leases(control: Weak<Control>, mut events: tokio::sync::mpsc::UnboundedReceiver<Ownership>) {
    let (inherited, mut waiting) = tokio::sync::mpsc::unbounded_channel::<String>();
    let c = control.clone();
    tokio::spawn(async move {
        while let Some(id) = waiting.recv().await {
            let Some(control) = c.upgrade() else { return };
            let ours = control.cluster().is_some_and(|c| c.owns(&lease_key(control.product(), &id)));
            if !ours || control.engine().is_open(&id) {
                continue;
            }
            let Ok(Some(d)) = control.catalog.find(&id) else { continue };
            if d.deleted_ms.is_none()
                && let Err(e) = control.engine().wake(&d).await
            {
                tracing::warn!(id, error = %e, "opening a database that a node left behind failed; its next request does it");
            }
        }
    });
    while let Some(event) = events.recv().await {
        let Some(control) = control.upgrade() else { return };
        let prefix = format!("{}:db:", control.product().name);
        match event {
            // (Where there was no lease nobody ever had it, or it was given back by a node that had closed it.)
            Ownership::Acquired { key, .. } => {
                if let Some(id) = key.strip_prefix(&prefix)
                    && control.cluster().and_then(|c| c.unheld(&key)) == Some(false)
                {
                    let _ = inherited.send(id.to_string());
                }
            }
            Ownership::Lost { key } => {
                let Some(id) = key.strip_prefix(&prefix).map(str::to_string) else { continue };
                if control.engine().is_open(&id) {
                    tokio::spawn(async move {
                        if let Err(e) = control.engine().leave(&id).await {
                            tracing::warn!(id, error = %e, "closing a database that moved to another node failed");
                        }
                    });
                }
            }
        }
    }
}

/// Give back the leases of databases that aren't in use here, so that the lease table holds only
/// what is in use. Looks at this node's own leases, in memory.
pub(crate) async fn release_idle_leases(control: Weak<Control>) {
    const IDLE: Duration = Duration::from_secs(30);
    /// For one whose last writer may not be done: another node had it and it wasn't opened here since, or closing it
    /// here failed. Without its lease the next node opens it without claiming its log. If a write arrives even
    /// after this (from a node that stood still for longer), no commit that was acknowledged is lost, but one that
    /// nobody was told about can appear after a read that didn't show it. So don't shorten this.
    const UNSETTLED: Duration = Duration::from_secs(600);
    loop {
        tokio::time::sleep(IDLE / 3).await;
        let Some(control) = control.upgrade() else { return };
        let Some(cluster) = control.cluster().cloned() else { return };
        let prefix = format!("{}:db:", control.product().name);
        for key in cluster.idle(IDLE) {
            let Some(id) = key.strip_prefix(&prefix).map(str::to_string) else { continue };
            let (cluster, engine) = (cluster.clone(), control.engine().clone());
            let idle = if cluster.unheld(&key) == Some(false) { UNSETTLED } else { IDLE };
            let _ = tokio::task::spawn_blocking(move || cluster.release_if_idle(&key, idle, || !engine.in_use(&id))).await;
        }
    }
}
