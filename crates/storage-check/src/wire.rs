//! What goes over the wire: every request object_store sends, its retries included, is counted by kind and
//! by answer, held to the run's bounds and to its own keys, and lost or sent twice when a check asks for it.

use bytes::Bytes;
use http::{Method, StatusCode};
use object_store::ClientOptions;
use object_store::client::{HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse, HttpResponseBody, HttpService, ReqwestConnector};
use parking_lot::Mutex;
use rand::Rng;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Put,
    /// `If-None-Match: *`
    Create,
    /// `If-Match`
    Swap,
    StartUpload,
    Part,
    EndUpload,
    List,
    ListUploads,
    Get,
    Head,
    Delete,
    AbortUpload,
}

impl Kind {
    pub const ALL: [Kind; 12] = [Kind::Put, Kind::Create, Kind::Swap, Kind::StartUpload, Kind::Part, Kind::EndUpload, Kind::List, Kind::ListUploads, Kind::Get, Kind::Head, Kind::Delete, Kind::AbortUpload];

    fn of(r: &HttpRequest) -> Kind {
        let q = r.uri().query().unwrap_or("");
        let has = |name: &str| q.split('&').any(|p| p.split('=').next() == Some(name));
        match *r.method() {
            Method::PUT if has("partNumber") => Kind::Part,
            Method::PUT if r.headers().contains_key("if-none-match") => Kind::Create,
            Method::PUT if r.headers().contains_key("if-match") => Kind::Swap,
            Method::PUT => Kind::Put,
            Method::POST if has("delete") => Kind::Delete,
            Method::POST if has("uploadId") => Kind::EndUpload,
            Method::POST => Kind::StartUpload,
            Method::DELETE if has("uploadId") => Kind::AbortUpload,
            Method::DELETE => Kind::Delete,
            Method::HEAD => Kind::Head,
            _ if has("list-type") || has("versions") => Kind::List,
            _ if has("uploads") => Kind::ListUploads,
            _ => Kind::Get,
        }
    }

    /// What S3 Standard asks for one in us-east-1 (list price, 2026-12).
    pub fn dollars(self) -> f64 {
        match self {
            Kind::Get | Kind::Head => 0.0004 / 1000.0,
            Kind::Delete | Kind::AbortUpload => 0.0,
            _ => 0.005 / 1000.0,
        }
    }

    pub fn writes(self) -> bool {
        matches!(self, Kind::Put | Kind::Create | Kind::Swap | Kind::Part)
    }
}

/// Requests by kind, and bytes: since the start, or between two moments.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tally {
    pub n: [u64; Kind::ALL.len()],
    pub up: u64,
    pub down: u64,
}

impl Tally {
    pub fn since(self, before: Tally) -> Tally {
        Tally { n: std::array::from_fn(|i| self.n[i] - before.n[i]), up: self.up - before.up, down: self.down - before.down }
    }

    pub fn dollars(&self) -> f64 {
        Kind::ALL.iter().map(|k| self.n[*k as usize] as f64 * k.dollars()).sum()
    }

    pub fn all(&self) -> u64 {
        self.n.iter().sum()
    }

    /// `12 Create, 3 Get`, each divided by `per`.
    pub fn per(&self, per: f64) -> String {
        let some: Vec<_> = Kind::ALL.iter().filter(|k| self.n[**k as usize] > 0).map(|k| format!("{} {k:?}", short(self.n[*k as usize] as f64 / per))).collect();
        if some.is_empty() { "none".into() } else { some.join(", ") }
    }
}

fn short(x: f64) -> String {
    if x >= 10.0 || x.fract() == 0.0 { format!("{x:.0}") } else { format!("{x:.2}") }
}

/// What happens to requests on purpose: chances of each write.
#[derive(Clone, Copy, Debug, Default)]
pub struct Trouble {
    /// 503 SlowDown, without asking storage. (Nobody can make S3 say that at will.)
    pub busy: f64,
    /// 409 ConditionalRequestConflict, of conditional writes: S3 says so while another request for the key is
    /// under way. Every other time that is an earlier attempt of the same write, which storage takes.
    pub conflict: f64,
    /// Storage does it, and the answer is lost.
    pub lost: f64,
    /// Storage gets it two times at once.
    pub twice: f64,
    /// The last request of an upload in parts never goes out.
    pub unfinished: bool,
}

#[derive(Debug)]
pub struct Seen {
    pub count: u64,
    /// The first such answer's body, without its ids.
    pub body: String,
}

/// An answer: its status and S3's code, if it's an error with one.
pub type Answer = (Kind, u16, String);

