//! SelectObjectContent: `POST /<bucket>/<key>?select&select-type=2`.
//!
//! The request and the SQL are parsed and checked first (`s3-select`), so their errors are
//! ordinary S3 XML errors with S3 Select's codes. Then the response streams: the object is read
//! once (its `ScanRange` only), fed to the query chunk by chunk, and the output goes out as AWS
//! event-stream messages (`s3_proto::eventstream`): `Records` as they're produced, `Progress`
//! when asked for, `Cont` to keep a quiet connection alive, then `Stats` and `End`. A failure
//! once the stream has started is an error message in the stream, as on S3.
//!
//! Memory is bounded: the query's own buffers are capped (`s3-select`), output is flushed
//! once there are [`FLUSH`] bytes of it (a message may have a little over 1 MB), and at most [`QUEUE`] messages wait for a slow client
//! (the object is read no faster than the client takes the results). A client that goes away
//! stops the read. So many queries run on a node at a time, and so many that one account asks ([`AT_ONCE`], [`OF_ACCOUNT`]).

use crate::ctx::{Ctx, read_small};
use crate::error::StoreResult;
use crate::response::Reply;
use crate::{sse, versioning};
use axum::body::Body;
use axum::http::StatusCode;
use axum::response::Response;
use bytes::Bytes;
use futures::StreamExt;
use s3_proto::eventstream;
use s3_proto::xml::escape;
use s3_proto::{Code, S3Error};
use s3_select::{Query, SelectError};
use s3_store::{Bucket, Class};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::{Acquire, Release}};
use std::sync::{Arc, Mutex, Weak};
use std::task::Poll;
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

/// Largest request body (the expression is at most 256 KiB on S3).
const MAX_REQUEST: usize = 1 << 20;
/// Output is sent once this much is waiting.
const FLUSH: usize = 256 << 10;
/// Messages waiting for the client.
const QUEUE: usize = 8;
/// A `Progress` event at most this often (in bytes scanned) …
const PROGRESS_EVERY: u64 = 1 << 20;
/// … and a `Cont` after this long without sending anything.
const KEEPALIVE: Duration = Duration::from_secs(5);
/// Object bytes fed to the query at a time.
const FEED: usize = 64 << 10;

/// Queries a node runs at a time, as each keeps up to some tens of MB. Others wait, for [`WAIT`] at most ...
const AT_ONCE: usize = 16;
/// ... and so many that one account asks, whosever the buckets are, so that there's room for others' ...
const OF_ACCOUNT: usize = 12;
/// ... and so many of those requests wait. The next hears `SlowDown` at once, which S3's clients try again.
const WAITING: usize = 64;
/// An account with so many is written down: whether fewer would do isn't known yet.
const MANY: usize = 4;
/// Not longer: when the storage moves to another node, the move waits for the requests that are under way.
const WAIT: Duration = Duration::from_secs(4);
/// A client that takes nothing for so long loses its query, and so its place.
const STALLED: Duration = Duration::from_secs(120);
/// And one that keeps it waiting for longer than that in all, and than the answer takes at so many bytes a second.
const SLOWEST: u64 = 16 << 10;

/// Who runs a query on this node.
pub(crate) struct Selects {
    all: Arc<Semaphore>,
    accounts: Mutex<HashMap<String, Weak<OfAccount>>>,
}

struct OfAccount {
    /// Those that run, and those that wait.
    door: Arc<Semaphore>,
    runs: Arc<Semaphore>,
}

/// A query's place, until it's dropped.
struct Place {
    _permits: [OwnedSemaphorePermit; 3],
    _account: Arc<OfAccount>,
}

impl Default for Selects {
    fn default() -> Self {
        Self { all: Arc::new(Semaphore::new(AT_ONCE)), accounts: Default::default() }
    }
}

impl Selects {
    fn of(&self, account: &str) -> Arc<OfAccount> {
        let mut accounts = self.accounts.lock().unwrap();
        if let Some(a) = accounts.get(account).and_then(Weak::upgrade) {
            return a;
        }
        accounts.retain(|_, a| a.strong_count() > 0);
        let a = Arc::new(OfAccount { door: Arc::new(Semaphore::new(OF_ACCOUNT + WAITING)), runs: Arc::new(Semaphore::new(OF_ACCOUNT)) });
        accounts.insert(account.to_string(), Arc::downgrade(&a));
        a
    }

