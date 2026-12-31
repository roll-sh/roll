//! A preview that moves to another node while answers of it are still being sent. It moves at
//! once: its next holder takes every new request, with a copy of its own. The copy here runs on
//! only for those answers, for as long as a handoff may take, and is then stopped: a container
//! that stops cuts what it was sending. For that long two copies may run on one set of data.

use crate::isolation::Isolation;
use axum::body::{Body, HttpBody};
use axum::http::header;
use axum::response::Response;
use bytes::Bytes;
use hyper::body::{Frame, SizeHint};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// Whether `resp` is an event stream, which nobody waits for: it has no end, and whoever reads it connects again.
pub fn is_event_stream(resp: &Response) -> bool {
    resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("text/event-stream"))
}

/// The answers one preview's copy here still sends.
#[derive(Clone)]
pub struct Sending(Arc<watch::Sender<usize>>);

impl Default for Sending {
    fn default() -> Sending {
        Sending(Arc::new(watch::channel(0).0))
    }
}

struct One(Arc<watch::Sender<usize>>);

impl Drop for One {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

struct Counted {
    body: Body,
    one: Option<One>,
}

impl HttpBody for Counted {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let r = Pin::new(&mut self.body).poll_frame(cx);
        // Whoever sends it may keep it for longer, or not ask again once it has the last of it.
        if r.is_ready() && (matches!(r, Poll::Ready(None | Some(Err(_)))) || self.body.is_end_stream()) {
            self.one = None;
        }
        r
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Sending {
    /// `resp`, counted until the last of it is handed over to be sent or it's dropped. Not an event stream: it has no end to
    /// wait for, and whoever reads it connects again.
    pub fn count(&self, resp: Response) -> Response {
        if is_event_stream(&resp) || resp.body().is_end_stream() {
            return resp;
        }
        self.0.send_modify(|n| *n += 1);
        let one = Some(One(self.0.clone()));
        resp.map(|body| Body::new(Counted { body, one }))
    }

    async fn sent(&self) {
        let _ = self.0.subscribe().wait_for(|n| *n == 0).await;
    }
}

/// The containers here whose previews went to other nodes, until each is stopped, by name.
#[derive(Default)]
pub struct Leaving(Mutex<HashMap<String, Taken>>);

/// Whether a container made here since has the name. Held while the old one is being stopped.
type Taken = Arc<tokio::sync::Mutex<bool>>;

/// A container that leaves ([`Leaving::begin`]).
pub struct Left {
    name: String,
    taken: Taken,
}

impl Leaving {
    /// Container `name` leaves: to be said before anything here may start another of that name.
    pub fn begin(&self, name: &str) -> Left {
        let taken = Taken::default();
        self.0.lock().insert(name.to_string(), taken.clone());
        Left { name: name.to_string(), taken }
    }

    /// Stops it once `sending` is sent, or at `until`. (A node that stops may be gone before this is done. What it leaves is stopped by
    /// the preview's next start on another node, [`Leaving::free`], or by itself once it's idle.)
    pub async fn end(&self, iso: &dyn Isolation, Left { name, taken: left }: Left, sending: &Sending, until: Instant) {
        let _ = tokio::time::timeout_at(until, sending.sent()).await;
        let taken = left.lock().await;
        if !*taken {
            iso.release(&name).await;
        }
        drop(taken);
        let mut all = self.0.lock();
        if all.get(&name).is_some_and(|l| Arc::ptr_eq(l, &left)) {
            all.remove(&name);
        }
    }

    /// The preview is back before its old container went, and a new one is about to be made under `name`: from here on the name is
    /// the new one's.
    async fn taken(&self, name: &str) {
        let left = self.0.lock().remove(name);
        if let Some(left) = left {
            *left.lock().await = true;
        }
    }

