//! Image optimization (docs/apps/README.md, "Image optimization"; Vercel's and Netlify's image
//! CDN, Next.js's `/_next/image`): `GET /__roll/image?url=/hero.jpg&w=640&q=75` on an
//! environment's own host answers that image of the environment's, resized to a width from
//! [`WIDTHS`] and encoded as WebP when the visitor accepts it (AVIF, JPEG or PNG with `f=`), by
//! roll storage's engine (`s3_image`: no I/O, bounded input and pixels, metadata dropped).
//!
//! The source is fetched in process the way the visitor's own request for it would be: through
//! the environment's proxy with the visitor's headers, so its gates (access, allow list,
//! firewall, rate limit) hold and a static site's files and an app's answers both work. Only a
//! path of the environment's own (`/…`, never a URL elsewhere), so it can't be made to fetch
//! another host.
//!
//! **What's kept** on the node ([`Images`]) is the work, under what was worked on: the environment, the
//! source's bytes and the plan. Whoever is answered with the same bytes gets the same image, and nobody
//! gets one of bytes the app didn't just give them. When the source is the same for every visitor
//! ([`for_everyone`]), its address (the live deployment, so a deploy changes it, the host, the path and
//! the plan) leads there too, and only the gates are asked. What the app marks `no-store` isn't kept.
//!
//! **What's under way** is bounded, as anybody who visits a site can ask for it: a request that waits
//! holds no image, sources are read within [`SOURCES_KIB`], [`turns`] transforms run at once, one of
//! them an environment's, and what's made is within [`MADE_BYTES`] until its last visitor has it. Past
//! that, or after [`WAIT`], it's a 503 with `Retry-After`. A turn ends with its work, whether or not its
//! visitor is still there.

use crate::Apps;
use crate::flow;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::hash::Hash;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

/// Its path on every environment's host.
pub const PATH: &str = "/__roll/image";
/// The widths it makes (Next.js's device and image sizes, up to the engine's largest side).
pub const WIDTHS: [u32; 16] = [16, 32, 48, 64, 96, 128, 256, 384, 640, 750, 828, 1080, 1200, 1920, 2048, 2500];
/// What's kept on a node, in bytes.
pub const CACHE_BYTES: usize = 64 << 20;
/// One image larger than this isn't kept (it's still answered).
const KEEP_AT_MOST: usize = 8 << 20;
/// The addresses that lead to a kept image.
const ADDRESSES: usize = 20_000;
/// All that's made and still there, kept or on its way to a visitor: a node's, and an environment's.
const MADE_BYTES: [usize; 2] = [128 << 20, 64 << 20];
/// Requests under way until their image is made: a node's, and an environment's. A page's pictures are
/// asked for all at once, by many visitors after a deploy, and one that waits costs next to nothing.
const ASKS: [usize; 2] = [8192, 4096];
/// Sources asked for at once.
const SOURCES: [usize; 2] = [64, 16];
/// Sources in memory, in KiB, from their first byte until their image is made.
const SOURCES_KIB: [usize; 2] = [128 << 10, 32 << 10];
/// The largest image, unpacked: 50 megapixels with transparency have 200 MB.
const UNPACKED: u64 = 256 << 20;
/// How long a source's bytes may take. (Until it answers it has as long as a request waits, at least this: it may sleep.)
const SOURCE_WITHIN: Duration = Duration::from_secs(30);
/// How long a request waits for its turn: less than what's in front of a node does for an answer.
const WAIT: Duration = Duration::from_secs(50);
/// How an image goes out: what its visitor doesn't take holds memory.
const OUT: (Duration, Duration) = (Duration::from_secs(30), Duration::from_secs(300));
/// The quality when none is asked (Next.js's).
const DEFAULT_QUALITY: u8 = 75;

/// Transforms at once on a node (each is CPU work on rolld's own blocking pool): half its processors,
/// two at most.
fn turns() -> usize {
    (std::thread::available_parallelism().map_or(2, |n| n.get()) / 2).clamp(1, 2)
}

