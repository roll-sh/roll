//! What people nobody knows yet send: a sign-in, a token's request, a certificate's, a webhook. Whoever has the address can send
//! those, so their bodies take from the node's room (`budget::room`) under the address they come from, and all of them together
//! have a small part of it: they never stand in the way of who is signed in. One rule here for every such route.
//!
//! A body takes its room while the route reads it, piece by piece, and has it until the route has answered. So a route that reads
//! none costs nothing, and each keeps its own limit. One of a few hundred bytes is counted once and waits for nobody.

use axum::body::{Body, Bytes};
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use budget::room::{NoRoom, Place, Product, Room, arrives_by};
use budget::{Budget, Full, Hold, Share, Who};
use futures::future::BoxFuture;
use http_body::{Body as _, Frame, SizeHint};
use http_body_util::BodyExt;
use parking_lot::Mutex;
use roll_auth::Access;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::time::Instant;

/// What one address has at a time, and one IPv6 /48 (a line at home has many addresses), and so the longest body: more than any
/// route here takes.
const EACH: usize = 8 << 20;
/// All of them have this part of the room, half of what small requests have, but at least so much.
const PART: usize = 32;
const LEAST: usize = 16 << 20;
/// So much is counted at first.
const SHORT: usize = 4 << 10;
/// The beginning of a body has so long: a sign-in is a packet. After that it's [`arrives_by`].
const BEGINNING: usize = 64 << 10;
const BEGINS_BY: Duration = Duration::from_secs(20);
/// So long one waits for room.
const WAITS: Duration = Duration::from_secs(5);

/// Tasks' tenants count here as roll secrets' routes do.
const TENANTS: &str = "/_roll/tenants";
/// Not here: what is refused before its body is read ([`Access::User`]'s by the gate, other [`Access::Credential`]'s by their product),
/// a preview's traces, which take turns of their own, and of [`Access::Product`]'s those that count for themselves: git, the registry,
/// roll code, `/v1/mcp`, and nodes among themselves.
const NOT_HERE: &[&str] = &["/v1/previews/{id}/otlp", "/git", "/v2", "/v1/code", "/v1/mcp", "/internal"];

pub struct Unknown {
    access: Box<dyn Fn(&str) -> Access + Send + Sync>,
    /// Where a request comes from (OAuth's come here without passing the gate).
    ip: Box<dyn Fn(&Request) -> Option<IpAddr> + Send + Sync>,
    all: Arc<Budget>,
    room: Arc<Product>,
}

impl Unknown {
    /// `access` says who may call a route, and `ip` where a request comes from.
    pub fn new(room: &Arc<Room>, access: impl Fn(&str) -> Access + Send + Sync + 'static, ip: impl Fn(&Request) -> Option<IpAddr> + Send + Sync + 'static) -> Arc<Unknown> {
        let all = (room.size() / PART).max(LEAST);
        Arc::new(Unknown { access: Box::new(access), ip: Box::new(ip), all: Budget::new(Share { node: all, owner: EACH, database: EACH }), room: room.product("unknown", EACH, EACH) })
    }

