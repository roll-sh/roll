//! rolld's logs and metrics (docs/cloud/README.md, "Logs" and "Metrics").
//!
//! `ROLL_LOG_FORMAT=text` (the default) is tracing's usual format. `json` writes one JSON object
//! per line on stdout: `timestamp`, `level`, `target`, `msg` and the event's fields.
//!
//! Every HTTP request rolld answers (the internal API's routers, and the edge's HTTPS listener)
//! gets one access line, when its response body ends: `listener`, `method`, `route` (the matched
//! pattern, never the path: no tenant names, tokens or query strings), `product`, numeric
//! `status`, `duration_ms` (until the body ended), `ttfb_ms` (until the response head) and
//! `bytes` (response body). In JSON the line is also a CloudWatch Embedded Metric Format record
//! (`_aws`): `Latency` (= `ttfb_ms`), `Requests` and `Http5xx` in the `RollCloud` namespace, by
//! `product` and fleet-wide (`service`). A 503 that says a repo's index is still being built (roll
//! code's searches) has `indexing: true` and isn't an `Http5xx`: nothing failed. A request another node forwarded here is logged with
//! `forwarded: true` and no metrics but `Held`, so nothing is counted twice. In text, access lines are
//! `debug` events under the `access` target (`RUST_LOG=access=debug`).
//!
//! A request that had its thread for more than [`HELD`] without a break says so (`held_ms`, and the metric `Held` by `route`): nothing
//! else ran on that thread meanwhile, and what stood in its queue waited. It's the time on the clock of the request's longest step, or of
//! its body's. Not in it: what it did aside (`steps::aside`), which holds nobody up, or by tasks of its own, and requests whose client
//! left before the answer, which have no line.
//!
//! The cluster's lease counters ([`roll_cluster::Stats`]) go out every minute, and once more
//! after a drain, as `Handoffs`, `HandoffFailures`, `LeaseTakeovers` and `LeasesFenced`.
//!
//! A process that was asked to stop says at its end how late its runtime was meanwhile (`RuntimeLate`).

use axum::body::Body;
use axum::extract::{MatchedPath, Request};
use axum::http::{Method, Response};
use axum::middleware::Next;
use bytes::Bytes;
use clap::ValueEnum;
use http_body::{Frame, SizeHint};
use serde_json::{Map, Value, json};
use std::io::Write as _;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tracing::field::{Field, Visit};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

pub const NAMESPACE: &str = "RollCloud";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

static JSON: AtomicBool = AtomicBool::new(false);

fn json_on() -> bool {
    JSON.load(Ordering::Relaxed)
}

const DEFAULT_FILTER: &str = "info,pg_proxy=info,pg_control=info,pg_storage=info,redis_server=info,redis_control=info,stream_broker=info,tasks=info,code_control=info,code_store=info,code_git=info,code_review=info,code_index=info,mq_core=info,mq_amqp=info,mq_cluster=info,mq_mgmt=info,mq_http=info,mq_mqtt=info,mq_stomp=info,mq_shovel=info,nosql_server=info,nosql_control=info,nosql_storage=info,s3_store=info,s3_server=info,s3_control=info";

pub fn init(format: LogFormat) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| DEFAULT_FILTER.into());
    match format {
        LogFormat::Text => tracing_subscriber::fmt().with_env_filter(filter).init(),
        LogFormat::Json => {
            JSON.store(true, Ordering::Relaxed);
            tracing_subscriber::fmt().with_env_filter(filter).event_format(JsonLines).init();
        }
    }
}

fn timestamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// One line: `timestamp`, `level`, `target`, `msg`, then `fields`.
fn line(level: &str, target: &str, msg: &str, fields: Map<String, Value>) -> Map<String, Value> {
    let mut o = Map::new();
    o.insert("timestamp".into(), timestamp().into());
    o.insert("level".into(), level.into());
    o.insert("target".into(), target.into());
    o.insert("msg".into(), msg.into());
    for (k, v) in fields {
        o.entry(k).or_insert(v);
    }
    o
}

/// Write a whole line at once (stdout's lock is taken per write, so lines never interleave).
fn write_line(o: Map<String, Value>) {
    let mut s = Value::Object(o).to_string();
    s.push('\n');
    let _ = std::io::stdout().write_all(s.as_bytes());
}

/// tracing events as JSON lines.
struct JsonLines;

struct Fields<'a>(&'a mut Map<String, Value>);

impl Fields<'_> {
    fn put(&mut self, field: &Field, v: Value) {
        let name = match field.name() {
            "message" => "msg",
            n => n,
        };
        // An event's field never replaces the line's own keys.
        let name = match name {
            "timestamp" | "level" | "target" | "_aws" => format!("field_{name}"),
            n => n.to_string(),
        };
        self.0.insert(name, v);
    }
}

impl Visit for Fields<'_> {
    fn record_f64(&mut self, f: &Field, v: f64) {
        self.put(f, json!(v));
    }
    fn record_i64(&mut self, f: &Field, v: i64) {
        self.put(f, v.into());
    }
    fn record_u64(&mut self, f: &Field, v: u64) {
        self.put(f, v.into());
    }
    fn record_bool(&mut self, f: &Field, v: bool) {
        self.put(f, v.into());
    }
    fn record_str(&mut self, f: &Field, v: &str) {
        self.put(f, v.into());
    }
    fn record_error(&mut self, f: &Field, v: &(dyn std::error::Error + 'static)) {
        self.put(f, v.to_string().into());
    }
    fn record_debug(&mut self, f: &Field, v: &dyn std::fmt::Debug) {
        self.put(f, format!("{v:?}").into());
    }
}

impl<S, N> FormatEvent<S, N> for JsonLines
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(&self, _: &FmtContext<'_, S, N>, mut w: Writer<'_>, event: &tracing::Event<'_>) -> std::fmt::Result {
        let meta = event.metadata();
        let mut fields = Map::new();
        event.record(&mut Fields(&mut fields));
        let msg = match fields.remove("msg") {
            Some(Value::String(s)) => s,
            Some(v) => v.to_string(),
            None => String::new(),
        };
        writeln!(w, "{}", Value::Object(line(meta.level().as_str(), meta.target(), &msg, fields)))
    }
}

// ---- metrics ----

/// The `_aws` member of an Embedded Metric Format record: `metrics` (name, unit) by each set of
/// `dimensions`. The line must carry every metric and dimension as a top-level field.
fn emf(metrics: &[(&str, &str)], dimensions: &[&[&str]]) -> Value {
    emf_of(&[(metrics, dimensions)])
}

/// Metrics (name, unit), and the sets of dimensions that each of them has.
type Metrics<'a> = (&'a [(&'a str, &'a str)], &'a [&'a [&'a str]]);

/// The same where not all metrics have the same dimensions.
fn emf_of(all: &[Metrics<'_>]) -> Value {
    let directive = |(metrics, dimensions): &Metrics<'_>| {
        json!({
            "Namespace": NAMESPACE,
            "Dimensions": dimensions,
            "Metrics": metrics.iter().map(|(name, unit)| json!({ "Name": name, "Unit": unit })).collect::<Vec<_>>(),
        })
    };
    json!({ "Timestamp": epoch_ms(), "CloudWatchMetrics": all.iter().map(directive).collect::<Vec<_>>() })
}

/// `service`, the fleet-wide dimension's value.
const SERVICE: &str = "rolld";

// ---- access lines ----

/// The route an inner router matched, and its longest step so far, handed to the edge's listener (which logs the request).
#[derive(Clone)]
struct Routed(String, Duration);

/// A step that took longer is in the access line.
const HELD: Duration = Duration::from_millis(100);

/// What we know of a request once its response head is out.
struct Access {
    listener: &'static str,
    method: Method,
    route: String,
    product: &'static str,
    forwarded: bool,
    indexing: bool,
    status: u16,
    started: Instant,
    ttfb: Duration,
    /// The longest step until now.
    step: Duration,
}

/// Whether an answer says that a repo's index is still being built.
fn indexing(resp: &Response<Body>) -> bool {
    resp.extensions().get::<roll_cluster::Indexing>().is_some()
}

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1e6).round() / 1e3
}