/// An image that was made, and what it is.
#[derive(Clone)]
struct Made {
    bytes: Bytes,
    content_type: &'static str,
}

/// How an answer may be kept by others.
#[derive(Clone)]
struct Says {
    cache_control: HeaderValue,
    vary: Vec<HeaderValue>,
    /// Its source said that it's everyone's ([`said_so`]).
    said: bool,
}

/// Counts that end when nobody has one: a node's, and each environment's.
#[derive(Default)]
struct Counts {
    all: usize,
    envs: HashMap<String, usize>,
}

impl Counts {
    fn add(&mut self, env: &str, n: usize, [all, one]: [usize; 2]) -> bool {
        let its = self.envs.get(env).copied().unwrap_or(0);
        if self.all + n > all || its + n > one {
            return false;
        }
        self.all += n;
        *self.envs.entry(env.to_string()).or_default() += n;
        true
    }

    fn sub(&mut self, env: &str, n: usize) {
        self.all -= n;
        if let Some(its) = self.envs.get_mut(env) {
            *its -= n;
            if *its == 0 {
                self.envs.remove(env);
            }
        }
    }
}

/// Something one has at a time, each of its own name, that is there while somebody has it or waits.
struct Ones<K>(Mutex<HashMap<K, Arc<tokio::sync::Mutex<()>>>>);

impl<K: Clone + Eq + Hash> Ones<K> {
    async fn one(self: &Arc<Self>, key: K) -> One<K> {
        let its = self.0.lock().entry(key.clone()).or_default().clone();
        // (Made before it waits: a visitor who leaves the line takes the name along.)
        let mut one = One { ones: self.clone(), key, its: Some(its.clone()), held: None };
        one.held = Some(its.lock_owned().await);
        one
    }
}

struct One<K: Clone + Eq + Hash> {
    ones: Arc<Ones<K>>,
    key: K,
    its: Option<Arc<tokio::sync::Mutex<()>>>,
    held: Option<OwnedMutexGuard<()>>,
}

impl<K: Clone + Eq + Hash> Drop for One<K> {
    fn drop(&mut self) {
        let mut all = self.ones.0.lock();
        drop(self.held.take());
        drop(self.its.take());
        // (The map's own is the last.)
        if all.get(&self.key).is_some_and(|l| Arc::strong_count(l) == 1) {
            all.remove(&self.key);
        }
    }
}

/// So many at once: a node's, and each environment's, whose own wait for its own first.
struct Shares {
    all: Arc<Semaphore>,
    envs: Mutex<HashMap<String, Arc<Semaphore>>>,
    one: usize,
}

struct Share {
    of: Arc<Shares>,
    env: String,
    held: Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)>,
}

impl Shares {
    fn new([all, one]: [usize; 2]) -> Arc<Shares> {
        Arc::new(Shares { all: Arc::new(Semaphore::new(all)), envs: Mutex::default(), one })
    }

    async fn take(self: &Arc<Self>, env: &str, n: usize) -> Share {
        let its = self.envs.lock().entry(env.to_string()).or_insert_with(|| Arc::new(Semaphore::new(self.one))).clone();
        let mut share = Share { of: self.clone(), env: env.to_string(), held: None };
        let its = its.acquire_many_owned(n as u32).await.expect("never closed");
        let all = self.all.clone().acquire_many_owned(n as u32).await.expect("never closed");
        share.held = Some((its, all));
        share
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        let mut envs = self.of.envs.lock();
        self.held = None;
        // (Nobody has one, and nobody waits: whoever waits holds the semaphore itself.)
        if envs.get(&self.env).is_some_and(|s| Arc::strong_count(s) == 1) {
            envs.remove(&self.env);
        }
    }
}

/// The images made on this node, and what's under way.
pub struct Images {
    kept: Mutex<Keeping>,
    made: Mutex<Counts>,
    asks: Mutex<Counts>,
    asked: Arc<Shares>,
    sources: Arc<Shares>,
    turns: Arc<Semaphore>,
    addresses: Arc<Ones<String>>,
    works: Arc<Ones<String>>,
    envs: Arc<Ones<String>>,
}

