//! What a write computes for its documents: pipelines, scripts and analysis, whose length the document and its sender decide.
//!
//! A request that only reads stops as a whole when the node's cap on one request passes ([`crate::search::bound_request`]). A write
//! doesn't: what is done of it is done, and its answer says so for each document. So its cap counts only the time spent in
//! [`for_a_document`], for all its documents together ([`shared`]); a document that doesn't get done in what is left of it fails,
//! with an error of its own ([`late`]), before anything of it is written. Waiting (for a disk, an inference endpoint, another node) doesn't
//! count, nor do documents that ask for nothing whose length they decide.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};

/// The time a request's documents have together.
#[derive(Clone)]
pub(crate) struct Share {
    most: Duration,
    /// Whether documents may have come before this one.
    many: bool,
    /// What is left of it, in nanoseconds.
    left: Arc<AtomicU64>,
}

tokio::task_local! {
    static SHARE: Share;
}

impl Share {
    fn new(most: Duration, many: bool) -> Share {
        Share { most, many, left: Arc::new(AtomicU64::new(most.as_nanos() as u64)) }
    }
}

/// `request`, whose documents (one, or `many`) have the node's cap together. (One it makes of its own, in process, has no other.)
pub(crate) async fn shared<F: Future>(cluster: &Cluster, many: bool, request: F) -> F::Output {
    match crate::search::max_time(cluster) {
        Some(most) if share().is_none() => SHARE.scope(Share::new(most, many), request).await,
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

/// Why a document didn't get done.
pub(crate) enum Late {
    /// It took what a request may compute, or most of it.
    Itself(Duration),
    /// Others had used the time up before it.
    Behind(Duration),
}

/// From here on a document's bytes alone take some milliseconds to go through.
const LARGE: usize = 32 << 10;

/// `f`, which goes through a document of `len` bytes: a large one off the reactor.
pub(crate) fn read<T>(len: usize, f: impl FnOnce() -> T) -> T {
    if len > LARGE { steps::aside(f) } else { f() }
}

/// `f`, a part of a request on the reactor's threads that may wait for what somebody else's document holds: then it leaves them.
pub(crate) fn beside_others<T>(f: impl FnOnce() -> T) -> T {
    let _said = thread_time::until(thread_time::said());
    thread_time::when_long(steps::leave);
    f()
}

/// `f`, which computes something for one document: it fails once the time is used up. Outside of a request (a by-query run, which goes
/// through millions of them, or a watch) each has the whole cap.
pub(crate) fn for_a_document<T>(cluster: &Cluster, f: impl FnOnce() -> EsResult<T>) -> EsResult<T> {
    match timed(cluster, f) {
        (r, None) => r,
        (r, Some(why)) => Err(late(why, r.err())),
    }
}

/// [`for_a_document`] for who has something to do yet when it failed: what came of it, and whether the time was over before it was
/// whole. Then it's nothing, even if it looks well: a pattern that is told to end finds nothing, and a pipeline may go on after a
/// script that failed.
pub(crate) fn timed<T>(cluster: &Cluster, f: impl FnOnce() -> T) -> (T, Option<Late>) {
    let mut ctl = search_index::search::ambient_control().unwrap_or_default();
    // (What already ends with its request, `_simulate`, does so here.)
    if ctl.limit.is_some() {
        let r = f();
        return (r, thread_time::over().map(|_| Late::Itself(crate::search::max_time(cluster).unwrap_or_default())));
    }
    let share = share().or_else(|| crate::search::max_time(cluster).map(|most| Share::new(most, false)));
    let began = Instant::now();
    let left = share.as_ref().map(|s| Duration::from_nanos(s.left.load(Relaxed)));
    ctl.limit = left.and_then(|left| began.checked_add(left));
    let _said = search_index::search::set_ambient_control(Some(ctl));
    // A `_bulk` runs aside already. A single document, or a watch, is on the reactor's threads here: most take microseconds, so that
    // only who turns out to take longer leaves them.
    thread_time::when_long(steps::leave);
    let r = f();
    let (Some(share), Some(left)) = (share, left) else { return (r, None) };
    if thread_time::looked() {
        let took = began.elapsed().saturating_sub(thread_time::waited()).as_nanos() as u64;
        let _ = share.left.try_update(Relaxed, Relaxed, |left| Some(left.saturating_sub(took)));
    }
    let behind = share.many && left < share.most / 2;
    (r, thread_time::over().map(|_| if behind { Late::Behind(share.most) } else { Late::Itself(share.most) }))
}

/// The error of a document that didn't get done. Clients send again what got a 429, and drop what got a 400: that would take as long
/// again, while one that only came late has a new request's time then.
pub(crate) fn late(why: Late, cause: Option<EsError>) -> EsError {
    let e = match why {
        Late::Itself(most) => EsError::new(400, "time_exceeded_exception", format!("computing the document took longer than the [{most:?}] that one request may compute on this node")),
        Late::Behind(most) => EsError::too_many_requests(format!("the documents before this one used up the [{most:?}] that one request may compute on this node: send it again, in a smaller request")),
    };
    match cause {
        Some(c) => e.caused_by(c),
        None => e,
    }
}