pub struct Meter {
    bucket: String,
    /// Every key begins with it.
    prefix: String,
    left: AtomicI64,
    /// Bytes, both ways.
    bytes_left: AtomicI64,
    /// Of another process: the requests it has said it may have sent, before it sent them. So what it is
    /// counted for holds also if it's killed.
    said: Option<Mutex<u64>>,
    /// The run is over: only cleaning up goes on.
    closed: AtomicBool,
    writing: AtomicI64,
    n: [AtomicU64; Kind::ALL.len()],
    up: AtomicU64,
    down: AtomicU64,
    pub answers: Mutex<BTreeMap<Answer, Seen>>,
    times: Mutex<BTreeMap<Kind, Vec<Duration>>>,
    pub trouble: Mutex<Trouble>,
    /// Requests refused, unanswered, doubled and in conflict on purpose.
    pub made: [AtomicU64; 4],
    spent: Notify,
    pub is_spent: AtomicBool,
    /// Something was stored under a version: the bucket keeps what is deleted.
    pub versioned: AtomicBool,
    pub holds: AtomicBool,
}

impl std::fmt::Debug for Meter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Meter({}/{})", self.bucket, self.prefix)
    }
}

/// So many requests at a time another process says it is going to send. Half of it is more than it ever
/// has on their way at once.
const SAID: u64 = 256;

fn error(kind: HttpErrorKind, what: &str) -> HttpError {
    HttpError::new(kind, std::io::Error::other(what.to_string()))
}

fn between<'a>(s: &'a str, from: &str, to: &str) -> Option<&'a str> {
    let s = &s[s.find(from)? + from.len()..];
    Some(&s[..s.find(to)?])
}

/// An error's body without what is different each time.
fn plain(body: &str) -> String {
    let mut out = body.to_string();
    for tag in ["RequestId", "HostId", "Resource", "Key", "BucketName", "x-amz-request-id"] {
        if let Some(id) = between(&out, &format!("<{tag}>"), &format!("</{tag}>")).map(String::from) {
            out = out.replace(&format!("<{tag}>{id}</{tag}>"), &format!("<{tag}>…</{tag}>"));
        }
    }
    out.replace('\n', " ").chars().take(400).collect()
}

impl Meter {
    pub fn new(bucket: &str, prefix: &str, requests: u64, bytes: u64, other: bool) -> Arc<Meter> {
        Arc::new(Meter {
            bucket: bucket.into(),
            prefix: prefix.into(),
            left: AtomicI64::new(requests as i64),
            bytes_left: AtomicI64::new(bytes as i64),
            said: other.then(Mutex::default),
            closed: AtomicBool::new(false),
            writing: AtomicI64::new(0),
            n: Default::default(),
            up: AtomicU64::new(0),
            down: AtomicU64::new(0),
            answers: Mutex::default(),
            times: Mutex::default(),
            trouble: Mutex::default(),
            made: Default::default(),
            spent: Notify::new(),
            is_spent: AtomicBool::new(false),
            versioned: AtomicBool::new(false),
            holds: AtomicBool::new(false),
        })
    }

    pub fn tally(&self) -> Tally {
        Tally { n: std::array::from_fn(|i| self.n[i].load(SeqCst)), up: self.up.load(SeqCst), down: self.down.load(SeqCst) }
    }

    /// How long requests of a kind took to the first byte of their answer, sorted; forgets them.
    pub fn take_times(&self) -> BTreeMap<Kind, Vec<Duration>> {
        let mut t = std::mem::take(&mut *self.times.lock());
        t.values_mut().for_each(|t| t.sort());
        t
    }

    /// Take so much out of the bounds, for another process.
    pub fn lend(&self, requests: u64, bytes: u64) {
        self.left.fetch_sub(requests as i64, SeqCst);
        self.bytes_left.fetch_sub(bytes as i64, SeqCst);
    }

    /// Of what was lent so much wasn't used, and what is known of the rest.
    pub fn returned(&self, requests: u64, bytes: u64, used: Tally) {
        self.left.fetch_add(requests as i64, SeqCst);
        self.bytes_left.fetch_add(bytes as i64, SeqCst);
        Kind::ALL.iter().for_each(|k| _ = self.n[*k as usize].fetch_add(used.n[*k as usize], SeqCst));
        self.up.fetch_add(used.up, SeqCst);
        self.down.fetch_add(used.down, SeqCst);
    }