/// Kept images by what they were made of, the newest last, within [`CACHE_BYTES`]; and the addresses
/// that lead to one.
#[derive(Default)]
struct Keeping {
    made: HashMap<String, Made>,
    order: VecDeque<String>,
    bytes: usize,
    at: HashMap<String, (String, Says)>,
}

impl Default for Images {
    fn default() -> Self {
        Images {
            kept: Mutex::default(),
            made: Mutex::default(),
            asks: Mutex::default(),
            asked: Shares::new(SOURCES),
            sources: Shares::new(SOURCES_KIB),
            turns: Arc::new(Semaphore::new(turns())),
            addresses: Arc::new(Ones(Mutex::default())),
            works: Arc::new(Ones(Mutex::default())),
            envs: Arc::new(Ones(Mutex::default())),
        }
    }
}

/// A request's place until its image is made.
struct Ask(Arc<Images>, String);

impl Drop for Ask {
    fn drop(&mut self) {
        self.0.asks.lock().sub(&self.1, 1);
    }
}

/// An image's bytes, counted for as long as they're anywhere.
struct Counted {
    bytes: Vec<u8>,
    images: Arc<Images>,
    env: String,
}

impl AsRef<[u8]> for Counted {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.images.made.lock().sub(&self.env, self.bytes.len());
    }
}

impl Images {
    fn ask(self: &Arc<Self>, env: &str) -> Option<Ask> {
        self.asks.lock().add(env, 1, ASKS).then(|| Ask(self.clone(), env.to_string()))
    }

    /// The kept image an address leads to. Who may be somebody to the app (`known`) only gets what it said
    /// is everyone's: strangers may have been shown another.
    fn at(&self, address: &str, known: bool) -> Option<(Made, Says)> {
        let mut g = self.kept.lock();
        let (work, says) = g.at.get(address).filter(|(_, says)| says.said || !known).cloned()?;
        let made = g.made.get(&work).cloned();
        if made.is_none() {
            g.at.remove(address);
        }
        Some((made?, says))
    }

    fn get(&self, work: &str) -> Option<Made> {
        self.kept.lock().made.get(work).cloned()
    }

    /// From now on `address` leads to what was made of `work`, if that's kept.
    fn lead(&self, address: &str, work: &str, says: &Says) {
        let mut g = self.kept.lock();
        if !g.made.contains_key(work) {
            return;
        }
        if g.at.len() >= ADDRESSES {
            let Keeping { made, at, .. } = &mut *g;
            at.retain(|_, (w, _)| made.contains_key(w));
            if at.len() >= ADDRESSES {
                at.clear();
            }
        }
        g.at.insert(address.to_string(), (work.to_string(), says.clone()));
    }

    fn put(&self, work: String, m: Made) {
        if m.bytes.len() > KEEP_AT_MOST {
            return;
        }
        let mut gone = Vec::new();
        let mut g = self.kept.lock();
        g.bytes += m.bytes.len();
        match g.made.insert(work.clone(), m) {
            Some(old) => {
                g.bytes -= old.bytes.len();
                gone.push(old);
            }
            None => g.order.push_back(work),
        }
        while g.bytes > CACHE_BYTES {
            let Some(old) = Self::oldest(&mut g, |_| true) else { break };
            gone.push(old);
        }
        // (Let go outside the lock.)
        drop(g);
        drop(gone);
    }

    /// The oldest kept image that's `of`, no longer kept.
    fn oldest(g: &mut Keeping, of: impl Fn(&str) -> bool) -> Option<Made> {
        let i = g.order.iter().position(|k| of(k))?;
        let old = g.order.remove(i).and_then(|k| g.made.remove(&k))?;
        g.bytes -= old.bytes.len();
        Some(old)
    }