    /// A place for a query that `account` asks.
    async fn place(&self, account: &str) -> Result<Place, S3Error> {
        let full = || S3Error::msg(Code::SlowDown, "Too many S3 Select queries are running; retry shortly.");
        let a = self.of(account);
        let (running, began) = (OF_ACCOUNT - a.runs.available_permits(), Instant::now());
        let written = |how: &str| tracing::info!(account, running, waited_ms = began.elapsed().as_millis() as u64, "S3 Select: {how}");
        let permits = match a.door.clone().try_acquire_owned() {
            Err(_) => None,
            Ok(door) => {
                let runs = async {
                    // (The account's first: what waits for that takes none of the node's.)
                    let of_account = a.runs.clone().acquire_owned().await.ok()?;
                    Some([door, of_account, self.all.clone().acquire_owned().await.ok()?])
                };
                tokio::time::timeout(WAIT, runs).await.ok().flatten()
            }
        };
        let Some(permits) = permits else {
            written("a query found no place");
            return Err(full());
        };
        if running >= MANY || began.elapsed() > Duration::from_millis(10) {
            written("one more query of an account");
        }
        Ok(Place { _permits: permits, _account: a })
    }
}

/// What a query's task sends, as the answer's body takes it.
struct Answer {
    /// `None`: whoever should read it took nothing for too long.
    rx: Mutex<Option<mpsc::Receiver<Bytes>>>,
    /// Its `End` or an error was sent. An answer without either breaks off, so that nobody takes it for the whole.
    complete: AtomicBool,
}

impl Answer {
    fn poll(&self, cx: &mut std::task::Context<'_>) -> Poll<Option<Result<Bytes, std::io::Error>>> {
        let next = match self.rx.lock().unwrap().as_mut() {
            Some(rx) => std::task::ready!(rx.poll_recv(cx)),
            None => None,
        };
        Poll::Ready(match next {
            Some(m) => Some(Ok(m)),
            None if self.complete.load(Acquire) => None,
            None => Some(Err(std::io::Error::other("the query was cut off"))),
        })
    }
}

/// The body's side: once that's gone nobody reads, and the task hears so.
struct Reads(Arc<Answer>);

impl Drop for Reads {
    fn drop(&mut self) {
        *self.0.rx.lock().unwrap() = None;
    }
}

/// Where a query's task sends its answer.
struct Sends {
    tx: mpsc::Sender<Bytes>,
    answer: Arc<Answer>,
    /// The bytes of the messages until now, and how long their client kept them waiting.
    sent: u64,
    waited: Duration,
}

impl Sends {
    fn new() -> (Self, Reads) {
        let (tx, rx) = mpsc::channel(QUEUE);
        let answer = Arc::new(Answer { rx: Mutex::new(Some(rx)), complete: AtomicBool::new(false) });
        (Self { tx, answer: answer.clone(), sent: 0, waited: Duration::ZERO }, Reads(answer))
    }

    /// False: nobody reads any more.
    async fn send(&mut self, m: Vec<u8>) -> bool {
        let bytes = m.len() as u64;
        if !self.room(1).await || self.tx.try_send(Bytes::from(m)).is_err() {
            return false;
        }
        self.sent += bytes;
        true
    }

    /// Until so many messages fit. False: nobody reads any more, or too slowly.
    async fn room(&mut self, messages: usize) -> bool {
        let began = tokio::time::Instant::now();
        let may = (STALLED + Duration::from_secs(self.sent / SLOWEST)).saturating_sub(self.waited).min(STALLED);
        let room = tokio::time::timeout(may, self.tx.reserve_many(messages)).await.map(|room| room.is_ok());
        self.waited += began.elapsed();
        room.unwrap_or_else(|_| self.cut())
    }

    /// The last message, and then until everything was taken: what waits for its client takes memory too.
    async fn last(&mut self, m: Vec<u8>) {
        if self.send(m).await {
            self.answer.complete.store(true, Release);
            for taken in 1..=QUEUE {
                if !self.room(taken).await {
                    return;
                }
            }
        }
    }

    /// Nobody reads any more.
    fn gone(&self) -> bool {
        self.tx.is_closed()
    }

    /// Nothing waits for the client any more, and what it gets is no end.
    fn cut(&self) -> bool {
        self.answer.complete.store(false, Release);
        *self.answer.rx.lock().unwrap() = None;
        false
    }
}

/// How a query takes its turns: it computes for some milliseconds at a time, aside from the runtime's threads, and one that goes on for
/// long rests as long as it computes while others wait for the processors.
#[derive(Default)]
struct Turns {
    /// Who asks, to write down who has one that goes on for long.
    account: String,
    written: bool,
    computed: Duration,
    /// Since it last let others go on, and for how much of that its thread had no processor.
    since: Duration,
    without: Duration,
    /// It rests until it has computed for so long.
    crowded: Duration,
}

