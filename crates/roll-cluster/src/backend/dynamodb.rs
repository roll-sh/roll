//! The DynamoDB backend: membership and leases as items of one table (`pk`/`sk`,
//! docs/cloud/README.md "Coordination: DynamoDB"). DynamoDB has no clock a statement can read, so
//! nothing here compares clocks between machines. Liveness follows the AWS DynamoDB lock client's
//! record-version-number scheme, with one record per node instead of one per lock:
//!
//! | item | pk / sk | attributes |
//! | --- | --- | --- |
//! | node | `node` / `<id>` | `url`, `zone`, `version`, `draining`, `left`, `inc` (incarnation), `hb` (a random token rewritten by every renewal), `gen` (bumped when another node takes one of its leases), `rel` (bumped after releases) |
//! | lease | `lease` / `<key>` | `holder`, `inc` (the holder's incarnation), `epoch`, `free`, `rvn` (a random token rewritten by every change) |
//!
//! - **Renewals are per node.** A node renews every lease it holds with one conditional write of
//!   its node item (`hb` gets a new token; condition: same `inc` and `gen`). A lease is valid
//!   while its holder's `hb` keeps changing and its epoch is unchanged, so the table sees
//!   nodes × renewal rate writes, whatever the number of leases.
//! - **Liveness without clocks.** Every node reads the node items (a consistent query each
//!   heartbeat) and remembers, on its own monotonic clock, when it first saw each `hb` value. A
//!   node whose `hb` hasn't changed for `node_ttl` drops out of placement; once it hasn't changed
//!   for `lease_ttl`, its leases may be taken.
//! - **Takeover** is one transaction: the lease's `rvn` must be the one read, and the holder's
//!   node item must still carry the `hb` that was watched (its `gen` goes up). If the holder
//!   renewed meanwhile, the transaction fails. A holder whose node item is gone (cleaned up after
//!   a minute of silence) or carries another incarnation is gone for good: its leases are taken
//!   on the lease's `rvn` alone.
//! - **Self-fencing.** The holder acts on its leases until `sent + lease_ttl - lease_margin`,
//!   where `sent` is when its last successful renewal was sent, on its own clock. A contender
//!   can only take a lease after watching that renewal's `hb` for `lease_ttl`, and it first saw
//!   it no earlier than it was written, which is after it was sent: the holder stops
//!   `lease_margin` before anyone can start (with clock rates within `lease_margin / lease_ttl` of
//!   each other). A renewal that lands late can't extend a lease taken meanwhile: the takeover
//!   bumped `gen`, so the renewal's condition fails and the node re-reads which leases are still
//!   its own before it renews again.
//! - **A node that finds its `gen` changed** first writes a new `hb` whatever `gen` is, so that takeovers of the leases it
//!   has left end (their condition), and then reads which those are and renews as always. That write is no renewal: it
//!   extends no deadline and confirms no lease. Once one is stored, there is none until a renewal went through, and none
//!   later than `lease_ttl` after the first try: the leases of a node that gets no further may be taken `lease_ttl` after
//!   the last of them, as after any `hb`.
//! - **Conflicts.** DynamoDB refuses a write whose item is part of a transaction at that moment, and a takeover is one on the
//!   holder's node item. Nothing was written then, whatever the condition: such a write is made again a few times, after a
//!   random pause ([`DynamoDb::patiently`]).
//! - **Writes that are stored late.** A call that got no answer may have been stored, or may be yet, long after it was made
//!   again. So whatever writes a lease names the `rvn` that this node last knew of it, and does nothing once another write
//!   was first. After a refusal, or when the table names this node for a lease it doesn't know of, the lease is read.
//! - **Acquisitions** ride on the node's last confirmed renewal (contenders watch the same
//!   `hb`), and aren't tried once that's past its validity.
//! - Conditional-check failures are outcomes (a race lost, a lease that moved), not errors. The
//!   SDK retries throttling and network errors with backoff; a call that fails leaves the
//!   deadline where the last success put it, and a lease write whose outcome is unknown is read
//!   again at the next renewal.

use super::{Backend, Confirmed, Given, Holder, LeaseState, Member, Registration, Timing, next_epoch, wall_ms};
use crate::{Error, Node, Result, clock};
use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_dynamodb::types::{
    AttributeDefinition, AttributeValue, BillingMode, KeySchemaElement, KeyType, KeysAndAttributes, ScalarAttributeType, TransactWriteItem, Update,
};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::time::{Duration, Instant};

type Item = HashMap<String, AttributeValue>;

/// Where the table is.
#[derive(Clone, Debug)]
pub struct DynamoDbConfig {
    /// The table (`roll-cluster`).
    pub table: String,
    /// DynamoDB Local or another endpoint; default is AWS (region and credentials from the
    /// environment, as the SDK finds them).
    pub endpoint: Option<String>,
    pub region: Option<String>,
    /// Create the table if it doesn't exist (local development and tests; in the cloud the stack
    /// owns it).
    pub create_table: bool,
    /// How long one call may take, retries included (2 s).
    pub request_timeout: Duration,
}

impl DynamoDbConfig {
    pub fn new(table: impl Into<String>) -> DynamoDbConfig {
        DynamoDbConfig { table: table.into(), endpoint: None, region: None, create_table: false, request_timeout: Duration::from_secs(2) }
    }
}

/// What this node knows about a node item.
#[derive(Clone)]
struct Seen {
    url: String,
    zone: Option<String>,
    inc: String,
    hb: String,
    /// When this `hb` was first seen here.
    since: Duration,
    draining: bool,
    left: bool,
    rel: i64,
    /// A sweep already looked for its leases since this `hb` went silent for a lease length.
    swept_silent: bool,
}

struct State {
    /// This process's incarnation; a new one if its node item was cleaned up while it stalled.
    inc: String,
    /// The `gen` of our node item as last read.
    generation: i64,
    /// When the last successful renewal (or registration) was sent.
    confirmed: Option<Duration>,
    /// Since the last renewal that went through ([`DynamoDb::say_alive`]): when it first tried to say that it's there, and
    /// whether that is stored.
    alive_from: Option<Duration>,
    said_alive: bool,
    /// The incarnation this node tries to register again as, until it knows that it is.
    again: Option<String>,
    /// Leases naming this incarnation, as far as we know, with their epochs, and the `rvn` each had when this node last
    /// wrote or read it: what is released or deleted is that one.
    mine: HashMap<String, (i64, String)>,
    /// Keys whose last write of ours has an unknown outcome: read again at the next renewal.
    doubt: HashSet<String>,
    seen: HashMap<String, Seen>,
    /// Something happened that may have freed leases (a release, a node gone or silent).
    scan_due: bool,
    /// Leases were released that the others weren't told of.
    rel_due: bool,
    /// The last scan found takeable leases: look again.
    found: bool,
    last_scan: Option<Duration>,
    cursor: Option<Item>,
    /// The takeable leases of the last page a sweep read, until they're taken.
    page: HashMap<String, Item>,
}

