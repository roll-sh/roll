//! What stays open is asked about again (docs/permissions.md, "What's open asks again"). An answer
//! that goes on (`text/event-stream`: a page's news, a log that's followed, a terminal's screen)
//! and a WebSocket outlive the request that opened them, so about every [`EVERY`] it's asked
//! whether the gate would still let whoever opened them in. A no ends them, whichever product's
//! they are.
//!
//! [`watch`] goes right inside the gate ([`crate::check`]), where a request says who it is:
//!
//! - **An event stream** ends by itself: its client asks for it again, as after any cut, and the
//!   gate tells it why not.
//! - **A WebSocket** is its handler's once it's open. The handler finds a [`Stay`] in the request's
//!   extensions, keeps it as long as the socket, ends the socket with it ([`ended`]) and says why.
//!
//! What's asked is what the gate decides: the session, the person, the token with the secret it
//! came with, their rights to the route. Not what a product decides by itself afterwards. A
//! request that isn't a GET (a tool's call, whose answer is a stream) mostly has an end of its own:
//! only whether they're still somebody is asked, and a token that got old in the meantime cuts
//! nothing for [`GOES_ON`].
//!
//! **No answer isn't a no**: it's asked again sooner. But nothing stays open on an old yes: after
//! three times [`EVERY`] without a new one it ends, whatever is slow or away.
//!
//! **What people work in** ([`StillIn::lasts`]: roll apps' shells, commands, tunnels and followed
//! logs) is cut only for what was taken away. A token that ran out ends it [`GOES_ON`] after it was
//! opened, as it does a call, and an old yes holds for ten times [`EVERY`].
//!
//! **One question, however often it's open.** The same person or token with the same thing open in
//! three tabs is asked about once. [`HERE`] questions run at once on a node, and [`THERE`] to each
//! other node that has to be asked: one that hangs holds up what's asked of itself only. Waiting for
//! a place isn't no answer, but an old yes holds for ten times [`EVERY`] at most.
//!
//! **A token of the product's own** (roll code's: an owner's, a bot's) goes past the gate, so what's
//! asked is whether the product would open the same with it again ([`Who::Own`]). Only about an event
//! stream: a WebSocket opened with one (a machine's link) is the product's to end.
//!
//! **A request whose body takes a while** (an upload: minutes, or hours) was let in when it began.
//! Its handler asks once more when everything is there, before it does what the request came for:
//! [`still`]. What's limited in time (a token's end, a rule's hours, temporary rights) counts as
//! when it began, for [`GOES_ON`] at most; what was taken away since counts at once.
//!
//! The operator's own token, an open daemon's caller and a public route's aren't the gate's to take
//! away: nothing is asked. The operator's token changes only when rolld starts again, and nothing
//! stays open then.

use crate::scope::Scope;
use crate::{AgentCall, Approved, BoxFuture, ClientIp, Grant, GrantKind, Operator, SessionGrant, SignedIn, TokenSecret, is_upgrade};
use axum::body::Body;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{Extensions, HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use futures::StreamExt;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::{Semaphore, broadcast, watch as latest};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

/// How often it's asked.
pub const EVERY: Duration = Duration::from_secs(60);
/// How long one question may take, once it has its place.
const ANSWER: Duration = Duration::from_secs(10);
/// Questions at once that this node answers.
const HERE: usize = 8;
/// Questions at once to one other node.
const THERE: usize = 2;
/// How many times [`EVERY`] an old yes holds while nothing answers; and in all, however long there
/// was no place to ask.
const NO_ANSWER: u32 = 3;
const NO_PLACE: u32 = 10;
/// How long what somebody began goes on when their rights only got old meanwhile: a call's answer
/// (one that only listens wouldn't end by itself), and an upload.
pub const GOES_ON: Duration = Duration::from_secs(3600);
/// Questions at once about requests that took a while ([`still`]): whoever sent one waits for it.
const AFTERWARDS: usize = 3;
/// How long one of those is asked again while there's no answer. A database that moves is back by
/// then, and the upload isn't lost.
const TRIED_FOR: Duration = Duration::from_secs(30);
const TRY_AGAIN: Duration = Duration::from_secs(2);
/// The headers that make a request need more than its route says, where a handler asks [`still`].
const NEEDS_MORE: [&str; 1] = ["x-roll-override"];

/// Why something ended, for whoever is looking.
pub const NOT_ANY_MORE: &str = "You can't do this here any more.";
const RAN_OUT: &str = "Closed: the token this was opened with has run out. Start it again with one that lasts longer.";
pub const UNSURE: &str = "Closed: roll couldn't check whether you may still be here. Try again in a moment.";

/// Who opened something.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Who {
    /// A person, with their session (`ses_…`; empty when roll acts for them without one).
    Person { user: String, session: String },
    /// A token or a connection. `person`: whose it is. `secret`: which of its secrets it came with.
    Token { id: Arc<str>, person: Option<Arc<str>>, secret: Option<TokenSecret> },
    /// A token only the product knows.
    Own(OwnToken),
}

/// The `Authorization` header a product's own token came in.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct OwnToken(pub HeaderValue);

/// Never the token.
impl std::fmt::Debug for OwnToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OwnToken")
    }
}

impl Who {
    fn is(&self, person: &str) -> bool {
        match self {
            Who::Person { user, .. } => user == person,
            Who::Token { person: whose, .. } => whose.as_deref() == Some(person),
            Who::Own(_) => false,
        }
    }
}

/// What's asked about something that's open.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Question {
    pub who: Who,
    /// The route as the router has it (`/v1/previews/{id}/logs`): what a log line may say.
    pub route: String,
    /// The path and query it was opened with, when that was a GET: whether their rights still
    /// reach it. None: only whether they're still somebody.
    pub path: Option<String>,
    pub ip: Option<IpAddr>,
    /// The rules ask a person before it's opened, and one said yes.
    pub on_a_yes: bool,
    /// Whoever opened it was roll's admin then, and what's open shows them what an admin sees.
    pub as_admin: bool,
}