    /// Makes `name` free for a preview's new container. `moves`: in a cluster, how long a handoff may take. What another node runs
    /// under the name may still be sending answers for that long, and stops by itself; what hasn't by then (its node died) is
    /// stopped from here. Without a cluster everything of that name goes at once.
    pub async fn free(&self, iso: &Arc<dyn Isolation>, name: &str, moves: Option<Duration>) {
        self.taken(name).await;
        let Some(moves) = moves else { return iso.remove(name).await };
        iso.release(name).await;
        let others = iso.others(name).await;
        if !others.is_empty() {
            let iso = iso.clone();
            tokio::spawn(async move {
                tokio::time::sleep(moves).await;
                for id in others {
                    iso.end(&id).await;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::{Can, Job, Kind};
    use axum::response::IntoResponse;

    /// What was asked of it.
    #[derive(Default)]
    struct Asked(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl Isolation for Asked {
        fn name(&self) -> &'static str {
            "asked"
        }
        fn can(&self) -> Can {
            Can::NOTHING
        }
        async fn prepare(&self, _: &Job, _: &std::path::Path) -> anyhow::Result<()> {
            Ok(())
        }
        async fn attach(&self, _: &str, _: Arc<Mutex<crate::docker::Tail>>) -> anyhow::Result<i32> {
            Ok(0)
        }
        async fn start(&self, _: &str, _: u16) -> anyhow::Result<std::net::SocketAddr> {
            anyhow::bail!("nothing starts here")
        }
        async fn running(&self, _: &str) -> bool {
            true
        }
        async fn logs_tail(&self, _: &str, _: usize) -> String {
            String::new()
        }
        async fn remove(&self, name: &str) {
            self.0.lock().push(format!("remove {name}"));
        }
        async fn release(&self, name: &str) {
            self.0.lock().push(format!("release {name}"));
        }
        async fn others(&self, _: &str) -> Vec<String> {
            vec!["theirs".into()]
        }
        async fn end(&self, id: &str) {
            self.0.lock().push(format!("end {id}"));
        }
        async fn remove_leftovers(&self, _: Kind) {}
        fn reach(&self, url: &str) -> String {
            url.into()
        }
    }

    /// A container that leaves is stopped when its time is up, whatever it still sends; an event
    /// stream isn't waited for; and once a new container has its name it's never stopped by it.
    #[tokio::test]
    async fn a_container_that_leaves_is_stopped_in_time_and_never_the_new_one() {
        let iso = Arc::new(Asked::default());
        let any: Arc<dyn Isolation> = iso.clone();
        let asked = || std::mem::take(&mut *iso.0.lock());
        let (leaving, soon) = (Leaving::default(), |ms| Instant::now() + Duration::from_millis(ms));
        let sending = Sending::default();
        let events = sending.count(([("content-type", "text/event-stream; charset=utf-8")], "data: 1\n\n").into_response());
        let began = Instant::now();
        leaving.end(&*any, leaving.begin("p"), &sending, soon(60_000)).await;
        assert!(began.elapsed() < Duration::from_secs(5) && asked() == ["release p"]);
        drop(events);
        let answer = sending.count("some".into_response());
        let began = Instant::now();
        leaving.end(&*any, leaving.begin("p"), &sending, soon(200)).await;
        assert!(began.elapsed() >= Duration::from_millis(200) && asked() == ["release p"]);
        // (Read to its end, and not dropped.)
        let mut answer = answer.into_body();
        while let Some(piece) = std::future::poll_fn(|cx| Pin::new(&mut answer).poll_frame(cx)).await {
            piece.unwrap();
        }
        leaving.end(&*any, leaving.begin("p"), &sending, soon(60_000)).await;
        assert_eq!(asked(), ["release p"], "nothing is sent any more");

        // Here again before the old one went.
        let left = leaving.begin("p");
        leaving.free(&any, "p", Some(Duration::from_millis(100))).await;
        leaving.end(&*any, left, &sending, soon(60_000)).await;
        assert_eq!(asked(), ["release p"], "only by the new one's start");
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(asked(), ["end theirs"], "another node's, after its time");
        leaving.free(&any, "p", None).await;
        assert_eq!(asked(), ["remove p"], "without a cluster at once");
        assert!(leaving.0.lock().is_empty());
    }
}
