//! What a write computes for its documents: pipelines, scripts and analysis, whose length the document and its sender decide.
//!
//! A request that only reads stops as a whole when the node's cap on one request passes ([`crate::search::bound_request`]). A write
//! doesn't: what is done of it is done, and its answer says so for each document. So its cap counts only the time spent in
//! [`for_a_document`], for all its documents together ([`shared`]); a document that doesn't get done in what is left of it fails,
//! with an error of its own, before anything of it is written. Waiting (for a disk, an inference endpoint, another node) doesn't
//! count, nor do documents that ask for nothing whose length they decide.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use thread_time::Over;

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};

/// The time a request's documents have together.
#[derive(Clone)]
pub(crate) struct Share {
    most: Duration,
    /// What is left of it, in nanoseconds.
    left: Arc<AtomicU64>,
}

tokio::task_local! {
    static SHARE: Share;
}

impl Share {
    fn new(most: Duration) -> Share {
        Share { most, left: Arc::new(AtomicU64::new(most.as_nanos() as u64)) }
    }
}

/// `request`, whose documents have the node's cap together. (One it makes of its own, in process, has no other.)
pub(crate) async fn shared<F: Future>(cluster: &Cluster, request: F) -> F::Output {
    match crate::search::max_time(cluster) {
        Some(most) if share().is_none() => SHARE.scope(Share::new(most), request).await,
        _ => request.await,
    }
}

/// The running request's share, for a part of it that goes on on another thread ([`within`]).
pub(crate) fn share() -> Option<Share> {
    SHARE.try_with(Share::clone).ok()
}

pub(crate) fn within<T>(share: &Option<Share>, f: impl FnOnce() -> T) -> T {
    match share {
        Some(s) => SHARE.sync_scope(s.clone(), f),
        None => f(),
    }
}

/// `f`, which computes something for one document: it fails once the time is used up. Outside of a request (a by-query run, which goes
/// through millions of them, or a watch) each has the whole cap.
pub(crate) fn for_a_document<T>(cluster: &Cluster, f: impl FnOnce() -> EsResult<T>) -> EsResult<T> {
    match timed(cluster, f) {
        (r, None) => r,
        (r, Some(_)) => Err(late(cluster, r.err())),
    }
}

/// [`for_a_document`] for who has something to do yet when it failed: what came of it, and whether the time was over before it was
/// whole. Then it's nothing, even if it looks well: a pattern that is told to end finds nothing, and a pipeline may go on after a
/// script that failed.
pub(crate) fn timed<T>(cluster: &Cluster, f: impl FnOnce() -> T) -> (T, Option<Over>) {
    let mut ctl = search_index::search::ambient_control().unwrap_or_default();
    // (What already ends with its request, `_simulate`, does so here.)
    if ctl.limit.is_some() {
        let r = f();
        return (r, thread_time::over());
    }
    // (A `_bulk` runs aside already; a single document, or a watch, is on the reactor's threads here.)
    let Some(share) = share().or_else(|| crate::search::max_time(cluster).map(Share::new)) else { return (steps::aside(f), None) };
    let began = Instant::now();
    ctl.limit = began.checked_add(Duration::from_nanos(share.left.load(Relaxed)));
    let _said = search_index::search::set_ambient_control(Some(ctl));
    let r = steps::aside(f);
    if thread_time::looked() {
        let took = began.elapsed().as_nanos() as u64;
        let _ = share.left.try_update(Relaxed, Relaxed, |left| Some(left.saturating_sub(took)));
    }
    (r, thread_time::over())
}

/// The error of a document that didn't get done.
pub(crate) fn late(cluster: &Cluster, cause: Option<EsError>) -> EsError {
    let most = share().map(|s| s.most).or_else(|| crate::search::max_time(cluster)).unwrap_or_default();
    // 400: sent again, it would take as long.
    let e = EsError::new(400, "time_exceeded_exception", format!("computing the document took longer than is left of the [{most:?}] that one request may compute on this node"));
    match cause {
        Some(c) => e.caused_by(c),
        None => e,
    }
}