/// A query may compute so long without a rest in all ...
const QUICK: Duration = Duration::from_secs(1);
/// ... and so long at a time.
const TURN: Duration = Duration::from_millis(5);
/// Once its thread had to wait for a processor, others do too: it rests for so much of its computing from then on.
const CROWDED: Duration = Duration::from_millis(100);
/// One that computed for so long is written down.
const LONG: Duration = Duration::from_secs(60);

impl Turns {
    async fn run<T>(&mut self, f: impl FnOnce() -> T) -> T {
        let ((r, took, ran), waited) = steps::aside_in_turn(|| {
            let (began, ran) = (Instant::now(), thread_ran());
            let r = f();
            (r, began.elapsed(), thread_ran().saturating_sub(ran))
        })
        .await;
        self.without += waited;
        self.took(took, ran);
        r
    }

    fn took(&mut self, took: Duration, ran: Duration) {
        self.computed += took;
        self.since += took;
        self.without += took.saturating_sub(ran);
    }

    /// For how long it lets others go on now. `None`: its turn isn't over.
    fn rests(&mut self) -> Option<Duration> {
        if self.since < TURN {
            return None;
        }
        let (since, without) = (std::mem::take(&mut self.since), std::mem::take(&mut self.without));
        if without * 10 >= since {
            self.crowded = self.computed + CROWDED;
        }
        Some(if self.computed > QUICK && self.computed <= self.crowded { since } else { Duration::ZERO })
    }

    async fn rest(&mut self) {
        let Some(rest) = self.rests() else { return };
        if self.computed > LONG && !std::mem::replace(&mut self.written, true) {
            tracing::info!(account = self.account, "S3 Select: a query has computed for a minute");
        }
        if rest.is_zero() { tokio::task::yield_now().await } else { tokio::time::sleep(rest).await }
    }
}

/// How long this thread has had a processor.
fn thread_ran() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// An S3 Select error before the stream starts: S3's XML error, with S3 Select's own code.
fn error_response(e: &SelectError) -> Reply {
    if let Some(code) = Code::parse(e.code) {
        return Err(S3Error::msg(code, e.message.clone()));
    }
    let body = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{}</Code><Message>{}</Message></Error>", escape(e.code), escape(&e.message));
    let mut r = crate::response::xml(crate::response::status(e.status), body);
    crate::response::set(&mut r, "x-amz-select-error", e.code);
    Ok(r)
}