    /// Whether `req` has a body, and nobody knows whose.
    fn counts(&self, req: &Request) -> bool {
        let ext = req.extensions();
        // (`Unheld`: whoever calls a daemon that asks nobody who they are.)
        let known = ext.get::<roll_auth::Operator>().is_some() || ext.get::<roll_auth::Unheld>().is_some() || ext.get::<roll_auth::SignedIn>().is_some() || ext.get::<roll_auth::Grant>().is_some();
        // (Another node has counted what it sends on.)
        if known || req.body().is_end_stream() || ext.get::<roll_cluster::Forwarded>().is_some() {
            return false;
        }
        let Some(route) = ext.get::<MatchedPath>().map(MatchedPath::as_str) else { return false };
        let here = !NOT_HERE.iter().any(|p| route.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')));
        match (self.access)(route) {
            // (Also one of a product that otherwise decides by itself: `/v1/code/email/unsubscribe`.)
            Access::Public(_) => !route.starts_with(NOT_HERE[0]),
            Access::Product(_) => here,
            // (An `Authorization` that is nobody's: whoever has a right one is known.)
            Access::UserOrCredential(_) => true,
            Access::Credential(_) => route.starts_with(TENANTS),
            _ => false,
        }
    }
}

/// An address, or an IPv6 one's /64 within its /48: those are one customer's, as a rule.
fn from(ip: Option<IpAddr>) -> Who {
    match ip.map(|ip| ip.to_canonical()) {
        Some(IpAddr::V6(a)) => {
            let net = |bits: u32| IpAddr::V6((u128::from(a) >> (128 - bits) << (128 - bits)).into()).to_string();
            Who::new(&net(48), &net(64))
        }
        Some(v4) => Who::new(&v4.to_string(), &v4.to_string()),
        None => Who::new("", ""),
    }
}

/// Why a body isn't read on.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
enum Refused {
    #[error("the body is too large")]
    TooLarge,
    #[error("as much as roll reads at a time is being read already; try again in a moment")]
    Busy,
    #[error("the body took too long to arrive")]
    Late,
    #[error("the body didn't arrive whole")]
    Broken,
}

impl From<NoRoom> for Refused {
    fn from(no: NoRoom) -> Refused {
        if no == NoRoom::TooLarge { Refused::TooLarge } else { Refused::Busy }
    }
}

impl From<Full> for Refused {
    fn from(_: Full) -> Refused {
        Refused::Busy
    }
}

impl Refused {
    /// `oauth`: its endpoints say what's wrong as a code of RFC 6749's.
    fn answer(self, oauth: bool) -> Response {
        let (status, code) = match self {
            Refused::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
            Refused::Busy => (StatusCode::SERVICE_UNAVAILABLE, "busy"),
            Refused::Late => (StatusCode::REQUEST_TIMEOUT, "timeout"),
            Refused::Broken => (StatusCode::BAD_REQUEST, "bad_request"),
        };
        let said = match oauth {
            true => serde_json::json!({ "error": if self == Refused::Busy { "temporarily_unavailable" } else { "invalid_request" }, "error_description": self.to_string() }),
            false => serde_json::json!({ "error": self.to_string(), "code": code }),
        };
        let mut r = (status, axum::Json(said)).into_response();
        if self == Refused::Busy {
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        r
    }
}

/// What the route's answer waits for: the body's room, and why it wasn't read to its end.
#[derive(Default)]
struct Shared {
    kept: Mutex<Option<(Hold, Place)>>,
    refused: Mutex<Option<Refused>>,
}

pub async fn count(State(u): State<Arc<Unknown>>, req: Request, next: Next) -> Response {
    if !u.counts(&req) {
        return next.run(req).await;
    }
    let (who, oauth) = (from((u.ip)(&req)), req.uri().path().starts_with("/v1/access/oauth/"));
    let shared = Arc::new(Shared::default());
    let req = req.map(|body| {
        let left = body.size_hint().exact();
        let reads = Reads { of: u, who, body, room: None, has: 0, read: 0, began: Instant::now(), shared: shared.clone() };
        Body::new(Arriving { now: Now::Waits(Box::new(reads)), left })
    });
    let answer = next.run(req).await;
    // (The route has made of it what it does of a body that breaks off.)
    let refused = shared.refused.lock().take();
    refused.map_or(answer, |refused| refused.answer(oauth))
}

struct Reads {
    of: Arc<Unknown>,
    who: Who,
    body: Body,
    /// Of all unknown callers' part, and of the node's room.
    room: Option<(Hold, Place)>,
    has: usize,
    read: usize,
    began: Instant,
    shared: Arc<Shared>,
}

impl Reads {
    async fn next(&mut self) -> Result<Option<Frame<Bytes>>, Refused> {
        let until = if self.read < BEGINNING { self.began + BEGINS_BY } else { arrives_by(self.began, self.read) };
        let frame = tokio::select! {
            () = async { match &self.room { Some((_, place)) => place.told().await, None => std::future::pending().await } } => return Err(Refused::Busy),
            frame = tokio::time::timeout_at(until, self.body.frame()) => frame,
        };
        let frame = match frame {
            Err(_) => return Err(Refused::Late),
            Ok(None) => return Ok(None),
            Ok(Some(Err(_))) => return Err(Refused::Broken),
            Ok(Some(Ok(frame))) => frame,
        };
        if let Some(data) = frame.data_ref() {
            // (By what has arrived: who only says that much is coming takes nobody's room.)
            let all = self.read + data.len();
            if all > self.has {
                self.grow(all.max((2 * self.has).min(EACH)).max(SHORT)).await?;
            }
            self.read = all;
            self.room.iter().for_each(|(_, place)| place.read(all));
        }
        Ok(Some(frame))
    }

