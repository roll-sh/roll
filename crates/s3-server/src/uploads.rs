//! Uploads while the metadata moves.
//!
//! An upload's bytes go to object storage and need no metadata, so a request gives its place on the owner back while they arrive
//! ([`body`]): a move doesn't wait for them. For the commit it takes a place again. If the metadata has gone by then, the commit goes
//! to its next owner ([`s3_store::handed`]), and the client gets that one's answer.

use crate::cluster::{Away, Entered, Tenure};
use s3_store::handed::{Answer, Asker, Handed, What};
use s3_store::{Bucket, Encryption, NewObject, ObjectLock, ObjectMeta, Store, StoreError, Upload, UploadedPart, WriteCondition};
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

/// How long the next owner may take a commit, and how long this node asks for it.
pub(crate) const ASKS: Duration = Duration::from_secs(20);

/// How long a store may take to close.
const CLOSES: Duration = Duration::from_secs(60);

/// A commit without an answer.
pub(crate) enum Lost {
    /// Nobody was there who knows the question: nothing is written.
    Unasked(StoreError),
    /// It may be written.
    Unheard(StoreError),
}

tokio::task_local! {
    static PLACE: Place;
}

/// A request's place among those that a move waits for.
pub(crate) struct Place {
    pub tenure: Arc<Tenure>,
    /// `None`: given back while a body arrives.
    pub entered: Mutex<Option<Entered>>,
    /// `None`: a node alone, whose uploads keep their places: there is no next owner.
    pub away: Option<Away>,
}

/// Run a request in `place`.
pub(crate) async fn within<F: Future>(place: Place, f: F) -> F::Output {
    PLACE.scope(place, f).await
}

/// Run `f`, which takes a request's bytes and asks the metadata at its start only. Once it waits, the request's place is given back
/// for good, but for its commit. A replica keeps its place: its commit isn't handed over.
pub(crate) async fn body<F: Future>(f: F) -> F::Output {
    if Asker::of_request().is_none() {
        return f.await;
    }
    let mut f = pin!(f);
    if let Poll::Ready(out) = std::future::poll_fn(|cx| Poll::Ready(f.as_mut().poll(cx))).await {
        return out;
    }
    let _ = PLACE.try_with(|p| p.away.is_some().then(|| p.entered.lock().unwrap().take()));
    f.await
}

/// Take a place again. `Some`: the metadata has gone, or is going, and this request has written nothing.
fn gone() -> Option<(Arc<Tenure>, Away)> {
    PLACE
        .try_with(|p| {
            let mut entered = p.entered.lock().unwrap();
            if entered.is_none() {
                *entered = p.tenure.enter();
            }
            if entered.is_some() {
                return None;
            }
            Some((p.tenure.clone(), p.away.clone()?))
        })
        .ok()
        .flatten()
}

/// Commit an upload of `bytes` bytes as `key`'s new version, here or at the metadata's next owner.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn commit_put(store: &Store, bucket: &Bucket, key: &str, obj: NewObject, cond: &WriteCondition, lock: &ObjectLock, enc: Option<&Encryption>, bytes: u64) -> Result<ObjectMeta, StoreError> {
    if let Some((tenure, away)) = gone()
        && let Some(origin) = Asker::of_request()
    {
        let id = obj.blob_id.clone();
        let what = What::Put { obj: Box::new(obj), cond: cond.clone(), lock: lock.clone(), enc: enc.cloned() };
        return match hand_over(&tenure, away, id, bucket.name.clone(), &bucket.id, key, None, bytes, origin, what).await? {
            Answer::Put(m) => Ok(*m),
            Answer::No(no) => Err(no.error()),
            Answer::Part(_) | Answer::Counted => Err(StoreError::Unavailable("another commit's answer".into())),
        };
    }
    store.meter.bytes_in(&bucket.id, bytes);
    store.commit_put_full(&bucket.name, key, obj, cond, lock, enc).await
}

/// Record an uploaded part of `bytes` bytes, here or at the metadata's next owner.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn commit_part(store: &Store, bucket: &Bucket, up: &Upload, part: u32, data: &UploadedPart, etag: &str, checksum: Option<String>, bytes: u64) -> Result<(), StoreError> {
    if let Some((tenure, away)) = gone()
        && let Some(origin) = Asker::of_request()
    {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).expect("os randomness");
        let id = format!("part-{}", hex::encode(id));
        let what = What::Part { upload: up.id.clone(), part, data: data.clone(), etag: etag.to_string(), checksum };
        return match hand_over(&tenure, away, id, bucket.name.clone(), &bucket.id, &up.key, Some((&up.id, part)), bytes, origin, what).await? {
            Answer::Part(_) => Ok(()),
            Answer::No(no) => Err(no.error()),
            Answer::Put(_) | Answer::Counted => Err(StoreError::Unavailable("another commit's answer".into())),
        };
    }
    store.meter.bytes_in(&bucket.id, bytes);
    store.commit_part(up, part, data, etag, checksum).await.map(drop)
}

#[allow(clippy::too_many_arguments)]
async fn hand_over(t: &Tenure, away: Away, id: String, bucket: String, bucket_id: &str, key: &str, part: Option<(&str, u32)>, bytes: u64, origin: Asker, what: What) -> Result<Answer, StoreError> {
    // The requests that still have a place finish first, and what they write is known here.
    if !t.closed(CLOSES).await {
        return Err(StoreError::Unavailable("the metadata moves, and its store doesn't close".into()));
    }
    let seen = t.store.last_seen(bucket_id, key, part)?;
    // From here on it may be written, whatever is heard of it: nobody runs this request again.
    s3_store::log::may_be_written();
    let by = t.store.now() + ASKS.as_millis() as i64;
    away(Handed { id, bucket, bucket_id: bucket_id.to_string(), key: key.to_string(), by, seen, bytes, origin, what }).await.map_err(|lost| match lost {
        Lost::Unasked(e) => {
            s3_store::log::turned_away();
            e
        }
        Lost::Unheard(e) => e,
    })
}