struct Me {
    reg: Registration,
    timing: Timing,
}

/// One node's handle on the table.
pub struct DynamoDb {
    rt: Option<tokio::runtime::Runtime>,
    client: Client,
    time: std::sync::Arc<TableTime>,
    table: String,
    me: std::sync::OnceLock<Me>,
    state: Mutex<State>,
    /// Whether this node is draining (or held) now: what a re-registration after a clean-up
    /// writes. The registration kept at join has the flag it joined with, which `set_draining`
    /// (a held node's `serve`) has changed since.
    draining: std::sync::atomic::AtomicBool,
}

impl Drop for DynamoDb {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

fn s(v: impl Into<String>) -> AttributeValue {
    AttributeValue::S(v.into())
}
fn n(v: i64) -> AttributeValue {
    AttributeValue::N(v.to_string())
}
fn yes() -> AttributeValue {
    AttributeValue::Bool(true)
}
fn get_s(item: &Item, k: &str) -> String {
    item.get(k).and_then(|v| v.as_s().ok()).cloned().unwrap_or_default()
}
fn get_n(item: &Item, k: &str) -> i64 {
    item.get(k).and_then(|v| v.as_n().ok()).and_then(|s| s.parse().ok()).unwrap_or(0)
}
/// A lease's number. None: it can't be read, and nobody may take 0 or 1 for it: a product that stores numbers would let anybody in.
fn epoch_of(lease: &Item) -> Option<i64> {
    lease.get("epoch").and_then(|v| v.as_n().ok()).and_then(|s| s.parse().ok()).filter(|e| *e > 0)
}
fn unreadable(k: &str) {
    // (Once for each: it's come across with every sweep.)
    static SAID: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());
    let mut said = SAID.lock();
    if said.len() < 1_000 && said.insert(k.into()) {
        tracing::error!(key = %k, "the record of a lease has no number that can be read: this node leaves it alone");
    }
}
fn get_b(item: &Item, k: &str) -> bool {
    item.get(k).and_then(|v| v.as_bool().ok()).copied().unwrap_or(false)
}
fn key(pk: &str, sk: &str) -> Item {
    HashMap::from([("pk".to_string(), s(pk)), ("sk".to_string(), s(sk))])
}
fn values(v: Vec<(&str, AttributeValue)>) -> Item {
    v.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// A random token: unique enough that a value never comes back.
fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let mut out = String::with_capacity(32);
    for i in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.write_u64(N.fetch_add(1, Ordering::Relaxed) ^ (i << 63));
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// A lease that is this node's now: its epoch, whether it was taken from a holder that never released it (gone, or
/// silent for a lease length), and whether there was no record of it.
type Taken = (i64, bool, bool);

/// The table's time, by the `Date` of its answers: all nodes go by one clock, whatever their own say (the SDK corrects its signatures
/// for a wrong one, so such a node isn't refused). Between two answers it goes on with this machine's monotonic clock, and never back.
#[derive(Debug, Default)]
struct TableTime {
    /// The latest `Date`, in ms since 1970, and when it came ([`clock`]).
    last: Mutex<Option<(i64, Duration)>>,
    /// One that was far ahead of that. Products keep the numbers, so a single wrong answer mustn't make any.
    far: Mutex<Option<(i64, Duration)>>,
    said: std::sync::atomic::AtomicBool,
}

/// How far this machine's time of day may be off before that's said.
const OFF_MS: i64 = 60_000;
/// A `Date` that is so far ahead of the last ones counts only once the next answer says the same.
const FAR_MS: i64 = 3_600_000;

impl TableTime {
    fn at(last: Option<(i64, Duration)>, now: Duration) -> Option<i64> {
        last.map(|(ms, since)| ms + now.saturating_sub(since).as_millis() as i64)
    }

    /// An answer said that it's `ms`. (Whole seconds, and as old as the answer took: an earlier one may know better.)
    fn heard(&self, ms: i64) {
        let now = clock::now();
        let mut last = self.last.lock();
        // (Any answer in between takes back what one far ahead said, also the many that say less than what's known.)
        let before = self.far.lock().take();
        let known = Self::at(*last, now);
        if known.is_some_and(|t| t >= ms) {
            return;
        }
        // The first one is held against this machine's clock: if that's the wrong one, the second answer says so.
        let known = known.unwrap_or_else(wall_ms);
        if ms - known > FAR_MS && Self::at(before, now).is_none_or(|t| (ms - t).abs() > OFF_MS) {
            tracing::error!(ahead_ms = ms - known, "an answer of the lease table names a time that is far ahead: it counts if the next one does too");
            *self.far.lock() = Some((ms, now));
            return;
        }
        *last = Some((ms, now));
    }

    fn now_ms(&self) -> i64 {
        use std::sync::atomic::Ordering::Relaxed;
        let wall = wall_ms();
        // (There is one: the node has registered before it takes a lease.)
        let Some(t) = Self::at(*self.last.lock(), clock::now()) else {
            tracing::error!("the lease table's answers have no time that can be read: this machine's clock counts");
            return wall;
        };
        let off = (wall - t).abs() > OFF_MS;
        if off && !self.said.swap(true, Relaxed) {
            tracing::error!(ahead_ms = wall - t, "this machine's clock is wrong: leases go by the table's");
        } else if !off {
            self.said.store(false, Relaxed);
        }
        t
    }
}

/// Reads the `Date` of each answer.
#[derive(Debug)]
struct ReadsDate(std::sync::Arc<TableTime>);

impl aws_sdk_dynamodb::config::Intercept for ReadsDate {
    fn name(&self) -> &'static str {
        "ReadsDate"
    }

    fn read_before_deserialization(
        &self,
        answer: &aws_sdk_dynamodb::config::interceptors::BeforeDeserializationInterceptorContextRef<'_>,
        _: &aws_sdk_dynamodb::config::RuntimeComponents,
        _: &mut aws_sdk_dynamodb::config::ConfigBag,
    ) -> std::result::Result<(), aws_sdk_dynamodb::error::BoxError> {
        use aws_sdk_dynamodb::primitives::{DateTime, DateTimeFormat};
        let date = answer.response().headers().get("date").and_then(|d| DateTime::from_str(d, DateTimeFormat::HttpDate).ok());
        if let Some(ms) = date.and_then(|d| d.to_millis().ok()) {
            self.0.heard(ms);
        }
        Ok(())
    }
}

/// What a conditional write ended in.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Done,
    /// A condition didn't hold: an expected answer.
    Refused,
    /// Its item is part of a transaction at that moment: nothing was written, and the condition says nothing.
    Busy,
}

/// How often a write that met a transaction is made again, and how long it waits at most before the first of these.
const AGAIN: u32 = 5;
const PAUSE_MS: u64 = 12;