/// The answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LetIn {
    Yes,
    No,
    /// The token reached its own end, and nothing else is wrong.
    RanOut,
}

/// What the node something is open on says.
pub enum Said<'a> {
    Answer(LetIn),
    /// Nothing here is against it, and `node` has to say the rest. Asked once there's a place for it.
    Ask { node: String, rest: BoxFuture<'a, Result<LetIn, String>> },
}

/// A request that may take a while, as the gate let it in.
#[derive(Clone, Debug)]
pub struct LongRequest {
    /// Whose it is. Its `path` is None: this has it.
    pub q: Question,
    pub method: Method,
    /// With its query.
    pub path: String,
    /// Those of [`NEEDS_MORE`] it came with, no other: this is printed.
    pub headers: HeaderMap,
    /// Made through roll's MCP server.
    pub agent: bool,
}

/// Whether whoever made a request would be let in with it now.
#[derive(Clone, Debug)]
pub enum Still {
    /// And their rules now, where rules decide.
    Yes(Option<Rules>),
    /// They're still somebody, but may not do this any more.
    NotThis,
    /// Their session or token is gone.
    Gone,
    /// Nobody here can be asked about this request, now or later.
    CantSay,
}

/// What a request's [`Grant`] and [`SessionGrant`] allow now.
#[derive(Clone, Debug)]
pub struct Rules {
    pub scope: Arc<Scope>,
    pub within: Option<Arc<Scope>>,
}

/// Who knows (rolld: roll-access and roll accounts).
pub trait StillIn: Send + Sync + 'static {
    /// Whether whoever opened something would be let in now. An error is no answer, never a no.
    fn still_in<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Result<Said<'a>, String>>;
    /// Whether `q` is asked at all while `req`'s answer goes on: not where somebody else asks. And
    /// what else is known about it here.
    fn asks_about(&self, req: &Request, q: &mut Question) -> bool {
        let _ = (req, q);
        true
    }
    /// Whether what `q` is about is something people work in, not only look at.
    fn lasts(&self, q: &Question) -> bool {
        let _ = q;
        false
    }
    /// What an event stream about `q` says last when it's ended, and `why`: whole events.
    fn last_words(&self, q: &Question, why: &str) -> Option<String> {
        let _ = (q, why);
        None
    }
    /// Whoever opened `q` isn't let in any more, and it ends now.
    fn cut(&self, q: &Question) {
        let _ = q;
    }
    /// Whether whoever made `r` would be let in with it now, what's limited in time counted as at
    /// `at` (unix ms). An error is no answer, never a no.
    fn still_lets_in<'a>(&'a self, r: &'a LongRequest, at: i64) -> BoxFuture<'a, Result<Still, String>> {
        let _ = (r, at);
        Box::pin(async { Err("nobody here can say".to_string()) })
    }
}

/// Everything that's open on this node and asked about here.
pub struct Stays {
    who_knows: Arc<dyn StillIn>,
    every: Duration,
    here: Semaphore,
    afterwards: Semaphore,
    there: Mutex<HashMap<String, Arc<Semaphore>>>,
    /// What's asked about now, for whoever opens the same.
    asking: Mutex<HashMap<Question, Weak<Asking>>>,
    opened: AtomicU32,
    /// People whose things are asked about now ([`Stays::ask_now`]).
    now: broadcast::Sender<Arc<str>>,
}

/// How something open stands.
#[derive(Clone, Copy, PartialEq)]
enum Stands {
    LetIn,
    /// The token it was opened with got old: a call, and what [`StillIn::lasts`], may go on for
    /// [`GOES_ON`].
    RanOut,
    Over(&'static str),
}

/// One question, asked as long as anything it's about is open.
struct Asking {
    stands: latest::Receiver<Stands>,
    task: JoinHandle<()>,
    q: Question,
    stays: Arc<Stays>,
}

impl Drop for Asking {
    fn drop(&mut self) {
        self.task.abort();
        let mut asking = self.stays.asking.lock().unwrap();
        // Not one that somebody opened since.
        if asking.get(&self.q).is_some_and(|a| a.strong_count() == 0) {
            asking.remove(&self.q);
        }
    }
}

impl Stays {
    pub fn new(who_knows: Arc<dyn StillIn>, every: Duration) -> Arc<Stays> {
        Arc::new(Stays { who_knows, every, here: Semaphore::new(HERE), afterwards: Semaphore::new(AFTERWARDS), there: Mutex::default(), asking: Mutex::default(), opened: AtomicU32::new(0), now: broadcast::channel(64).0 })
    }

    /// Something happened to `person`'s rights: what they have open on this node is asked about
    /// now, not within the minute.
    pub fn ask_now(&self, person: &str) {
        // An error: nothing is open.
        let _ = self.now.send(person.into());
    }

    fn open(self: &Arc<Self>, q: Question) -> Stay {
        let since = Instant::now();
        let mut asking = self.asking.lock().unwrap();
        let same = asking.get(&q).and_then(Weak::upgrade);
        // One that's over says no to whoever was let in before, not to who is now.
        if let Some(same) = &same
            && !matches!(*same.stands.borrow(), Stands::Over(_))
        {
            return Stay { asking: same.clone(), since };
        }
        let (stands, now_stands) = latest::channel(Stands::LetIn);
        let (this, now, about) = (self.clone(), self.now.subscribe(), q.clone());
        let task = tokio::spawn(async move {
            let why = this.until_no(&about, now, &stands).await;
            stands.send_replace(Stands::Over(why));
        });
        let new = Arc::new(Asking { stands: now_stands, task, q: q.clone(), stays: self.clone() });
        asking.insert(q, Arc::downgrade(&new));
        // Before `same` goes: its end takes the same lock.
        drop(asking);
        Stay { asking: new, since }
    }