    /// `bytes` as an image of `env`'s. What's kept goes for it: its own first, and others' only when it's
    /// the node that's full. None when all that there may be is on its way to visitors.
    fn count(self: &Arc<Self>, env: &str, mut bytes: Vec<u8>) -> Option<Bytes> {
        bytes.shrink_to_fit();
        let its = format!("{env} ");
        loop {
            let others = {
                let mut made = self.made.lock();
                if made.add(env, bytes.len(), MADE_BYTES) {
                    break;
                }
                made.envs.get(env).copied().unwrap_or(0) + bytes.len() <= MADE_BYTES[1]
            };
            let mut g = self.kept.lock();
            let old = Self::oldest(&mut g, |k| k.starts_with(&its)).or_else(|| others.then(|| Self::oldest(&mut g, |_| true))?);
            drop(g);
            old?;
        }
        Some(Bytes::from_owner(Counted { bytes, images: self.clone(), env: env.to_string() }))
    }
}

/// Why there's no image, and what that's answered with: the status, the words, and when to come back.
struct No(StatusCode, String, Option<HeaderValue>);

impl No {
    fn because(status: StatusCode, why: &str) -> No {
        No(status, why.to_string(), None)
    }

    /// More is asked for than a node makes at once.
    fn busy() -> No {
        No(StatusCode::SERVICE_UNAVAILABLE, "too many images are being made; try again in a moment".into(), Some(HeaderValue::from_static("5")))
    }

    /// The source's path answered something else. (One that says when to come back says it here too: its
    /// service moves, or is in maintenance.)
    fn source(src: &Response) -> No {
        let (status, after) = (src.status(), src.headers().get(header::RETRY_AFTER).filter(|_| src.status() == StatusCode::SERVICE_UNAVAILABLE));
        No(if status.is_server_error() && after.is_none() { StatusCode::BAD_GATEWAY } else { status }, format!("the image's path answered {}", status.as_u16()), after.cloned())
    }
}