    /// From here on nothing is written any more, whoever still tries. Cleaning up may go beyond the bound by
    /// so many requests. Returns when no write is on its way (each has its own 30 seconds).
    pub async fn close(&self, more: u64) {
        self.closed.store(true, SeqCst);
        self.left.fetch_max(0, SeqCst);
        self.left.fetch_add(more as i64, SeqCst);
        self.bytes_left.fetch_max(64 << 20, SeqCst);
        let end = Instant::now() + Duration::from_secs(40);
        while self.writing.load(SeqCst) > 0 && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub async fn spent(&self) {
        let told = self.spent.notified();
        if !self.is_spent.load(SeqCst) {
            told.await;
        }
    }

    /// Nothing but the run's own keys is read, written or listed.
    fn check(&self, kind: Kind, r: &HttpRequest) -> Result<(), HttpError> {
        let ours = match kind {
            Kind::List | Kind::ListUploads => {
                let asked = r.uri().query().unwrap_or("").split('&').find_map(|p| p.strip_prefix("prefix=")).unwrap_or("").replace("%2F", "/");
                asked.starts_with(&self.prefix)
            }
            Kind::Delete if r.method() == Method::POST => {
                let body = r.body().as_bytes().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
                body.contains("<Key>") && body.split("<Key>").skip(1).all(|k| k.starts_with(&self.prefix))
            }
            _ => r.uri().path().strip_prefix(&format!("/{}/", self.bucket)).is_some_and(|k| k.starts_with(&self.prefix) && !k.contains("/../")),
        };
        if !ours {
            return Err(error(HttpErrorKind::Unknown, &format!("refused here: {} {} isn't under {}", r.method(), r.uri().path(), self.prefix)));
        }
        if self.closed.load(SeqCst) && !matches!(kind, Kind::List | Kind::ListUploads | Kind::Delete | Kind::AbortUpload) {
            return Err(error(HttpErrorKind::Unknown, "refused here: the run is over"));
        }
        let up = r.body().content_length() as i64;
        if self.left.fetch_sub(1, SeqCst) <= 0 || self.bytes_left.fetch_sub(up, SeqCst) < up {
            return Err(self.spend());
        }
        if let Some(said) = &self.said {
            let mut said = said.lock();
            if self.tally().all() + SAID / 2 > *said {
                *said += SAID;
                println!("{} !{said}", crate::run::encode(self.tally()));
            }
        }
        Ok(())
    }

    fn spend(&self) -> HttpError {
        self.is_spent.store(true, SeqCst);
        self.spent.notify_waiters();
        error(HttpErrorKind::Unknown, "refused here: the run's bound is reached")
    }

    async fn send(&self, http: &HttpClient, kind: Kind, r: HttpRequest) -> Result<HttpResponse, HttpError> {
        // Counted before it's asked whether the run is over, or `close` could miss it.
        let _writing = (kind.writes() || kind == Kind::StartUpload || kind == Kind::EndUpload).then(|| Writing::new(&self.writing));
        self.check(kind, &r)?;
        self.n[kind as usize].fetch_add(1, SeqCst);
        self.up.fetch_add(r.body().content_length() as u64, SeqCst);
        let began = Instant::now();
        let answer = http.execute(r).await;
        let took = began.elapsed();
        let r = match answer {
            Ok(r) => r,
            Err(e) => {
                self.answers.lock().entry((kind, 0, format!("{:?}", e.kind()))).or_insert(Seen { count: 0, body: e.to_string() }).count += 1;
                return Err(e);
            }
        };
        let status = r.status();
        if r.headers().get("x-amz-version-id").is_some_and(|v| v != "null") {
            self.versioned.store(true, SeqCst);
        }
        if status.is_success() {
            self.times.lock().entry(kind).or_default().push(took);
            if kind != Kind::Head {
                let n = r.headers().get("content-length").and_then(|n| n.to_str().ok()?.parse::<u64>().ok()).unwrap_or(0);
                if self.bytes_left.fetch_sub(n as i64, SeqCst) < n as i64 {
                    return Err(self.spend());
                }
                self.down.fetch_add(n, SeqCst);
            }
            self.answers.lock().entry((kind, status.as_u16(), String::new())).or_insert(Seen { count: 0, body: String::new() }).count += 1;
            return Ok(r);
        }
        let (parts, body) = r.into_parts();
        let body = body.bytes().await?;
        let text = String::from_utf8_lossy(&body).into_owned();
        let code = between(&text, "<Code>", "</Code>").unwrap_or("").to_string();
        self.answers.lock().entry((kind, status.as_u16(), code)).or_insert_with(|| Seen { count: 0, body: plain(&text) }).count += 1;
        Ok(HttpResponse::from_parts(parts, HttpResponseBody::from(body)))
    }
}

struct Writing<'a>(&'a AtomicI64);