    /// Asks `q` as long as the answer is yes: then, why not any more.
    async fn until_no(&self, q: &Question, mut now: broadcast::Receiver<Arc<str>>, stands: &latest::Sender<Stands>) -> &'static str {
        let lasts = self.who_knows.lasts(q);
        let no_answer = if lasts { NO_PLACE } else { NO_ANSWER };
        // Opening it was the first yes.
        let mut sure = Instant::now();
        let mut waited = Duration::ZERO;
        // Many are opened at once, when a page is or after a node went: the first questions are
        // spread evenly over half the time, however many they are.
        let share = (f64::from(self.opened.fetch_add(1, Ordering::Relaxed)) * 0.618_034).fract() / 2.0;
        let mut next = sure + self.every.mul_f64(1.0 - share);
        loop {
            tokio::select! {
                _ = sleep_until(next) => {}
                _ = told(&mut now, &q.who) => {}
            }
            let began = Instant::now();
            let (placeless, answer) = tokio::select! {
                said = self.ask(q) => said,
                // Also while it waits for its place at another node: what's known here comes first.
                _ = told(&mut now, &q.who) => {
                    waited += began.elapsed();
                    next = Instant::now();
                    continue;
                }
                _ = sleep_until(sure + self.every * NO_PLACE) => (began.elapsed(), None),
            };
            waited += placeless;
            let asked = began + placeless;
            match answer {
                Some(LetIn::No) => {
                    tracing::info!(route = %q.route, "what's open ended: whoever opened it isn't let in any more");
                    self.who_knows.cut(q);
                    return NOT_ANY_MORE;
                }
                Some(LetIn::RanOut) if q.path.is_some() && !lasts => {
                    tracing::info!(route = %q.route, "what's open ended: the token it was opened with has run out");
                    return RAN_OUT;
                }
                Some(yes) => {
                    stands.send_replace(if yes == LetIn::RanOut { Stands::RanOut } else { Stands::LetIn });
                    (sure, waited, next) = (asked, Duration::ZERO, asked + self.every);
                }
                None => {
                    let late = sure + (self.every * no_answer + waited).min(self.every * NO_PLACE);
                    if Instant::now() >= late {
                        tracing::warn!(route = %q.route, "what's open ended: nothing said lately that whoever opened it may stay");
                        return UNSURE;
                    }
                    next = (asked + self.every / 3).min(late);
                }
            }
        }
    }

    /// How long there was no place to ask, and the answer. None: there was none.
    async fn ask(&self, q: &Question) -> (Duration, Option<LetIn>) {
        let began = Instant::now();
        let Ok(place) = self.here.acquire().await else { return (began.elapsed(), None) };
        let waited = began.elapsed();
        let said = in_time(q, self.who_knows.still_in(q)).await;
        drop(place);
        let (node, rest) = match said {
            Some(Said::Ask { node, rest }) => (node, rest),
            Some(Said::Answer(answer)) => return (waited, Some(answer)),
            None => return (waited, None),
        };
        let (began, places) = (Instant::now(), self.places(node));
        let place = places.acquire().await;
        let waited = waited + began.elapsed();
        (waited, if place.is_ok() { in_time(q, rest).await } else { None })
    }

    /// Asks about `r`, let in at `began` (unix ms), until there's an answer. None: there was none.
    async fn afterwards(&self, r: &LongRequest, began: i64) -> Option<Still> {
        let until = Instant::now() + TRIED_FOR;
        loop {
            let asked = async {
                let _place = self.afterwards.acquire().await.ok()?;
                let now = now_ms();
                let at = if now - began <= GOES_ON.as_millis() as i64 { began } else { now };
                in_time(&r.q, self.who_knows.still_lets_in(r, at)).await
            };
            if let Some(answer) = timeout_at(until, asked).await.ok()? {
                return Some(answer);
            }
            timeout_at(until, sleep(TRY_AGAIN)).await.ok()?;
        }
    }

    /// The places for questions to `node`.
    fn places(&self, node: String) -> Arc<Semaphore> {
        let mut there = self.there.lock().unwrap();
        // A node has another name after each start.
        there.retain(|_, places| Arc::strong_count(places) > 1);
        there.entry(node).or_insert_with(|| Arc::new(Semaphore::new(THERE))).clone()
    }
}

/// None: no answer, or none in time.
async fn in_time<T>(q: &Question, answer: impl Future<Output = Result<T, String>>) -> Option<T> {
    match timeout(ANSWER, answer).await {
        Ok(Ok(answer)) => Some(answer),
        Ok(Err(error)) => {
            tracing::warn!(route = %q.route, %error, "asking whether what's open may stay");
            None
        }
        Err(_) => {
            tracing::warn!(route = %q.route, "asking whether what's open may stay took too long");
            None
        }
    }
}

/// Waits until `who`'s things are asked about at once.
async fn told(now: &mut broadcast::Receiver<Arc<str>>, who: &Who) {
    loop {
        match now.recv().await {
            Ok(person) if who.is(&person) => return,
            Ok(_) => {}
            // It could have been them.
            Err(broadcast::error::RecvError::Lagged(_)) => return,
            Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
        }
    }
}

/// In the extensions of a WebSocket's request the gate let in: it ends when whoever opened it
/// isn't let in any more. It's asked about until the last copy goes, so the handler keeps one as
/// long as the socket is open.
#[derive(Clone)]
pub struct Stay {
    asking: Arc<Asking>,
    since: Instant,
}

impl Stay {
    /// Waits for the end: why, for whoever is looking.
    pub async fn ended(&self) -> &'static str {
        let mut stands = self.asking.stands.clone();
        loop {
            let ran_out = match *stands.borrow_and_update() {
                Stands::Over(why) => return why,
                now => now == Stands::RanOut,
            };
            tokio::select! {
                changed = stands.changed() => if changed.is_err() { return UNSURE },
                _ = sleep_until(self.since + GOES_ON), if ran_out => return RAN_OUT,
            }
        }
    }
}