fn sdk<E: ProvideErrorMetadata + std::fmt::Debug, R: std::fmt::Debug>(what: &str, e: SdkError<E, R>) -> Error {
    let detail = match e.as_service_error() {
        Some(s) => format!("{}: {}", s.code().unwrap_or("error"), s.message().unwrap_or("")),
        None => format!("{e:?}"),
    };
    Error::Backend(format!("dynamodb {what}: {detail}"))
}

/// A write's result: a refused condition is an outcome, anything else an error.
fn outcome<T, E: ProvideErrorMetadata + std::fmt::Debug, R: std::fmt::Debug>(what: &str, r: std::result::Result<T, SdkError<E, R>>) -> Result<Outcome> {
    let Err(e) = r else { return Ok(Outcome::Done) };
    let (code, msg) = match e.as_service_error() {
        Some(s) => (s.code().unwrap_or("").to_string(), s.message().unwrap_or("").to_string()),
        None => (String::new(), String::new()),
    };
    match code.as_str() {
        "ConditionalCheckFailedException" => Ok(Outcome::Refused),
        "TransactionConflictException" => Ok(Outcome::Busy),
        "TransactionCanceledException" if msg.contains("ConditionalCheckFailed") => Ok(Outcome::Refused),
        "TransactionCanceledException" if msg.contains("TransactionConflict") => Ok(Outcome::Busy),
        _ => Err(sdk(what, e)),
    }
}

fn run_on<T: Send + 'static>(rt: &tokio::runtime::Runtime, f: impl Future<Output = T> + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    rt.spawn(async move {
        let _ = tx.send(f.await);
    });
    rx.recv().expect("the DynamoDB backend's runtime stopped")
}

/// A write that met a transaction each time.
fn busy() -> Error {
    Error::Backend("dynamodb: the item was part of a transaction at every try".into())
}

fn build_err(e: aws_sdk_dynamodb::error::BuildError) -> Error {
    Error::Config(e.to_string())
}