    async fn grow(&mut self, size: usize) -> Result<(), Refused> {
        if size > EACH {
            return Err(Refused::TooLarge);
        }
        let (more, until) = (size - self.has, Instant::now() + WAITS);
        // Of all unknown callers' part first and then of the node's, always.
        match &mut self.room {
            Some((part, place)) => {
                let grown = part.wait_more(more, until).await?;
                part.join(grown);
                self.of.room.more(place, more, until).await?;
            }
            none => {
                let part = self.of.all.wait(&self.who, more, until).await?;
                *none = Some((part, self.of.room.arriving(&self.who, more, until).await?));
            }
        }
        self.has = size;
        Ok(())
    }
}

impl Drop for Reads {
    fn drop(&mut self) {
        // The route has the bytes still.
        *self.shared.kept.lock() = self.room.take();
    }
}

type Read = (Box<Reads>, Result<Option<Frame<Bytes>>, Refused>);

enum Now {
    Waits(Box<Reads>),
    Reads(BoxFuture<'static, Read>),
    Over,
}

/// A body that takes its room as it's read.
struct Arriving {
    now: Now,
    /// How much is to come, where that was said.
    left: Option<u64>,
}

impl http_body::Body for Arriving {
    type Data = Bytes;
    type Error = Refused;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Refused>>> {
        let mut reads = match std::mem::replace(&mut self.now, Now::Over) {
            Now::Over => return Poll::Ready(None),
            Now::Reads(reads) => reads,
            Now::Waits(mut of) => Box::pin(async move {
                let got = of.next().await;
                (of, got)
            }),
        };
        let Poll::Ready((of, got)) = reads.as_mut().poll(cx) else {
            self.now = Now::Reads(reads);
            return Poll::Pending;
        };
        match got {
            Ok(Some(frame)) => {
                let n = frame.data_ref().map_or(0, Bytes::len) as u64;
                self.left = self.left.map(|left| left.saturating_sub(n));
                self.now = Now::Waits(of);
                Poll::Ready(Some(Ok(frame)))
            }
            Ok(None) => Poll::Ready(None),
            Err(refused) => {
                *of.shared.refused.lock() = Some(refused);
                Poll::Ready(Some(Err(refused)))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(self.now, Now::Over)
    }

    fn size_hint(&self) -> SizeHint {
        self.left.map_or_else(SizeHint::default, SizeHint::with_exact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::post;
    use futures::StreamExt;
    use tower::ServiceExt;

    const MB: usize = 1 << 20;

    fn access(route: &str) -> Access {
        match route {
            "/login" | "/hook" | "/v1/access/oauth/token" => Access::Public(""),
            "/accounts/{*rest}" | "/git/{*rest}" => Access::Product(""),
            "/secrets" => Access::UserOrCredential(""),
            TENANTS | "/streams" => Access::Credential(""),
            _ => Access::User(""),
        }
    }

    /// Routes that read their body (and say how much of the room is taken then), and one that doesn't.
    fn routes(room: &Arc<Room>) -> Router {
        let of = room.clone();
        let reads = move |b: Bytes| async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            format!("{} {}", b.len(), of.held())
        };
        Router::new()
            .route("/login", post(reads.clone()))
            .route("/accounts/{*rest}", post(reads.clone()))
            .route("/git/{*rest}", post(reads.clone()))
            .route("/secrets", post(reads.clone()))
            .route(TENANTS, post(reads.clone()))
            .route("/streams", post(reads.clone()))
            .route("/v1/access/oauth/token", post(reads.clone()))
            .route("/user", post(reads))
            .route("/hook", post(|| async { "" }))
            .layer(axum::middleware::from_fn_with_state(Unknown::new(room, access, |req| req.extensions().get::<roll_auth::ClientIp>().map(|ip| ip.0)), count))
    }

    async fn send(to: &Router, path: &str, ip: &str, body: Body) -> (u16, String) {
        let mut req = Request::post(path).body(body).unwrap();
        req.extensions_mut().insert(roll_auth::ClientIp(ip.parse().unwrap()));
        let r = to.clone().oneshot(req).await.unwrap();
        let status = r.status().as_u16();
        (status, String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
    }

    /// `first` bytes, and then nothing any more.
    fn stops(first: usize) -> Body {
        Body::from_stream(futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from(vec![b' '; first]))]).chain(futures::stream::pending()))
    }

    /// A body is counted while its route has it, where nobody knows whose it is, and only if the route reads it.
    #[tokio::test(start_paused = true)]
    async fn a_body_is_counted_while_its_route_has_it() {
        let room = Room::new(0);
        let to = routes(&room);
        assert_eq!(send(&to, "/login", "192.0.2.1", Body::from("x")).await, (200, format!("1 {SHORT}")));
        assert_eq!(send(&to, "/accounts/signin", "192.0.2.1", Body::from(vec![0; MB])).await, (200, format!("{MB} {MB}")));
        for path in ["/secrets", TENANTS] {
            assert_eq!(send(&to, path, "192.0.2.1", Body::from("x")).await, (200, format!("1 {SHORT}")), "{path}");
        }
        for path in ["/user", "/streams", "/git/a", "/login"] {
            let body = if path == "/login" { Body::empty() } else { Body::from("x") };
            assert!(send(&to, path, "192.0.2.1", body).await.1.ends_with(" 0"), "{path}");
        }
        assert_eq!(send(&to, "/hook", "192.0.2.1", stops(MB)).await, (200, String::new()));
        // Whoever is known, or calls a daemon that asks nobody, is counted elsewhere, however much they send.
        let (mut operator, mut open) = (axum::http::Extensions::new(), axum::http::Extensions::new());
        operator.insert(roll_auth::Operator);
        open.insert(roll_auth::Unheld);
        for ext in [operator, open] {
            let mut known = Request::post("/secrets").body(Body::from("x")).unwrap();
            known.extensions_mut().extend(ext);
            let r = to.clone().oneshot(known).await.unwrap().into_body().collect().await.unwrap().to_bytes();
            assert_eq!((&r[..], room.held()), (&b"1 0"[..], 0));
        }
        // The route's own limit holds as it did, and one that never ends is over in time.
        assert_eq!(send(&to, "/login", "192.0.2.1", Body::from(vec![0; 3 * MB])).await.0, 413);
        let began = Instant::now();
        assert_eq!(send(&to, "/login", "192.0.2.1", stops(100)).await.0, 408);
        assert_eq!((began.elapsed().as_secs(), room.held()), (20, 0));
        let began = Instant::now();
        let (status, said) = send(&to, "/v1/access/oauth/token", "192.0.2.1", stops(100 << 10)).await;
        assert!(status == 408 && said.contains(r#""error":"invalid_request""#) && began.elapsed().as_secs() == 63, "{said} {:?}", began.elapsed());
    }

    /// However many send, from however many addresses: together they have a small part of the room, and one of a few bytes comes
    /// through all the same. An address has its own part, whoever of an IPv6 network it is.
    #[tokio::test(start_paused = true)]
    async fn all_unknown_callers_together_have_a_small_part() {
        let room = Room::of_memory(3800 * MB);
        let to = routes(&room);
        let many: Vec<_> = (0..200)
            .map(|n| {
                let to = to.clone();
                tokio::spawn(async move { send(&to, "/login", &format!("192.0.2.{n}"), stops(MB)).await.0 })
            })
            .collect();
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(room.held() > 10 * MB && room.held() <= room.size() / PART, "{}", room.held());
        assert_eq!(send(&to, "/login", "198.51.100.1", Body::from("x")).await.0, 200);
        for one in many {
            assert!([503, 408].contains(&one.await.unwrap()));
        }
        assert_eq!(room.held(), 0);
        // A line at home has 256 /64s or more: they have as much together as one address.
        let one: Vec<_> = (0..300)
            .map(|n| {
                let to = to.clone();
                tokio::spawn(async move { send(&to, "/login", &format!("2001:db8:0:{n:x}::1"), stops(if n < 12 { MB } else { 20 << 10 })).await.0 })
            })
            .collect();
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(room.held() <= EACH, "{}", room.held());
        assert_eq!(send(&to, "/login", "2001:db8:1::1", Body::from(vec![0; MB])).await.0, 200, "another /48");
        one.iter().for_each(|o| o.abort());
    }
}