/// [`Stay::ended`]; without one nobody is asked about, and it never does.
pub async fn ended(stay: Option<&Stay>) -> &'static str {
    match stay {
        Some(s) => s.ended().await,
        None => std::future::pending().await,
    }
}

/// In the extensions of a request that isn't a GET, for [`still`].
#[derive(Clone)]
struct Began {
    stays: Arc<Stays>,
    r: Arc<LongRequest>,
    at: i64,
}

/// Why a request that took a while isn't gone on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// 401: their session or token is gone.
    Gone,
    /// 403: they may not do this any more.
    NotThis,
    /// 503: nobody could say.
    Unsure,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refused::Gone => "nothing was changed: the token or session this was sent with has ended meanwhile. Sign in again, or use another token, and send it again",
            Refused::NotThis => "nothing was changed: whoever sent this may not do it here any more. Their access changed while it was on its way",
            Refused::Unsure => "nothing was changed: roll couldn't check whether you may still do this. Try again in a moment",
        })
    }
}

/// Asks once more whether whoever sent the request with these extensions may do what it came for,
/// after its body took a while, and before anything is done with it. Afterwards the request's
/// [`Grant`] and [`SessionGrant`] allow what they allow now, so the product's own questions are
/// about that. The operator, and anybody on an open daemon, is asked nothing.
///
/// What an approval added to the grant for this request alone isn't in it any more. No handler that
/// asks this needs it then; one whose route lends or copies something (the catalogue's `lends`,
/// `copies_from`) would.
pub async fn still(ext: &mut Extensions) -> Result<(), Refused> {
    let Some(b) = ext.get::<Began>().cloned() else {
        // Somebody the gate knows, on a way in that forgot to say so: never a yes.
        if Grant::on(ext).is_some() || ext.get::<SignedIn>().is_some() {
            tracing::error!("a request that took a while came past the gate without what's asked about it");
            return Err(Refused::Unsure);
        }
        return Ok(());
    };
    let no = match b.stays.afterwards(&b.r, b.at).await {
        Some(Still::Yes(rules)) => {
            if let Some(rules) = rules {
                if let Some(g) = ext.get_mut::<Grant>() {
                    g.scope = rules.scope;
                }
                if let (Some(s), Some(within)) = (ext.get_mut::<SessionGrant>(), rules.within) {
                    s.0.scope = within;
                }
            }
            return Ok(());
        }
        Some(Still::NotThis) => Refused::NotThis,
        Some(Still::Gone) => Refused::Gone,
        Some(Still::CantSay) | None => Refused::Unsure,
    };
    tracing::info!(route = %b.r.q.route, why = ?no, "a request that took a while wasn't gone on with");
    Err(no)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// What [`still`] needs of `req`. None: a GET, or nobody whose rights the gate could take away.
fn began(stays: &Arc<Stays>, req: &Request) -> Option<Began> {
    if *req.method() == Method::GET {
        return None;
    }
    let mut q = question(req)?;
    // What else is known about it. That its answer isn't asked about here says nothing about this.
    let _ = stays.who_knows.asks_about(req, &mut q);
    let mut headers = HeaderMap::new();
    for name in NEEDS_MORE {
        for v in req.headers().get_all(name) {
            headers.append(name, v.clone());
        }
    }
    let path = req.uri().path_and_query().map_or("/", |p| p.as_str()).to_string();
    let r = LongRequest { q, method: req.method().clone(), path, headers, agent: req.extensions().get::<AgentCall>().is_some() };
    Some(Began { stays: stays.clone(), r: Arc::new(r), at: now_ms() })
}

/// The middleware, right inside the gate.
pub async fn watch(State(stays): State<Arc<Stays>>, mut req: Request, next: Next) -> Response {
    if let Some(began) = began(&stays, &req) {
        req.extensions_mut().insert(began);
    }
    // A call with a token of its product's own is the product's to end.
    let its_own = |q: &Question| q.path.is_none() && matches!(q.who, Who::Own(_));
    let Some(q) = question(&req).filter(|q| !its_own(q)).and_then(|mut q| stays.who_knows.asks_about(&req, &mut q).then_some(q)) else { return next.run(req).await };
    // Whoever holds a socket opened with a token of its product's own ends it by itself.
    if is_upgrade(req.headers()) && !matches!(q.who, Who::Own(_)) {
        req.extensions_mut().insert(stays.open(q.clone()));
    }
    let res = next.run(req).await;
    // A socket is its handler's. Asking for one opens nothing by itself: a route that answers with
    // an event stream all the same has it asked about as any other.
    if res.status() == StatusCode::SWITCHING_PROTOCOLS {
        return res;
    }
    let goes_on = res.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("text/event-stream"));
    if !goes_on {
        return res;
    }
    let stay = stays.open(q);
    // Said at its end where the product has words for it; one that ended by itself has its own.
    let why = Arc::new(OnceLock::new());
    let over = why.clone();
    let ended = Box::pin(async move {
        let q = stay.asking.q.clone();
        let _ = over.set((q, stay.ended().await));
    });
    let last = futures::stream::once(async move { why.get().and_then(|(q, why)| stays.who_knows.last_words(q, why)) });
    let last = last.filter_map(|words| std::future::ready(words.map(|w| Ok(w.into()))));
    res.map(|body| Body::from_stream(body.into_data_stream().take_until(ended).chain(last)))
}