impl DynamoDb {
    /// Connect (and create the table if configured to). Blocks: call it outside async code, or
    /// in `spawn_blocking`.
    pub fn connect(cfg: DynamoDbConfig) -> Result<DynamoDb> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("roll-cluster-ddb")
            .enable_all()
            .build()
            .map_err(|e| Error::Config(format!("runtime: {e}")))?;
        let c = cfg.clone();
        let time = std::sync::Arc::new(TableTime::default());
        let reads = time.clone();
        let client = run_on(&rt, async move {
            let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest())
                .retry_config(aws_config::retry::RetryConfig::standard().with_max_attempts(3))
                .timeout_config(
                    aws_config::timeout::TimeoutConfig::builder()
                        .operation_timeout(c.request_timeout)
                        .operation_attempt_timeout(c.request_timeout / 2)
                        .connect_timeout(c.request_timeout / 2)
                        .build(),
                );
            if let Some(r) = &c.region {
                loader = loader.region(aws_config::Region::new(r.clone()));
            }
            if let Some(e) = &c.endpoint {
                loader = loader.endpoint_url(e);
                if std::env::var("AWS_ACCESS_KEY_ID").is_err() {
                    loader = loader.credentials_provider(aws_sdk_dynamodb::config::Credentials::new("local", "local", None, None, "roll"));
                    if c.region.is_none() {
                        loader = loader.region(aws_config::Region::new("us-east-1"));
                    }
                }
            }
            Client::from_conf(aws_sdk_dynamodb::config::Builder::from(&loader.load().await).interceptor(ReadsDate(reads)).build())
        });
        let db = DynamoDb {
            rt: Some(rt),
            client,
            time,
            table: cfg.table.clone(),
            me: std::sync::OnceLock::new(),
            draining: std::sync::atomic::AtomicBool::new(false),
            state: Mutex::new(State {
                inc: token(),
                generation: 0,
                confirmed: None,
                alive_from: None,
                said_alive: false,
                again: None,
                mine: HashMap::new(),
                doubt: HashSet::new(),
                seen: HashMap::new(),
                scan_due: true,
                rel_due: false,
                found: false,
                last_scan: None,
                cursor: None,
                page: HashMap::new(),
            }),
        };
        if cfg.create_table {
            db.create_table()?;
        }
        Ok(db)
    }

    /// Run `f` on this backend's runtime and wait for it. Works from any thread, async ones
    /// included (it blocks, as a database call would).
    fn run<T: Send + 'static>(&self, f: impl Future<Output = T> + Send + 'static) -> T {
        run_on(self.rt.as_ref().expect("runtime"), f)
    }

    fn create_table(&self) -> Result<()> {
        let (c, table) = (self.client.clone(), self.table.clone());
        self.run(async move {
            if c.describe_table().table_name(&table).send().await.is_ok() {
                return Ok(());
            }
            let attr = |name: &str| AttributeDefinition::builder().attribute_name(name).attribute_type(ScalarAttributeType::S).build();
            let ks = |name: &str, t: KeyType| KeySchemaElement::builder().attribute_name(name).key_type(t).build();
            let req = c
                .create_table()
                .table_name(&table)
                .billing_mode(BillingMode::PayPerRequest)
                .key_schema(ks("pk", KeyType::Hash).map_err(build_err)?)
                .key_schema(ks("sk", KeyType::Range).map_err(build_err)?)
                .attribute_definitions(attr("pk").map_err(build_err)?)
                .attribute_definitions(attr("sk").map_err(build_err)?);
            match req.send().await {
                Ok(_) => {}
                Err(e) if e.as_service_error().and_then(|s| s.code()) == Some("ResourceInUseException") => {}
                Err(e) => return Err(sdk("create table", e)),
            }
            for _ in 0..120 {
                if let Ok(d) = c.describe_table().table_name(&table).send().await
                    && d.table().and_then(|t| t.table_status()).is_some_and(|s| s.as_str() == "ACTIVE")
                {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(Error::Backend(format!("table {table} never became active")))
        })
    }

    fn me(&self) -> &Me {
        self.me.get().expect("joined")
    }

    fn id(&self) -> &str {
        &self.me().reg.node_id
    }

    fn inc(&self) -> String {
        self.state.lock().inc.clone()
    }

    fn get(&self, pk: &str, sk: &str) -> Result<Option<Item>> {
        let (c, table, k) = (self.client.clone(), self.table.clone(), key(pk, sk));
        self.run(async move { c.get_item().table_name(table).set_key(Some(k)).consistent_read(true).send().await })
            .map(|o| o.item)
            .map_err(|e| sdk("get", e))
    }

    /// Consistent reads of many leases (the ones that exist), by key.
    fn get_leases(&self, keys: &[String]) -> Result<HashMap<String, Item>> {
        let mut out = HashMap::new();
        for chunk in keys.chunks(100) {
            let mut want: Vec<Item> = chunk.iter().map(|k| key("lease", k)).collect();
            for attempt in 0.. {
                if want.is_empty() {
                    break;
                }
                if attempt == 10 {
                    return Err(Error::Backend("dynamodb batch get: keys left unprocessed".into()));
                }
                let ka = KeysAndAttributes::builder().set_keys(Some(std::mem::take(&mut want))).consistent_read(true).build().map_err(build_err)?;
                let (c, table) = (self.client.clone(), self.table.clone());
                let r = self.run(async move { c.batch_get_item().request_items(table, ka).send().await }).map_err(|e| sdk("batch get", e))?;
                for item in r.responses.unwrap_or_default().into_values().flatten() {
                    out.insert(get_s(&item, "sk"), item);
                }
                want = r.unprocessed_keys.unwrap_or_default().into_values().flat_map(|ka| ka.keys).collect();
                if !want.is_empty() {
                    std::thread::sleep(Duration::from_millis(20 << attempt.min(4)));
                }
            }
        }
        Ok(out)
    }

    /// Whether a lease item is this incarnation's (and not released).
    fn is_mine(&self, l: &Item, inc: &str) -> bool {
        get_s(l, "holder") == self.id() && get_s(l, "inc") == inc && !get_b(l, "free")
    }

    /// Record a node item, keeping when its `hb` was first seen. True if it may have freed
    /// leases (released some, or new to us).
    fn observe(st: &mut State, id: &str, item: &Item, now: Duration) -> bool {
        let (hb, inc, rel) = (get_s(item, "hb"), get_s(item, "inc"), get_n(item, "rel"));
        let prev = st.seen.get(id);
        let (since, swept_silent) = match prev {
            Some(p) if p.hb == hb && p.inc == inc => (p.since, p.swept_silent),
            _ => (now, false),
        };
        let event = prev.is_none_or(|p| p.inc != inc || p.rel != rel);
        let zone = Some(get_s(item, "zone")).filter(|z| !z.is_empty());
        st.seen.insert(id.to_string(), Seen { url: get_s(item, "url"), zone, inc, hb, since, draining: get_b(item, "draining"), left: get_b(item, "left"), rel, swept_silent });
        event
    }

    /// Whether a lease held by `(id, inc)` may be taken, by what this node has seen: `Some(hb)`
    /// while the holder is silent (the takeover checks that `hb` is still there), `Some("")` when
    /// that incarnation is gone for good, `None` while it's alive.
    fn holder_gone(&self, st: &State, id: &str, inc: &str, now: Duration) -> Option<String> {
        match st.seen.get(id) {
            None => Some(String::new()),
            Some(s) if s.inc != inc => Some(String::new()),
            Some(s) if s.since + self.me().timing.lease_ttl <= now => Some(s.hb.clone()),
            Some(_) => None,
        }
    }

    /// Whom lease `l` counts for.
    fn holder_of(&self, l: &Item) -> Result<Holder> {
        let t = self.me().timing;
        if get_b(l, "free") {
            return Ok(Holder::Free);
        }
        let (holder, inc) = (get_s(l, "holder"), get_s(l, "inc"));
        if holder == self.id() {
            let st = self.state.lock();
            if inc != st.inc {
                return Ok(Holder::Free);
            }
            let left = st.confirmed.map_or(Duration::ZERO, |c| (c + t.lease_ttl).saturating_sub(clock::now()));
            return Ok(Holder::Me { left: left.max(Duration::from_millis(1)) });
        }
        if !self.state.lock().seen.contains_key(&holder)
            && let Some(i) = self.get("node", &holder)?
        {
            Self::observe(&mut self.state.lock(), &holder, &i, clock::now());
        }
        let now = clock::now();
        let st = self.state.lock();
        let Some(seen) = st.seen.get(&holder).filter(|_| self.holder_gone(&st, &holder, &inc, now).is_none()) else { return Ok(Holder::Free) };
        Ok(Holder::Other {
            id: holder.clone(),
            url: Some(seen.url.clone()),
            live: !seen.left && seen.since + t.node_ttl > now,
            left: (seen.since + t.lease_ttl).saturating_sub(now).max(Duration::from_millis(1)),
        })
    }

    fn put_node(&self, reg: &Registration, inc: &str, condition: &str, vals: Item) -> Result<Outcome> {
        let mut item = key("node", &reg.node_id);
        item.insert("url".into(), s(&reg.url));
        if let Some(z) = &reg.zone {
            item.insert("zone".into(), s(z));
        }
        item.insert("version".into(), s(env!("CARGO_PKG_VERSION")));
        item.insert("inc".into(), s(inc));
        item.insert("hb".into(), s(token()));
        item.insert("gen".into(), n(0));
        item.insert("rel".into(), n(0));
        item.insert("draining".into(), AttributeValue::Bool(reg.draining));
        item.insert("left".into(), AttributeValue::Bool(false));
        let (c, table, cond) = (self.client.clone(), self.table.clone(), condition.to_string());
        let vals = Some(vals).filter(|v| !v.is_empty());
        outcome(
            "register",
            self.run(async move { c.put_item().table_name(table).set_item(Some(item)).condition_expression(cond).set_expression_attribute_values(vals).send().await }),
        )
    }

    /// Make `write` until it met no transaction, a few times.
    fn patiently(&self, write: impl Fn() -> Result<Outcome>) -> Result<Outcome> {
        for n in 1..=AGAIN {
            match write()? {
                Outcome::Busy => {}
                o => return Ok(o),
            }
            let most = PAUSE_MS * u64::from(n);
            std::thread::sleep(Duration::from_millis(1 + u64::from_str_radix(&token()[..8], 16).unwrap_or(0) % most));
        }
        write()
    }

    /// A conditional update. `names` maps `#x` placeholders.
    fn update(&self, pk: &str, sk: &str, set: &str, cond: &str, vals: Item, names: &[(&str, &str)]) -> Result<Outcome> {
        let names: HashMap<String, String> = names.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let write = self
            .client
            .update_item()
            .table_name(&self.table)
            .set_key(Some(key(pk, sk)))
            .update_expression(set)
            .condition_expression(cond)
            .set_expression_attribute_values(Some(vals))
            .set_expression_attribute_names(Some(names).filter(|n| !n.is_empty()));
        self.patiently(|| outcome("update", self.run(write.clone().send())))
    }

    /// A conditional delete.
    fn delete_item(&self, pk: &str, sk: &str, cond: &str, vals: Item) -> Result<Outcome> {
        let write = self.client.delete_item().table_name(&self.table).set_key(Some(key(pk, sk))).condition_expression(cond).set_expression_attribute_values(Some(vals));
        self.patiently(|| outcome("delete", self.run(write.clone().send())))
    }

    /// Taking a lease: holder, incarnation and epoch, on the `rvn` that was read (or on there
    /// being no item), which becomes `new`.
    fn take(&self, rvn: Option<&str>, inc: &str, epoch: i64, new: &str) -> (String, String, Item) {
        let mut vals = values(vec![(":h", s(self.id())), (":i", s(inc)), (":e", n(epoch)), (":f", AttributeValue::Bool(false)), (":r", s(new))]);
        let cond = match rvn {
            Some(r) => {
                vals.insert(":old".into(), s(r));
                "rvn = :old"
            }
            None => "attribute_not_exists(pk)",
        };
        ("SET holder = :h, inc = :i, epoch = :e, #f = :f, rvn = :r".into(), cond.into(), vals)
    }

    /// Take one key if it's free, ours, or its holder is gone. `Some(epoch)` if it's ours now.
    /// Take `k` if we may: its epoch, whether it was taken from a holder that never
    /// released it (gone, or silent for a lease length), and whether there was no record of it.
    fn acquire_one(&self, k: &str) -> Result<Option<Taken>> {
        // (A sweep has read it already. All that is written is on the `rvn` that was read, however long ago.)
        let swept = self.state.lock().page.remove(k);
        let old = swept.is_some();
        let cur = match swept {
            Some(l) => Some(l),
            None => self.get("lease", k)?,
        };
        let new = token();
        let (r, took) = self.take_one(k, cur.as_ref(), old, &new)?;
        if r != Outcome::Refused {
            return Ok(took);
        }
        // Somebody else was first. Or it was this write, whose answer was lost, and which was sent again.
        let now = self.get("lease", k).inspect_err(|_| _ = self.state.lock().doubt.insert(k.to_string()))?;
        let ours = now.as_ref().filter(|l| self.is_mine(l, &self.inc()));
        if let Some(l) = ours.filter(|l| get_s(l, "rvn") == new) {
            let epoch = get_n(l, "epoch");
            self.state.lock().mine.insert(k.to_string(), (epoch, new));
            return Ok(Some((epoch, took.is_some_and(|t| t.1), cur.is_none())));
        }
        // What the sweep read had changed since: once more, as it is now.
        if !old && ours.is_none() {
            return Ok(None);
        }
        match self.take_one(k, now.as_ref(), false, &token())? {
            (Outcome::Done, took) => Ok(took),
            _ => {
                self.state.lock().doubt.insert(k.to_string());
                Ok(None)
            }
        }
    }

    /// Take `k`, of which `cur` was read, if we may: what came of the write, and what [`DynamoDb::acquire_one`] answers.
    /// `swept`: whoever holds it is looked at only if this node hasn't watched it for long enough. `new`: the `rvn` it
    /// writes. It always writes one, also if the lease is this node's already: from then on it's the only one to go by.
    fn take_one(&self, k: &str, cur: Option<&Item>, swept: bool, new: &str) -> Result<(Outcome, Option<Taken>)> {
        let inc = self.inc();
        // (rvn read, new epoch, a silent holder whose hb the takeover checks)
        let (rvn, epoch, silent, took) = match cur {
            None => (None, next_epoch(None, self.time.now_ms()), None, false),
            Some(l) => {
                let (holder, linc, free) = (get_s(l, "holder"), get_s(l, "inc"), get_b(l, "free"));
                let Some(epoch) = epoch_of(l) else {
                    unreadable(k);
                    return Ok((Outcome::Done, None));
                };
                let ours = holder == self.id() && linc == inc;
                let next = if ours && !free { epoch } else { next_epoch(Some(epoch), self.time.now_ms()) };
                let rvn = Some(get_s(l, "rvn"));
                // A holder whose `hb` was watched for long enough: the takeover checks that it's still that one.
                let silent = {
                    let (st, now) = (self.state.lock(), clock::now());
                    st.seen.get(&holder).filter(|s| swept && s.inc == linc && s.since + self.me().timing.lease_ttl <= now).map(|s| s.hb.clone())
                };
                if free || ours {
                    (rvn, next, None, false)
                } else if let Some(hb) = silent {
                    (rvn, next, Some((holder, linc, hb)), true)
                } else {
                    // Look at the holder's node item now (and remember what we saw).
                    let item = self.get("node", &holder)?;
                    let now = clock::now();
                    let mut st = self.state.lock();
                    match &item {
                        Some(i) => {
                            if Self::observe(&mut st, &holder, i, now) {
                                st.scan_due = true;
                            }
                        }
                        None => {
                            st.seen.remove(&holder);
                        }
                    }
                    match self.holder_gone(&st, &holder, &linc, now) {
                        None => return Ok((Outcome::Done, None)),
                        Some(hb) if hb.is_empty() => (rvn, next, None, true),
                        Some(hb) => (rvn, next, Some((holder, linc, hb)), true),
                    }
                }
            }
        };
        let (set, cond, vals) = self.take(rvn.as_deref(), &inc, epoch, new);
        let r = match silent {
            None => self.update("lease", k, &set, &cond, vals, &[("#f", "free")]),
            Some((holder, hinc, hb)) => {
                // The holder must still be silent (its hb unchanged). Its gen goes up, so a
                // renewal of its that lands after this fails, and it reads its leases again.
                let node = Update::builder()
                    .table_name(&self.table)
                    .set_key(Some(key("node", &holder)))
                    .update_expression("SET gen = gen + :one")
                    .condition_expression("hb = :hb AND inc = :inc")
                    .set_expression_attribute_values(Some(values(vec![(":one", n(1)), (":hb", s(hb)), (":inc", s(hinc))])))
                    .build()
                    .map_err(build_err)?;
                let lease = Update::builder()
                    .table_name(&self.table)
                    .set_key(Some(key("lease", k)))
                    .update_expression(set)
                    .condition_expression(cond)
                    .set_expression_attribute_values(Some(vals))
                    .expression_attribute_names("#f", "free")
                    .build()
                    .map_err(build_err)?;
                let items = vec![TransactWriteItem::builder().update(node).build(), TransactWriteItem::builder().update(lease).build()];
                // (Two nodes that take leases of the same one meet in its item.)
                let write = self.client.transact_write_items().set_transact_items(Some(items));
                self.patiently(|| outcome("take over", self.run(write.clone().send())))
            }
        };
        let mut st = self.state.lock();
        match r {
            Ok(Outcome::Done) => {
                st.mine.insert(k.to_string(), (epoch, new.to_string()));
                st.doubt.remove(k);
                Ok((Outcome::Done, Some((epoch, took, cur.is_none()))))
            }
            // (Whether it was taken from a holder that is gone, should it turn out to be ours.)
            Ok(Outcome::Refused) => Ok((Outcome::Refused, Some((epoch, took, false)))),
            Ok(Outcome::Busy) => {
                st.scan_due = true;
                Ok((Outcome::Busy, None))
            }
            Err(e) => {
                // It may have been written: look again at the next renewal.
                st.doubt.insert(k.to_string());
                Err(e)
            }
        }
    }

    /// Another node took one of our leases: say that this one is there, before looking which are left. Once until the next
    /// renewal that goes through, and within `lease_ttl` of the first try: then others may take what this node doesn't renew.
    fn say_alive(&self, inc: &str) -> Result<()> {
        let now = clock::now();
        {
            let mut st = self.state.lock();
            let first = *st.alive_from.get_or_insert(now);
            if st.said_alive || first + self.me().timing.lease_ttl <= now {
                return Ok(());
            }
        }
        // (An error leaves it open whether it was written: then it's tried again, as after a conflict.)
        if self.update("node", self.id(), "SET hb = :hb", "inc = :inc", values(vec![(":hb", s(token())), (":inc", s(inc))]), &[])? == Outcome::Done {
            self.state.lock().said_alive = true;
            tracing::info!(node = %self.id(), "another node took a lease of this one: said that it's there");
        }
        Ok(())
    }

    /// The `rvn` of a lease of this node's, for a write that ends it. (Read if it isn't known; `None`: it isn't its own.)
    fn last_rvn(&self, k: &str, epoch: i64) -> Result<Option<String>> {
        if let Some((e, rvn)) = self.state.lock().mine.get(k) {
            return Ok((*e == epoch).then(|| rvn.clone()));
        }
        let l = self.get("lease", k)?;
        Ok(l.filter(|l| self.is_mine(l, &self.inc()) && get_n(l, "epoch") == epoch).map(|l| get_s(&l, "rvn")))
    }

    /// What came of a write that ended lease `k`: it isn't this node's any more, or that is read at the next renewal.
    fn ended(&self, k: &str, r: Result<Outcome>) -> Result<()> {
        let mut st = self.state.lock();
        let r = r.and_then(|o| if o == Outcome::Busy { Err(busy()) } else { Ok(o) });
        if matches!(r, Ok(Outcome::Done)) {
            st.mine.remove(k);
        } else {
            // (Refused: it was ended before, by this write or somebody else.)
            st.doubt.insert(k.to_string());
        }
        r.map(drop)
    }

    /// Tell the other nodes to look for free leases, if there are some they weren't told of. (Else they look every
    /// `3 × lease_ttl`.) If it doesn't work now, the next heartbeat does it.
    fn tell_released(&self) {
        if !self.state.lock().rel_due {
            return;
        }
        match self.update("node", self.id(), "SET rel = rel + :one", "inc = :inc", values(vec![(":one", n(1)), (":inc", s(self.inc()))]), &[]) {
            Ok(Outcome::Busy) => {}
            Ok(_) => self.state.lock().rel_due = false,
            Err(e) => tracing::debug!(node = %self.id(), error = %e, "telling the other nodes of released leases failed; the next heartbeat does"),
        }
    }

    /// Settle keys whose last write had an unknown outcome.
    fn settle_doubts(&self) -> Result<()> {
        let doubt: Vec<String> = self.state.lock().doubt.iter().cloned().collect();
        if doubt.is_empty() {
            return Ok(());
        }
        let items = self.get_leases(&doubt)?;
        let mut st = self.state.lock();
        let inc = st.inc.clone();
        for k in &doubt {
            st.doubt.remove(k);
            let ours = items.get(k).filter(|l| self.is_mine(l, &inc));
            // (One without a number costs this lease, not the renewal of the others.)
            match ours.and_then(|l| Some((epoch_of(l).or_else(|| (unreadable(k), None).1)?, get_s(l, "rvn")))) {
                Some(there) => st.mine.insert(k.clone(), there),
                None => st.mine.remove(k),
            };
        }
        Ok(())
    }
}

impl Backend for DynamoDb {
    fn name(&self) -> &'static str {
        "dynamodb"
    }

    /// Register as a new incarnation: at once if the id is unused, else once the previous
    /// process's `hb` stayed unchanged for `lease_ttl` (as seen from here).
    fn join(&self, reg: &Registration, t: Timing) -> Result<()> {
        if t.renew_every * 2 > t.node_ttl {
            return Err(Error::Config("on DynamoDB, renew_every must be at most half of node_ttl (renewals are the heartbeat)".into()));
        }
        let _ = self.me.set(Me { reg: reg.clone(), timing: t });
        self.draining.store(reg.draining, std::sync::atomic::Ordering::SeqCst);
        let deadline = Instant::now() + t.node_ttl + t.lease_ttl + Duration::from_secs(1);
        let mut watched: Option<(String, String, Duration)> = None;
        loop {
            let sent = clock::now();
            let inc = token();
            let done = match self.get("node", &reg.node_id)? {
                None => self.put_node(reg, &inc, "attribute_not_exists(pk)", Item::new())? == Outcome::Done,
                Some(item) => {
                    let (hb, old) = (get_s(&item, "hb"), get_s(&item, "inc"));
                    let now = clock::now();
                    match &watched {
                        Some((h, i, since)) if *h == hb && *i == old => {
                            *since + t.lease_ttl <= now
                                && self.put_node(reg, &inc, "hb = :hb AND inc = :inc", values(vec![(":hb", s(&hb)), (":inc", s(&old))]))? == Outcome::Done
                        }
                        _ => {
                            watched = Some((hb, old, now));
                            false
                        }
                    }
                }
            };
            if done {
                let mut st = self.state.lock();
                st.inc = inc;
                st.generation = 0;
                st.confirmed = Some(sent);
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Error::NodeIdInUse(reg.node_id.clone()));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Renewals are the heartbeat on DynamoDB.
    fn heartbeat(&self, _draining: bool) -> Result<()> {
        self.tell_released();
        Ok(())
    }

    fn members(&self) -> Result<Vec<Member>> {
        let mut items: Vec<Item> = Vec::new();
        let mut start: Option<Item> = None;
        loop {
            let (c, table, from) = (self.client.clone(), self.table.clone(), start.take());
            let r = self
                .run(async move {
                    c.query()
                        .table_name(table)
                        .key_condition_expression("pk = :pk")
                        .expression_attribute_values(":pk", s("node"))
                        .consistent_read(true)
                        .set_exclusive_start_key(from)
                        .send()
                        .await
                })
                .map_err(|e| sdk("query nodes", e))?;
            items.extend(r.items.unwrap_or_default());
            match r.last_evaluated_key {
                Some(k) => start = Some(k),
                None => break,
            }
        }
        let now = clock::now();
        let t = self.me().timing;
        let mut st = self.state.lock();
        let ids: HashSet<String> = items.iter().map(|i| get_s(i, "sk")).collect();
        let before = st.seen.len();
        st.seen.retain(|id, _| ids.contains(id));
        let mut event = st.seen.len() != before;
        for item in &items {
            event |= Self::observe(&mut st, &get_s(item, "sk"), item, now);
        }
        if event {
            st.scan_due = true;
        }
        let mut v: Vec<Member> = st
            .seen
            .iter()
            .filter(|(_, s)| !s.left && s.since + t.node_ttl > now)
            .map(|(id, s)| Member { node: Node { id: id.clone(), url: s.url.clone() }, zone: s.zone.clone(), draining: s.draining })
            .collect();
        v.sort_by(|a, b| a.node.id.cmp(&b.node.id));
        Ok(v)
    }

    fn set_draining(&self, draining: bool) -> Result<()> {
        // First, so a re-registration racing this write never brings back the old flag.
        self.draining.store(draining, std::sync::atomic::Ordering::SeqCst);
        match self.update("node", self.id(), "SET draining = :t", "inc = :inc", values(vec![(":t", AttributeValue::Bool(draining)), (":inc", s(self.inc()))]), &[])? {
            Outcome::Busy => Err(busy()),
            _ => Ok(()),
        }
    }

    fn renew(&self) -> Result<Confirmed> {
        self.settle_doubts()?;
        for _ in 0..4 {
            let (inc, generation) = {
                let st = self.state.lock();
                (st.inc.clone(), st.generation)
            };
            let basis = clock::now();
            let wrote =
                self.update("node", self.id(), "SET hb = :hb", "inc = :inc AND gen = :gen", values(vec![(":hb", s(token())), (":inc", s(&inc)), (":gen", n(generation))]), &[])?;
            if wrote == Outcome::Done {
                let mut st = self.state.lock();
                st.confirmed = Some(basis);
                (st.alive_from, st.said_alive) = (None, false);
                let leases = st.mine.iter().map(|(k, l)| (k.clone(), l.0)).collect();
                return Ok(Confirmed { leases, basis, taken_over: 0, unheld: Vec::new(), asked: 0 });
            }
            // Our node item changed under us: cleaned up, taken by another process, or another
            // node took one of our leases (gen).
            self.say_alive(&inc)?;
            match self.get("node", self.id())? {
                None => {
                    // Cleaned up while this node was silent for a long time: come back as a new
                    // incarnation. Leases of the old one are anyone's (this node's too).
                    let new = self.state.lock().again.get_or_insert_with(token).clone();
                    let mut reg = self.me().reg.clone();
                    reg.draining = self.draining.load(std::sync::atomic::Ordering::SeqCst);
                    if self.put_node(&reg, &new, "attribute_not_exists(pk)", Item::new())? == Outcome::Done {
                        let mut st = self.state.lock();
                        (st.inc, st.generation, st.confirmed, st.again) = (new, 0, Some(basis), None);
                        st.mine.clear();
                        (st.alive_from, st.said_alive) = (None, false);
                        tracing::warn!(node = %self.id(), "this node's record was cleaned up while it was silent; registered again");
                        return Ok(Confirmed { leases: Vec::new(), basis, taken_over: 0, unheld: Vec::new(), asked: 0 });
                    }
                }
                // (Registered again, and the answer was lost.)
                Some(item) if self.state.lock().again.as_ref() == Some(&get_s(&item, "inc")) => {
                    let mut st = self.state.lock();
                    (st.inc, st.generation, st.again) = (get_s(&item, "inc"), get_n(&item, "gen"), None);
                    st.mine.clear();
                }
                Some(item) if get_s(&item, "inc") != inc => return Err(Error::Superseded),
                Some(item) => {
                    let keys: Vec<(String, i64)> = self.state.lock().mine.iter().map(|(k, l)| (k.clone(), l.0)).collect();
                    let names: Vec<String> = keys.iter().map(|(k, _)| k.clone()).collect();
                    let items = self.get_leases(&names)?;
                    let mut st = self.state.lock();
                    let mut lost = 0;
                    for (k, e) in &keys {
                        if !items.get(k).is_some_and(|l| self.is_mine(l, &inc) && epoch_of(l) == Some(*e)) {
                            st.mine.remove(k);
                            lost += 1;
                        }
                    }
                    if lost > 0 {
                        tracing::info!(node = %self.id(), leases = lost, "another node took leases of this one");
                    }
                    st.generation = get_n(&item, "gen");
                }
            }
        }
        Err(Error::Backend("dynamodb: renewing kept racing with changes to this node's record".into()))
    }

    fn acquire(&self, keys: &[String]) -> Result<Confirmed> {
        let t = self.me().timing;
        let now = clock::now();
        // A lease is only as good as the renewal it rides on: past that renewal's validity,
        // taking one would make it look held while this node can't act on it.
        let Some(basis) = self.state.lock().confirmed.filter(|b| *b + t.lease_ttl > now) else {
            return Ok(Confirmed { leases: Vec::new(), basis: now.saturating_sub(t.lease_ttl), taken_over: 0, unheld: Vec::new(), asked: keys.len() });
        };
        let (mut leases, mut unheld, mut taken_over, mut asked) = (Vec::new(), Vec::new(), 0, 0);
        for k in keys {
            if asked > 0 && clock::now() - now >= t.piece() {
                break;
            }
            asked += 1;
            // On an error, what was won so far is adopted by the next renewal (it's in `mine`).
            if let Some((e, took, new)) = self.acquire_one(k)? {
                taken_over += usize::from(took);
                if new {
                    unheld.push(k.clone());
                }
                leases.push((k.clone(), e));
            }
        }
        Ok(Confirmed { leases, basis, taken_over, unheld, asked })
    }

    fn release(&self, leases: &[(String, i64)]) -> Result<Given> {
        let inc = self.inc();
        let (mut given, began) = (Given::default(), clock::now());
        for (k, e) in leases {
            if given.asked > 0 && clock::now() - began >= self.me().timing.piece() {
                break;
            }
            given.asked += 1;
            let r = self.last_rvn(k, *e).and_then(|rvn| {
                let Some(rvn) = rvn else { return Ok(Outcome::Refused) };
                let vals = values(vec![(":t", yes()), (":r", s(token())), (":h", s(self.id())), (":inc", s(&inc)), (":e", n(*e)), (":old", s(rvn))]);
                self.update("lease", k, "SET #f = :t, rvn = :r", "holder = :h AND inc = :inc AND epoch = :e AND rvn = :old", vals, &[("#f", "free")])
            });
            if let Err(e) = self.ended(k, r) {
                given.failed.push(k.clone());
                given.error = Some(e);
            }
        }
        self.state.lock().rel_due = true;
        // (If none of them worked, this hardly would.)
        if given.failed.len() < given.asked {
            self.tell_released();
        }
        Ok(given)
    }

    fn delete(&self, leases: &[(String, i64)]) -> Result<Given> {
        let inc = self.inc();
        let (mut given, began) = (Given::default(), clock::now());
        for (k, e) in leases {
            if given.asked > 0 && clock::now() - began >= self.me().timing.piece() {
                break;
            }
            given.asked += 1;
            let r = self.last_rvn(k, *e).and_then(|rvn| {
                let Some(rvn) = rvn else { return Ok(Outcome::Refused) };
                let vals = values(vec![(":h", s(self.id())), (":inc", s(&inc)), (":e", n(*e)), (":old", s(rvn))]);
                self.delete_item("lease", k, "holder = :h AND inc = :inc AND epoch = :e AND rvn = :old", vals)
            });
            if let Err(e) = self.ended(k, r) {
                given.failed.push(k.clone());
                given.error = Some(e);
            }
        }
        Ok(given)
    }

    /// Lease pages are read only when something may have freed a lease (a release, a node gone,
    /// a holder silent for a lease length since the last look, the last look found some), and
    /// every `3 × lease_ttl` regardless. Whether a holder went silent is decided here, from what
    /// the last heartbeat saw, so a dead node's leases are looked for at the first sweep after
    /// they become takeable (not at the next periodic scan).
    fn sweep(&self, page: usize) -> Result<(Vec<String>, bool)> {
        let t = self.me().timing;
        let from = {
            let mut st = self.state.lock();
            if st.cursor.is_none() {
                let now = clock::now();
                let silent = |s: &Seen| s.since + t.lease_ttl <= now;
                let newly_silent = st.seen.values().any(|s| !s.swept_silent && silent(s));
                if !(st.scan_due || st.found || newly_silent || st.last_scan.is_none_or(|l| l + t.lease_ttl * 3 <= now)) {
                    return Ok((Vec::new(), false));
                }
                (st.scan_due, st.found) = (false, false);
                for s in st.seen.values_mut().filter(|s| silent(s)) {
                    s.swept_silent = true;
                }
            }
            st.cursor.take()
        };
        let (c, table) = (self.client.clone(), self.table.clone());
        let r = self.run(async move {
            c.query()
                .table_name(table)
                .key_condition_expression("pk = :pk")
                .expression_attribute_values(":pk", s("lease"))
                .consistent_read(true)
                .limit(page.clamp(1, 1000) as i32)
                .set_exclusive_start_key(from)
                .send()
                .await
        });
        let r = r.map_err(|e| {
            self.state.lock().scan_due = true;
            sdk("query leases", e)
        })?;
        let now = clock::now();
        let mut st = self.state.lock();
        let inc = st.inc.clone();
        let page: Vec<(String, Item)> = r
            .items
            .unwrap_or_default()
            .into_iter()
            .filter(|l| !self.is_mine(l, &inc) && (get_b(l, "free") || self.holder_gone(&st, &get_s(l, "holder"), &get_s(l, "inc"), now).is_some()))
            .map(|l| (get_s(&l, "sk"), l))
            .collect();
        let keys: Vec<String> = page.iter().map(|p| p.0.clone()).collect();
        st.page = page.into_iter().collect();
        st.found |= !keys.is_empty();
        st.cursor = r.last_evaluated_key;
        let more = st.cursor.is_some();
        if !more {
            st.last_scan = Some(now);
        }
        Ok((keys, more))
    }

    fn lookup(&self, key: &str) -> Result<Holder> {
        match self.get("lease", key)? {
            Some(l) => {
                let holder = self.holder_of(&l)?;
                if matches!(holder, Holder::Me { .. }) {
                    // (A write may be stored long after this node gave up on it: the next renewal reads the lease, and has it.)
                    let mut st = self.state.lock();
                    if !st.mine.contains_key(key) {
                        st.doubt.insert(key.to_string());
                    }
                }
                Ok(holder)
            }
            None => Ok(Holder::Free),
        }
    }

    fn leave(&self, released_all: bool) -> Result<()> {
        let vals = values(vec![(":inc", s(self.inc()))]);
        if released_all {
            self.delete_item("node", self.id(), "inc = :inc", vals)?;
        } else {
            // Leases still held (requests in flight) lapse as a dead node's do: `hb` stays.
            let mut vals = vals;
            vals.insert(":t".into(), yes());
            self.update("node", self.id(), "SET #l = :t", "inc = :inc", vals, &[("#l", "left")])?;
        }
        Ok(())
    }

    fn cleanup(&self) -> Result<()> {
        let t = self.me().timing;
        let age = (t.node_ttl * 12).max(Duration::from_secs(60));
        let now = clock::now();
        let dead: Vec<(String, String, String)> = {
            let st = self.state.lock();
            st.seen.iter().filter(|(id, s)| *id != self.id() && s.since + age <= now).map(|(id, s)| (id.clone(), s.hb.clone(), s.inc.clone())).collect()
        };
        for (id, hb, inc) in dead {
            self.delete_item("node", &id, "hb = :hb AND inc = :inc", values(vec![(":hb", s(hb)), (":inc", s(inc))]))?;
            self.state.lock().seen.remove(&id);
        }
        Ok(())
    }

    fn holder(&self, key: &str) -> Result<Option<(String, i64)>> {
        Ok(self.get("lease", key)?.map(|l| (get_s(&l, "holder"), get_n(&l, "epoch"))))
    }

    fn state(&self, key: &str) -> Result<Option<LeaseState>> {
        let Some(l) = self.get("lease", key)? else { return Ok(None) };
        let runs = !matches!(self.holder_of(&l)?, Holder::Free);
        Ok(Some(LeaseState { node: get_s(&l, "holder"), epoch: get_n(&l, "epoch"), runs }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_time_counts_whatever_this_machines_clock_says() {
        let t = TableTime::default();
        assert!((t.now_ms() - wall_ms()).abs() < 5_000, "nothing heard yet");
        // An hour behind this machine's clock.
        let table = wall_ms() - 3_600_000;
        t.heard(table);
        let at = t.now_ms();
        assert!((table..table + 5_000).contains(&at), "{at}");
        // An answer that took long, or was sent in the same second, takes nothing back.
        t.heard(table - 2_000);
        assert!(t.now_ms() >= at);
        t.heard(table + 60_000);
        let at = t.now_ms();
        assert!(at >= table + 60_000);
        // One wrong answer makes no number. If the next says the same it's the time that has gone on, as after a machine stood still.
        let year = 365 * 24 * FAR_MS;
        t.heard(at + year);
        assert!(t.now_ms() < at + 5_000);
        // (Whole seconds: most answers say a little less than what's known.)
        t.heard(at - 500);
        t.heard(at + year);
        assert!(t.now_ms() < at + 5_000, "a right one came in between");
        t.heard(at + 1_000);
        t.heard(at + 2 * FAR_MS);
        assert!(t.now_ms() < at + 5_000, "two that don't agree");
        t.heard(at + 2 * FAR_MS + 1_000);
        assert!(t.now_ms() >= at + 2 * FAR_MS);
        // Nor does the very first one by itself, if this machine's clock is far behind it.
        let t = TableTime::default();
        t.heard(wall_ms() + year);
        assert!(t.now_ms() < wall_ms() + 5_000);
        t.heard(wall_ms() + year);
        assert!(t.now_ms() > wall_ms() + year - 5_000, "it's this machine's that is wrong");
    }

    #[test]
    fn a_number_that_cant_be_read_is_none() {
        let lease = |v: AttributeValue| Item::from([("epoch".to_string(), v)]);
        assert_eq!(epoch_of(&lease(n(1_800_000_000_000))), Some(1_800_000_000_000));
        for bad in [n(0), n(-1), s("5"), AttributeValue::N("1.8E12x".into())] {
            assert_eq!(epoch_of(&lease(bad)), None);
        }
        assert_eq!(epoch_of(&Item::new()), None);
    }
}
