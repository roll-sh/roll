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
//! **One question, however often it's open.** The same person or token with the same thing open in
//! three tabs is asked about once. [`HERE`] questions run at once on a node, and [`THERE`] to each
//! other node that has to be asked: one that hangs holds up what's asked of itself only. Waiting for
//! a place isn't no answer, but an old yes holds for ten times [`EVERY`] at most.
//!
//! **A token of the product's own** (roll code's: an owner's, a bot's) goes past the gate, so what's
//! asked is whether the product would open the same with it again ([`Who::Own`]). Only about an event
//! stream: a WebSocket opened with one (a machine's link) is the product's to end.
//!
//! The operator's own token, an open daemon's caller and a public route's aren't the gate's to take
//! away: nothing is asked. The operator's token changes only when rolld starts again, and nothing
//! stays open then.

use crate::{Approved, BoxFuture, ClientIp, Grant, GrantKind, Operator, SignedIn, TokenSecret, is_upgrade};
use axum::body::Body;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use futures::StreamExt;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::{Semaphore, broadcast, watch as latest};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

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
/// How long a call's answer may go on when its token gets old meanwhile, as a command in roll apps
/// does: one that only listens wouldn't end by itself.
const GOES_ON: Duration = Duration::from_secs(3600);

/// Why something ended, for whoever is looking.
const NOT_ANY_MORE: &str = "You can't do this here any more.";
const RAN_OUT: &str = "Closed: the token this was opened with has run out. Start it again with one that lasts longer.";
const UNSURE: &str = "Closed: roll couldn't check whether you may still be here. Try again in a moment.";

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
}

/// Everything that's open on this node and asked about here.
pub struct Stays {
    who_knows: Arc<dyn StillIn>,
    every: Duration,
    here: Semaphore,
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
    /// The token a call came with got old: it may go on for [`GOES_ON`].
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
        Arc::new(Stays { who_knows, every, here: Semaphore::new(HERE), there: Mutex::default(), asking: Mutex::default(), opened: AtomicU32::new(0), now: broadcast::channel(64).0 })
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
                    return NOT_ANY_MORE;
                }
                Some(LetIn::RanOut) if q.path.is_some() => {
                    tracing::info!(route = %q.route, "what's open ended: the token it was opened with has run out");
                    return RAN_OUT;
                }
                Some(yes) => {
                    stands.send_replace(if yes == LetIn::RanOut { Stands::RanOut } else { Stands::LetIn });
                    (sure, waited, next) = (asked, Duration::ZERO, asked + self.every);
                }
                None => {
                    let late = sure + (self.every * NO_ANSWER + waited).min(self.every * NO_PLACE);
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

/// The middleware, right inside the gate.
pub async fn watch(State(stays): State<Arc<Stays>>, mut req: Request, next: Next) -> Response {
    let Some(q) = question(&req).and_then(|mut q| stays.who_knows.asks_about(&req, &mut q).then_some(q)) else { return next.run(req).await };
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
    res.map(|body| Body::from_stream(body.into_data_stream().take_until(Box::pin(async move { stay.ended().await }))))
}

/// What's asked while `req`'s answer goes on. None: nobody whose rights the gate could take away.
fn question(req: &Request) -> Option<Question> {
    let ext = req.extensions();
    let who = match (Grant::on(ext).filter(|g| g.kind != GrantKind::Session), ext.get::<SignedIn>()) {
        (Some(g), _) => Who::Token { id: g.id.clone(), person: g.user.clone(), secret: ext.get().cloned() },
        (None, Some(s)) => Who::Person { user: s.user.clone(), session: s.session.clone() },
        // An operator's, or nobody's.
        (None, None) if ext.get::<Operator>().is_some() || req.method() != Method::GET => return None,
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
}