impl From<s3_image::ImageError> for No {
    fn from(e: s3_image::ImageError) -> No {
        let status = match e {
            s3_image::ImageError::InvalidParams(_) => StatusCode::BAD_REQUEST,
            s3_image::ImageError::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            s3_image::ImageError::Unsupported(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            s3_image::ImageError::Corrupt(_) => StatusCode::UNPROCESSABLE_ENTITY,
            s3_image::ImageError::Timeout => StatusCode::GATEWAY_TIMEOUT,
            s3_image::ImageError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        No(status, e.to_string(), None)
    }
}

impl IntoResponse for No {
    fn into_response(self) -> Response {
        let mut r = answer(self.0, &self.1);
        if let Some(after) = self.2 {
            r.headers_mut().insert(header::RETRY_AFTER, after);
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        r
    }
}

/// `f`, unless it takes past `until`.
async fn by<T>(until: Instant, f: impl Future<Output = T>) -> Result<T, No> {
    tokio::time::timeout_at(until.into(), f).await.map_err(|_| No::busy())
}

fn answer(status: StatusCode, text: &str) -> Response {
    (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text.to_string()).into_response()
}

/// What a request asks: the path, the width, the quality and the format.
pub(crate) fn parse(query: &str) -> Result<(String, s3_image::Params), String> {
    let (mut url, mut w, mut q, mut f) = (None, None, None, None);
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match k.as_ref() {
            "url" => url = Some(v.into_owned()),
            "w" => w = Some(v.parse::<u32>().map_err(|_| "w is a width".to_string())?),
            "q" => q = Some(v.parse::<u8>().map_err(|_| "q is a quality, 20–100".to_string())?),
            "f" => f = Some(v.into_owned()),
            other => return Err(format!("{other} isn't a parameter (url, w, q, f)")),
        }
    }
    let url = url.ok_or("url is the image's path on this host (/hero.jpg)")?;
    // A path of its own, never another host (`//evil`, `https://…`) nor roll's own paths.
    if !url.starts_with('/') || url.starts_with("//") || url.starts_with("/__roll/") || url.contains('\\') || url.len() > 2000 || url.chars().any(char::is_control) {
        return Err("url is the image's path on this host (/hero.jpg)".into());
    }
    let w = w.ok_or("w is the width to make")?;
    if !WIDTHS.contains(&w) {
        return Err(format!("w is one of {}", WIDTHS.map(|n| n.to_string()).join(", ")));
    }
    let q = q.unwrap_or(DEFAULT_QUALITY);
    if !(s3_image::MIN_QUALITY..=s3_image::MAX_QUALITY).contains(&q) {
        return Err("q is a quality, 20–100".into());
    }
    let format = match f.as_deref() {
        None | Some("auto") => s3_image::Format::Auto,
        Some("webp") => s3_image::Format::Webp,
        Some("avif") => s3_image::Format::Avif,
        Some("jpeg" | "jpg") => s3_image::Format::Jpeg,
        Some("png") => s3_image::Format::Png,
        Some(_) => return Err("f is auto, webp, avif, jpeg or png".into()),
    };
    Ok((url, s3_image::Params { width: Some(w), height: None, resize: s3_image::Resize::Cover, quality: Some(q), format }))
}

/// The visitor's own request for the source at `url`: its gates, its cookies.
fn source(req: &Request, url: &str) -> Option<Request> {
    let mut inner = Request::builder().method(Method::GET).uri(url);
    for (k, v) in req.headers() {
        if !matches!(k.as_str(), "accept" | "accept-encoding" | "range" | "if-none-match" | "if-modified-since" | "content-length") {
            inner = inner.header(k, v);
        }
    }
    let mut inner = inner.header(header::ACCEPT, "image/*").header(header::ACCEPT_ENCODING, "identity").body(Body::empty()).ok()?;
    if let Some(c) = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>() {
        inner.extensions_mut().insert(*c);
    }
    Some(inner)
}

/// The words of an answer's lists (`Cache-Control: max-age=60` has `max-age`); one that can't be read says `private`.
fn says(h: &HeaderMap, names: &[&str]) -> Vec<String> {
    let all = names.iter().flat_map(|n| h.get_all(*n)).map(|v| v.to_str().unwrap_or("private").to_ascii_lowercase());
    all.flat_map(|v| v.split(',').map(|d| d.split('=').next().unwrap_or("").trim().to_string()).collect::<Vec<_>>()).collect()
}

/// Whether a request tells its app who asks.
fn tells_who(asked: &HeaderMap) -> bool {
    asked.contains_key(header::COOKIE) || asked.contains_key(header::AUTHORIZATION)
}

/// Whether an answer says itself that it's everyone's: `public`, or a shared cache's own age.
fn said_so(h: &HeaderMap) -> bool {
    says(h, &["cache-control"]).iter().any(|d| d == "public") || crate::resp_cache::policy(h).is_some()
}

/// Whether what's made of a source is the same for every visitor, as far as its answer (`h`) says: one
/// that says `private`, `no-store` or `no-cache`, sets a cookie, or varies by anything but the format
/// isn't. Asked for by somebody it may know (`asked`: the request's headers), it has to say that it is.
fn for_everyone(asked: &HeaderMap, h: &HeaderMap) -> bool {
    let its_own = says(h, &["cache-control", "cdn-cache-control"]).iter().any(|d| matches!(d.as_str(), "private" | "no-store" | "no-cache"));
    let varies = says(h, &["vary"]).iter().any(|n| !matches!(n.as_str(), "" | "accept" | "accept-encoding" | "origin" | "access-control-request-method" | "access-control-request-headers"));
    !its_own && !varies && !h.contains_key(header::SET_COOKIE) && (!tells_who(asked) || said_so(h))
}

/// `GET /__roll/image?…` on `env`'s host.
pub(crate) async fn serve(apps: Arc<Apps>, service: String, env: String, req: Request) -> Response {
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return answer(StatusCode::METHOD_NOT_ALLOWED, "an image is a GET");
    }
    let (url, params) = match parse(req.uri().query().unwrap_or("")) {
        Ok(p) => p,
        Err(why) => return answer(StatusCode::BAD_REQUEST, &why),
    };
    let accept = req.headers().get(header::ACCEPT).and_then(|v| v.to_str().ok()).map(str::to_string);
    let plan = params.resolve(accept.as_deref());
    let Some(inner) = source(&req, &url) else {
        return answer(StatusCode::BAD_REQUEST, "url is the image's path on this host (/hero.jpg)");
    };
    // A deploy is another address: what was made from the old one's files is never answered again.
    // (And an app may answer each of its hosts with pictures of its own.)
    let (sid, e) = (service.clone(), env.clone());
    let live = apps.db(move |s| s.environment(&sid, &e)).await.ok().and_then(|r| r.active).unwrap_or_default();
    let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    let address = digest([service.as_bytes(), env.as_bytes(), live.as_bytes(), host.as_bytes(), url.as_bytes(), plan.key().as_bytes()]);
    let at = At { images: apps.images.clone(), key: crate::env_key(&service, &env), apps, service, env, live, plan, address };
    let asked_with = req.into_parts().0.headers;
    at.answer(&asked_with, inner).await.unwrap_or_else(No::into_response)
}

/// A digest of `parts`, each told from the next.
fn digest<const N: usize>(parts: [&[u8]; N]) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    let mut d = Sha256::new();
    for p in parts {
        d.update((p.len() as u64).to_le_bytes());
        d.update(p);
    }
    hex::encode(d.finalize())
}