impl Access {
    fn fields(&self, bytes: u64) -> Map<String, Value> {
        let mut f = Map::new();
        f.insert("listener".into(), self.listener.into());
        f.insert("method".into(), roll_net::said::method_name(self.method.as_str()).into());
        f.insert("route".into(), self.route.clone().into());
        f.insert("product".into(), self.product.into());
        f.insert("status".into(), self.status.into());
        f.insert("duration_ms".into(), json!(ms(self.started.elapsed())));
        f.insert("ttfb_ms".into(), json!(ms(self.ttfb)));
        f.insert("bytes".into(), bytes.into());
        if self.indexing {
            f.insert("indexing".into(), true.into());
        }
        let mut metrics: Vec<Metrics<'_>> = Vec::new();
        if self.forwarded {
            f.insert("forwarded".into(), true.into());
        } else {
            f.insert("Latency".into(), json!(ms(self.ttfb)));
            f.insert("Requests".into(), 1.into());
            f.insert("Http5xx".into(), u8::from(self.status >= 500 && !self.indexing).into());
            metrics.push((&[("Latency", "Milliseconds"), ("Requests", "Count"), ("Http5xx", "Count")], &[&["product"], &["service"]]));
        }
        // (Also of one that another node sent: it was this one's thread.)
        if let Some(held) = self.held() {
            f.insert("held_ms".into(), json!(ms(held)));
            f.insert("Held".into(), json!(ms(held)));
            metrics.push((&[("Held", "Milliseconds")], &[&["route"], &["service"]]));
        }
        if !metrics.is_empty() {
            f.insert("service".into(), SERVICE.into());
            f.insert("_aws".into(), emf_of(&metrics));
        }
        f
    }

    fn held(&self) -> Option<Duration> {
        (self.step > HELD).then_some(self.step)
    }

    fn emit(&self, bytes: u64) {
        if json_on() {
            write_line(line("INFO", "access", "request", self.fields(bytes)));
        } else {
            let (method, route) = (roll_net::said::method_name(self.method.as_str()), self.route.as_str());
            tracing::debug!(target: "access", listener = self.listener, method, route, product = self.product, status = self.status, duration_ms = ms(self.started.elapsed()), bytes, forwarded = self.forwarded, indexing = self.indexing, held_ms = self.held().map(ms), "request");
        }
    }

    /// Log the request once `resp`'s body ends (or is dropped).
    fn wrap(self, resp: Response<Body>) -> Response<Body> {
        resp.map(|inner| Body::new(Counted { inner, access: Some(self), bytes: 0 }))
    }
}

/// A response body that counts its bytes and logs its request when it ends.
struct Counted {
    inner: Body,
    access: Option<Access>,
    bytes: u64,
}

impl Counted {
    fn finish(&mut self) {
        if let Some(a) = self.access.take() {
            a.emit(self.bytes);
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.finish();
    }
}

impl http_body::Body for Counted {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = &mut *self;
        let step = steps::Step::begins();
        let r = Pin::new(&mut this.inner).poll_frame(cx);
        if let Some(a) = &mut this.access {
            a.step = a.step.max(step.held());
        }
        match &r {
            Poll::Ready(Some(Ok(f))) => {
                if let Some(d) = f.data_ref() {
                    this.bytes += d.len() as u64;
                }
            }
            Poll::Ready(_) => this.finish(),
            Poll::Pending => {}
        }
        r
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// The product a matched route belongs to; git's smart-HTTP routes are `git` (pushes and clones
/// take as long as the pack, which mustn't count as code's API latency). What waits for an owner's
/// machine to answer (up to 30 s from a busy or waking sandbox) is `machines` for the same reason:
/// it once rolled a good release back (2026-12-25). So is all that's asked of one sandbox: reading
/// a run waits up to 20 s for its output. An MCP tool can wait for one too, or for a person's
/// approval.
fn route_product(route: &str) -> &'static str {
    if route == "/git" || route.starts_with("/git/") {
        return "git";
    }
    if route == "/v1/code/mcp" {
        return "mcp";
    }
    if let Some(agents) = route.strip_prefix("/v1/code/agents/{owner}/")
        && (["machines/{machine}/commands", "machines/{machine}/projects"].contains(&agents) || agents.starts_with("sandboxes/{id}/") || agents == "gateway" || agents.starts_with("gateway/"))
    {
        return "machines";
    }
    // roll secrets is always on (no ROLL_PRODUCTS switch), so it isn't a `Product`.
    if route == "/v1/secrets" || route.starts_with("/v1/secrets/") {
        return "secrets";
    }
    crate::products::Product::of_route(route).map_or(SERVICE, crate::products::Product::name)
}

const UNMATCHED: &str = "unmatched";

/// The access-log layer for rolld's routers (`Router::layer(axum::middleware::from_fn(access))`,
/// so the matched route is known). Behind the edge's HTTPS listener it only reports the route:
/// the listener logs the request.
pub async fn access(req: Request, next: Next) -> Response<Body> {
    let started = Instant::now();
    let route = req.extensions().get::<MatchedPath>().map_or(UNMATCHED, |m| m.as_str()).to_string();
    if let Some(asked) = req.extensions().get::<roll_edge::drain::Route>().filter(|_| route != UNMATCHED) {
        asked.is(&route);
    }
    let via_edge = req.extensions().get::<roll_edge::http::ViaEdge>().is_some();
    let forwarded = req.extensions().get::<roll_cluster::Forwarded>().is_some();
    let method = req.method().clone();
    let (mut resp, step) = steps::longest(next.run(req)).await;
    if via_edge {
        resp.extensions_mut().insert(Routed(route, step));
        return resp;
    }
    let product = route_product(&route);
    let indexing = indexing(&resp);
    Access { listener: "api", method, route, product, forwarded, indexing, status: resp.status().as_u16(), started, ttfb: started.elapsed(), step }.wrap(resp)
}

/// The product whose host it is.
fn by_host(host: &roll_edge::Host) -> Option<&'static str> {
    use roll_edge::Host;
    match host {
        Host::Redis(_) => Some("redis"),
        Host::Kafka(_) => Some("streams"),
        Host::Tasks => Some("tasks"),
        Host::S3 { .. } => Some("storage"),
        Host::Nosql(_) => Some("nosql"),
        Host::Sqlite(_) => Some("sqlite"),
        Host::Mq(_) => Some("queues"),
        Host::Search(_) => Some("search"),
        Host::Preview(_) => Some("preview"),
        Host::App(_) | Host::Custom => Some("apps"),
        Host::Oci => Some("packages"),
        // A model gateway's public address: the host names the owner, so only this is logged.
        Host::Gateway(_) => Some("gateway"),
        Host::Dashboard | Host::Api | Host::Git | Host::Pg(_) | Host::Mysql(_) | Host::Site(_) | Host::Origin | Host::Unknown => None,
    }
}

/// What a log calls a request at the edge: its route's pattern, or what its host is for, and the product.
fn route_at(host: &roll_edge::Host, routed: Option<String>) -> (String, &'static str) {
    match (routed, by_host(host)) {
        (Some(r), Some(p)) => (r, p),
        (Some(r), None) => {
            let p = route_product(&r);
            (r, p)
        }
        (None, Some(p)) => (p.to_string(), p),
        (None, None) if matches!(host, roll_edge::Host::Dashboard) => ("dashboard".to_string(), "dashboard"),
        // Answered by the edge itself (an unknown host, a missing origin-pull certificate).
        (None, None) => ("edge".to_string(), "edge"),
    }
}