pub(crate) async fn select(ctx: &mut Ctx, bucket: &Bucket, body: Body) -> Reply {
    // (As on S3, also where anybody may get the object.)
    if matches!(ctx.who(), crate::access::Who::Anonymous) {
        return Err(S3Error::msg(Code::AccessDenied, "S3 Select needs a signed request."));
    }
    ctx.require_object_read(bucket)?;
    if ctx.q("select-type").is_some_and(|t| t != "2") {
        return Err(S3Error::msg(Code::InvalidArgument, "select-type must be 2").with("ArgumentName", "select-type"));
    }
    let raw = read_small(ctx, body, MAX_REQUEST).await?;
    let req = match s3_select::parse_request(&raw) {
        Ok(r) => r,
        Err(e) => return error_response(&e),
    };
    drop(raw);
    let vid = versioning::version_id(ctx)?;
    let (meta, enc) = ctx.store().get_version_encryption(&bucket.name, ctx.key_name(), vid.as_deref()).s3()?;
    let key = sse::key_for(ctx, enc.as_ref(), sse::Use::Read)?;
    let account = ctx.who().account().unwrap_or(&bucket.account_id).to_string();
    let place = ctx.server.selects.place(&account).await?;
    let mut query = match steps::aside_in_turn(|| Query::new(&req)).await.0 {
        Ok(q) => q,
        Err(e) => return error_response(&e),
    };
    ctx.meter(&bucket.id, Class::B);
    // Open the object before answering: a missing blob is an ordinary error.
    let input = match query.input_range(meta.size) {
        Some(r) if r.start < r.end => Some(ctx.store().open_blob_sse(&meta, Some(r), key.as_ref()).await.s3()?.1),
        _ => None,
    };
    let progress = req.progress;
    let store = ctx.store().clone();
    let bucket_id = bucket.id.clone();
    let internal = ctx.internal();
    let payer = ctx.payer(&bucket.id);
    let (mut out, reads) = Sends::new();
    tokio::spawn(async move {
        // (As long as the query is there, and its answer, also if the client reads slowly.)
        let _place = place;
        let mut sent_at = Instant::now();
        let mut next_progress = PROGRESS_EVERY;
        // (With each message: who goes away in the middle has taken what was sent until then.)
        let took = |bytes: usize| store.meter.egress_by(&bucket_id, payer.as_deref(), bytes as u64, internal);
        let mut turns = Turns { account, ..Default::default() };
        let fail = |e: &SelectError| eventstream::error(e.code, &e.message);
        if let Some(mut input) = input {
            let closed = out.tx.clone();
            loop {
                // (Whose client goes while the storage has nothing yet doesn't wait for it, and nobody does for ever.)
                let next = tokio::select! {
                    next = tokio::time::timeout(STALLED, input.next()) => next,
                    () = closed.closed() => return,
                };
                let chunk = match next {
                    Ok(None) => break,
                    Ok(Some(Ok(c))) => c,
                    failed => {
                        let e = failed.map_or_else(|_| "the storage sent nothing for too long".to_string(), |r| r.and_then(Result::err).map(|e| e.to_string()).unwrap_or_default());
                        tracing::warn!(error = e, "reading an object for S3 Select failed");
                        out.last(eventstream::error("InternalError", "We encountered an internal error. Please try again.")).await;
                        return;
                    }
                };
                for piece in chunk.chunks(FEED) {
                    let mut input = piece;
                    loop {
                        if out.gone() {
                            return;
                        }
                        if let Err(e) = turns.run(|| query.feed(input)).await {
                            out.last(fail(&e)).await;
                            return;
                        }
                        input = &[];
                        let backlogged = query.backlogged();
                        // The engine holds input back once its output fills, or after some milliseconds: send, then go on.
                        if query.pending_output() >= FLUSH || (backlogged && query.pending_output() > 0) {
                            let records = query.take_output();
                            if !out.send(eventstream::records(&records)).await {
                                return;
                            }
                            took(records.len());
                            sent_at = Instant::now();
                        }
                        turns.rest().await;
                        if sent_at.elapsed() >= KEEPALIVE {
                            if !out.send(eventstream::cont()).await {
                                return;
                            }
                            sent_at = Instant::now();
                        }
                        if !backlogged {
                            break;
                        }
                    }
                    if query.done() {
                        break;
                    }
                }
                let st = query.stats();
                if progress && st.bytes_scanned >= next_progress {
                    next_progress = st.bytes_scanned + PROGRESS_EVERY;
                    if !out.send(eventstream::progress(st.bytes_scanned, st.bytes_processed, st.bytes_returned)).await {
                        return;
                    }
                    sent_at = Instant::now();
                }
                if query.done() {
                    break;
                }
            }
        }
        loop {
            if out.gone() {
                return;
            }
            let over = match turns.run(|| query.finish()).await {
                Ok(over) => over,
                Err(e) => {
                    out.last(fail(&e)).await;
                    return;
                }
            };
            let records = query.take_output();
            if !records.is_empty() {
                if !out.send(eventstream::records(&records)).await {
                    return;
                }
                took(records.len());
                sent_at = Instant::now();
            }
            if over {
                break;
            }
            turns.rest().await;
            if sent_at.elapsed() >= KEEPALIVE {
                if !out.send(eventstream::cont()).await {
                    return;
                }
                sent_at = Instant::now();
            }
        }
        let st = query.stats();
        if progress && !out.send(eventstream::progress(st.bytes_scanned, st.bytes_processed, st.bytes_returned)).await {
            return;
        }
        if out.send(eventstream::stats(st.bytes_scanned, st.bytes_processed, st.bytes_returned)).await {
            out.last(eventstream::end()).await;
        }
    });
    let stream = futures::stream::poll_fn(move |cx| reads.0.poll(cx));
    let mut r = Response::new(Body::from_stream(stream));
    *r.status_mut() = StatusCode::OK;
    crate::response::set(&mut r, "content-type", "application/octet-stream");
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Who goes away, or reads nothing for too long, holds nothing any more; and only a whole answer ends well.
    #[tokio::test(start_paused = true)]
    async fn an_answer_ends_with_its_reader() {
        let read = async |r: &Reads| std::future::poll_fn(|cx| r.0.poll(cx)).await;
        // Read to its end.
        let (mut out, reads) = Sends::new();
        let task = tokio::spawn(async move {
            assert!(out.send(vec![1]).await);
            out.last(vec![2]).await;
        });
        assert_eq!(read(&reads).await.unwrap().unwrap()[..], [1]);
        assert_eq!(read(&reads).await.unwrap().unwrap()[..], [2]);
        assert!(read(&reads).await.is_none());
        task.await.unwrap();
        // The task goes without an end.
        let (mut out, reads) = Sends::new();
        assert!(out.send(vec![1]).await);
        drop(out);
        assert!(read(&reads).await.unwrap().is_ok() && read(&reads).await.unwrap().is_err());
        // Nobody reads: in the middle, and a short one that is whole.
        let (mut out, reads) = Sends::new();
        for _ in 0..QUEUE {
            assert!(out.send(vec![1]).await);
        }
        assert!(!out.send(vec![1]).await);
        assert!(read(&reads).await.unwrap().is_err());
        let (mut out, reads) = Sends::new();
        out.last(vec![1]).await;
        assert!(read(&reads).await.unwrap().is_err());
        // It reads one message every now and then, and that's too little in all.
        let (mut out, reads) = Sends::new();
        let began = tokio::time::Instant::now();
        let task = tokio::spawn(async move { while out.send(vec![1]).await {} });
        while !task.is_finished() {
            tokio::time::sleep(STALLED - Duration::from_secs(1)).await;
            let _ = read(&reads).await;
        }
        assert!(began.elapsed() <= STALLED * 3, "{:?}", began.elapsed());
        // It is slow, but takes the last messages as well, each in its time.
        let (mut out, reads) = Sends::new();
        let task = tokio::spawn(async move {
            for _ in 0..QUEUE - 1 {
                assert!(out.send(vec![1; 1 << 20]).await);
            }
            out.last(vec![1]).await;
        });
        for _ in 0..QUEUE {
            tokio::time::sleep(Duration::from_secs(50)).await;
            assert!(read(&reads).await.unwrap().is_ok());
        }
        assert!(read(&reads).await.is_none());
        task.await.unwrap();
        // The client goes.
        let (mut out, reads) = Sends::new();
        drop(reads);
        let began = tokio::time::Instant::now();
        assert!(!out.send(vec![1]).await);
        assert_eq!(began.elapsed(), Duration::ZERO);
    }

    /// A query rests after its first second, and only while its thread has to wait for a processor.
    #[test]
    fn a_query_rests_for_others() {
        let ms = Duration::from_millis;
        let mut t = Turns::default();
        t.took(ms(3), ms(1));
        assert_eq!(t.rests(), None);
        t.took(ms(3), ms(1));
        assert_eq!(t.rests(), Some(Duration::ZERO), "a quick one never does");
        t.took(QUICK, QUICK);
        assert_eq!(t.rests(), Some(Duration::ZERO), "nobody waits");
        t.took(ms(10), ms(5));
        assert_eq!(t.rests(), Some(ms(10)));
        // For a while from then on.
        for _ in 0..10 {
            t.took(ms(10), ms(10));
            assert_eq!(t.rests(), Some(ms(10)));
        }
        t.took(ms(10), ms(10));
        assert_eq!(t.rests(), Some(Duration::ZERO));
    }

    /// An account has its places and a queue, and others theirs beside it.
    #[tokio::test(start_paused = true)]
    async fn an_account_waits_for_its_own() {
        let all = Arc::new(Selects::default());
        let mut run = Vec::new();
        for _ in 0..OF_ACCOUNT {
            run.push(all.place("a").await.ok().unwrap());
        }
        let mut wait: Vec<_> = (0..WAITING).map(|_| tokio::spawn({ let all = all.clone(); async move { all.place("a").await.is_ok() } })).collect();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let began = tokio::time::Instant::now();
        assert!(all.place("a").await.is_err() && all.place("b").await.is_ok(), "the queue is full, and only this account's");
        assert_eq!(began.elapsed(), Duration::ZERO);
        // The first in line comes next, and who waited too long is told.
        run.pop();
        assert!(wait.remove(0).await.unwrap());
        for w in wait {
            // (Each that got a place has given it back at once.)
            assert!(w.await.unwrap());
        }
        let late = tokio::time::Instant::now();
        let again = all.place("a").await.ok().unwrap();
        assert!(all.place("a").await.is_err());
        assert_eq!(late.elapsed(), WAIT);
        drop((run, again));
        // The node has its own bound.
        let mut full = Vec::new();
        for n in 0..AT_ONCE {
            full.push(all.place(&format!("c{}", n / OF_ACCOUNT)).await.ok().unwrap());
        }
        assert!(all.place("b").await.is_err());
        full.pop();
        assert!(all.place("b").await.is_ok());
    }
}