/// One image asked for: what of, and how.
struct At {
    apps: Arc<Apps>,
    images: Arc<Images>,
    service: String,
    env: String,
    /// `service/env`.
    key: String,
    /// Its live deployment.
    live: String,
    plan: s3_image::Plan,
    address: String,
}

impl At {
    async fn answer(self, asked_with: &HeaderMap, mut inner: Request) -> Result<Response, No> {
        let ask = self.images.ask(&self.key).ok_or_else(No::busy)?;
        let until = Instant::now() + WAIT;
        let known = tells_who(asked_with);
        let (mut kept, mut first, mut asked) = (self.images.at(&self.address, known), None, None);
        if kept.is_none() {
            // Who asks for the same address waits for the one who asked first. (Not who may be somebody to the app:
            // what the one before gets is mostly no one else's. Their images are made once all the same, by their bytes.)
            if !known {
                first = Some(by(until, self.images.addresses.one(self.address.clone())).await?);
            }
            asked = Some(by(until, self.images.asked.take(&self.key, 1)).await?);
            // (Made meanwhile.)
            kept = self.images.at(&self.address, known);
            if kept.is_some() {
                (first, asked) = (None, None);
            }
        }
        crate::public::mark_ask(&mut inner, kept.is_some());
        let within = until.max(Instant::now() + SOURCE_WITHIN);
        let slow = |_| No::because(StatusCode::GATEWAY_TIMEOUT, "the image's path took too long");
        let src = tokio::time::timeout_at(within.into(), crate::public::serve(self.apps.clone(), self.service.clone(), self.env.clone(), None, inner)).await.map_err(slow)?;
        // Only this says that the kept one may go out. Any other answer is the source's, as if none were kept.
        if let (Some((made, out)), StatusCode::NO_CONTENT) = (kept, src.status()) {
            let mut made = respond(made, out, "hit");
            // (Kept before the environment closed: no longer everyone's.)
            if says(src.headers(), &["cache-control"]).iter().any(|d| d == "private") {
                crate::public::visitors_own(made.headers_mut());
            }
            return Ok(made);
        }
        if src.status() != StatusCode::OK {
            return Err(No::source(&src));
        }
        if asked.is_none() {
            asked = Some(by(until, self.images.asked.take(&self.key, 1)).await?);
        }
        let is_image = src.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("image/"));
        if !is_image {
            return Err(No::because(StatusCode::UNSUPPORTED_MEDIA_TYPE, "the url isn't an image (its Content-Type isn't image/*)"));
        }
        // Its address leads to it where the deployment that's in that says that it answers everybody alike. (An older
        // node says nothing, and while a deploy goes live, or for a page from before it, an earlier one answers.)
        let alike = src.headers().get(crate::public::ALIKE).is_some_and(|d| d.as_bytes() == self.live.as_bytes());
        let shared = alike && for_everyone(asked_with, src.headers());
        if !shared {
            first = None;
        }
        let keep = !says(src.headers(), &["cache-control"]).iter().any(|d| d == "no-store");
        // The source's own caching (a site's files are its); else a minute, in others' caches too when it's everyone's.
        let cache_control = src.headers().get(header::CACHE_CONTROL).cloned().unwrap_or_else(|| HeaderValue::from_static(if shared { "public, max-age=60" } else { "private, max-age=60" }));
        let mut vary: Vec<HeaderValue> = if shared { Vec::new() } else { src.headers().get_all(header::VARY).iter().cloned().collect() };
        if self.plan.negotiated {
            vary.push(HeaderValue::from_static("Accept"));
        }
        let out = Says { cache_control, vary, said: said_so(src.headers()) };
        // Its bytes, once there's room for them.
        let limits = s3_image::Limits { max_alloc: UNPACKED, ..Default::default() };
        let too_large = || No::because(StatusCode::PAYLOAD_TOO_LARGE, "the image is over 25 MiB");
        let long = src.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<usize>().ok()).unwrap_or(limits.max_input_bytes);
        if long > limits.max_input_bytes {
            return Err(too_large());
        }
        let room = by(until, self.images.sources.take(&self.key, long.div_ceil(1024).max(1))).await?;
        let within = Instant::now() + SOURCE_WITHIN;
        let body = match tokio::time::timeout_at(within.into(), http_body_util::BodyExt::collect(http_body_util::Limited::new(src.into_body(), long))).await.map_err(slow)? {
            Ok(b) => b.to_bytes(),
            Err(e) if e.is::<http_body_util::LengthLimitError>() => return Err(too_large()),
            Err(_) => return Err(No::because(StatusCode::BAD_GATEWAY, "the image's path broke off")),
        };
        drop(asked);
        let work = format!("{} {}", self.key, steps::aside(|| digest([&body, self.plan.key().as_bytes()])));
        let kept = |images: &Images| {
            let made = images.get(&work).filter(|_| keep)?;
            if shared {
                images.lead(&self.address, &work, &out);
            }
            Some(made)
        };
        if let Some(made) = kept(&self.images) {
            return Ok(respond(made, out, "hit"));
        }
        // One at a time of the same work, then of an environment, then of the node.
        let one = by(until, self.images.works.one(work.clone())).await?;
        if let Some(made) = kept(&self.images) {
            return Ok(respond(made, out, "hit"));
        }
        let its = by(until, self.images.envs.one(self.key.clone())).await?;
        let turn = by(until, self.images.turns.clone().acquire_owned()).await?.expect("never closed");
        // All of it ends with the work, which goes on when its visitor has left, and is put away there.
        let (images, plan, key, address, its_out) = (self.images.clone(), self.plan, self.key.clone(), self.address.clone(), out.clone());
        let made = tokio::task::spawn_blocking(move || {
            let _until_done = (ask, first, room, one, its, turn);
            let (bytes, content_type) = match s3_image::transform(&body, &plan, &limits)? {
                s3_image::Rendered::Image { bytes, format, .. } => (bytes, format.content_type()),
                // An animated image without a format asked: as it is.
                s3_image::Rendered::Original { format } => (body.into(), format.content_type()),
            };
            let made = Made { bytes: images.count(&key, bytes).ok_or_else(No::busy)?, content_type };
            if keep {
                images.put(work.clone(), made.clone());
                if shared {
                    images.lead(&address, &work, &its_out);
                }
            }
            Ok::<_, No>(made)
        });
        let made = made.await.map_err(|_| No::because(StatusCode::INTERNAL_SERVER_ERROR, "the image couldn't be made"))??;
        Ok(respond(made, out, "miss"))
    }
}