/// The edge HTTPS listener's access lines.
pub struct EdgeAccess;

/// A client that left sooner isn't worth a line: browsers give requests up all the time.
const LEFT: Duration = Duration::from_secs(1);

impl roll_edge::http::Observe for EdgeAccess {
    fn name(&self, host: &roll_edge::Host) -> &'static str {
        by_host(host).unwrap_or(if matches!(host, roll_edge::Host::Dashboard) { "dashboard" } else { UNMATCHED })
    }

    fn observe(&self, host: &roll_edge::Host, method: &Method, started: Instant, resp: Response<Body>) -> Response<Body> {
        let (routed, step) = resp.extensions().get::<Routed>().map(|r| (r.0.clone(), r.1)).unzip();
        let (route, product) = route_at(host, routed);
        let status = resp.status().as_u16();
        let indexing = indexing(&resp);
        Access { listener: "https", method: method.clone(), route, product, forwarded: false, indexing, status, started, ttfb: started.elapsed(), step: step.unwrap_or_default() }.wrap(resp)
    }

    fn left(&self, host: &roll_edge::Host, method: &Method, started: Instant, route: Option<&str>, stopping: bool) {
        let waited = started.elapsed();
        if waited < LEFT {
            return;
        }
        let (route, product) = route_at(host, route.map(str::to_string));
        let method = roll_net::said::method_name(method.as_str());
        tracing::info!(method, route, product, waited_ms = waited.as_millis() as u64, stopping, "edge: a client left before its answer began");
    }
}

/// One sample per build. Average the binary counters for coverage and
/// fallback rate. No repository names, user paths or request data.
pub fn checkout_root(m: code_control::prepared::Metrics) {
    if !json_on() { return; }
    let mut fields = Map::new();
    fields.insert("service".into(), SERVICE.into());
    fields.insert("CheckoutBuildLag".into(), m.lag_ms.into());
    fields.insert("CheckoutBuildTime".into(), m.build_ms.into());
    fields.insert("CheckoutBytes".into(), m.bytes.into());
    fields.insert("CheckoutCovered".into(), u64::from(m.covered).into());
    fields.insert("CheckoutFallback".into(), u64::from(!m.covered).into());
    fields.insert("CheckoutLeaseLost".into(), u64::from(m.lost_lease).into());
    fields.insert("_aws".into(), emf(&[
        ("CheckoutBuildLag", "Milliseconds"), ("CheckoutBuildTime", "Milliseconds"),
        ("CheckoutBytes", "Bytes"), ("CheckoutCovered", "Count"),
        ("CheckoutFallback", "Count"), ("CheckoutLeaseLost", "Count"),
    ], &[&["service"]]));
    write_line(line("INFO", "metrics", "checkout", fields));
}

// ---- roll code's places ----

/// Every minute from now on (JSON logs only): how often somebody was told that the server is busy looking through repositories, or with
/// code searches ([`code_control::places`]).
pub fn watch_code_places(node: String, code: &Arc<code_control::Code>) {
    if !json_on() {
        return;
    }
    let code = Arc::downgrade(code);
    tokio::spawn(async move {
        let mut before = code_control::places::Busy::default();
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.tick().await;
        loop {
            tick.tick().await;
            let Some(now) = code.upgrade().map(|c| c.busy_so_far()) else { return };
            write_line(line("INFO", "metrics", "code places", code_places_fields(&node, now, before)));
            before = now;
        }
    });
}

fn code_places_fields(node: &str, now: code_control::places::Busy, before: code_control::places::Busy) -> Map<String, Value> {
    let mut f = Map::new();
    f.insert("node".into(), node.into());
    f.insert("service".into(), SERVICE.into());
    f.insert("CodeLooksBusy".into(), (now.looks - before.looks).into());
    f.insert("CodeSearchesBusy".into(), (now.searches - before.searches).into());
    f.insert("_aws".into(), emf(&[("CodeLooksBusy", "Count"), ("CodeSearchesBusy", "Count")], &[&["service"]]));
    f
}

// ---- the system database ----

/// Every minute from now on (JSON logs only): for how many seconds of it the system database didn't answer, how many calls ended for
/// that or were refused, and which connections were opened. (The first line has all those of the process' start.)
pub fn watch_system_database(node: String) {
    if !json_on() {
        return;
    }
    tokio::spawn(async move {
        let (mut before, mut had, mut gone) = (code_sql::away_so_far(), Default::default(), code_sql::Ended::default());
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.tick().await;
        loop {
            tick.tick().await;
            let (now, opened, ended) = (code_sql::away_so_far(), code_sql::opened_so_far(), code_sql::ended_so_far());
            let mut f = system_database_fields(&node, (now.0 - before.0, now.1 - before.1), &had, &opened, &code_sql::longest_waits());
            // Idle ones: that the server ended (or something between), and that were closed as they were old.
            f.insert("ended_idle".into(), (ended.by_others - gone.by_others).into());
            f.insert("closed_old".into(), (ended.old - gone.old).into());
            write_line(line("INFO", "metrics", "system database", f));
            (before, had, gone) = (now, opened, ended);
        }
    });
}

type Opened = std::collections::BTreeMap<Arc<str>, code_sql::Opened>;

/// `away`: for how many ms, and how many calls ended for it. `had`: what was `opened` when the last line was written. `longest`: that
/// somebody waited for a connection of each pool since then.
fn system_database_fields(node: &str, away: (u64, u64), had: &Opened, opened: &Opened, longest: &std::collections::BTreeMap<Arc<str>, Duration>) -> Map<String, Value> {
    let (mut all, mut pools) = (code_sql::Opened::default(), Map::new());
    for (pool, now) in opened {
        let was = had.get(pool).copied().unwrap_or_default();
        let new = now.since(was);
        if new.connections + new.handed + new.waits > 0 {
            let longest = longest.get(pool).copied().unwrap_or_default();
            pools.insert(pool.to_string(), json!({ "opened": new.connections, "in_place": new.in_place, "handed": new.handed, "ms": new.took.as_millis() as u64, "waits": new.waits, "waited_ms": new.waited.as_millis() as u64, "longest_wait_ms": longest.as_millis() as u64 }));
        }
        all += new;
    }
    let mut f = Map::new();
    f.insert("node".into(), node.into());
    f.insert("service".into(), SERVICE.into());
    let metrics = [
        ("SystemDatabaseAway", "Milliseconds", away.0),
        ("SystemDatabaseRefused", "Count", away.1),
        ("SystemDatabaseOpened", "Count", all.connections),
        ("SystemDatabaseOpening", "Milliseconds", all.took.as_millis() as u64),
    ];
    metrics.iter().for_each(|(name, _, n)| _ = f.insert((*name).into(), (*n).into()));
    f.insert("opened_in_place".into(), all.in_place.into());
    f.insert("handed_over".into(), all.handed.into());
    f.insert("waits".into(), all.waits.into());
    f.insert("waited_ms".into(), (all.waited.as_millis() as u64).into());
    f.insert("longest_wait_ms".into(), (longest.values().max().copied().unwrap_or_default().as_millis() as u64).into());
    f.insert("opened_by".into(), pools.into());
    f.insert("_aws".into(), emf(&metrics.map(|(name, unit, _)| (name, unit)), &[&["service"]]));
    f
}

// ---- roll sqlite and roll mysql ----