impl<'a> Writing<'a> {
    fn new(n: &'a AtomicI64) -> Self {
        n.fetch_add(1, SeqCst);
        Writing(n)
    }
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// What S3 says with a status, as it documents it.
fn refusal(status: StatusCode) -> String {
    let (code, message) = match status {
        StatusCode::CONFLICT => ("ConditionalRequestConflict", "The conditional request cannot succeed due to a conflicting operation against this resource."),
        _ => ("SlowDown", "Please reduce your request rate."),
    };
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>{code}</Code><Message>{message}</Message><RequestId>0</RequestId></Error>")
}

/// The answer to `r` is `status`, from a server that says nothing else: so it comes over HTTP like any other.
/// (A client that only speaks TLS can't ask it, and gets the answer made here.)
async fn refuse(http: &HttpClient, mut r: HttpRequest, status: StatusCode) -> Result<HttpResponse, HttpError> {
    static SERVER: tokio::sync::OnceCell<Option<std::net::SocketAddr>> = tokio::sync::OnceCell::const_new();
    let server = async { tokio::net::TcpListener::bind("127.0.0.1:0").await.ok().and_then(|l| Some((l.local_addr().ok()?, tokio::spawn(refuses(l)))).map(|s| s.0)) };
    let at = if r.uri().scheme_str() == Some("http") { *SERVER.get_or_init(|| server).await } else { None };
    let Some(at) = at else {
        let made = http::Response::builder().status(status).header("content-type", "application/xml");
        return Ok(made.body(HttpResponseBody::from(Bytes::from(refusal(status)))).expect("a status and a header"));
    };
    *r.uri_mut() = format!("http://{at}/{}", status.as_u16()).parse().expect("an address and a number");
    r.headers_mut().remove("host");
    http.execute(r).await
}

/// `PUT /<status>` is answered with that status, once its body is there.
async fn refuses(listener: tokio::net::TcpListener) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    while let Ok((mut io, _)) = listener.accept().await {
        tokio::spawn(async move {
            let (mut got, mut head) = (Vec::new(), None);
            while head.is_none() {
                if io.read_buf(&mut got).await? == 0 {
                    return Ok(());
                }
                head = got.windows(4).position(|w| w == b"\r\n\r\n").map(|at| at + 4);
            }
            let head = head.expect("just found");
            let text = String::from_utf8_lossy(&got[..head]).to_ascii_lowercase();
            let status = text.split(['/', ' ']).find_map(|w| w.parse::<u16>().ok()).unwrap_or(500);
            let length = text.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse::<usize>().ok());
            let whole = |got: &[u8]| length.map_or_else(|| got.ends_with(b"0\r\n\r\n"), |n| got.len() >= head + n);
            while !whole(&got) && io.read_buf(&mut got).await? > 0 {}
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let body = refusal(status);
            let answer = format!("HTTP/1.1 {status}\r\ncontent-type: application/xml\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            io.write_all(answer.as_bytes()).await?;
            io.shutdown().await
        });
    }
}

/// The client under every store of the run.
#[derive(Clone, Debug)]
pub struct Wire {
    pub meter: Arc<Meter>,
    http: Option<HttpClient>,
}

impl Wire {
    pub fn new(meter: Arc<Meter>) -> Wire {
        Wire { meter, http: None }
    }
}

impl HttpConnector for Wire {
    fn connect(&self, options: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(Wire { meter: self.meter.clone(), http: Some(ReqwestConnector::default().connect(options)?) }))
    }
}

#[async_trait::async_trait]
impl HttpService for Wire {
    async fn call(&self, r: HttpRequest) -> Result<HttpResponse, HttpError> {
        let (kind, m, http) = (Kind::of(&r), &self.meter, self.http.as_ref().expect("made by connect"));
        let t = *m.trouble.lock();
        if t.unfinished && kind == Kind::EndUpload {
            m.holds.store(true, SeqCst);
            std::future::pending::<()>().await;
        }
        let dice = if kind.writes() { rand::thread_rng().gen_range(0.0..1.0) } else { 1.0 };
        if dice < t.busy {
            m.made[0].fetch_add(1, SeqCst);
            return refuse(http, r, StatusCode::SERVICE_UNAVAILABLE).await;
        }
        if matches!(kind, Kind::Create | Kind::Swap) && rand::thread_rng().gen_bool(t.conflict) {
            if m.made[3].fetch_add(1, SeqCst) % 2 == 0 {
                m.send(http, kind, r.clone()).await?;
            }
            return refuse(http, r, StatusCode::CONFLICT).await;
        }
        if dice < t.busy + t.lost {
            m.send(http, kind, r).await?;
            m.made[1].fetch_add(1, SeqCst);
            return Err(error(HttpErrorKind::Interrupted, "the answer was lost on purpose"));
        }
        if dice < t.busy + t.lost + t.twice {
            m.made[2].fetch_add(1, SeqCst);
            return futures::join!(m.send(http, kind, r.clone()), m.send(http, kind, r)).0;
        }
        m.send(http, kind, r).await
    }
}