fn respond(m: Made, out: Says, cache: &'static str) -> Response {
    let (len, pace) = (m.bytes.len() as u64, flow::Pace { pause: OUT.0, until: Some(Instant::now() + OUT.1) });
    let mut r = Response::new(flow::pass(flow::pieces(m.bytes), len, pace, |_, _| {}));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(m.content_type));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::CACHE_CONTROL, out.cache_control);
    if says(h, &["cache-control"]).iter().any(|d| d == "private") {
        crate::public::visitors_own(h);
    }
    for v in out.vary {
        h.append(header::VARY, v);
    }
    h.insert("x-roll-image", HeaderValue::from_static(cache));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_its_own_paths_and_listed_widths() {
        assert!(parse("url=%2Fhero.jpg&w=640").is_ok());
        assert_eq!(parse("url=/a.png&w=640&q=50&f=avif").unwrap().1.format, s3_image::Format::Avif);
        for bad in ["url=//evil.example/a.png&w=640", "url=https://evil.example/a.png&w=640", "url=/__roll/image&w=640", "url=/a.png&w=641", "url=/a.png", "w=640", "url=/a.png&w=640&q=5", "url=/a.png&w=640&f=gif", "url=/a.png&w=640&x=1"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn what_is_made_stays_within_its_bytes() {
        let i = Arc::new(Images::default());
        let out = Says { cache_control: HeaderValue::from_static("public"), vary: Vec::new(), said: false };
        let make = |env: &str, n: usize, mb: usize| i.count(env, vec![0u8; mb << 20]).map(|bytes| {
            let (work, made) = (format!("{env} {n}"), Made { bytes, content_type: "image/webp" });
            i.put(work.clone(), made.clone());
            i.lead(&format!("at {work}"), &work, &out);
            made.bytes
        });
        for n in 0..20 {
            make("a/production", n, 5).unwrap();
        }
        assert!(i.at("at a/production 0", false).is_none() && i.at("at a/production 19", false).is_some() && i.at("at a/production 19", true).is_none());
        assert!(i.kept.lock().bytes <= CACHE_BYTES && !i.kept.lock().at.contains_key("at a/production 0"));
        assert_eq!(i.made.lock().all, i.kept.lock().bytes, "what isn't kept and nobody has is gone");
        // On its way to visitors it counts, whether it's kept or not, and nobody else's has to go for it.
        let b = make("b/production", 0, 5).unwrap();
        let out: Vec<Bytes> = (0..).map_while(|n| make("a/production", 100 + n, 9)).collect();
        assert_eq!(out.len(), MADE_BYTES[1] / (9 << 20));
        assert!(i.get("b/production 0").is_some() && make("b/production", 1, 9).is_some());
        drop((out, b));
        assert!(make("a/production", 200, 9).is_some());
        drop(make("a/production", 201, 1));
        assert!(i.made.lock().all <= CACHE_BYTES);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_place_is_given_back_however_it_ends() {
        let i = Arc::new(Images::default());
        let soon = || Instant::now() + Duration::from_millis(30);
        let held = (i.ask("a"), i.works.one("w".into()).await, i.sources.take("a", SOURCES_KIB[1]).await);
        assert!(by(soon(), i.works.one("w".into())).await.is_err() && by(soon(), i.sources.take("a", 1)).await.is_err());
        // Another environment's is its own.
        assert!(by(soon(), i.works.one("v".into())).await.is_ok() && by(soon(), i.sources.take("b", 1)).await.is_ok());
        drop(held);
        assert!(by(soon(), i.works.one("w".into())).await.is_ok() && by(soon(), i.sources.take("a", 1)).await.is_ok());
        assert!(i.works.0.lock().is_empty() && i.sources.envs.lock().is_empty() && i.asks.lock().envs.is_empty(), "nothing is left of any");
        let asks: Vec<Ask> = (0..).map_while(|_| i.ask("a")).collect();
        assert!(asks.len() == ASKS[1] && i.ask("b").is_some());
    }
}