/// What only an alarm tells anybody (docs/databases/README.md, "What to watch").
#[derive(Clone, Copy, Debug, Default)]
pub struct DatabaseSignals {
    /// How long the oldest write has been waiting for object storage.
    pub store_wait: Duration,
    /// For how long of the time since the last line somebody found no memory because the node was full, and not for their own plan's sake.
    pub node_full: Duration,
    /// Since when some garbage isn't collected (Unix ms).
    pub garbage_stopped_ms: Option<i64>,
    /// How many restored databases aren't ready, and since when the one that has waited longest (Unix ms).
    pub restoring: (u64, Option<i64>),
    /// Where roll mysql is on, with the worst of its commands since the last line.
    pub mysql: Option<(mysql_control::engine::Signals, mysql_server::Worst)>,
}

impl DatabaseSignals {
    /// `told`: what roll mysql's clients had been told when the last line was written.
    fn fields(&self, node: &str, now_ms: i64, told: mysql_server::Told) -> Map<String, Value> {
        let mut f = Map::new();
        f.insert("node".into(), node.into());
        f.insert("service".into(), SERVICE.into());
        let mut all: Vec<(&str, &str, u64)> = vec![
            ("StoreWait", "Milliseconds", self.store_wait.as_millis() as u64),
            ("DatabasesNodeFull", "Milliseconds", self.node_full.as_millis() as u64),
            ("GarbageStoppedHours", "Count", self.garbage_stopped_ms.map_or(0, |since| (now_ms - since).max(0) as u64 / 3_600_000)),
            ("Restoring", "Count", self.restoring.0),
            ("RestoringMinutes", "Count", self.restoring.1.map_or(0, |since| (now_ms - since).max(0) as u64 / 60_000)),
        ];
        if let Some((m, worst)) = &self.mysql {
            all.extend([
                ("MysqlNoPlace", "Count", m.told.no_place - told.no_place),
                ("MysqlNoMemory", "Count", m.told.no_memory - told.no_memory),
                ("MysqlFailed", "Count", m.told.failed - told.failed),
                ("MysqlMemory", "Percent", m.memory as u64),
                ("MysqlUnflushed", "Percent", m.unflushed as u64),
                ("MysqlOpen", "Count", m.open as u64),
                ("MysqlHeld", "Milliseconds", worst.held_ms),
                ("MysqlReady", "Milliseconds", worst.ready_ms),
                ("MysqlWrong", "Count", m.told.wrong - told.wrong),
                ("MysqlOldPassword", "Count", m.told.old - told.old),
                ("MysqlBraked", "Count", m.told.braked - told.braked),
                ("MysqlGuessedFrom", "Count", m.guessed_from as u64),
            ]);
        }
        all.iter().for_each(|(name, _, n)| _ = f.insert((*name).into(), (*n).into()));
        f.insert("_aws".into(), emf(&all.iter().map(|(name, unit, _)| (*name, *unit)).collect::<Vec<_>>(), &[&["service"]]));
        f
    }
}

/// Publishes them (JSON logs only).
pub struct DatabaseMetrics {
    node: String,
    read: Box<dyn Fn() -> DatabaseSignals + Send + Sync>,
    told: std::sync::Mutex<mysql_server::Told>,
}

impl DatabaseMetrics {
    /// Every minute from now on; `flush` once more when the node has stopped.
    pub fn start(node: String, read: impl Fn() -> DatabaseSignals + Send + Sync + 'static) -> Arc<DatabaseMetrics> {
        let m = Arc::new(DatabaseMetrics { node, read: Box::new(read), told: Default::default() });
        if json_on() {
            let weak = Arc::downgrade(&m);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(ClusterMetrics::EVERY);
                loop {
                    tick.tick().await;
                    let Some(m) = weak.upgrade() else { return };
                    // It asks the catalog: off the async threads.
                    let _ = tokio::task::spawn_blocking(move || m.flush()).await;
                }
            });
        }
        m
    }

    pub fn flush(&self) {
        if !json_on() {
            return;
        }
        let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
        // (Before it's read: the minute's line and the last one may come at once, and what is read later is never less.)
        let mut told = self.told.lock().unwrap_or_else(|e| e.into_inner());
        let signals = (self.read)();
        write_line(line("INFO", "metrics", "databases", signals.fields(&self.node, now_ms, *told)));
        *told = signals.mysql.map_or_else(Default::default, |(m, _)| m.told);
    }
}

// ---- cluster metrics ----

/// Publishes the cluster's lease counters (JSON logs only).
pub struct ClusterMetrics {
    cluster: Arc<roll_cluster::Cluster>,
    last: std::sync::Mutex<roll_cluster::Stats>,
}

impl ClusterMetrics {
    pub const EVERY: Duration = Duration::from_secs(60);

    /// Every minute from now on; `flush` once more after a drain.
    pub fn start(cluster: Arc<roll_cluster::Cluster>) -> Arc<ClusterMetrics> {
        let m = Arc::new(ClusterMetrics { cluster, last: std::sync::Mutex::new(roll_cluster::Stats::default()) });
        if json_on() {
            let weak = Arc::downgrade(&m);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Self::EVERY);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    let Some(m) = weak.upgrade() else { return };
                    m.flush();
                }
            });
        }
        m
    }

    /// What changed since the last line, as one EMF line.
    fn fields(node: &str, d: roll_cluster::Stats) -> Map<String, Value> {
        let mut f = Map::new();
        f.insert("node".into(), node.into());
        f.insert("service".into(), SERVICE.into());
        f.insert("Handoffs".into(), d.handoffs.into());
        f.insert("HandoffFailures".into(), d.handoff_failures.into());
        f.insert("LeaseTakeovers".into(), d.takeovers.into());
        f.insert("LeasesFenced".into(), d.fenced.into());
        f.insert("NodeRequestsUnsaid".into(), d.unsaid.into());
        f.insert("NodeRequestsFromBefore".into(), d.from_before.into());
        f.insert("NodeRequestsTurnedAway".into(), d.turned_away.into());
        f.insert("_aws".into(), emf(&["Handoffs", "HandoffFailures", "LeaseTakeovers", "LeasesFenced", "NodeRequestsUnsaid", "NodeRequestsFromBefore", "NodeRequestsTurnedAway"].map(|n| (n, "Count")), &[&["service"]]));
        f
    }

    pub fn flush(&self) {
        if !json_on() {
            return;
        }
        let now = self.cluster.stats();
        let d = {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            let d = roll_cluster::Stats {
                handoffs: now.handoffs - last.handoffs,
                handoff_failures: now.handoff_failures - last.handoff_failures,
                takeovers: now.takeovers - last.takeovers,
                fenced: now.fenced - last.fenced,
                unsaid: now.unsaid - last.unsaid,
                from_before: now.from_before - last.from_before,
                turned_away: now.turned_away - last.turned_away,
            };
            *last = now;
            d
        };
        write_line(line("INFO", "metrics", "cluster", Self::fields(self.cluster.node_id(), d)));
    }
}

// ---- a stop ----

/// How late rolld's runtime is while the process stops: a task sleeps [`Stop::NAP`] again and again, and is late when no worker is
/// free to wake it. So a high number says that something held all of them, or that the machine had too much to do. A low one doesn't
/// say that nothing was held up: with one worker blocked another wakes this task in time, and what the blocked one was to run next
/// waits unseen. (A process that isn't asked to stop has none of this, and a stop that hangs before the products store their rest
/// ends without the line.)
struct Stop {
    node: String,
    began: Instant,
    seen: Mutex<Seen>,
}

struct Seen {
    /// When the task is to wake up next.
    due: Instant,
    most: Duration,
    /// How often it was more than [`Stop::LATE`].
    often: u32,
    said: bool,
}

static STOP: OnceLock<Stop> = OnceLock::new();

impl Stop {
    const NAP: Duration = Duration::from_millis(5);
    const LATE: Duration = Duration::from_millis(50);
}