/// What's asked while `req`'s answer goes on. None: nobody whose rights the gate could take away.
fn question(req: &Request) -> Option<Question> {
    let ext = req.extensions();
    let who = match (Grant::on(ext).filter(|g| g.kind != GrantKind::Session), ext.get::<SignedIn>()) {
        (Some(g), _) => Who::Token { id: g.id.clone(), person: g.user.clone(), secret: ext.get().cloned() },
        (None, Some(s)) => Who::Person { user: s.user.clone(), session: s.session.clone() },
        // An operator's, or nobody's.
        (None, None) if ext.get::<Operator>().is_some() => return None,
        (None, None) => Who::Own(OwnToken(req.headers().get(header::AUTHORIZATION)?.clone())),
    };
    Some(Question {
        who,
        route: ext.get::<MatchedPath>().map_or("", |m| m.as_str()).to_string(),
        path: (req.method() == Method::GET).then(|| req.uri().path_and_query().map_or("/", |p| p.as_str()).to_string()),
        ip: ext.get::<ClientIp>().map(|c| c.0),
        on_a_yes: Approved::on(ext).is_some(),
        as_admin: ext.get::<SignedIn>().is_some_and(|s| s.admin),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::response::sse::{Event, Sse};
    use axum::routing::any;
    use std::convert::Infallible;
    use tower::ServiceExt;

    /// Answers what it's told to, and keeps what it was asked. Unless that's a no, another node
    /// says the rest about `/v1/slow…` and `/v1/hangs…`: the same after a second, or nothing ever.
    struct Says(Mutex<Result<LetIn, String>>, Mutex<Vec<Question>>);

    impl StillIn for Says {
        fn still_in<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Result<Said<'a>, String>> {
            self.1.lock().unwrap().push(q.clone());
            let answer = self.0.lock().unwrap().clone();
            let node = ["slow", "hangs"].into_iter().find(|n| q.path.as_deref().is_some_and(|p| p.starts_with(&format!("/v1/{n}"))));
            Box::pin(async move {
                let Some(node) = node.filter(|_| answer != Ok(LetIn::No)) else { return answer.map(Said::Answer) };
                let rest = async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if node == "hangs" { std::future::pending().await } else { answer }
                };
                Ok(Said::Ask { node: node.into(), rest: Box::pin(rest) })
            })
        }
    }

    /// A page's news, one a second, and a WebSocket's handler, which says when its [`Stay`] ends.
    fn api(says: &Arc<Says>, over: &Arc<Mutex<Option<(Instant, &'static str)>>>) -> (Router, Arc<Stays>) {
        let stays = Stays::new(says.clone(), EVERY);
        let news = || async {
            Sse::new(futures::stream::unfold((), |()| async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Some((Ok::<_, Infallible>(Event::default().data("news")), ()))
            }))
        };
        let over = over.clone();
        let socket = move |stay: Option<axum::Extension<Stay>>| async move {
            tokio::spawn(async move {
                let why = ended(stay.as_deref()).await;
                *over.lock().unwrap() = Some((Instant::now(), why));
            });
        };
        let api = Router::new().route("/v1/{id}/news", any(news)).route("/v1/{id}/socket", any(socket)).route("/v1/{id}", any(|| async { "once" }));
        (api.layer(axum::middleware::from_fn_with_state(stays.clone(), watch)), stays)
    }

    fn ask(method: Method, path: &str, who: Option<SignedIn>) -> Request {
        let mut req = axum::http::Request::builder().method(method).uri(path).body(Body::empty()).unwrap();
        if path.ends_with("socket") {
            req.headers_mut().insert(header::UPGRADE, "websocket".parse().unwrap());
        }
        if let Some(who) = who {
            req.extensions_mut().insert(who);
        }
        req
    }

    fn ada() -> Option<SignedIn> {
        Some(SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() })
    }

    /// How long a stream goes on: at most ten minutes are waited for.
    async fn lasts(res: Response) -> Duration {
        lasts_up_to(res, Duration::from_secs(600)).await
    }

    /// This many different streams on `node`, and how many of them last for `most`.
    async fn last(api: &Router, node: &str, many: usize, most: Duration) -> usize {
        let open = |i: usize| api.clone().oneshot(ask(Method::GET, &format!("/v1/{node}{i}/news"), ada()));
        let lasted = futures::future::join_all((0..many).map(|i| async move { lasts_up_to(open(i).await.unwrap(), most).await >= most })).await;
        lasted.into_iter().filter(|l| *l).count()
    }

    async fn lasts_up_to(res: Response, most: Duration) -> Duration {
        let began = Instant::now();
        let mut body = res.into_body().into_data_stream();
        let _ = timeout(most, async { while body.next().await.is_some() {} }).await;
        began.elapsed()
    }

    /// Somebody's news and sockets end within a minute once they aren't let in any more; at once
    /// when they were cut off here; and after three minutes in which nobody could say. While they
    /// are, or nobody's rights are asked about, both go on.
    #[tokio::test(start_paused = true)]
    async fn whats_open_ends_when_its_opener_isnt_let_in_any_more() {
        let (says, over) = (Arc::new(Says(Mutex::new(Ok(LetIn::Yes)), Mutex::default())), Arc::new(Mutex::new(None)));
        let (api, stays) = api(&says, &over);
        let open = async |path: &str, who: Option<SignedIn>| api.clone().oneshot(ask(Method::GET, path, who)).await.unwrap();
        let say = |answer: Result<LetIn, String>| *says.0.lock().unwrap() = answer;
        let minutes = |d: Duration| d.as_secs_f64() / 60.0;

        assert!(minutes(lasts(open("/v1/x/news?after=7", ada()).await).await) >= 10.0, "let in all along");
        let asked = std::mem::take(&mut *says.1.lock().unwrap());
        assert!((9..=11).contains(&asked.len()), "once a minute: {}", asked.len());
        assert_eq!((asked[0].route.as_str(), asked[0].path.as_deref()), ("/v1/{id}/news", Some("/v1/x/news?after=7")));

        say(Ok(LetIn::No));
        assert!(minutes(lasts(open("/v1/x/news", ada()).await).await) <= 1.1);
        assert!(minutes(lasts(open("/v1/x/news", None).await).await) >= 10.0, "the operator's own token");
        let began = Instant::now();
        open("/v1/x/socket", ada()).await;
        tokio::time::sleep(Duration::from_secs(90)).await;
        assert!(over.lock().unwrap().is_some_and(|(at, why)| minutes(at - began) <= 1.1 && why == NOT_ANY_MORE), "a socket's handler is told, and why");

        // Cut off: not only at the next question. Somebody else is: nothing of theirs is asked.
        let news = open("/v1/x/news", ada()).await;
        stays.ask_now("usr_ada");
        assert!(lasts(news).await < Duration::from_secs(2));
        says.1.lock().unwrap().clear();
        let news = open("/v1/x/news", ada()).await;
        stays.ask_now("usr_bob");
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(says.1.lock().unwrap().is_empty());
        drop(news);

        // No answer isn't a no, but an old yes doesn't hold for ever.
        say(Err("the database is away".into()));
        let alone = minutes(lasts(open("/v1/x/news", ada()).await).await);
        assert!((2.9..=3.1).contains(&alone), "{alone}");

        // What isn't open is never asked about, nor what has ended.
        says.1.lock().unwrap().clear();
        open("/v1/x", ada()).await;
        drop(open("/v1/x/news", ada()).await);
        tokio::time::sleep(EVERY * 3).await;
        assert!(says.1.lock().unwrap().is_empty());

        // Asking for a socket where there's only news isn't a way around it.
        say(Ok(LetIn::No));
        let mut news = ask(Method::GET, "/v1/x/news", ada());
        news.headers_mut().insert(header::UPGRADE, "websocket".parse().unwrap());
        assert!(minutes(lasts(api.clone().oneshot(news).await.unwrap()).await) <= 1.1);
    }

    /// A token only the product knows is asked about too, as itself and never in the clear: about
    /// its streams, not its sockets. The operator's isn't, though it comes the same way.
    #[tokio::test(start_paused = true)]
    async fn a_products_own_token_is_asked_about() {
        let (says, over) = (Arc::new(Says(Mutex::new(Ok(LetIn::No)), Mutex::default())), Arc::new(Mutex::new(None)));
        let (api, _stays) = api(&says, &over);
        let with_token = |path: &str| {
            let mut req = ask(Method::GET, path, None);
            req.headers_mut().insert(header::AUTHORIZATION, "Bearer rlc_mine".parse().unwrap());
            req
        };
        assert!(lasts(api.clone().oneshot(with_token("/v1/x/news")).await.unwrap()).await < Duration::from_secs(66));
        let asked = std::mem::take(&mut *says.1.lock().unwrap());
        assert!(matches!(&asked[0].who, Who::Own(t) if t.0 == "Bearer rlc_mine"));
        assert!(!format!("{asked:?}").contains("rlc_mine"));

        let mut operators = with_token("/v1/x/news");
        operators.extensions_mut().insert(Operator);
        assert!(lasts(api.clone().oneshot(operators).await.unwrap()).await >= Duration::from_secs(600));
        api.clone().oneshot(with_token("/v1/x/socket")).await.unwrap();
        tokio::time::sleep(EVERY * 3).await;
        assert!(says.1.lock().unwrap().is_empty() && over.lock().unwrap().is_none());
        // Asking for a socket where there's only news isn't a way around it here either.
        let mut news = with_token("/v1/x/news");
        news.headers_mut().insert(header::UPGRADE, "websocket".parse().unwrap());
        assert!(lasts(api.clone().oneshot(news).await.unwrap()).await < Duration::from_secs(66));
    }

    /// The same page in fifty tabs is one question a minute; a thousand different ones are spread
    /// over half a minute at least, never asked at once. One that's over says nothing about the
    /// next.
    #[tokio::test(start_paused = true)]
    async fn many_that_are_open_are_asked_about_evenly_and_the_same_only_once() {
        let (says, over) = (Arc::new(Says(Mutex::new(Ok(LetIn::Yes)), Mutex::default())), Arc::default());
        let (api, stays) = api(&says, &over);
        let open = async |path: &str| api.clone().oneshot(ask(Method::GET, path, ada())).await.unwrap();
        let mut tabs = Vec::new();
        for _ in 0..50 {
            tabs.push(open("/v1/x/news").await);
        }
        tokio::time::sleep(EVERY * 10 + EVERY / 2).await;
        let asked = std::mem::take(&mut *says.1.lock().unwrap()).len();
        assert!((10..=11).contains(&asked), "{asked}");
        *says.0.lock().unwrap() = Ok(LetIn::No);
        stays.ask_now("usr_ada");
        let first = tabs.pop().unwrap();
        assert!(lasts(first).await < Duration::from_secs(2));
        *says.0.lock().unwrap() = Ok(LetIn::Yes);
        assert!(lasts(open("/v1/x/news").await).await >= Duration::from_secs(600), "let in again while the old ones are still held");
        drop(tabs);

        says.1.lock().unwrap().clear();
        let mut pages = Vec::new();
        for i in 0..1000 {
            pages.push(open(&format!("/v1/{i}/news")).await);
        }
        let began = Instant::now();
        let mut most = 0;
        let mut before = 0;
        while began.elapsed() < EVERY {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let so_far = says.1.lock().unwrap().len();
            (most, before) = (most.max(so_far - before), so_far);
        }
        assert_eq!(before, 1000, "each once in the first minute");
        assert!(most <= 40, "{most} in one second");
    }

    /// A node that hangs ends what only it can say, and nothing else: what other nodes and this one
    /// are asked about goes on, also where there are more questions than places for a while. Who is
    /// cut off here is out here at once, whatever another node still has to say.
    #[tokio::test(start_paused = true)]
    async fn a_node_that_hangs_holds_up_only_itself() {
        let (says, over) = (Arc::new(Says(Mutex::new(Ok(LetIn::Yes)), Mutex::default())), Arc::default());
        let (api, stays) = api(&says, &over);
        let long = Duration::from_secs(900);
        // 400 questions of a second each with two places: a round takes more than three minutes.
        let (hangs, slow, here) = tokio::join!(last(&api, "hangs", 200, EVERY * (NO_PLACE + 1)), last(&api, "slow", 400, long), last(&api, "x", 20, long));
        assert_eq!((hangs, slow, here), (0, 400, 20));

        let cut_off = async {
            tokio::time::sleep(EVERY * 2).await;
            *says.0.lock().unwrap() = Ok(LetIn::No);
            stays.ask_now("usr_ada");
        };
        let (still, ()) = tokio::join!(last(&api, "hangs", 50, EVERY * 2 + Duration::from_secs(5)), cut_off);
        assert_eq!(still, 0);
    }

    /// A tool's call answers with a stream too, and has its own end: a token that got old
    /// meanwhile doesn't cut it, one that was taken away does. What only goes on ends with either,
    /// and a call that only listens an hour later at the latest.
    #[tokio::test(start_paused = true)]
    async fn a_calls_answer_isnt_cut_by_a_token_that_only_got_old() {
        let (says, over) = (Arc::new(Says(Mutex::new(Ok(LetIn::RanOut)), Mutex::default())), Arc::default());
        let (api, _stays) = api(&says, &over);
        let open = async |method: Method| api.clone().oneshot(ask(method, "/v1/x/news", ada())).await.unwrap();
        assert!(lasts(open(Method::GET).await).await < Duration::from_secs(66));
        let listens = lasts_up_to(open(Method::POST).await, GOES_ON * 2).await;
        assert!((GOES_ON..GOES_ON + EVERY * 2).contains(&listens), "{listens:?}");
        assert!(says.1.lock().unwrap().iter().any(|q| q.path.is_none()), "a call's route isn't asked about");
        *says.0.lock().unwrap() = Ok(LetIn::No);
        assert!(lasts(open(Method::POST).await).await < Duration::from_secs(66));
    }

    /// What people work in goes on for an hour after it was opened when the token only ran out, and
    /// for ten minutes while nobody can say; what was taken away ends it as anything else, said
    /// once. An event stream says why at its end, after whatever was cut in the middle; one that
    /// ends by itself says nothing more.
    #[tokio::test(start_paused = true)]
    async fn what_people_work_in_is_cut_only_for_what_was_taken_away() {
        struct Works(Mutex<Result<LetIn, String>>, AtomicU32);
        impl StillIn for Works {
            fn still_in<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Result<Said<'a>, String>> {
                let answer = self.0.lock().unwrap().clone();
                Box::pin(async move { answer.map(Said::Answer) })
            }
            fn lasts(&self, q: &Question) -> bool {
                q.route.ends_with("log")
            }
            fn last_words(&self, q: &Question, why: &str) -> Option<String> {
                self.lasts(q).then(|| format!("\n\ndata: {why}\n\n"))
            }
            fn cut(&self, _: &Question) {
                self.1.fetch_add(1, Ordering::Relaxed);
            }
        }
        let works = Arc::new(Works(Mutex::new(Ok(LetIn::Yes)), AtomicU32::new(0)));
        let follow = || async {
            let lines = futures::stream::unfold((), |()| async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Some((Ok::<_, Infallible>("data: a li"), ()))
            });
            ([(header::CONTENT_TYPE, "text/event-stream")], Body::from_stream(lines))
        };
        let short = || async { ([(header::CONTENT_TYPE, "text/event-stream")], "data: all of it\n\n") };
        let api = Router::new().route("/v1/{id}/log", any(follow)).route("/v1/{id}/page", any(follow)).route("/v1/short/log", any(short));
        let api = api.layer(axum::middleware::from_fn_with_state(Stays::new(works.clone(), EVERY), watch));
        // How many minutes it lasts, and the last it says.
        let lasts = async |path: &str| {
            let began = Instant::now();
            let body = api.clone().oneshot(ask(Method::GET, path, ada())).await.unwrap().into_body();
            let text = timeout(Duration::from_secs(3 * 3600), axum::body::to_bytes(body, 1 << 20)).await.map_or(String::new(), |b| String::from_utf8(b.unwrap().to_vec()).unwrap());
            (began.elapsed().as_secs() / 60, text.rsplit("data: a li").next().unwrap().to_string())
        };
        let say = |answer: Result<LetIn, String>| *works.0.lock().unwrap() = answer;

        assert_eq!(lasts("/v1/short/log").await.1, "data: all of it\n\n");
        say(Ok(LetIn::RanOut));
        assert_eq!(lasts("/v1/x/log").await, (60, format!("\n\ndata: {RAN_OUT}\n\n")));
        assert!(lasts("/v1/x/page").await.0 <= 1, "a page's news isn't work");
        say(Err("the database is away".into()));
        assert_eq!(lasts("/v1/x/log").await, (10, format!("\n\ndata: {UNSURE}\n\n")));
        assert_eq!(works.1.load(Ordering::Relaxed), 0, "nothing was taken away so far");
        say(Ok(LetIn::No));
        let (first, second) = tokio::join!(lasts("/v1/x/log"), lasts("/v1/x/log"));
        for (minutes, said) in [first, second] {
            assert!(minutes <= 1 && said == format!("\n\ndata: {NOT_ANY_MORE}\n\n"), "{minutes} {said}");
        }
        assert_eq!(works.1.load(Ordering::Relaxed), 1, "the same in two tabs is one thing");
        assert!(lasts("/v1/x/page").await.1.is_empty());
    }

    /// What a request that took a while hears once all of it is there, and what it's asked about.
    /// Its product's own questions afterwards are about the rules as they are now. A stream's
    /// question is another: that nobody asks about those here changes nothing.
    #[tokio::test(start_paused = true)]
    async fn a_request_that_took_a_while_is_asked_about_once_its_all_there() {
        use crate::scope::{Action, Resource};
        struct Knows(Mutex<Result<Still, String>>, Mutex<Vec<(LongRequest, i64)>>);
        impl StillIn for Knows {
            fn still_in<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Result<Said<'a>, String>> {
                Box::pin(async { Ok(Said::Answer(LetIn::Yes)) })
            }
            fn asks_about(&self, _: &Request, q: &mut Question) -> bool {
                q.on_a_yes = true;
                false
            }
            fn still_lets_in<'a>(&'a self, r: &'a LongRequest, at: i64) -> BoxFuture<'a, Result<Still, String>> {
                self.1.lock().unwrap().push((r.clone(), at));
                let answer = self.0.lock().unwrap().clone();
                Box::pin(async move { answer })
            }
        }
        let rules = |action: &str| Arc::new(serde_json::from_value::<Scope>(serde_json::json!([{ "product": "apps", "resources": "*", "actions": { action: "allow" } }])).unwrap());
        let grant = Grant { id: "tok_1".into(), name: "ci".into(), kind: GrantKind::Token, scope: rules("reveal"), user: None, ask_otherwise: false, consented: false };
        let knows = Arc::new(Knows(Mutex::new(Ok(Still::Yes(None))), Mutex::default()));
        let stays = Stays::new(knows.clone(), EVERY);
        // Says what it may, after being asked about.
        let deploy = |mut ext: Extensions| async move {
            if let Err(why) = still(&mut ext).await {
                return format!("{why:?}");
            }
            let on = Resource { product: "apps".into(), id: Some("svc_1".into()), ..Default::default() };
            let may = |g: Option<&Grant>, a| g.is_none_or(|g| g.allows(&on, a) == crate::scope::Outcome::Allow);
            let all = |a| may(Grant::on(&ext), a) && may(SessionGrant::on(&ext), a);
            format!("deploy {} reveal {}", all(Action::Deploy), all(Action::Reveal))
        };
        let api = Router::new().route("/v1/{id}/deploys", any(deploy));
        let gated = api.clone().layer(axum::middleware::from_fn_with_state(stays.clone(), watch));
        let sent = |fill: &dyn Fn(&mut Request)| {
            let mut req = ask(Method::POST, "/v1/x/deploys?a=1", None);
            fill(&mut req);
            req
        };
        let by_token = |req: &mut Request| drop(req.extensions_mut().insert(grant.clone()));
        let hears = async |api: &Router, req: Request| String::from_utf8(axum::body::to_bytes(api.clone().oneshot(req).await.unwrap().into_body(), 1 << 10).await.unwrap().to_vec()).unwrap();
        let says = |answer: Result<Still, String>| *knows.0.lock().unwrap() = answer;

        assert_eq!(hears(&gated, sent(&by_token)).await, "deploy false reveal true", "as the gate said");
        says(Ok(Still::Yes(Some(Rules { scope: rules("deploy"), within: None }))));
        assert_eq!(hears(&gated, sent(&by_token)).await, "deploy true reveal false", "as its rules are now");
        let within = |req: &mut Request| {
            by_token(req);
            req.extensions_mut().insert(SessionGrant(grant.clone()));
            req.extensions_mut().insert(AgentCall);
            req.headers_mut().insert("x-roll-override", "1".parse().unwrap());
            req.headers_mut().insert(header::AUTHORIZATION, "Bearer rlt_mine".parse().unwrap());
        };
        says(Ok(Still::Yes(Some(Rules { scope: rules("deploy"), within: Some(rules("read")) }))));
        assert_eq!(hears(&gated, sent(&within)).await, "deploy false reveal false", "nor more than its person now");

        // What was asked: the request as it came, and no credential to print.
        let (r, at) = knows.1.lock().unwrap().pop().unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str(), r.q.route.as_str(), r.q.on_a_yes, r.agent), ("POST", "/v1/x/deploys?a=1", "/v1/{id}/deploys", true, true));
        assert!(r.headers.len() == 1 && r.headers["x-roll-override"] == "1" && !format!("{r:?}").contains("rlt_mine"));
        // Time counts as when it began, for an hour. Then as it is.
        let now = now_ms();
        assert!((0..60_000).contains(&(now - at)), "{at}");
        for (ago, as_it_began) in [(59, true), (61, false)] {
            let began = now - ago * 60_000;
            stays.afterwards(&r, began).await.unwrap();
            let (_, at) = knows.1.lock().unwrap().pop().unwrap();
            assert_eq!(at == began, as_it_began, "{ago} minutes");
        }

        for (answer, heard) in [(Still::NotThis, "NotThis"), (Still::Gone, "Gone"), (Still::CantSay, "Unsure")] {
            says(Ok(answer));
            assert_eq!(hears(&gated, sent(&by_token)).await, heard);
            assert_eq!(hears(&gated, sent(&|req| drop(req.extensions_mut().insert(ada().unwrap())))).await, heard, "a person's");
        }
        // No answer: it's tried for half a minute, and one that comes by then counts.
        says(Err("the database is away".into()));
        let began = Instant::now();
        assert_eq!(hears(&gated, sent(&by_token)).await, "Unsure");
        assert_eq!(began.elapsed().as_secs(), 30);
        let back = async {
            tokio::time::sleep(Duration::from_secs(20)).await;
            says(Ok(Still::Yes(None)));
        };
        assert_eq!(tokio::join!(hears(&gated, sent(&by_token)), back).0, "deploy false reveal true");

        // Nobody is asked about the operator. Somebody the gate knows, whom nothing can be asked
        // about, never gets a yes; nor does a token only its product knows.
        says(Ok(Still::CantSay));
        assert_eq!(hears(&gated, sent(&|req| { req.extensions_mut().insert(Operator); })).await, "deploy true reveal true");
        assert_eq!(hears(&gated, sent(&|_| {})).await, "deploy true reveal true");
        assert_eq!(hears(&api, sent(&by_token)).await, "Unsure", "a way in without the gate's word");
        assert_eq!(hears(&gated, sent(&|req| drop(req.headers_mut().insert(header::AUTHORIZATION, "Bearer rlc_mine".parse().unwrap())))).await, "Unsure");
    }
}