impl Seen {
    fn wakes(&mut self, now: Instant) {
        let late = now.saturating_duration_since(self.due);
        self.most = self.most.max(late);
        self.often += u32::from(late > Stop::LATE);
        self.due = now + Stop::NAP;
    }
}

/// This process was asked to stop.
pub fn stop_begins(node: &str) {
    let began = Instant::now();
    let seen = Mutex::new(Seen { due: began + Stop::NAP, most: Duration::ZERO, often: 0, said: false });
    if STOP.set(Stop { node: node.into(), began, seen }).is_err() {
        return;
    }
    tokio::spawn(async {
        let stop = STOP.get().expect("it was set");
        loop {
            tokio::time::sleep(Stop::NAP).await;
            stop.seen.lock().unwrap_or_else(|e| e.into_inner()).wakes(Instant::now());
        }
    });
}

/// The process ends, by itself or because its time is over: one line, if it was asked to stop.
pub fn stop_ends() {
    let Some(stop) = STOP.get() else { return };
    let (most, often) = {
        let mut seen = stop.seen.lock().unwrap_or_else(|e| e.into_inner());
        if std::mem::replace(&mut seen.said, true) {
            return;
        }
        // (The task may be late just now.)
        seen.wakes(Instant::now());
        (seen.most.as_millis() as u64, seen.often)
    };
    let took = stop.began.elapsed().as_millis() as u64;
    if !json_on() {
        tracing::info!(runtime_late_ms = most, late_over_50_ms = often, stop_ms = took, "stopped");
        return;
    }
    let mut f = Map::new();
    f.insert("node".into(), stop.node.as_str().into());
    f.insert("service".into(), SERVICE.into());
    f.insert("RuntimeLate".into(), most.into());
    f.insert("late_over_50_ms".into(), often.into());
    f.insert("stop_ms".into(), took.into());
    f.insert("_aws".into(), emf(&[("RuntimeLate", "Milliseconds")], &[&["service"]]));
    write_line(line("INFO", "metrics", "stopped", f));
}

// ---- roll secrets' metrics ----

/// Publishes roll secrets' counters (what changed in the last minute) and gauges (JSON logs only):
/// reads, dynamic credentials, revocations, syncs, scheduled rotations, KMS refusals; live leases,
/// failing syncs and failing rotations.
pub struct SecretsMetrics {
    node: String,
    secrets: Arc<roll_secrets::Secrets>,
    last: std::sync::Mutex<roll_secrets::Metrics>,
}

impl SecretsMetrics {
    pub fn start(node: String, secrets: Arc<roll_secrets::Secrets>) -> Arc<SecretsMetrics> {
        let last = secrets.metrics().unwrap_or_default();
        let m = Arc::new(SecretsMetrics { node, secrets, last: std::sync::Mutex::new(last) });
        if json_on() {
            let weak = Arc::downgrade(&m);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(ClusterMetrics::EVERY);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    let Some(m) = weak.upgrade() else { return };
                    // The gauges read the store: off the async threads.
                    let _ = tokio::task::spawn_blocking(move || m.flush()).await;
                }
            });
        }
        m
    }

    /// The counters' change since `last`, and the gauges as they are, as one EMF line's fields.
    fn fields(node: &str, now: roll_secrets::Metrics, last: roll_secrets::Metrics) -> Map<String, Value> {
        let d = |a: u64, b: u64| a.saturating_sub(b);
        let mut f = Map::new();
        f.insert("node".into(), node.into());
        f.insert("service".into(), SERVICE.into());
        f.insert("product".into(), "secrets".into());
        let metrics: [(&str, u64, &str); 13] = [
            ("SecretsReads", d(now.reads, last.reads), "Count"),
            ("SecretsDynamicIssued", d(now.dynamic_issued, last.dynamic_issued), "Count"),
            ("SecretsLeasesRevoked", d(now.leases_revoked, last.leases_revoked), "Count"),
            ("SecretsRevokeFailures", d(now.revoke_failures, last.revoke_failures), "Count"),
            ("SecretsSyncsPushed", d(now.syncs_pushed, last.syncs_pushed), "Count"),
            ("SecretsSyncFailures", d(now.sync_failures, last.sync_failures), "Count"),
            ("SecretsRotations", d(now.rotations, last.rotations), "Count"),
            ("SecretsRotationFailures", d(now.rotation_failures, last.rotation_failures), "Count"),
            ("SecretsKmsRefusals", d(now.kms_refusals, last.kms_refusals), "Count"),
            ("SecretsMemberRechecks", d(now.member_rechecks, last.member_rechecks), "Count"),
            ("SecretsLeasesLive", now.leases_live, "Count"),
            ("SecretsSyncsFailing", now.syncs_failing, "Count"),
            ("SecretsRotationsFailing", now.rotations_failing, "Count"),
        ];
        for (name, v, _) in &metrics {
            f.insert((*name).into(), (*v).into());
        }
        let declared: Vec<(&str, &str)> = metrics.iter().map(|(n, _, u)| (*n, *u)).collect();
        f.insert("_aws".into(), emf(&declared, &[&["service"], &["product"]]));
        f
    }

    pub fn flush(&self) {
        if !json_on() {
            return;
        }
        let Ok(now) = self.secrets.metrics() else { return };
        let last = std::mem::replace(&mut *self.last.lock().unwrap_or_else(|e| e.into_inner()), now);
        write_line(line("INFO", "metrics", "secrets", Self::fields(&self.node, now, last)));
    }
}

// ---- previews metrics ----

/// Publishes what this node's previews engine did: converges, screenshots and their failures
/// (JSON logs only), every minute while the engine runs.
pub struct PreviewMetrics {
    engine: std::sync::Weak<roll_previews::Engine>,
    last: std::sync::Mutex<roll_previews::engine::Stats>,
}

impl PreviewMetrics {
    pub fn start(engine: &Arc<roll_previews::Engine>) {
        if !json_on() {
            return;
        }
        let m = PreviewMetrics { engine: Arc::downgrade(engine), last: std::sync::Mutex::new(Default::default()) };
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(ClusterMetrics::EVERY);
            tick.tick().await;
            loop {
                tick.tick().await;
                if !m.flush() {
                    return;
                }
            }
        });
    }

    fn fields(d: roll_previews::engine::Stats) -> Map<String, Value> {
        let mut f = Map::new();
        f.insert("service".into(), SERVICE.into());
        f.insert("PreviewConverges".into(), d.converges.into());
        f.insert("PreviewConvergeFailures".into(), d.converge_failures.into());
        f.insert("PreviewScreenshots".into(), d.screenshots.into());
        f.insert("PreviewScreenshotFailures".into(), d.screenshot_failures.into());
        f.insert(
            "_aws".into(),
            emf(&[("PreviewConverges", "Count"), ("PreviewConvergeFailures", "Count"), ("PreviewScreenshots", "Count"), ("PreviewScreenshotFailures", "Count")], &[&["service"]]),
        );
        f
    }

    /// `false` once the engine is gone.
    fn flush(&self) -> bool {
        let Some(engine) = self.engine.upgrade() else { return false };
        let now = engine.stats();
        let d = {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            let d = roll_previews::engine::Stats {
                converges: now.converges - last.converges,
                converge_failures: now.converge_failures - last.converge_failures,
                screenshots: now.screenshots - last.screenshots,
                screenshot_failures: now.screenshot_failures - last.screenshot_failures,
            };
            *last = now;
            d
        };
        write_line(line("INFO", "metrics", "previews", Self::fields(d)));
        true
    }
}

// ---- the MCP gateway's metrics ----

/// Publishes what this node's MCP gateway sent each upstream in the last minute (JSON logs only):
/// `McpUpstreamCalls`, `McpUpstreamToolErrors`, `McpUpstreamUnreachable` and `McpUpstreamLimited`
/// by `upstream`, which is the upstream's id (`mcpu_…`) and nothing else: never a tool's name, a
/// call's arguments, or any part of its URL. An upstream nothing called writes no line.
pub struct GatewayMetrics {
    gateway: std::sync::Weak<roll_mcp::gateway::Gateway>,
    last: std::sync::Mutex<std::collections::HashMap<String, roll_mcp::gateway::Counts>>,
}

impl GatewayMetrics {
    pub fn start(gateway: &Arc<roll_mcp::gateway::Gateway>) {
        if !json_on() {
            return;
        }
        let m = GatewayMetrics { gateway: Arc::downgrade(gateway), last: Default::default() };
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(ClusterMetrics::EVERY);
            tick.tick().await;
            loop {
                tick.tick().await;
                let Some(lines) = m.changed() else { return };
                for (upstream, d) in lines {
                    write_line(line("INFO", "metrics", "mcp gateway", Self::fields(&upstream, d)));
                }
            }
        });
    }

    fn fields(upstream: &str, d: roll_mcp::gateway::Counts) -> Map<String, Value> {
        let mut f = Map::new();
        f.insert("service".into(), SERVICE.into());
        f.insert("product".into(), "mcp".into());
        f.insert("upstream".into(), upstream.into());
        f.insert("McpUpstreamCalls".into(), d.calls.into());
        f.insert("McpUpstreamToolErrors".into(), d.tool_errors.into());
        f.insert("McpUpstreamUnreachable".into(), d.unreachable.into());
        f.insert("McpUpstreamLimited".into(), d.limited.into());
        f.insert("_aws".into(), emf(&[("McpUpstreamCalls", "Count"), ("McpUpstreamToolErrors", "Count"), ("McpUpstreamUnreachable", "Count"), ("McpUpstreamLimited", "Count")], &[&["upstream"], &["product"]]));
        f
    }

    /// Each upstream's counts since the last look, for the ones that were called. `None` once
    /// the gateway is gone.
    fn changed(&self) -> Option<Vec<(String, roll_mcp::gateway::Counts)>> {
        let now: std::collections::HashMap<String, roll_mcp::gateway::Counts> = self.gateway.upgrade()?.counts().into_iter().collect();
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (id, n) in &now {
            // A removed upstream's counts start again if its id ever does (it never does).
            let was = last.get(id).copied().unwrap_or_default();
            let d = roll_mcp::gateway::Counts {
                calls: n.calls.saturating_sub(was.calls),
                tool_errors: n.tool_errors.saturating_sub(was.tool_errors),
                unreachable: n.unreachable.saturating_sub(was.unreachable),
                limited: n.limited.saturating_sub(was.limited),
            };
            if d != roll_mcp::gateway::Counts::default() {
                out.push((id.clone(), d));
            }
        }
        *last = now;
        Some(out)
    }
}

// ---- the gate's metrics ----

/// Publishes how many requests' bodies this node's gate didn't read in the last minute (JSON logs only): `GateBodiesTooLarge`, and
/// `GateBodiesBusy` where as much was being read already. Never whose they were. A minute without one writes no line.
pub fn watch_bodies(access: &Arc<roll_access::Access>) {
    if !json_on() {
        return;
    }
    let access = Arc::downgrade(access);
    tokio::spawn(async move {
        let mut last = roll_access::body::Refusals::default();
        let mut tick = tokio::time::interval(ClusterMetrics::EVERY);
        loop {
            tick.tick().await;
            let Some(now) = access.upgrade().map(|a| a.bodies_refused()) else { return };
            if now != last {
                write_line(line("INFO", "metrics", "gate", gate_fields(now.too_large - last.too_large, now.busy - last.busy)));
                last = now;
            }
        }
    });
}

/// How often each product's requests had to wait for room in the last minute, and were refused for want of it, or as too large
/// (docs/cloud/README.md, "What requests take of a node"). A product without any writes no line.
pub struct RoomMetrics {
    room: Arc<budget::room::Room>,
    last: std::sync::Mutex<std::collections::HashMap<&'static str, budget::room::Crowded>>,
}

impl RoomMetrics {
    /// Every minute from now on; `flush` once more when the node stops.
    pub fn start(room: &Arc<budget::room::Room>) -> Arc<RoomMetrics> {
        let m = Arc::new(RoomMetrics { room: room.clone(), last: Default::default() });
        if json_on() {
            let weak = Arc::downgrade(&m);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(ClusterMetrics::EVERY);
                loop {
                    tick.tick().await;
                    let Some(m) = weak.upgrade() else { return };
                    m.flush();
                }
            });
        }
        m
    }

    pub fn flush(&self) {
        if !json_on() {
            return;
        }
        let mut last = self.last.lock().unwrap();
        for p in self.room.products() {
            let now = p.crowded();
            let was = last.insert(p.name, now).unwrap_or_default();
            if now != was {
                write_line(line("INFO", "metrics", "room", room_fields(p.name, now, was)));
            }
        }
    }
}

fn room_fields(product: &str, now: budget::room::Crowded, was: budget::room::Crowded) -> Map<String, Value> {
    let mut f = Map::new();
    f.insert("service".into(), SERVICE.into());
    f.insert("product".into(), product.into());
    let counts = [("RequestsWaited", now.waited - was.waited), ("RequestsRefused", now.refused - was.refused), ("RequestsTooLarge", now.too_large - was.too_large)];
    for (name, n) in counts {
        f.insert(name.into(), n.into());
    }
    f.insert("_aws".into(), emf(&counts.map(|(name, _)| (name, "Count")), &[&["service", "product"]]));
    f
}

/// A product or a part of one, and how many bytes of this node's memory it holds by its own count; `None` once it's gone.
pub type Holds = (&'static str, Box<dyn Fn() -> Option<u64> + Send>);

/// Who holds this node's memory ([`watch_memory`]).
#[derive(Default)]
pub struct Memory {
    /// In this process.
    pub held: Vec<Holds>,
    /// In processes that it started.
    pub beside: Vec<Holds>,
    /// What the two databases may still be given.
    pub more: Option<Holds>,
}

/// Every minute (JSON logs only): what this process holds of the node's memory, and which products hold how much of it. What none of them counts is
/// `rest_mb`: a node that is short of memory says by this whom to ask.
pub fn watch_memory(node: String, all: Memory) {
    if !json_on() {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(ClusterMetrics::EVERY);
        let now = |holds: &[Holds]| -> Vec<(&'static str, u64)> { holds.iter().filter_map(|(name, held)| Some((*name, held()?))).collect() };
        loop {
            tick.tick().await;
            let Some(own) = crate::supervise::own_memory(std::process::id()) else { return };
            let system = (crate::supervise::available_memory(), all.more.as_ref().and_then(|(_, more)| more()));
            write_line(line("INFO", "metrics", "memory", memory_fields(&node, own, system, &now(&all.held), &now(&all.beside))));
        }
    });
}

/// `system`: what the machine has for anybody, and what of it the databases may still have.
fn memory_fields(node: &str, own: u64, system: (Option<u64>, Option<u64>), held: &[(&str, u64)], beside: &[(&str, u64)]) -> Map<String, Value> {
    let counted: u64 = held.iter().map(|(_, n)| n).sum();
    let kb = |parts: &[(&str, u64)]| Value::from(parts.iter().map(|(name, n)| (name.to_string(), Value::from(n >> 10))).collect::<Map<_, _>>());
    let mut f = Map::new();
    f.insert("node".into(), node.into());
    f.insert("own_mb".into(), (own >> 20).into());
    f.insert("rest_mb".into(), (own.saturating_sub(counted) >> 20).into());
    f.insert("available_mb".into(), system.0.map(|n| n >> 20).into());
    f.insert("databases_more_mb".into(), system.1.map(|n| n >> 20).into());
    f.insert("held_kb".into(), kb(held));
    f.insert("beside_kb".into(), kb(beside));
    f
}

fn gate_fields(too_large: u64, busy: u64) -> Map<String, Value> {
    let mut f = Map::new();
    f.insert("service".into(), SERVICE.into());
    f.insert("GateBodiesTooLarge".into(), too_large.into());
    f.insert("GateBodiesBusy".into(), busy.into());
    f.insert("_aws".into(), emf(&[("GateBodiesTooLarge", "Count"), ("GateBodiesBusy", "Count")], &[&["service"]]));
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_databases_line_has_what_was_opened_since_the_last() {
        let of = |connections, in_place, ms: u64| code_sql::Opened { connections, in_place, handed: in_place * 10, took: Duration::from_micros(ms * 1000 + 600), waits: connections * 2, waited: Duration::from_millis(ms * 3) };
        let had = Opened::from([("apps".into(), of(3, 1, 90)), ("code".into(), of(2, 0, 40))]);
        let now = Opened::from([("apps".into(), of(5, 2, 140)), ("code".into(), of(2, 0, 40)), ("tasks".into(), of(1, 1, 20))]);
        let longest = std::collections::BTreeMap::from([("tasks".into(), Duration::from_millis(30)), ("apps".into(), Duration::from_millis(90))]);
        let f = system_database_fields("n1", (7, 2), &had, &now, &longest);
        check_emf(&f);
        let numbers = ["SystemDatabaseAway", "SystemDatabaseRefused", "SystemDatabaseOpened", "SystemDatabaseOpening", "opened_in_place", "handed_over", "waits", "waited_ms", "longest_wait_ms"].map(|k| f[k].as_u64().unwrap());
        assert_eq!(numbers, [7, 2, 3, 70, 2, 20, 6, 210, 90]);
        assert_eq!(f["opened_by"], json!({
            "apps": { "opened": 2, "in_place": 1, "handed": 10, "ms": 50, "waits": 4, "waited_ms": 150, "longest_wait_ms": 90 },
            "tasks": { "opened": 1, "in_place": 1, "handed": 10, "ms": 20, "waits": 2, "waited_ms": 60, "longest_wait_ms": 30 },
        }));
        // The first line has everything since the process began.
        assert_eq!(system_database_fields("n1", (0, 0), &Opened::new(), &had, &longest)["SystemDatabaseOpened"], 5);
    }

    #[test]
    fn an_access_line_names_the_usual_methods() {
        let named = |method: &[u8]| {
            let a = Access { listener: "api", method: Method::from_bytes(method).unwrap(), route: "/v1/info".into(), product: SERVICE, forwarded: false, indexing: false, status: 200, started: Instant::now(), ttfb: Duration::ZERO, step: Duration::ZERO };
            a.fields(0)["method"].as_str().unwrap().to_string()
        };
        assert_eq!([&b"PATCH"[..], b"LIST", b"get", b"UNUSUAL"].map(named), ["PATCH", "LIST", "other", "other"]);
    }

    #[test]
    fn the_memorys_line_says_what_nobody_counts() {
        let mb = |n: u64| n << 20;
        let f = memory_fields("n1", mb(900), (Some(mb(1_500)), Some(mb(200))), &[("redis", mb(100)), ("search", mb(250) + 4096)], &[("sqlite_workers", mb(300))]);
        assert_eq!(["own_mb", "available_mb", "databases_more_mb", "rest_mb"].map(|k| f[k].as_u64().unwrap()), [900, 1_500, 200, 549]);
        assert_eq!((&f["held_kb"], &f["beside_kb"]), (&json!({ "redis": 102_400, "search": 256_004 }), &json!({ "sqlite_workers": 307_200 })));
        // (What is counted twice, or isn't in memory, isn't less than nothing.)
        assert_eq!(memory_fields("n1", mb(9), (None, None), &[("redis", mb(10))], &[])["rest_mb"], 0);
    }

    #[test]
    fn the_gates_line_has_its_metrics() {
        let f = gate_fields(2, 1);
        check_emf(&f);
        assert_eq!((&f["GateBodiesTooLarge"], &f["GateBodiesBusy"]), (&json!(2), &json!(1)));
        let crowded = |waited, refused, too_large| budget::room::Crowded { waited, refused, too_large };
        let f = room_fields("gate", crowded(5, 2, 1), crowded(3, 2, 0));
        check_emf(&f);
        assert_eq!((&f["product"], &f["RequestsWaited"], &f["RequestsRefused"], &f["RequestsTooLarge"]), (&json!("gate"), &json!(2), &json!(0), &json!(1)));
    }

    /// Every metric and dimension an EMF record declares is a top-level field of the right type,
    /// in the namespace the stack's alarms read.
    fn check_emf(line: &Map<String, Value>) {
        let aws = &line["_aws"];
        assert!(aws["Timestamp"].is_u64(), "{aws}");
        let directives = aws["CloudWatchMetrics"].as_array().unwrap();
        assert!(!directives.is_empty());
        for d in directives {
            assert_eq!(d["Namespace"], NAMESPACE);
            for set in d["Dimensions"].as_array().unwrap() {
                let set = set.as_array().unwrap();
                assert!(!set.is_empty());
                for key in set {
                    assert!(line[key.as_str().unwrap()].is_string(), "dimension {key} isn't a string field");
                }
            }
            for m in d["Metrics"].as_array().unwrap() {
                let name = m["Name"].as_str().unwrap();
                assert!(line[name].is_number(), "metric {name} isn't a number field");
                assert!(["Count", "Milliseconds", "Percent"].contains(&m["Unit"].as_str().unwrap()));
            }
        }
    }

    /// Who has a thread for long is found by the line of its request, whether that answers late or sends its body so, and whether the
    /// edge logs it or this. One that only waits isn't, for a timer or for the system database.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_that_holds_its_thread_says_so() {
        use tower::ServiceExt as _;
        let hold = || std::thread::sleep(HELD * 3 / 2);
        let app = axum::Router::new()
            .route("/holds/{name}", axum::routing::get(move || async move { hold() }))
            .route("/waits/{name}", axum::routing::get(|| tokio::time::sleep(HELD * 5)))
            .route("/asks/{name}", axum::routing::get(|| async { code_sql::blocking(|| std::thread::sleep(HELD * 5)) }))
            .layer(axum::middleware::from_fn(access));
        let ask = async |path: &str| {
            let mut req = Request::new(Body::empty());
            *req.uri_mut() = path.parse().unwrap();
            req.extensions_mut().insert(roll_edge::http::ViaEdge);
            app.clone().oneshot(req).await.unwrap().extensions().get::<Routed>().unwrap().clone()
        };
        let (held, waited, asked) = (ask("/holds/ada").await, ask("/waits/ada").await, ask("/asks/ada").await);
        assert_eq!((held.0.as_str(), waited.0.as_str()), ("/holds/{name}", "/waits/{name}"));
        assert!(held.1 > HELD && waited.1 < HELD * 3 && asked.1 < HELD * 3, "{:?} {:?} {:?}", held.1, waited.1, asked.1);

        let of = |step, forwarded| Access { listener: "https", method: Method::GET, route: held.0.clone(), product: "code", forwarded, indexing: false, status: 200, started: Instant::now(), ttfb: Duration::ZERO, step };
        let metrics = |l: &Map<String, Value>| l.get("_aws").map_or(0, |a| a["CloudWatchMetrics"].as_array().unwrap().len());
        for (step, forwarded, says) in [(HELD, false, 1), (HELD * 2, false, 2), (HELD, true, 0), (HELD * 2, true, 1)] {
            let l = line("INFO", "access", "request", of(step, forwarded).fields(0));
            assert_eq!((l.get("held_ms").and_then(Value::as_f64), metrics(&l)), ((step > HELD).then_some(200.0), says), "{l:?}");
            if says > 0 {
                check_emf(&l);
            }
        }

        let slow = Body::from_stream(futures::stream::poll_fn(move |_| { hold(); Poll::Ready(Some(Ok::<_, std::io::Error>(Bytes::from_static(b"x")))) }));
        let mut body = Counted { inner: slow, access: Some(of(Duration::ZERO, false)), bytes: 0 };
        http_body_util::BodyExt::frame(&mut body).await.unwrap().unwrap();
        assert!(body.access.as_ref().unwrap().held().is_some());
    }

    /// Nothing failed: the search is to be asked again a little later. Any other 503 counts.
    #[test]
    fn an_index_being_built_isnt_counted_as_an_error() {
        use axum::response::IntoResponse;
        for (e, building) in [(code_control::Error::Indexing, true), (code_control::Error::Unavailable("busy".into()), false)] {
            let resp = e.into_response();
            let l = Access {
                listener: "api",
                method: Method::GET,
                route: "/v1/code/repos/{owner}/{repo}/search".into(),
                product: "code",
                forwarded: false,
                indexing: indexing(&resp),
                status: resp.status().as_u16(),
                started: Instant::now(),
                ttfb: Duration::ZERO,
                step: Duration::ZERO,
            }
            .fields(0);
            assert_eq!((l["status"].as_u64(), l["Http5xx"].as_u64(), l.contains_key("indexing")), (Some(503), Some(u64::from(!building)), building), "{l:?}");
        }
    }

    #[test]
    fn a_node_that_cant_store_and_garbage_that_stays_are_metrics() {
        let hour = 3_600_000;
        let l = |s: DatabaseSignals| line("INFO", "metrics", "databases", s.fields("n", 100 * hour, mysql_server::Told { no_memory: 5, ..Default::default() }));
        let bad = l(DatabaseSignals { store_wait: Duration::from_secs(12), garbage_stopped_ms: Some(74 * hour), restoring: (2, Some(99 * hour)), ..Default::default() });
        check_emf(&bad);
        assert_eq!((bad["StoreWait"].as_u64(), bad["GarbageStoppedHours"].as_i64(), bad["RestoringMinutes"].as_i64()), (Some(12_000), Some(26), Some(60)));
        let well = l(DatabaseSignals::default());
        assert_eq!((well["StoreWait"].as_u64(), well["GarbageStoppedHours"].as_i64(), well.get("MysqlNoMemory")), (Some(0), Some(0), None));
        // How many were refused since the last line, and how full it is now.
        let told = mysql_server::Told { no_place: 2, no_memory: 12, failed: 0, wrong: 30, old: 4, braked: 9 };
        let full = l(DatabaseSignals { mysql: Some((mysql_control::engine::Signals { told, open: 3, memory: 97, unflushed: 40, guessed_from: 6 }, mysql_server::Worst { held_ms: 120, ready_ms: 7 })), ..Default::default() });
        check_emf(&full);
        assert_eq!(["MysqlNoPlace", "MysqlNoMemory", "MysqlFailed", "MysqlMemory", "MysqlUnflushed", "MysqlOpen", "MysqlHeld", "MysqlReady", "MysqlWrong", "MysqlOldPassword", "MysqlBraked", "MysqlGuessedFrom"].map(|m| full[m].as_u64().unwrap()), [2, 7, 0, 97, 40, 3, 120, 7, 30, 4, 9, 6]);
    }

    #[test]
    fn access_and_cluster_lines_are_emf_records() {
        let a = Access {
            listener: "api",
            method: Method::POST,
            route: "/v1/code/repos/{owner}/{repo}".into(),
            product: "code",
            forwarded: false,
            indexing: false,
            status: 503,
            started: Instant::now(),
            ttfb: Duration::from_micros(1500),
            step: Duration::ZERO,
        };
        let l = line("INFO", "access", "request", a.fields(42));
        check_emf(&l);
        assert_eq!((l["status"].as_u64(), l["Http5xx"].as_u64(), l["Latency"].as_f64(), l["bytes"].as_u64()), (Some(503), Some(1), Some(1.5), Some(42)));
        assert_eq!(l["product"], "code");
        let f = Access { forwarded: true, ..a }.fields(0);
        assert!(!f.contains_key("_aws") && !f.contains_key("Http5xx"), "a forwarded request isn't counted twice");

        let stats = roll_cluster::Stats { handoffs: 3, handoff_failures: 1, takeovers: 2, unsaid: 4, ..Default::default() };
        let l = line("INFO", "metrics", "cluster", ClusterMetrics::fields("i-1", stats));
        check_emf(&l);
        assert_eq!((l["HandoffFailures"].as_u64(), l["LeaseTakeovers"].as_u64(), l["NodeRequestsUnsaid"].as_u64()), (Some(1), Some(2), Some(4)));
        let l = line("INFO", "metrics", "previews", PreviewMetrics::fields(roll_previews::engine::Stats { converges: 9, converge_failures: 1, screenshots: 4, screenshot_failures: 2 }));
        check_emf(&l);
        assert_eq!((l["PreviewConvergeFailures"].as_u64(), l["PreviewScreenshotFailures"].as_u64()), (Some(1), Some(2)));
        // Pushes and clones aren't code's API latency; roll secrets' routes are its own product.
        assert_eq!((route_product("/git/{*rest}"), route_product("/v1/code/repos"), route_product(UNMATCHED)), ("git", "code", "rolld"));
        // Nor is waiting for somebody's sandbox to answer.
        assert_eq!((route_product("/v1/code/agents/{owner}/machines/{machine}/commands"), route_product("/v1/code/agents/{owner}/machines")), ("machines", "code"));
        assert_eq!((route_product("/v1/code/agents/{owner}/sandboxes/{id}/runs/{run}"), route_product("/v1/code/agents/{owner}/sandboxes")), ("machines", "code"));
        assert_eq!((route_product("/v1/secrets/projects/{project}/environments/{env}/values"), route_product("/v1/secretsx")), ("secrets", "rolld"));
        // roll secrets' line: counters as what changed since the last one, gauges as they are.
        let last = roll_secrets::Metrics { reads: 10, sync_failures: 1, leases_live: 4, ..Default::default() };
        let now = roll_secrets::Metrics { reads: 25, sync_failures: 1, leases_live: 3, ..Default::default() };
        let l = line("INFO", "metrics", "secrets", SecretsMetrics::fields("i-1", now, last));
        check_emf(&l);
        assert_eq!((l["SecretsReads"].as_u64(), l["SecretsSyncFailures"].as_u64(), l["SecretsLeasesLive"].as_u64()), (Some(15), Some(0), Some(3)));
        let busy = |looks, searches| code_control::places::Busy { looks, searches };
        let l = line("INFO", "metrics", "code places", code_places_fields("i-1", busy(9, 4), busy(2, 4)));
        check_emf(&l);
        assert_eq!((l["CodeLooksBusy"].as_u64(), l["CodeSearchesBusy"].as_u64()), (Some(7), Some(0)));
        // The MCP gateway's line names an upstream by its id alone.
        let l = line("INFO", "metrics", "mcp gateway", GatewayMetrics::fields("mcpu_1", roll_mcp::gateway::Counts { calls: 7, tool_errors: 1, unreachable: 2, limited: 3 }));
        check_emf(&l);
        assert_eq!((l["upstream"].as_str(), l["McpUpstreamCalls"].as_u64(), l["McpUpstreamLimited"].as_u64()), (Some("mcpu_1"), Some(7), Some(3)));
    }
}
